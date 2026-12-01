//! 临时图片/媒体迁移（D7）与拖放/剪贴板附件分类、落盘与路径改写（B6/B8）。

use crate::html_inline::{MediaKind, decode_basic_entities, detect_media_kind};
use crate::sidebar::files::{path_starts_with_ci, paths_eq};
use crate::{markdown, textproc, winutil};
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AssetKind {
    Image,
    Video,
    Audio,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DropFileKind {
    Directory,
    Html,
    Asset(AssetKind),
    TextDocument,
    Unsupported,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MigrationReport {
    pub text: String,
    pub migrated: Vec<(PathBuf, PathBuf)>,
    pub failed: Vec<String>,
}

/// 返回未保存文档粘贴/拖放图片使用的系统临时目录（`%TEMP%\thundermd_assets`）。
pub fn temp_assets_dir() -> PathBuf {
    winutil::clean_path(&std::env::temp_dir().join("thundermd_assets"))
}

/// 对 Markdown 链接中的保留字符做 percent 编码，保留 `/`、`:` 与中文等非 ASCII 字符可读性。
pub fn percent_encode_md_url(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '%' => out.push_str("%25"),
            ' ' => out.push_str("%20"),
            '(' => out.push_str("%28"),
            ')' => out.push_str("%29"),
            '<' => out.push_str("%3C"),
            '>' => out.push_str("%3E"),
            '#' => out.push_str("%23"),
            '?' => out.push_str("%3F"),
            '"' => out.push_str("%22"),
            '\'' => out.push_str("%27"),
            _ => out.push(ch),
        }
    }
    out
}

/// 在 `dir` 中生成不与现有文件冲突的目标文件名与完整路径，重名时自动追加 `_1`、`_2`...。
pub fn unique_dest_path(dir: &Path, file_name: &str) -> (String, PathBuf) {
    let base_name = if file_name.trim().is_empty() {
        "asset"
    } else {
        file_name
    };
    let first = dir.join(base_name);
    if std::fs::symlink_metadata(&first).is_err() {
        return (base_name.to_string(), first);
    }

    let p = Path::new(base_name);
    let stem = p
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(base_name);
    let ext = p.extension().and_then(|e| e.to_str()).filter(|e| !e.is_empty());

    let mut idx = 1u32;
    loop {
        let candidate_name = match ext {
            Some(e) => format!("{stem}_{idx}.{e}"),
            None => format!("{stem}_{idx}"),
        };
        let candidate = dir.join(&candidate_name);
        if std::fs::symlink_metadata(&candidate).is_err() {
            return (candidate_name, candidate);
        }
        idx += 1;
    }
}

fn component_eq_ci(a: Component<'_>, b: Component<'_>) -> bool {
    match (a, b) {
        (Component::Prefix(pa), Component::Prefix(pb)) => pa
            .as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&pb.as_os_str().to_string_lossy()),
        (Component::RootDir, Component::RootDir)
        | (Component::CurDir, Component::CurDir)
        | (Component::ParentDir, Component::ParentDir) => true,
        (Component::Normal(na), Component::Normal(nb)) => {
            na.to_string_lossy().eq_ignore_ascii_case(&nb.to_string_lossy())
        }
        _ => false,
    }
}

/// 计算 `target` 相对于 `base` 的 POSIX 斜杠相对路径（Windows 盘符与目录名大小写不敏感）。
pub fn relative_path_ci(target: &Path, base: &Path) -> String {
    let target_clean = winutil::clean_path(target);
    let base_clean = winutil::clean_path(base);
    let t_comps: Vec<Component<'_>> = target_clean.components().collect();
    let b_comps: Vec<Component<'_>> = base_clean.components().collect();
    let common = t_comps
        .iter()
        .zip(&b_comps)
        .take_while(|(a, b)| component_eq_ci(**a, **b))
        .count();
    if common == 0 {
        return target_clean.to_string_lossy().replace('\\', "/");
    }
    let mut parts: Vec<String> = Vec::new();
    for c in &b_comps[common..] {
        if matches!(c, Component::Normal(_)) {
            parts.push("..".to_string());
        }
    }
    for c in &t_comps[common..] {
        parts.push(c.as_os_str().to_string_lossy().into_owned());
    }
    if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}

fn is_strictly_inside(path: &Path, dir: &Path, dir_canon: Option<&Path>) -> bool {
    let clean_p = winutil::clean_path(path);
    let clean_d = winutil::clean_path(dir);
    if path_starts_with_ci(&clean_p, &clean_d) && !paths_eq(&clean_p, &clean_d) {
        return true;
    }
    if let Some(dc) = dir_canon {
        let p_canon = std::fs::canonicalize(&clean_p)
            .ok()
            .or_else(|| {
                let parent = clean_p.parent()?;
                let name = clean_p.file_name()?;
                std::fs::canonicalize(parent).ok().map(|cp| cp.join(name))
            })
            .map(|p| winutil::clean_path(&p));
        if let Some(pc) = p_canon {
            return path_starts_with_ci(&pc, dc) && !paths_eq(&pc, dc);
        }
    }
    false
}

fn move_file_with_fallback(src: &Path, dst: &Path) -> Result<(), String> {
    if !src.is_file() {
        return Err("源文件不存在".to_string());
    }
    if std::fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    std::fs::copy(src, dst).map_err(|e| {
        let _ = std::fs::remove_file(dst);
        format!("移动文件失败：{e}")
    })?;
    let _ = std::fs::remove_file(src);
    Ok(())
}

