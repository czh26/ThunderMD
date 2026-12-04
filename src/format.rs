//! Markdown 格式化命令（包裹、标题、引用、列表、链接/图片、表格）与列表智能编辑（Enter/Tab）纯函数逻辑。

use crate::editor::{
    TextPatch, byte_to_char, char_to_byte, fence_state_before_line, is_in_fenced_code, step_fence_line,
};
use std::ops::Range;

fn clamped_sel(text: &str, sel_chars: Range<usize>) -> Range<usize> {
    let max_c = text.chars().count();
    let a = sel_chars.start.min(max_c);
    let b = sel_chars.end.min(max_c);
    a.min(b)..a.max(b)
}

fn line_bounds_for_sel(text: &str, sel_chars: Range<usize>) -> (usize, usize, usize, usize) {
    let sel = clamped_sel(text, sel_chars);
    let b0 = char_to_byte(text, sel.start);
    let b1 = char_to_byte(text, sel.end);
    let end_anchor = if b1 > b0 && text[..b1].ends_with('\n') {
        b1 - 1
    } else {
        b1
    };
    let block_start = text[..b0].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let block_end = text[end_anchor..]
        .find('\n')
        .map(|i| end_anchor + i)
        .unwrap_or(text.len());
    (b0, b1, block_start, block_end)
}

fn is_escaped_at(s: &str, byte_idx: usize) -> bool {
    let backslashes = s[..byte_idx].bytes().rev().take_while(|&b| b == b'\\').count();
    backslashes % 2 == 1
}

fn star_run_counts(s: &str, pos: usize) -> (usize, usize) {
    let left = s[..pos].bytes().rev().take_while(|&b| b == b'*').count();
    let right = s[pos..].bytes().take_while(|&b| b == b'*').count();
    (left, right)
}

fn is_surrounded_outside(text: &str, b0: usize, b1: usize, marker: &str) -> bool {
    match marker {
        "*" => {
            let (left, _) = star_run_counts(text, b0);
            let (_, right) = star_run_counts(text, b1);
            left % 2 == 1 && right % 2 == 1
        }
        "**" => {
            let (left, _) = star_run_counts(text, b0);
            let (_, right) = star_run_counts(text, b1);
            left >= 2 && right >= 2
        }
        "`" => {
            let left = text[..b0].bytes().rev().take_while(|&b| b == b'`').count();
            let right = text[b1..].bytes().take_while(|&b| b == b'`').count();
            left == 1 && right == 1
        }
        _ => text[..b0].ends_with(marker) && text[b1..].starts_with(marker),
    }
}

fn is_wrapped_inside(selected: &str, marker: &str) -> bool {
    if selected.len() < marker.len() * 2 || !selected.starts_with(marker) || !selected.ends_with(marker) {
        return false;
    }
    match marker {
        "*" => {
            let left = selected.bytes().take_while(|&b| b == b'*').count();
            let right = selected.bytes().rev().take_while(|&b| b == b'*').count();
            if left == selected.len() {
                selected.len() == 2
            } else {
                left % 2 == 1 && right % 2 == 1
            }
        }
        "`" => {
            let left = selected.bytes().take_while(|&b| b == b'`').count();
            let right = selected.bytes().rev().take_while(|&b| b == b'`').count();
            if left == selected.len() {
                selected.len() == 2
            } else {
                left == 1 && right == 1
            }
        }
        _ => true,
    }
}

/// 在单行内查找包含光标 `cur` 的成对包裹标记 `(open_start, close_start)`（均为行内字节偏移）。
fn find_enclosing_wrap_span(line: &str, cur: usize, marker: &str) -> Option<(usize, usize)> {
    let bytes = line.as_bytes();
    let m_len = marker.len();
    let mut open: Option<usize> = None;

    match marker {
        "*" | "**" => {
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] != b'*' || is_escaped_at(line, i) {
                    i += 1;
                    continue;
                }
                let run_start = i;
                while i < bytes.len() && bytes[i] == b'*' {
                    i += 1;
                }
                let run_len = i - run_start;
                let matches_kind = if marker == "*" { run_len % 2 == 1 } else { run_len >= 2 };
                if !matches_kind {
                    continue;
                }
                let prev_ws = run_start == 0 || line[..run_start].chars().next_back().is_some_and(char::is_whitespace);
                let next_ws = i == line.len() || line[i..].chars().next().is_some_and(char::is_whitespace);
                if let Some(o) = open
                    && !prev_ws
                {
                    let close_start = run_start;
                    let close_end = close_start + m_len;
                    if o < cur && cur < close_end {
                        return Some((o, close_start));
                    }
                    open = None;
                    continue;
                }
                if !next_ws && open.is_none() {
                    open = Some(run_start);
                }
            }
            None
        }
        "`" => {
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] != b'`' || is_escaped_at(line, i) {
                    i += 1;
                    continue;
                }
                let run_start = i;
                while i < bytes.len() && bytes[i] == b'`' {
                    i += 1;
                }
                if i - run_start != 1 {
                    continue;
                }
                if let Some(o) = open {
                    if o < cur && cur < run_start + 1 {
                        return Some((o, run_start));
                    }
                    open = None;
                } else {
                    open = Some(run_start);
                }
            }
            None
        }
        "~~" | "==" => {
            let ch = bytes_marker_char(marker);
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] != ch || is_escaped_at(line, i) {
                    i += 1;
                    continue;
                }
                let run_start = i;
                while i < bytes.len() && bytes[i] == ch {
                    i += 1;
                }
                if i - run_start != m_len {
                    continue;
                }
                let prev_ws = run_start == 0 || line[..run_start].chars().next_back().is_some_and(char::is_whitespace);
                let next_ws = i == line.len() || line[i..].chars().next().is_some_and(char::is_whitespace);
                if let Some(o) = open
                    && !prev_ws
                {
                    if o < cur && cur < i {
                        return Some((o, run_start));
                    }
                    open = None;
                    continue;
                }
                if !next_ws && open.is_none() {
                    open = Some(run_start);
                }
            }
            None
        }
        _ => None,
    }
}

fn bytes_marker_char(marker: &str) -> u8 {
    marker.as_bytes()[0]
}

