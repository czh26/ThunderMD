//! PDF 导出与浏览器打印辅助：探测 Microsoft Edge、构造 `file:///` URL、无头渲染 PDF 与临时 HTML 管理。

use crate::winutil;
use std::collections::HashSet;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

const EDGE_APP_PATHS_SUBKEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\msedge.exe";
const EDGE_TIMEOUT: Duration = Duration::from_secs(60);
const PRINT_SCRIPT: &str =
    "<script>window.addEventListener('load', function(){ setTimeout(function(){ window.print(); }, 250); });</script>";
const TEMP_HTML_PREFIX: &str = "thundermd_print_";
const TEMP_PROFILE_PREFIX: &str = "thundermd_edge_profile_";
const TEMP_HTML_STALE_SECS: u64 = 3600;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// 找不到 Edge 时的统一错误提示文案。
pub const EDGE_NOT_FOUND_MESSAGE: &str = "未检测到 Microsoft Edge（msedge.exe），无法直接导出 PDF。\n\
     请先安装 Microsoft Edge，或改用「文件 → 打印…」在系统默认浏览器中打开后选择「另存为 PDF」。";

/// RAII 临时文件清理守卫：离开作用域时自动删除文件（用于 PDF 导出结束后的临时 HTML）。
pub struct TempFileGuard(PathBuf);

impl TempFileGuard {
    pub fn new(path: PathBuf) -> Self {
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// RAII 临时目录清理守卫：离开作用域时自动删除无头 Edge 使用的独立 `--user-data-dir` 配置目录。
struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        for _ in 0..10 {
            if std::fs::remove_dir_all(&self.0).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
    }
}

fn create_temp_edge_profile_dir() -> Result<TempDirGuard, String> {
    let dir = std::env::temp_dir();
    let pid = std::process::id();
    for _ in 0..32 {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("{TEMP_PROFILE_PREFIX}{pid}_{seq}"));
        match std::fs::create_dir(&path) {
            Ok(()) => return Ok(TempDirGuard(path)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("创建 Edge 临时配置目录失败：{}\n{e}", path.display())),
        }
    }
    Err("创建 Edge 临时配置目录失败：重试次数过多".to_string())
}

fn entry_is_stale_for_pid(
    rest: &str,
    entry: &std::fs::DirEntry,
    now: SystemTime,
    is_alive: &impl Fn(u32) -> bool,
) -> bool {
    let pid_dead = rest
        .split('_')
        .next()
        .and_then(|p| p.parse::<u32>().ok())
        .is_some_and(|pid| !is_alive(pid));
    let too_old = entry
        .metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|mtime| now.duration_since(mtime).ok())
        .is_some_and(|age| age.as_secs() >= TEMP_HTML_STALE_SECS);
    pid_dead || too_old
}

/// 清理 `%TEMP%` 目录下已失效的旧 `thundermd_print_*.html` 与 `thundermd_edge_profile_*` 残留。
///
/// 仅删除满足以下任一条件的条目，避免误删仍在打开的打印预览页或运行中的导出配置：
/// 1. 名称中包含已退出的进程 PID；
/// 2. 最后修改时间距今已超过 1 小时。
pub fn cleanup_stale_temp_htmls() {
    cleanup_stale_temp_htmls_in(&std::env::temp_dir(), crate::file_io::is_process_running);
}

fn cleanup_stale_temp_htmls_in(dir: &Path, is_alive: impl Fn(u32) -> bool) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in rd.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if let Some(rest) = name.strip_prefix(TEMP_HTML_PREFIX)
            && rest.ends_with(".html")
        {
            if entry_is_stale_for_pid(rest, &entry, now, &is_alive) {
                let _ = std::fs::remove_file(path);
            }
        } else if let Some(rest) = name.strip_prefix(TEMP_PROFILE_PREFIX)
            && entry.file_type().is_ok_and(|t| t.is_dir())
            && entry_is_stale_for_pid(rest, &entry, now, &is_alive)
        {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

/// 在 `%TEMP%` 下写入唯一命名的临时 HTML 文件并返回路径。
pub fn write_temp_print_html(html: &str) -> Result<PathBuf, String> {
    cleanup_stale_temp_htmls();
    let dir = std::env::temp_dir();
    let pid = std::process::id();
    for _ in 0..32 {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("{TEMP_HTML_PREFIX}{pid}_{seq}.html"));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                use std::io::Write;
                f.write_all(html.as_bytes())
                    .map_err(|e| format!("写入临时 HTML 失败：{}\n{e}", path.display()))?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("创建临时 HTML 失败：{}\n{e}", path.display())),
        }
    }
    Err("创建临时 HTML 失败：无法分配唯一文件名".to_string())
}

