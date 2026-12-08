//! 编辑器里的轻量 Markdown 语法高亮（逐行扫描，O(n)，按文档版本号缓存 + 查找匹配高亮叠加）。

use crate::theme::{EditorPalette, ThemeId};
use eframe::egui::{
    self, Color32, FontId, Galley, Stroke, TextFormat,
    text::{ByteIndex, LayoutJob, LayoutSection},
};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;

const MAX_FIND_HIGHLIGHTS: usize = 10_000;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct TextFingerprint {
    len: usize,
    sample_hash: u64,
}

impl TextFingerprint {
    fn of(text: &str) -> Self {
        let b = text.as_bytes();
        let mut h = DefaultHasher::new();
        if b.len() <= 256 {
            b.hash(&mut h);
        } else {
            let mid = b.len() / 2 - 32;
            (b.len(), &b[..64], &b[mid..mid + 64], &b[b.len() - 64..]).hash(&mut h);
        }
        Self {
            len: b.len(),
            sample_hash: h.finish(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct GalleyCacheKey {
    style_key: u64,
    text_gen: u64,
    overlay_key: u64,
    wrap_width_bits: u32,
    ppp_bits: u32,
    font_gen: u64,
    atlas_epoch: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowLineInfo {
    pub line_1based: usize,
    pub is_first: bool,
    pub start_char: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrailingWsLine {
    pub line_1based: usize,
    pub char_range: Range<usize>,
}

pub struct Highlighter {
    style_key: u64,
    has_cached: bool,
    cached_version: Option<u64>,
    cached_fp: TextFingerprint,
    text_gen: u64,
    job: Arc<LayoutJob>,
    overlay_cache_key: u64,
    overlay_job: Arc<LayoutJob>,
    galley_cache: Option<(GalleyCacheKey, Arc<Galley>, Arc<Vec<RowLineInfo>>)>,
    line_idx_has_cached: bool,
    line_idx_version: Option<u64>,
    line_idx_fp: TextFingerprint,
    line_start_chars: Vec<usize>,
    line_start_bytes: Vec<usize>,
    total_chars: usize,
    trailing_ws: Vec<TrailingWsLine>,
}

impl Default for Highlighter {
    fn default() -> Self {
        Self {
            style_key: u64::MAX,
            has_cached: false,
            cached_version: None,
            cached_fp: TextFingerprint::default(),
            text_gen: 0,
            job: Arc::new(LayoutJob::default()),
            overlay_cache_key: u64::MAX,
            overlay_job: Arc::new(LayoutJob::default()),
            galley_cache: None,
            line_idx_has_cached: false,
            line_idx_version: None,
            line_idx_fp: TextFingerprint::default(),
            line_start_chars: vec![0],
            line_start_bytes: vec![0],
            total_chars: 0,
            trailing_ws: Vec::new(),
        }
    }
}

pub struct FindOverlay<'a> {
    pub matches: &'a [Range<usize>],
    pub current: Option<usize>,
    pub key: u64,
}

impl Highlighter {
    pub fn cached_galley(&self) -> Option<&Arc<Galley>> {
        self.galley_cache.as_ref().map(|(_, g, _)| g)
    }

    fn highlight_inner(
        &mut self,
        version: u64,
        text: &str,
        theme: ThemeId,
        font: &FontId,
        overlay: Option<FindOverlay<'_>>,
        allow_mid_frame_mutation: bool,
    ) -> (Arc<LayoutJob>, u64) {
        let mut h = DefaultHasher::new();
        theme.hash(&mut h);
        font.size.to_bits().hash(&mut h);
        font.family.hash(&mut h);
        let style_key = h.finish();
        let fp = TextFingerprint::of(text);

        let text_changed = if !self.has_cached || fp != self.cached_fp {
            true
        } else if self.cached_version == Some(version) {
            if !allow_mid_frame_mutation && text.len() > 256 {
                false
            } else {
                self.job.text != text
            }
        } else if self.job.text != text {
            true
        } else {
            self.cached_version = Some(version);
            false
        };

        if text_changed || style_key != self.style_key {
            self.job = Arc::new(build(text, theme, font));
            self.style_key = style_key;
            self.has_cached = true;
            self.cached_fp = fp;
            self.cached_version = if allow_mid_frame_mutation && text_changed {
                None
            } else {
                Some(version)
            };
            if text_changed {
                self.text_gen = self.text_gen.wrapping_add(1);
            }
            self.overlay_cache_key = u64::MAX;
            self.galley_cache = None;
        }
        let Some(ov) = overlay.filter(|o| !o.matches.is_empty()) else {
            return (Arc::clone(&self.job), u64::MAX);
        };
        let mut oh = DefaultHasher::new();
        (self.style_key, self.text_gen, ov.key, ov.current).hash(&mut oh);
        let raw_ok = oh.finish();
        let ok = if raw_ok == u64::MAX { 0 } else { raw_ok };
        if ok != self.overlay_cache_key {
            self.overlay_job = Arc::new(apply_find_overlay(&self.job, ov.matches, ov.current, theme));
            self.overlay_cache_key = ok;
            self.galley_cache = None;
        }
        (Arc::clone(&self.overlay_job), ok)
    }

    /// 返回高亮后的共享 LayoutJob；文本内容、主题与字体未变化时直接复用缓存，并叠加查找匹配背景色。
    #[allow(dead_code)]
    pub fn highlight(
        &mut self,
        version: u64,
        text: &str,
        theme: ThemeId,
        font: &FontId,
        overlay: Option<FindOverlay<'_>>,
    ) -> Arc<LayoutJob> {
        self.highlight_inner(version, text, theme, font, overlay, true).0
    }

    /// 确保逻辑行起始字符索引与行尾硬换行空格缓存与当前文本同步（未变更时 O(1) 返回总行数）。
    pub fn ensure_line_index(&mut self, version: u64, text: &str) -> usize {
        let fp = TextFingerprint::of(text);
        if self.line_idx_has_cached && self.line_idx_fp == fp {
            if self.line_idx_version == Some(version) {
                return self.line_start_chars.len().max(1);
            }
            if self.line_idx_version.is_none() && self.cached_version == Some(version) {
                self.line_idx_version = Some(version);
                return self.line_start_chars.len().max(1);
            }
        }
        self.rebuild_line_index(Some(version), fp, text);
        self.line_start_chars.len().max(1)
    }

    fn rebuild_line_index(&mut self, version: Option<u64>, fp: TextFingerprint, text: &str) {
        let (starts, byte_starts, total_chars, trailing) = compute_line_index(text);
        self.line_start_chars = starts;
        self.line_start_bytes = byte_starts;
        self.total_chars = total_chars;
        self.trailing_ws = trailing;
        self.line_idx_version = version;
        self.line_idx_fp = fp;
        self.line_idx_has_cached = true;
    }

    /// 在 `TextEdit` 帧内直接修改文本并随后 `doc.bump_version()` 后，同步绑定新版本号以避免下一帧重复全量重建。
    pub fn bind_bumped_version(&mut self, new_version: u64, text: &str) {
        let fp = TextFingerprint::of(text);
        if self.has_cached && self.cached_version.is_none() && self.cached_fp == fp && self.job.text.len() == text.len()
        {
            self.cached_version = Some(new_version);
        }
        if self.line_idx_has_cached && self.line_idx_version.is_none() && self.line_idx_fp == fp {
            self.line_idx_version = Some(new_version);
        }
    }

    pub fn is_line_index_synced(&self, version: u64, byte_len: usize) -> bool {
        self.line_idx_has_cached && self.line_idx_version == Some(version) && self.line_idx_fp.len == byte_len
    }

    pub fn total_chars(&self) -> usize {
        self.total_chars
    }

    /// 利用行起始索引将字符偏移以 O(log L + 行列长) 转换为 UTF-8 字节偏移。
    pub fn char_to_byte_fast(&self, text: &str, char_idx: usize) -> usize {
        if char_idx == 0 {
            return 0;
        }
        if !self.line_idx_has_cached
            || self.line_idx_fp.len != text.len()
            || self.line_start_chars.len() != self.line_start_bytes.len()
            || self.line_start_chars.is_empty()
        {
            return crate::editor::char_to_byte(text, char_idx);
        }
        if char_idx >= self.total_chars {
            return text.len();
        }
        let line_idx = self
            .line_start_chars
            .partition_point(|&s| s <= char_idx)
            .saturating_sub(1);
        let base_char = self.line_start_chars[line_idx];
        let base_byte = self.line_start_bytes[line_idx];
        if base_byte > text.len() || !text.is_char_boundary(base_byte) {
            return crate::editor::char_to_byte(text, char_idx);
        }
        let rel_char = char_idx - base_char;
        text[base_byte..]
            .char_indices()
            .nth(rel_char)
            .map(|(b, _)| base_byte + b)
            .unwrap_or(text.len())
    }

    /// 利用行起始索引将 UTF-8 字节偏移以 O(log L + 行列长) 转换为字符索引。
    pub fn byte_to_char_fast(&self, text: &str, byte_idx: usize) -> usize {
        let mut b = byte_idx.min(text.len());
        while b > 0 && !text.is_char_boundary(b) {
            b -= 1;
        }
        if b == 0 {
            return 0;
        }
        if !self.line_idx_has_cached
            || self.line_idx_fp.len != text.len()
            || self.line_start_chars.len() != self.line_start_bytes.len()
            || self.line_start_bytes.is_empty()
        {
            return text[..b].chars().count();
        }
        let line_idx = self.line_start_bytes.partition_point(|&sb| sb <= b).saturating_sub(1);
        let base_char = self.line_start_chars[line_idx];
        let base_byte = self.line_start_bytes[line_idx];
        if base_byte > b || !text.is_char_boundary(base_byte) {
            return text[..b].chars().count();
        }
        base_char + text[base_byte..b].chars().count()
    }

    pub fn line_count(&self) -> usize {
        self.line_start_chars.len().max(1)
    }

    pub fn line_start_chars(&self) -> &[usize] {
        &self.line_start_chars
    }

    pub fn trailing_ws(&self) -> &[TrailingWsLine] {
        &self.trailing_ws
    }

    pub fn galley_rows_meta(&self) -> Option<(&Arc<Galley>, &Arc<Vec<RowLineInfo>>)> {
        self.galley_cache.as_ref().map(|(_, g, m)| (g, m))
    }

    /// 返回已排版的共享 Galley：在版本号、指纹、样式、查找叠加、换行宽度、DPI 与字体代际未变时直接 O(1) 复用。
    #[allow(clippy::too_many_arguments)]
    pub fn layout_galley(
        &mut self,
        ui: &egui::Ui,
        version: u64,
        text: &str,
        theme: ThemeId,
        font: &FontId,
        wrap_width: f32,
        overlay: Option<FindOverlay<'_>>,
        allow_mid_frame_mutation: bool,
    ) -> Arc<Galley> {
        let prev_gen = self.text_gen;
        let (shared_job, overlay_key) =
            self.highlight_inner(version, text, theme, font, overlay, allow_mid_frame_mutation);
        if self.text_gen != prev_gen || !self.line_idx_has_cached {
            let line_ver = if allow_mid_frame_mutation { None } else { Some(version) };
            self.rebuild_line_index(line_ver, TextFingerprint::of(text), text);
        }
        let key = GalleyCacheKey {
            style_key: self.style_key,
            text_gen: self.text_gen,
            overlay_key,
            wrap_width_bits: wrap_width.to_bits(),
            ppp_bits: ui.ctx().pixels_per_point().to_bits(),
            font_gen: crate::fonts::font_generation_for(ui.ctx()),
            atlas_epoch: crate::fonts::font_atlas_epoch_for(ui.ctx()),
        };
        if let Some((cached_key, galley, _)) = &self.galley_cache
            && *cached_key == key
        {
            return Arc::clone(galley);
        }
        let mut job = (*shared_job).clone();
        job.wrap.max_width = wrap_width;
        let galley = ui.fonts_mut(|f| f.layout_job(job));
        let row_meta = Arc::new(build_row_meta(&galley));
        self.galley_cache = Some((key, Arc::clone(&galley), row_meta));
        galley
    }
}

fn build_row_meta(galley: &Galley) -> Vec<RowLineInfo> {
    let mut meta = Vec::with_capacity(galley.rows.len());
    let mut line_1based = 1usize;
    let mut is_first = true;
    let mut start_char = 0usize;
    for row in &galley.rows {
        meta.push(RowLineInfo {
            line_1based,
            is_first,
            start_char,
        });
        start_char += row.char_count_including_newline().0;
        if row.ends_with_newline {
            line_1based += 1;
            is_first = true;
        } else {
            is_first = false;
        }
    }
    meta
}

fn scan_lines_with_trailing_spaces(
    text: &str,
    mut on_line: impl FnMut(usize, usize, usize, usize, usize, usize),
) -> usize {
    let mut fence: Option<(char, usize)> = None;
    let mut byte_pos = 0usize;
    let mut char_pos = 0usize;
    let mut total_chars = 0usize;

    for (line_idx, raw_line) in text.split('\n').enumerate() {
        let no_eol = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = no_eol.trim_start();
        let leading_spaces = no_eol.len() - trimmed.len();
        let mut is_fence_line = false;
        if leading_spaces <= 3
            && !no_eol.starts_with('\t')
            && let Some(first @ ('`' | '~')) = trimmed.chars().next()
        {
            let count = trimmed.chars().take_while(|&c| c == first).count();
            if count >= 3 {
                match fence {
                    None => {
                        if first == '~' || !trimmed[count..].contains('`') {
                            fence = Some((first, count));
                            is_fence_line = true;
                        }
                    }
                    Some((fc, fl)) => {
                        if fc == first && count >= fl && trimmed[count..].trim().is_empty() {
                            fence = None;
                            is_fence_line = true;
                        }
                    }
                }
            }
        }
        let line_chars = no_eol.chars().count();
        let trailing_spaces = if !is_fence_line && fence.is_none() {
            let n = no_eol.bytes().rev().take_while(|&b| b == b' ').count();
            if n >= 2 { n } else { 0 }
        } else {
            0
        };
        on_line(
            line_idx + 1,
            byte_pos,
            byte_pos + no_eol.len(),
            char_pos,
            char_pos + line_chars,
            trailing_spaces,
        );
        let raw_chars = if no_eol.len() == raw_line.len() {
            line_chars
        } else {
            line_chars + 1
        };
        total_chars = char_pos + raw_chars;
        byte_pos += raw_line.len() + 1;
        char_pos = total_chars + 1;
    }
    total_chars
}

fn compute_line_index(text: &str) -> (Vec<usize>, Vec<usize>, usize, Vec<TrailingWsLine>) {
    let mut line_starts = Vec::new();
    let mut line_start_bytes = Vec::new();
    let mut trailing = Vec::new();
    let total_chars = scan_lines_with_trailing_spaces(
        text,
        |line_1based, start_byte, _end_byte, start_char, end_char, trailing_spaces| {
            line_starts.push(start_char);
            line_start_bytes.push(start_byte);
            if trailing_spaces >= 2 {
                trailing.push(TrailingWsLine {
                    line_1based,
                    char_range: (end_char - trailing_spaces)..end_char,
                });
            }
        },
    );
    if line_starts.is_empty() {
        line_starts.push(0);
        line_start_bytes.push(0);
    }
    (line_starts, line_start_bytes, total_chars, trailing)
}

/// 识别文本中符合 Markdown 硬换行条件（行尾 2 个及以上连续 `' '`、且不在围栏代码块内）的字节范围。
#[cfg(test)]
pub fn find_trailing_hard_break_spaces(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    scan_lines_with_trailing_spaces(
        text,
        |_line_1based, _start_byte, end_byte, _start_char, _end_char, trailing_spaces| {
            if trailing_spaces >= 2 {
                ranges.push((end_byte - trailing_spaces)..end_byte);
            }
        },
    );
    ranges
}

/// 以 O(sections + matches) 线性切分 `LayoutSection` 并叠加查找背景色（最多着色前 1 万处匹配）。
pub fn apply_find_overlay(
    base: &LayoutJob,
    matches: &[Range<usize>],
    current_match: Option<usize>,
    theme: ThemeId,
) -> LayoutJob {
    if matches.is_empty() || base.sections.is_empty() {
        return base.clone();
    }
    let limit = matches.len().min(MAX_FIND_HIGHLIGHTS);
    let capped = &matches[..limit];

    let text = base.text.as_str();
    let mut prev_end = 0usize;
    for m in capped {
        if m.start < prev_end
            || m.start >= m.end
            || m.end > text.len()
            || !text.is_char_boundary(m.start)
            || !text.is_char_boundary(m.end)
        {
            return base.clone();
        }
        prev_end = m.end;
    }

    let ed = &theme.spec().editor;
    let match_bg = ed.find_match_bg;
    let cur_bg = ed.find_cur_bg;

    let mut out = Vec::with_capacity(base.sections.len() + capped.len().min(4096) * 2);
    let mut mi = 0usize;

    for sec in &base.sections {
        let s_start = sec.byte_range.start.0;
        let s_end = sec.byte_range.end.0;
        let mut pos = s_start;
        let mut first_piece = true;

        while mi < capped.len() && capped[mi].end <= pos {
            mi += 1;
        }

        let mut k = mi;
        while k < capped.len() && capped[k].start < s_end {
            let m = &capped[k];
            if m.start > pos {
                out.push(LayoutSection {
                    leading_space: if first_piece { sec.leading_space } else { 0.0 },
                    byte_range: ByteIndex(pos)..ByteIndex(m.start),
                    format: sec.format.clone(),
                });
                first_piece = false;
                pos = m.start;
            }
            let overlap_end = m.end.min(s_end);
            if overlap_end > pos {
                let mut fmt = sec.format.clone();
                fmt.background = if current_match == Some(k) { cur_bg } else { match_bg };
                out.push(LayoutSection {
                    leading_space: if first_piece { sec.leading_space } else { 0.0 },
                    byte_range: ByteIndex(pos)..ByteIndex(overlap_end),
                    format: fmt,
                });
                first_piece = false;
                pos = overlap_end;
            }
            if m.end <= s_end {
                k += 1;
                mi = k;
            } else {
                break;
            }
        }

        if pos < s_end {
            out.push(LayoutSection {
                leading_space: if first_piece { sec.leading_space } else { 0.0 },
                byte_range: ByteIndex(pos)..ByteIndex(s_end),
                format: sec.format.clone(),
            });
        }
    }

    let mut job = base.clone();
    job.sections = out;
    job
}

fn fmt(font: &FontId, color: Color32) -> TextFormat {
    TextFormat {
        font_id: font.clone(),
        color,
        ..Default::default()
    }
}

fn push(job: &mut LayoutJob, s: &str, format: TextFormat) {
    if !s.is_empty() {
        job.append(s, 0.0, format);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FrontKind {
    None,
    Yaml,
    Toml,
}

fn build(text: &str, theme: ThemeId, font: &FontId) -> LayoutJob {
    let p = &theme.spec().editor;
    let mut job = LayoutJob::default();
    let code_fmt = TextFormat {
        background: p.code_bg,
        ..fmt(font, p.code)
    };
    let mut in_fence = false;
    // Front Matter：文档开头的 YAML (---) 或 TOML (+++)
    let mut front = if text.starts_with("---\n") || text.starts_with("---\r\n") {
        FrontKind::Yaml
    } else if text.starts_with("+++\n") || text.starts_with("+++\r\n") {
        FrontKind::Toml
    } else {
        FrontKind::None
    };
    let mut first = true;

    for line in text.split_inclusive('\n') {
        let content = line.trim_end_matches(['\n', '\r']);
        let trimmed = content.trim_start();

        match front {
            FrontKind::Yaml => {
                let is_end = !first && (content == "---" || content == "...");
                if !first && !is_end && trimmed.starts_with('#') {
                    push(&mut job, line, fmt(font, p.quote));
                } else if !first
                    && !is_end
                    && !trimmed.starts_with('-')
                    && let Some(colon) = content.find(':')
                    && !content[..colon].contains("://")
                {
                    push(&mut job, &line[..colon], fmt(font, p.link));
                    push(&mut job, &line[colon..], fmt(font, p.quote));
                } else {
                    push(&mut job, line, fmt(font, p.rule));
                }
                first = false;
                if is_end {
                    front = FrontKind::None;
                }
                continue;
            }
            FrontKind::Toml => {
                let is_end = !first && content == "+++";
                if !first && !is_end && trimmed.starts_with('#') {
                    push(&mut job, line, fmt(font, p.quote));
                } else if !first && !is_end && trimmed.starts_with('[') && trimmed.ends_with(']') {
                    push(&mut job, line, fmt(font, p.heading));
                } else if !first
                    && !is_end
                    && let Some(eq) = content.find('=')
                {
                    push(&mut job, &line[..eq], fmt(font, p.link));
                    push(&mut job, &line[eq..], fmt(font, p.quote));
                } else {
                    push(&mut job, line, fmt(font, p.rule));
                }
                first = false;
                if is_end {
                    front = FrontKind::None;
                }
                continue;
            }
            FrontKind::None => {}
        }
        first = false;

        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            push(&mut job, line, code_fmt.clone());
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            push(&mut job, line, code_fmt.clone());
            continue;
        }
        if is_heading(trimmed) {
            push(&mut job, line, fmt(font, p.heading));
            continue;
        }
        if trimmed.starts_with('>') {
            push(
                &mut job,
                line,
                TextFormat {
                    italics: true,
                    ..fmt(font, p.quote)
                },
            );
            continue;
        }
        if is_rule(trimmed) {
            push(&mut job, line, fmt(font, p.rule));
            continue;
        }
        if matches!(trimmed.to_ascii_uppercase().as_str(), "[TOC]" | "[[TOC]]" | "[[_TOC_]]") {
            push(&mut job, line, fmt(font, p.marker));
            continue;
        }
        // 脚注定义  [^label]: ...
        if trimmed.starts_with("[^")
            && let Some(end) = trimmed.find("]:")
        {
            let indent = content.len() - trimmed.len();
            let cut = indent + end + 2;
            push(&mut job, &line[..cut], fmt(font, p.link));
            inline(&mut job, &line[cut..], p, font, &code_fmt);
            continue;
        }

        let indent = content.len() - trimmed.len();
        let marker = list_marker_len(trimmed);
        if marker > 0 {
            push(&mut job, &line[..indent], fmt(font, p.normal));
            push(&mut job, &line[indent..indent + marker], fmt(font, p.marker));
            inline(&mut job, &line[indent + marker..], p, font, &code_fmt);
        } else {
            inline(&mut job, line, p, font, &code_fmt);
        }
    }
    job
}

/// 生成说明书源码框的高亮 LayoutJob：与编辑器同款配色，并将行尾空格渲染为淡色 `·` 符号。
pub fn highlight_manual_source(code: &str, theme: ThemeId, font: &FontId) -> LayoutJob {
    let base = build(code, theme, font);
    if base.sections.is_empty() {
        return base;
    }

    let mut trailing_ranges: Vec<Range<usize>> = Vec::new();
    let mut line_start = 0usize;
    for line in code.split_inclusive('\n') {
        let no_eol = line.trim_end_matches(['\n', '\r']);
        let trimmed = no_eol.trim_end_matches(' ');
        if trimmed.len() < no_eol.len() {
            trailing_ranges.push((line_start + trimmed.len())..(line_start + no_eol.len()));
        }
        line_start += line.len();
    }

    if trailing_ranges.is_empty() {
        return base;
    }

    let ws_color = theme.spec().editor.trailing_ws;

    let mut out = LayoutJob::default();
    let mut ti = 0usize;

    for sec in &base.sections {
        let s_start = sec.byte_range.start.0;
        let s_end = sec.byte_range.end.0;
        let mut pos = s_start;
        let mut first_piece = true;

        while ti < trailing_ranges.len() && trailing_ranges[ti].end <= pos {
            ti += 1;
        }

        let mut k = ti;
        while k < trailing_ranges.len() && trailing_ranges[k].start < s_end {
            let tr = &trailing_ranges[k];
            if tr.start > pos {
                out.append(
                    &code[pos..tr.start],
                    if first_piece { sec.leading_space } else { 0.0 },
                    sec.format.clone(),
                );
                first_piece = false;
                pos = tr.start;
            }
            let ov_end = tr.end.min(s_end);
            if ov_end > pos {
                let dots: String = std::iter::repeat_n('\u{00B7}', ov_end - pos).collect();
                let mut wf = sec.format.clone();
                wf.color = ws_color;
                out.append(&dots, if first_piece { sec.leading_space } else { 0.0 }, wf);
                first_piece = false;
                pos = ov_end;
            }
            if tr.end <= s_end {
                k += 1;
                ti = k;
            } else {
                break;
            }
        }

        if pos < s_end {
            out.append(
                &code[pos..s_end],
                if first_piece { sec.leading_space } else { 0.0 },
                sec.format.clone(),
            );
        }
    }

    out
}

fn is_heading(s: &str) -> bool {
    let n = s.bytes().take_while(|&b| b == b'#').count();
    (1..=6).contains(&n) && matches!(s.as_bytes().get(n), None | Some(b' ') | Some(b'\t'))
}

fn is_rule(s: &str) -> bool {
    let compact: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    compact.len() >= 3 && matches!(compact[0], b'-' | b'*' | b'_') && compact.iter().all(|&b| b == compact[0])
}

fn list_marker_len(s: &str) -> usize {
    let b = s.as_bytes();
    let base = if b.len() >= 2 && matches!(b[0], b'-' | b'*' | b'+') && b[1] == b' ' {
        2
    } else {
        let digits = b.iter().take_while(|c| c.is_ascii_digit()).count();
        if (1..=9).contains(&digits)
            && matches!(b.get(digits), Some(b'.') | Some(b')'))
            && b.get(digits + 1) == Some(&b' ')
        {
            digits + 2
        } else {
            return 0;
        }
    };
    // 任务列表 "- [ ] " / "- [x] "
    let rest = &b[base..];
    if rest.len() >= 4 && rest[0] == b'[' && matches!(rest[1], b' ' | b'x' | b'X') && rest[2] == b']' && rest[3] == b' '
    {
        base + 4
    } else {
        base
    }
}

fn is_escaped_at(b: &[u8], i: usize) -> bool {
    let mut cnt = 0usize;
    let mut k = i;
    while k > 0 && b[k - 1] == b'\\' {
        cnt += 1;
        k -= 1;
    }
    cnt % 2 == 1
}

/// 行内元素：`code`、***粗斜体*** / ___粗斜体___、**粗体** / __粗体__、*斜体* / _斜体_、[链接](url) / ![图片](url)。
/// 只在 ASCII 字节处切片，因此对中文等多字节字符是安全的。
fn inline(job: &mut LayoutJob, s: &str, p: &EditorPalette, font: &FontId, code_fmt: &TextFormat) {
    let b = s.as_bytes();
    let normal = fmt(font, p.normal);
    let (mut i, mut start) = (0usize, 0usize);

    while i < b.len() {
        if is_escaped_at(b, i) {
            i += 1;
            continue;
        }
        let mut span: Option<(usize, TextFormat)> = None;
        match b[i] {
            b'`' => {
                if let Some(end) = s[i + 1..].find('`') {
                    span = Some((i + end + 2, code_fmt.clone()));
                }
            }
            b'*' | b'_' => {
                // 1. 三个 * / _ 粗斜体（_ 要求词边界，避免误判）
                if b.get(i + 1) == Some(&b[i])
                    && b.get(i + 2) == Some(&b[i])
                    && b.get(i + 3).is_some_and(|c| *c != b[i] && !c.is_ascii_whitespace())
                    && (b[i] == b'*' || i == 0 || !b[i - 1].is_ascii_alphanumeric())
                    && let Some(end) = s[i + 3..].find(&s[i..i + 3])
                {
                    let close = i + 3 + end;
                    if end > 0
                        && !b[close - 1].is_ascii_whitespace()
                        && b.get(close + 3) != Some(&b[i])
                        && (b[i] == b'*' || !b.get(close + 3).is_some_and(u8::is_ascii_alphanumeric))
                    {
                        span = Some((
                            close + 3,
                            TextFormat {
                                italics: true,
                                ..fmt(font, p.bold)
                            },
                        ));
                    }
                }
                // 2. 两个 * / _ 粗体
                if span.is_none() && b.get(i + 1) == Some(&b[i]) {
                    let delim = &s[i..i + 2];
                    if let Some(end) = s[i + 2..].find(delim)
                        && end > 0
                    {
                        span = Some((i + end + 4, fmt(font, p.bold)));
                    }
                }
                // 3. 单个 * / _ 斜体（_ 要求左侧不是字母数字，避免 snake_case 误判）
                if span.is_none()
                    && b.get(i + 1).is_some_and(|c| !c.is_ascii_whitespace())
                    && (b[i] == b'*' || i == 0 || !b[i - 1].is_ascii_alphanumeric())
                {
                    let ch = b[i] as char;
                    if let Some(end) = s[i + 1..].find(ch) {
                        let close = i + 1 + end;
                        if end > 0 && !b[close - 1].is_ascii_whitespace() && b.get(close + 1) != Some(&b[i]) {
                            span = Some((
                                close + 1,
                                TextFormat {
                                    italics: true,
                                    ..fmt(font, p.normal)
                                },
                            ));
                        }
                    }
                }
            }
            b'~' if b.get(i + 1) == Some(&b'~') => {
                if let Some(end) = s[i + 2..].find("~~")
                    && end > 0
                {
                    let f = fmt(font, p.quote);
                    span = Some((
                        i + end + 4,
                        TextFormat {
                            strikethrough: Stroke::new(1.0, p.quote),
                            ..f
                        },
                    ));
                }
            }
            b'=' if b.get(i + 1) == Some(&b'=') => {
                if let Some(end) = s[i + 2..].find("==")
                    && end > 0
                {
                    span = Some((
                        i + end + 4,
                        TextFormat {
                            background: p.mark_bg,
                            ..fmt(font, p.normal)
                        },
                    ));
                }
            }
            b':' => {
                // :emoji: 短码
                let rest = &b[i + 1..];
                let n = rest
                    .iter()
                    .take(40)
                    .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'+' | b'-'))
                    .count();
                if n > 0 && rest.get(n) == Some(&b':') && emojis::get_by_shortcode(&s[i + 1..i + 1 + n]).is_some() {
                    span = Some((i + n + 2, fmt(font, p.marker)));
                }
            }
            b'<' => {
                // 常用行内 HTML 标签：<u> <mark> <sup> <sub> <kbd> <br> ...
                if let Some(end) = s[i..].find('>') {
                    let tag = &s[i + 1..i + end];
                    let name = tag.trim_start_matches('/').trim_end_matches('/').trim();
                    if !name.is_empty() && name.len() <= 10 && name.bytes().all(|c| c.is_ascii_alphanumeric()) {
                        span = Some((i + end + 1, fmt(font, p.rule)));
                    }
                }
            }
            b'[' if b.get(i + 1) == Some(&b'^') => {
                if let Some(end) = s[i..].find(']') {
                    span = Some((i + end + 1, fmt(font, p.link)));
                }
            }
            b'[' | b'!' => {
                let j = if b[i] == b'!' { i + 1 } else { i };
                if b.get(j) == Some(&b'[')
                    && let Some(close) = s[j..].find("](")
                {
                    let after = j + close + 2;
                    if let Some(paren) = s[after..].find(')') {
                        span = Some((after + paren + 1, fmt(font, p.link)));
                    }
                }
            }
            _ => {}
        }
        if let Some((end, f)) = span {
            push(job, &s[start..i], normal.clone());
            push(job, &s[i..end], f);
            i = end;
            start = end;
        } else {
            i += 1;
        }
    }
    push(job, &s[start..], normal);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_overlay_keeps_section_invariants() {
        let mut hl = Highlighter::default();
        let text = "# Title\nHello **world** hello\n";
        let matches = vec![8..13, 24..29];
        let job = hl.highlight(
            1,
            text,
            ThemeId::ZenHorizon,
            &FontId::monospace(15.0),
            Some(FindOverlay {
                matches: &matches,
                current: Some(1),
                key: 42,
            }),
        );
        assert_eq!(job.text, text);
        let mut cursor = 0usize;
        for sec in &job.sections {
            assert_eq!(sec.byte_range.start.0, cursor);
            assert!(sec.byte_range.start.0 <= sec.byte_range.end.0);
            cursor = sec.byte_range.end.0;
        }
        assert_eq!(cursor, text.len());
        let colored: Vec<_> = job
            .sections
            .iter()
            .filter(|s| s.format.background != Color32::TRANSPARENT)
            .map(|s| s.byte_range.start.0..s.byte_range.end.0)
            .collect();
        assert_eq!(colored, vec![8..13, 24..29]);
    }

    #[test]
    fn manual_source_marks_trailing_spaces_only_and_keeps_invariants() {
        let code = "  缩进保留  \n普通行  \n+++ \ntitle = \"hi\"";
        for id in ThemeId::ALL {
            let job = highlight_manual_source(code, id, &FontId::monospace(14.0));
            assert_eq!(job.text, "  缩进保留··\n普通行··\n+++·\ntitle = \"hi\"");
            let mut cursor = 0usize;
            for sec in &job.sections {
                assert_eq!(sec.byte_range.start.0, cursor);
                assert!(sec.byte_range.start.0 <= sec.byte_range.end.0);
                cursor = sec.byte_range.end.0;
            }
            assert_eq!(cursor, job.text.len());
        }
    }

    #[test]
    fn bold_italic_delimiters_highlight_completely() {
        let code = "这是 ***非常重要*** 的提示，或 ___同样效果___。";
        let job = highlight_manual_source(code, ThemeId::ZenHorizon, &FontId::monospace(14.0));
        let bold_col = ThemeId::ZenHorizon.spec().editor.bold;

        let spans: Vec<(&str, bool, Color32)> = job
            .sections
            .iter()
            .map(|s| {
                (
                    &job.text[s.byte_range.start.0..s.byte_range.end.0],
                    s.format.italics,
                    s.format.color,
                )
            })
            .collect();

        assert!(
            spans.contains(&("***非常重要***", true, bold_col)),
            "missing full *** span: {spans:?}"
        );
        assert!(
            spans.contains(&("___同样效果___", true, bold_col)),
            "missing full ___ span: {spans:?}"
        );
    }

    #[test]
    fn rebuilds_on_mid_frame_text_mutation_and_reuses_after_version_bump() {
        let mut hl = Highlighter::default();
        let font = FontId::monospace(15.0);

        let empty_job = hl.highlight(1, "", ThemeId::ZenHorizon, &font, None);
        assert_eq!(empty_job.text, "");
        assert_eq!(hl.text_gen, 1);

        let before = "ppp\n欢迎通过";
        let j1 = hl.highlight(1, before, ThemeId::ZenHorizon, &font, None);
        assert_eq!(j1.text, before);
        assert_eq!(hl.text_gen, 2);

        // 模拟同一帧内 TextEdit 插入字符后再次调用 layouter，此时 doc.version 尚未自增
        let after = "pppp\n欢迎通过";
        let j2 = hl.highlight(1, after, ThemeId::ZenHorizon, &font, None);
        assert_eq!(j2.text, after);
        assert_eq!(hl.text_gen, 3);

        // 下一帧 doc.version 自增后，文本未再变化，应直接复用缓存不再重建
        let j3 = hl.highlight(2, after, ThemeId::ZenHorizon, &font, None);
        assert_eq!(j3.text, after);
        assert_eq!(hl.text_gen, 3);

        // 同长度字符替换且 version 未变时也必须重建
        let same_len_a = "pppa\n欢迎";
        let _ = hl.highlight(2, same_len_a, ThemeId::ZenHorizon, &font, None);
        assert_eq!(hl.text_gen, 4);
        let same_len_b = "pppb\n欢迎";
        let j4 = hl.highlight(2, same_len_b, ThemeId::ZenHorizon, &font, None);
        assert_eq!(j4.text, same_len_b);
        assert_eq!(hl.text_gen, 5);
    }

    #[test]
    fn find_overlay_ignores_stale_mid_utf8_or_out_of_bounds_ranges() {
        let mut hl = Highlighter::default();
        let text = "pppp\n欢迎通过";
        let base = hl.highlight(1, text, ThemeId::ZenHorizon, &FontId::monospace(15.0), None);

        let cases: [&[Range<usize>]; 4] = [
            std::slice::from_ref(&(6..9)),
            std::slice::from_ref(&(0..999)),
            &[4..8, 6..10],
            std::slice::from_ref(&Range { start: 8, end: 5 }),
        ];
        for invalid in cases {
            let job = apply_find_overlay(&base, invalid, Some(0), ThemeId::ZenHorizon);
            assert_eq!(job.text, text);
            let mut cursor = 0usize;
            for sec in &job.sections {
                assert_eq!(sec.byte_range.start.0, cursor);
                assert!(sec.byte_range.start.0 <= sec.byte_range.end.0);
                assert!(job.text.is_char_boundary(sec.byte_range.start.0));
                assert!(job.text.is_char_boundary(sec.byte_range.end.0));
                cursor = sec.byte_range.end.0;
            }
            assert_eq!(cursor, text.len());
        }
    }

    #[test]
    fn highlight_reuses_arc_without_cloning_and_detects_large_mid_frame_mutation() {
        let mut hl = Highlighter::default();
        let font = FontId::monospace(15.0);
        let mut doc_a = "# Title\n".to_string();
        doc_a.push_str(&"a".repeat(600));
        doc_a.push_str("\nend");

        let (j1, _) = hl.highlight_inner(10, &doc_a, ThemeId::ZenHorizon, &font, None, false);
        let (j2, _) = hl.highlight_inner(10, &doc_a, ThemeId::ZenHorizon, &font, None, false);
        assert!(Arc::ptr_eq(&j1, &j2), "同一版本应零拷贝复用 Arc<LayoutJob>");

        // 大文档（>256 字节）同长度中间字符变更，且版本号未变但处于帧内二次布局态时，必须检测到变更
        let mut doc_b = doc_a.clone();
        let mid_idx = doc_b.len() / 2;
        doc_b.replace_range(mid_idx..mid_idx + 1, "b");
        assert_eq!(doc_a.len(), doc_b.len());

        let (j3, _) = hl.highlight_inner(10, &doc_b, ThemeId::ZenHorizon, &font, None, true);
        assert!(!Arc::ptr_eq(&j1, &j3), "帧内中间字符变更必须重建 LayoutJob");
        assert_eq!(j3.text, doc_b);

        // 版本号递增且文本未再变化时复用同一个 Arc
        let (j4, _) = hl.highlight_inner(11, &doc_b, ThemeId::ZenHorizon, &font, None, false);
        assert!(Arc::ptr_eq(&j3, &j4));
    }

    #[test]
    fn trailing_hard_break_spaces_respects_count_tab_crlf_and_fences() {
        let sample = "\
normal  \n\
single \n\
three   \r\n\
tab_after  \t\n\
```rust  \n\
code_two  \n\
```  \n\
after  ";
        let ranges = find_trailing_hard_break_spaces(sample);
        let slices: Vec<&str> = ranges.iter().map(|r| &sample[r.clone()]).collect();
        assert_eq!(slices, vec!["  ", "   ", "  "]);
        assert_eq!(ranges.len(), 3);
        assert_eq!(&sample[ranges[0].start - 6..ranges[0].end], "normal  ");
        assert_eq!(&sample[ranges[1].start - 5..ranges[1].end], "three   ");
        assert_eq!(&sample[ranges[2].start - 5..ranges[2].end], "after  ");

        // 波浪线围栏代码块同样排除
        let tilde = "~~~py\nx  \n~~~\nout  \n";
        let r2 = find_trailing_hard_break_spaces(tilde);
        assert_eq!(r2.len(), 1);
        assert_eq!(&tilde[r2[0].start - 3..r2[0].end], "out  ");
    }

    #[test]
    fn line_index_and_galley_row_meta_track_wrapping() {
        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        crate::theme::apply(&ctx, ThemeId::ZenHorizon);

        let text = "第一行\n这是一段非常非常长一定会产生自动换行的文本用于验证行号映射\n第三行  ";
        let mut hl = Highlighter::default();
        assert_eq!(hl.ensure_line_index(1, text), 3);
        assert_eq!(hl.line_start_chars(), &[0, 4, 34]);
        assert_eq!(
            hl.trailing_ws(),
            &[TrailingWsLine {
                line_1based: 3,
                char_range: 37..39
            }]
        );

        let font = FontId::new(15.0, egui::FontFamily::Name("editor".into()));
        let raw = egui::RawInput::default();
        let mut out = ctx.run_ui(raw, |ui| {
            let galley = hl.layout_galley(ui, 1, text, ThemeId::ZenHorizon, &font, 120.0, None, false);
            let (_, meta) = hl.galley_rows_meta().unwrap();
            assert_eq!(galley.rows.len(), meta.len());
            assert!(meta.len() > 3, "second line should wrap into multiple visual rows");
            assert_eq!(
                meta[0],
                RowLineInfo {
                    line_1based: 1,
                    is_first: true,
                    start_char: 0
                }
            );
            assert_eq!(
                meta[1],
                RowLineInfo {
                    line_1based: 2,
                    is_first: true,
                    start_char: 4
                }
            );
            assert_eq!(meta[2].line_1based, 2);
            assert!(!meta[2].is_first);
            let last = meta.last().unwrap();
            assert_eq!(last.line_1based, 3);
            assert!(last.is_first);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn line_index_fast_conversions_match_scalar_across_utf8_and_crlf() {
        let text = "Hello\r\n你好世界🦀\r\n\n结尾行";
        let mut hl = Highlighter::default();
        hl.ensure_line_index(1, text);
        assert!(hl.is_line_index_synced(1, text.len()));
        assert_eq!(hl.total_chars(), text.chars().count());

        let total_c = text.chars().count();
        for c in 0..=total_c {
            let expected_b = crate::editor::char_to_byte(text, c);
            assert_eq!(hl.char_to_byte_fast(text, c), expected_b, "char={c}");
        }
        for b in 0..=text.len() {
            let expected_c = crate::editor::byte_to_char(text, b);
            assert_eq!(hl.byte_to_char_fast(text, b), expected_c, "byte={b}");
        }

        // 模拟 TextEdit 帧内改字后 doc.bump_version() -> bind_bumped_version(2, updated)
        let updated = "Hello!\r\n你好世界🦀\r\n新增一行";
        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let _ = hl.layout_galley(
                ui,
                1,
                updated,
                ThemeId::ZenHorizon,
                &FontId::monospace(14.0),
                400.0,
                None,
                true,
            );
        });
        out.textures_delta.clear();
        assert!(!hl.is_line_index_synced(1, updated.len()));

        hl.bind_bumped_version(2, updated);
        assert!(hl.is_line_index_synced(2, updated.len()));
        assert_eq!(hl.total_chars(), updated.chars().count());
    }

    fn assert_galley_uvs_match_fresh_atlas(ui: &egui::Ui, galley: &Galley) {
        let fresh = ui.fonts_mut(|f| f.layout_job((*galley.job).clone()));
        assert_eq!(
            galley.rows.len(),
            fresh.rows.len(),
            "row count mismatch vs fresh layout"
        );
        let atlas = ui.fonts(|f| f.image());
        let mut checked = 0usize;
        for (row, fresh_row) in galley.rows.iter().zip(fresh.rows.iter()) {
            assert_eq!(row.glyphs.len(), fresh_row.glyphs.len(), "glyph count mismatch");
            for (g, fg) in row.glyphs.iter().zip(fresh_row.glyphs.iter()) {
                assert_eq!(
                    g.uv_rect, fg.uv_rect,
                    "stale uv_rect for {:?}: cached={:?} fresh={:?}",
                    g.chr, g.uv_rect, fg.uv_rect
                );
                if !g.uv_rect.is_nothing() {
                    let x0 = g.uv_rect.min[0] as usize;
                    let x1 = g.uv_rect.max[0] as usize;
                    let y0 = g.uv_rect.min[1] as usize;
                    let y1 = g.uv_rect.max[1] as usize;
                    assert!(
                        x1 <= atlas.width() && y1 <= atlas.height(),
                        "uv_rect out of atlas bounds {:?} for {:?} (atlas {}x{})",
                        g.uv_rect,
                        g.chr,
                        atlas.width(),
                        atlas.height()
                    );
                    let has_ink = (y0..y1).any(|py| (x0..x1).any(|px| atlas[(px, py)].a() > 0));
                    assert!(has_ink, "uv_rect points to empty transparent texels for {:?}", g.chr);
                    checked += 1;
                }
            }
        }
        assert!(checked > 10, "expected to verify non-empty glyphs, got {checked}");
    }

    #[test]
    fn layout_galley_invalidates_after_mid_pass_light_dark_theme_switch() {
        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        crate::theme::apply(&ctx, ThemeId::ZenHorizon);

        let text = "# DevDeck — 全栈本地开发工作台设计文档\n\n\
            > 定位：面向 Windows 全栈开发者的极致轻量级本地开发控制台。\n\n\
            采用 `原生 HTML / CSS / TypeScript`（零框架）。\n";
        let font = FontId::new(15.0, egui::FontFamily::Name("editor".into()));
        let mut hl = Highlighter::default();

        // Pass 1: 浅色主题初始布局（同时在图集中塞入其它字符，模拟顶栏/侧栏/预览）
        let mut g_light_1 = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let _ = ui.fonts_mut(|f| {
                f.layout_no_wrap(
                    "ThunderMD 文件 文章 大纲 搜索 预览标题".into(),
                    FontId::proportional(20.0),
                    Color32::BLACK,
                )
            });
            g_light_1 = Some(hl.layout_galley(ui, 1, text, ThemeId::ZenHorizon, &font, 480.0, None, false));
        });
        out.textures_delta.clear();

        // Pass 2: 模拟在顶栏/快捷键中帧内切换为深色主题，随后同一帧内渲染编辑器
        let mut g_dark_same_pass = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            crate::theme::apply(&ctx, ThemeId::CarbonGold);
            g_dark_same_pass = Some(hl.layout_galley(ui, 1, text, ThemeId::CarbonGold, &font, 480.0, None, false));
        });
        out.textures_delta.clear();

        // Pass 3: 下一帧 epaint::Fonts::begin_pass 因 TextOptions 变化清空字体图集；
        // 模拟预览/侧栏先在新图集中分配不同字形，再渲染编辑器
        let mut g_dark_next_pass = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let _ = ui.fonts_mut(|f| {
                f.layout_no_wrap(
                    "另一批完全不同的大号粗体预览字符ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789".into(),
                    FontId::new(26.0, egui::FontFamily::Name("bold".into())),
                    Color32::WHITE,
                )
            });
            let g = hl.layout_galley(ui, 1, text, ThemeId::CarbonGold, &font, 480.0, None, false);
            assert_galley_uvs_match_fresh_atlas(ui, &g);
            g_dark_next_pass = Some(g);
        });
        out.textures_delta.clear();
        assert!(
            !Arc::ptr_eq(g_dark_same_pass.as_ref().unwrap(), g_dark_next_pass.as_ref().unwrap()),
            "图集因深浅切换重建后，必须放弃旧图集的缓存 Galley"
        );