fn strip_file_scheme(raw: &str) -> &str {
    let Some(prefix) = raw.get(..7) else {
        return raw;
    };
    if !prefix.eq_ignore_ascii_case("file://") {
        return raw;
    }
    let rest = &raw[7..];
    if let Some(after_slash) = rest.strip_prefix('/') {
        let bytes = after_slash.as_bytes();
        if bytes.first().is_some_and(u8::is_ascii_alphabetic) && bytes.get(1) == Some(&b':') {
            return after_slash;
        }
        if after_slash.starts_with('/') {
            return rest;
        }
    } else if let Some(after_host) = rest
        .get(..10)
        .filter(|p| p.eq_ignore_ascii_case("localhost/"))
        .map(|_| &rest[10..])
    {
        let bytes = after_host.as_bytes();
        if bytes.first().is_some_and(u8::is_ascii_alphabetic) && bytes.get(1) == Some(&b':') {
            return after_host;
        }
    }
    rest
}

fn resolve_temp_asset_path(
    raw_url: &str,
    is_html: bool,
    temp_clean: &Path,
    temp_canon: Option<&Path>,
    assets_dir: &Path,
) -> Option<PathBuf> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return None;
    }
    let entity_decoded = if is_html {
        decode_basic_entities(trimmed)
    } else {
        trimmed.to_string()
    };
    let s = entity_decoded.trim();
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("data:")
        || lower.starts_with("bytes://")
        || lower.starts_with("mailto:")
        || lower.starts_with('#')
    {
        return None;
    }

    let stripped = strip_file_scheme(s);
    let decoded = markdown::percent_decode(stripped);
    let chosen = if Path::new(&decoded).exists() || !stripped.contains('%') {
        decoded
    } else if Path::new(stripped).is_absolute() && Path::new(stripped).exists() {
        stripped.to_string()
    } else {
        decoded
    };

    let p = Path::new(&chosen);
    if !p.is_absolute() {
        return None;
    }
    let clean = winutil::clean_path(p);
    if !is_strictly_inside(&clean, temp_clean, temp_canon) || path_starts_with_ci(&clean, assets_dir) {
        return None;
    }
    Some(clean)
}

/// 将 Markdown 文档中所有指向默认临时图片目录的引用迁移到 `<new_base>/assets/`。
pub fn migrate_temp_assets_default(md: &str, new_base: &Path) -> MigrationReport {
    migrate_temp_assets(md, &temp_assets_dir(), new_base)
}

struct Migrator<'a> {
    temp_clean: &'a Path,
    temp_canon: Option<&'a Path>,
    assets_dir: &'a Path,
    assets_dir_created: bool,
    mapped: HashMap<String, String>,
    migrated: Vec<(PathBuf, PathBuf)>,
    failed_keys: HashSet<String>,
    failed: Vec<String>,
}

impl<'a> Migrator<'a> {
    fn try_migrate_url(&mut self, raw_url: &str, is_html: bool) -> Option<String> {
        let src_clean = resolve_temp_asset_path(raw_url, is_html, self.temp_clean, self.temp_canon, self.assets_dir)?;
        let key = src_clean.to_string_lossy().to_ascii_lowercase();
        if let Some(existing_url) = self.mapped.get(&key) {
            return Some(existing_url.clone());
        }

        let file_name = src_clean
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "asset".to_string());

        if !src_clean.is_file() {
            if self.failed_keys.insert(key) {
                self.failed.push(file_name);
            }
            return None;
        }

        if !self.assets_dir_created {
            if std::fs::create_dir_all(self.assets_dir).is_err() {
                if self.failed_keys.insert(key) {
                    self.failed.push(file_name);
                }
                return None;
            }
            self.assets_dir_created = true;
        }

        let (dest_name, dest_path) = unique_dest_path(self.assets_dir, &file_name);
        match move_file_with_fallback(&src_clean, &dest_path) {
            Ok(()) => {
                let rel_url = percent_encode_md_url(&format!("assets/{dest_name}"));
                self.mapped.insert(key, rel_url.clone());
                self.migrated.push((src_clean, dest_path));
                Some(rel_url)
            }
            Err(_) => {
                if self.failed_keys.insert(key) {
                    self.failed.push(file_name);
                }
                None
            }
        }
    }
}

/// 将 Markdown 文档中所有指向 `temp_dir` 的本地图片/媒体引用移动到 `<new_base>/assets/`，
/// 重名自动加序号，并改写为相对路径 `assets/...`；移动失败时保留原引用并记录失败文件名。
pub fn migrate_temp_assets(md: &str, temp_dir: &Path, new_base: &Path) -> MigrationReport {
    let temp_clean = winutil::clean_path(temp_dir);
    let temp_canon = std::fs::canonicalize(&temp_clean).ok().map(|p| winutil::clean_path(&p));
    let new_base_clean = winutil::clean_path(new_base);
    let assets_dir = new_base_clean.join("assets");

    let mut migrator = Migrator {
        temp_clean: &temp_clean,
        temp_canon: temp_canon.as_deref(),
        assets_dir: &assets_dir,
        assets_dir_created: false,
        mapped: HashMap::new(),
        migrated: Vec::new(),
        failed_keys: HashSet::new(),
        failed: Vec::new(),
    };

    let rewritten = rewrite_markdown_and_html_refs(md, &mut migrator);
    MigrationReport {
        text: rewritten,
        migrated: migrator.migrated,
        failed: migrator.failed,
    }
}