/// 在 `</body>` 前注入延迟 250ms 自动触发 `window.print()` 的脚本。
pub fn inject_print_script(html: &str) -> String {
    if let Some(pos) = html.rfind("</body>") {
        let mut out = String::with_capacity(html.len() + PRINT_SCRIPT.len() + 1);
        out.push_str(&html[..pos]);
        out.push_str(PRINT_SCRIPT);
        out.push('\n');
        out.push_str(&html[pos..]);
        out
    } else {
        format!("{html}\n{PRINT_SCRIPT}\n")
    }
}

fn read_registry_edge_app_path(hkey_root: windows_sys::Win32::System::Registry::HKEY) -> Option<String> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, KEY_QUERY_VALUE, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
    };

    let subkey_w = winutil::to_wide_nul(EDGE_APP_PATHS_SUBKEY);
    let mut handle: HKEY = std::ptr::null_mut();
    let rc = unsafe { RegOpenKeyExW(hkey_root, subkey_w.as_ptr(), 0, KEY_QUERY_VALUE, &raw mut handle) };
    if rc != ERROR_SUCCESS || handle.is_null() {
        return None;
    }

    let mut val_type: REG_VALUE_TYPE = 0;
    let mut cb_data: u32 = 0;
    let rc_size = unsafe {
        RegQueryValueExW(
            handle,
            std::ptr::null(),
            std::ptr::null(),
            &raw mut val_type,
            std::ptr::null_mut(),
            &raw mut cb_data,
        )
    };
    if rc_size != ERROR_SUCCESS || (val_type != REG_SZ && val_type != REG_EXPAND_SZ) || cb_data == 0 {
        unsafe { RegCloseKey(handle) };
        return None;
    }

    let u16_len = (cb_data as usize).div_ceil(2);
    let mut buf = vec![0u16; u16_len];
    let mut actual_bytes = (buf.len() * 2) as u32;
    let rc_val = unsafe {
        RegQueryValueExW(
            handle,
            std::ptr::null(),
            std::ptr::null(),
            &raw mut val_type,
            buf.as_mut_ptr().cast(),
            &raw mut actual_bytes,
        )
    };
    unsafe { RegCloseKey(handle) };
    if rc_val != ERROR_SUCCESS || (val_type != REG_SZ && val_type != REG_EXPAND_SZ) {
        return None;
    }
    let chars = (actual_bytes as usize / 2).min(buf.len());
    let slice = &buf[..chars];
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    let s = String::from_utf16_lossy(&slice[..end]);
    let trimmed = s.trim().trim_matches('"').trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// 纯函数：根据注册表候选路径与 `ProgramFiles(x86)` / `ProgramFiles` 环境变量组装去重后的探测列表。
pub fn collect_edge_candidates(
    registry_paths: &[String],
    program_files_x86: Option<&str>,
    program_files: Option<&str>,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    let mut push_unique = |p: PathBuf| {
        let key = p.to_string_lossy().to_ascii_lowercase();
        if !key.is_empty() && seen.insert(key) {
            out.push(p);
        }
    };

    for raw in registry_paths {
        let cleaned = raw.trim().trim_matches('"').trim();
        if !cleaned.is_empty() {
            push_unique(PathBuf::from(cleaned));
        }
    }

    for pf in [program_files_x86, program_files].into_iter().flatten() {
        let trimmed = pf.trim().trim_matches('"').trim();
        if !trimmed.is_empty() {
            push_unique(
                Path::new(trimmed)
                    .join("Microsoft")
                    .join("Edge")
                    .join("Application")
                    .join("msedge.exe"),
            );
        }
    }

    push_unique(PathBuf::from(
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
    ));
    push_unique(PathBuf::from(r"C:\Program Files\Microsoft\Edge\Application\msedge.exe"));

    out
}

/// 纯函数：从候选路径列表中选择第一个满足 `is_file` 的路径。
pub fn pick_existing_edge_path<I, F>(candidates: I, is_file: F) -> Option<PathBuf>
where
    I: IntoIterator<Item = PathBuf>,
    F: Fn(&Path) -> bool,
{
    candidates.into_iter().find(|p| is_file(p))
}

/// 查找本机 Microsoft Edge 可执行文件（优先读取 `HKLM` / `HKCU` 注册表 `App Paths\msedge.exe`，再回退默认安装目录）。
pub fn find_edge_executable() -> Option<PathBuf> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

    let mut reg_paths = Vec::new();
    if let Some(p) = read_registry_edge_app_path(HKEY_LOCAL_MACHINE) {
        reg_paths.push(p);
    }
    if let Some(p) = read_registry_edge_app_path(HKEY_CURRENT_USER) {
        reg_paths.push(p);
    }
    let pf_x86 = std::env::var("ProgramFiles(x86)").ok();
    let pf = std::env::var("ProgramFiles").ok();
    let candidates = collect_edge_candidates(&reg_paths, pf_x86.as_deref(), pf.as_deref());
    pick_existing_edge_path(candidates, |p| p.is_file())
}

