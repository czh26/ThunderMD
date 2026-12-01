//! 后台定时快照备份与崩溃残留恢复模块。

use crate::encoding::{self, LineEnding, TextEncoding};
use crate::file_io;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

static SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

/// 返回自动备份目录（`%APPDATA%\ThunderMD\data\backup` 或回退 `%APPDATA%\ThunderMD\backup`，与项目配置目录约定一致）。
pub fn default_backup_dir() -> Option<PathBuf> {
    eframe::storage_dir(crate::app::APP_NAME)
        .or_else(|| std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join(crate::app::APP_NAME)))
        .map(|d| d.join("backup"))
}

/// 生成当前进程内唯一且非零的会话 ID，避免进程退出后 PID 被操作系统复用导致的混淆。
pub fn next_session_id() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let seq = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
    (nanos ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15)) | 1
}

/// 快照元数据（随 `.meta.json` 原子落盘）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotMeta {
    pub uid: u64,
    #[serde(default)]
    pub session_id: u64,
    pub path: Option<PathBuf>,
    pub title: String,
    #[serde(default)]
    pub encoding: TextEncoding,
    #[serde(default)]
    pub has_bom: bool,
    #[serde(default)]
    pub line_ending: LineEnding,
    pub timestamp_unix: u64,
    pub pid: u32,
}

/// 发往后台备份线程的单次快照写入任务。
#[derive(Clone, Debug)]
pub struct SnapshotJob {
    pub meta: SnapshotMeta,
    pub text: String,
}

/// 崩溃快照与磁盘当前文件的比对结论。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskComparison {
    Unnamed,
    FileMissing,
    DiffersFromDisk,
    MatchesDisk,
    DiskUnreadable,
}

impl DiskComparison {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unnamed => "未命名文档",
            Self::FileMissing => "原文件已不存在",
            Self::DiffersFromDisk => "与磁盘文件不同",
            Self::MatchesDisk => "与磁盘文件一致",
            Self::DiskUnreadable => "无法读取磁盘文件",
        }
    }
}

/// 启动时扫描到的可恢复崩溃残留项。
#[derive(Clone, Debug)]
pub struct RecoveryItem {
    pub meta: SnapshotMeta,
    pub text: String,
    pub content_path: PathBuf,
    pub meta_path: PathBuf,
    pub disk_comparison: DiskComparison,
}

fn snapshot_stem(pid: u32, session_id: u64, uid: u64) -> String {
    format!("p{pid}_s{session_id}_u{uid}")
}

fn content_path_for(dir: &Path, pid: u32, session_id: u64, uid: u64) -> PathBuf {
    dir.join(format!("{}.md", snapshot_stem(pid, session_id, uid)))
}

fn meta_path_for(dir: &Path, pid: u32, session_id: u64, uid: u64) -> PathBuf {
    dir.join(format!("{}.meta.json", snapshot_stem(pid, session_id, uid)))
}

fn clean_marker_path(dir: &Path, pid: u32, session_id: u64) -> PathBuf {
    dir.join(format!("clean_p{pid}_s{session_id}.flag"))
}

fn parse_clean_marker_name(name: &str) -> Option<(u32, u64)> {
    let rest = name.strip_prefix("clean_p")?.strip_suffix(".flag")?;
    let (pid_str, sess_str) = rest.split_once("_s")?;
    let pid = pid_str.parse::<u32>().ok()?;
    let session_id = sess_str.parse::<u64>().ok()?;
    Some((pid, session_id))
}

fn parse_snapshot_prefix_pid_session(name: &str) -> Option<(u32, u64)> {
    let rest = name.strip_prefix('p')?;
    let (pid_str, after_pid) = rest.split_once("_s")?;
    let (sess_str, _) = after_pid.split_once("_u")?;
    let pid = pid_str.parse::<u32>().ok()?;
    let session_id = sess_str.parse::<u64>().ok()?;
    Some((pid, session_id))
}

