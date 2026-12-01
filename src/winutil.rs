//! Windows 平台工具：资源管理器定位、默认程序打开、回收站删除。

use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};

/// 去掉 `canonicalize()` 产生的 `\\?\` 长路径前缀，便于 Explorer 和 Shell API 识别。
pub fn clean_path(path: &Path) -> PathBuf {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let s = abs.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        abs
    }
}

pub(crate) fn to_wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 在 Windows 资源管理器中打开并选中指定文件或目录。
pub fn reveal_in_explorer(path: &Path) {
    let clean = clean_path(path);
    let _ = std::process::Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{}\"", clean.display()))
        .spawn();
}

/// 使用系统默认程序打开文件、目录或 URL。
pub fn open_default(target: &str) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let clean = if Path::new(target).exists() {
        clean_path(Path::new(target)).to_string_lossy().into_owned()
    } else {
        target.to_string()
    };

    let op = to_wide_nul("open");
    let file = to_wide_nul(&clean);
    let ret = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if (ret as isize) <= 32 {
        Err(format!("无法打开：{clean}"))
    } else {
        Ok(())
    }
}

/// 将文件或目录移动到 Windows 回收站（需要调用方先做二次确认）。
#[allow(dead_code)]
pub fn move_to_trash(path: &Path) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, SHFILEOPSTRUCTW, SHFileOperationW,
    };

    let clean = clean_path(path);
    let mut wide: Vec<u16> = clean.as_os_str().encode_wide().collect();
    wide.push(0);
    wide.push(0); // SHFileOperationW 要求双 NUL 结尾

    let mut op = SHFILEOPSTRUCTW {
        hwnd: std::ptr::null_mut(),
        wFunc: FO_DELETE,
        pFrom: wide.as_ptr(),
        pTo: std::ptr::null(),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT) as u16,
        fAnyOperationsAborted: 0,
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: std::ptr::null(),
    };
    let rc = unsafe { SHFileOperationW(&mut op) };
    if rc == 0 && op.fAnyOperationsAborted == 0 {
        Ok(())
    } else {
        Err(format!("移入回收站失败（错误码 {rc}）：{}", clean.display()))
    }
}

/// 在 Windows 11 上通过 DWM 属性恢复无边框窗口圆角与系统阴影；在 Windows 10 或不支持环境返回 `false`。
pub fn try_enable_rounded_corners(wh: &impl raw_window_handle::HasWindowHandle) -> bool {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute};

    let Some(hwnd_raw) = extract_hwnd(wh) else {
        return false;
    };
    let hwnd = hwnd_raw as HWND;
    let pref = DWMWCP_ROUND;
    let hr = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            (&raw const pref).cast(),
            core::mem::size_of_val(&pref) as u32,
        )
    };
    hr == 0
}

/// 从 `HasWindowHandle` 提取 Win32 原生窗口句柄 `HWND`。
pub fn extract_hwnd(wh: &impl raw_window_handle::HasWindowHandle) -> Option<isize> {
    use raw_window_handle::RawWindowHandle;

    let Ok(handle) = wh.window_handle() else {
        return None;
    };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return None;
    };
    Some(win32.hwnd.get())
}

/// 从任意线程异步恢复最小化窗口并尝试将其带到前台。
pub fn restore_and_focus_hwnd(hwnd_raw: isize) {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindowAsync,
    };

    if hwnd_raw == 0 {
        return;
    }
    let hwnd = hwnd_raw as HWND;
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindowAsync(hwnd, SW_RESTORE);
        }
        SetForegroundWindow(hwnd);
        BringWindowToTop(hwnd);
    }
}

/// 在 UI 线程中恢复最小化窗口并激活到前台。
pub fn bring_window_to_front(wh: &impl raw_window_handle::HasWindowHandle) {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow,
    };

    let Some(hwnd_raw) = extract_hwnd(wh) else {
        return;
    };
    if hwnd_raw == 0 {
        return;
    }
    let hwnd = hwnd_raw as HWND;
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        BringWindowToTop(hwnd);
        SetForegroundWindow(hwnd);
    }
}

/// 读取环境变量（优先 `THUNDERMD_<suffix>`，兼容回退旧前缀 `MDPAD_<suffix>`）。
pub fn app_env(suffix: &str) -> Option<String> {
    std::env::var(format!("THUNDERMD_{suffix}"))
        .ok()
        .or_else(|| std::env::var(format!("MDPAD_{suffix}")).ok())
}

/// 读取 OS 字符串环境变量（优先 `THUNDERMD_<suffix>`，兼容回退旧前缀 `MDPAD_<suffix>`）。
pub fn app_env_os(suffix: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(format!("THUNDERMD_{suffix}")).or_else(|| std::env::var_os(format!("MDPAD_{suffix}")))
}