/// 若文档写入失败，回滚本次保存已经迁移出的临时文件，避免未保存文档中的旧引用失效。
pub fn rollback_migrated_assets(migrated: &[(PathBuf, PathBuf)], new_base: &Path) {
    for (src, dst) in migrated.iter().rev() {
        if dst.exists() {
            if !src.exists() {
                if let Some(parent) = src.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = move_file_with_fallback(dst, src);
            } else {
                let _ = std::fs::remove_file(dst);
            }
        }
    }
    let _ = std::fs::remove_dir(winutil::clean_path(new_base).join("assets"));
}

/// 格式化临时图片迁移失败提示。
pub fn format_migration_warning(failed: &[String]) -> Option<String> {
    if failed.is_empty() {
        return None;
    }
    const MAX_LISTED: usize = 5;
    let listed: Vec<&str> = failed.iter().take(MAX_LISTED).map(String::as_str).collect();
    let suffix = if failed.len() > MAX_LISTED { " 等" } else { "" };
    Some(format!(
        "已保存，但有 {} 个临时图片/媒体未能迁移（已保留原路径）：{}{}",
        failed.len(),
        listed.join("、"),
        suffix
    ))
}

fn detect_fence_open(line: &str) -> Option<(char, usize)> {
    let trimmed = line.trim_start_matches([' ', '\t']);
    let ch = trimmed.chars().next().filter(|&c| c == '`' || c == '~')?;
    let count = trimmed.chars().take_while(|&c| c == ch).count();
    if count < 3 {
        return None;
    }
    if ch == '`' && trimmed[count..].contains('`') {
        return None;
    }
    Some((ch, count))
}

fn is_fence_close(line: &str, ch: char, open_len: usize) -> bool {
    let trimmed = line.trim_start_matches([' ', '\t']);
    let count = trimmed.chars().take_while(|&c| c == ch).count();
    count >= open_len && trimmed[count..].trim().is_empty()
}

fn find_inline_code_end(md: &str, start: usize, ticks: usize) -> Option<usize> {
    let bytes = md.as_bytes();
    let mut pos = start + ticks;
    while pos < bytes.len() {
        if bytes[pos] == b'\n' && bytes.get(pos + 1) == Some(&b'\n') {
            return None;
        }
        if bytes[pos] == b'`' {
            let run = bytes[pos..].iter().take_while(|&&b| b == b'`').count();
            if run == ticks {
                return Some(pos + run);
            }
            pos += run;
        } else {
            pos += 1;
        }
    }
    None
}

fn parse_markdown_image_at(md: &str, start: usize, migrator: &mut Migrator<'_>) -> Option<(usize, String)> {
    let bytes = md.as_bytes();
    if bytes.get(start) != Some(&b'!') || bytes.get(start + 1) != Some(&b'[') {
        return None;
    }

    // 扫描 alt 文本直到匹配的 `]`
    let mut pos = start + 2;
    let mut bracket_depth = 1usize;
    while pos < bytes.len() {
        let b = bytes[pos];
        if b == b'\\' && pos + 1 < bytes.len() {
            pos += 2;
            continue;
        }
        if b == b'\n' && bytes.get(pos + 1) == Some(&b'\n') {
            return None;
        }
        if b == b'[' {
            bracket_depth += 1;
        } else if b == b']' {
            bracket_depth -= 1;
            if bracket_depth == 0 {
                pos += 1;
                break;
            }
        }
        pos += 1;
    }
    if bracket_depth != 0 || bytes.get(pos) != Some(&b'(') {
        return None;
    }

    let dest_open = pos;
    let prefix = &md[start..=dest_open];
    let mut cur = dest_open + 1;
    while cur < bytes.len() && matches!(bytes[cur], b' ' | b'\t') {
        cur += 1;
    }

    if bytes.get(cur) == Some(&b'<') {
        // `<...>` 包裹的目的地（不跳过 Windows 路径中的反斜杠）
        let url_start = cur + 1;
        let mut u = url_start;
        while u < bytes.len() {
            let b = bytes[u];
            if b == b'\n' || b == b'\r' {
                return None;
            }
            if b == b'>' {
                break;
            }
            u += 1;
        }
        if bytes.get(u) != Some(&b'>') {
            return None;
        }
        let raw_url = &md[url_start..u];
        let mut after_gt = u + 1;
        let mut in_quote: Option<u8> = None;
        while after_gt < bytes.len() {
            let b = bytes[after_gt];
            if b == b'\n' || b == b'\r' {
                return None;
            }
            if let Some(q) = in_quote {
                if b == b'\\' && after_gt + 1 < bytes.len() {
                    after_gt += 2;
                    continue;
                }
                if b == q {
                    in_quote = None;
                }
                after_gt += 1;
            } else if b == b'"' || b == b'\'' {
                in_quote = Some(b);
                after_gt += 1;
            } else if b == b')' {
                let trailing = &md[u + 1..after_gt];
                let end = after_gt + 1;
                let replaced = migrator
                    .try_migrate_url(raw_url, false)
                    .map(|new_url| format!("{prefix}{new_url}{trailing})"))
                    .unwrap_or_else(|| md[start..end].to_string());
                return Some((end, replaced));
            } else {
                after_gt += 1;
            }
        }
        return None;
    }

    // 普通 `(...)` 目的地（支持 Windows 反斜杠路径中的成对括号如 `\(1).png`、文件名含撇号及可选引号 title）
    let inner_start = dest_open + 1;
    let mut p_cur = inner_start;
    let mut paren_depth = 1usize;
    let mut in_quote: Option<u8> = None;
    while p_cur < bytes.len() {
        let b = bytes[p_cur];
        if b == b'\n' || b == b'\r' {
            return None;
        }
        if let Some(q) = in_quote {
            if b == b'\\' && p_cur + 1 < bytes.len() {
                p_cur += 2;
                continue;
            }
            if b == q {
                in_quote = None;
            }
            p_cur += 1;
        } else {
            match b {
                b'"' | b'\'' if p_cur > inner_start && bytes[p_cur - 1].is_ascii_whitespace() => {
                    in_quote = Some(b);
                    p_cur += 1;
                }
                b'(' => {
                    paren_depth += 1;
                    p_cur += 1;
                }
                b')' => {
                    paren_depth -= 1;
                    if paren_depth == 0 {
                        let inner = &md[inner_start..p_cur];
                        let end = p_cur + 1;
                        let (raw_url, trailing) = split_md_dest_and_title(inner);
                        let replaced = migrator
                            .try_migrate_url(raw_url, false)
                            .map(|new_url| format!("{prefix}{new_url}{trailing})"))
                            .unwrap_or_else(|| md[start..end].to_string());
                        return Some((end, replaced));
                    }
                    p_cur += 1;
                }
                _ => p_cur += 1,
            }
        }
    }
    None
}

