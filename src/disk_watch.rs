//! 外部文件修改与删除检测：磁盘状态快照、纯决策函数与后台异步探测。

use crate::encoding::{self, DecodeError, DecodedText};
use eframe::egui;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::SystemTime;

/// 未发现 mtime/len 变化时，全量哈希校验的最大文件体积（4 MiB）。
const HASH_VERIFY_MAX_BYTES: u64 = 4 * 1024 * 1024;

/// 已打开或已保存文档对应的磁盘状态快照。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskState {
    pub mtime: Option<SystemTime>,
    pub len: u64,
    pub content_hash: u64,
}

/// 文档相对磁盘的外部同步状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ExternalFileStatus {
    #[default]
    Synced,
    Modified {
        disk: DiskState,
    },
    Deleted,
}

/// 单次磁盘探测的纯分类结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskProbe {
    Unchanged { refreshed: Option<DiskState> },
    Modified(DiskState),
    Deleted,
}

/// 检测到外部变化后应采取的动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalChangeAction {
    None {
        refreshed_state: Option<DiskState>,
        clear_external_status: bool,
    },
    AutoReload(DiskState),
    PromptConflict(DiskState),
    MarkDeleted,
}

/// 保存前对磁盘版本的冲突判定结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreSaveDecision {
    Proceed { recreate_deleted: bool },
    ConfirmOverwrite(DiskState),
}

/// 计算字节切片的 64 位内容哈希。
pub fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

/// 根据修改时间与完整字节内容构造 `DiskState`。
pub fn disk_state_from_parts(mtime: Option<SystemTime>, bytes: &[u8]) -> DiskState {
    DiskState {
        mtime,
        len: bytes.len() as u64,
        content_hash: hash_bytes(bytes),
    }
}

/// 写盘成功后立即采集最新元数据并结合已写入字节更新 `DiskState`，避免把自己的保存误判为外部修改。
pub fn disk_state_after_write(path: &Path, written_bytes: &[u8]) -> DiskState {
    let mtime = std::fs::metadata(path).ok().and_then(|m| m.modified().ok());
    disk_state_from_parts(mtime, written_bytes)
}

/// 轻量元数据预检：修改时间或字节长度任一不同即认为磁盘可能已变化。
pub fn metadata_might_have_changed(recorded: &DiskState, mtime: Option<SystemTime>, len: u64) -> bool {
    recorded.mtime != mtime || recorded.len != len
}

/// 纯函数：比对记录状态与当前磁盘状态快照，给出 `DiskProbe`。
pub fn classify_disk_state(recorded: &DiskState, current: Option<DiskState>) -> DiskProbe {
    let Some(cur) = current else {
        return DiskProbe::Deleted;
    };
    if cur.len == recorded.len && cur.content_hash == recorded.content_hash {
        DiskProbe::Unchanged {
            refreshed: (cur.mtime != recorded.mtime).then_some(cur),
        }
    } else {
        DiskProbe::Modified(cur)
    }
}

/// 纯函数：将磁盘探测结果、文档脏标记与自动重载设置映射为 UI/文档动作。
pub fn decide_external_change(probe: DiskProbe, doc_dirty: bool, auto_reload: bool) -> ExternalChangeAction {
    match probe {
        DiskProbe::Unchanged { refreshed } => ExternalChangeAction::None {
            refreshed_state: refreshed,
            clear_external_status: true,
        },
        DiskProbe::Modified(disk) => {
            if !doc_dirty && auto_reload {
                ExternalChangeAction::AutoReload(disk)
            } else {
                ExternalChangeAction::PromptConflict(disk)
            }
        }
        DiskProbe::Deleted => ExternalChangeAction::MarkDeleted,
    }
}

/// 将探测分类映射为保存前决策。
pub fn pre_save_from_probe(probe: DiskProbe) -> PreSaveDecision {
    match probe {
        DiskProbe::Unchanged { .. } => PreSaveDecision::Proceed {
            recreate_deleted: false,
        },
        DiskProbe::Deleted => PreSaveDecision::Proceed { recreate_deleted: true },
        DiskProbe::Modified(disk) => PreSaveDecision::ConfirmOverwrite(disk),
    }
}

