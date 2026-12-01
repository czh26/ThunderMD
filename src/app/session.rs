//! 会话保存与恢复、磁盘外部变更监控、崩溃快照自动备份与恢复。

use super::{APP_NAME, MdApp, ReadDocError};
use crate::backup::{self, RecoveryItem, SnapshotJob, SnapshotMeta};
use crate::disk_watch::{self, DiskState, ExternalChangeAction, ExternalFileStatus};
use crate::document::Document;
use crate::editor;
use crate::encoding::DecodedText;
use crate::settings::Settings;
use crate::single_instance;
use crate::window_frame;
use crate::winutil;
use eframe::egui;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

impl MdApp {
    pub(super) fn restore_session(&mut self) {
        let paths = self.settings.session_paths.clone();
        let saved_active = self.settings.session_active;
        let restore_manual = self.settings.session_manual_open;
        let manual_active = self.settings.session_manual_active;
        for p in paths {
            if p.is_file() {
                self.open_file_silent(p);
            }
        }
        if !self.docs.is_empty() {
            self.active = saved_active.min(self.docs.len() - 1);
            self.last_doc_uid = Some(self.docs[self.active].uid);
        }
        if restore_manual {
            self.manual.ensure_loaded();
            self.docs.push(Document::new_manual());
            if manual_active || self.docs.len() == 1 {
                self.active = self.docs.len() - 1;
                self.manual.focus_search = true;
            }
        }
    }

    pub(super) fn scan_crash_recovery(&mut self) {
        if let Some(backup_dir) = self.backup.backup_dir().map(Path::to_path_buf) {
            self.recovery_items =
                backup::scan_crash_snapshots(&backup_dir, self.backup.pid(), self.backup.session_id());
            self.recovery_dialog_open = !self.recovery_items.is_empty();
        }
    }

    pub(super) fn save_session(&mut self, storage: &mut dyn eframe::Storage) {
        if self.shot.is_none() && self.bench.is_none() {
            window_frame::save_startup_use_system_titlebar(APP_NAME, self.settings.use_system_titlebar);
            single_instance::save_startup_single_instance(APP_NAME, self.settings.single_instance);
            self.settings.keybindings = self.keymap.to_overrides();
            if self.settings.restore_tabs {
                let mut paths = Vec::new();
                let mut active = 0usize;
                for (i, d) in self.docs.iter().enumerate() {
                    if let Some(p) = &d.path {
                        if i == self.active {
                            active = paths.len();
                        }
                        paths.push(p.clone());
                    }
                }
                self.settings.session_paths = paths;
                self.settings.session_active = active;
                self.settings.session_manual_open = self.docs.iter().any(|d| d.is_manual);
                self.settings.session_manual_active = self.doc().is_manual;
            }
            eframe::set_value(storage, eframe::APP_KEY, &self.settings);
        }
    }

    pub(super) fn reload_doc_from_disk(
        &mut self,
        ctx: &egui::Context,
        idx: usize,
        preloaded: Option<(DecodedText, DiskState)>,
        show_toast: bool,
    ) -> bool {
        let Some(path) = self.docs.get(idx).and_then(|d| d.path.clone()) else {
            return false;
        };
        let (decoded, disk_state) = match preloaded {
            Some(pair) => pair,
            None => match Self::read_decoded_with_state(&path) {
                Ok(pair) => pair,
                Err(ReadDocError::Io(msg)) => {
                    self.error = Some(msg);
                    return false;
                }
                Err(ReadDocError::UnrecognizedEncoding(p)) => {
                    self.error = Some(format!(
                        "重新加载失败：无法识别文件「{}」的编码（既不是 UTF-8 / UTF-16，也不是 GBK）。",
                        p.display()
                    ));
                    return false;
                }
            },
        };

        let prev_cursor_byte = editor::current_cursor_byte(ctx, &self.docs[idx]);
        let prev_top_byte = self.docs[idx].editor_top_byte;
        let doc = &mut self.docs[idx];
        let clamped_cursor = disk_watch::clamp_byte_offset(&decoded.text, prev_cursor_byte);
        let clamped_top = disk_watch::clamp_byte_offset(&decoded.text, prev_top_byte);

        doc.text = decoded.text;
        doc.encoding = decoded.encoding;
        doc.has_bom = decoded.has_bom;
        doc.line_ending = decoded.line_ending;
        doc.mark_saved();
        doc.last_backed_up_version = None;
        doc.disk_state = Some(disk_state);
        doc.external_status = ExternalFileStatus::Synced;
        doc.deleted_banner_dismissed = false;
        doc.bump_version();
        doc.find.invalidate();
        doc.pending_selection = Some(clamped_cursor..clamped_cursor);
        doc.scroll_to_selection = false;
        doc.editor_top_byte = clamped_top;
        let reloaded_uid = doc.uid;
        self.backup.enqueue_delete(reloaded_uid);

        if show_toast {
            let msg = if idx == self.active {
                "已从磁盘重新加载".to_string()
            } else {
                format!("「{}」已从磁盘重新加载", self.docs[idx].display_name())
            };
            self.show_notice(msg);
        }
        true
    }