fn split_md_dest_and_title(inner: &str) -> (&str, &str) {
    let trimmed_end = inner.trim_end();
    let bytes = trimmed_end.as_bytes();
    if let Some(&q @ (b'"' | b'\'')) = bytes.last()
        && bytes.len() >= 2
    {
        let mut i = bytes.len() - 1;
        while i > 0 {
            i -= 1;
            if bytes[i] == q {
                let mut backslashes = 0usize;
                let mut j = i;
                while j > 0 && bytes[j - 1] == b'\\' {
                    backslashes += 1;
                    j -= 1;
                }
                if backslashes.is_multiple_of(2) && i > 0 && bytes[i - 1].is_ascii_whitespace() {
                    let before_ws = trimmed_end[..i].trim_end();
                    if !before_ws.is_empty() {
                        let split_at = before_ws.len();
                        return (before_ws.trim_start(), &inner[split_at..]);
                    }
                    break;
                }
            }
        }
    }
    (inner.trim(), "")
}

fn parse_html_media_tag_at(md: &str, start: usize, migrator: &mut Migrator<'_>) -> Option<(usize, String)> {
    let bytes = md.as_bytes();
    if bytes.get(start) != Some(&b'<') {
        return None;
    }
    let rest = &md[start + 1..];
    let tag_len = ["img", "video", "audio", "source"].iter().find_map(|tag| {
        let prefix = rest.get(..tag.len())?;
        if prefix.eq_ignore_ascii_case(tag)
            && rest
                .as_bytes()
                .get(tag.len())
                .is_some_and(|b| b.is_ascii_whitespace() || *b == b'/' || *b == b'>')
        {
            Some(tag.len())
        } else {
            None
        }
    })?;

    let mut pos = start + 1 + tag_len;
    let mut in_quote: Option<u8> = None;
    while pos < bytes.len() {
        let b = bytes[pos];
        if let Some(q) = in_quote {
            if b == q {
                in_quote = None;
            }
            pos += 1;
        } else if b == b'"' || b == b'\'' {
            in_quote = Some(b);
            pos += 1;
        } else if b == b'>' {
            let end = pos + 1;
            let raw_tag = &md[start..end];
            let rewritten = rewrite_html_tag_src(raw_tag, tag_len + 1, migrator);
            return Some((end, rewritten));
        } else {
            pos += 1;
        }
    }
    None
}

fn rewrite_html_tag_src(raw_tag: &str, body_offset: usize, migrator: &mut Migrator<'_>) -> String {
    let bytes = raw_tag.as_bytes();
    let mut i = body_offset;
    let limit = raw_tag.len().saturating_sub(1);
    while i < limit {
        while i < limit && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        if i >= limit {
            break;
        }
        let key_start = i;
        while i < limit && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' && bytes[i] != b'/' {
            i += 1;
        }
        let key = &raw_tag[key_start..i];
        while i < limit && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < limit && bytes[i] == b'=' {
            i += 1;
            while i < limit && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let (val_start, val_end, next_i) = if i < limit && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                let vs = i + 1;
                let mut j = vs;
                while j < limit && bytes[j] != q {
                    j += 1;
                }
                let ni = if j < limit && bytes[j] == q { j + 1 } else { j };
                (vs, j, ni)
            } else {
                let vs = i;
                let mut j = vs;
                while j < limit && !bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                (vs, j, j)
            };

            if key.eq_ignore_ascii_case("src")
                && let Some(new_url) = migrator.try_migrate_url(&raw_tag[val_start..val_end], true)
            {
                let escaped = textproc::html_escape(&new_url);
                let mut out = String::with_capacity(raw_tag.len());
                out.push_str(&raw_tag[..val_start]);
                out.push_str(&escaped);
                out.push_str(&raw_tag[val_end..]);
                return out;
            }
            i = next_i;
        }
    }
    raw_tag.to_string()
}