/// 纯函数：保存前根据记录状态与当前磁盘状态判定是否可直接写盘或需弹窗确认。
#[allow(dead_code)]
pub fn decide_pre_save(recorded: Option<&DiskState>, current: Option<DiskState>) -> PreSaveDecision {
    let Some(rec) = recorded else {
        return PreSaveDecision::Proceed {
            recreate_deleted: false,
        };
    };
    pre_save_from_probe(classify_disk_state(rec, current))
}

/// 将字节偏移安全钳位到文本范围内并向前回退到合法 UTF-8 字符边界。
pub fn clamp_byte_offset(text: &str, byte_offset: usize) -> usize {
    let mut b = byte_offset.min(text.len());
    while b > 0 && !text.is_char_boundary(b) {
        b -= 1;
    }
    b
}

/// 探测磁盘文件状态。
///
/// - `metadata_only_fast_path == true` 时，若 `mtime` 与 `len` 均未变化则跳过读盘；
/// - `decode_on_modify == true` 且检测到实质修改时，在调用线程（后台线程）顺带完成解码；
/// - 若遇到临时权限/共享锁冲突返回 `None`，避免误判为删除或修改。
pub fn probe_file(
    path: &Path,
    recorded: &DiskState,
    metadata_only_fast_path: bool,
    decode_on_modify: bool,
) -> Option<(DiskProbe, Option<Result<DecodedText, DecodeError>>)> {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Some((DiskProbe::Deleted, None)),
        Err(_) => return None,
    };
    let mut mtime = meta.modified().ok();
    let len = meta.len();

    if metadata_only_fast_path && !metadata_might_have_changed(recorded, mtime, len) {
        return Some((DiskProbe::Unchanged { refreshed: None }, None));
    }
    if !metadata_only_fast_path && !metadata_might_have_changed(recorded, mtime, len) && len > HASH_VERIFY_MAX_BYTES {
        return Some((DiskProbe::Unchanged { refreshed: None }, None));
    }

    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Some((DiskProbe::Deleted, None)),
        Err(_) => return None,
    };
    if bytes.len() as u64 != len
        && let Ok(m2) = std::fs::metadata(path)
    {
        mtime = m2.modified().ok();
    }

    let cur = disk_state_from_parts(mtime, &bytes);
    let probe = classify_disk_state(recorded, Some(cur));
    let decoded = if decode_on_modify && matches!(probe, DiskProbe::Modified(_)) {
        Some(encoding::decode_text_bytes(&bytes))
    } else {
        None
    };
    Some((probe, decoded))
}

/// 保存前即时探测磁盘，决定直接写盘（含删后重建）还是弹窗确认覆盖。
pub fn probe_file_for_pre_save(path: &Path, recorded: Option<&DiskState>) -> PreSaveDecision {
    let Some(rec) = recorded else {
        return PreSaveDecision::Proceed {
            recreate_deleted: false,
        };
    };
    let Some((probe, _)) = probe_file(path, rec, false, false) else {
        return PreSaveDecision::Proceed {
            recreate_deleted: false,
        };
    };
    pre_save_from_probe(probe)
}

/// 发往后台探测线程的检查请求。
#[derive(Clone, Debug)]
pub struct CheckRequest {
    pub doc_uid: u64,
    pub path: PathBuf,
    pub recorded: DiskState,
    pub metadata_only_fast_path: bool,
    pub decode_on_modify: bool,
}

/// 后台探测线程返回的检查结果。
pub struct CheckOutcome {
    pub doc_uid: u64,
    pub path: PathBuf,
    pub checked_against: DiskState,
    pub probe: DiskProbe,
    pub decoded: Option<Result<DecodedText, DecodeError>>,
}

/// 单后台线程文件状态检查器：避免在 UI 线程读取或哈希磁盘文件。
pub struct DiskWatchHub {
    req_tx: mpsc::Sender<CheckRequest>,
    res_rx: mpsc::Receiver<CheckOutcome>,
    in_flight: HashSet<u64>,
    recheck_pending: HashMap<u64, bool>,
}