    pub(super) fn enqueue_doc_disk_check(&mut self, idx: usize, metadata_only_fast_path: bool) {
        let Some(doc) = self.docs.get(idx) else { return };
        if doc.is_special() {
            return;
        }
        let (Some(path), Some(recorded)) = (doc.path.clone(), doc.disk_state) else {
            return;
        };
        self.disk_watch.enqueue(disk_watch::CheckRequest {
            doc_uid: doc.uid,
            path,
            recorded,
            metadata_only_fast_path,
            decode_on_modify: !doc.dirty && self.settings.auto_reload_external,
        });
    }

    pub(super) fn check_all_open_docs_disk(&mut self, metadata_only_fast_path: bool) {
        for idx in 0..self.docs.len() {
            self.enqueue_doc_disk_check(idx, metadata_only_fast_path);
        }
    }

    pub(super) fn check_open_docs_matching_paths(&mut self, changed_paths: &[PathBuf]) {
        if changed_paths.is_empty() {
            return;
        }
        let cleaned: Vec<PathBuf> = changed_paths.iter().map(|p| winutil::clean_path(p)).collect();
        for idx in 0..self.docs.len() {
            let matches = self.docs[idx]
                .path
                .as_ref()
                .is_some_and(|dp| cleaned.iter().any(|cp| crate::sidebar::files::paths_eq(dp, cp)));
            if matches {
                self.enqueue_doc_disk_check(idx, false);
            }
        }
    }

    pub(super) fn poll_active_doc_timer(&mut self, ctx: &egui::Context) {
        let active_has_disk = !self.doc().is_special() && self.doc().path.is_some() && self.doc().disk_state.is_some();
        if !active_has_disk {
            return;
        }
        let interval = Duration::from_secs(3);
        let elapsed = self.last_disk_poll.elapsed();
        if elapsed >= interval {
            self.last_disk_poll = Instant::now();
            self.enqueue_doc_disk_check(self.active, true);
            ctx.request_repaint_after(interval);
        } else {
            ctx.request_repaint_after(interval - elapsed);
        }
    }

    pub(super) fn poll_disk_watch(&mut self, ctx: &egui::Context) {
        let (outcomes, rechecks) = self.disk_watch.poll();
        for outcome in outcomes {
            let Some(idx) = self.idx_by_uid(outcome.doc_uid) else {
                continue;
            };
            let same_path = self.docs[idx]
                .path
                .as_ref()
                .is_some_and(|p| crate::sidebar::files::paths_eq(p, &outcome.path));
            if !same_path || self.docs[idx].disk_state != Some(outcome.checked_against) {
                continue;
            }
            let dirty = self.docs[idx].dirty;
            let auto_reload = self.settings.auto_reload_external;
            match disk_watch::decide_external_change(outcome.probe, dirty, auto_reload) {
                ExternalChangeAction::None {
                    refreshed_state,
                    clear_external_status,
                } => {
                    if let Some(st) = refreshed_state {
                        self.docs[idx].disk_state = Some(st);
                    }
                    if clear_external_status && !matches!(self.docs[idx].external_status, ExternalFileStatus::Synced) {
                        self.docs[idx].external_status = ExternalFileStatus::Synced;
                        self.docs[idx].deleted_banner_dismissed = false;
                    }
                }
                ExternalChangeAction::AutoReload(disk) => match outcome.decoded {
                    Some(Ok(decoded)) => {
                        self.reload_doc_from_disk(ctx, idx, Some((decoded, disk)), true);
                    }
                    Some(Err(_)) => {
                        self.docs[idx].external_status = ExternalFileStatus::Modified { disk };
                    }
                    None => {
                        self.reload_doc_from_disk(ctx, idx, None, true);
                    }
                },
                ExternalChangeAction::PromptConflict(disk) => {
                    self.docs[idx].external_status = ExternalFileStatus::Modified { disk };
                }
                ExternalChangeAction::MarkDeleted => {
                    self.docs[idx].external_status = ExternalFileStatus::Deleted;
                }
            }
        }
        for (uid, meta_only) in rechecks {
            if let Some(idx) = self.idx_by_uid(uid) {
                self.enqueue_doc_disk_check(idx, meta_only);
            }
        }
    }