/// 包裹或取消包裹行内标记（`**`、`*`、`~~`、`==`、`` ` ``）。
pub fn toggle_wrap(text: &str, sel_chars: Range<usize>, marker: &str) -> Option<TextPatch> {
    if marker.is_empty() {
        return None;
    }
    let sel = clamped_sel(text, sel_chars);
    let b0 = char_to_byte(text, sel.start);
    let b1 = char_to_byte(text, sel.end);
    if range_touches_fenced_code(text, b0, b1) {
        return None;
    }

    let m_bytes = marker.len();
    let m_chars = marker.chars().count();

    if sel.start < sel.end {
        let selected = &text[b0..b1];
        if is_wrapped_inside(selected, marker) {
            let inner = &selected[m_bytes..selected.len() - m_bytes];
            return Some(TextPatch {
                replace_bytes: b0..b1,
                insert: inner.to_string(),
                new_sel_chars: sel.start..(sel.end - 2 * m_chars),
            });
        }
        if is_surrounded_outside(text, b0, b1, marker) {
            return Some(TextPatch {
                replace_bytes: (b0 - m_bytes)..(b1 + m_bytes),
                insert: selected.to_string(),
                new_sel_chars: (sel.start - m_chars)..(sel.end - m_chars),
            });
        }
        return Some(TextPatch {
            replace_bytes: b0..b1,
            insert: format!("{marker}{selected}{marker}"),
            new_sel_chars: (sel.start + m_chars)..(sel.end + m_chars),
        });
    }

    // 无选区：1. 若紧邻空标记对则删除
    if is_surrounded_outside(text, b0, b0, marker) {
        let cur = sel.start - m_chars;
        return Some(TextPatch {
            replace_bytes: (b0 - m_bytes)..(b0 + m_bytes),
            insert: String::new(),
            new_sel_chars: cur..cur,
        });
    }

    // 2. 若光标位于当前行某个已包裹片段内部，去掉包裹
    let line_start = text[..b0].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line_end = text[b0..].find('\n').map(|i| b0 + i).unwrap_or(text.len());
    let line = &text[line_start..line_end];
    let cur_in_line = b0 - line_start;
    if let Some((o, c)) = find_enclosing_wrap_span(line, cur_in_line, marker) {
        let open_abs = line_start + o;
        let close_abs = line_start + c;
        let inner = text[(open_abs + m_bytes)..close_abs].to_string();
        let new_c = if cur_in_line <= o + m_bytes {
            byte_to_char(text, open_abs)
        } else if cur_in_line >= c {
            byte_to_char(text, close_abs) - m_chars
        } else {
            sel.start - m_chars
        };
        return Some(TextPatch {
            replace_bytes: open_abs..(close_abs + m_bytes),
            insert: inner,
            new_sel_chars: new_c..new_c,
        });
    }

    // 3. 插入一对标记并将光标放到中间
    let mid = sel.start + m_chars;
    Some(TextPatch {
        replace_bytes: b0..b0,
        insert: format!("{marker}{marker}"),
        new_sel_chars: mid..mid,
    })
}

