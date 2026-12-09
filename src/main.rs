#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")] // release 版不弹出控制台窗口

mod app;
mod assets;
mod backup;
mod clipboard;
mod code_highlight;
mod commands;
mod convert;
mod dialog;
mod disk_watch;
mod document;
mod editor;
mod encoding;
mod export;
mod file_assoc;
mod file_io;
mod find;
mod fonts;
mod format;
mod highlight;
mod html_inline;
mod image_loaders;
mod import;
mod jobs;
mod keymap;
mod manual;
mod markdown;
mod media;
mod palette;
mod pdf_export;
mod preview;
mod scroll_sync;
mod settings;
mod shortcuts_ui;
mod sidebar;
mod single_instance;
mod stats;
mod tabs;
mod textproc;
mod theme;
mod welcome;
mod window_frame;
mod winutil;

use app::{APP_NAME, MdApp};
use eframe::egui;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const CRASH_LOG_MAX_BYTES: usize = 1024 * 1024;

fn load_app_icon() -> std::sync::Arc<egui::IconData> {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png"))
        .expect("embedded assets/icon.png must be a valid PNG");
    std::sync::Arc::new(icon)
}

fn crash_log_path() -> Option<PathBuf> {
    eframe::storage_dir(APP_NAME)
        .or_else(|| std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join(APP_NAME)))
        .map(|d| d.join("crash.log"))
}

fn format_utc_timestamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let hour = sod / 3_600;
    let min = (sod % 3_600) / 60;
    let sec = sod % 60;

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
    format!("{y:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
}

fn format_crash_entry(info: &std::panic::PanicHookInfo<'_>) -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let ts = format_utc_timestamp(secs);
    let msg = if let Some(s) = info.payload().downcast_ref::<&str>() {
        *s
    } else if let Some(s) = info.payload().downcast_ref::<String>() {
        s.as_str()
    } else {
        "未知 panic"
    };
    let loc = info
        .location()
        .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
        .unwrap_or_else(|| "<unknown>".to_string());
    let bt = std::backtrace::Backtrace::force_capture();
    format!(
        "============================================================\n\
         time: {ts}\n\
         version: {}\n\
         location: {loc}\n\
         message: {msg}\n\
         backtrace:\n\
         {bt}\n",
        env!("CARGO_PKG_VERSION"),
    )
}

fn append_crash_log(path: &Path, entry: &str, max_bytes: usize) {
    if max_bytes == 0 {
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let entry_bytes = entry.as_bytes();
    let existing_len = std::fs::metadata(path).map(|m| m.len() as usize).unwrap_or(0);
    if existing_len.saturating_add(entry_bytes.len()) <= max_bytes {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = f.write_all(entry_bytes);
        }
        return;
    }

    let mut buf = std::fs::read(path).unwrap_or_default();
    let old_len = buf.len();
    buf.extend_from_slice(entry_bytes);
    if buf.len() > max_bytes {
        let mut start = buf.len() - max_bytes;
        while start < buf.len() && (buf[start] & 0b1100_0000) == 0b1000_0000 {
            start += 1;
        }
        if start > 0
            && start < old_len
            && let Some(nl_rel) = buf[start..old_len].iter().position(|&b| b == b'\n')
        {
            start += nl_rel + 1;
        }
        let _ = std::fs::write(path, &buf[start..]);
    } else {
        let _ = std::fs::write(path, &buf);
    }
}

fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Some(path) = crash_log_path() {
                let entry = format_crash_entry(info);
                append_crash_log(&path, &entry, CRASH_LOG_MAX_BYTES);
            }
        }));
        default_hook(info);
    }));
}

fn main() -> eframe::Result {
    install_panic_hook();
    let mut size = [1200.0, 800.0];
    let env_w = winutil::app_env("WIDTH");
    let env_h = winutil::app_env("HEIGHT");
    let has_w = env_w.is_some();
    let has_h = env_h.is_some();
    if let Some(w) = env_w {
        size[0] = w.parse().unwrap_or(1200.0);
    }
    if let Some(h) = env_h {
        size[1] = h.parse().unwrap_or(800.0);
    }
    let is_automated = winutil::app_env_os("SCREENSHOT").is_some()
        || matches!(winutil::app_env("BENCH").as_deref(), Some("typing" | "idle"))
        || winutil::app_env("ZOOM").is_some()
        || has_w
        || has_h;
    let mut single_instance_host = None;
    if !is_automated {
        window_frame::migrate_legacy_storage_if_needed(APP_NAME, "MdPad");
        if single_instance::load_startup_single_instance(APP_NAME) {
            let cli_args: Vec<std::path::PathBuf> = std::env::args_os().skip(1).map(std::path::PathBuf::from).collect();
            match single_instance::acquire_or_forward(&cli_args) {
                single_instance::StartupDecision::Primary(host) => {
                    single_instance_host = Some(host);
                }
                single_instance::StartupDecision::ForwardedAndExit => {
                    return Ok(());
                }
                single_instance::StartupDecision::ProceedStandalone => {}
            }
        }
        file_assoc::refresh_exe_path_if_registered();
        file_io::cleanup_orphaned_temp_files();
    }
    let use_system_titlebar = window_frame::load_startup_use_system_titlebar(APP_NAME);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(APP_NAME)
            .with_icon(load_app_icon())
            .with_inner_size(size)
            .with_min_inner_size([480.0, 320.0])
            .with_decorations(use_system_titlebar)
            .with_resizable(true)
            .with_drag_and_drop(true),
        persist_window: !is_automated,
        persistence_path: is_automated.then(|| std::env::temp_dir().join("thundermd_test_isolated.ron")),
        clipboard_shortcuts: false,
        ..Default::default()
    };
    eframe::run_native(
        APP_NAME,
        options,
        Box::new(move |cc| Ok(Box::new(MdApp::new(cc, use_system_titlebar, single_instance_host)))),
    )
}

