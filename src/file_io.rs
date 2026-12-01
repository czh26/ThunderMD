//! 原子写盘（同目录临时文件 + flush/sync_all + ReplaceFileW/rename）与崩溃残留清理。

use serde::{Deserialize, Serialize};
use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const TMP_SUFFIX: &str = ".thundermd-tmp";
const MANIFEST_FILE_NAME: &str = "pending_tmp_files.json";
const MAX_TMP_BASE_CHARS: usize = 180;

static MANIFEST_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PendingTempEntry {
    path: PathBuf,
    pid: u32,
}

/// 返回遗留临时文件清单路径（与 `eframe` / ThunderMD 配置目录约定一致）。
pub fn default_manifest_path() -> Option<PathBuf> {
    eframe::storage_dir(crate::app::APP_NAME)
        .or_else(|| std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join(crate::app::APP_NAME)))
        .map(|d| d.join(MANIFEST_FILE_NAME))
}

fn make_temp_path(target: &Path, pid: u32, seq: u64) -> PathBuf {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let raw_name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "document".to_string());
    let base: String = raw_name.chars().take(MAX_TMP_BASE_CHARS).collect();
    let tmp_name = if seq == 0 {
        format!(".{base}.{pid}{TMP_SUFFIX}")
    } else {
        format!(".{base}.{pid}.{seq}{TMP_SUFFIX}")
    };
    parent.join(tmp_name)
}

fn read_manifest_unlocked(manifest_path: &Path) -> Vec<PendingTempEntry> {
    let Ok(raw) = std::fs::read_to_string(manifest_path) else {
        return Vec::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

fn write_manifest_unlocked(manifest_path: &Path, entries: &[PendingTempEntry]) {
    if entries.is_empty() {
        let _ = std::fs::remove_file(manifest_path);
        return;
    }
    if let Some(parent) = manifest_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string(entries) {
        let _ = std::fs::write(manifest_path, json.as_bytes());
    }
}

fn register_temp_file(manifest_path: &Path, path: &Path, pid: u32) {
    let _guard = MANIFEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut entries = read_manifest_unlocked(manifest_path);
    if !entries
        .iter()
        .any(|e| e.pid == pid && crate::sidebar::files::paths_eq(&e.path, path))
    {
        entries.push(PendingTempEntry {
            path: path.to_path_buf(),
            pid,
        });
        write_manifest_unlocked(manifest_path, &entries);
    }
}

fn unregister_temp_file(manifest_path: &Path, path: &Path) {
    let _guard = MANIFEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut entries = read_manifest_unlocked(manifest_path);
    let before = entries.len();
    entries.retain(|e| !crate::sidebar::files::paths_eq(&e.path, path));
    if entries.len() != before {
        write_manifest_unlocked(manifest_path, &entries);
    }
}

fn path_to_wide_nul(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

fn replace_file_win32(target: &Path, replacement: &Path) -> std::io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{REPLACEFILE_IGNORE_MERGE_ERRORS, ReplaceFileW};

    let target_w = path_to_wide_nul(target);
    let tmp_w = path_to_wide_nul(replacement);
    let ok = unsafe {
        ReplaceFileW(
            target_w.as_ptr(),
            tmp_w.as_ptr(),
            std::ptr::null(),
            REPLACEFILE_IGNORE_MERGE_ERRORS,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    if ok != 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// 检查指定 PID 的进程是否仍在运行。
pub fn is_process_running(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, GetLastError, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    if pid == 0 {
        return false;
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return unsafe { GetLastError() } == ERROR_ACCESS_DENIED;
    }
    let mut exit_code = 0u32;
    let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) };
    unsafe { CloseHandle(handle) };
    ok != 0 && exit_code == STILL_ACTIVE as u32
}

/// 原子写入文件：先写入同目录临时文件并 `flush` + `sync_all`，再通过 `ReplaceFileW` / `rename` 替换目标。
pub fn atomic_write(target: &Path, bytes: &[u8]) -> Result<(), String> {
    let manifest = default_manifest_path();
    atomic_write_with_manifest(target, manifest.as_deref(), |file| {
        file.write_all(bytes)?;
        file.flush()?;
        file.sync_all()
    })
}

fn atomic_write_with_manifest<F>(target: &Path, manifest_path: Option<&Path>, write_fn: F) -> Result<(), String>
where
    F: FnOnce(&mut std::fs::File) -> std::io::Result<()>,
{
    let pid = std::process::id();
    let mut seq = 0u64;
    let tmp_path = loop {
        let candidate = make_temp_path(target, pid, seq);
        if std::fs::symlink_metadata(&candidate).is_err() {
            break candidate;
        }
        seq += 1;
    };

    if let Some(m) = manifest_path {
        register_temp_file(m, &tmp_path, pid);
    }

    let write_res = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new().write(true).create_new(true).open(&tmp_path)?;
        write_fn(&mut file)
    })();

    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        if let Some(m) = manifest_path {
            unregister_temp_file(m, &tmp_path);
        }
        return Err(format!("写入临时文件失败：{}\n{e}", tmp_path.display()));
    }

    let replace_res = if std::fs::symlink_metadata(target).is_ok() {
        match replace_file_win32(target, &tmp_path) {
            Ok(()) => Ok(()),
            Err(replace_err) => {
                if std::fs::symlink_metadata(&tmp_path).is_ok() {
                    std::fs::rename(&tmp_path, target).map_err(|rename_err| {
                        format!("ReplaceFileW 失败（{replace_err}），回退 rename 也失败：{rename_err}")
                    })
                } else {
                    Err(format!("ReplaceFileW 失败：{replace_err}"))
                }
            }
        }
    } else {
        std::fs::rename(&tmp_path, target).map_err(|e| format!("移动临时文件失败：{e}"))
    };

    if let Err(e) = replace_res {
        let _ = std::fs::remove_file(&tmp_path);
        if let Some(m) = manifest_path {
            unregister_temp_file(m, &tmp_path);
        }
        return Err(e);
    }

    if let Some(m) = manifest_path {
        unregister_temp_file(m, &tmp_path);
    }
    Ok(())
}