/// 判断剪贴板文本是否为单行 http / https / mailto URL。
pub fn extract_clipboard_url(raw: Option<&str>) -> Option<&str> {
    let s = raw?.trim();
    if s.is_empty() || s.contains(['\n', '\r']) {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("http://") {
        return (!rest.is_empty()).then_some(s);
    }
    if let Some(rest) = lower.strip_prefix("https://") {
        return (!rest.is_empty()).then_some(s);
    }
    if let Some(rest) = lower.strip_prefix("mailto:") {
        return (!rest.is_empty()).then_some(s);
    }
    None
}

fn insert_link_or_image(
    text: &str,
    sel_chars: Range<usize>,
    clipboard: Option<&str>,
    is_image: bool,
) -> Option<TextPatch> {
    let sel = clamped_sel(text, sel_chars);
    let b0 = char_to_byte(text, sel.start);
    let b1 = char_to_byte(text, sel.end);
    if range_touches_fenced_code(text, b0, b1) {
        return None;
    }

    let bang = if is_image { "!" } else { "" };
    let bang_chars = usize::from(is_image);
    let url = extract_clipboard_url(clipboard);

    if sel.start < sel.end {
        let selected = &text[b0..b1];
        let sel_len = sel.end - sel.start;
        if let Some(u) = url {
            let insert = format!("{bang}[{selected}]({u})");
            let end_c = sel.start + insert.chars().count();
            return Some(TextPatch {
                replace_bytes: b0..b1,
                insert,
                new_sel_chars: end_c..end_c,
            });
        }
        let insert = format!("{bang}[{selected}]()");
        // 光标停在 () 中间
        let cur = sel.start + bang_chars + 1 + sel_len + 2;
        return Some(TextPatch {
            replace_bytes: b0..b1,
            insert,
            new_sel_chars: cur..cur,
        });
    }

    if let Some(u) = url {
        let insert = format!("{bang}[]({u})");
        // 光标停在 [] 中间方便输入链接文字 / alt
        let cur = sel.start + bang_chars + 1;
        return Some(TextPatch {
            replace_bytes: b0..b0,
            insert,
            new_sel_chars: cur..cur,
        });
    }

    let insert = format!("{bang}[]()");
    let cur = sel.start + bang_chars + 1;
    Some(TextPatch {
        replace_bytes: b0..b0,
        insert,
        new_sel_chars: cur..cur,
    })
}

/// 插入 Markdown 链接 `[text](url)`；有选区包裹选区，剪贴板是 URL 时自动填入。
pub fn insert_link_patch(text: &str, sel_chars: Range<usize>, clipboard: Option<&str>) -> Option<TextPatch> {
    insert_link_or_image(text, sel_chars, clipboard, false)
}

/// 插入 Markdown 图片 `![alt](url)`；有选区作为 alt，剪贴板是 URL 时自动填入。
pub fn insert_image_patch(text: &str, sel_chars: Range<usize>, clipboard: Option<&str>) -> Option<TextPatch> {
    insert_link_or_image(text, sel_chars, clipboard, true)
}

/// 插入 GFM 表格（`rows` 含表头，至少 2 行；`cols` 至少 1 列），光标选中首个表头单元格内容。
pub fn insert_table_patch(text: &str, sel_chars: Range<usize>, rows: usize, cols: usize) -> Option<TextPatch> {
    let sel = clamped_sel(text, sel_chars);
    let b0 = char_to_byte(text, sel.start);
    let b1 = char_to_byte(text, sel.end);
    if range_touches_fenced_code(text, b0, b1) {
        return None;
    }

    let rows = rows.max(2);
    let cols = cols.max(1);

    let mut table = String::new();
    table.push('|');
    for c in 1..=cols {
        table.push_str(&format!(" 列 {c} |"));
    }
    table.push('\n');
    table.push('|');
    for _ in 0..cols {
        table.push_str("---|");
    }
    for _ in 1..rows {
        table.push('\n');
        table.push('|');
        for _ in 0..cols {
            table.push_str("  |");
        }
    }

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
    let insert = format!("{prefix}{table}{suffix}");
    let first_cell_start = sel.start + prefix.chars().count() + 2; // "| "
    let first_cell_end = first_cell_start + "列 1".chars().count();
    Some(TextPatch {
        replace_bytes: b0..b1,
        insert,
        new_sel_chars: first_cell_start..first_cell_end,
    })
}

/// ATX 标题解析：返回 `(indent_bytes, prefix_end_bytes, level)`。
fn parse_heading_prefix(line: &str) -> Option<(usize, usize, u8)> {
    let indent_bytes = line.bytes().take_while(|&b| b == b' ').count().min(3);
    let rest = &line[indent_bytes..];
    let hashes = rest.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let after_hashes = &rest[hashes..];
    if after_hashes.is_empty() {
        return Some((indent_bytes, indent_bytes + hashes, hashes as u8));
    }
    let spaces = after_hashes.bytes().take_while(|&b| b == b' ' || b == b'\t').count();
    if spaces == 0 {
        return None;
    }
    Some((indent_bytes, indent_bytes + hashes + spaces, hashes as u8))
}

/// 引用前缀解析：返回 `(indent_bytes, prefix_end_bytes)`。
fn parse_blockquote_prefix(line: &str) -> Option<(usize, usize)> {
    let indent_bytes = line.bytes().take_while(|&b| b == b' ' || b == b'\t').count();
    let rest = &line[indent_bytes..];
    if !rest.starts_with('>') {
        return None;
    }
    let mut end = indent_bytes + 1;
    if line.as_bytes().get(end) == Some(&b' ') {
        end += 1;
    }
    Some((indent_bytes, end))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListKind {
    Bullet(char),
    Ordered { num: u64, delim: char },
    Task { bullet: char, checked: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ListPrefix {
    indent_bytes: usize,
    prefix_end_bytes: usize,
    kind: ListKind,
}

fn parse_list_prefix(line: &str) -> Option<ListPrefix> {
    let indent_bytes = line.bytes().take_while(|&b| b == b' ' || b == b'\t').count();
    let rest = &line[indent_bytes..];
    let first = rest.chars().next()?;

    if matches!(first, '-' | '*' | '+') {
        let after_marker = &rest[1..];
        let ws1 = after_marker.bytes().take_while(|&b| b == b' ' || b == b'\t').count();
        if ws1 == 0 {
            return None;
        }
        let after_ws1 = &after_marker[ws1..];
        let ab = after_ws1.as_bytes();
        if ab.len() >= 3 && ab[0] == b'[' && matches!(ab[1], b' ' | b'x' | b'X') && ab[2] == b']' {
            let after_box = &after_ws1[3..];
            let ws2 = after_box.bytes().take_while(|&b| b == b' ' || b == b'\t').count();
            if ws2 > 0 || after_box.is_empty() {
                return Some(ListPrefix {
                    indent_bytes,
                    prefix_end_bytes: indent_bytes + 1 + ws1 + 3 + ws2,
                    kind: ListKind::Task {
                        bullet: first,
                        checked: ab[1] != b' ',
                    },
                });
            }
        }
        return Some(ListPrefix {
            indent_bytes,
            prefix_end_bytes: indent_bytes + 1 + ws1,
            kind: ListKind::Bullet(first),
        });
    }

    if first.is_ascii_digit() {
        let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits_len == 0 || digits_len > 9 {
            return None;
        }
        let delim = rest.as_bytes().get(digits_len).copied()?;
        if !matches!(delim, b'.' | b')') {
            return None;
        }
        let after_delim = &rest[digits_len + 1..];
        let ws = after_delim.bytes().take_while(|&b| b == b' ' || b == b'\t').count();
        if ws == 0 {
            return None;
        }
        let num = rest[..digits_len].parse::<u64>().ok()?;
        return Some(ListPrefix {
            indent_bytes,
            prefix_end_bytes: indent_bytes + digits_len + 1 + ws,
            kind: ListKind::Ordered {
                num,
                delim: delim as char,
            },
        });
    }

    None
}

/// 对选中覆盖的行逐行应用变换，并根据每行的列变化精确映射光标/选区。
fn range_touches_fenced_code(text: &str, b0: usize, b1: usize) -> bool {
    if b0 >= b1 {
        return is_in_fenced_code(text, b0);
    }
    let mut fence: Option<(char, usize)> = None;
    let mut pos = 0usize;
    for raw in text.split('\n') {
        let line_end = pos + raw.len();
        let (next_fence, in_fence) = step_fence_line(fence, raw);
        fence = next_fence;
        if line_end >= b0
            && pos <= b1
            && in_fence
            && ((pos < b1 && line_end > b0) || (raw.is_empty() && pos >= b0 && pos < b1))
        {
            return true;
        }
        if line_end >= b1 {
            break;
        }
        pos = line_end + 1;
    }
    false
}

fn block_fence_mask(text: &str, block_start: usize, lines: &[&str]) -> Vec<bool> {
    let mut fence = fence_state_before_line(text, block_start);
    let mut mask = Vec::with_capacity(lines.len());
    for &line in lines {
        let (next_fence, in_fence) = step_fence_line(fence, line);
        fence = next_fence;
        mask.push(in_fence);
    }
    mask
}

fn filter_non_fenced_lines<'a>(text: &str, block_start: usize, lines: &[&'a str], multi: bool) -> Vec<&'a str> {
    let mask = block_fence_mask(text, block_start, lines);
    lines
        .iter()
        .enumerate()
        .filter(|&(idx, l)| !mask[idx] && (!multi || !l.trim().is_empty()))
        .map(|(_, &l)| l)
        .collect()
}

fn transform_lines(
    text: &str,
    sel_chars: Range<usize>,
    mut per_line: impl FnMut(usize, &str, usize) -> (String, usize, usize),
) -> Option<TextPatch> {
    let sel = clamped_sel(text, sel_chars);
    let (b0, b1, block_start, block_end) = line_bounds_for_sel(text, sel.clone());
    if is_in_fenced_code(text, b0) {
        return None;
    }

    let block = &text[block_start..block_end];
    let lines: Vec<&str> = block.split('\n').collect();
    let line_count = lines.len();
    let fence_mask = block_fence_mask(text, block_start, &lines);

    let mut out = String::with_capacity(block.len() + line_count * 4);
    let mut changed = false;
    let mut cur_line_byte = block_start;
    let mut new_c0: Option<usize> = None;
    let mut new_c1: Option<usize> = None;
    let block_start_chars = byte_to_char(text, block_start);
    let mut running_chars = block_start_chars;

    for (idx, &line) in lines.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
            running_chars += 1;
        }
        let line_start_abs = cur_line_byte;
        let line_end_abs = line_start_abs + line.len();
        let (new_line, old_prefix_chars, new_prefix_chars) = if fence_mask[idx] {
            (line.to_string(), 0, 0)
        } else {
            per_line(idx, line, line_count)
        };
        if new_line != line {
            changed = true;
        }

        let new_line_chars = new_line.chars().count();
        let adjust_col = |abs_b: usize| -> usize {
            let col_chars = byte_to_char(line, abs_b - line_start_abs);
            let adj = if col_chars <= old_prefix_chars {
                new_prefix_chars
            } else {
                col_chars - old_prefix_chars + new_prefix_chars
            };
            running_chars + adj.min(new_line_chars)
        };

        if new_c0.is_none() && b0 >= line_start_abs && b0 <= line_end_abs {
            if sel.start < sel.end && line_count > 1 && b0 == line_start_abs {
                new_c0 = Some(running_chars);
            } else {
                new_c0 = Some(adjust_col(b0));
            }
        }
        if b1 >= line_start_abs && b1 <= line_end_abs {
            if b1 > b0 && text[..b1].ends_with('\n') && idx + 1 == line_count {
                new_c1 = Some(running_chars + new_line_chars);
            } else {
                new_c1 = Some(adjust_col(b1));
            }
        }

        out.push_str(&new_line);
        running_chars += new_line_chars;
        cur_line_byte = line_end_abs + 1;
    }

    if !changed {
        return None;
    }

    let final_c0 = new_c0.unwrap_or(block_start_chars);
    let final_c1 = if sel.start == sel.end {
        final_c0
    } else {
        let c1 = new_c1.unwrap_or(block_start_chars + out.chars().count());
        if b1 > b0 && text[..b1].ends_with('\n') {
            block_start_chars + out.chars().count() + 1
        } else {
            c1
        }
    };
    let (a, b) = (final_c0.min(final_c1), final_c0.max(final_c1));

    Some(TextPatch {
        replace_bytes: block_start..block_end,
        insert: out,
        new_sel_chars: a..b,
    })
}