/// 将单份文档快照以“临时文件 + 重命名”方式原子写入备份目录（先写正文，再写元数据）。
pub fn write_snapshot(backup_dir: &Path, job: &SnapshotJob) -> Result<(), String> {
    std::fs::create_dir_all(backup_dir).map_err(|e| format!("创建备份目录失败：{}\n{e}", backup_dir.display()))?;

    let content_path = content_path_for(backup_dir, job.meta.pid, job.meta.session_id, job.meta.uid);
    let meta_path = meta_path_for(backup_dir, job.meta.pid, job.meta.session_id, job.meta.uid);
    let meta_json = serde_json::to_vec_pretty(&job.meta).map_err(|e| format!("序列化快照元数据失败：{e}"))?;

    file_io::atomic_write(&content_path, job.text.as_bytes())?;
    file_io::atomic_write(&meta_path, &meta_json)?;
    Ok(())
}

/// 删除指定内容文件与元数据文件。
pub fn delete_snapshot_files(content_path: &Path, meta_path: &Path) {
    let _ = std::fs::remove_file(meta_path);
    let _ = std::fs::remove_file(content_path);
}

/// 删除指定文档在当前会话中的快照文件。
pub fn delete_doc_snapshot(backup_dir: &Path, pid: u32, session_id: u64, uid: u64) {
    let content_path = content_path_for(backup_dir, pid, session_id, uid);
    let meta_path = meta_path_for(backup_dir, pid, session_id, uid);
    delete_snapshot_files(&content_path, &meta_path);
}

/// 删除指定 `(pid, session_id)` 对应的全部快照文件。
pub fn delete_session_snapshots(backup_dir: &Path, pid: u32, session_id: u64) {
    let Ok(entries) = std::fs::read_dir(backup_dir) else {
        return;
    };
    let prefix = format!("p{pid}_s{session_id}_u");
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(&prefix) && (name.ends_with(".md") || name.ends_with(".meta.json")) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// 写入正常退出标记文件（供下次启动区分“正常退出”与“崩溃/强杀残留”）。
pub fn write_clean_exit_marker(backup_dir: &Path, pid: u32, session_id: u64) -> Result<(), String> {
    std::fs::create_dir_all(backup_dir).map_err(|e| format!("创建备份目录失败：{}\n{e}", backup_dir.display()))?;
    let marker = clean_marker_path(backup_dir, pid, session_id);
    file_io::atomic_write(&marker, b"clean\n")
}

/// 将快照内容及编码信息与磁盘上原路径的当前文件比对。
pub fn compare_snapshot_with_disk(meta: &SnapshotMeta, snapshot_text: &str) -> DiskComparison {
    let Some(path) = meta.path.as_deref() else {
        return DiskComparison::Unnamed;
    };
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return DiskComparison::FileMissing,
        Err(_) => return DiskComparison::DiskUnreadable,
    };

    match encoding::decode_text_bytes(&bytes) {
        Ok(decoded) => {
            if decoded.text == snapshot_text
                && decoded.encoding == meta.encoding
                && decoded.has_bom == meta.has_bom
                && decoded.line_ending == meta.line_ending
            {
                DiskComparison::MatchesDisk
            } else {
                DiskComparison::DiffersFromDisk
            }
        }
        Err(_) => {
            if let Ok(snap_bytes) =
                encoding::encode_text_bytes(snapshot_text, meta.encoding, meta.has_bom, meta.line_ending)
                && snap_bytes == bytes
            {
                DiskComparison::MatchesDisk
            } else {
                DiskComparison::DiffersFromDisk
            }
        }
    }
}

/// 扫描备份目录中的崩溃残留快照（使用真实系统 PID 存活检测）。
pub fn scan_crash_snapshots(backup_dir: &Path, current_pid: u32, current_session_id: u64) -> Vec<RecoveryItem> {
    scan_crash_snapshots_with(backup_dir, current_pid, current_session_id, file_io::is_process_running)
}

