//! 单实例（单窗口模式）机制：
//! - 通过每用户隔离的命名互斥量 `Local\ThunderMD.SingleInstance.<hash>` 判断是否已有窗口运行；
//! - 次实例将命令行绝对路径（JSON UTF-8 数组）通过命名管道 `\\.\pipe\ThunderMD.<hash>` 转发给主实例并退出；
//! - 主实例后台线程循环接收管道消息，通过 `mpsc` 通知 UI 线程打开标签并恢复/前置窗口。

use crate::winutil;
use eframe::egui;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_BROKEN_PIPE, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_WRITE,
    GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FlushFileBuffers, OPEN_EXISTING, PIPE_ACCESS_INBOUND, ReadFile, WriteFile,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};

const SINGLE_INSTANCE_FLAG_FILE: &str = "single_instance.flag";
const MAX_PIPE_PAYLOAD_BYTES: usize = 1024 * 1024;

pub enum StartupDecision {
    Primary(SingleInstanceHost),
    ForwardedAndExit,
    ProceedStandalone,
}

struct MutexGuard(isize);

impl Drop for MutexGuard {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe {
                CloseHandle(self.0 as HANDLE);
            }
        }
    }
}

pub struct SingleInstanceHost {
    rx: mpsc::Receiver<Vec<PathBuf>>,
    ctx_slot: Arc<OnceLock<egui::Context>>,
    hwnd_slot: Arc<AtomicIsize>,
    _mutex: MutexGuard,
}

impl SingleInstanceHost {
    pub fn attach_context(&self, ctx: egui::Context) {
        let _ = self.ctx_slot.set(ctx);
    }

    pub fn set_hwnd(&self, hwnd: isize) {
        if hwnd != 0 {
            self.hwnd_slot.store(hwnd, Ordering::Relaxed);
        }
    }

    pub fn try_recv(&self) -> Result<Vec<PathBuf>, mpsc::TryRecvError> {
        self.rx.try_recv()
    }
}

fn flag_file_path(app_id: &str) -> Option<PathBuf> {
    eframe::storage_dir(app_id).map(|d| d.join(SINGLE_INSTANCE_FLAG_FILE))
}

fn parse_single_instance_from_ron(ron: &str) -> Option<bool> {
    if ron.contains("single_instance:false") || ron.contains("single_instance: false") {
        Some(false)
    } else if ron.contains("single_instance:true") || ron.contains("single_instance: true") {
        Some(true)
    } else {
        None
    }
}

/// 在进入 `eframe::run_native` 前读取“单窗口模式”偏好（默认 `true`）。
pub fn load_startup_single_instance(app_id: &str) -> bool {
    if let Some(v) = winutil::app_env("SINGLE_INSTANCE") {
        match v.trim().to_ascii_lowercase().as_str() {
            "0" | "false" | "no" => return false,
            "1" | "true" | "yes" => return true,
            _ => {}
        }
    }
    if let Some(flag_p) = flag_file_path(app_id)
        && let Ok(s) = std::fs::read_to_string(flag_p)
    {
        match s.trim() {
            "0" | "false" => return false,
            "1" | "true" => return true,
            _ => {}
        }
    }
    if let Some(data_dir) = eframe::storage_dir(app_id)
        && let Ok(ron) = std::fs::read_to_string(data_dir.join("app.ron"))
        && let Some(v) = parse_single_instance_from_ron(&ron)
    {
        return v;
    }
    true
}

/// 将“单窗口模式”开关写入旁路标记文件，供下次启动前置判断时直接读取。
pub fn save_startup_single_instance(app_id: &str, enabled: bool) {
    let Some(path) = flag_file_path(app_id) else { return };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, if enabled { "1" } else { "0" });
}

/// 跨进程确定性 64 位 FNV-1a 哈希（不使用带随机种子的 `DefaultHasher`）。
fn fnv1a_64(input: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in input.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn user_identity_suffix() -> String {
    let domain = std::env::var("USERDOMAIN").unwrap_or_default();
    let user = std::env::var("USERNAME").unwrap_or_default();
    let id = if !user.is_empty() {
        format!("{domain}\\{user}")
    } else {
        std::env::var("USERPROFILE").unwrap_or_else(|_| "default".to_string())
    };
    format!("{:016x}", fnv1a_64(&id.to_ascii_lowercase()))
}

fn mutex_name() -> String {
    format!(r"Local\ThunderMD.SingleInstance.{}", user_identity_suffix())
}

fn pipe_name() -> String {
    format!(r"\\.\pipe\ThunderMD.{}", user_identity_suffix())
}

fn encode_cli_paths(cli_args: &[PathBuf]) -> Vec<u8> {
    let strings: Vec<String> = cli_args
        .iter()
        .map(|p| winutil::clean_path(p).to_string_lossy().into_owned())
        .collect();
    serde_json::to_vec(&strings).unwrap_or_else(|_| b"[]".to_vec())
}

fn decode_cli_paths(bytes: &[u8]) -> Option<Vec<PathBuf>> {
    let strings: Vec<String> = serde_json::from_slice(bytes).ok()?;
    Some(strings.into_iter().map(PathBuf::from).collect())
}

struct PipeHandleGuard {
    handle: HANDLE,
    connected: bool,
}

impl Drop for PipeHandleGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() && self.handle != INVALID_HANDLE_VALUE {
            unsafe {
                if self.connected {
                    DisconnectNamedPipe(self.handle);
                }
                CloseHandle(self.handle);
            }
        }
    }
}

