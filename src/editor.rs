//! 编辑器面板：TextEdit 包装、编程式 EditOps（单步撤销）、括号/围栏自动补全、跳转到偏移。

use crate::clipboard;
use crate::commands::Command;
use crate::convert;
use crate::document::Document;
use crate::highlight::FindOverlay;
use eframe::egui::{
    self, Align, Event, FontFamily, ImeEvent, Key, TextEdit,
    text::{CCursor, CCursorRange},
    vec2,
};
use std::ops::Range;
use std::path::{Path, PathBuf};

pub fn editor_id(uid: u64) -> egui::Id {
    egui::Id::unique(("editor_text", uid))
}

/// 字符索引 -> UTF-8 字节偏移（超界则钳位到字符串末尾）。
pub fn char_to_byte(s: &str, char_idx: usize) -> usize {
    s.char_indices().nth(char_idx).map(|(b, _)| b).unwrap_or(s.len())
}

/// UTF-8 字节偏移 -> 字符索引（自动向下对齐到最近 char 边界）。
pub fn byte_to_char(s: &str, byte_idx: usize) -> usize {
    let mut b = byte_idx.min(s.len());
    while b > 0 && !s.is_char_boundary(b) {
        b -= 1;
    }
    s[..b].chars().count()
}

pub fn sorted_char_range(r: CCursorRange) -> Range<usize> {
    let a = r.primary.index.0;
    let b = r.secondary.index.0;
    a.min(b)..a.max(b)
}

fn clamp_cursor_and_selection_with_max(ctx: &egui::Context, uid: u64, max_c: usize) -> Option<(usize, Range<usize>)> {
    let state = egui::TextEdit::load_state(ctx, editor_id(uid))?;
    let cr = state.cursor.char_range()?;
    let primary = cr.primary.index.0.min(max_c);
    let r = sorted_char_range(cr);
    Some((primary, r.start.min(max_c)..r.end.min(max_c)))
}

pub fn current_cursor_and_selection_chars(ctx: &egui::Context, uid: u64, text: &str) -> (usize, Range<usize>) {
    if egui::TextEdit::load_state(ctx, editor_id(uid))
        .and_then(|s| s.cursor.char_range())
        .is_none()
    {
        return (0, 0..0);
    }
    let max_c = text.chars().count();
    clamp_cursor_and_selection_with_max(ctx, uid, max_c).unwrap_or((0, 0..0))
}

/// 读取当前光标和选区字符偏移：当 `Highlighter` 行索引已同步时直接 O(1) 读取缓存总字符数，避免全文扫描。
pub fn current_cursor_and_selection_chars_cached(ctx: &egui::Context, doc: &Document) -> (usize, Range<usize>) {
    if egui::TextEdit::load_state(ctx, editor_id(doc.uid))
        .and_then(|s| s.cursor.char_range())
        .is_none()
    {
        return (0, 0..0);
    }
    let max_c = if doc.hl.is_line_index_synced(doc.version, doc.text.len()) {
        doc.hl.total_chars()
    } else {
        doc.text.chars().count()
    };
    clamp_cursor_and_selection_with_max(ctx, doc.uid, max_c).unwrap_or((0, 0..0))
}

pub fn current_selection_chars(ctx: &egui::Context, uid: u64, text: &str) -> Range<usize> {
    current_cursor_and_selection_chars(ctx, uid, text).1
}

pub fn current_cursor_byte(ctx: &egui::Context, doc: &Document) -> usize {
    let (_, r) = current_cursor_and_selection_chars_cached(ctx, doc);
    doc.hl.char_to_byte_fast(&doc.text, r.start)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorPosition {
    /// 1-based 行号
    pub line: usize,
    /// 1-based 列号（按 Unicode 标量值计数）
    pub col: usize,
    /// 选区包含的字符数（无选区时为 0，按 Unicode 标量值计数）
    pub selected_chars: usize,
}

/// 纯函数计算主光标的 1-based 行列号与选区字数（正确处理中文、Emoji 与 `\r\n`）。
#[cfg(test)]
pub fn compute_cursor_position(text: &str, primary_char: usize, sel_chars: Range<usize>) -> CursorPosition {
    let sel_start = sel_chars.start.min(sel_chars.end);
    let sel_end = sel_chars.start.max(sel_chars.end);
    let stop_at = primary_char.max(sel_end);

    let mut line = 1usize;
    let mut col = 1usize;
    let mut selected_chars = 0usize;
    let mut chars = text.chars().peekable();
    let mut idx = 0usize;

    while idx < stop_at {
        let Some(ch) = chars.next() else {
            break;
        };
        let crlf_cr = ch == '\r' && chars.peek() == Some(&'\n');
        if idx < primary_char {
            if ch == '\n' {
                line += 1;
                col = 1;
            } else if !crlf_cr {
                col += 1;
            }
        }
        if idx >= sel_start && idx < sel_end && !crlf_cr {
            selected_chars += 1;
        }
        idx += 1;
    }

    CursorPosition {
        line,
        col,
        selected_chars,
    }
}

/// 利用 `Highlighter` 已缓存的行起始字符索引，以 O(log L) 计算当前光标行列与选区字符数。
pub fn cursor_position_cached(ctx: &egui::Context, doc: &Document) -> CursorPosition {
    let (primary, sel) = current_cursor_and_selection_chars_cached(ctx, doc);
    let starts = doc.hl.line_start_chars();
    let line_idx = starts.partition_point(|&s| s <= primary).saturating_sub(1);
    CursorPosition {
        line: line_idx + 1,
        col: primary.saturating_sub(starts[line_idx]) + 1,
        selected_chars: sel.end.saturating_sub(sel.start),
    }
}

/// 解析 `Ctrl+G` 跳转到行输入：支持 `"行"` 或 `"行:列"`（支持全角冒号 `：`；均 1-based）。
pub fn parse_goto_line_input(input: &str) -> Option<(usize, Option<usize>)> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    if let Some((l_str, c_str)) = s.split_once([':', '：']) {
        let line = l_str.trim().parse::<usize>().ok()?;
        let col = c_str.trim().parse::<usize>().ok()?;
        Some((line, Some(col)))
    } else {
        let line = s.parse::<usize>().ok()?;
        Some((line, None))
    }
}

/// 将 1-based `(行, 可选列)` 解析并钳位到文本中的合法 UTF-8 字节偏移。
pub fn resolve_goto_byte_offset(text: &str, line_1based: usize, col_1based: Option<usize>) -> usize {
    let target_line = line_1based.max(1);
    let target_col = col_1based.unwrap_or(1).max(1);
    let mut line_start = 0usize;
    let mut last_line = "";
    let mut last_start = 0usize;

    for (idx, raw_line) in text.split('\n').enumerate() {
        let content = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        last_line = content;
        last_start = line_start;
        if idx + 1 == target_line {
            let col_off = content
                .char_indices()
                .nth(target_col - 1)
                .map(|(b, _)| b)
                .unwrap_or(content.len());
            return line_start + col_off;
        }
        line_start += raw_line.len() + 1;
    }

    let col_off = last_line
        .char_indices()
        .nth(target_col - 1)
        .map(|(b, _)| b)
        .unwrap_or(last_line.len());
    last_start + col_off
}