#[cfg(test)]
mod tests {
    use super::load_app_icon;

    #[test]
    fn embedded_png_icon_is_256x256_frosted_doc_with_yellow_bolt() {
        let icon = load_app_icon();
        assert_eq!(icon.width, 256);
        assert_eq!(icon.height, 256);
        assert_eq!(icon.rgba.len(), 256 * 256 * 4);

        let pixel = |x: usize, y: usize| -> [u8; 4] {
            let off = (y * 256 + x) * 4;
            icon.rgba[off..off + 4].try_into().unwrap()
        };

        assert_eq!(pixel(0, 0), [0, 0, 0, 0]);
        assert_eq!(pixel(255, 0), [0, 0, 0, 0]);
        assert_eq!(pixel(0, 255), [0, 0, 0, 0]);
        assert_eq!(pixel(255, 255), [0, 0, 0, 0]);
        assert_eq!(pixel(215, 22), [0, 0, 0, 0]);

        let paper = pixel(80, 140);
        assert!(
            paper[3] > 180 && paper[3] < 255,
            "paper should be frosted translucent: {paper:?}"
        );
        assert!(
            paper[0] > 210 && paper[1] > 205 && paper[2] > 190,
            "paper should be warm ivory: {paper:?}"
        );

        let bolt = pixel(128, 138);
        assert_eq!(bolt[3], 255, "bolt center should be opaque: {bolt:?}");
        assert!(
            bolt[0] >= 240 && bolt[1] >= 180 && bolt[2] <= 60,
            "bolt center should be warm yellow: {bolt:?}"
        );
    }

    #[test]
    fn embedded_ico_contains_all_expected_sizes_and_valid_payloads() {
        let ico = include_bytes!("../assets/icon.ico");
        assert!(ico.len() > 6 + 16 * 7);
        assert_eq!(&ico[0..6], &[0, 0, 1, 0, 7, 0]);

        let expected_sizes = [16usize, 24, 32, 48, 64, 128, 256];
        let mut parsed_sizes = Vec::with_capacity(expected_sizes.len());

        for i in 0..7 {
            let dir = &ico[6 + i * 16..6 + (i + 1) * 16];
            let width = if dir[0] == 0 { 256 } else { dir[0] as usize };
            let height = if dir[1] == 0 { 256 } else { dir[1] as usize };
            assert_eq!(width, height, "entry {i} should be square");
            parsed_sizes.push(width);

            let bytes_in_res = u32::from_le_bytes(dir[8..12].try_into().unwrap()) as usize;
            let image_offset = u32::from_le_bytes(dir[12..16].try_into().unwrap()) as usize;
            let end = image_offset.checked_add(bytes_in_res).expect("entry range overflow");
            assert!(end <= ico.len(), "entry {i} out of bounds");

            let payload = &ico[image_offset..end];
            if width < 256 {
                assert!(payload.len() >= 40, "DIB header too small for {width}x{width}");
                let bi_size = u32::from_le_bytes(payload[0..4].try_into().unwrap());
                let bi_width = i32::from_le_bytes(payload[4..8].try_into().unwrap());
                let bi_height = i32::from_le_bytes(payload[8..12].try_into().unwrap());
                let bi_planes = u16::from_le_bytes(payload[12..14].try_into().unwrap());
                let bi_bit_count = u16::from_le_bytes(payload[14..16].try_into().unwrap());
                assert_eq!(bi_size, 40);
                assert_eq!(bi_width, width as i32);
                assert_eq!(bi_height, (width * 2) as i32);
                assert_eq!(bi_planes, 1);
                assert_eq!(bi_bit_count, 32);
            } else {
                assert!(payload.starts_with(b"\x89PNG\r\n\x1a\n"), "256x256 entry must be PNG");
            }
        }

        assert_eq!(parsed_sizes, expected_sizes);
    }

    #[test]
    fn format_utc_timestamp_handles_epoch_and_leap_day() {
        assert_eq!(super::format_utc_timestamp(0), "1970-01-01T00:00:00Z");
        // 2024-02-29T12:34:56Z = 19782 days * 86400 + 12*3600 + 34*60 + 56
        let secs = 19_782 * 86_400 + 12 * 3_600 + 34 * 60 + 56;
        assert_eq!(super::format_utc_timestamp(secs), "2024-02-29T12:34:56Z");
    }

    #[test]
    fn append_crash_log_creates_dir_appends_and_truncates_old_content() {
        let root = std::env::temp_dir().join(format!("thundermd_crash_log_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let log_path = root.join("nested").join("crash.log");

        super::append_crash_log(&log_path, "第1条崩溃日志\n", 120);
        super::append_crash_log(&log_path, "第2条崩溃日志\n", 120);
        let content1 = std::fs::read_to_string(&log_path).unwrap();
        assert!(content1.contains("第1条崩溃日志"));
        assert!(content1.contains("第2条崩溃日志"));

        // 超过 max_bytes=48 时应截断旧内容，同时保留最新条目并保持有效 UTF-8
        super::append_crash_log(&log_path, "第3条最新日志\n", 48);
        let bytes = std::fs::read(&log_path).unwrap();
        assert!(bytes.len() <= 48, "日志体积超出上限：{}", bytes.len());
        let content2 = std::str::from_utf8(&bytes).expect("截断后必须保持有效 UTF-8");
        assert!(content2.contains("第3条最新日志"));
        assert!(!content2.contains("第1条崩溃日志"));

        let _ = std::fs::remove_dir_all(&root);
    }
}
