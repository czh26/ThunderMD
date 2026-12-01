//! 系统剪贴板读写与图片粘贴落盘（基于 arboard）。

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static PASTE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
pub struct PendingPasteImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub full_path: PathBuf,
    pub md_url: String,
}

/// 从 Windows CF_HTML 数据中截取 `StartFragment` 到 `EndFragment` 之间的 HTML 片段。
///
/// 若输入没有 CF_HTML 头或偏移无效，则依次回退到 `<!--StartFragment-->` 标记和原始字符串。
pub fn extract_cf_html_fragment(raw: &str) -> &str {
    let head = raw.get(..raw.len().min(512)).unwrap_or(raw);
    if head.contains("StartFragment:") {
        let start = parse_cf_offset(head, "StartFragment:");
        let end = parse_cf_offset(head, "EndFragment:");
        if let (Some(s), Some(e)) = (start, end)
            && s <= e
            && e <= raw.len()
            && raw.is_char_boundary(s)
            && raw.is_char_boundary(e)
        {
            return &raw[s..e];
        }
    }

    const START_MARK: &str = "<!--StartFragment-->";
    const END_MARK: &str = "<!--EndFragment-->";
    if let Some(s) = raw.find(START_MARK) {
        let frag_start = s + START_MARK.len();
        if let Some(rel_e) = raw[frag_start..].find(END_MARK) {
            return &raw[frag_start..frag_start + rel_e];
        }
    }

    raw
}

fn parse_cf_offset(head: &str, key: &str) -> Option<usize> {
    let pos = head.find(key)? + key.len();
    let digits: String = head[pos..].chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() { None } else { digits.parse().ok() }
}

pub fn get_html() -> Option<String> {
    let mut cb = arboard::Clipboard::new().ok()?;
    let raw = cb.get().html().ok()?;
    let frag = extract_cf_html_fragment(&raw).trim();
    if frag.is_empty() { None } else { Some(frag.to_string()) }
}

pub fn get_text() -> Option<String> {
    let mut cb = arboard::Clipboard::new().ok()?;
    let text = cb.get().text().ok()?;
    if text.is_empty() { None } else { Some(text) }
}

pub fn set_text(text: &str) -> Result<(), String> {
    let mut cb = arboard::Clipboard::new().map_err(|e| format!("打开剪贴板失败：{e}"))?;
    cb.set_text(text.to_string())
        .map_err(|e| format!("写入剪贴板失败：{e}"))
}

pub fn set_html(html: &str, alt_text: &str) -> Result<(), String> {
    let mut cb = arboard::Clipboard::new().map_err(|e| format!("打开剪贴板失败：{e}"))?;
    cb.set()
        .html(html, Some(alt_text))
        .map_err(|e| format!("写入 HTML 剪贴板失败：{e}"))
}

/// 为 RGBA 像素缓冲区预先分配唯一目标文件名与 Markdown 链接（不做 PNG 编码与写盘）。
pub fn prepare_rgba_image(
    width: usize,
    height: usize,
    rgba: Vec<u8>,
    base_dir: Option<&Path>,
) -> Result<PendingPasteImage, String> {
    let w = u32::try_from(width).map_err(|_| "图片尺寸超出范围".to_string())?;
    let h = u32::try_from(height).map_err(|_| "图片尺寸超出范围".to_string())?;
    let expected = (w as usize)
        .checked_mul(h as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "图片尺寸超出范围".to_string())?;
    if rgba.len() != expected {
        return Err("剪贴板图像字节数与尺寸不匹配".to_string());
    }

    let raw_dir = match base_dir {
        Some(dir) => dir.join("assets"),
        None => crate::assets::temp_assets_dir(),
    };
    let assets_dir = crate::winutil::clean_path(&raw_dir);

    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let (file_name, full_path) = loop {
        let seq = PASTE_SEQ.fetch_add(1, Ordering::Relaxed);
        let name = format!("paste_{ms}_{seq}.png");
        let p = assets_dir.join(&name);
        if !p.exists() {
            break (name, p);
        }
    };

    let md_url = if base_dir.is_some() {
        format!("assets/{file_name}")
    } else {
        crate::assets::percent_encode_md_url(&full_path.to_string_lossy().replace('\\', "/"))
    };
    Ok(PendingPasteImage {
        width: w,
        height: h,
        rgba,
        full_path,
        md_url,
    })
}