/// 编程式修改文本：一次调用 = 一个撤销点（确保一次 Ctrl+Z 精确回到修改前）。
pub fn apply_edit(
    ctx: &egui::Context,
    doc: &mut Document,
    edit: impl FnOnce(&mut String, CCursorRange) -> CCursorRange,
) {
    let id = editor_id(doc.uid);
    let mut state = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
    let default_pos = CCursor::new(doc.text.chars().count());
    let before = state
        .cursor
        .char_range()
        .unwrap_or_else(|| CCursorRange::one(default_pos));
    let mut undoer = state.undoer();
    undoer.add_undo(&(before, doc.text.clone()));

    let after = edit(&mut doc.text, before);

    undoer.add_undo(&(after, doc.text.clone()));
    state.set_undoer(undoer);
    state.cursor.set_char_range(Some(after));
    state.store(ctx, id);

    doc.refresh_dirty();
    doc.bump_version();
    doc.find.invalidate();
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutoPairInput {
    Text(String),
    Backspace,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextPatch {
    pub replace_bytes: Range<usize>,
    pub insert: String,
    pub new_sel_chars: Range<usize>,
}

impl TextPatch {
    pub fn apply(&self, text: &mut String) -> CCursorRange {
        text.replace_range(self.replace_bytes.clone(), &self.insert);
        if self.new_sel_chars.start == self.new_sel_chars.end {
            CCursorRange::one(CCursor::new(self.new_sel_chars.start))
        } else {
            CCursorRange::two(
                CCursor::new(self.new_sel_chars.start),
                CCursor::new(self.new_sel_chars.end),
            )
        }
    }
}

pub fn apply_text_patch(ctx: &egui::Context, doc: &mut Document, patch: TextPatch) {
    apply_edit(ctx, doc, |text, _| patch.apply(text));
}

pub fn selected_text(ctx: &egui::Context, doc: &Document) -> Option<String> {
    let r = current_selection_chars(ctx, doc.uid, &doc.text);
    if r.start < r.end {
        let b0 = char_to_byte(&doc.text, r.start);
        let b1 = char_to_byte(&doc.text, r.end);
        Some(doc.text[b0..b1].to_string())
    } else {
        None
    }
}

/// 在当前光标或选区位置插入纯文本（统一换行、可一次 Ctrl+Z 撤销）。
pub fn insert_text(ctx: &egui::Context, doc: &mut Document, insertion: &str) {
    let norm = insertion.replace("\r\n", "\n").replace('\r', "\n");
    apply_edit(ctx, doc, |text, before| {
        let r = sorted_char_range(before);
        let max_c = text.chars().count();
        let c0 = r.start.min(max_c);
        let c1 = r.end.min(max_c);
        let b0 = char_to_byte(text, c0);
        let b1 = char_to_byte(text, c1);
        text.replace_range(b0..b1, &norm);
        let after_c = c0 + norm.chars().count();
        CCursorRange::one(CCursor::new(after_c))
    });
}

/// 智能粘贴：优先处理剪贴板文件列表（`CF_HDROP` 原文件复制，保留 GIF 动画），其次网页 HTML 转 Markdown、剪贴板图像异步落盘为 `assets/*.png`，最后纯文本。
pub fn smart_paste(
    ctx: &egui::Context,
    doc: &mut Document,
    fallback_text: Option<&str>,
    paste_html_as_md: bool,
    base_dir: Option<&Path>,
    pending_images: &mut Vec<clipboard::PendingPasteImage>,
) -> bool {
    if fallback_text.is_none_or(str::is_empty)
        && let Some(md) = clipboard::get_and_stage_file_list(base_dir)
    {
        insert_text(ctx, doc, &md);
        return true;
    }
    if paste_html_as_md && let Some(html) = clipboard::get_html() {
        let md = convert::html_to_markdown(&html);
        if !md.trim().is_empty() {
            insert_text(ctx, doc, &md);
            return true;
        }
    }
    if fallback_text.is_none_or(str::is_empty)
        && let Some(pending) = clipboard::get_clipboard_image(base_dir)
    {
        insert_text(ctx, doc, &format!("![]({})", pending.md_url));
        pending_images.push(pending);
        return true;
    }
    if let Some(txt) = fallback_text
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(clipboard::get_text)
    {
        insert_text(ctx, doc, &txt);
        return true;
    }
    false
}

fn open_pair_close(ch: char) -> Option<char> {
    Some(match ch {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        '"' => '"',
        '\'' => '\'',
        '`' => '`',
        '（' => '）',
        '【' => '】',
        '“' => '”',
        '‘' => '’',
        '《' => '》',
        '「' => '」',
        _ => return None,
    })
}

fn wrap_pair(ch: char) -> Option<(char, char)> {
    if let Some(close) = open_pair_close(ch) {
        return Some((ch, close));
    }
    Some(match ch {
        '*' => ('*', '*'),
        '_' => ('_', '_'),
        '~' => ('~', '~'),
        '=' => ('=', '='),
        _ => return None,
    })
}

fn is_closing_delim(ch: char) -> bool {
    matches!(
        ch,
        ')' | ']' | '}' | '"' | '\'' | '`' | '）' | '】' | '”' | '’' | '》' | '」'
    )
}

/// 推进单行 CommonMark 围栏代码块状态（允许最多 3 个前导空格、不支持 Tab；
/// 开围栏为反引号时 info string 不能含反引号；闭围栏需同字符且长度 >= 开围栏且无尾部非空白字符）。
/// 返回 `(更新后的围栏状态, 当前行是否位于围栏开闭行或围栏内部)`。
pub fn step_fence_line(fence: Option<(char, usize)>, raw_line: &str) -> (Option<(char, usize)>, bool) {
    let no_eol = raw_line.strip_suffix('\r').unwrap_or(raw_line);
    let was_open = fence.is_some();
    if no_eol.starts_with('\t') {
        return (fence, was_open);
    }
    let leading_spaces = no_eol.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces > 3 {
        return (fence, was_open);
    }
    let trimmed = &no_eol[leading_spaces..];
    let Some(first @ ('`' | '~')) = trimmed.chars().next() else {
        return (fence, was_open);
    };
    let count = trimmed.bytes().take_while(|&b| b == first as u8).count();
    if count < 3 {
        return (fence, was_open);
    }
    match fence {
        None => {
            if first == '`' && trimmed[count..].contains('`') {
                (None, false)
            } else {
                (Some((first, count)), true)
            }
        }
        Some((fc, fl)) if fc == first && count >= fl && trimmed[count..].trim().is_empty() => (None, true),
        Some(_) => (fence, true),
    }
}

/// 扫描至 `upto_line_start`（若非 0 须指向行首）之前的全部行，返回进入该行时的围栏状态。
pub fn fence_state_before_line(text: &str, upto_line_start: usize) -> Option<(char, usize)> {
    let end = upto_line_start.min(text.len());
    if end == 0 {
        return None;
    }
    let before = if text.as_bytes()[end - 1] == b'\n' {
        &text[..end - 1]
    } else {
        &text[..end]
    };
    let mut fence = None;
    for line in before.split('\n') {
        fence = step_fence_line(fence, line).0;
    }
    fence
}

/// 判断给定字节偏移是否处于围栏代码块（``` / ~~~）内部或围栏边界行上。
pub fn is_in_fenced_code(text: &str, byte_pos: usize) -> bool {
    let mut pos = byte_pos.min(text.len());
    while pos > 0 && !text.is_char_boundary(pos) {
        pos -= 1;
    }
    // 使用光标所在行的完整行尾，避免 ```` ```foo``` ```` 在光标位于行中被误判为开围栏。
    let line_end = text[pos..].find('\n').map(|i| pos + i).unwrap_or(text.len());
    let mut fence = None;
    let mut last_in_fence = false;
    for line in text[..line_end].split('\n') {
        let (next, in_fence) = step_fence_line(fence, line);
        fence = next;
        last_in_fence = in_fence;
    }
    fence.is_some() || last_in_fence
}

/// 纯函数自动补全规则：支持有选区包裹、中英文成对补全、跳过已有右符号、don't/三反引号防误触、空对同删。
pub fn autopair(
    text: &str,
    sel_chars: Range<usize>,
    input: AutoPairInput,
    enabled: bool,
    allow_in_code: bool,
) -> Option<TextPatch> {
    if !enabled {
        return None;
    }
    let b_start = char_to_byte(text, sel_chars.start);
    let b_end = char_to_byte(text, sel_chars.end);
    if !allow_in_code && is_in_fenced_code(text, b_start) {
        return None;
    }

    if sel_chars.start < sel_chars.end {
        let AutoPairInput::Text(s) = input else { return None };
        let mut chars = s.chars();
        let ch = chars.next()?;
        if chars.next().is_some() {
            return None;
        }
        let (open, close) = wrap_pair(ch)?;
        let selected = &text[b_start..b_end];
        let insert = format!("{open}{selected}{close}");
        return Some(TextPatch {
            replace_bytes: b_start..b_end,
            insert,
            new_sel_chars: (sel_chars.start + 1)..(sel_chars.end + 1),
        });
    }

    match input {
        AutoPairInput::Backspace => {
            if sel_chars.start == 0 {
                return None;
            }
            let left = text[..b_start].chars().next_back()?;
            let right = text[b_start..].chars().next()?;
            if open_pair_close(left) == Some(right) {
                let l_start = b_start - left.len_utf8();
                let r_end = b_start + right.len_utf8();
                return Some(TextPatch {
                    replace_bytes: l_start..r_end,
                    insert: String::new(),
                    new_sel_chars: (sel_chars.start - 1)..(sel_chars.start - 1),
                });
            }
            None
        }
        AutoPairInput::Text(s) => {
            let mut chars = s.chars();
            let ch = chars.next()?;
            if chars.next().is_some() {
                return None;
            }

            // 1. 若右侧紧邻相同的闭合符号，直接跳过
            if is_closing_delim(ch) && text[b_start..].starts_with(ch) {
                return Some(TextPatch {
                    replace_bytes: b_start..b_start,
                    insert: String::new(),
                    new_sel_chars: (sel_chars.start + 1)..(sel_chars.start + 1),
                });
            }

            // 2. 开符号自动补全（不补全 * _ ~ =）
            let close = open_pair_close(ch)?;
            if ch == '\''
                && text[..b_start]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_ascii_alphanumeric())
            {
                return None;
            }
            if ch == '`' && text[..b_start].ends_with("``") {
                return None;
            }

            Some(TextPatch {
                replace_bytes: b_start..b_start,
                insert: format!("{ch}{close}"),
                new_sel_chars: (sel_chars.start + 1)..(sel_chars.start + 1),
            })
        }
    }
}

/// 回车围栏补全：在未闭合的 ```` ```lang ```` 行尾按 Enter 时自动补全闭合围栏并将光标停在中间空行。
pub fn fence_enter_patch(text: &str, sel_chars: Range<usize>) -> Option<TextPatch> {
    if sel_chars.start != sel_chars.end {
        return None;
    }
    let b_pos = char_to_byte(text, sel_chars.start);
    let after = &text[b_pos..];
    if !after.is_empty() && !after.starts_with('\n') && !after.starts_with("\r\n") {
        return None;
    }

    let line_start = text[..b_pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
    if fence_state_before_line(text, line_start).is_some() {
        return None;
    }
    let line_before = &text[line_start..b_pos];
    let leading_spaces = line_before.bytes().take_while(|&b| b == b' ').count();
    let indent = &line_before[..leading_spaces];
    let (Some((fence_ch, fence_len)), true) = step_fence_line(None, line_before) else {
        return None;
    };

    // 检查光标之后是否已有与之匹配的闭合围栏
    let rest = after
        .strip_prefix("\r\n")
        .or_else(|| after.strip_prefix('\n'))
        .unwrap_or("");
    if !rest.is_empty() {
        let mut state = Some((fence_ch, fence_len));
        for line in rest.split('\n') {
            state = step_fence_line(state, line).0;
            state?;
        }
    }

    let fence: String = std::iter::repeat_n(fence_ch, fence_len).collect();
    let insert = format!("\n{indent}\n{indent}{fence}");
    let mid_cursor = sel_chars.start + 1 + indent.chars().count();
    Some(TextPatch {
        replace_bytes: b_pos..b_pos,
        insert,
        new_sel_chars: mid_cursor..mid_cursor,
    })
}

fn apply_format_fn(
    ctx: &egui::Context,
    doc: &mut Document,
    build: impl FnOnce(&str, Range<usize>) -> Option<TextPatch>,
) {
    let sel = current_selection_chars(ctx, doc.uid, &doc.text);
    if let Some(patch) = build(&doc.text, sel) {
        apply_text_patch(ctx, doc, patch);
    }
}

pub fn toggle_bold(ctx: &egui::Context, doc: &mut Document) {
    apply_format_fn(ctx, doc, |t, s| crate::format::toggle_wrap(t, s, "**"));
}

pub fn toggle_italic(ctx: &egui::Context, doc: &mut Document) {
    apply_format_fn(ctx, doc, |t, s| crate::format::toggle_wrap(t, s, "*"));
}

pub fn toggle_strikethrough(ctx: &egui::Context, doc: &mut Document) {
    apply_format_fn(ctx, doc, |t, s| crate::format::toggle_wrap(t, s, "~~"));
}

pub fn toggle_highlight(ctx: &egui::Context, doc: &mut Document) {
    apply_format_fn(ctx, doc, |t, s| crate::format::toggle_wrap(t, s, "=="));
}

pub fn toggle_inline_code(ctx: &egui::Context, doc: &mut Document) {
    apply_format_fn(ctx, doc, |t, s| crate::format::toggle_wrap(t, s, "`"));
}

pub fn insert_link(ctx: &egui::Context, doc: &mut Document) {
    let clip = clipboard::get_text();
    apply_format_fn(ctx, doc, |t, s| crate::format::insert_link_patch(t, s, clip.as_deref()));
}

pub fn insert_image(ctx: &egui::Context, doc: &mut Document) {
    let clip = clipboard::get_text();
    apply_format_fn(ctx, doc, |t, s| {
        crate::format::insert_image_patch(t, s, clip.as_deref())
    });
}

pub fn toggle_heading(ctx: &egui::Context, doc: &mut Document, level: u8) {
    apply_format_fn(ctx, doc, |t, s| crate::format::toggle_heading(t, s, level));
}

pub fn promote_heading(ctx: &egui::Context, doc: &mut Document) {
    apply_format_fn(ctx, doc, crate::format::promote_heading);
}

pub fn demote_heading(ctx: &egui::Context, doc: &mut Document) {
    apply_format_fn(ctx, doc, crate::format::demote_heading);
}

pub fn toggle_blockquote(ctx: &egui::Context, doc: &mut Document) {
    apply_format_fn(ctx, doc, crate::format::toggle_blockquote);
}

pub fn toggle_bullet_list(ctx: &egui::Context, doc: &mut Document) {
    apply_format_fn(ctx, doc, crate::format::toggle_bullet_list);
}

pub fn toggle_ordered_list(ctx: &egui::Context, doc: &mut Document) {
    apply_format_fn(ctx, doc, crate::format::toggle_ordered_list);
}

pub fn toggle_task_list(ctx: &egui::Context, doc: &mut Document) {
    apply_format_fn(ctx, doc, crate::format::toggle_task_list);
}

pub fn insert_table(ctx: &egui::Context, doc: &mut Document, rows: usize, cols: usize) {
    apply_format_fn(ctx, doc, |t, s| crate::format::insert_table_patch(t, s, rows, cols));
}

pub fn insert_code_block(ctx: &egui::Context, doc: &mut Document) {
    apply_edit(ctx, doc, |text, before| {
        let r = sorted_char_range(before);
        let b0 = char_to_byte(text, r.start);
        let b1 = char_to_byte(text, r.end);
        let prefix = if b0 > 0 && !text[..b0].ends_with('\n') {
            "\n"
        } else {
            ""
        };
        let suffix = if b1 < text.len() && !text[b1..].starts_with('\n') {
            "\n"
        } else {
            ""
        };
        if r.start < r.end {
            let sel = text[b0..b1].to_string();
            let insert = format!("{prefix}```\n{sel}\n```{suffix}");
            text.replace_range(b0..b1, &insert);
            let start_c = byte_to_char(text, b0 + prefix.len() + 4);
            let end_c = start_c + sel.chars().count();
            CCursorRange::two(CCursor::new(start_c), CCursor::new(end_c))
        } else {
            let insert = format!("{prefix}```\n\n```{suffix}");
            text.replace_range(b0..b0, &insert);
            let cur_c = byte_to_char(text, b0 + prefix.len() + 4);
            CCursorRange::one(CCursor::new(cur_c))
        }
    });
}

pub struct EditorConfig {
    pub font_size: f32,
    pub max_content_width: f32,
    pub auto_pair: bool,
    pub auto_pair_in_code: bool,
    pub paste_html_as_md: bool,
    pub show_line_numbers: bool,
    pub base_dir: Option<PathBuf>,
}

pub struct EditorOutput {
    pub command: Option<Command>,
    pub pending_images: Vec<clipboard::PendingPasteImage>,
}

#[derive(Clone, Copy)]
enum ContextAction {
    Cut,
    Copy,
    Paste,
    Cmd(Command),
}

fn process_pre_events(
    ctx: &egui::Context,
    doc: &mut Document,
    cfg: &EditorConfig,
    pending_images: &mut Vec<clipboard::PendingPasteImage>,
) {
    let id = editor_id(doc.uid);
    if !ctx.memory(|m| m.has_focus(id)) {
        return;
    }

    let ime_id = egui::Id::unique(("editor_ime", doc.uid));
    let mut composing = ctx.data_mut(|d| d.get_temp::<bool>(ime_id).unwrap_or(false));
    let mut events = ctx.input_mut(|i| std::mem::take(&mut i.events));
    let mut strip_tab_text = false;
    let mut i = 0;

    while i < events.len() {
        let mut consumed = false;
        match &events[i] {
            Event::Paste(s) => {
                smart_paste(
                    ctx,
                    doc,
                    Some(s),
                    cfg.paste_html_as_md,
                    cfg.base_dir.as_deref(),
                    pending_images,
                );
                consumed = true;
            }
            Event::PasteImage(img) => {
                if let Some(md) = clipboard::get_and_stage_file_list(cfg.base_dir.as_deref()) {
                    insert_text(ctx, doc, &md);
                } else if let Ok(pending) = clipboard::prepare_rgba_image(
                    img.width(),
                    img.height(),
                    img.as_raw().to_vec(),
                    cfg.base_dir.as_deref(),
                ) {
                    insert_text(ctx, doc, &format!("![]({})", pending.md_url));
                    pending_images.push(pending);
                }
                consumed = true;
            }
            Event::Ime(ImeEvent::Preedit { text, .. }) => {
                composing = !text.is_empty();
            }
            Event::Ime(ImeEvent::Commit(s)) => {
                composing = false;
                let sel = current_selection_chars(ctx, doc.uid, &doc.text);
                if let Some(patch) = autopair(
                    &doc.text,
                    sel,
                    AutoPairInput::Text(s.clone()),
                    cfg.auto_pair,
                    cfg.auto_pair_in_code,
                ) {
                    apply_text_patch(ctx, doc, patch);
                    consumed = true;
                }
            }
            Event::Text(s) if !composing => {
                let sel = current_selection_chars(ctx, doc.uid, &doc.text);
                if let Some(patch) = autopair(
                    &doc.text,
                    sel,
                    AutoPairInput::Text(s.clone()),
                    cfg.auto_pair,
                    cfg.auto_pair_in_code,
                ) {
                    apply_text_patch(ctx, doc, patch);
                    consumed = true;
                }
            }
            Event::Key {
                key: Key::Backspace,
                pressed: true,
                modifiers,
                ..
            } if !composing && !modifiers.ctrl && !modifiers.command && !modifiers.alt && !modifiers.shift => {
                let sel = current_selection_chars(ctx, doc.uid, &doc.text);
                if let Some(patch) = autopair(
                    &doc.text,
                    sel,
                    AutoPairInput::Backspace,
                    cfg.auto_pair,
                    cfg.auto_pair_in_code,
                ) {
                    apply_text_patch(ctx, doc, patch);
                    consumed = true;
                }
            }
            Event::Key {
                key: Key::Enter,
                pressed: true,
                modifiers,
                ..
            } if !composing && !modifiers.ctrl && !modifiers.command && !modifiers.alt && !modifiers.shift => {
                let sel = current_selection_chars(ctx, doc.uid, &doc.text);
                if let Some(patch) = fence_enter_patch(&doc.text, sel.clone())
                    .or_else(|| crate::format::list_enter_patch(&doc.text, sel))
                {
                    apply_text_patch(ctx, doc, patch);
                    consumed = true;
                }
            }
            Event::Key {
                key: Key::Tab,
                pressed: true,
                modifiers,
                ..
            } if !composing && !modifiers.ctrl && !modifiers.command && !modifiers.alt => {
                let sel = current_selection_chars(ctx, doc.uid, &doc.text);
                if let Some(patch) = crate::format::list_tab_patch(&doc.text, sel, modifiers.shift) {
                    apply_text_patch(ctx, doc, patch);
                    consumed = true;
                    strip_tab_text = true;
                }
            }
            _ => {}
        }

        if consumed {
            events.remove(i);
        } else {
            i += 1;
        }
    }

    if strip_tab_text {
        events.retain(|ev| !matches!(ev, Event::Text(s) if s == "\t"));
    }

    ctx.input_mut(|i| i.events = events);
    ctx.data_mut(|d| d.insert_temp(ime_id, composing));
}

#[cfg(test)]
pub fn show(ui: &mut egui::Ui, doc: &mut Document, cfg: &EditorConfig) -> EditorOutput {
    show_synced(ui, doc, cfg, false)
}

pub fn show_synced(ui: &mut egui::Ui, doc: &mut Document, cfg: &EditorConfig, apply_sync: bool) -> EditorOutput {
    let ctx = ui.ctx().clone();
    let version_before_pre = doc.version;
    let mut pending_images = Vec::new();
    process_pre_events(&ctx, doc, cfg, &mut pending_images);

    let id = editor_id(doc.uid);
    let version = doc.version;
    let total_lines = doc.hl.ensure_line_index(version, doc.text.as_str());
    let mut scroll_target_char: Option<usize> = None;
    if let Some(byte_range) = doc.pending_selection.take() {
        let c0 = doc.hl.byte_to_char_fast(&doc.text, byte_range.start);
        let c1 = doc.hl.byte_to_char_fast(&doc.text, byte_range.end);
        let cr = if c0 == c1 {
            CCursorRange::one(CCursor::new(c0))
        } else {
            CCursorRange::two(CCursor::new(c0), CCursor::new(c1))
        };
        let mut state = egui::TextEdit::load_state(&ctx, id).unwrap_or_default();
        state.cursor.set_char_range(Some(cr));
        state.store(&ctx, id);
        if doc.scroll_to_selection {
            scroll_target_char = Some(c0);
            doc.scroll_to_selection = false;
        }
    }

    let theme_id = crate::theme::current_id(&ctx);
    let font_id = egui::FontId::new(cfg.font_size, FontFamily::Name("editor".into()));
    let uid = doc.uid;
    let max_width = cfg.max_content_width;
    let has_selection = {
        let r = current_cursor_and_selection_chars_cached(&ctx, doc).1;
        r.start < r.end
    };

    let scroll_id = ui.make_persistent_id(("editor_scroll", uid));
    let avail_rect = ui.available_rect_before_wrap();
    let prev_state_y = egui::scroll_area::State::load(&ctx, scroll_id).map_or(0.0, |s| s.clamped_offset().y);
    let (wheel_over_editor, pointer_pressed_in_editor) = ctx.input(|i| {
        let hovered = i.pointer.latest_pos().is_some_and(|p| avail_rect.contains(p));
        let wheel = hovered && i.smooth_scroll_delta.y.abs() > 0.0;
        let pressed = hovered && i.pointer.primary_pressed();
        (wheel, pressed)
    });

    let version_changed_before = doc.scroll_sync.has_editor_frame
        && doc.version != doc.scroll_sync.last_editor_version
        && doc.scroll_sync.ignore_version_for_editor != Some(doc.version);
    let edited_before_show = doc.version != version_before_pre || version_changed_before;

    let apply_sync_y = if apply_sync
        && doc.scroll_sync.leader == crate::scroll_sync::ScrollLeader::Preview
        && !wheel_over_editor
        && !edited_before_show
        && scroll_target_char.is_none()
    {
        doc.scroll_sync.pending_editor_scroll.take().map(|pending| {
            let ed_max = doc.scroll_sync.last_editor_max_scroll_y;
            if pending.preview_max_scroll_y <= 0.0 || ed_max <= 0.0 || pending.preview_scroll_y <= 0.0 {
                0.0
            } else if pending.preview_scroll_y >= pending.preview_max_scroll_y {
                ed_max
            } else if let Some(galley) = doc.hl.cached_galley() {
                let char_idx = doc.hl.byte_to_char_fast(&doc.text, pending.target_byte);
                let cursor_top = galley.pos_from_cursor(CCursor::new(char_idx)).top();
                let block_y = if cursor_top <= 0.5 {
                    0.0
                } else {
                    cursor_top + crate::scroll_sync::EDITOR_TOP_MARGIN
                };
                crate::scroll_sync::resolve_editor_scroll_y(
                    pending.preview_scroll_y,
                    pending.preview_max_scroll_y,
                    block_y,
                    ed_max,
                )
            } else {
                let ratio = (pending.preview_scroll_y / pending.preview_max_scroll_y).clamp(0.0, 1.0);
                ratio * ed_max
            }
        })
    } else {
        if !apply_sync {
            doc.scroll_sync.pending_editor_scroll = None;
        }
        None
    };

    let mut changed = false;
    let mut top_byte = doc.editor_top_byte;
    let mut ctx_action: Option<ContextAction> = None;
    let mut laid_galley: Option<std::sync::Arc<egui::Galley>> = None;
    let mut galley_pos_y = 0.0_f32;
    let mut cur_cursor_char: Option<usize> = None;
    let mut has_focus = false;

    let sa_out = {
        let Document { text, hl, find, .. } = doc;
        let find_synced = find.open
            && find.is_synced_with(version)
            && !find.matches.is_empty()
            && text.len() == find.cached_text_len();

        let gutter_font = egui::FontId::new(
            (cfg.font_size * 0.88).clamp(9.5, 28.0),
            FontFamily::Name("editor".into()),
        );
        let gutter_pad_left = 10.0;
        let gutter_pad_right = 10.0;
        let gutter_w = if cfg.show_line_numbers {
            let digits = (total_lines.max(1).ilog10() as usize + 1).max(2);
            let sample = "8".repeat(digits);
            let num_w = ui.fonts_mut(|f| {
                f.layout_no_wrap(sample, gutter_font.clone(), egui::Color32::WHITE)
                    .size()
                    .x
            });
            (gutter_pad_left + num_w + gutter_pad_right).ceil()
        } else {
            0.0
        };

        let mut sa = egui::ScrollArea::vertical()
            .id_salt(("editor_scroll", uid))
            .auto_shrink(false);
        if let Some(y) = apply_sync_y {
            sa = sa.vertical_scroll_offset(y);
        }

        sa.show(ui, |ui| {
            let avail_size = ui.available_size();
            let (pad, target_w) = if max_width > 0.0 && avail_size.x > max_width + gutter_w + 24.0 {
                (((avail_size.x - max_width - gutter_w) * 0.5).max(0.0), max_width)
            } else {
                (0.0, f32::INFINITY)
            };
            let edit_w = if pad > 0.0 {
                target_w
            } else {
                (avail_size.x - gutter_w).max(1.0)
            };
            let min_sz = vec2(edit_w, avail_size.y);
            let left_margin = if cfg.show_line_numbers { 12 } else { 18 };

            let (gutter_stub, output) = {
                let mut layouter_calls = 0usize;
                let mut layouter = |ui: &egui::Ui, buf: &dyn egui::TextBuffer, wrap_width: f32| {
                    let s = buf.as_str();
                    let mid_frame_mutated = layouter_calls > 0;
                    layouter_calls += 1;
                    let overlay = (!mid_frame_mutated && find_synced && s.len() == find.cached_text_len()).then_some(
                        FindOverlay {
                            matches: find.matches.as_slice(),
                            current: Some(find.current),
                            key: find.overlay_key,
                        },
                    );
                    hl.layout_galley(
                        ui,
                        version,
                        s,
                        theme_id,
                        &font_id,
                        wrap_width,
                        overlay,
                        mid_frame_mutated,
                    )
                };

                let mut render_edit = |ui: &mut egui::Ui| {
                    let cur_line_slot = ui.painter().add(egui::Shape::Noop);
                    let out = TextEdit::multiline(text)
                        .id(id)
                        .desired_width(target_w)
                        .min_size(min_sz)
                        .frame(egui::Frame::NONE.inner_margin(egui::Margin {
                            left: left_margin,
                            right: 16,
                            top: 14,
                            bottom: 32,
                        }))
                        .lock_focus(true)
                        .layouter(&mut layouter)
                        .show(ui);
                    if out.response.response.has_focus()
                        && let Some(cr) = out.cursor_range
                        && cr.primary == cr.secondary
                    {
                        let spec = crate::theme::current(&ctx);
                        let c_rect = out
                            .galley
                            .pos_from_cursor(cr.primary)
                            .translate(out.galley_pos.to_vec2());
                        let band = egui::Rect::from_min_max(
                            egui::pos2(out.response.response.rect.left(), c_rect.top()),
                            egui::pos2(out.response.response.rect.right(), c_rect.bottom()),
                        );
                        ui.painter().set(
                            cur_line_slot,
                            egui::Shape::rect_filled(band, 0.0, spec.editor.current_line_bg),
                        );
                    }
                    out
                };

                if pad > 0.0 || cfg.show_line_numbers {
                    ui.with_layout(egui::Layout::left_to_right(Align::Min), |ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        if pad > 0.0 {
                            ui.add_space(pad);
                        }
                        let stub = cfg
                            .show_line_numbers
                            .then(|| ui.allocate_exact_size(vec2(gutter_w, 1.0), egui::Sense::hover()).0);
                        let out = render_edit(ui);
                        (stub, out)
                    })
                    .inner
                } else {
                    (None, render_edit(ui))
                }
            };

            let spec = crate::theme::current(&ctx);
            let ppp = ctx.pixels_per_point().max(1.0);
            let rows = &output.galley.rows;
            let clip = ui.clip_rect();
            let edit_rect = output.response.response.rect;
            let vis_top = clip.top() - output.galley_pos.y;
            let vis_bot = clip.bottom() - output.galley_pos.y;
            let first_vis = rows.partition_point(|r| r.max_y() < vis_top);
            let end_vis = rows.partition_point(|r| r.min_y() <= vis_bot);

            if let Some((cached_galley, row_meta)) = hl.galley_rows_meta()
                && std::sync::Arc::ptr_eq(cached_galley, &output.galley)
                && row_meta.len() == rows.len()
            {
                if let Some(stub) = gutter_stub {
                    let gutter_rect = egui::Rect::from_min_max(
                        egui::pos2(stub.left(), edit_rect.top()),
                        egui::pos2(stub.right(), edit_rect.bottom()),
                    );
                    let gutter_clip = clip.intersect(gutter_rect);
                    let active_line = output.cursor_range.map(|cr| {
                        let primary_char = cr.primary.index.0;
                        hl.line_start_chars().partition_point(|&s| s <= primary_char).max(1)
                    });

                    if output.response.response.has_focus()
                        && let Some(cr) = output.cursor_range
                        && cr.primary == cr.secondary
                    {
                        let c_rect = output
                            .galley
                            .pos_from_cursor(cr.primary)
                            .translate(out_galley_pos(&output));
                        let g_band = egui::Rect::from_min_max(
                            egui::pos2(gutter_rect.left(), c_rect.top()),
                            egui::pos2(gutter_rect.right(), c_rect.bottom()),
                        );
                        ui.painter()
                            .with_clip_rect(gutter_clip)
                            .rect_filled(g_band, 0.0, spec.editor.current_line_bg);
                    }

                    if gutter_clip.is_positive() {
                        let div_x = crate::theme::snap_line_coord(gutter_rect.right() - 0.5, 1.0, ppp);
                        ui.painter().with_clip_rect(gutter_clip).vline(
                            div_x,
                            gutter_clip.y_range(),
                            egui::Stroke::new(1.0, spec.border.gamma_multiply(0.7)),
                        );

                        let gutter_painter = ui.painter().with_clip_rect(gutter_clip);
                        for (row_idx, meta) in row_meta.iter().enumerate().take(end_vis).skip(first_vis) {
                            if !meta.is_first {
                                continue;
                            }
                            let fg = if active_line == Some(meta.line_1based) {
                                spec.editor.line_number_active_fg
                            } else {
                                spec.editor.line_number_fg
                            };
                            let num_galley = ui
                                .fonts_mut(|f| f.layout_no_wrap(meta.line_1based.to_string(), gutter_font.clone(), fg));
                            let row = &rows[row_idx];
                            let row_top = output.galley_pos.y + row.pos.y;
                            let y = if let (Some(text_g), Some(num_g)) = (
                                row.glyphs.first(),
                                num_galley.rows.first().and_then(|r| r.glyphs.first()),
                            ) {
                                crate::theme::snap_px(row_top + text_g.pos.y - num_g.pos.y, ppp)
                            } else {
                                crate::theme::snap_px(row_top + (row.size.y - num_galley.size().y) * 0.5, ppp)
                            };
                            let x = crate::theme::snap_px(
                                gutter_rect.right() - gutter_pad_right - num_galley.size().x,
                                ppp,
                            );
                            gutter_painter.galley(egui::pos2(x, y), num_galley, fg);
                        }
                    }
                }

                let trailing = hl.trailing_ws();
                if first_vis < end_vis && !trailing.is_empty() {
                    let min_vis_line = row_meta[first_vis].line_1based;
                    let max_vis_line = row_meta[end_vis - 1].line_1based;
                    let start_ti = trailing.partition_point(|e| e.line_1based < min_vis_line);
                    let end_ti = trailing.partition_point(|e| e.line_1based <= max_vis_line);
                    if start_ti < end_ti {
                        let dot_galley = ui.fonts_mut(|f| {
                            f.layout_no_wrap("\u{00B7}".into(), font_id.clone(), spec.editor.trailing_ws)
                        });
                        let dot_painter = ui.painter().with_clip_rect(clip.intersect(edit_rect));
                        let vis_meta = &row_meta[first_vis..end_vis];
                        for entry in &trailing[start_ti..end_ti] {
                            for c in entry.char_range.clone() {
                                let rel = vis_meta.partition_point(|m| m.start_char <= c).saturating_sub(1);
                                let row_idx = first_vis + rel;
                                let row_start_char = row_meta[row_idx].start_char;
                                if c < row_start_char {
                                    continue;
                                }
                                let col = c - row_start_char;
                                if col >= rows[row_idx].glyphs.len() {
                                    continue;
                                }
                                let lc = egui::epaint::text::cursor::LayoutCursor {
                                    row: row_idx,
                                    column: egui::epaint::text::CharIndex(col),
                                };
                                let c_rect = output
                                    .galley
                                    .pos_from_layout_cursor(&lc)
                                    .translate(output.galley_pos.to_vec2());
                                let adv = rows[row_idx].glyphs[col].advance_width;
                                let dx = c_rect.min.x + (adv - dot_galley.size().x) * 0.5;
                                let dy = c_rect.min.y + (c_rect.height() - dot_galley.size().y) * 0.5;
                                dot_painter.galley(
                                    egui::pos2(dx, dy),
                                    std::sync::Arc::clone(&dot_galley),
                                    spec.editor.trailing_ws,
                                );
                            }
                        }
                    }
                }
            }

            laid_galley = Some(output.galley.clone());
            galley_pos_y = output.galley_pos.y;
            cur_cursor_char = output.cursor_range.map(|cr| cr.primary.index.0);
            has_focus = output.response.response.has_focus();

            if let Some(c) = scroll_target_char {
                let rect = output
                    .galley
                    .pos_from_cursor(CCursor::new(c))
                    .translate(output.galley_pos.to_vec2());
                ui.scroll_to_rect(rect.expand2(vec2(0.0, 28.0)), Some(Align::Center));
            }
            if output.response.changed() {
                changed = true;
            }
            let resp = output.response.response;
            resp.context_menu(|ui| {
                if ui
                    .add_enabled(has_selection, egui::Button::new("剪切\tCtrl+X"))
                    .clicked()
                {
                    ctx_action = Some(ContextAction::Cut);
                    ui.close();
                }
                if ui
                    .add_enabled(has_selection, egui::Button::new("复制\tCtrl+C"))
                    .clicked()
                {
                    ctx_action = Some(ContextAction::Copy);
                    ui.close();
                }
                if ui.button("粘贴\tCtrl+V").clicked() {
                    ctx_action = Some(ContextAction::Paste);
                    ui.close();
                }
                ui.separator();
                if ui.button("纯文本粘贴\tCtrl+Shift+V").clicked() {
                    ctx_action = Some(ContextAction::Cmd(Command::PastePlain));
                    ui.close();
                }
                if ui.button("复制为 Markdown").clicked() {
                    ctx_action = Some(ContextAction::Cmd(Command::CopyAsMarkdown));
                    ui.close();
                }
                if ui.button("复制为 HTML\tCtrl+Shift+C").clicked() {
                    ctx_action = Some(ContextAction::Cmd(Command::CopyAsHtml));
                    ui.close();
                }
            });
        })
    };

    let new_ed_y = sa_out.state.clamped_offset().y;
    let new_max_y = (sa_out.content_size.y - sa_out.inner_rect.height()).max(0.0);
    if let Some(galley) = laid_galley {
        let offset_at_begin = apply_sync_y.unwrap_or(prev_state_y);
        let galley_top_in_content = (galley_pos_y + offset_at_begin - sa_out.inner_rect.top()).max(0.0);
        let rel_y = (new_ed_y - galley_top_in_content).max(0.0);
        let top_char = galley.cursor_from_pos(vec2(0.0, rel_y)).index.0;
        top_byte = doc.hl.char_to_byte_fast(&doc.text, top_char);
    }

    doc.editor_top_byte = top_byte;
    if changed {
        let dirty_changed = doc.refresh_dirty();
        doc.bump_version();
        doc.hl.bind_bumped_version(doc.version, &doc.text);
        doc.find.invalidate();
        if dirty_changed || doc.find.open {
            ctx.request_repaint();
        }
    }

    let dragging_sb = ctx.dragged_id().is_some_and(|did| did == sa_out.id.with(1usize));
    let cursor_moved = doc.scroll_sync.has_editor_frame
        && has_focus
        && cur_cursor_char.is_some()
        && cur_cursor_char != doc.scroll_sync.last_editor_cursor_char;
    doc.scroll_sync.last_editor_cursor_char = cur_cursor_char;

    let edited_in_editor = changed || edited_before_show;
    let scroll_delta = (new_ed_y - doc.scroll_sync.last_editor_scroll_y).abs();
    let clamped_by_shrink =
        new_max_y < doc.scroll_sync.last_editor_max_scroll_y - 0.5 && (new_ed_y - new_max_y).abs() < 0.5;
    let scroll_moved = apply_sync_y.is_none() && scroll_delta > 0.25 && !clamped_by_shrink;
    let max_scroll_changed = (new_max_y - doc.scroll_sync.last_editor_max_scroll_y).abs() > 0.5;

    let explicit_user_scroll = wheel_over_editor
        || dragging_sb
        || edited_in_editor
        || scroll_target_char.is_some()
        || (pointer_pressed_in_editor && scroll_moved);

    if explicit_user_scroll || (cursor_moved && doc.scroll_sync.leader != crate::scroll_sync::ScrollLeader::Preview) {
        doc.scroll_sync.leader = crate::scroll_sync::ScrollLeader::Editor;
        doc.scroll_sync.pending_editor_scroll = None;
        doc.scroll_sync.editor_dirty_sync = true;
    } else if cursor_moved {
        doc.scroll_sync.leader = crate::scroll_sync::ScrollLeader::Editor;
        doc.scroll_sync.pending_editor_scroll = None;
        if scroll_moved {
            doc.scroll_sync.editor_dirty_sync = true;
        }
    } else if doc.scroll_sync.leader == crate::scroll_sync::ScrollLeader::Editor && (scroll_moved || max_scroll_changed)
    {
        doc.scroll_sync.editor_dirty_sync = true;
    } else if doc.scroll_sync.leader == crate::scroll_sync::ScrollLeader::None && scroll_moved {
        doc.scroll_sync.leader = crate::scroll_sync::ScrollLeader::Editor;
        doc.scroll_sync.editor_dirty_sync = true;
    }

    doc.scroll_sync.has_editor_frame = true;
    doc.scroll_sync.last_editor_scroll_y = new_ed_y;
    doc.scroll_sync.last_editor_max_scroll_y = new_max_y;
    doc.scroll_sync.last_editor_version = doc.version;

    let mut command = None;
    if let Some(act) = ctx_action {
        match act {
            ContextAction::Cut => {
                if let Some(sel) = selected_text(&ctx, doc) {
                    let _ = clipboard::set_text(&sel);
                    insert_text(&ctx, doc, "");
                }
            }
            ContextAction::Copy => {
                if let Some(sel) = selected_text(&ctx, doc) {
                    let _ = clipboard::set_text(&sel);
                }
            }
            ContextAction::Paste => {
                smart_paste(
                    &ctx,
                    doc,
                    None,
                    cfg.paste_html_as_md,
                    cfg.base_dir.as_deref(),
                    &mut pending_images,
                );
            }
            ContextAction::Cmd(c) => command = Some(c),
        }
        ctx.memory_mut(|m| m.request_focus(id));
    }

    EditorOutput {
        command,
        pending_images,
    }
}

fn out_galley_pos(output: &egui::text_edit::TextEditOutput) -> egui::Vec2 {
    output.galley_pos.to_vec2()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn char_byte_conversion_with_cjk_and_emoji() {
        let s = "a中🚀b";
        assert_eq!(char_to_byte(s, 0), 0);
        assert_eq!(char_to_byte(s, 1), 1);
        assert_eq!(char_to_byte(s, 2), 4);
        assert_eq!(char_to_byte(s, 3), 8);
        assert_eq!(char_to_byte(s, 4), 9);
        assert_eq!(byte_to_char(s, 4), 2);
        assert_eq!(byte_to_char(s, 6), 2); // 中间字节安全回退
        assert_eq!(byte_to_char(s, 9), 4);
    }

    #[test]
    fn autopair_rules_cover_all_cases() {
        // 1. 有选区包裹（含 * _ ~ = 和中文括号）
        let mut s = "hello世界".to_string();
        let p = autopair(&s, 2..5, AutoPairInput::Text("*".into()), true, true).unwrap();
        p.apply(&mut s);
        assert_eq!(s, "he*llo*世界");
        assert_eq!(p.new_sel_chars, 3..6);

        // 连续再按一次 * 得到 **llo**
        let p2 = autopair(&s, p.new_sel_chars, AutoPairInput::Text("*".into()), true, true).unwrap();
        p2.apply(&mut s);
        assert_eq!(s, "he**llo**世界");

        // 2. 无选区不补全 * _ ~ =
        assert!(autopair("abc", 1..1, AutoPairInput::Text("*".into()), true, true).is_none());
        assert!(autopair("abc", 1..1, AutoPairInput::Text("~".into()), true, true).is_none());

        // 3. 中文 IME Commit 补全与 Backspace 空对同删
        let mut cn = "测试".to_string();
        let p_cn = autopair(&cn, 2..2, AutoPairInput::Text("（".into()), true, true).unwrap();
        p_cn.apply(&mut cn);
        assert_eq!(cn, "测试（）");
        assert_eq!(p_cn.new_sel_chars, 3..3);

        let p_bs = autopair(&cn, 3..3, AutoPairInput::Backspace, true, true).unwrap();
        p_bs.apply(&mut cn);
        assert_eq!(cn, "测试");
        assert_eq!(p_bs.new_sel_chars, 2..2);

        // 4. 跳过已有右括号
        let skip = autopair("(a)", 2..2, AutoPairInput::Text(")".into()), true, true).unwrap();
        assert_eq!(skip.insert, "");
        assert_eq!(skip.new_sel_chars, 3..3);

        // 5. don't 不补全单引号
        assert!(autopair("don", 3..3, AutoPairInput::Text("'".into()), true, true).is_none());

        // 6. 第三个反引号不补全第 4 个
        assert!(autopair("``", 2..2, AutoPairInput::Text("`".into()), true, true).is_none());

        // 7. 代码块内开关控制
        let code = "```rust\nlet x = ";
        let c_len = code.chars().count();
        assert!(autopair(code, c_len..c_len, AutoPairInput::Text("(".into()), true, false).is_none());
        assert!(autopair(code, c_len..c_len, AutoPairInput::Text("(".into()), true, true).is_some());
    }

    #[test]
    fn fence_enter_completes_unclosed_block_only() {
        let mut unclosed = "  ```rust".to_string();
        let c = unclosed.chars().count();
        let p = fence_enter_patch(&unclosed, c..c).unwrap();
        p.apply(&mut unclosed);
        assert_eq!(unclosed, "  ```rust\n  \n  ```");
        assert_eq!(p.new_sel_chars, 12..12);

        let closed = "```rust\n\n```";
        assert!(fence_enter_patch(closed, 7..7).is_none());
    }

    fn collect_rects_and_texts<'a>(
        shape: &'a egui::Shape,
        rects: &mut Vec<&'a egui::epaint::RectShape>,
        texts: &mut Vec<&'a egui::epaint::TextShape>,
    ) {
        match shape {
            egui::Shape::Rect(r) => rects.push(r),
            egui::Shape::Text(t) => texts.push(t),
            egui::Shape::Vec(v) => {
                for s in v {
                    collect_rects_and_texts(s, rects, texts);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn typing_at_end_of_wrapped_line_never_jumps_cursor_to_next_line() {
        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        crate::theme::apply(&ctx, crate::theme::ThemeId::ZenHorizon);
        let spec = crate::theme::current(&ctx);

        let initial = "## 贡献\n\n\
            fjhoisafhiaofhioahfioahsiofhiffasfasfafsaffsafasuigiugyu8og8ygyo8ug8yog78yg87jorjpoasfujaopsfaspofjaspfsadspoadiposadioasdisaodisaodisapdosaidoasidpoasdiasoiopiio\
            pppppppppppppppppppp\n\
            欢迎通过 [Issue](https://github.com/czh26/ThunderMD/issues) 反馈问题\n";
        let mut doc = Document::from_file("test.md".into(), initial.into());
        let nl_byte = doc.text.find("\n欢迎通过").unwrap();
        doc.pending_selection = Some(nl_byte..nl_byte);

        let ed_id = editor_id(doc.uid);
        ctx.memory_mut(|m| m.request_focus(ed_id));

        let cfg = EditorConfig {
            font_size: 16.0,
            max_content_width: 0.0,
            auto_pair: true,
            auto_pair_in_code: true,
            paste_html_as_md: false,
            show_line_numbers: false,
            base_dir: None,
        };

        let run_frame = |doc: &mut Document, events: Vec<Event>| -> (f32, egui::Rect, Option<egui::Rect>) {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(480.0, 600.0))),
                focused: true,
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let _ = show(ui, doc, &cfg);
                });
            });
            out.textures_delta.clear();

            let mut rects = Vec::new();
            let mut texts = Vec::new();
            for cs in &out.shapes {
                collect_rects_and_texts(&cs.shape, &mut rects, &mut texts);
            }
            let ed_text = texts
                .iter()
                .find(|t| t.galley.text().contains("欢迎通过"))
                .expect("editor galley should be painted");
            let huan_row = ed_text
                .galley
                .rows
                .iter()
                .find(|r| r.glyphs.iter().any(|g| g.chr == '欢'))
                .expect("row containing '欢' should exist");
            let huan_row_top = ed_text.pos.y + huan_row.pos.y;
            let band = rects
                .iter()
                .find(|r| r.fill == spec.editor.current_line_bg)
                .expect("current line highlight band should be painted")
                .rect;
            let ime_cursor = out.platform_output.ime.map(|ime| ime.cursor_rect);
            (huan_row_top, band, ime_cursor)
        };

        // 第 0 帧完成聚焦与初始布局，后续每帧在行尾输入 'p' 并紧跟空闲帧验证不跳行
        let (huan_top, band, ime) = run_frame(&mut doc, Vec::new());
        assert!(
            band.center().y < huan_top,
            "initial frame band={band:?} huan_top={huan_top}"
        );
        if let Some(c) = ime {
            assert!(c.center().y < huan_top, "initial frame ime={c:?} huan_top={huan_top}");
        }

        for step in 0..5 {
            let (huan_top, band, ime) = run_frame(&mut doc, vec![Event::Text("p".into())]);
            assert!(
                band.center().y < huan_top && band.bottom() <= huan_top + 1.0,
                "keystroke step {step} jumped to next line: band={band:?}, huan_top={huan_top}"
            );
            if let Some(c) = ime {
                assert!(
                    c.center().y < huan_top,
                    "keystroke step {step} ime jumped to next line: ime={c:?}, huan_top={huan_top}"
                );
            }

            let (huan_top_idle, band_idle, ime_idle) = run_frame(&mut doc, Vec::new());
            assert!(
                band_idle.center().y < huan_top_idle && band_idle.bottom() <= huan_top_idle + 1.0,
                "idle step {step} drifted: band={band_idle:?}, huan_top={huan_top_idle}"
            );
            if let Some(c) = ime_idle {
                assert!(c.center().y < huan_top_idle);
            }
        }

        assert!(doc.text.contains("ppppppppppppppppppppppppp\n欢迎通过"));
    }

    #[test]
    fn typing_before_cjk_with_open_find_bar_never_panics() {
        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        crate::theme::apply(&ctx, crate::theme::ThemeId::ZenHorizon);

        let initial = "pppp\n欢迎通过\n";
        let mut doc = Document::from_file("find_test.md".into(), initial.into());
        let nl_byte = doc.text.find("\n欢迎通过").unwrap();
        doc.pending_selection = Some(nl_byte..nl_byte);
        doc.find.open = true;
        doc.find.query = "欢迎".into();
        doc.find.ensure_updated(&ctx, &doc.text, doc.version, true);
        let old_match = doc.find.matches[0].clone();

        ctx.memory_mut(|m| m.request_focus(editor_id(doc.uid)));
        let cfg = EditorConfig {
            font_size: 16.0,
            max_content_width: 0.0,
            auto_pair: true,
            auto_pair_in_code: true,
            paste_html_as_md: false,
            show_line_numbers: false,
            base_dir: None,
        };

        let run_step = |doc: &mut Document, events: Vec<Event>| {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(480.0, 400.0))),
                focused: true,
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let _ = show(ui, doc, &cfg);
                });
            });
            out.textures_delta.clear();
        };

        run_step(&mut doc, Vec::new());
        run_step(&mut doc, vec![Event::Text("p".into())]);
        doc.find.ensure_updated(&ctx, &doc.text, doc.version, false);
        run_step(&mut doc, Vec::new());

        doc.find.ensure_updated(&ctx, &doc.text, doc.version, true);
        assert_eq!(doc.text, "ppppp\n欢迎通过\n");
        assert_eq!(doc.find.matches, vec![(old_match.start + 1)..(old_match.end + 1)]);
    }

    #[test]
    fn ime_composing_does_not_intercept_enter_or_tab_and_format_undoes_in_one_step() {
        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        crate::theme::apply(&ctx, crate::theme::ThemeId::ZenHorizon);

        let mut doc = Document::from_file("list.md".into(), "- 列表项".into());
        let end = doc.text.len();
        doc.pending_selection = Some(end..end);
        ctx.memory_mut(|m| m.request_focus(editor_id(doc.uid)));

        let cfg = EditorConfig {
            font_size: 15.0,
            max_content_width: 0.0,
            auto_pair: true,
            auto_pair_in_code: true,
            paste_html_as_md: false,
            show_line_numbers: false,
            base_dir: None,
        };
        let run_step = |doc: &mut Document, events: Vec<Event>| {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(480.0, 400.0))),
                focused: true,
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let _ = show(ui, doc, &cfg);
                });
            });
            out.textures_delta.clear();
        };

        // 首帧初始化光标与焦点
        run_step(&mut doc, Vec::new());

        // IME 组字期间，Enter / Tab 必须保留在事件中不被列表编辑拦截
        run_step(
            &mut doc,
            vec![
                Event::Ime(ImeEvent::Preedit {
                    text: "ni".into(),
                    active_range_chars: None,
                }),
                Event::Key {
                    key: Key::Tab,
                    physical_key: Some(Key::Tab),
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert!(
            !doc.text.starts_with("  - "),
            "IME composing should not trigger list Tab indent, got {:?}",
            doc.text
        );

        // 结束组字后重置内容并测试 Tab 缩进 + Enter 续写 + 单步 Ctrl+Z 撤回
        doc.text = "- 列表项".into();
        doc.pending_selection = Some(doc.text.len()..doc.text.len());
        run_step(&mut doc, vec![Event::Ime(ImeEvent::Commit(String::new()))]);
        run_step(
            &mut doc,
            vec![Event::Key {
                key: Key::Tab,
                physical_key: Some(Key::Tab),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert_eq!(doc.text, "  - 列表项");

        run_step(
            &mut doc,
            vec![Event::Key {
                key: Key::Enter,
                physical_key: Some(Key::Enter),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert_eq!(doc.text, "  - 列表项\n  - ");

        // 一次 Ctrl+Z 撤回 Enter 续写
        let ctrl_cmd = egui::Modifiers {
            ctrl: true,
            command: true,
            ..Default::default()
        };
        run_step(
            &mut doc,
            vec![Event::Key {
                key: Key::Z,
                physical_key: Some(Key::Z),
                pressed: true,
                repeat: false,
                modifiers: ctrl_cmd,
            }],
        );
        assert_eq!(doc.text, "  - 列表项");

        // 再一次 Ctrl+Z 撤回 Tab 缩进
        run_step(
            &mut doc,
            vec![Event::Key {
                key: Key::Z,
                physical_key: Some(Key::Z),
                pressed: true,
                repeat: false,
                modifiers: ctrl_cmd,
            }],
        );
        assert_eq!(doc.text, "- 列表项");
    }

    #[test]
    fn synced_editor_follows_preview_without_loop_and_switches_on_user_input() {
        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        crate::theme::apply(&ctx, crate::theme::ThemeId::ZenHorizon);

        let mut text = String::new();
        for i in 0..80 {
            text.push_str(&format!("第 {i} 行内容用于测试编辑区与预览区防循环同步滚动。\n"));
        }
        let mut doc = Document::from_file("sync_test.md".into(), text);
        let cfg = EditorConfig {
            font_size: 15.0,
            max_content_width: 0.0,
            auto_pair: true,
            auto_pair_in_code: true,
            paste_html_as_md: false,
            show_line_numbers: false,
            base_dir: None,
        };

        let run_step = |doc: &mut Document, events: Vec<Event>| {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(480.0, 320.0))),
                focused: true,
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let _ = show_synced(ui, doc, &cfg, true);
                });
            });
            out.textures_delta.clear();
        };

        run_step(&mut doc, Vec::new());
        assert!(doc.scroll_sync.last_editor_max_scroll_y > 300.0);

        // 模拟预览区驱动编辑区滚动到文档中后段，主导方必须保持 Preview 且不反向置 dirty
        let mid_byte = doc.text.len() / 2;
        doc.scroll_sync.leader = crate::scroll_sync::ScrollLeader::Preview;
        doc.scroll_sync.editor_dirty_sync = false;
        doc.scroll_sync.pending_editor_scroll = Some(crate::scroll_sync::PendingEditorScroll {
            target_byte: mid_byte,
            preview_scroll_y: 400.0,
            preview_max_scroll_y: 800.0,
        });
        run_step(&mut doc, Vec::new());
        assert_eq!(doc.scroll_sync.leader, crate::scroll_sync::ScrollLeader::Preview);
        assert!(!doc.scroll_sync.editor_dirty_sync);
        assert!(doc.scroll_sync.last_editor_scroll_y > 100.0);

        // 用户在编辑区滚轮滚动后，主导方立即切换回 Editor 并标记需要同步
        run_step(
            &mut doc,
            vec![
                Event::PointerMoved(egui::pos2(200.0, 160.0)),
                Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: vec2(0.0, -60.0),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert_eq!(doc.scroll_sync.leader, crate::scroll_sync::ScrollLeader::Editor);
        assert!(doc.scroll_sync.editor_dirty_sync);

        // 即使主导方切回 Preview，用户在编辑区输入文字时也会夺回主导权并触发同步
        doc.scroll_sync.leader = crate::scroll_sync::ScrollLeader::Preview;
        doc.scroll_sync.editor_dirty_sync = false;
        ctx.memory_mut(|m| m.request_focus(editor_id(doc.uid)));
        run_step(&mut doc, Vec::new());
        doc.scroll_sync.leader = crate::scroll_sync::ScrollLeader::Preview;
        doc.scroll_sync.editor_dirty_sync = false;
        run_step(&mut doc, vec![Event::Text("x".into())]);
        assert_eq!(doc.scroll_sync.leader, crate::scroll_sync::ScrollLeader::Editor);
        assert!(doc.scroll_sync.editor_dirty_sync);
    }

    #[test]
    fn cursor_position_handles_empty_cjk_emoji_crlf_and_selection() {
        // 空文档
        assert_eq!(
            compute_cursor_position("", 0, 0..0),
            CursorPosition {
                line: 1,
                col: 1,
                selected_chars: 0,
            }
        );

        // 单行含中文与 emoji（按标量值计数）
        let single = "a中🚀b";
        assert_eq!(
            compute_cursor_position(single, 3, 1..4),
            CursorPosition {
                line: 1,
                col: 4,
                selected_chars: 3,
            }
        );

        // 多行与反向选区（主光标在选区起点）
        let multi = "第一行\n第二🚀行\n第三行";
        assert_eq!(
            compute_cursor_position(multi, 4, 4..8),
            CursorPosition {
                line: 2,
                col: 1,
                selected_chars: 4,
            }
        );
        assert_eq!(
            compute_cursor_position(multi, 7, 4..7),
            CursorPosition {
                line: 2,
                col: 4,
                selected_chars: 3,
            }
        );

        // CRLF：\r\n 算一次换行，\r 不计入列号与选区字数
        let crlf = "ab\r\n中🚀\r\nc";
        assert_eq!(
            compute_cursor_position(crlf, 2, 0..0),
            CursorPosition {
                line: 1,
                col: 3,
                selected_chars: 0,
            }
        );
        assert_eq!(
            compute_cursor_position(crlf, 3, 0..0),
            CursorPosition {
                line: 1,
                col: 3,
                selected_chars: 0,
            }
        );
        assert_eq!(
            compute_cursor_position(crlf, 6, 0..9),
            CursorPosition {
                line: 2,
                col: 3,
                selected_chars: 7,
            }
        );
    }

    #[test]
    fn goto_line_input_parse_and_resolve_clamping() {
        assert_eq!(parse_goto_line_input("10"), Some((10, None)));
        assert_eq!(parse_goto_line_input(" 10 : 5 "), Some((10, Some(5))));
        assert_eq!(parse_goto_line_input("42：8"), Some((42, Some(8))));
        assert_eq!(parse_goto_line_input("0"), Some((0, None)));
        assert_eq!(parse_goto_line_input(""), None);
        assert_eq!(parse_goto_line_input("   "), None);
        assert_eq!(parse_goto_line_input("abc"), None);
        assert_eq!(parse_goto_line_input("-3"), None);
        assert_eq!(parse_goto_line_input("10:"), None);
        assert_eq!(parse_goto_line_input(":5"), None);
        assert_eq!(parse_goto_line_input("10:5:2"), None);

        let doc = "ab\n中🚀d\nxyz";
        assert_eq!(resolve_goto_byte_offset(doc, 0, None), 0);
        assert_eq!(resolve_goto_byte_offset(doc, 2, Some(2)), "ab\n中".len());
        assert_eq!(resolve_goto_byte_offset(doc, 2, Some(99)), "ab\n中🚀d".len());
        assert_eq!(resolve_goto_byte_offset(doc, 999, None), "ab\n中🚀d\n".len());
        assert_eq!(resolve_goto_byte_offset(doc, 999, Some(99)), doc.len());
    }

    #[test]
    fn gutter_and_trailing_hard_break_dots_render_for_visible_lines() {
        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        crate::theme::apply(&ctx, crate::theme::ThemeId::ZenHorizon);

        let mut doc = Document::from_file(
            "gutter.md".into(),
            "第一行  \n第二行\n```rust\ncode  \n```\n末行   ".into(),
        );
        let cfg = EditorConfig {
            font_size: 15.0,
            max_content_width: 0.0,
            auto_pair: true,
            auto_pair_in_code: true,
            paste_html_as_md: false,
            show_line_numbers: true,
            base_dir: None,
        };
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(480.0, 400.0))),
            focused: true,
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                let _ = show(ui, &mut doc, &cfg);
            });
        });
        out.textures_delta.clear();

        let mut rects = Vec::new();
        let mut texts = Vec::new();
        for cs in &out.shapes {
            collect_rects_and_texts(&cs.shape, &mut rects, &mut texts);
        }
        let dot_count = texts.iter().filter(|t| t.galley.text() == "\u{00B7}").count();
        assert_eq!(
            dot_count, 5,
            "2 spaces on line 1 + 3 spaces on line 6, skipping code block"
        );
        for n in ["1", "2", "3", "4", "5", "6"] {
            assert!(
                texts.iter().any(|t| t.galley.text() == n),
                "gutter should render line number {n}"
            );
        }
    }

    #[test]
    fn commonmark_fence_detection_and_enter_completion_edge_cases() {
        // 1. 4 个空格缩进或 Tab 开头属于缩进代码块，不开启围栏
        let indented = "    ```rust\nlet x = 1;\n";
        assert!(!is_in_fenced_code(indented, indented.find("let").unwrap()));
        let tabbed = "\t```rust\nlet x = 1;\n";
        assert!(!is_in_fenced_code(tabbed, tabbed.find("let").unwrap()));

        // 2. 单行内联三反引号 ```` ```foo``` ```` 的 info 含反引号，不是围栏
        let inline_triple = "```foo``` bar\n正文内容";
        assert!(!is_in_fenced_code(inline_triple, 4));
        assert!(!is_in_fenced_code(inline_triple, inline_triple.len()));

        // 3. ~~~ 嵌套在 ``` 内不应错误关闭 ```，仅同字符且 >= 开围栏长度方闭合
        let mixed = "````md\n~~~\ncode inside\n```\nstill inside\n````\nafter";
        assert!(is_in_fenced_code(mixed, mixed.find("code inside").unwrap()));
        assert!(is_in_fenced_code(mixed, mixed.find("still inside").unwrap()));
        assert!(!is_in_fenced_code(mixed, mixed.find("after").unwrap()));

        // 4. fence_enter_patch：外部已有 ~~~ 闭合围栏时，内部写 ```rust 不应破坏外层或误补全
        let inside_tilde = "~~~\n```rust\n~~~";
        let pos_c = byte_to_char(inside_tilde, "~~~\n```rust".len());
        assert!(fence_enter_patch(inside_tilde, pos_c..pos_c).is_none());

        // 5. 未闭合 ```rust 后即使下方存在 ~~~，也应补全 ```
        let unclosed_with_tilde = "```rust\n~~~";
        let end_line1 = byte_to_char(unclosed_with_tilde, "```rust".len());
        let p = fence_enter_patch(unclosed_with_tilde, end_line1..end_line1).unwrap();
        assert_eq!(p.insert, "\n\n```");
    }

    #[test]
    fn editor_theme_switch_keeps_painted_glyph_uvs_valid_in_current_atlas() {
        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        crate::theme::apply(&ctx, crate::theme::ThemeId::ZenHorizon);

        let content = "# DevDeck — 全栈本地开发工作台设计文档\n\n\
            > 定位：面向 Windows 全栈开发者的极致轻量级本地开发控制台。\n\n\
            采用 `原生 HTML / CSS / TypeScript`（零框架）。\n";
        let mut doc = Document::from_file("DESIGN.md".into(), content.into());
        let cfg = EditorConfig {
            font_size: 15.0,
            max_content_width: 0.0,
            auto_pair: true,
            auto_pair_in_code: true,
            paste_html_as_md: false,
            show_line_numbers: true,
            base_dir: None,
        };

        let run_step = |doc: &mut Document, switch_to: Option<crate::theme::ThemeId>, extra_preview: &str| {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(600.0, 500.0))),
                focused: true,
                ..Default::default()
            };
            let mut fresh_galley = None;
            let mut atlas_img = None;
            let mut out = ctx.run_ui(raw, |ui| {
                if let Some(theme_id) = switch_to {
                    crate::theme::apply(&ctx, theme_id);
                    *ui.style_mut() = (*ctx.global_style()).clone();
                }
                if !extra_preview.is_empty() {
                    let _ = ui.fonts_mut(|f| {
                        f.layout_no_wrap(
                            extra_preview.to_owned(),
                            egui::FontId::new(24.0, FontFamily::Name("bold".into())),
                            egui::Color32::WHITE,
                        )
                    });
                }
                egui::CentralPanel::default().show(ui, |ui| {
                    let _ = show(ui, doc, &cfg);
                });
                if let Some(cached) = doc.hl.cached_galley() {
                    fresh_galley = Some(ui.fonts_mut(|f| f.layout_job((*cached.job).clone())));
                }
                atlas_img = Some(ui.fonts(|f| f.image()));
            });
            out.textures_delta.clear();

            let mut rects = Vec::new();
            let mut texts = Vec::new();
            for cs in &out.shapes {
                collect_rects_and_texts(&cs.shape, &mut rects, &mut texts);
            }
            let ed_text = texts
                .iter()
                .find(|t| t.galley.text().contains("全栈本地开发"))
                .expect("editor text shape should be painted");
            let fresh = fresh_galley.expect("fresh galley should be laid out");
            let atlas = atlas_img.expect("atlas image should be readable");
            assert_eq!(ed_text.galley.rows.len(), fresh.rows.len());
            for (r, fr) in ed_text.galley.rows.iter().zip(fresh.rows.iter()) {
                for (g, fg) in r.glyphs.iter().zip(fr.glyphs.iter()) {
                    assert_eq!(g.uv_rect, fg.uv_rect, "stale glyph uv_rect for {:?}", g.chr);
                    if !g.uv_rect.is_nothing() {
                        let (x0, x1) = (g.uv_rect.min[0] as usize, g.uv_rect.max[0] as usize);
                        let (y0, y1) = (g.uv_rect.min[1] as usize, g.uv_rect.max[1] as usize);
                        assert!(x1 <= atlas.width() && y1 <= atlas.height());
                        assert!(
                            (y0..y1).any(|py| (x0..x1).any(|px| atlas[(px, py)].a() > 0)),
                            "transparent glyph texels for {:?}",
                            g.chr
                        );
                    }
                }
            }
            assert!(texts.iter().any(|t| t.galley.text() == "1"), "line 1 gutter missing");
        };

        // 浅色初始 -> 帧内切深色 -> 下一帧图集重建 -> 帧内切浅色 -> 下一帧图集重建
        run_step(&mut doc, None, "浅色初始预览标题ABCDEFGHIJKLMNOPQRSTUVWXYZ");
        run_step(&mut doc, Some(crate::theme::ThemeId::CarbonGold), "");
        run_step(&mut doc, None, "深色新图集大号粗体标题0123456789全栈本地开发工作台");
        run_step(&mut doc, Some(crate::theme::ThemeId::ZenHorizon), "");
        run_step(&mut doc, None, "浅色重建图集测试文字");
    }

    /// 模拟 OpenGL (`egui_glow`) 端的字体纹理上传状态：
    /// `pos == None` 全量重建纹理，`pos == Some([x, y])` 局部覆盖子矩形。
    struct SimulatedGpuFontAtlas {
        image: Option<egui::ColorImage>,
    }

    impl SimulatedGpuFontAtlas {
        fn new() -> Self {
            Self { image: None }
        }

        fn apply(&mut self, delta: &mut egui::TexturesDelta) {
            if let Some(deltas) = delta.set.get(&egui::TextureId::default()) {
                for d in deltas {
                    let egui::ImageData::Color(src) = &d.image;
                    match d.pos {
                        None => {
                            self.image = Some((**src).clone());
                        }
                        Some([px, py]) => {
                            let dst = self
                                .image
                                .as_mut()
                                .expect("partial font atlas update without base texture");
                            assert!(
                                px + src.width() <= dst.width() && py + src.height() <= dst.height(),
                                "partial delta [{px},{py}]+{}x{} exceeds GPU atlas {}x{}",
                                src.width(),
                                src.height(),
                                dst.width(),
                                dst.height()
                            );
                            for y in 0..src.height() {
                                for x in 0..src.width() {
                                    dst[(px + x, py + y)] = src[(x, y)];
                                }
                            }
                        }
                    }
                }
            }
            delta.clear();
        }

        fn verify_tessellated_text_quads(
            &self,
            ctx: &egui::Context,
            shapes: Vec<egui::epaint::ClippedShape>,
            ppp: f32,
            editor_galley: &egui::Galley,
        ) {
            let gpu_img = self.image.as_ref().expect("GPU font atlas should be uploaded");
            let [gw, gh] = gpu_img.size;
            // 1. 校验编辑器每个非空字形在 GPU 实际纹理中均落在有效墨迹像素内
            let mut glyph_checked = 0usize;
            for row in &editor_galley.rows {
                for g in &row.glyphs {
                    if g.uv_rect.is_nothing() {
                        continue;
                    }
                    let (x0, x1) = (g.uv_rect.min[0] as usize, g.uv_rect.max[0] as usize);
                    let (y0, y1) = (g.uv_rect.min[1] as usize, g.uv_rect.max[1] as usize);
                    assert!(
                        x1 <= gw && y1 <= gh,
                        "glyph {:?} uv_rect {:?} exceeds GPU atlas {}x{}",
                        g.chr,
                        g.uv_rect,
                        gw,
                        gh
                    );
                    assert!(
                        (y0..y1).any(|py| (x0..x1).any(|px| gpu_img[(px, py)].a() > 0)),
                        "glyph {:?} samples transparent pixels in GPU atlas",
                        g.chr
                    );
                    glyph_checked += 1;
                }
            }
            assert!(glyph_checked > 20, "expected >20 checked glyphs, got {glyph_checked}");

            // 2. 经 ctx.tessellate 生成真实三角形网格，校验所有字体纹理 UV 均在 [0, 1] 内且网格非空
            let primitives = ctx.tessellate(shapes, ppp);
            let mut font_mesh_tris = 0usize;
            for cp in &primitives {
                if let egui::epaint::Primitive::Mesh(mesh) = &cp.primitive
                    && mesh.texture_id == egui::TextureId::default()
                {
                    font_mesh_tris += mesh.indices.len() / 3;
                    for v in &mesh.vertices {
                        assert!(
                            v.uv.x.is_finite()
                                && v.uv.y.is_finite()
                                && (0.0..=1.0).contains(&v.uv.x)
                                && (0.0..=1.0).contains(&v.uv.y),
                            "tessellated vertex UV out of [0,1]: {:?}",
                            v.uv
                        );
                    }
                }
            }
            assert!(
                font_mesh_tris > 40,
                "expected tessellated font triangles, got {font_mesh_tris}"
            );
        }
    }

    #[test]
    fn editor_mid_pass_theme_switch_with_discard_updates_transfer_fn_and_gpu_atlas_in_same_frame() {
        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        crate::theme::apply(&ctx, crate::theme::ThemeId::ZenHorizon);

        let content = "# DevDeck — 全栈本地开发工作台设计文档\n\n\
            > 定位：面向 Windows 全栈开发者的极致轻量级本地开发控制台。\n\n\
            采用 `原生 HTML / CSS / TypeScript`（零框架）。\n";
        let mut doc = Document::from_file("DESIGN.md".into(), content.into());
        let cfg = EditorConfig {
            font_size: 15.0,
            max_content_width: 0.0,
            auto_pair: true,
            auto_pair_in_code: true,
            paste_html_as_md: false,
            show_line_numbers: true,
            base_dir: None,
        };
        let mut gpu = SimulatedGpuFontAtlas::new();

        // 逐一循环切换全部 5 套主题（含浅->深->浅->深->浅），并在帧内触发 request_discard（与 MdApp::set_theme 一致）
        let cycle = [
            crate::theme::ThemeId::ZenHorizon,
            crate::theme::ThemeId::CarbonGold,
            crate::theme::ThemeId::ScarletStreak,
            crate::theme::ThemeId::TitaniumGlass,
            crate::theme::ThemeId::AtelierContrast,
            crate::theme::ThemeId::ZenHorizon,
        ];

        for (step, &target_theme) in cycle.iter().enumerate() {
            let mut switched_in_pass1 = false;
            let mut observed_transfer = None;
            let mut observed_theme = None;
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 500.0))),
                focused: true,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                // 模拟 top_bar 在帧内切换主题并调用 request_discard("theme changed")
                if step > 0 && !switched_in_pass1 {
                    switched_in_pass1 = true;
                    crate::theme::apply(&ctx, target_theme);
                    ctx.request_discard("theme changed");
                    *ui.style_mut() = (*ctx.global_style()).clone();
                }
                observed_transfer = Some(ui.fonts(|f| f.options().color_transfer_function));
                observed_theme = Some(crate::theme::current_id(&ctx));
                let _ = ui.fonts_mut(|f| {
                    f.layout_no_wrap(
                        format!("PreviewHeading-{step}-{}", target_theme.en_name()),
                        egui::FontId::new(22.0, FontFamily::Name("bold".into())),
                        egui::Color32::WHITE,
                    )
                });
                egui::CentralPanel::default().show(ui, |ui| {
                    let _ = show(ui, &mut doc, &cfg);
                });
            });

            if step > 0 {
                assert_eq!(
                    out.platform_output.num_completed_passes, 2,
                    "mid-pass theme switch to {:?} should complete in 2 passes via request_discard",
                    target_theme
                );
            }
            let expected_transfer = if target_theme.is_dark() {
                egui::epaint::FontColorTransferFunction::DARK_MODE_DEFAULT
            } else {
                egui::epaint::FontColorTransferFunction::LIGHT_MODE_DEFAULT
            };
            assert_eq!(
                observed_transfer,
                Some(expected_transfer),
                "presented pass must already use target theme {:?}'s transfer function",
                target_theme
            );
            assert_eq!(observed_theme, Some(target_theme));

            gpu.apply(&mut out.textures_delta);
            let galley = doc.hl.cached_galley().expect("editor galley cached").clone();
            gpu.verify_tessellated_text_quads(&ctx, out.shapes, out.pixels_per_point, &galley);
        }

        // 同时验证 max_passes = 1（禁用 discard 退化路径）下连续两帧 GPU 图集 UV 也完全有效
        ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::new(1).unwrap());
        let mut did_switch = false;
        for _ in 0..2 {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 500.0))),
                focused: true,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                if !did_switch {
                    did_switch = true;
                    crate::theme::apply(&ctx, crate::theme::ThemeId::CarbonGold);
                    ctx.request_discard("theme changed");
                    *ui.style_mut() = (*ctx.global_style()).clone();
                }
                egui::CentralPanel::default().show(ui, |ui| {
                    let _ = show(ui, &mut doc, &cfg);
                });
            });
            assert_eq!(out.platform_output.num_completed_passes, 1);
            gpu.apply(&mut out.textures_delta);
            let galley = doc.hl.cached_galley().expect("editor galley cached").clone();
            gpu.verify_tessellated_text_quads(&ctx, out.shapes, out.pixels_per_point, &galley);
        }
    }

    #[test]
    fn editor_and_preview_custom_font_switch_with_theme_and_zoom_keep_gpu_atlas_valid() {
        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        crate::theme::apply(&ctx, crate::theme::ThemeId::ZenHorizon);

        let content = "# 自定义字体与主题联动测试\n\n\
            正文包含中文、English、`inline_code` 与 **粗体标题**。\n\n\
            - 列表项一：验证编辑器与预览区同步切换\n\
            - 列表项二：验证高度缓存与图集 UV\n";
        let mut doc = Document::from_file("FONT_TEST.md".into(), content.into());
        let cfg = EditorConfig {
            font_size: 15.0,
            max_content_width: 0.0,
            auto_pair: true,
            auto_pair_in_code: true,
            paste_html_as_md: false,
            show_line_numbers: true,
            base_dir: None,
        };
        let parse_opts = crate::markdown::ParseOptions {
            sup_sub: false,
            front_matter: true,
            math: true,
        };
        let cat = crate::fonts::scan_system_fonts();
        let custom_editor_font = cat
            .families
            .keys()
            .find(|n| n.as_str() == "Cascadia Mono" || n.as_str() == "Consolas")
            .cloned()
            .unwrap_or_default();
        let custom_preview_font = cat
            .families
            .keys()
            .find(|n| n.as_str() == "Microsoft YaHei UI" || n.as_str() == "Microsoft YaHei")
            .cloned()
            .unwrap_or_default();

        let mut gpu = SimulatedGpuFontAtlas::new();
        let scenarios = [
            (crate::theme::ThemeId::ZenHorizon, 1.0_f32, None),
            (
                crate::theme::ThemeId::CarbonGold,
                1.25_f32,
                Some(crate::fonts::FontChoice {
                    preview: custom_preview_font,
                    editor: custom_editor_font,
                    code: String::new(),
                }),
            ),
            (
                crate::theme::ThemeId::ZenHorizon,
                1.0_f32,
                Some(crate::fonts::FontChoice::default()),
            ),
        ];

        for (step, (theme_id, zoom, font_choice)) in scenarios.into_iter().enumerate() {
            ctx.set_zoom_factor(zoom);
            let mut applied_mid_pass = false;
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(960.0, 540.0))),
                focused: true,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                let pcfg = crate::document::ParseConfig {
                    theme: crate::theme::current_id(&ctx),
                    font_size: 16.0,
                    line_height: 1.6,
                    para_spacing: 0.75,
                    opts: &parse_opts,
                    immediate: true,
                };
                doc.ensure_parsed(&ctx, &pcfg);
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.columns(2, |cols| {
                        let _ = show(&mut cols[0], &mut doc, &cfg);
                        if let Some((parsed, th, key)) = doc.parsed.get() {
                            let popts = crate::preview::PreviewOptions {
                                base_dir: None,
                                code_line_numbers: true,
                                max_content_width: 0.0,
                                allow_local_open: false,
                                pending_images: None,
                                highlight_block: None,
                            };
                            let _ = doc.preview.ui(&mut cols[1], doc.uid, parsed, th, key, popts);
                        }
                    });
                });
                // 模拟 settings_window 在 central_panel 之后同时切换主题与自定义字体并 request_discard
                if step > 0 && !applied_mid_pass {
                    applied_mid_pass = true;
                    crate::theme::apply(&ctx, theme_id);
                    ctx.request_discard("theme changed");
                    if let Some(choice) = font_choice.as_ref() {
                        crate::fonts::apply_choice(&ctx, Some(&cat), choice);
                        ctx.request_discard("fonts changed");
                    }
                }
            });
            if step > 0 {
                assert_eq!(out.platform_output.num_completed_passes, 2);
            }
            gpu.apply(&mut out.textures_delta);
            let galley = doc.hl.cached_galley().expect("editor galley cached").clone();
            gpu.verify_tessellated_text_quads(&ctx, out.shapes, out.pixels_per_point, &galley);
        }
    }
}