/// 切换指定级别（1..=6）ATX 标题：全为目标级别则去掉标题，否则设为目标级别。
pub fn toggle_heading(text: &str, sel_chars: Range<usize>, level: u8) -> Option<TextPatch> {
    if !(1..=6).contains(&level) {
        return None;
    }
    let (_, _, block_start, block_end) = line_bounds_for_sel(text, sel_chars.clone());
    let block = &text[block_start..block_end];
    let lines: Vec<&str> = block.split('\n').collect();
    let multi = lines.len() > 1;
    let target_lines = filter_non_fenced_lines(text, block_start, &lines, multi);
    if target_lines.is_empty() {
        return None;
    }
    let all_same_level = target_lines
        .iter()
        .all(|l| parse_heading_prefix(l).is_some_and(|(_, _, lv)| lv == level));
    let hashes = "#".repeat(level as usize);

    transform_lines(text, sel_chars, |_, line, total| {
        if total > 1 && line.trim().is_empty() {
            return (line.to_string(), 0, 0);
        }
        if all_same_level {
            if let Some((indent_b, pref_end_b, _)) = parse_heading_prefix(line) {
                let indent = &line[..indent_b];
                let content = &line[pref_end_b..];
                let old_c = byte_to_char(line, pref_end_b);
                let new_c = indent.chars().count();
                return (format!("{indent}{content}"), old_c, new_c);
            }
            return (line.to_string(), 0, 0);
        }
        if let Some((indent_b, pref_end_b, _)) = parse_heading_prefix(line) {
            let indent = &line[..indent_b];
            let content = &line[pref_end_b..];
            let old_c = byte_to_char(line, pref_end_b);
            let new_line = format!("{indent}{hashes} {content}");
            let new_c = indent.chars().count() + hashes.len() + 1;
            (new_line, old_c, new_c)
        } else {
            let indent_b = line.bytes().take_while(|&b| b == b' ').count().min(3);
            let indent = &line[..indent_b];
            let content = &line[indent_b..];
            let old_c = indent.chars().count();
            let new_line = format!("{indent}{hashes} {content}");
            let new_c = old_c + hashes.len() + 1;
            (new_line, old_c, new_c)
        }
    })
}