fn is_thundermd_temp_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|s| s.ends_with(TMP_SUFFIX))
}

/// 启动时清理清单中记录的、对应进程已退出的遗留 `.thundermd-tmp` 文件。
pub fn cleanup_orphaned_temp_files() {
    let manifest = default_manifest_path();
    cleanup_orphaned_temp_files_in(manifest.as_deref(), is_process_running);
}

fn cleanup_orphaned_temp_files_in<F>(manifest_path: Option<&Path>, is_alive: F)
where
    F: Fn(u32) -> bool,
{
    let Some(manifest_path) = manifest_path else {
        return;
    };
    let _guard = MANIFEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let entries = read_manifest_unlocked(manifest_path);
    if entries.is_empty() {
        return;
    }

    let mut remaining = Vec::with_capacity(entries.len());
    let mut changed = false;
    for entry in entries {
        if is_alive(entry.pid) {
            remaining.push(entry);
            continue;
        }
        if !is_thundermd_temp_file(&entry.path) {
            changed = true;
            continue;
        }
        match std::fs::remove_file(&entry.path) {
            Ok(()) => changed = true,
            Err(e) if e.kind() == ErrorKind::NotFound => changed = true,
            Err(_) => remaining.push(entry),
        }
    }

    if changed {
        write_manifest_unlocked(manifest_path, &remaining);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempTestDir(PathBuf);

    impl TempTestDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "thundermd_file_io_{name}_{}_{}",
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
    fn atomic_write_creates_and_replaces_existing_file_cleanly() {
        let dir = TempTestDir::new("replace");
        let target = dir.0.join("note.md");
        let manifest = dir.0.join(MANIFEST_FILE_NAME);

        // 首次写入（目标不存在，走 rename）
        atomic_write_with_manifest(&target, Some(&manifest), |f| {
            f.write_all(b"first version")?;
            f.flush()?;
            f.sync_all()
        })
        .unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"first version");
        assert!(read_manifest_unlocked(&manifest).is_empty());

        // 覆盖写入（目标已存在，优先 ReplaceFileW）
        atomic_write_with_manifest(&target, Some(&manifest), |f| {
            f.write_all(b"second version")?;
            f.flush()?;
            f.sync_all()
        })
        .unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"second version");
        assert!(read_manifest_unlocked(&manifest).is_empty());

        // 目录中不应残留任何 .thundermd-tmp 文件
        let leftovers: Vec<_> = std::fs::read_dir(&dir.0)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| is_thundermd_temp_file(&e.path()))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn write_failure_keeps_original_intact_and_cleans_temp_and_manifest() {
        let dir = TempTestDir::new("failure");
        let target = dir.0.join("important.md");
        let manifest = dir.0.join(MANIFEST_FILE_NAME);
        std::fs::write(&target, b"original content").unwrap();

        let res = atomic_write_with_manifest(&target, Some(&manifest), |f| {
            f.write_all(b"partial corrupt")?;
            Err(std::io::Error::other("simulated disk full"))
        });
        assert!(res.is_err());

        // 原文件内容必须保持不变
        assert_eq!(std::fs::read(&target).unwrap(), b"original content");
        // 清单记录必须已清理
        assert!(read_manifest_unlocked(&manifest).is_empty());
        // 临时文件必须已删除
        let leftovers: Vec<_> = std::fs::read_dir(&dir.0)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| is_thundermd_temp_file(&e.path()))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn cleanup_removes_dead_pid_temp_files_and_preserves_live_pid_files() {
        let dir = TempTestDir::new("cleanup");
        let manifest = dir.0.join(MANIFEST_FILE_NAME);

        let dead_pid = 999_991u32;
        let live_pid = std::process::id();
        let dead_tmp = dir.0.join(format!(".dead.{dead_pid}{TMP_SUFFIX}"));
        let live_tmp = dir.0.join(format!(".live.{live_pid}{TMP_SUFFIX}"));
        std::fs::write(&dead_tmp, b"orphaned").unwrap();
        std::fs::write(&live_tmp, b"in progress").unwrap();

        register_temp_file(&manifest, &dead_tmp, dead_pid);
        register_temp_file(&manifest, &live_tmp, live_pid);

        cleanup_orphaned_temp_files_in(Some(&manifest), |pid| pid == live_pid);

        assert!(!dead_tmp.exists(), "dead PID temp file should be deleted");
        assert!(live_tmp.exists(), "live PID temp file must not be deleted");

        let remaining = read_manifest_unlocked(&manifest);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].pid, live_pid);
        assert!(crate::sidebar::files::paths_eq(&remaining[0].path, &live_tmp));
    }

    #[test]
    fn process_liveness_check_detects_current_and_nonexistent_pid() {
        assert!(is_process_running(std::process::id()));
        assert!(!is_process_running(0));
        assert!(!is_process_running(u32::MAX));
    }
}