fn push_percent_encoded(out: &mut String, s: &str, keep_drive_colon: bool) {
    for (idx, b) in s.as_bytes().iter().enumerate() {
        let is_unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/');
        let is_drive_colon = keep_drive_colon && idx == 1 && *b == b':';
        if is_unreserved || is_drive_colon {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
}

/// 将 Windows 本地路径（或 UNC 路径）编码为浏览器可识别的 `file:///` URL，正确处理空格、中文与盘符。
pub fn path_to_file_url(path: &Path) -> String {
    let clean = winutil::clean_path(path);
    let slash = clean.to_string_lossy().replace('\\', "/");
    if let Some(unc_rest) = slash.strip_prefix("//") {
        let mut out = String::from("file://");
        push_percent_encoded(&mut out, unc_rest, false);
        out
    } else {
        let trimmed = slash.trim_start_matches('/');
        let has_drive =
            trimmed.as_bytes().get(1) == Some(&b':') && trimmed.as_bytes().first().is_some_and(u8::is_ascii_alphabetic);
        let mut out = String::from("file:///");
        push_percent_encoded(&mut out, trimmed, has_drive);
        out
    }
}

/// 调用无头 Microsoft Edge 将本地 HTML 渲染为 PDF（60 秒超时保护）。
pub fn export_html_to_pdf(edge_exe: &Path, html_path: &Path, pdf_path: &Path) -> Result<(), String> {
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    let clean_pdf = winutil::clean_path(pdf_path);
    if let Some(parent) = clean_pdf.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建 PDF 输出目录失败：{}\n{e}", parent.display()))?;
    }

    let file_url = path_to_file_url(html_path);
    let pdf_arg = format!("--print-to-pdf={}", clean_pdf.display());
    // 使用独立的临时 --user-data-dir，避免桌面已有 Edge 运行时无头命令被转交后直接退出
    let _profile_guard = create_temp_edge_profile_dir()?;
    let profile_arg = format!("--user-data-dir={}", _profile_guard.path().display());

    let mut child = Command::new(edge_exe)
        .arg("--headless=new")
        .arg("--disable-gpu")
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--disable-extensions")
        .arg(&profile_arg)
        .arg("--no-pdf-header-footer")
        .arg("--virtual-time-budget=5000")
        .arg(&pdf_arg)
        .arg(&file_url)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("启动 Microsoft Edge 失败：{}\n{e}", edge_exe.display()))?;

    let stderr_handle = child.stderr.take().map(|mut err| {
        std::thread::spawn(move || {
            let mut buf = String::new();
            let _ = err.read_to_string(&mut buf);
            buf
        })
    });

    let deadline = Instant::now() + EDGE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    if let Some(h) = stderr_handle {
                        let _ = h.join();
                    }
                    return Err("导出 PDF 超时（超过 60 秒），已终止 Edge 渲染进程。".to_string());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(h) = stderr_handle {
                    let _ = h.join();
                }
                return Err(format!("等待 Edge 渲染进程失败：{e}"));
            }
        }
    };

    let stderr_text = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default()
        .trim()
        .to_string();

    if !status.success() {
        let detail = if stderr_text.is_empty() {
            format!("退出码 {:?}", status.code())
        } else {
            stderr_text
        };
        return Err(format!("Microsoft Edge 导出 PDF 失败：{detail}"));
    }

    let lockfile = _profile_guard.path().join("lockfile");
    let wait_start = Instant::now();
    let mut saw_activity = lockfile.exists() || clean_pdf.is_file();
    loop {
        let pdf_ready = std::fs::metadata(&clean_pdf).is_ok_and(|m| m.is_file() && m.len() > 0);
        let lock_active = lockfile.exists();
        saw_activity |= pdf_ready || lock_active;
        if pdf_ready && !lock_active {
            break;
        }
        let now = Instant::now();
        if now >= deadline || (!saw_activity && now.duration_since(wait_start) >= Duration::from_secs(3)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }

    let ok = std::fs::metadata(&clean_pdf).is_ok_and(|m| m.is_file() && m.len() > 0);
    if !ok {
        return Err(format!("Edge 未生成有效的 PDF 文件：{}", clean_pdf.display()));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_candidate_collection_and_selection_prefers_first_existing_path() {
        let reg = vec![
            r#" "D:\Missing\msedge.exe" "#.to_string(),
            r"E:\CustomEdge\msedge.exe".to_string(),
        ];
        let candidates = collect_edge_candidates(&reg, Some(r"C:\Program Files (x86)"), Some(r"C:\Program Files"));
        assert_eq!(candidates[0], PathBuf::from(r"D:\Missing\msedge.exe"));
        assert_eq!(candidates[1], PathBuf::from(r"E:\CustomEdge\msedge.exe"));
        assert_eq!(
            candidates[2],
            PathBuf::from(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe")
        );
        assert_eq!(
            candidates[3],
            PathBuf::from(r"C:\Program Files\Microsoft\Edge\Application\msedge.exe")
        );

        let existing = PathBuf::from(r"E:\CustomEdge\msedge.exe");
        let picked = pick_existing_edge_path(candidates.clone(), |p| p == existing);
        assert_eq!(picked, Some(existing));

        let none_picked = pick_existing_edge_path(candidates, |_| false);
        assert_eq!(none_picked, None);
    }

    #[test]
    fn path_to_file_url_encodes_spaces_cjk_and_special_chars_preserving_drive() {
        let p1 = Path::new(r"C:\Users\张三\AppData\Local\Temp\my note #1.html");
        assert_eq!(
            path_to_file_url(p1),
            "file:///C:/Users/%E5%BC%A0%E4%B8%89/AppData/Local/Temp/my%20note%20%231.html"
        );

        let p2 = Path::new(r"\\server\shared folder\文档.html");
        assert_eq!(
            path_to_file_url(p2),
            "file://server/shared%20folder/%E6%96%87%E6%A1%A3.html"
        );
    }

    #[test]
    fn inject_print_script_inserts_before_closing_body() {
        let html = "<!DOCTYPE html><html><body><p>hi</p></body></html>\n";
        let out = inject_print_script(html);
        assert!(out.contains("window.print()"));
        let script_pos = out.find("window.print()").unwrap();
        let body_end = out.find("</body>").unwrap();
        assert!(script_pos < body_end);
    }

    #[test]
    fn cleanup_stale_temp_htmls_removes_dead_pid_and_preserves_live_recent() {
        let dir = std::env::temp_dir().join(format!("thundermd_print_cleanup_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let dead = dir.join("thundermd_print_999991_1.html");
        let live = dir.join(format!("thundermd_print_{}_1.html", std::process::id()));
        let unrelated = dir.join("other.html");
        std::fs::write(&dead, b"dead").unwrap();
        std::fs::write(&live, b"live").unwrap();
        std::fs::write(&unrelated, b"keep").unwrap();

        let live_pid = std::process::id();
        cleanup_stale_temp_htmls_in(&dir, |pid| pid == live_pid);

        assert!(!dead.exists());
        assert!(live.exists());
        assert!(unrelated.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn headless_edge_exports_valid_pdf_and_cleans_temp_html() {
        let Some(edge) = find_edge_executable() else {
            return;
        };
        let md = "# ThunderMD PDF E2E 测试\n\n\
                  包含中文段落、公式 $E = mc^2$ 与表格：\n\n\
                  | 列一 | 列二 |\n|---|---|\n| 数值 | 42 |\n";
        let res = crate::export::export_markdown_with_report(
            md,
            &crate::export::ExportOptions {
                full_document: true,
                theme: crate::theme::ThemeId::ZenHorizon,
                embed_images_base64: true,
                sanitize_raw_html: false,
                base_dir: None,
                sup_sub: false,
                math: true,
                math_mode: crate::settings::ExportMathMode::RawSource,
                fallback_title: "ThunderMD PDF Test".into(),
            },
        );
        let temp_html = {
            let guard = TempFileGuard::new(write_temp_print_html(&res.html).expect("write temp print html"));
            let out_dir = std::env::temp_dir().join(format!("thundermd_pdf_e2e_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&out_dir);
            let out_pdf = out_dir.join("out.pdf");
            export_html_to_pdf(&edge, guard.path(), &out_pdf).expect("Edge headless PDF export should succeed");

            let bytes = std::fs::read(&out_pdf).expect("read exported PDF");
            assert!(bytes.starts_with(b"%PDF-"), "exported file must have %PDF- header");
            assert!(
                bytes.len() > 1024,
                "exported PDF unexpectedly small: {} bytes",
                bytes.len()
            );

            let html_path = guard.path().to_path_buf();
            drop(guard);
            assert!(
                !html_path.exists(),
                "TempFileGuard must delete temporary print HTML on drop"
            );
            let profile_prefix = format!("{TEMP_PROFILE_PREFIX}{}_", std::process::id());
            let leftover_profile = std::fs::read_dir(std::env::temp_dir())
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .any(|e| e.file_name().to_str().is_some_and(|n| n.starts_with(&profile_prefix)));
            assert!(
                !leftover_profile,
                "TempDirGuard must clean up temporary Edge profile dir"
            );
            let _ = std::fs::remove_dir_all(&out_dir);
            html_path
        };
        assert!(!temp_html.exists());
    }
}