/// 提升标题级别（H2..H6 → H1..H5；普通段落 → H1；已是 H1 保持不变）。
pub fn promote_heading(text: &str, sel_chars: Range<usize>) -> Option<TextPatch> {
    transform_lines(text, sel_chars, |_, line, total| {
        if total > 1 && line.trim().is_empty() {
            return (line.to_string(), 0, 0);
        }
        match parse_heading_prefix(line) {
            Some((indent_b, pref_end_b, level)) if level > 1 => {
                let indent = &line[..indent_b];
                let content = &line[pref_end_b..];
                let hashes = "#".repeat((level - 1) as usize);
                let old_c = byte_to_char(line, pref_end_b);
                let new_c = indent.chars().count() + hashes.len() + 1;
                (format!("{indent}{hashes} {content}"), old_c, new_c)
            }
            Some((_, pref_end_b, _)) => {
                let c = byte_to_char(line, pref_end_b);
                (line.to_string(), c, c)
            }
            None => {
                let indent_b = line.bytes().take_while(|&b| b == b' ').count().min(3);
                let indent = &line[..indent_b];
                let content = &line[indent_b..];
                let old_c = indent.chars().count();
                (format!("{indent}# {content}"), old_c, old_c + 2)
            }
        }
    })
}

/// 降低标题级别（H1..H5 → H2..H6；H6 → 去掉标题变为普通段落）。
pub fn demote_heading(text: &str, sel_chars: Range<usize>) -> Option<TextPatch> {
    transform_lines(text, sel_chars, |_, line, total| {
        if total > 1 && line.trim().is_empty() {
            return (line.to_string(), 0, 0);
        }
        match parse_heading_prefix(line) {
            Some((indent_b, pref_end_b, level)) if level < 6 => {
                let indent = &line[..indent_b];
                let content = &line[pref_end_b..];
                let hashes = "#".repeat((level + 1) as usize);
                let old_c = byte_to_char(line, pref_end_b);
                let new_c = indent.chars().count() + hashes.len() + 1;
                (format!("{indent}{hashes} {content}"), old_c, new_c)
            }
            Some((indent_b, pref_end_b, _)) => {
                let indent = &line[..indent_b];
                let content = &line[pref_end_b..];
                let old_c = byte_to_char(line, pref_end_b);
                let new_c = indent.chars().count();
                (format!("{indent}{content}"), old_c, new_c)
            }
            None => (line.to_string(), 0, 0),
        }
    })
}