        // Pass 4: 稳定空闲帧必须继续 O(1) 复用同一 Arc<Galley>
        let mut g_dark_idle = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let g = hl.layout_galley(ui, 1, text, ThemeId::CarbonGold, &font, 480.0, None, false);
            assert_galley_uvs_match_fresh_atlas(ui, &g);
            g_dark_idle = Some(g);
        });
        out.textures_delta.clear();
        assert!(
            Arc::ptr_eq(g_dark_next_pass.as_ref().unwrap(), g_dark_idle.as_ref().unwrap()),
            "无图集变化时应继续零拷贝复用 Arc<Galley>"
        );

        // Pass 5 -> Pass 6: 再从深色切回浅色（复现截图 2 文字消失场景）
        let mut g_back_light_same = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            crate::theme::apply(&ctx, ThemeId::ZenHorizon);
            g_back_light_same = Some(hl.layout_galley(ui, 1, text, ThemeId::ZenHorizon, &font, 480.0, None, false));
        });
        out.textures_delta.clear();

        let mut g_back_light_next = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let g = hl.layout_galley(ui, 1, text, ThemeId::ZenHorizon, &font, 480.0, None, false);
            assert_galley_uvs_match_fresh_atlas(ui, &g);
            g_back_light_next = Some(g);
        });
        out.textures_delta.clear();
        assert!(
            !Arc::ptr_eq(g_back_light_same.as_ref().unwrap(), g_back_light_next.as_ref().unwrap()),
            "深色切回浅色后，必须放弃旧图集的缓存 Galley"
        );
    }

    #[test]
    fn layout_galley_invalidates_background_tab_after_roundtrip_theme_switch() {
        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        crate::theme::apply(&ctx, ThemeId::ZenHorizon);

        let text_a = "# 标签A\n后台标签正文与中文字符测试\n";
        let text_b = "# 标签B\n切换主题期间活跃的标签页\n";
        let font = FontId::new(15.0, egui::FontFamily::Name("editor".into()));
        let mut hl_a = Highlighter::default();
        let mut hl_b = Highlighter::default();

        // Pass 1: 浅色下渲染标签 A
        let mut g_a_before = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let _ = ui.fonts_mut(|f| {
                f.layout_no_wrap(
                    "占位字符用于偏移旧图集位置ABCDEFGHIJ".into(),
                    FontId::proportional(22.0),
                    Color32::BLACK,
                )
            });
            g_a_before = Some(hl_a.layout_galley(ui, 1, text_a, ThemeId::ZenHorizon, &font, 400.0, None, false));
        });
        out.textures_delta.clear();

        // Pass 2..5: 切到标签 B，完成 浅色 -> 深色 -> 浅色 往返切换（标签 A 全程未渲染）
        crate::theme::apply(&ctx, ThemeId::CarbonGold);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let _ = hl_b.layout_galley(ui, 1, text_b, ThemeId::CarbonGold, &font, 400.0, None, false);
        });
        out.textures_delta.clear();

        crate::theme::apply(&ctx, ThemeId::ZenHorizon);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let _ = hl_b.layout_galley(ui, 1, text_b, ThemeId::ZenHorizon, &font, 400.0, None, false);
        });
        out.textures_delta.clear();

        // Pass 6: 切回标签 A（主题名仍是 ZenHorizon，但底层图集已重建！）
        let mut g_a_after = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let g = hl_a.layout_galley(ui, 1, text_a, ThemeId::ZenHorizon, &font, 400.0, None, false);
            assert_galley_uvs_match_fresh_atlas(ui, &g);
            g_a_after = Some(g);
        });
        out.textures_delta.clear();
        assert!(
            !Arc::ptr_eq(g_a_before.as_ref().unwrap(), g_a_after.as_ref().unwrap()),
            "浅->深->浅往返后切回后台标签页，必须重建 Galley 而非复用旧图集缓存"
        );
    }

    #[test]
    fn layout_galley_invalidates_after_deferred_set_fonts() {
        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        crate::theme::apply(&ctx, ThemeId::ZenHorizon);

        let text = "# 延迟字体切换测试\nMixed CJK 与 ASCII 文本 12345\n";
        let font = FontId::new(15.0, egui::FontFamily::Name("editor".into()));
        let mut hl = Highlighter::default();

        // 模拟帧内已排版过文本后调用 set_fonts（deferred 到下一帧生效）
        let mut g_before_fonts = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let _ = ui.fonts_mut(|f| f.layout_no_wrap("先触发used".into(), FontId::proportional(14.0), Color32::BLACK));
            let mut defs = ui.fonts(|f| f.definitions().clone());
            defs.font_data.insert(
                "dummy_copy".into(),
                Arc::new(egui::FontData::from_static(
                    include_bytes!("../Cargo.toml"), // 仅用于构造不同的 FontDefinitions；不加入任何 family
                )),
            );
            ctx.set_fonts(defs);
            g_before_fonts = Some(hl.layout_galley(ui, 1, text, ThemeId::ZenHorizon, &font, 400.0, None, false));
        });
        out.textures_delta.clear();

        let mut g_after_fonts = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let _ = ui.fonts_mut(|f| {
                f.layout_no_wrap("偏移新图集位置XYZ".into(), FontId::proportional(20.0), Color32::BLACK)
            });
            let g = hl.layout_galley(ui, 1, text, ThemeId::ZenHorizon, &font, 400.0, None, false);
            assert_galley_uvs_match_fresh_atlas(ui, &g);
            g_after_fonts = Some(g);
        });
        out.textures_delta.clear();
        assert!(
            !Arc::ptr_eq(g_before_fonts.as_ref().unwrap(), g_after_fonts.as_ref().unwrap()),
            "延迟生效的 set_fonts 重建 Fonts 后，必须重建缓存 Galley"
        );
    }

    #[test]
    fn layout_galley_invalidates_after_atlas_overflow_clear() {
        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        crate::theme::apply(&ctx, ThemeId::ZenHorizon);

        let text = "# 图集自动清空测试\nMixed CJK 与 ASCII 文本 12345\n";
        let font = FontId::new(15.0, egui::FontFamily::Name("editor".into()));
        let mut hl = Highlighter::default();

        // 模拟图集填充率超过 80% 触发 epaint 自动清空（主题与字体均不变）
        let raw_small_atlas = || egui::RawInput {
            max_texture_side: Some(1024),
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw_small_atlas(), |ui| {
            let g = hl.layout_galley(ui, 1, text, ThemeId::ZenHorizon, &font, 400.0, None, false);
            assert_galley_uvs_match_fresh_atlas(ui, &g);
        });
        out.textures_delta.clear();

        // 持续在大字号下光栅化不重复字符直到图集填充率 > 0.8
        let mut fill = 0.0_f32;
        let mut g_before_overflow = None;
        let mut batch_idx = 0u32;
        while fill <= 0.8 && batch_idx < 20 {
            let mut out = ctx.run_ui(raw_small_atlas(), |ui| {
                g_before_overflow = Some(hl.layout_galley(ui, 1, text, ThemeId::ZenHorizon, &font, 400.0, None, false));
                let sz = 64.0 + (batch_idx as f32) * 3.0;
                let s: String = (0x4E00u32 + batch_idx * 40..0x4E00u32 + (batch_idx + 1) * 40)
                    .filter_map(char::from_u32)
                    .collect();
                let _ = ui.fonts_mut(|f| f.layout_no_wrap(s, FontId::proportional(sz), Color32::BLACK));
                fill = ui.fonts(|f| f.font_atlas_fill_ratio());
            });
            out.textures_delta.clear();
            batch_idx += 1;
        }
        assert!(fill > 0.8, "failed to push atlas fill_ratio above 0.8 (got {fill})");

        // 下一帧 begin_pass 会清空图集；随后渲染编辑器必须重新排版而不是复用旧 Galley
        let mut g_after_overflow = None;
        let mut out = ctx.run_ui(raw_small_atlas(), |ui| {
            let g = hl.layout_galley(ui, 1, text, ThemeId::ZenHorizon, &font, 400.0, None, false);
            assert_galley_uvs_match_fresh_atlas(ui, &g);
            g_after_overflow = Some(g);
        });
        out.textures_delta.clear();
        assert!(
            !Arc::ptr_eq(g_before_overflow.as_ref().unwrap(), g_after_overflow.as_ref().unwrap()),
            "图集超 80% 自动清空重建后，必须放弃旧图集的缓存 Galley"
        );
    }

    #[test]
    fn layout_galley_idle_hit_defers_same_frame_set_fonts_until_next_pass() {
        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        crate::theme::apply(&ctx, ThemeId::ZenHorizon);

        let text = "# 空闲复用保护\n中文与 ASCII 混合段落 12345\n";
        let font = FontId::new(15.0, egui::FontFamily::Name("editor".into()));
        let mut hl = Highlighter::default();

        // Pass 1: 首次排版填充缓存
        let mut g1 = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            g1 = Some(hl.layout_galley(ui, 1, text, ThemeId::ZenHorizon, &font, 420.0, None, false));
        });
        out.textures_delta.clear();

        // Pass 2: 无任何其它文本排版，仅靠 layout_galley 空闲命中缓存，随后同帧调用 set_fonts。
        // font_atlas_epoch_for 必须已标记 used_since_begin_pass = true，从而让 set_fonts 延迟到 Pass 3，
        // 避免把 Pass 2 已绘制的缓存 Galley 背后的图集抽空。
        let mut g2 = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let g = hl.layout_galley(ui, 1, text, ThemeId::ZenHorizon, &font, 420.0, None, false);
            assert!(Arc::ptr_eq(g1.as_ref().unwrap(), &g), "Pass 2 应命中缓存");
            let mut defs = ui.fonts(|f| f.definitions().clone());
            defs.font_data.insert(
                "dummy_defer_guard".into(),
                Arc::new(egui::FontData::from_static(include_bytes!("../Cargo.toml"))),
            );
            ctx.set_fonts(defs);
            // 同帧立即校验：当前图集尚未被抽空，缓存 Galley 仍完全有效
            assert_galley_uvs_match_fresh_atlas(ui, &g);
            g2 = Some(g);
        });
        out.textures_delta.clear();

        // Pass 3: 延迟的 set_fonts 在 begin_pass 生效，图集重建，必须放弃旧 Galley 并重新排版
        let mut g3 = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let _ = ui.fonts_mut(|f| {
                f.layout_no_wrap(
                    "偏移新图集位置987654321".into(),
                    FontId::proportional(22.0),
                    Color32::BLACK,
                )
            });
            let g = hl.layout_galley(ui, 1, text, ThemeId::ZenHorizon, &font, 420.0, None, false);
            assert_galley_uvs_match_fresh_atlas(ui, &g);
            g3 = Some(g);
        });
        out.textures_delta.clear();
        assert!(
            !Arc::ptr_eq(g2.as_ref().unwrap(), g3.as_ref().unwrap()),
            "Pass 3 字体定义生效后必须重建 Galley"
        );
    }

    #[test]
    fn layout_galley_invalidates_across_dpi_zoom_and_theme_switches_with_overlay() {
        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        crate::theme::apply(&ctx, ThemeId::ZenHorizon);

        let text = "# DPI 与缩放叠加测试\nSearch target 中文目标与 `code` 段落\nSearch target 第二行\n";
        let font = FontId::new(15.0, egui::FontFamily::Name("editor".into()));
        let mut hl = Highlighter::default();
        let m1_start = text.find("Search").unwrap();
        let m2_start = text.rfind("Search").unwrap();
        let matches = vec![m1_start..m1_start + 6, m2_start..m2_start + 6];

        let steps = [
            (1.0_f32, ThemeId::ZenHorizon),
            (1.5, ThemeId::CarbonGold),
            (2.0, ThemeId::ScarletStreak),
            (1.25, ThemeId::TitaniumGlass),
            (1.0, ThemeId::AtelierContrast),
            (1.0, ThemeId::ZenHorizon),
        ];

        let mut prev_galley: Option<Arc<Galley>> = None;
        for (idx, (zoom, theme_id)) in steps.into_iter().enumerate() {
            ctx.set_zoom_factor(zoom);
            crate::theme::apply(&ctx, theme_id);
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let overlay = Some(FindOverlay {
                    matches: &matches,
                    current: Some(idx % matches.len()),
                    key: 77,
                });
                let g = hl.layout_galley(ui, 1, text, theme_id, &font, 460.0, overlay, false);
                assert_galley_uvs_match_fresh_atlas(ui, &g);
                if let Some(prev) = &prev_galley {
                    assert!(!Arc::ptr_eq(prev, &g), "zoom/theme 变化后不应复用旧 Galley");
                }
                prev_galley = Some(g);
            });
            out.textures_delta.clear();

            // 紧随其后的空闲帧应继续零拷贝复用
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let overlay_idle = Some(FindOverlay {
                    matches: &matches,
                    current: Some(idx % matches.len()),
                    key: 77,
                });
                let g = hl.layout_galley(ui, 1, text, theme_id, &font, 460.0, overlay_idle, false);
                assert!(
                    Arc::ptr_eq(prev_galley.as_ref().unwrap(), &g),
                    "同 zoom/theme/overlay 空闲帧应复用同一 Arc<Galley>"
                );
            });
            out.textures_delta.clear();
        }
    }
}