/// 扫描备份目录中的崩溃残留快照（可注入进程存活检测，便于测试）。
pub fn scan_crash_snapshots_with<F>(
    backup_dir: &Path,
    current_pid: u32,
    current_session_id: u64,
    is_alive: F,
) -> Vec<RecoveryItem>
where
    F: Fn(u32) -> bool,
{
    let Ok(entries) = std::fs::read_dir(backup_dir) else {
        return Vec::new();
    };

    let mut clean_markers = HashSet::new();
    let mut marker_files: Vec<(u32, u64, PathBuf)> = Vec::new();
    let mut meta_paths = Vec::new();
    let mut md_files = Vec::new();

    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if let Some((pid, sess)) = parse_clean_marker_name(&name_str) {
            clean_markers.insert((pid, sess));
            marker_files.push((pid, sess, path));
        } else if name_str.ends_with(".meta.json") {
            meta_paths.push(path);
        } else if name_str.ends_with(".md") {
            md_files.push(path);
        }
    }

    let mut valid_content_paths = HashSet::new();
    let mut items = Vec::new();

    for meta_path in meta_paths {
        let Ok(raw_meta) = std::fs::read(&meta_path) else {
            continue;
        };
        let Ok(meta) = serde_json::from_slice::<SnapshotMeta>(&raw_meta) else {
            let _ = std::fs::remove_file(&meta_path);
            continue;
        };

        if meta.pid == current_pid && meta.session_id == current_session_id {
            continue;
        }

        // 其他仍在运行中的 ThunderMD 进程所持有的快照绝不能误判为崩溃残留。
        if meta.pid != current_pid && is_alive(meta.pid) {
            continue;
        }

        let companion_md = content_path_for(backup_dir, meta.pid, meta.session_id, meta.uid);
        let fallback_md = meta_path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_suffix(".meta.json"))
            .map(|stem| backup_dir.join(format!("{stem}.md")));
        let content_path = if companion_md.is_file() {
            companion_md
        } else if let Some(fb) = fallback_md.filter(|p| p.is_file()) {
            fb
        } else {
            companion_md
        };

        if clean_markers.contains(&(meta.pid, meta.session_id)) {
            delete_snapshot_files(&content_path, &meta_path);
            continue;
        }

        match std::fs::read_to_string(&content_path) {
            Ok(text) => {
                let disk_comparison = compare_snapshot_with_disk(&meta, &text);
                valid_content_paths.insert(content_path.clone());
                items.push(RecoveryItem {
                    meta,
                    text,
                    content_path,
                    meta_path,
                    disk_comparison,
                });
            }
            Err(_) => {
                delete_snapshot_files(&content_path, &meta_path);
            }
        }
    }

    // 清理没有对应元数据的孤立 `.md` 快照（排除当前会话及仍在运行的外部进程）。
    for md_path in md_files {
        if valid_content_paths.contains(&md_path) {
            continue;
        }
        let Some(name) = md_path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if let Some((pid, sess)) = parse_snapshot_prefix_pid_session(name) {
            if pid == current_pid && sess == current_session_id {
                continue;
            }
            if pid != current_pid && is_alive(pid) {
                continue;
            }
            let _ = std::fs::remove_file(&md_path);
        }
    }

    // 清理已退出进程的过期干净退出标记。
    for (pid, sess, path) in marker_files {
        if pid == current_pid && sess == current_session_id {
            continue;
        }
        if pid != current_pid && is_alive(pid) {
            continue;
        }
        let _ = std::fs::remove_file(path);
    }

    items.sort_by(|a, b| {
        b.meta
            .timestamp_unix
            .cmp(&a.meta.timestamp_unix)
            .then_with(|| a.meta.uid.cmp(&b.meta.uid))
    });
    items
}

/// 将 Unix 时间戳格式化为可读字符串（相对时间 + UTC 年月日时分）。
pub fn format_snapshot_time(timestamp_unix: u64, now_unix: u64) -> String {
    if timestamp_unix == 0 {
        return "未知时间".into();
    }
    let rel = crate::welcome::format_relative_time(timestamp_unix, now_unix);
    let abs = format_utc_minute(timestamp_unix);
    if rel.is_empty() { abs } else { format!("{rel} ({abs})") }
}