fn spawn_pipe_server(
    pipe_path: String,
    tx: mpsc::Sender<Vec<PathBuf>>,
    ctx_slot: Arc<OnceLock<egui::Context>>,
    hwnd_slot: Arc<AtomicIsize>,
) {
    std::thread::spawn(move || {
        let pipe_w = winutil::to_wide_nul(&pipe_path);
        loop {
            let iter_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> bool {
                let h = unsafe {
                    CreateNamedPipeW(
                        pipe_w.as_ptr(),
                        PIPE_ACCESS_INBOUND,
                        PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                        PIPE_UNLIMITED_INSTANCES,
                        0,
                        65536,
                        0,
                        std::ptr::null(),
                    )
                };
                if h == INVALID_HANDLE_VALUE || h.is_null() {
                    std::thread::sleep(Duration::from_millis(100));
                    return true;
                }
                let mut guard = PipeHandleGuard {
                    handle: h,
                    connected: false,
                };

                let connected =
                    unsafe { ConnectNamedPipe(h, std::ptr::null_mut()) != 0 || GetLastError() == ERROR_PIPE_CONNECTED };
                if connected {
                    guard.connected = true;
                    let mut payload = Vec::new();
                    let mut chunk = [0u8; 4096];
                    loop {
                        let mut read_bytes: u32 = 0;
                        let ok = unsafe {
                            ReadFile(
                                h,
                                chunk.as_mut_ptr(),
                                chunk.len() as u32,
                                &raw mut read_bytes,
                                std::ptr::null_mut(),
                            )
                        };
                        if ok == 0 {
                            let _ = unsafe { GetLastError() == ERROR_BROKEN_PIPE };
                            break;
                        }
                        if read_bytes == 0 {
                            break;
                        }
                        let take = (read_bytes as usize).min(MAX_PIPE_PAYLOAD_BYTES.saturating_sub(payload.len()));
                        payload.extend_from_slice(&chunk[..take]);
                        if payload.len() >= MAX_PIPE_PAYLOAD_BYTES {
                            break;
                        }
                    }
                    drop(guard);

                    if let Some(paths) = decode_cli_paths(&payload) {
                        if tx.send(paths).is_err() {
                            return false;
                        }
                        let hwnd = hwnd_slot.load(Ordering::Relaxed);
                        if hwnd != 0 {
                            winutil::restore_and_focus_hwnd(hwnd);
                        }
                        if let Some(ctx) = ctx_slot.get() {
                            ctx.request_repaint();
                        }
                    }
                }
                true
            }));
            if matches!(iter_res, Ok(false)) {
                break;
            }
        }
    });
}

