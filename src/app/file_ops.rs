//! 文件读写、打开、保存、另存为与标签页关闭/重命名/删除联动。

use super::{ConfirmAction, MdApp};
use crate::disk_watch::{self, DiskState, ExternalFileStatus, PreSaveDecision};
use crate::document::Document;
use crate::editor;
use crate::encoding::{self, DecodedText, EncodeError, TextEncoding};
use crate::file_io;
use crate::settings::ViewMode;
use crate::winutil;
use eframe::egui;
use std::path::{Path, PathBuf};

const ASYNC_OPEN_BYTES: u64 = 2 * 1024 * 1024;
const LARGE_FILE_CONFIRM_BYTES: u64 = 20 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum OpenFileStrategy {
    Sync,
    Async,
    ConfirmThenAsync,
}

fn classify_open_size(len: u64) -> OpenFileStrategy {
    if len > LARGE_FILE_CONFIRM_BYTES {
        OpenFileStrategy::ConfirmThenAsync
    } else if len > ASYNC_OPEN_BYTES {
        OpenFileStrategy::Async
    } else {
        OpenFileStrategy::Sync
    }
}

pub(super) enum ReadDocError {
    Io(String),
    UnrecognizedEncoding(PathBuf),
}

#[derive(Clone)]
pub(super) enum AfterSaveAction {
    None,
    CloseTab(u64),
    CloseBatch(Vec<u64>),
    Quit(Vec<u64>),
}

#[derive(Clone)]
pub(super) struct PendingUtf8Save {
    pub(super) doc_uid: u64,
    pub(super) path: PathBuf,
    pub(super) encoding: TextEncoding,
    pub(super) after: AfterSaveAction,
}

#[derive(Clone)]
pub(super) struct PendingOverwriteSave {
    pub(super) doc_uid: u64,
    pub(super) path: PathBuf,
    #[allow(dead_code)]
    pub(super) disk: DiskState,
    pub(super) after: AfterSaveAction,
}

impl MdApp {
    pub(super) fn read_decoded_with_state(path: &Path) -> Result<(DecodedText, DiskState), ReadDocError> {
        let meta =
            std::fs::metadata(path).map_err(|e| ReadDocError::Io(format!("无法打开文件：{}\n{e}", path.display())))?;
        let mut mtime = meta.modified().ok();
        let bytes =
            std::fs::read(path).map_err(|e| ReadDocError::Io(format!("无法打开文件：{}\n{e}", path.display())))?;
        if bytes.len() as u64 != meta.len()
            && let Ok(m2) = std::fs::metadata(path)
        {
            mtime = m2.modified().ok();
        }
        let disk_state = disk_watch::disk_state_from_parts(mtime, &bytes);
        let clean = winutil::clean_path(path);
        match encoding::decode_text_bytes(&bytes) {
            Ok(decoded) => Ok((decoded, disk_state)),
            Err(_) => Err(ReadDocError::UnrecognizedEncoding(clean)),
        }
    }

    fn read_lossy_utf8_with_state(path: &Path) -> Result<(DecodedText, DiskState), ReadDocError> {
        let meta =
            std::fs::metadata(path).map_err(|e| ReadDocError::Io(format!("无法打开文件：{}\n{e}", path.display())))?;
        let mut mtime = meta.modified().ok();
        let bytes =
            std::fs::read(path).map_err(|e| ReadDocError::Io(format!("无法打开文件：{}\n{e}", path.display())))?;
        if bytes.len() as u64 != meta.len()
            && let Ok(m2) = std::fs::metadata(path)
        {
            mtime = m2.modified().ok();
        }
        let disk_state = disk_watch::disk_state_from_parts(mtime, &bytes);
        let decoded = encoding::decode_lossy_utf8(&bytes);
        Ok((decoded, disk_state))
    }

    pub(super) fn read_doc_from_disk(path: &Path) -> Result<Document, ReadDocError> {
        let clean = winutil::clean_path(path);
        let (decoded, disk_state) = Self::read_decoded_with_state(&clean)?;
        Ok(Document::from_decoded_with_state(clean, decoded, disk_state))
    }