fn rewrite_markdown_and_html_refs(md: &str, migrator: &mut Migrator<'_>) -> String {
    let mut out = String::with_capacity(md.len());
    let bytes = md.as_bytes();
    let mut pos = 0usize;
    let mut fence: Option<(char, usize)> = None;

    while pos < bytes.len() {
        // 行首检查围栏代码块
        if pos == 0 || bytes[pos - 1] == b'\n' {
            let line_end = md[pos..].find('\n').map(|rel| pos + rel + 1).unwrap_or(md.len());
            let line = &md[pos..line_end];
            if let Some((fc, fl)) = fence {
                out.push_str(line);
                if is_fence_close(line.trim_end_matches(['\r', '\n']), fc, fl) {
                    fence = None;
                }
                pos = line_end;
                continue;
            } else if let Some(open) = detect_fence_open(line.trim_end_matches(['\r', '\n'])) {
                fence = Some(open);
                out.push_str(line);
                pos = line_end;
                continue;
            }
        }

        let b = bytes[pos];
        if b == b'`' {
            let ticks = bytes[pos..].iter().take_while(|&&c| c == b'`').count();
            if let Some(end) = find_inline_code_end(md, pos, ticks) {
                out.push_str(&md[pos..end]);
                pos = end;
            } else {
                out.push_str(&md[pos..pos + ticks]);
                pos += ticks;
            }
            continue;
        }

        if b == b'\\' && pos + 1 < bytes.len() {
            let next_ch = md[pos + 1..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
            out.push_str(&md[pos..pos + 1 + next_ch]);
            pos += 1 + next_ch;
            continue;
        }

        if b == b'!'
            && bytes.get(pos + 1) == Some(&b'[')
            && let Some((end, replacement)) = parse_markdown_image_at(md, pos, migrator)
        {
            out.push_str(&replacement);
            pos = end;
            continue;
        }

        if b == b'<'
            && let Some((end, replacement)) = parse_html_media_tag_at(md, pos, migrator)
        {
            out.push_str(&replacement);
            pos = end;
            continue;
        }

        let ch_len = md[pos..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
        out.push_str(&md[pos..pos + ch_len]);
        pos += ch_len;
    }

    out
}

/// 按路径及是否为目录对拖放文件进行分类（B6）。
pub fn classify_drop_file(path: &Path, is_dir: bool) -> DropFileKind {
    if is_dir {
        return DropFileKind::Directory;
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase) else {
        return DropFileKind::Unsupported;
    };
    match ext.as_str() {
        "html" | "htm" => DropFileKind::Html,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" => DropFileKind::Asset(AssetKind::Image),
        _ => match detect_media_kind(&format!("f.{ext}")) {
            Some(MediaKind::Video) => DropFileKind::Asset(AssetKind::Video),
            Some(MediaKind::Audio) => DropFileKind::Asset(AssetKind::Audio),
            None => match ext.as_str() {
                "md" | "markdown" | "mdown" | "mkd" | "mkdn" | "mdx" | "txt" | "text" | "log" | "json" | "toml"
                | "yaml" | "yml" | "csv" | "xml" | "ini" | "cfg" | "conf" => DropFileKind::TextDocument,
                _ => DropFileKind::Unsupported,
            },
        },
    }
}

/// 将拖入或粘贴的图片/音视频文件落盘到文档 `assets/` 或临时目录，返回用于 Markdown 的链接。
pub fn stage_asset_file(src: &Path, base_dir: Option<&Path>, temp_dir: &Path) -> Result<String, String> {
    let src_clean = winutil::clean_path(src);
    if !src_clean.is_file() {
        return Err(format!("文件不存在：{}", src_clean.display()));
    }
    let file_name = src_clean
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "asset".to_string());

    if let Some(base) = base_dir {
        let base_clean = winutil::clean_path(base);
        let base_canon = std::fs::canonicalize(&base_clean).ok().map(|p| winutil::clean_path(&p));
        if is_strictly_inside(&src_clean, &base_clean, base_canon.as_deref()) {
            let rel = relative_path_ci(&src_clean, &base_clean);
            return Ok(percent_encode_md_url(&rel));
        }
        let assets_dir = base_clean.join("assets");
        std::fs::create_dir_all(&assets_dir).map_err(|e| format!("创建图片目录失败：{e}"))?;
        let (dest_name, dest_path) = unique_dest_path(&assets_dir, &file_name);
        std::fs::copy(&src_clean, &dest_path).map_err(|e| format!("复制文件失败：{e}"))?;
        Ok(percent_encode_md_url(&format!("assets/{dest_name}")))
    } else {
        let temp_clean = winutil::clean_path(temp_dir);
        let temp_canon = std::fs::canonicalize(&temp_clean).ok().map(|p| winutil::clean_path(&p));
        if is_strictly_inside(&src_clean, &temp_clean, temp_canon.as_deref()) {
            let abs = src_clean.to_string_lossy().replace('\\', "/");
            return Ok(percent_encode_md_url(&abs));
        }
        std::fs::create_dir_all(&temp_clean).map_err(|e| format!("创建临时图片目录失败：{e}"))?;
        let (_dest_name, dest_path) = unique_dest_path(&temp_clean, &file_name);
        std::fs::copy(&src_clean, &dest_path).map_err(|e| format!("复制文件失败：{e}"))?;
        let abs = dest_path.to_string_lossy().replace('\\', "/");
        Ok(percent_encode_md_url(&abs))
    }
}

/// 生成图片/视频/音频插入编辑器时使用的 Markdown/HTML 语法片段。
pub fn format_asset_markdown(kind: AssetKind, src: &Path, url: &str) -> String {
    let stem = src
        .file_stem()
        .or_else(|| src.file_name())
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "file".to_string());
    match kind {
        AssetKind::Image => {
            let alt = stem.replace('[', r"\[").replace(']', r"\]");
            format!("![{alt}]({url})")
        }
        AssetKind::Video => format!(
            "<video src=\"{}\" title=\"{}\" controls></video>",
            textproc::html_escape(url),
            textproc::html_escape(&stem)
        ),
        AssetKind::Audio => format!(
            "<audio src=\"{}\" title=\"{}\" controls></audio>",
            textproc::html_escape(url),
            textproc::html_escape(&stem)
        ),
    }
}