impl DiskWatchHub {
    pub fn new(ctx: egui::Context) -> Self {
        let (req_tx, req_rx) = mpsc::channel::<CheckRequest>();
        let (res_tx, res_rx) = mpsc::channel::<CheckOutcome>();

        let _ = std::thread::Builder::new()
            .name("thundermd-disk-watch".into())
            .spawn(move || {
                while let Ok(req) = req_rx.recv() {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        probe_file(
                            &req.path,
                            &req.recorded,
                            req.metadata_only_fast_path,
                            req.decode_on_modify,
                        )
                    }));
                    let Some((probe, decoded)) = result.ok().flatten() else {
                        // 临时读写冲突或异常：依然向 UI 回报未变动，让 in_flight 状态释放。
                        let _ = res_tx.send(CheckOutcome {
                            doc_uid: req.doc_uid,
                            path: req.path,
                            checked_against: req.recorded,
                            probe: DiskProbe::Unchanged { refreshed: None },
                            decoded: None,
                        });
                        ctx.request_repaint();
                        continue;
                    };
                    let _ = res_tx.send(CheckOutcome {
                        doc_uid: req.doc_uid,
                        path: req.path,
                        checked_against: req.recorded,
                        probe,
                        decoded,
                    });
                    ctx.request_repaint();
                }
            });

        Self {
            req_tx,
            res_rx,
            in_flight: HashSet::new(),
            recheck_pending: HashMap::new(),
        }
    }

    /// 请求在后台检查指定文档；若同一文档已有检查正在进行，则合并并保留更严格的检查模式。
    pub fn enqueue(&mut self, req: CheckRequest) {
        if self.in_flight.contains(&req.doc_uid) {
            self.recheck_pending
                .entry(req.doc_uid)
                .and_modify(|meta_only| *meta_only &= req.metadata_only_fast_path)
                .or_insert(req.metadata_only_fast_path);
            return;
        }
        let uid = req.doc_uid;
        if self.req_tx.send(req).is_ok() {
            self.in_flight.insert(uid);
        }
    }

    /// 轮询已完成的后台检查，并返回因并发请求被合并而需要补查的 `(doc_uid, metadata_only_fast_path)`。
    pub fn poll(&mut self) -> (Vec<CheckOutcome>, Vec<(u64, bool)>) {
        let mut outcomes = Vec::new();
        let mut rechecks = Vec::new();
        while let Ok(outcome) = self.res_rx.try_recv() {
            let uid = outcome.doc_uid;
            self.in_flight.remove(&uid);
            if let Some(meta_only) = self.recheck_pending.remove(&uid) {
                rechecks.push((uid, meta_only));
            }
            outcomes.push(outcome);
        }
        (outcomes, rechecks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempTestDir(PathBuf);

    impl TempTestDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "thundermd_disk_watch_{name}_{}_{}",
                std::process::id(),
                TEST_SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempTestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn decide_external_change_covers_all_combinations() {
        let t1 = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        let t2 = SystemTime::UNIX_EPOCH + Duration::from_secs(200);
        let modified = DiskState {
            mtime: Some(t2),
            len: 12,
            content_hash: 999,
        };
        let refreshed = DiskState {
            mtime: Some(t1),
            len: 10,
            content_hash: 111,
        };

        // 1. Unchanged（无刷新）
        for dirty in [false, true] {
            for auto_reload in [false, true] {
                assert_eq!(
                    decide_external_change(DiskProbe::Unchanged { refreshed: None }, dirty, auto_reload),
                    ExternalChangeAction::None {
                        refreshed_state: None,
                        clear_external_status: true
                    }
                );
                assert_eq!(
                    decide_external_change(
                        DiskProbe::Unchanged {
                            refreshed: Some(refreshed)
                        },
                        dirty,
                        auto_reload
                    ),
                    ExternalChangeAction::None {
                        refreshed_state: Some(refreshed),
                        clear_external_status: true,
                    }
                );
            }
        }

        // 2. Modified：无未保存修改 + 开启自动重载 -> AutoReload；其余 -> PromptConflict
        assert_eq!(
            decide_external_change(DiskProbe::Modified(modified), false, true),
            ExternalChangeAction::AutoReload(modified)
        );
        assert_eq!(
            decide_external_change(DiskProbe::Modified(modified), false, false),
            ExternalChangeAction::PromptConflict(modified)
        );
        assert_eq!(
            decide_external_change(DiskProbe::Modified(modified), true, true),
            ExternalChangeAction::PromptConflict(modified)
        );
        assert_eq!(
            decide_external_change(DiskProbe::Modified(modified), true, false),
            ExternalChangeAction::PromptConflict(modified)
        );

        // 3. Deleted：无论 dirty / auto_reload 都标记已删除
        for dirty in [false, true] {
            for auto_reload in [false, true] {
                assert_eq!(
                    decide_external_change(DiskProbe::Deleted, dirty, auto_reload),
                    ExternalChangeAction::MarkDeleted
                );
            }
        }
    }

    #[test]
    fn decide_pre_save_covers_all_combinations() {
        let t1 = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(10));
        let t2 = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(20));
        let rec = DiskState {
            mtime: t1,
            len: 5,
            content_hash: 42,
        };

        assert_eq!(
            decide_pre_save(None, None),
            PreSaveDecision::Proceed {
                recreate_deleted: false
            }
        );
        assert_eq!(
            decide_pre_save(None, Some(rec)),
            PreSaveDecision::Proceed {
                recreate_deleted: false
            }
        );
        assert_eq!(
            decide_pre_save(Some(&rec), Some(rec)),
            PreSaveDecision::Proceed {
                recreate_deleted: false
            }
        );
        // mtime 变了但长度与内容哈希不变 -> 仍可直接保存
        let same_content = DiskState { mtime: t2, ..rec };
        assert_eq!(
            decide_pre_save(Some(&rec), Some(same_content)),
            PreSaveDecision::Proceed {
                recreate_deleted: false
            }
        );
        // 磁盘已删除 -> 允许按原路径重建
        assert_eq!(
            decide_pre_save(Some(&rec), None),
            PreSaveDecision::Proceed { recreate_deleted: true }
        );
        // 磁盘内容或长度变化 -> 必须弹窗确认覆盖
        let newer = DiskState {
            mtime: t2,
            len: 8,
            content_hash: 77,
        };
        assert_eq!(
            decide_pre_save(Some(&rec), Some(newer)),
            PreSaveDecision::ConfirmOverwrite(newer)
        );
    }

    #[test]
    fn mtime_changed_with_same_content_hash_does_not_prompt() {
        let dir = TempTestDir::new("same_hash");
        let path = dir.0.join("note.md");
        let body = b"# ThunderMD\n\nhello world\n";
        std::fs::write(&path, body).unwrap();
        let meta1 = std::fs::metadata(&path).unwrap();
        let rec = disk_state_from_parts(meta1.modified().ok(), body);

        // 重写完全相同的字节并显式推进 mtime，模拟“被触碰但内容没变”
        let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        let bumped = SystemTime::now() + Duration::from_secs(10);
        f.set_modified(bumped).unwrap();
        drop(f);

        let (probe, decoded) = probe_file(&path, &rec, true, true).unwrap();
        assert!(decoded.is_none());
        match probe {
            DiskProbe::Unchanged {
                refreshed: Some(new_state),
            } => {
                assert_eq!(new_state.content_hash, rec.content_hash);
                assert_eq!(new_state.len, rec.len);
                assert_ne!(new_state.mtime, rec.mtime);
            }
            other => panic!("expected Unchanged with refreshed mtime, got {other:?}"),
        }

        let action = decide_external_change(probe, true, false);
        assert!(matches!(
            action,
            ExternalChangeAction::None {
                refreshed_state: Some(_),
                clear_external_status: true
            }
        ));
    }

    #[test]
    fn self_save_updates_disk_state_and_avoids_false_trigger() {
        let dir = TempTestDir::new("self_save");
        let path = dir.0.join("doc.md");
        let v1 = b"first draft";
        crate::file_io::atomic_write(&path, v1).unwrap();
        let _state1 = disk_state_after_write(&path, v1);

        // 自己再次保存 v2 并立即刷新 disk_state
        let v2 = b"second draft with more text";
        crate::file_io::atomic_write(&path, v2).unwrap();
        let state2 = disk_state_after_write(&path, v2);

        let (probe_fast, _) = probe_file(&path, &state2, true, true).unwrap();
        assert_eq!(probe_fast, DiskProbe::Unchanged { refreshed: None });
        assert_eq!(
            decide_external_change(probe_fast, false, true),
            ExternalChangeAction::None {
                refreshed_state: None,
                clear_external_status: true
            }
        );
        assert_eq!(
            probe_file_for_pre_save(&path, Some(&state2)),
            PreSaveDecision::Proceed {
                recreate_deleted: false
            }
        );
    }

    #[test]
    fn external_modification_and_deletion_probing() {
        let dir = TempTestDir::new("mod_del");
        let path = dir.0.join("sub").join("watched.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"initial").unwrap();
        let rec = disk_state_after_write(&path, b"initial");

        // 外部修改文件
        std::fs::write(&path, b"modified by notepad").unwrap();
        let (probe_mod, decoded) = probe_file(&path, &rec, false, true).unwrap();
        assert!(matches!(probe_mod, DiskProbe::Modified(_)));
        assert!(decoded.is_some());
        assert!(matches!(
            probe_file_for_pre_save(&path, Some(&rec)),
            PreSaveDecision::ConfirmOverwrite(_)
        ));

        // 外部删除文件
        std::fs::remove_file(&path).unwrap();
        let (probe_del, _) = probe_file(&path, &rec, true, true).unwrap();
        assert_eq!(probe_del, DiskProbe::Deleted);
        assert_eq!(
            decide_external_change(probe_del, false, true),
            ExternalChangeAction::MarkDeleted
        );
        assert_eq!(
            probe_file_for_pre_save(&path, Some(&rec)),
            PreSaveDecision::Proceed { recreate_deleted: true }
        );
    }

    #[test]
    fn clamp_byte_offset_respects_utf8_boundaries() {
        let s = "a中文🚀z";
        assert_eq!(clamp_byte_offset(s, 0), 0);
        assert_eq!(clamp_byte_offset(s, 2), 1); // 落入 "中" 中间 -> 回退到 1
        assert_eq!(clamp_byte_offset(s, 4), 4);
        assert_eq!(clamp_byte_offset(s, 9), 7); // 落入 "🚀" 中间 -> 回退到 7
        assert_eq!(clamp_byte_offset(s, 999), s.len());
    }

    #[test]
    fn disk_watch_hub_async_detects_modify_and_delete() {
        let dir = TempTestDir::new("async_hub");
        let path = dir.0.join("async.md");
        std::fs::write(&path, b"v1").unwrap();
        let rec = disk_state_after_write(&path, b"v1");

        let mut hub = DiskWatchHub::new(egui::Context::default());
        std::fs::write(&path, b"v2-external").unwrap();
        hub.enqueue(CheckRequest {
            doc_uid: 7,
            path: path.clone(),
            recorded: rec,
            metadata_only_fast_path: false,
            decode_on_modify: true,
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut got = None;
        while Instant::now() < deadline {
            let (outcomes, _) = hub.poll();
            if let Some(o) = outcomes.into_iter().next() {
                got = Some(o);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let outcome = got.expect("async disk watch should report modification");
        assert_eq!(outcome.doc_uid, 7);
        assert!(matches!(outcome.probe, DiskProbe::Modified(_)));
        assert_eq!(outcome.decoded.unwrap().unwrap().text, "v2-external");

        // 删除后异步检测应返回 Deleted
        std::fs::remove_file(&path).unwrap();
        hub.enqueue(CheckRequest {
            doc_uid: 7,
            path,
            recorded: rec,
            metadata_only_fast_path: true,
            decode_on_modify: false,
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut got_del = None;
        while Instant::now() < deadline {
            let (outcomes, _) = hub.poll();
            if let Some(o) = outcomes.into_iter().next() {
                got_del = Some(o);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(got_del.unwrap().probe, DiskProbe::Deleted);
    }
}