    pub(super) fn reopen_doc_with_encoding(
        &mut self,
        ctx: &egui::Context,
        idx: usize,
        encoding: TextEncoding,
        has_bom: bool,
    ) -> bool {
        let Some(path) = self.docs.get(idx).and_then(|d| d.path.clone()) else {
            return false;
        };
        let meta = match std::fs::metadata(&path) {
            Ok(m) => m,
            Err(e) => {
                self.error = Some(format!("无法读取文件：{}\n{e}", path.display()));
                return false;
            }
        };
        let mut mtime = meta.modified().ok();
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                self.error = Some(format!("无法读取文件：{}\n{e}", path.display()));
                return false;
            }
        };
        if bytes.len() as u64 != meta.len()
            && let Ok(m2) = std::fs::metadata(&path)
        {
            mtime = m2.modified().ok();
        }
        let disk_state = disk_watch::disk_state_from_parts(mtime, &bytes);
        let decoded = match encoding::decode_text_bytes_as(&bytes, encoding, has_bom) {
            Ok(d) => d,
            Err(_) => {
                self.error = Some(format!(
                    "无法使用 {} 解码文件：{}\n请确认文件实际编码或尝试其他编码。",
                    encoding.display_label(has_bom),
                    path.display()
                ));
                return false;
            }
        };
        if self.reload_doc_from_disk(ctx, idx, Some((decoded, disk_state)), false) {
            self.show_notice(format!("已按 {} 重新打开", encoding.display_label(has_bom)));
            true
        } else {
            false
        }
    }

    pub(super) fn is_pending_decode_fallback(&self, p: &Path) -> bool {
        self.pending_decode_fallback
            .iter()
            .any(|q| crate::sidebar::files::paths_eq(q, p))
    }

    pub(super) fn is_pending_large_file_confirm(&self, p: &Path) -> bool {
        self.pending_large_file_confirm
            .iter()
            .any(|(q, _)| crate::sidebar::files::paths_eq(q, p))
    }

    pub(super) fn apply_pending_search_jump_for(&mut self, ctx: &egui::Context, clean: &Path) {
        if let Some((jump_path, jump_range)) = self.pending_search_jump.take() {
            if crate::sidebar::files::paths_eq(&jump_path, clean) {
                let idx = self.active;
                self.apply_search_jump(ctx, idx, jump_range);
            } else {
                self.pending_search_jump = Some((jump_path, jump_range));
            }
        }
    }

    pub(super) fn clear_pending_search_jump_for(&mut self, path: &Path) {
        let clean = winutil::clean_path(path);
        if self
            .pending_search_jump
            .as_ref()
            .is_some_and(|(p, _)| crate::sidebar::files::paths_eq(p, &clean))
        {
            self.pending_search_jump = None;
        }
    }

    pub(super) fn queue_decode_fallback(&mut self, p: PathBuf) {
        if !self.is_pending_decode_fallback(&p) {
            self.pending_decode_fallback.push_back(p);
        }
    }

    fn queue_large_file_confirm(&mut self, p: PathBuf, len: u64) {
        if !self.is_pending_large_file_confirm(&p) {
            self.pending_large_file_confirm.push_back((p, len));
        }
    }

    pub(super) fn spawn_open_file_async(&mut self, clean: PathBuf, silent: bool, lossy_utf8: bool) {
        if self.jobs.is_loading_file(&clean) {
            return;
        }
        let path_for_work = clean.clone();
        self.jobs.spawn_file_load(self.ctx.clone(), clean, silent, move || {
            let res = if lossy_utf8 {
                Self::read_lossy_utf8_with_state(&path_for_work)
            } else {
                Self::read_decoded_with_state(&path_for_work)
            };
            res.map_err(|e| match e {
                ReadDocError::Io(msg) => crate::jobs::FileLoadError::Io(msg),
                ReadDocError::UnrecognizedEncoding(p) => crate::jobs::FileLoadError::UnrecognizedEncoding(p),
            })
        });
    }

    pub(super) fn open_file_silent(&mut self, path: PathBuf) {
        let clean = winutil::clean_path(&path);
        if let Some(idx) = self.find_open_tab(&clean) {
            self.active = idx;
            self.settings.ensure_recent_seeded(&clean);
            self.enqueue_doc_disk_check(idx, true);
            return;
        }
        let Ok(meta) = std::fs::metadata(&clean) else {
            return;
        };
        match classify_open_size(meta.len()) {
            OpenFileStrategy::Sync => {
                if let Ok(doc) = Self::read_doc_from_disk(&clean) {
                    self.settings.ensure_recent_seeded(&clean);
                    self.push_or_activate_doc(doc);
                }
            }
            OpenFileStrategy::Async => self.spawn_open_file_async(clean, true, false),
            OpenFileStrategy::ConfirmThenAsync => self.queue_large_file_confirm(clean, meta.len()),
        }
    }

    pub fn open_file(&mut self, path: PathBuf) {
        let clean = winutil::clean_path(&path);
        if let Some(idx) = self.find_open_tab(&clean) {
            self.active = idx;
            self.settings.record_recent_file(&clean);
            self.enqueue_doc_disk_check(idx, true);
            return;
        }
        if self.jobs.is_loading_file(&clean) {
            return;
        }
        let meta = match std::fs::metadata(&clean) {
            Ok(m) => m,
            Err(e) => {
                self.error = Some(format!("无法打开文件：{}\n{e}", clean.display()));
                return;
            }
        };
        match classify_open_size(meta.len()) {
            OpenFileStrategy::Sync => match Self::read_doc_from_disk(&clean) {
                Ok(doc) => {
                    self.settings.record_recent_file(&clean);
                    self.push_or_activate_doc(doc);
                }
                Err(ReadDocError::Io(msg)) => self.error = Some(msg),
                Err(ReadDocError::UnrecognizedEncoding(p)) => self.queue_decode_fallback(p),
            },
            OpenFileStrategy::Async => self.spawn_open_file_async(clean, false, false),
            OpenFileStrategy::ConfirmThenAsync => self.queue_large_file_confirm(clean, meta.len()),
        }
    }

    pub(super) fn open_file_lossy_utf8(&mut self, path: PathBuf) {
        let clean = winutil::clean_path(&path);
        if let Some(idx) = self.find_open_tab(&clean) {
            self.active = idx;
            self.settings.record_recent_file(&clean);
            self.enqueue_doc_disk_check(idx, true);
            return;
        }
        let len = std::fs::metadata(&clean).map(|m| m.len()).unwrap_or(0);
        if len > ASYNC_OPEN_BYTES {
            self.spawn_open_file_async(clean, false, true);
            return;
        }
        match Self::read_lossy_utf8_with_state(&clean) {
            Ok((decoded, disk_state)) => {
                let doc = Document::from_decoded_with_state(clean.clone(), decoded, disk_state);
                self.settings.record_recent_file(&clean);
                self.push_or_activate_doc(doc);
                let ctx = self.ctx.clone();
                self.apply_pending_search_jump_for(&ctx, &clean);
            }
            Err(ReadDocError::Io(msg)) => {
                self.clear_pending_search_jump_for(&clean);
                self.error = Some(msg);
            }
            Err(ReadDocError::UnrecognizedEncoding(_)) => {}
        }
    }

    pub(super) fn find_open_tab(&self, clean: &Path) -> Option<usize> {
        self.docs.iter().position(|d| {
            d.path
                .as_ref()
                .is_some_and(|p| crate::sidebar::files::paths_eq(p, clean))
        })
    }

    pub(super) fn push_or_activate_doc(&mut self, doc: Document) {
        if let Some(p) = &doc.path
            && let Some(idx) = self.find_open_tab(p)
        {
            self.active = idx;
            return;
        }
        if !self.docs.is_empty() && self.docs[self.active].can_reuse_as_blank() {
            self.docs[self.active] = doc;
        } else {
            self.docs.push(doc);
            self.active = self.docs.len() - 1;
        }
    }

    pub(super) fn open_dialog(&mut self) {
        let picked = rfd::FileDialog::new()
            .add_filter("Markdown", &["md", "markdown", "mdown", "txt"])
            .add_filter("所有文件", &["*"])
            .pick_files();
        if let Some(paths) = picked {
            for p in paths {
                self.open_file(p);
            }
        }
    }

    pub(super) fn new_tab(&mut self, ctx: &egui::Context) {
        if !self.docs.is_empty() && self.docs[self.active].is_welcome {
            self.docs[self.active] = Document::new_empty();
        } else {
            self.docs.push(Document::new_empty());
            self.active = self.docs.len() - 1;
        }
        if self.settings.mode != ViewMode::Preview {
            let ed_id = editor::editor_id(self.docs[self.active].uid);
            ctx.memory_mut(|m| m.request_focus(ed_id));
        }
    }

    pub(super) fn save_doc(&mut self, idx: usize) -> bool {
        self.save_doc_with_continuation(idx, AfterSaveAction::None)
    }

    pub(super) fn save_doc_with_continuation(&mut self, idx: usize, after: AfterSaveAction) -> bool {
        if self.docs.get(idx).is_none_or(|d| d.is_special()) {
            return false;
        }
        if let Some(path) = self.docs[idx].path.clone() {
            self.write_doc_inner(idx, path, after, true)
        } else {
            self.save_doc_as_with_continuation(idx, after)
        }
    }

    pub(super) fn save_doc_as(&mut self, idx: usize) -> bool {
        self.save_doc_as_with_continuation(idx, AfterSaveAction::None)
    }

    pub(super) fn save_doc_as_with_continuation(&mut self, idx: usize, after: AfterSaveAction) -> bool {
        if self.docs.get(idx).is_none_or(|d| d.is_special()) {
            return false;
        }
        let name = self.docs[idx]
            .path
            .as_deref()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
            .or_else(|| self.docs[idx].title_hint.as_ref().map(|t| format!("{t}.md")))
            .unwrap_or_else(|| "未命名.md".into());
        let picked = rfd::FileDialog::new()
            .add_filter("Markdown", &["md", "markdown"])
            .add_filter("所有文件", &["*"])
            .set_file_name(name)
            .save_file();
        match picked {
            Some(p) => self.write_doc_inner(idx, winutil::clean_path(&p), after, false),
            None => false,
        }
    }

    pub(super) fn write_doc(&mut self, idx: usize, path: PathBuf) -> bool {
        self.write_doc_inner(idx, path, AfterSaveAction::None, false)
    }

    pub(super) fn write_doc_inner(
        &mut self,
        idx: usize,
        path: PathBuf,
        after: AfterSaveAction,
        check_external: bool,
    ) -> bool {
        if check_external {
            match disk_watch::probe_file_for_pre_save(&path, self.docs[idx].disk_state.as_ref()) {
                PreSaveDecision::ConfirmOverwrite(disk) => {
                    self.docs[idx].external_status = ExternalFileStatus::Modified { disk };
                    self.pending_overwrite_save = Some(PendingOverwriteSave {
                        doc_uid: self.docs[idx].uid,
                        path,
                        disk,
                        after,
                    });
                    return false;
                }
                PreSaveDecision::Proceed { recreate_deleted } => {
                    if recreate_deleted
                        && let Some(parent) = path.parent()
                        && !parent.as_os_str().is_empty()
                    {
                        let _ = std::fs::create_dir_all(parent);
                    }
                }
            }
        }

        let rebased = self.docs[idx]
            .base_dir_hint
            .as_deref()
            .zip(path.parent())
            .map(|(old_base, new_base)| {
                crate::import::rewrite_relative_image_paths(&self.docs[idx].text, old_base, new_base)
            });
        let new_base = path.parent().filter(|p| !p.as_os_str().is_empty());
        if new_base.is_some() && !self.pending_image_saves.is_empty() {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            let ctx = self.ctx.clone();
            while !self.pending_image_saves.is_empty() && std::time::Instant::now() < deadline {
                self.process_polled_jobs(&ctx);
                if self.pending_image_saves.is_empty() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        let migration = new_base.map(|dir| {
            let after_rebase = rebased.as_deref().unwrap_or(&self.docs[idx].text);
            crate::assets::migrate_temp_assets_default(after_rebase, dir)
        });
        let (bytes_res, next_text, migrated_pairs, failed_assets) = {
            let effective_text = migration
                .as_ref()
                .map(|m| m.text.as_str())
                .or(rebased.as_deref())
                .unwrap_or(&self.docs[idx].text);
            let res = encoding::encode_text_bytes(
                effective_text,
                self.docs[idx].encoding,
                self.docs[idx].has_bom,
                self.docs[idx].line_ending,
            );
            let (migrated_pairs, failed_assets, mig_text) = match migration {
                Some(m) => (m.migrated, m.failed, Some(m.text)),
                None => (Vec::new(), Vec::new(), None),
            };
            (res, mig_text.or(rebased), migrated_pairs, failed_assets)
        };

        let bytes = match bytes_res {
            Ok(b) => b,
            Err(EncodeError::Unmappable { encoding }) => {
                if let Some(dir) = new_base
                    && !migrated_pairs.is_empty()
                {
                    crate::assets::rollback_migrated_assets(&migrated_pairs, dir);
                }
                self.pending_utf8_save = Some(PendingUtf8Save {
                    doc_uid: self.docs[idx].uid,
                    path,
                    encoding,
                    after,
                });
                return false;
            }
        };

        match file_io::atomic_write(&path, &bytes) {
            Ok(()) => {
                self.docs[idx].base_dir_hint = None;
                if let Some(new_text) = next_text
                    && new_text != self.docs[idx].text
                {
                    self.docs[idx].text = new_text;
                    self.docs[idx].bump_version();
                    self.docs[idx].find.invalidate();
                }
                self.settings.record_recent_file(&path);
                let new_state = disk_watch::disk_state_after_write(&path, &bytes);
                let saved_uid = self.docs[idx].uid;
                self.docs[idx].path = Some(path);
                self.docs[idx].title_hint = None;
                self.docs[idx].mark_saved();
                self.docs[idx].last_backed_up_version = None;
                self.docs[idx].disk_state = Some(new_state);
                self.docs[idx].external_status = ExternalFileStatus::Synced;
                self.docs[idx].deleted_banner_dismissed = false;
                self.backup.enqueue_delete(saved_uid);
                if let Some(warn) = crate::assets::format_migration_warning(&failed_assets) {
                    self.show_warn_notice(warn);
                }
                true
            }
            Err(e) => {
                if let Some(dir) = new_base
                    && !migrated_pairs.is_empty()
                {
                    crate::assets::rollback_migrated_assets(&migrated_pairs, dir);
                }
                self.error = Some(format!("保存失败：{}\n{e}", path.display()));
                false
            }
        }
    }

    pub(super) fn finish_after_save(&mut self, ctx: &egui::Context, after: AfterSaveAction) {
        match after {
            AfterSaveAction::None => {}
            AfterSaveAction::CloseTab(uid) => {
                if let Some(cur) = self.idx_by_uid(uid) {
                    self.force_close_idx(cur);
                }
            }
            AfterSaveAction::CloseBatch(uids) => {
                if let Some((&first, rest)) = uids.split_first() {
                    if let Some(cur) = self.idx_by_uid(first) {
                        self.force_close_idx(cur);
                    }
                    self.save_and_close_batch(rest);
                }
            }
            AfterSaveAction::Quit(uids) => {
                if let Some((_, rest)) = uids.split_first() {
                    self.save_and_quit(ctx, rest);
                }
            }
        }
    }

    pub(super) fn request_close_tab(&mut self, idx: usize) {
        if idx >= self.docs.len() {
            return;
        }
        if self.docs[idx].dirty {
            self.confirm = Some(ConfirmAction::CloseTab(self.docs[idx].uid));
        } else {
            self.force_close_idx(idx);
        }
    }

    pub(super) fn request_close_batch(&mut self, indices: Vec<usize>) {
        let mut dirty_uids = Vec::new();
        let mut clean_uids = Vec::new();
        for idx in indices {
            if let Some(d) = self.docs.get(idx) {
                if d.dirty {
                    dirty_uids.push(d.uid);
                } else {
                    clean_uids.push(d.uid);
                }
            }
        }
        for uid in clean_uids {
            if let Some(idx) = self.idx_by_uid(uid) {
                self.force_close_idx(idx);
            }
        }
        if !dirty_uids.is_empty() {
            self.confirm = Some(ConfirmAction::CloseBatch(dirty_uids));
        }
    }

    pub(super) fn force_close_idx(&mut self, idx: usize) {
        if idx >= self.docs.len() {
            return;
        }
        let removed = self.docs.remove(idx);
        self.backup.enqueue_delete(removed.uid);
        if let Some(p) = removed.path {
            self.closed_stack.push(p);
        }
        if self.docs.is_empty() {
            if removed.is_welcome {
                self.docs.push(Document::new_empty());
            } else {
                self.docs.push(Document::new_welcome());
            }
            self.active = 0;
        } else if self.active >= self.docs.len() {
            self.active = self.docs.len() - 1;
        } else if idx < self.active {
            self.active -= 1;
        }
    }

    pub(super) fn reopen_closed_tab(&mut self) {
        while let Some(path) = self.closed_stack.pop() {
            if path.is_file() {
                self.open_file(path);
                return;
            }
        }
    }

    pub(super) fn sync_tabs_after_rename(&mut self, old: &Path, new: &Path) {
        let old_clean = winutil::clean_path(old);
        let new_clean = winutil::clean_path(new);
        self.settings.rename_recent(&old_clean, &new_clean);
        for d in &mut self.docs {
            if let Some(p) = &d.path {
                if crate::sidebar::files::paths_eq(p, &old_clean) {
                    d.path = Some(new_clean.clone());
                    if matches!(d.external_status, ExternalFileStatus::Deleted) {
                        d.external_status = ExternalFileStatus::Synced;
                        d.deleted_banner_dismissed = false;
                    }
                    if d.dirty {
                        d.bump_version();
                    }
                } else if let Some(rel) = crate::sidebar::files::strip_path_prefix_ci(p, &old_clean) {
                    d.path = Some(new_clean.join(rel));
                    if matches!(d.external_status, ExternalFileStatus::Deleted) {
                        d.external_status = ExternalFileStatus::Synced;
                        d.deleted_banner_dismissed = false;
                    }
                    if d.dirty {
                        d.bump_version();
                    }
                }
            }
        }
    }

    pub(super) fn sync_tabs_after_delete(&mut self, deleted: &Path) {
        let del_clean = winutil::clean_path(deleted);
        self.settings.delete_recent_prefix(&del_clean);
        let mut to_close = Vec::new();
        for (i, d) in self.docs.iter_mut().enumerate() {
            let affected = d.path.as_ref().is_some_and(|p| {
                crate::sidebar::files::paths_eq(p, &del_clean)
                    || crate::sidebar::files::path_starts_with_ci(p, &del_clean)
            });
            if affected {
                if d.dirty {
                    d.path = None;
                    d.disk_state = None;
                    d.external_status = ExternalFileStatus::Synced;
                    d.deleted_banner_dismissed = false;
                    d.mark_dirty_unmatched();
                    d.bump_version();
                } else {
                    to_close.push(i);
                }
            }
        }
        for idx in to_close.into_iter().rev() {
            let removed = self.docs.remove(idx);
            self.backup.enqueue_delete(removed.uid);
            if self.docs.is_empty() {
                self.docs.push(Document::new_welcome());
                self.active = 0;
            } else if self.active >= self.docs.len() {
                self.active = self.docs.len() - 1;
            } else if idx < self.active {
                self.active -= 1;
            }
        }
    }

    pub(super) fn move_tab(&mut self, from: usize, to: usize) {
        if from >= self.docs.len() || to >= self.docs.len() || from == to {
            return;
        }
        let active_uid = self.docs[self.active].uid;
        let doc = self.docs.remove(from);
        self.docs.insert(to, doc);
        if let Some(new_active) = self.idx_by_uid(active_uid) {
            self.active = new_active;
        }
    }

    pub(super) fn request_quit(&mut self, ctx: &egui::Context) {
        if self.docs.iter().any(|d| d.dirty) {
            self.confirm = Some(ConfirmAction::Quit);
        } else {
            self.allow_close = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    pub(super) fn save_and_close_batch(&mut self, uids: &[u64]) {
        for (i, &uid) in uids.iter().enumerate() {
            if let Some(idx) = self.idx_by_uid(uid) {
                if !self.save_doc_with_continuation(idx, AfterSaveAction::CloseBatch(uids[i..].to_vec())) {
                    return;
                }
                if let Some(cur) = self.idx_by_uid(uid) {
                    self.force_close_idx(cur);
                }
            }
        }
    }

    pub(super) fn save_and_quit(&mut self, ctx: &egui::Context, dirty_uids: &[u64]) {
        for (i, &uid) in dirty_uids.iter().enumerate() {
            if let Some(idx) = self.idx_by_uid(uid)
                && !self.save_doc_with_continuation(idx, AfterSaveAction::Quit(dirty_uids[i..].to_vec()))
            {
                return;
            }
        }
        self.allow_close = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::LineEnding;

    #[test]
    fn disk_roundtrip_preserves_encoding_bom_and_line_ending() {
        let dir = std::env::temp_dir().join(format!("thundermd_app_roundtrip_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let (gbk_crlf, _, _) = encoding_rs::GBK.encode("# 标题\r\n正文\r\n");
        let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
        utf8_bom.extend_from_slice("# 标题\r\n正文\r\n".as_bytes());
        let mut utf16_le = vec![0xFF, 0xFE];
        for u in "# 标题 ⚡\r\n正文\r\n".encode_utf16() {
            utf16_le.extend_from_slice(&u.to_le_bytes());
        }
        let mut utf16_be = vec![0xFE, 0xFF];
        for u in "# 标题 ⚡\n正文\n".encode_utf16() {
            utf16_be.extend_from_slice(&u.to_be_bytes());
        }

        let cases: &[(&str, &[u8], TextEncoding, bool, LineEnding)] = &[
            ("gbk.md", &gbk_crlf, TextEncoding::Gbk, false, LineEnding::CrLf),
            ("utf8_bom.md", &utf8_bom, TextEncoding::Utf8, true, LineEnding::CrLf),
            (
                "utf8_lf.md",
                "# 标题\n正文\n".as_bytes(),
                TextEncoding::Utf8,
                false,
                LineEnding::Lf,
            ),
            ("utf16_le.md", &utf16_le, TextEncoding::Utf16Le, true, LineEnding::CrLf),
            ("utf16_be.md", &utf16_be, TextEncoding::Utf16Be, true, LineEnding::Lf),
        ];

        for &(name, raw, enc, bom, le) in cases {
            let p = dir.join(name);
            std::fs::write(&p, raw).unwrap();
            let doc = match MdApp::read_doc_from_disk(&p) {
                Ok(d) => d,
                Err(_) => panic!("failed to decode {name}"),
            };
            assert_eq!(doc.encoding(), enc, "{name}");
            assert_eq!(doc.has_bom(), bom, "{name}");
            assert_eq!(doc.line_ending(), le, "{name}");
            assert!(!doc.text.contains("\r\n"), "{name} internal text must use LF");

            let out = encoding::encode_text_bytes(&doc.text, doc.encoding(), doc.has_bom(), doc.line_ending()).unwrap();
            file_io::atomic_write(&p, &out).unwrap();
            assert_eq!(std::fs::read(&p).unwrap(), raw, "{name} bytes mismatch after save");
        }

        let new_doc = Document::new_empty();
        assert_eq!(new_doc.encoding(), TextEncoding::Utf8);
        assert!(!new_doc.has_bom());
        assert_eq!(new_doc.line_ending(), LineEnding::Lf);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reload_read_preserves_encoding_bom_and_line_ending() {
        let dir = std::env::temp_dir().join(format!("thundermd_app_reload_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let p = dir.join("gbk_reload.md");
        let (v1, _, _) = encoding_rs::GBK.encode("# 初始标题\r\n第一版\r\n");
        std::fs::write(&p, &v1).unwrap();
        let doc = match MdApp::read_doc_from_disk(&p) {
            Ok(d) => d,
            Err(_) => panic!("failed to read initial GBK file"),
        };
        let state1 = doc.disk_state.expect("disk_state should be populated on read");
        assert_eq!(doc.encoding(), TextEncoding::Gbk);
        assert_eq!(doc.line_ending(), LineEnding::CrLf);

        let (v2, _, _) = encoding_rs::GBK.encode("# 外部修改后标题\r\n第二版内容\r\n");
        std::fs::write(&p, &v2).unwrap();
        let (decoded2, state2) = match MdApp::read_decoded_with_state(&p) {
            Ok(pair) => pair,
            Err(_) => panic!("failed to reload GBK file"),
        };
        assert_eq!(decoded2.encoding, TextEncoding::Gbk);
        assert!(!decoded2.has_bom);
        assert_eq!(decoded2.line_ending, LineEnding::CrLf);
        assert_eq!(decoded2.text, "# 外部修改后标题\n第二版内容\n");
        assert_ne!(state2.content_hash, state1.content_hash);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn classify_open_size_respects_2mb_and_20mb_thresholds() {
        assert_eq!(classify_open_size(0), OpenFileStrategy::Sync);
        assert_eq!(classify_open_size(2 * 1024 * 1024), OpenFileStrategy::Sync);
        assert_eq!(classify_open_size(2 * 1024 * 1024 + 1), OpenFileStrategy::Async);
        assert_eq!(classify_open_size(20 * 1024 * 1024), OpenFileStrategy::Async);
        assert_eq!(
            classify_open_size(20 * 1024 * 1024 + 1),
            OpenFileStrategy::ConfirmThenAsync
        );
    }
}