/// 格式化不支持拖放打开的文件提示。
pub fn format_unsupported_files_notice(names: &[String]) -> Option<String> {
    if names.is_empty() {
        return None;
    }
    const MAX_LISTED: usize = 5;
    if names.len() == 1 {
        return Some(format!("不支持打开此类型的文件：{}", names[0]));
    }
    let listed: Vec<&str> = names.iter().take(MAX_LISTED).map(String::as_str).collect();
    let suffix = if names.len() > MAX_LISTED { " 等" } else { "" };
    Some(format!("不支持打开此类型的文件：{}{}", listed.join("、"), suffix))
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
                "thundermd_assets_test_{name}_{}_{}",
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
    fn migrate_temp_assets_rewrites_slash_backslash_percent_encoded_file_uri_angle_and_html_tags() {
        let root = TempTestDir::new("variants");
        let temp_dir = root.0.join("temp_assets");
        let doc_dir = root.0.join("notes");
        std::fs::create_dir_all(&temp_dir).unwrap();
        std::fs::create_dir_all(&doc_dir).unwrap();

        let f_slash = temp_dir.join("a.png");
        let f_back = temp_dir.join("b.jpg");
        let f_space = temp_dir.join("hello world (1).png");
        let f_html = temp_dir.join("clip.mp4");
        let f_angle = temp_dir.join("c.webp");
        let f_apos = temp_dir.join("alice's.png");
        let f_back_paren = temp_dir.join("(1).png");
        for f in [&f_slash, &f_back, &f_space, &f_html, &f_angle, &f_apos, &f_back_paren] {
            std::fs::write(f, b"data").unwrap();
        }

        let s_slash = f_slash.to_string_lossy().replace('\\', "/");
        let s_back = f_back.to_string_lossy().replace('/', "\\");
        let s_space_pct = percent_encode_md_url(&f_space.to_string_lossy().replace('\\', "/"));
        let s_html = f_html.to_string_lossy().replace('\\', "/");
        let s_angle_uri = format!("file:///{}", f_angle.to_string_lossy().replace('\\', "/"));
        let s_apos = f_apos.to_string_lossy().replace('\\', "/");
        let s_back_paren = f_back_paren.to_string_lossy().replace('/', "\\");

        let md = format!(
            "![图1]({s_slash})\n\
             ![图2]({s_back} \"标题\")\n\
             ![]({s_space_pct})\n\
             ![尖括号](<{s_angle_uri}>)\n\
             ![撇号]({s_apos})\n\
             ![反斜杠括号]({s_back_paren})\n\
             <img src=\"{s_slash}\" width=\"120\" alt=\"复用\">\n\
             <video src='{s_html}' title='视频' controls></video>\n"
        );

        let report = migrate_temp_assets(&md, &temp_dir, &doc_dir);
        assert!(report.failed.is_empty(), "不应有迁移失败：{:?}", report.failed);
        assert_eq!(report.migrated.len(), 7);

        assert!(report.text.contains("![图1](assets/a.png)"));
        assert!(report.text.contains("![图2](assets/b.jpg \"标题\")"));
        assert!(report.text.contains("![](assets/hello%20world%20%281%29.png)"));
        assert!(report.text.contains("![尖括号](assets/c.webp)"));
        assert!(report.text.contains("![撇号](assets/alice%27s.png)"));
        assert!(report.text.contains("![反斜杠括号](assets/%281%29.png)"));
        assert!(
            report
                .text
                .contains("<img src=\"assets/a.png\" width=\"120\" alt=\"复用\">")
        );
        assert!(
            report
                .text
                .contains("<video src='assets/clip.mp4' title='视频' controls></video>")
        );

        // 原临时文件应已移走，目标目录应存在新文件
        for f in [&f_slash, &f_back, &f_space, &f_html, &f_angle, &f_apos, &f_back_paren] {
            assert!(!f.exists(), "临时文件应已移动：{}", f.display());
        }
        assert!(doc_dir.join("assets").join("a.png").is_file());
        assert!(doc_dir.join("assets").join("hello world (1).png").is_file());
        assert!(doc_dir.join("assets").join("alice's.png").is_file());
        assert!(doc_dir.join("assets").join("(1).png").is_file());
        assert!(doc_dir.join("assets").join("clip.mp4").is_file());
    }

    #[test]
    fn migrate_temp_assets_handles_name_collisions_and_duplicate_refs() {
        let root = TempTestDir::new("collision");
        let temp_dir = root.0.join("temp_assets");
        let doc_dir = root.0.join("doc");
        let existing_assets = doc_dir.join("assets");
        std::fs::create_dir_all(&temp_dir).unwrap();
        std::fs::create_dir_all(&existing_assets).unwrap();

        // 目标目录已有同名文件 paste.png 和 paste_1.png
        std::fs::write(existing_assets.join("paste.png"), b"old0").unwrap();
        std::fs::write(existing_assets.join("paste_1.png"), b"old1").unwrap();

        let tmp_img = temp_dir.join("paste.png");
        std::fs::write(&tmp_img, b"new-paste").unwrap();
        let tmp_url = tmp_img.to_string_lossy().replace('\\', "/");

        let md = format!("第一次：![p1]({tmp_url})\n第二次：![p2]({tmp_url})\n");
        let report = migrate_temp_assets(&md, &temp_dir, &doc_dir);
        assert!(report.failed.is_empty());
        assert_eq!(report.migrated.len(), 1);
        assert!(report.text.contains("![p1](assets/paste_2.png)"));
        assert!(report.text.contains("![p2](assets/paste_2.png)"));
        assert_eq!(std::fs::read(existing_assets.join("paste.png")).unwrap(), b"old0");
        assert_eq!(std::fs::read(existing_assets.join("paste_1.png")).unwrap(), b"old1");
        assert_eq!(
            std::fs::read(existing_assets.join("paste_2.png")).unwrap(),
            b"new-paste"
        );
    }

    #[test]
    fn migrate_temp_assets_preserves_normal_images_code_fences_and_reports_missing_files() {
        let root = TempTestDir::new("mixed");
        let temp_dir = root.0.join("temp_assets");
        let doc_dir = root.0.join("doc");
        std::fs::create_dir_all(&temp_dir).unwrap();
        std::fs::create_dir_all(&doc_dir).unwrap();

        let ok_tmp = temp_dir.join("ok.png");
        std::fs::write(&ok_tmp, b"ok").unwrap();
        let missing_tmp = temp_dir.join("missing.png"); // 不存在，应触发迁移失败并保留原引用

        let ok_url = ok_tmp.to_string_lossy().replace('\\', "/");
        let missing_url = missing_tmp.to_string_lossy().replace('\\', "/");

        let md = format!(
            "![正常相对](assets/local.png)\n\
             ![外链](https://example.com/pic.png)\n\
             ![有效临时]({ok_url})\n\
             ![缺失临时]({missing_url})\n\
             <img data-src=\"{ok_url}\" src=\"assets/keep.png\">\n\
             `![行内代码]({missing_url})`\n\
             ```markdown\n\
             ![围栏代码块]({missing_url})\n\
             ```\n"
        );

        let report = migrate_temp_assets(&md, &temp_dir, &doc_dir);
        assert_eq!(report.failed, vec!["missing.png".to_string()]);
        assert_eq!(report.migrated.len(), 1);
        assert!(report.text.contains("![正常相对](assets/local.png)"));
        assert!(report.text.contains("![外链](https://example.com/pic.png)"));
        assert!(report.text.contains("![有效临时](assets/ok.png)"));
        assert!(report.text.contains(&format!("![缺失临时]({missing_url})")));
        assert!(
            report
                .text
                .contains(&format!("<img data-src=\"{ok_url}\" src=\"assets/keep.png\">"))
        );
        assert!(report.text.contains(&format!("`![行内代码]({missing_url})`")));
        assert!(report.text.contains(&format!("![围栏代码块]({missing_url})")));

        let warn = format_migration_warning(&report.failed).unwrap();
        assert!(warn.contains("1 个") && warn.contains("missing.png"));

        // 仅含缺失临时文件时不应在文档目录下创建空的 assets/ 目录
        let only_missing_dir = root.0.join("only_missing");
        std::fs::create_dir_all(&only_missing_dir).unwrap();
        let only_missing = migrate_temp_assets(&format!("![缺失]({missing_url})"), &temp_dir, &only_missing_dir);
        assert_eq!(only_missing.failed, vec!["missing.png".to_string()]);
        assert!(!only_missing_dir.join("assets").exists());
    }

    #[test]
    fn rollback_migrated_assets_restores_files_and_cleans_empty_assets_dir() {
        let root = TempTestDir::new("rollback");
        let temp_dir = root.0.join("temp_assets");
        let doc_dir = root.0.join("doc");
        std::fs::create_dir_all(&temp_dir).unwrap();
        std::fs::create_dir_all(&doc_dir).unwrap();

        let src = temp_dir.join("shot.png");
        std::fs::write(&src, b"shot").unwrap();
        let url = src.to_string_lossy().replace('\\', "/");
        let report = migrate_temp_assets(&format!("![]({url})"), &temp_dir, &doc_dir);
        assert!(!src.exists());
        assert!(doc_dir.join("assets").join("shot.png").is_file());

        rollback_migrated_assets(&report.migrated, &doc_dir);
        assert!(src.is_file());
        assert!(!doc_dir.join("assets").exists());
    }

    #[test]
    fn classify_drop_file_covers_dirs_html_images_media_text_and_unsupported() {
        assert_eq!(
            classify_drop_file(Path::new(r"C:\workspace"), true),
            DropFileKind::Directory
        );
        assert_eq!(classify_drop_file(Path::new("page.HTML"), false), DropFileKind::Html);
        assert_eq!(classify_drop_file(Path::new("page.htm"), false), DropFileKind::Html);

        for ext in ["png", "JPG", "jpeg", "gif", "webp", "bmp", "SVG"] {
            assert_eq!(
                classify_drop_file(Path::new(&format!("pic.{ext}")), false),
                DropFileKind::Asset(AssetKind::Image),
                "image ext {ext}"
            );
        }
        for ext in ["mp4", "MOV", "webm", "mkv"] {
            assert_eq!(
                classify_drop_file(Path::new(&format!("clip.{ext}")), false),
                DropFileKind::Asset(AssetKind::Video),
                "video ext {ext}"
            );
        }
        for ext in ["mp3", "M4A", "wav", "flac", "ogg"] {
            assert_eq!(
                classify_drop_file(Path::new(&format!("audio.{ext}")), false),
                DropFileKind::Asset(AssetKind::Audio),
                "audio ext {ext}"
            );
        }
        for ext in ["md", "MARKDOWN", "mdown", "mkd", "txt", "json", "toml", "yaml"] {
            assert_eq!(
                classify_drop_file(Path::new(&format!("doc.{ext}")), false),
                DropFileKind::TextDocument,
                "text ext {ext}"
            );
        }
        for name in ["app.exe", "archive.zip", "doc.pdf", "README", "bin.dll"] {
            assert_eq!(
                classify_drop_file(Path::new(name), false),
                DropFileKind::Unsupported,
                "unsupported {name}"
            );
        }
    }

    #[test]
    fn stage_asset_file_copies_dedups_uses_relative_inside_base_and_temp_when_unsaved() {
        let root = TempTestDir::new("stage");
        let outside = root.0.join("outside");
        let doc_dir = root.0.join("notes");
        let sub_dir = doc_dir.join("figs");
        let temp_dir = root.0.join("temp_assets");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(&sub_dir).unwrap();

        let ext_img = outside.join("cover (1).png");
        let inner_img = sub_dir.join("diagram.svg");
        std::fs::write(&ext_img, b"ext").unwrap();
        std::fs::write(&inner_img, b"<svg/>").unwrap();

        // 1. 已保存文档：外部图片复制到 assets/，重名时追加序号
        let u1 = stage_asset_file(&ext_img, Some(&doc_dir), &temp_dir).unwrap();
        let u2 = stage_asset_file(&ext_img, Some(&doc_dir), &temp_dir).unwrap();
        assert_eq!(u1, "assets/cover%20%281%29.png");
        assert_eq!(u2, "assets/cover%20%281%29_1.png");
        assert!(doc_dir.join("assets").join("cover (1).png").is_file());
        assert!(doc_dir.join("assets").join("cover (1)_1.png").is_file());

        // 2. 已保存文档：已经在文档目录下的图片直接返回相对路径且不复制
        let u_inner = stage_asset_file(&inner_img, Some(&doc_dir), &temp_dir).unwrap();
        assert_eq!(u_inner, "figs/diagram.svg");
        assert!(!doc_dir.join("assets").join("diagram.svg").exists());

        // 3. 未保存文档：复制到 temp_dir 并返回绝对路径 URL
        let u_unsaved = stage_asset_file(&ext_img, None, &temp_dir).unwrap();
        let expected_prefix = percent_encode_md_url(&temp_dir.to_string_lossy().replace('\\', "/"));
        assert!(u_unsaved.starts_with(&expected_prefix));
        assert!(temp_dir.join("cover (1).png").is_file());

        // 4. 未保存文档：已经在 temp_dir 中的图片直接复用原路径
        let already_tmp = temp_dir.join("cover (1).png");
        let u_reuse = stage_asset_file(&already_tmp, None, &temp_dir).unwrap();
        assert_eq!(u_reuse, u_unsaved);
        assert!(!temp_dir.join("cover (1)_1.png").exists());
    }

    #[test]
    fn format_asset_markdown_formats_image_video_and_audio_safely() {
        assert_eq!(
            format_asset_markdown(AssetKind::Image, Path::new("diagram [v1].png"), "assets/diagram.png"),
            r"![diagram \[v1\]](assets/diagram.png)"
        );
        assert_eq!(
            format_asset_markdown(AssetKind::Video, Path::new("demo & intro.mp4"), "assets/demo.mp4"),
            "<video src=\"assets/demo.mp4\" title=\"demo &amp; intro\" controls></video>"
        );
        assert_eq!(
            format_asset_markdown(AssetKind::Audio, Path::new("voice.mp3"), "assets/voice.mp3"),
            "<audio src=\"assets/voice.mp3\" title=\"voice\" controls></audio>"
        );
    }
}