fn format_utc_minute(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let hour = sod / 3_600;
    let min = (sod % 3_600) / 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {hour:02}:{min:02} UTC")
}

enum BackupCmd {
    Write(SnapshotJob),
    Delete { uid: u64 },
    ShutdownClean,
}

/// 单后台线程快照管理器：异步写入与清理快照；仅在正常退出 `shutdown_clean` 时清理会话快照并写干净退出标记。
pub struct BackupHub {
    backup_dir: Option<PathBuf>,
    pid: u32,
    session_id: u64,
    tx: Option<mpsc::Sender<BackupCmd>>,
    worker: Option<JoinHandle<()>>,
}

impl BackupHub {
    pub fn new(backup_dir: Option<PathBuf>) -> Self {
        let pid = std::process::id();
        let session_id = next_session_id();
        let Some(dir) = backup_dir.clone() else {
            return Self {
                backup_dir: None,
                pid,
                session_id,
                tx: None,
                worker: None,
            };
        };

        let (tx, rx) = mpsc::channel::<BackupCmd>();
        let worker_dir = dir.clone();
        let worker = std::thread::Builder::new()
            .name("thundermd-backup".into())
            .spawn(move || {
                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        BackupCmd::Write(job) => {
                            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                let _ = write_snapshot(&worker_dir, &job);
                            }));
                        }
                        BackupCmd::Delete { uid } => {
                            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                delete_doc_snapshot(&worker_dir, pid, session_id, uid);
                            }));
                        }
                        BackupCmd::ShutdownClean => {
                            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                delete_session_snapshots(&worker_dir, pid, session_id);
                                let _ = write_clean_exit_marker(&worker_dir, pid, session_id);
                            }));
                            break;
                        }
                    }
                }
            })
            .ok();

        Self {
            backup_dir: Some(dir),
            pid,
            session_id,
            tx: worker.is_some().then_some(tx),
            worker,
        }
    }

    pub fn disabled() -> Self {
        Self {
            backup_dir: None,
            pid: std::process::id(),
            session_id: next_session_id(),
            tx: None,
            worker: None,
        }
    }

    pub fn backup_dir(&self) -> Option<&Path> {
        self.backup_dir.as_deref()
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn session_id(&self) -> u64 {
        self.session_id
    }

    pub fn enqueue_write(&self, mut job: SnapshotJob) {
        let Some(tx) = &self.tx else { return };
        job.meta.pid = self.pid;
        job.meta.session_id = self.session_id;
        let _ = tx.send(BackupCmd::Write(job));
    }

    pub fn enqueue_delete(&self, uid: u64) {
        let Some(tx) = &self.tx else { return };
        let _ = tx.send(BackupCmd::Delete { uid });
    }

    /// 正常退出时调用：通知后台线程清空本会话快照并写入干净退出标记，然后等待线程结束。
    pub fn shutdown_clean(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(BackupCmd::ShutdownClean);
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for BackupHub {
    fn drop(&mut self) {
        // 绝不在 Drop 中写入干净退出标记或删除快照，确保 panic / 异常退出后可由最近一次快照恢复。
        self.tx.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempTestDir(PathBuf);

    impl TempTestDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "thundermd_backup_{name}_{}_{}",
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

    fn make_meta(uid: u64, session_id: u64, pid: u32, path: Option<PathBuf>, title: &str, ts: u64) -> SnapshotMeta {
        SnapshotMeta {
            uid,
            session_id,
            path,
            title: title.to_string(),
            encoding: TextEncoding::Utf8,
            has_bom: false,
            line_ending: LineEnding::Lf,
            timestamp_unix: ts,
            pid,
        }
    }

    #[test]
    fn write_read_and_delete_snapshot_roundtrip() {
        let dir = TempTestDir::new("roundtrip");
        let backup_dir = dir.0.join("backup");

        let mut meta = make_meta(42, 777, 12345, Some(dir.0.join("notes.md")), "notes.md", 1_700_000_123);
        meta.encoding = TextEncoding::Gbk;
        meta.line_ending = LineEnding::CrLf;

        let job = SnapshotJob {
            meta: meta.clone(),
            text: "# 崩溃前未保存\n中文正文内容\n".into(),
        };
        write_snapshot(&backup_dir, &job).unwrap();

        // 目录中不应残留临时文件
        let leftovers: Vec<_> = std::fs::read_dir(&backup_dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".thundermd-tmp"))
            .collect();
        assert!(leftovers.is_empty());

        let items = scan_crash_snapshots_with(&backup_dir, 99999, 888, |_| false);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].meta, meta);
        assert_eq!(items[0].text, "# 崩溃前未保存\n中文正文内容\n");
        assert_eq!(items[0].disk_comparison, DiskComparison::FileMissing);

        delete_doc_snapshot(&backup_dir, 12345, 777, 42);
        let after_delete = scan_crash_snapshots_with(&backup_dir, 99999, 888, |_| false);
        assert!(after_delete.is_empty());
    }

    #[test]
    fn crash_detection_handles_dead_pid_live_pid_clean_marker_and_recycled_pid() {
        let dir = TempTestDir::new("crash_detect");
        let backup_dir = dir.0.join("backup");
        let current_pid = 50_000;
        let current_sess = 9_001;

        let dead_pid = 10_001;
        let live_other_pid = 20_002;
        let clean_dead_pid = 30_003;

        // 1. 死亡进程且无干净退出标记 -> 必须识别为崩溃残留
        write_snapshot(
            &backup_dir,
            &SnapshotJob {
                meta: make_meta(1, 100, dead_pid, None, "未命名", 1_700_000_010),
                text: "crashed unnamed content".into(),
            },
        )
        .unwrap();

        // 2. 存活的其他实例进程且无干净退出标记 -> 绝不能识别为崩溃残留，也不能删除其文件
        write_snapshot(
            &backup_dir,
            &SnapshotJob {
                meta: make_meta(2, 200, live_other_pid, None, "live.md", 1_700_000_020),
                text: "still running elsewhere".into(),
            },
        )
        .unwrap();

        // 3. 已退出进程但有干净退出标记 -> 不是崩溃残留，启动扫描时清理
        write_snapshot(
            &backup_dir,
            &SnapshotJob {
                meta: make_meta(3, 300, clean_dead_pid, None, "clean.md", 1_700_000_030),
                text: "cleanly closed".into(),
            },
        )
        .unwrap();
        write_clean_exit_marker(&backup_dir, clean_dead_pid, 300).unwrap();

        // 4. 同 PID 但不同 session_id（模拟系统复用 PID）且无干净退出标记 -> 必须识别为崩溃残留
        write_snapshot(
            &backup_dir,
            &SnapshotJob {
                meta: make_meta(4, 400, current_pid, None, "recycled_pid.md", 1_700_000_040),
                text: "previous process with same pid".into(),
            },
        )
        .unwrap();

        // 5. 当前进程当前会话自己的快照 -> 跳过且保留
        write_snapshot(
            &backup_dir,
            &SnapshotJob {
                meta: make_meta(5, current_sess, current_pid, None, "current.md", 1_700_000_050),
                text: "current active session".into(),
            },
        )
        .unwrap();

        let items = scan_crash_snapshots_with(&backup_dir, current_pid, current_sess, |pid| pid == live_other_pid);
        assert_eq!(items.len(), 2);
        // 按时间倒序排列：uid 4（recycled_pid）在前，uid 1（dead_pid）在后
        assert_eq!(items[0].meta.uid, 4);
        assert_eq!(items[0].disk_comparison, DiskComparison::Unnamed);
        assert_eq!(items[1].meta.uid, 1);
        assert_eq!(items[1].disk_comparison, DiskComparison::Unnamed);

        // 其他运行中进程的快照文件必须完好保留
        assert!(content_path_for(&backup_dir, live_other_pid, 200, 2).is_file());
        assert!(meta_path_for(&backup_dir, live_other_pid, 200, 2).is_file());
        // 当前会话自己的快照也必须保留
        assert!(content_path_for(&backup_dir, current_pid, current_sess, 5).is_file());
        // 有干净退出标记的旧进程快照与过期标记应被清理
        assert!(!content_path_for(&backup_dir, clean_dead_pid, 300, 3).exists());
        assert!(!meta_path_for(&backup_dir, clean_dead_pid, 300, 3).exists());
        assert!(!clean_marker_path(&backup_dir, clean_dead_pid, 300).exists());
    }

    #[test]
    fn disk_comparison_detects_matches_differs_and_missing() {
        let dir = TempTestDir::new("disk_cmp");
        let existing = dir.0.join("existing.md");
        std::fs::write(&existing, "hello\n").unwrap();

        let meta_same = make_meta(1, 1, 1, Some(existing.clone()), "existing.md", 100);
        assert_eq!(
            compare_snapshot_with_disk(&meta_same, "hello\n"),
            DiskComparison::MatchesDisk
        );
        assert_eq!(
            compare_snapshot_with_disk(&meta_same, "changed\n"),
            DiskComparison::DiffersFromDisk
        );

        // 换行符不同也视为与磁盘不同
        let mut meta_crlf = meta_same.clone();
        meta_crlf.line_ending = LineEnding::CrLf;
        assert_eq!(
            compare_snapshot_with_disk(&meta_crlf, "hello\n"),
            DiskComparison::DiffersFromDisk
        );

        let missing = dir.0.join("deleted.md");
        let meta_missing = make_meta(2, 1, 1, Some(missing), "deleted.md", 100);
        assert_eq!(
            compare_snapshot_with_disk(&meta_missing, "anything"),
            DiskComparison::FileMissing
        );

        let meta_unnamed = make_meta(3, 1, 1, None, "未命名", 100);
        assert_eq!(
            compare_snapshot_with_disk(&meta_unnamed, "anything"),
            DiskComparison::Unnamed
        );
    }

    #[test]
    fn backup_hub_clean_shutdown_vs_unclean_drop() {
        let dir = TempTestDir::new("hub_lifecycle");
        let backup_dir = dir.0.join("backup");

        // 1. 未调用 shutdown_clean 直接 drop（模拟异常退出）：快照保留，可恢复
        let crashed_session;
        {
            let hub = BackupHub::new(Some(backup_dir.clone()));
            crashed_session = hub.session_id();
            hub.enqueue_write(SnapshotJob {
                meta: make_meta(11, crashed_session, hub.pid(), None, "unsaved", 1_700_000_000),
                text: "important unsaved draft".into(),
            });
            // 等待后台线程完成写入
            let target = meta_path_for(&backup_dir, hub.pid(), crashed_session, 11);
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            while !target.is_file() && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(target.is_file(), "snapshot metadata should be written asynchronously");
        }

        let recovered = scan_crash_snapshots_with(&backup_dir, std::process::id(), next_session_id(), |_| false);
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].meta.uid, 11);
        assert_eq!(recovered[0].text, "important unsaved draft");
        delete_snapshot_files(&recovered[0].content_path, &recovered[0].meta_path);

        // 2. 正常退出调用 shutdown_clean：本会话快照被删除，且写入干净退出标记
        let mut clean_hub = BackupHub::new(Some(backup_dir.clone()));
        let clean_sess = clean_hub.session_id();
        clean_hub.enqueue_write(SnapshotJob {
            meta: make_meta(22, clean_sess, clean_hub.pid(), None, "closed_clean", 1_700_000_010),
            text: "should be cleaned on normal exit".into(),
        });
        clean_hub.shutdown_clean();

        assert!(clean_marker_path(&backup_dir, clean_hub.pid(), clean_sess).is_file());
        let after_clean = scan_crash_snapshots_with(&backup_dir, std::process::id(), next_session_id(), |_| false);
        assert!(after_clean.is_empty());
    }
}