fn write_all_pipe(handle: HANDLE, data: &[u8]) -> bool {
    let mut offset = 0usize;
    while offset < data.len() {
        let mut written: u32 = 0;
        let rem = (data.len() - offset).min(u32::MAX as usize) as u32;
        let ok = unsafe {
            WriteFile(
                handle,
                data[offset..].as_ptr(),
                rem,
                &raw mut written,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || written == 0 {
            return false;
        }
        offset += written as usize;
    }
    unsafe {
        FlushFileBuffers(handle);
    }
    true
}

fn send_payload_to_pipe_until(pipe_path: &str, payload: &[u8], timeout: Duration, retry_interval: Duration) -> bool {
    let pipe_w = winutil::to_wide_nul(pipe_path);
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let h = unsafe {
            CreateFileW(
                pipe_w.as_ptr(),
                GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if h != INVALID_HANDLE_VALUE && !h.is_null() {
            let ok = write_all_pipe(h, payload);
            unsafe {
                CloseHandle(h);
            }
            if ok {
                return true;
            }
        } else {
            let err = unsafe { GetLastError() };
            if err == ERROR_PIPE_BUSY {
                let rem_ms = deadline
                    .saturating_duration_since(std::time::Instant::now())
                    .as_millis()
                    .min(200) as u32;
                if rem_ms > 0 {
                    unsafe {
                        WaitNamedPipeW(pipe_w.as_ptr(), rem_ms);
                    }
                    continue;
                }
            }
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return false;
        }
        std::thread::sleep(retry_interval.min(deadline - now));
    }
}

fn send_payload_to_pipe(pipe_path: &str, payload: &[u8]) -> bool {
    send_payload_to_pipe_until(
        pipe_path,
        payload,
        Duration::from_millis(1500),
        Duration::from_millis(100),
    )
}

/// 在启动窗口前判断是否已有主实例：
/// - 首个实例：立刻启动命名管道监听并返回 `StartupDecision::Primary`；
/// - 已有实例：将命令行路径发送给主实例并允许其夺取前台，返回 `StartupDecision::ForwardedAndExit`；
/// - 互斥量创建失败或管道转发全部重试失败：回退 `StartupDecision::ProceedStandalone` 以确保不丢文件。
pub fn acquire_or_forward(cli_args: &[PathBuf]) -> StartupDecision {
    let m_name = mutex_name();
    let m_name_w = winutil::to_wide_nul(&m_name);
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, m_name_w.as_ptr()) };
    if handle.is_null() {
        return StartupDecision::ProceedStandalone;
    }
    let already_exists = unsafe { GetLastError() == ERROR_ALREADY_EXISTS };
    if already_exists {
        unsafe {
            CloseHandle(handle);
            AllowSetForegroundWindow(ASFW_ANY);
        }
        let payload = encode_cli_paths(cli_args);
        if send_payload_to_pipe(&pipe_name(), &payload) {
            return StartupDecision::ForwardedAndExit;
        }
        return StartupDecision::ProceedStandalone;
    }

    let (tx, rx) = mpsc::channel();
    let ctx_slot = Arc::new(OnceLock::new());
    let hwnd_slot = Arc::new(AtomicIsize::new(0));
    spawn_pipe_server(pipe_name(), tx, Arc::clone(&ctx_slot), Arc::clone(&hwnd_slot));
    StartupDecision::Primary(SingleInstanceHost {
        rx,
        ctx_slot,
        hwnd_slot,
        _mutex: MutexGuard(handle as isize),
    })
}

/// 当用户以多窗口模式启动后在设置中重新开启单窗口模式时，尝试认领主实例互斥量并启动管道监听。
pub fn try_claim_host_runtime(ctx: egui::Context, hwnd: Option<isize>) -> Option<SingleInstanceHost> {
    let m_name = mutex_name();
    let m_name_w = winutil::to_wide_nul(&m_name);
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, m_name_w.as_ptr()) };
    if handle.is_null() {
        return None;
    }
    if unsafe { GetLastError() == ERROR_ALREADY_EXISTS } {
        unsafe {
            CloseHandle(handle);
        }
        return None;
    }

    let (tx, rx) = mpsc::channel();
    let ctx_slot = Arc::new(OnceLock::new());
    let _ = ctx_slot.set(ctx);
    let hwnd_slot = Arc::new(AtomicIsize::new(hwnd.unwrap_or(0)));
    spawn_pipe_server(pipe_name(), tx, Arc::clone(&ctx_slot), Arc::clone(&hwnd_slot));
    Some(SingleInstanceHost {
        rx,
        ctx_slot,
        hwnd_slot,
        _mutex: MutexGuard(handle as isize),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv1a_is_deterministic_and_formats_valid_names() {
        assert_eq!(fnv1a_64("domain\\user"), fnv1a_64("domain\\user"));
        assert_ne!(fnv1a_64("domain\\user1"), fnv1a_64("domain\\user2"));
        assert!(mutex_name().starts_with(r"Local\ThunderMD.SingleInstance."));
        assert!(pipe_name().starts_with(r"\\.\pipe\ThunderMD."));
    }

    #[test]
    fn parse_single_instance_ron_handles_missing_true_and_false() {
        assert_eq!(parse_single_instance_from_ron("(mode: Split)"), None);
        assert_eq!(parse_single_instance_from_ron("(single_instance:false)"), Some(false));
        assert_eq!(parse_single_instance_from_ron("(single_instance: false)"), Some(false));
        assert_eq!(parse_single_instance_from_ron("(single_instance:true)"), Some(true));
        assert_eq!(parse_single_instance_from_ron("(single_instance: true)"), Some(true));
    }

    #[test]
    fn named_pipe_roundtrip_delivers_multiple_paths_and_empty_args() {
        let pid = std::process::id();
        let test_pipe = format!(r"\\.\pipe\ThunderMD.UnitTest.{pid}.1");
        let (tx, rx) = mpsc::channel();
        let ctx_slot = Arc::new(OnceLock::new());
        let hwnd_slot = Arc::new(AtomicIsize::new(0));
        spawn_pipe_server(test_pipe.clone(), tx, ctx_slot, hwnd_slot);

        let sent_paths = vec![
            PathBuf::from(r"C:\notes\first.md"),
            PathBuf::from(r"C:\notes\second.md"),
        ];
        let payload = encode_cli_paths(&sent_paths);
        assert!(
            send_payload_to_pipe_until(&test_pipe, &payload, Duration::from_secs(5), Duration::from_millis(20)),
            "应能在 5 秒内连接并发送路径列表"
        );
        let received = rx.recv_timeout(Duration::from_secs(5)).expect("应收到路径列表");
        assert_eq!(received, sent_paths);

        // 空参数数组也应能正常发送以唤醒已有窗口
        let empty_payload = encode_cli_paths(&[]);
        assert!(
            send_payload_to_pipe_until(
                &test_pipe,
                &empty_payload,
                Duration::from_secs(5),
                Duration::from_millis(20),
            ),
            "应能发送空参数唤醒消息"
        );
        let received_empty = rx.recv_timeout(Duration::from_secs(5)).expect("应收到空参数列表");
        assert!(received_empty.is_empty());
    }
}