/// 在后台线程将待写入图片编码为 PNG 并原子写盘。
pub fn write_pending_rgba_image(pending: PendingPasteImage) -> Result<PathBuf, String> {
    if let Some(parent) = pending.full_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建图片目录失败：{e}"))?;
    }
    let img = image::RgbaImage::from_raw(pending.width, pending.height, pending.rgba)
        .ok_or_else(|| "剪贴板图像字节数与尺寸不匹配".to_string())?;
    let mut png_bytes = Vec::new();
    img.write_to(&mut Cursor::new(&mut png_bytes), image::ImageFormat::Png)
        .map_err(|e| format!("编码粘贴图片失败：{e}"))?;
    crate::file_io::atomic_write(&pending.full_path, &png_bytes).map_err(|e| format!("保存粘贴图片失败：{e}"))?;
    Ok(pending.full_path)
}

/// 将 RGBA 像素缓冲区保存为 PNG 文件，返回 `(完整路径, 用于 Markdown 的图片链接)`。
#[allow(dead_code)]
pub fn save_rgba_image(
    width: usize,
    height: usize,
    rgba: &[u8],
    base_dir: Option<&Path>,
) -> Result<(PathBuf, String), String> {
    let pending = prepare_rgba_image(width, height, rgba.to_vec(), base_dir)?;
    let md_url = pending.md_url.clone();
    let full_path = write_pending_rgba_image(pending)?;
    Ok((full_path, md_url))
}

/// 从剪贴板读取位图并准备待写入路径（不阻塞编码与写盘）。
pub fn get_clipboard_image(base_dir: Option<&Path>) -> Option<PendingPasteImage> {
    let mut cb = arboard::Clipboard::new().ok()?;
    let img = cb.get().image().ok()?;
    prepare_rgba_image(img.width, img.height, img.bytes.into_owned(), base_dir).ok()
}

#[allow(dead_code)]
pub fn get_and_save_image(base_dir: Option<&Path>) -> Option<(PathBuf, String)> {
    let pending = get_clipboard_image(base_dir)?;
    let md_url = pending.md_url.clone();
    let full_path = write_pending_rgba_image(pending).ok()?;
    Some((full_path, md_url))
}

/// 读取剪贴板中的文件路径列表（Windows `CF_HDROP`，如在资源管理器中复制的图片或媒体文件）。
pub fn get_file_list() -> Option<Vec<PathBuf>> {
    let mut cb = arboard::Clipboard::new().ok()?;
    let files = cb.get().file_list().ok()?;
    if files.is_empty() { None } else { Some(files) }
}

/// 将剪贴板文件列表中的图片与音视频原样复制到 `assets/`（或临时目录），返回待插入的 Markdown 文本。
///
/// 直接复制原文件而不经过 RGBA 解码再编码，从而保留 GIF 动画及原始格式。
pub fn stage_clipboard_files(files: &[PathBuf], base_dir: Option<&Path>, temp_dir: &Path) -> Option<String> {
    use crate::assets::{DropFileKind, classify_drop_file, format_asset_markdown, stage_asset_file};

    let mut snippets = Vec::new();
    for p in files {
        if !p.is_file() {
            continue;
        }
        let DropFileKind::Asset(kind) = classify_drop_file(p, false) else {
            continue;
        };
        if let Ok(url) = stage_asset_file(p, base_dir, temp_dir) {
            snippets.push(format_asset_markdown(kind, p, &url));
        }
    }
    (!snippets.is_empty()).then(|| snippets.join("\n"))
}