/// 切换引用块（`> `）。
pub fn toggle_blockquote(text: &str, sel_chars: Range<usize>) -> Option<TextPatch> {
    let (_, _, block_start, block_end) = line_bounds_for_sel(text, sel_chars.clone());
    let block = &text[block_start..block_end];
    let lines: Vec<&str> = block.split('\n').collect();
    let multi = lines.len() > 1;
    let target_lines = filter_non_fenced_lines(text, block_start, &lines, multi);
    let all_quoted = !target_lines.is_empty() && target_lines.iter().all(|l| parse_blockquote_prefix(l).is_some());

    transform_lines(text, sel_chars, |_, line, _| {
        if all_quoted {
            if let Some((indent_b, pref_end_b)) = parse_blockquote_prefix(line) {
                let indent = &line[..indent_b];
                let content = &line[pref_end_b..];
                let old_c = byte_to_char(line, pref_end_b);
                let new_c = indent.chars().count();
                return (format!("{indent}{content}"), old_c, new_c);
            }
            return (line.to_string(), 0, 0);
        }
        if parse_blockquote_prefix(line).is_some() {
            let (_, pref_end_b) = parse_blockquote_prefix(line).unwrap();
            let c = byte_to_char(line, pref_end_b);
            (line.to_string(), c, c)
        } else if line.is_empty() {
            ("> ".to_string(), 0, 2)
        } else {
            (format!("> {line}"), 0, 2)
        }
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TargetList {
    Bullet,
    Ordered,
    Task,
}

fn toggle_list_kind(text: &str, sel_chars: Range<usize>, target: TargetList) -> Option<TextPatch> {
    let (_, _, block_start, block_end) = line_bounds_for_sel(text, sel_chars.clone());
    let block = &text[block_start..block_end];
    let lines: Vec<&str> = block.split('\n').collect();
    let multi = lines.len() > 1;
    let target_lines = filter_non_fenced_lines(text, block_start, &lines, multi);
    if target_lines.is_empty() {
        return None;
    }

    let all_match = target_lines.iter().all(|l| match (parse_list_prefix(l), target) {
        (Some(p), TargetList::Bullet) => matches!(p.kind, ListKind::Bullet(_)),
        (Some(p), TargetList::Ordered) => matches!(p.kind, ListKind::Ordered { .. }),
        (Some(p), TargetList::Task) => matches!(p.kind, ListKind::Task { .. }),
        _ => false,
    });

    let mut order_num = 1u64;
    transform_lines(text, sel_chars, |_, line, total| {
        if total > 1 && line.trim().is_empty() {
            return (line.to_string(), 0, 0);
        }
        let parsed = parse_list_prefix(line);
        if all_match {
            if let Some(p) = parsed {
                let indent = &line[..p.indent_bytes];
                let content = &line[p.prefix_end_bytes..];
                let old_c = byte_to_char(line, p.prefix_end_bytes);
                let new_c = indent.chars().count();
                return (format!("{indent}{content}"), old_c, new_c);
            }
            return (line.to_string(), 0, 0);
        }

        let marker_str = match target {
            TargetList::Bullet => "- ".to_string(),
            TargetList::Ordered => {
                let s = format!("{order_num}. ");
                order_num += 1;
                s
            }
            TargetList::Task => "- [ ] ".to_string(),
        };

        if let Some(p) = parsed {
            let indent = &line[..p.indent_bytes];
            let content = &line[p.prefix_end_bytes..];
            let old_c = byte_to_char(line, p.prefix_end_bytes);
            let new_c = indent.chars().count() + marker_str.chars().count();
            (format!("{indent}{marker_str}{content}"), old_c, new_c)
        } else {
            let indent_b = line.bytes().take_while(|&b| b == b' ' || b == b'\t').count();
            let indent = &line[..indent_b];
            let content = &line[indent_b..];
            let old_c = indent.chars().count();
            let new_c = old_c + marker_str.chars().count();
            (format!("{indent}{marker_str}{content}"), old_c, new_c)
        }
    })
}

/// 切换无序列表（`- `），如已是其他列表类型则替换前缀。
pub fn toggle_bullet_list(text: &str, sel_chars: Range<usize>) -> Option<TextPatch> {
    toggle_list_kind(text, sel_chars, TargetList::Bullet)
}

/// 切换有序列表（`1. `、`2. `…），如已是其他列表类型则替换前缀。
pub fn toggle_ordered_list(text: &str, sel_chars: Range<usize>) -> Option<TextPatch> {
    toggle_list_kind(text, sel_chars, TargetList::Ordered)
}

/// 切换任务列表（`- [ ] `），如已是其他列表类型则替换前缀。
pub fn toggle_task_list(text: &str, sel_chars: Range<usize>) -> Option<TextPatch> {
    toggle_list_kind(text, sel_chars, TargetList::Task)
}

fn reduce_one_indent(indent: &str) -> &str {
    if let Some(s) = indent.strip_suffix('\t') {
        s
    } else if let Some(s) = indent.strip_suffix("  ") {
        s
    } else {
        indent.strip_suffix(' ').unwrap_or_default()
    }
}

/// 列表/引用智能回车：自动续写前缀（有序编号加 1，任务项续为 `- [ ] `），空项先退一级缩进，无缩进则退出列表。
pub fn list_enter_patch(text: &str, sel_chars: Range<usize>) -> Option<TextPatch> {
    let sel = clamped_sel(text, sel_chars);
    if sel.start != sel.end {
        return None;
    }
    let b_pos = char_to_byte(text, sel.start);
    if is_in_fenced_code(text, b_pos) {
        return None;
    }

    let line_start = text[..b_pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line_end = text[b_pos..].find('\n').map(|i| b_pos + i).unwrap_or(text.len());
    let line = &text[line_start..line_end];
    let cursor_in_line = b_pos - line_start;

    if let Some(lp) = parse_list_prefix(line) {
        if cursor_in_line < lp.prefix_end_bytes {
            return None;
        }
        let indent = &line[..lp.indent_bytes];
        let content = &line[lp.prefix_end_bytes..];
        let raw_marker = &line[lp.indent_bytes..lp.prefix_end_bytes];

        if content.trim().is_empty() {
            if !indent.is_empty() {
                let reduced_indent = reduce_one_indent(indent);
                let marker_norm = match lp.kind {
                    ListKind::Task { bullet, .. } => format!("{bullet} [ ] "),
                    _ => raw_marker.to_string(),
                };
                let replacement = format!("{reduced_indent}{marker_norm}");
                let new_c = byte_to_char(text, line_start) + replacement.chars().count();
                return Some(TextPatch {
                    replace_bytes: line_start..line_end,
                    insert: replacement,
                    new_sel_chars: new_c..new_c,
                });
            }
            let new_c = byte_to_char(text, line_start);
            return Some(TextPatch {
                replace_bytes: line_start..line_end,
                insert: String::new(),
                new_sel_chars: new_c..new_c,
            });
        }

        let next_marker = match lp.kind {
            ListKind::Bullet(ch) => format!("{ch} "),
            ListKind::Task { bullet, .. } => format!("{bullet} [ ] "),
            ListKind::Ordered { num, delim } => {
                let next_num = num.saturating_add(1);
                format!("{next_num}{delim} ")
            }
        };
        let insert = format!("\n{indent}{next_marker}");
        let new_c = sel.start + insert.chars().count();
        return Some(TextPatch {
            replace_bytes: b_pos..b_pos,
            insert,
            new_sel_chars: new_c..new_c,
        });
    }

    if let Some((indent_b, pref_end_b)) = parse_blockquote_prefix(line) {
        if cursor_in_line < pref_end_b {
            return None;
        }
        let indent = &line[..indent_b];
        let content = &line[pref_end_b..];
        if content.trim().is_empty() {
            if !indent.is_empty() {
                let reduced = reduce_one_indent(indent);
                let replacement = format!("{reduced}> ");
                let new_c = byte_to_char(text, line_start) + replacement.chars().count();
                return Some(TextPatch {
                    replace_bytes: line_start..line_end,
                    insert: replacement,
                    new_sel_chars: new_c..new_c,
                });
            }
            let new_c = byte_to_char(text, line_start);
            return Some(TextPatch {
                replace_bytes: line_start..line_end,
                insert: String::new(),
                new_sel_chars: new_c..new_c,
            });
        }
        let insert = format!("\n{indent}> ");
        let new_c = sel.start + insert.chars().count();
        return Some(TextPatch {
            replace_bytes: b_pos..b_pos,
            insert,
            new_sel_chars: new_c..new_c,
        });
    }

    None
}

/// 列表行或跨多行选区的 `Tab` / `Shift+Tab` 缩进与反缩进（缩进单位为 2 个空格；反缩进最多去掉 2 个前导空格或 1 个 `\t`）。
pub fn list_tab_patch(text: &str, sel_chars: Range<usize>, shift: bool) -> Option<TextPatch> {
    let sel = clamped_sel(text, sel_chars);
    let (b0, _, block_start, block_end) = line_bounds_for_sel(text, sel.clone());
    if is_in_fenced_code(text, b0) {
        return None;
    }

    let block = &text[block_start..block_end];
    let multi_line = block.contains('\n');
    if !multi_line && parse_list_prefix(block).is_none() {
        return None;
    }

    transform_lines(text, sel, |_, line, total| {
        if shift {
            if let Some(rest) = line.strip_prefix('\t') {
                return (rest.to_string(), 1, 0);
            }
            if let Some(rest) = line.strip_prefix("  ") {
                return (rest.to_string(), 2, 0);
            }
            if let Some(rest) = line.strip_prefix(' ') {
                return (rest.to_string(), 1, 0);
            }
            (line.to_string(), 0, 0)
        } else {
            if total > 1 && line.is_empty() {
                return (String::new(), 0, 0);
            }
            (format!("  {line}"), 0, 2)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_caret(marked: &str) -> (String, Range<usize>) {
        let first = marked.find('|').expect("marker '|' missing");
        let rest = &marked[first + 1..];
        if let Some(second_rel) = rest.find('|') {
            let mut clean = String::with_capacity(marked.len() - 2);
            clean.push_str(&marked[..first]);
            clean.push_str(&rest[..second_rel]);
            clean.push_str(&rest[second_rel + 1..]);
            let c0 = marked[..first].chars().count();
            let c1 = c0 + rest[..second_rel].chars().count();
            (clean, c0..c1)
        } else {
            let mut clean = String::with_capacity(marked.len() - 1);
            clean.push_str(&marked[..first]);
            clean.push_str(rest);
            let c = marked[..first].chars().count();
            (clean, c..c)
        }
    }

    fn apply_marked(patch: TextPatch, orig: &str) -> String {
        let mut s = orig.to_string();
        patch.apply(&mut s);
        let b0 = char_to_byte(&s, patch.new_sel_chars.start);
        let b1 = char_to_byte(&s, patch.new_sel_chars.end);
        if b0 == b1 {
            format!("{}|{}", &s[..b0], &s[b0..])
        } else {
            format!("{}|{}|{}", &s[..b0], &s[b0..b1], &s[b1..])
        }
    }

    #[test]
    fn toggle_wrap_table_driven() {
        let cases = [
            // (marker, input_with_carets, expected_with_carets)
            ("**", "hello |world|", "hello **|world|**"),
            ("**", "hello **|world|**", "hello |world|"),
            ("**", "hello |**world**|", "hello |world|"),
            ("**", "hello |", "hello **|**"),
            ("**", "hello **|**", "hello |"),
            ("**", "这是 **重要|结论** 内容", "这是 重要|结论 内容"),
            ("**", "**a** | **b**", "**a** **|** **b**"),
            ("*", "hello |world|", "hello *|world|*"),
            ("*", "hello *|world|*", "hello |world|"),
            ("*", "hello **|world|**", "hello ***|world|***"),
            ("*", "hello ***|world|***", "hello **|world|**"),
            ("*", "hello |**world**|", "hello *|**world**|*"),
            ("*", "这是 *斜|体* 🚀", "这是 斜|体 🚀"),
            ("~~", "原价 |199| 元", "原价 ~~|199|~~ 元"),
            ("~~", "原价 ~~|199|~~ 元", "原价 |199| 元"),
            ("==", "重点 |核对| 内容", "重点 ==|核对|== 内容"),
            ("==", "重点 ==核|对== 内容", "重点 核|对 内容"),
            ("`", "运行 |cargo test|", "运行 `|cargo test|`"),
            ("`", "运行 `ca|rgo`", "运行 ca|rgo"),
        ];

        for (marker, input, expected) in cases {
            let (raw, sel) = with_caret(input);
            let patch = toggle_wrap(&raw, sel, marker).unwrap_or_else(|| panic!("expected patch for {input}"));
            assert_eq!(apply_marked(patch, &raw), expected, "marker={marker}, input={input}");
        }
    }

    #[test]
    fn formatting_disabled_inside_fenced_code() {
        let code = "```rust\nlet x = 1;\n```";
        let pos = code.find("let").unwrap();
        let c = byte_to_char(code, pos);
        assert!(toggle_wrap(code, c..(c + 3), "**").is_none());
        assert!(toggle_heading(code, c..c, 1).is_none());
        assert!(toggle_blockquote(code, c..c).is_none());
        assert!(toggle_bullet_list(code, c..c).is_none());
        assert!(toggle_ordered_list(code, c..c).is_none());
        assert!(toggle_task_list(code, c..c).is_none());
        assert!(insert_link_patch(code, c..c, Some("https://a.com")).is_none());
        assert!(insert_image_patch(code, c..c, None).is_none());
        assert!(insert_table_patch(code, c..c, 3, 3).is_none());
        assert!(list_enter_patch("```md\n- item", 12..12).is_none());
        assert!(list_tab_patch("```md\n- item", 12..12, false).is_none());
    }

    #[test]
    fn headings_and_blockquote_table_driven() {
        let heading_cases = [
            (1, "标题文本|", "# 标题文本|"),
            (2, "# 标题文本|", "## 标题文本|"),
            (2, "## 标题文本|", "标题文本|"),
            (3, "|第一行\n第二行|", "|### 第一行\n### 第二行|"),
            (1, "|# 甲\n# 乙|", "|甲\n乙|"),
        ];
        for (level, input, expected) in heading_cases {
            let (raw, sel) = with_caret(input);
            let patch = toggle_heading(&raw, sel, level).unwrap();
            assert_eq!(apply_marked(patch, &raw), expected, "level={level}, input={input}");
        }

        // 升降级
        let (r1, s1) = with_caret("## 标题|");
        assert_eq!(apply_marked(promote_heading(&r1, s1).unwrap(), &r1), "# 标题|");
        let (r2, s2) = with_caret("普通|");
        assert_eq!(apply_marked(promote_heading(&r2, s2).unwrap(), &r2), "# 普通|");
        assert!(promote_heading("# 已是最高", 2..2).is_none());

        let (r3, s3) = with_caret("# 标题|");
        assert_eq!(apply_marked(demote_heading(&r3, s3).unwrap(), &r3), "## 标题|");
        let (r4, s4) = with_caret("###### 六级|");
        assert_eq!(apply_marked(demote_heading(&r4, s4).unwrap(), &r4), "六级|");
        assert!(demote_heading("普通正文", 1..1).is_none());

        // 引用切换
        let (q1, sq1) = with_caret("|一段\n二段|");
        assert_eq!(
            apply_marked(toggle_blockquote(&q1, sq1).unwrap(), &q1),
            "|> 一段\n> 二段|"
        );
        let (q2, sq2) = with_caret("|> 一段\n> 二段|");
        assert_eq!(apply_marked(toggle_blockquote(&q2, sq2).unwrap(), &q2), "|一段\n二段|");
    }

    #[test]
    fn lists_toggle_and_switch_table_driven() {
        enum Kind {
            Bullet,
            Ordered,
            Task,
        }
        let cases = [
            (Kind::Bullet, "|苹果\n香蕉|", "|- 苹果\n- 香蕉|"),
            (Kind::Bullet, "|- 苹果\n- 香蕉|", "|苹果\n香蕉|"),
            (Kind::Ordered, "|- 苹果\n- 香蕉|", "|1. 苹果\n2. 香蕉|"),
            (Kind::Task, "|1. 苹果\n2. 香蕉|", "|- [ ] 苹果\n- [ ] 香蕉|"),
            (Kind::Bullet, "|- [x] 完成\n- [ ] 待办|", "|- 完成\n- 待办|"),
            (Kind::Task, "  - [ ] |缩进项", "  |缩进项"),
        ];
        for (kind, input, expected) in cases {
            let (raw, sel) = with_caret(input);
            let patch = match kind {
                Kind::Bullet => toggle_bullet_list(&raw, sel),
                Kind::Ordered => toggle_ordered_list(&raw, sel),
                Kind::Task => toggle_task_list(&raw, sel),
            }
            .unwrap();
            assert_eq!(apply_marked(patch, &raw), expected, "input={input}");
        }
    }

    #[test]
    fn list_smart_enter_and_tab_table_driven() {
        let enter_cases = [
            ("- 第一项|", "- 第一项\n- |"),
            ("  * 子项|", "  * 子项\n  * |"),
            ("+ 加号项|", "+ 加号项\n+ |"),
            ("1. 第一步|", "1. 第一步\n2. |"),
            ("9) 第九|", "9) 第九\n10) |"),
            ("- [x] 已完成|", "- [x] 已完成\n- [ ] |"),
            ("  - [ ] 待办|", "  - [ ] 待办\n  - [ ] |"),
            ("> 引用内容|", "> 引用内容\n> |"),
            // 空项退缩进或退出
            ("    - |", "  - |"),
            ("  - |", "- |"),
            ("- |", "|"),
            ("1. |", "|"),
            ("- [ ] |", "|"),
            ("> |", "|"),
            ("  > |", "> |"),
            // 中文与 emoji 拆分行
            ("- 你好🚀|世界", "- 你好🚀\n- |世界"),
        ];
        for (input, expected) in enter_cases {
            let (raw, sel) = with_caret(input);
            let patch = list_enter_patch(&raw, sel).unwrap_or_else(|| panic!("expected enter patch for {input}"));
            assert_eq!(apply_marked(patch, &raw), expected, "input={input}");
        }

        // 光标在前缀之前按 Enter 不拦截
        assert!(list_enter_patch("- item", 0..0).is_none());

        // Tab / Shift+Tab
        let tab_cases = [
            (false, "- 甲|乙", "  - 甲|乙"),
            (false, "  - [ ] 任务|", "    - [ ] 任务|"),
            (true, "  - 甲|乙", "- 甲|乙"),
            (true, "\t- 甲|乙", "- 甲|乙"),
            (false, "|第一行\n第二行|", "|  第一行\n  第二行|"),
            (true, "|  第一行\n  第二行|", "|第一行\n第二行|"),
        ];
        for (shift, input, expected) in tab_cases {
            let (raw, sel) = with_caret(input);
            let patch = list_tab_patch(&raw, sel, shift).unwrap_or_else(|| panic!("expected tab patch for {input}"));
            assert_eq!(apply_marked(patch, &raw), expected, "shift={shift}, input={input}");
        }

        // 普通单行不拦截 Tab，未缩进不拦截 Shift+Tab
        assert!(list_tab_patch("普通文本", 2..2, false).is_none());
        assert!(list_tab_patch("- 顶层", 3..3, true).is_none());
    }

    #[test]
    fn link_image_and_table_patches() {
        let cases = [
            (false, "点|这里|看", None, "点[这里](|)看"),
            (
                false,
                "点|这里|看",
                Some("https://example.com"),
                "点[这里](https://example.com)|看",
            ),
            (false, "访问 |", Some("mailto:hi@a.com"), "访问 [|](mailto:hi@a.com)"),
            (false, "访问 |", Some("不是网址"), "访问 [|]()"),
            (true, "|图标|", None, "![图标](|)"),
            (
                true,
                "|图标|",
                Some("https://a.com/x.png"),
                "![图标](https://a.com/x.png)|",
            ),
            (
                true,
                "插图|",
                Some("https://a.com/x.png"),
                "插图![|](https://a.com/x.png)",
            ),
        ];
        for (is_img, input, clip, expected) in cases {
            let (raw, sel) = with_caret(input);
            let patch = if is_img {
                insert_image_patch(&raw, sel, clip)
            } else {
                insert_link_patch(&raw, sel, clip)
            }
            .unwrap();
            assert_eq!(apply_marked(patch, &raw), expected);
        }

        let (raw, sel) = with_caret("正文|");
        let patch = insert_table_patch(&raw, sel, 3, 3).unwrap();
        assert_eq!(
            apply_marked(patch, &raw),
            "正文\n| |列 1| | 列 2 | 列 3 |\n|---|---|---|\n|  |  |  |\n|  |  |  |"
        );
    }

    #[test]
    fn formatting_and_selection_skip_fenced_blocks_and_crossings() {
        // 1. 跨入或跨越围栏代码块的选区不应触发行内包裹 / 链接插入
        let doc = "前文\n```rust\nlet x = 1;\n```\n后文";
        let total = doc.chars().count();
        assert!(toggle_wrap(doc, 0..total, "**").is_none());
        assert!(insert_link_patch(doc, 0..total, None).is_none());
        let into_code = byte_to_char(doc, doc.find("let").unwrap());
        assert!(toggle_wrap(doc, 0..into_code, "**").is_none());

        // 2. 多行选区跨越围栏代码块时，仅格式化外部段落，围栏内 `# 注释` / `> 引用` 不污染判断也不被改动
        let mixed = "第一段\n```bash\n# 代码注释\n```\n第二段";
        let end_c = mixed.chars().count();
        let h1 = toggle_heading(mixed, 0..end_c, 1).unwrap();
        let mut s = mixed.to_string();
        h1.apply(&mut s);
        assert_eq!(s, "# 第一段\n```bash\n# 代码注释\n```\n# 第二段");

        // 再次调用应整体取消外层 H1，仍不触碰围栏内 `# 代码注释`
        let end_c2 = s.chars().count();
        let un_h1 = toggle_heading(&s, 0..end_c2, 1).unwrap();
        un_h1.apply(&mut s);
        assert_eq!(s, mixed);

        // 引用切换同理忽略代码块内的 `> quoted`
        let bq = toggle_blockquote(mixed, 0..end_c).unwrap();
        let mut s_bq = mixed.to_string();
        bq.apply(&mut s_bq);
        assert_eq!(s_bq, "> 第一段\n```bash\n# 代码注释\n```\n> 第二段");
    }
}