    pub(super) fn poll_auto_backup(&mut self, ctx: &egui::Context) {
        for doc in &mut self.docs {
            if !doc.dirty && doc.last_backed_up_version.is_some() {
                doc.last_backed_up_version = None;
                self.backup.enqueue_delete(doc.uid);
            }
        }

        let interval_secs = self.settings.auto_backup_interval_secs;
        if interval_secs == 0 {
            self.backup_timer_start = None;
            return;
        }

        let has_pending = self
            .docs
            .iter()
            .any(|d| !d.is_special() && d.dirty && d.last_backed_up_version != Some(d.version));
        if !has_pending {
            self.backup_timer_start = None;
            return;
        }

        let interval = Duration::from_secs(u64::from(interval_secs));
        let start = *self.backup_timer_start.get_or_insert_with(Instant::now);
        let elapsed = start.elapsed();
        if elapsed < interval {
            ctx.request_repaint_after(interval - elapsed);
            return;
        }

        self.backup_timer_start = None;
        let now_unix = Settings::now_unix_secs();
        let pid = self.backup.pid();
        let session_id = self.backup.session_id();
        for doc in &mut self.docs {
            if !doc.is_special() && doc.dirty && doc.last_backed_up_version != Some(doc.version) {
                let meta = SnapshotMeta {
                    uid: doc.uid,
                    session_id,
                    path: doc.path.clone(),
                    title: doc.display_name(),
                    encoding: doc.encoding,
                    has_bom: doc.has_bom,
                    line_ending: doc.line_ending,
                    timestamp_unix: now_unix,
                    pid,
                };
                self.backup.enqueue_write(SnapshotJob {
                    meta,
                    text: doc.text.clone(),
                });
                doc.last_backed_up_version = Some(doc.version);
            }
        }
    }

    pub(super) fn restore_recovery_item(&mut self, item: RecoveryItem) {
        backup::delete_snapshot_files(&item.content_path, &item.meta_path);

        let existing_path = item.meta.path.as_ref().filter(|p| p.is_file()).cloned();
        let (target_path, disk_state) = if let Some(ref p) = existing_path {
            let clean = winutil::clean_path(p);
            let ds = match std::fs::metadata(&clean).and_then(|m| std::fs::read(&clean).map(|b| (m.modified().ok(), b)))
            {
                Ok((mtime, bytes)) => Some(disk_watch::disk_state_from_parts(mtime, &bytes)),
                Err(_) => None,
            };
            (Some(clean), ds)
        } else {
            (None, None)
        };

        let title_hint = if target_path.is_some() {
            None
        } else if item.meta.path.is_some() {
            // 原路径在磁盘上已不存在时，作为未命名文档打开
            None
        } else {
            Some(item.meta.title.clone()).filter(|t| !t.trim().is_empty() && t != "未命名")
        };

        let mut doc = Document::from_recovered(
            target_path.clone(),
            title_hint,
            item.text,
            item.meta.encoding,
            item.meta.has_bom,
            item.meta.line_ending,
            disk_state,
        );

        let backup_job = (self.settings.auto_backup_interval_secs > 0).then(|| {
            let meta = SnapshotMeta {
                uid: doc.uid,
                session_id: self.backup.session_id(),
                path: doc.path.clone(),
                title: doc.display_name(),
                encoding: doc.encoding,
                has_bom: doc.has_bom,
                line_ending: doc.line_ending,
                timestamp_unix: Settings::now_unix_secs(),
                pid: self.backup.pid(),
            };
            doc.last_backed_up_version = Some(doc.version);
            SnapshotJob {
                meta,
                text: doc.text.clone(),
            }
        });

        if let Some(ref p) = target_path
            && let Some(existing_idx) = self.find_open_tab(p)
            && !self.docs[existing_idx].dirty
        {
            self.docs[existing_idx] = doc;
            self.active = existing_idx;
        } else if !self.docs.is_empty() && self.docs[self.active].can_reuse_as_blank() {
            self.docs[self.active] = doc;
        } else {
            self.docs.push(doc);
            self.active = self.docs.len() - 1;
        }

        if let Some(job) = backup_job {
            self.backup.enqueue_write(job);
        }
    }
}