/// 读取剪贴板中的文件列表（`CF_HDROP`），将其中的图片/音视频原样落盘并生成 Markdown 片段。
pub fn get_and_stage_file_list(base_dir: Option<&Path>) -> Option<String> {
    let files = get_file_list()?;
    stage_clipboard_files(&files, base_dir, &crate::assets::temp_assets_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_cf_html_fragment_header_markers_and_bare() {
        let prefix = "Version:0.9\r\nStartHTML:0000000000\r\nEndHTML:0000000000\r\nStartFragment:0000000000\r\nEndFragment:0000000000\r\n<html><body><!--StartFragment-->";
        let frag = "<p>你好 <b>世界</b></p>";
        let suffix = "<!--EndFragment--></body></html>";
        let start = prefix.len();
        let end = start + frag.len();
        let real = format!(
            "Version:0.9\r\nStartHTML:{:010}\r\nEndHTML:{:010}\r\nStartFragment:{start:010}\r\nEndFragment:{end:010}\r\n<html><body><!--StartFragment-->{frag}{suffix}",
            0,
            start + frag.len() + suffix.len(),
        );
        assert_eq!(extract_cf_html_fragment(&real), frag);

        // 回退到注释标记
        let markers_only = "<html><body><!--StartFragment--><span>片段</span><!--EndFragment--></body></html>";
        assert_eq!(extract_cf_html_fragment(markers_only), "<span>片段</span>");

        // 裸 HTML 直接原样返回
        let bare = "<p>plain</p>";
        assert_eq!(extract_cf_html_fragment(bare), bare);
    }

    #[test]
    fn saves_rgba_image_to_assets_and_returns_relative_url() {
        let tmp = std::env::temp_dir().join(format!("thundermd_clip_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let rgba = [255u8, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255];
        let (path, url) = save_rgba_image(2, 2, &rgba, Some(&tmp)).unwrap();
        assert!(url.starts_with("assets/paste_") && url.ends_with(".png"));
        assert!(path.is_file());
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..4], b"\x89PNG");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn stage_clipboard_files_preserves_raw_gif_and_ignores_non_assets() {
        let root = std::env::temp_dir().join(format!("thundermd_clip_hdrop_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src_dir = root.join("src");
        let doc_dir = root.join("doc");
        let temp_dir = root.join("temp_assets");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&doc_dir).unwrap();

        // 构造包含多帧控制块特征字节的合成 GIF89a 文件，验证不会转码成 PNG
        let gif_bytes = b"GIF89a\x02\x00\x02\x00\x80\x00\x00\xff\x00\x00\x00\x00\x00!\xf9\x04\x04\x0a\x00\x00\x00,\x00\x00\x00\x00\x02\x00\x02\x00\x00\x02\x02\x44\x01\x00!\xf9\x04\x04\x0a\x00\x00\x00;\x00";
        let gif_path = src_dir.join("anim.gif");
        let png_path = src_dir.join("icon.png");
        let txt_path = src_dir.join("note.txt");
        std::fs::write(&gif_path, gif_bytes).unwrap();
        std::fs::write(&png_path, b"\x89PNG\r\n\x1a\n").unwrap();
        std::fs::write(&txt_path, b"hello").unwrap();

        // 1. 仅有非媒体文件时返回 None
        assert_eq!(
            stage_clipboard_files(std::slice::from_ref(&txt_path), Some(&doc_dir), &temp_dir),
            None
        );

        // 2. 已保存文档：复制原 GIF 与 PNG 到 assets/，忽略文本文件，保留原始字节
        let md_saved = stage_clipboard_files(
            &[gif_path.clone(), txt_path.clone(), png_path.clone()],
            Some(&doc_dir),
            &temp_dir,
        )
        .unwrap();
        assert_eq!(md_saved, "![anim](assets/anim.gif)\n![icon](assets/icon.png)");
        assert_eq!(
            std::fs::read(doc_dir.join("assets").join("anim.gif")).unwrap(),
            gif_bytes
        );

        // 3. 未保存文档：复制原 GIF 到 temp_dir，保留原始字节
        let md_unsaved = stage_clipboard_files(&[gif_path], None, &temp_dir).unwrap();
        assert!(md_unsaved.starts_with("![anim](") && md_unsaved.ends_with("/anim.gif)"));
        assert_eq!(std::fs::read(temp_dir.join("anim.gif")).unwrap(), gif_bytes);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn prepare_and_write_pending_rgba_image_generates_unique_names_and_valid_png() {
        let tmp = std::env::temp_dir().join(format!("thundermd_clip_async_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let rgba = vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255];
        let p1 = prepare_rgba_image(2, 2, rgba.clone(), Some(&tmp)).unwrap();
        let p2 = prepare_rgba_image(2, 2, rgba, Some(&tmp)).unwrap();
        assert_ne!(p1.full_path, p2.full_path, "连续准备两张图片的文件名必须唯一");
        assert!(!p1.full_path.exists(), "prepare 阶段不应提前写盘");

        let saved_path = write_pending_rgba_image(p1).unwrap();
        assert!(saved_path.is_file());
        let bytes = std::fs::read(&saved_path).unwrap();
        assert_eq!(&bytes[..4], b"\x89PNG");

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
