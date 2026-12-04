//! 侧边栏工作区全文搜索：后台流式遍历、原子取消、250ms 防抖、正则/全词/大小写与内存脏文档优先。

use crate::encoding;
use crate::find::{self, QuerySpec};
use crate::markdown::bold_family;
use crate::sidebar::files::{natural_cmp, path_starts_with_ci, paths_eq};
use crate::theme;
use crate::winutil;
use eframe::egui::{self, Color32, CursorIcon, FontFamily, FontId, Key, Stroke, TextFormat, text::LayoutJob};
use std::collections::HashSet;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

pub const MAX_SEARCH_FILE_BYTES: u64 = 5 * 1024 * 1024;
pub const MAX_TOTAL_MATCHES: usize = 2000;
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(250);
const SNIPPET_MAX_CHARS: usize = 80;

#[derive(Clone, Debug)]
pub struct DirtyDocSnapshot {
    pub path: PathBuf,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineSnippet {
    pub text: String,
    pub match_range: Range<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    pub line_no: usize,
    pub byte_range: Range<usize>,
    pub snippet: LineSnippet,
}

#[derive(Clone, Debug)]
pub struct FileSearchGroup {
    pub path: PathBuf,
    pub rel_path: String,
    pub matches: Vec<SearchMatch>,
    pub from_memory: bool,
}

pub enum SearchAction {
    OpenMatch { path: PathBuf, byte_range: Range<usize> },
    OpenFolder,
}

enum SearchEvent {
    FileMatches {
        search_id: u64,
        group: FileSearchGroup,
    },
    Finished {
        search_id: u64,
        files_searched: usize,
        truncated: bool,
    },
}

pub fn is_searchable_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "md" | "markdown" | "txt"))
}

pub fn should_skip_dir(name: &str) -> bool {
    name.starts_with('.') || name.eq_ignore_ascii_case("node_modules") || name.eq_ignore_ascii_case("target")
}

/// 从单行文本构造带匹配高亮字节范围的摘要片段；过长时围绕匹配居中截断并添加 `…`。
pub fn build_line_snippet(line: &str, match_start: usize, match_end: usize, max_chars: usize) -> LineSnippet {
    let max_chars = max_chars.max(8);
    let safe_start = clamp_char_boundary(line, match_start);
    let safe_end = clamp_char_boundary(line, match_end.max(safe_start));

    let leading_ws = line.len() - line.trim_start().len();
    let (trimmed, m_start, m_end) = if safe_start >= leading_ws {
        (&line[leading_ws..], safe_start - leading_ws, safe_end - leading_ws)
    } else {
        (line, safe_start, safe_end)
    };

    let char_offsets: Vec<(usize, char)> = trimmed.char_indices().collect();
    let total_chars = char_offsets.len();
    if total_chars <= max_chars {
        return LineSnippet {
            text: trimmed.to_string(),
            match_range: m_start..m_end,
        };
    }

    let m_c0 = byte_to_char_idx(&char_offsets, trimmed.len(), m_start);
    let m_c1 = byte_to_char_idx(&char_offsets, trimmed.len(), m_end);
    let context_before = (max_chars / 3).min(24);
    let ideal_c0 = m_c0.saturating_sub(context_before);

    let (win_c0, win_c1) = if m_c1.saturating_sub(ideal_c0) > max_chars {
        (m_c0, (m_c0 + max_chars).min(total_chars))
    } else {
        let end_c = (ideal_c0 + max_chars).min(total_chars);
        let start_c = if end_c == total_chars {
            total_chars.saturating_sub(max_chars).min(ideal_c0)
        } else {
            ideal_c0
        };
        (start_c, end_c)
    };

    let b0 = char_idx_to_byte(&char_offsets, trimmed.len(), win_c0);
    let b1 = char_idx_to_byte(&char_offsets, trimmed.len(), win_c1);

    let mut out = String::new();
    if win_c0 > 0 {
        out.push('…');
    }
    let slice_offset = out.len();
    out.push_str(&trimmed[b0..b1]);
    if win_c1 < total_chars {
        out.push('…');
    }

    let hl_start = slice_offset + m_start.clamp(b0, b1) - b0;
    let hl_end = slice_offset + m_end.clamp(b0, b1) - b0;
    LineSnippet {
        text: out,
        match_range: hl_start..hl_end,
    }
}

fn clamp_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn byte_to_char_idx(offsets: &[(usize, char)], len: usize, byte_off: usize) -> usize {
    if byte_off >= len {
        return offsets.len();
    }
    offsets.partition_point(|&(b, _)| b < byte_off)
}

fn char_idx_to_byte(offsets: &[(usize, char)], len: usize, char_idx: usize) -> usize {
    offsets.get(char_idx).map_or(len, |&(b, _)| b)
}

/// 对文本执行全文匹配，返回 1-based 行号、精确字节范围以及截断片段；支持上限截断与原子取消。
pub fn search_text(
    text: &str,
    spec: &QuerySpec,
    max_matches: usize,
    cancel: Option<&AtomicBool>,
) -> Result<(Vec<SearchMatch>, bool), String> {
    if spec.query.is_empty() || max_matches == 0 {
        return Ok((Vec::new(), false));
    }
    let re = find::build_regex(spec)?;

    let mut line_starts = vec![0usize];
    for (idx, b) in text.as_bytes().iter().enumerate() {
        if *b == b'\n' {
            line_starts.push(idx + 1);
        }
    }

    let mut matches = Vec::new();
    let mut truncated = false;
    let mut line_idx = 0usize;

    for (iter_n, m) in re.find_iter(text).enumerate() {
        if iter_n % 64 == 0 && cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            break;
        }
        if m.is_empty() {
            continue;
        }
        if spec.whole_word && !find::whole_word_ok(text, m.start(), m.end()) {
            continue;
        }
        while line_starts.get(line_idx + 1).is_some_and(|&next| next <= m.start()) {
            line_idx += 1;
        }

        let line_start = line_starts[line_idx];
        let line_end_raw = line_starts
            .get(line_idx + 1)
            .map_or(text.len(), |&next| next.saturating_sub(1));
        let line_end = if line_end_raw > line_start && text.as_bytes()[line_end_raw - 1] == b'\r' {
            line_end_raw - 1
        } else {
            line_end_raw
        };
        let line_slice = &text[line_start..line_end];

        let rel_start = (m.start() - line_start).min(line_slice.len());
        let rel_end = (m.end() - line_start).min(line_slice.len()).max(rel_start);
        let snippet = build_line_snippet(line_slice, rel_start, rel_end, SNIPPET_MAX_CHARS);

        matches.push(SearchMatch {
            line_no: line_idx + 1,
            byte_range: m.start()..m.end(),
            snippet,
        });

        if matches.len() >= max_matches {
            truncated = true;
            break;
        }
    }

    Ok((matches, truncated))
}

fn format_rel_path(path: &Path, root: &Path) -> String {
    super::files::strip_path_prefix_ci(path, root)
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|| path.display().to_string())
}

fn collect_searchable_files(dir: &Path, out: &mut Vec<PathBuf>, cancel: &AtomicBool) {
    if cancel.load(Ordering::Relaxed) {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        let path = entry.path();
        let name = entry.file_name();
        let name_s = name.to_string_lossy();
        if ft.is_dir() {
            if !should_skip_dir(&name_s) {
                dirs.push(path);
            }
        } else if ft.is_file() && is_searchable_file(&path) {
            files.push(path);
        }
    }
    dirs.sort_by(|a, b| natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
    files.sort_by(|a, b| natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
    out.extend(files);
    for sub in dirs {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        collect_searchable_files(&sub, out, cancel);
    }
}

#[derive(Default)]
pub struct SearchState {
    pub root: Option<PathBuf>,
    pub query: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub use_regex: bool,
    pub focus_query: bool,
    ime_composing: bool,
    last_input_at: Option<Instant>,
    pending_search: bool,
    search_id: u64,
    cancel: Option<Arc<AtomicBool>>,
    rx: Option<mpsc::Receiver<SearchEvent>>,
    searching: bool,
    groups: Vec<FileSearchGroup>,
    collapsed_files: HashSet<PathBuf>,
    total_matches: usize,
    files_searched: usize,
    truncated: bool,
    error: Option<String>,
}

impl Drop for SearchState {
    fn drop(&mut self) {
        self.cancel_running();
    }
}

impl SearchState {
    pub fn set_root(&mut self, root: Option<&Path>) {
        let clean = root.map(winutil::clean_path);
        if self.root == clean {
            return;
        }
        self.root = clean;
        self.cancel_running();
        self.clear_results();
        if !self.query.is_empty() && self.root.is_some() {
            self.pending_search = true;
            self.last_input_at = Some(Instant::now() - SEARCH_DEBOUNCE);
        }
    }

    fn spec(&self) -> QuerySpec {
        QuerySpec {
            query: self.query.clone(),
            case_sensitive: self.case_sensitive,
            whole_word: self.whole_word,
            use_regex: self.use_regex,
        }
    }

    fn cancel_running(&mut self) {
        if let Some(c) = self.cancel.take() {
            c.store(true, Ordering::Relaxed);
        }
        self.rx = None;
        self.searching = false;
    }

    fn clear_results(&mut self) {
        self.groups.clear();
        self.collapsed_files.clear();
        self.total_matches = 0;
        self.files_searched = 0;
        self.truncated = false;
        self.error = None;
    }

    fn start_search(&mut self, ctx: &egui::Context, dirty_docs: &[DirtyDocSnapshot]) {
        self.cancel_running();
        self.clear_results();
        self.pending_search = false;

        let Some(root) = self.root.clone() else {
            return;
        };
        if self.query.is_empty() {
            return;
        }
        let spec = self.spec();
        if let Err(err) = find::build_regex(&spec) {
            self.error = Some(err);
            return;
        }

        self.search_id += 1;
        let search_id = self.search_id;
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Some(Arc::clone(&cancel));
        self.searching = true;

        let dirty_snapshots: Vec<DirtyDocSnapshot> = dirty_docs
            .iter()
            .filter(|d| path_starts_with_ci(&d.path, &root) && is_searchable_file(&d.path))
            .cloned()
            .collect();

        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let ctx2 = ctx.clone();

        std::thread::spawn(move || {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut total_matches = 0usize;
                let mut files_searched = 0usize;
                let mut truncated = false;

                // 1. 优先搜索内存中已打开且未保存修改的文档快照，避免读磁盘旧内容或重复命中
                for snap in &dirty_snapshots {
                    if cancel.load(Ordering::Relaxed) || total_matches >= MAX_TOTAL_MATCHES {
                        break;
                    }
                    let remaining = MAX_TOTAL_MATCHES - total_matches;
                    files_searched += 1;
                    if let Ok((matches, hit_cap)) = search_text(&snap.text, &spec, remaining, Some(&cancel)) {
                        if !matches.is_empty() {
                            total_matches += matches.len();
                            let group = FileSearchGroup {
                                path: snap.path.clone(),
                                rel_path: format_rel_path(&snap.path, &root),
                                matches,
                                from_memory: true,
                            };
                            if tx.send(SearchEvent::FileMatches { search_id, group }).is_err() {
                                return;
                            }
                            ctx2.request_repaint();
                        }
                        if hit_cap || total_matches >= MAX_TOTAL_MATCHES {
                            truncated = true;
                            break;
                        }
                    }
                }

                // 2. 遍历磁盘工作区文件（跳过已搜索的脏文档、隐藏目录、node_modules、target 及 >5MB 大文件）
                if !cancel.load(Ordering::Relaxed) && !truncated {
                    let mut disk_files = Vec::new();
                    collect_searchable_files(&root, &mut disk_files, &cancel);

                    for raw_path in disk_files {
                        if cancel.load(Ordering::Relaxed) || total_matches >= MAX_TOTAL_MATCHES {
                            break;
                        }
                        let clean = winutil::clean_path(&raw_path);
                        if dirty_snapshots.iter().any(|d| paths_eq(&d.path, &clean)) {
                            continue;
                        }
                        let Ok(meta) = std::fs::metadata(&clean) else {
                            continue;
                        };
                        if !meta.is_file() || meta.len() > MAX_SEARCH_FILE_BYTES {
                            continue;
                        }
                        let Ok(bytes) = std::fs::read(&clean) else {
                            continue;
                        };
                        let Ok(decoded) = encoding::decode_text_bytes(&bytes) else {
                            continue;
                        };
                        files_searched += 1;
                        let remaining = MAX_TOTAL_MATCHES - total_matches;
                        if let Ok((matches, hit_cap)) = search_text(&decoded.text, &spec, remaining, Some(&cancel)) {
                            if !matches.is_empty() {
                                total_matches += matches.len();
                                let group = FileSearchGroup {
                                    path: clean.clone(),
                                    rel_path: format_rel_path(&clean, &root),
                                    matches,
                                    from_memory: false,
                                };
                                if tx.send(SearchEvent::FileMatches { search_id, group }).is_err() {
                                    return;
                                }
                                ctx2.request_repaint();
                            }
                            if hit_cap || total_matches >= MAX_TOTAL_MATCHES {
                                truncated = true;
                                break;
                            }
                        }
                    }
                }

                if !cancel.load(Ordering::Relaxed) {
                    let _ = tx.send(SearchEvent::Finished {
                        search_id,
                        files_searched,
                        truncated,
                    });
                    ctx2.request_repaint();
                }
            }));
        });
    }

    pub fn poll(&mut self) {
        let Some(rx) = &self.rx else { return };
        let mut finished = false;
        let mut disconnected = false;
        loop {
            match rx.try_recv() {
                Ok(SearchEvent::FileMatches { search_id, group }) => {
                    if search_id == self.search_id {
                        self.total_matches += group.matches.len();
                        self.groups.push(group);
                    }
                }
                Ok(SearchEvent::Finished {
                    search_id,
                    files_searched,
                    truncated,
                }) => {
                    if search_id == self.search_id {
                        self.files_searched = files_searched;
                        self.truncated = truncated;
                        finished = true;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
        if finished || disconnected {
            self.searching = false;
            self.rx = None;
            self.cancel = None;
        }
    }

    fn update_ime_state(&mut self, ctx: &egui::Context) {
        let mut composing = self.ime_composing;
        ctx.input(|i| {
            for ev in &i.events {
                match ev {
                    egui::Event::Ime(egui::ImeEvent::Preedit { text, .. }) => {
                        composing = !text.is_empty();
                    }
                    egui::Event::Ime(egui::ImeEvent::Commit(_)) => {
                        composing = false;
                    }
                    _ => {}
                }
            }
        });
        self.ime_composing = composing;
    }

    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        dirty_docs: impl FnOnce() -> Vec<DirtyDocSnapshot>,
    ) -> Option<SearchAction> {
        self.poll();
        self.update_ime_state(ctx);

        if self.root.is_none() {
            let mut act = None;
            ui.vertical_centered(|ui| {
                ui.add_space(24.0);
                ui.weak("尚未打开文件夹");
                ui.add_space(8.0);
                if ui.button("打开文件夹…").clicked() {
                    act = Some(SearchAction::OpenFolder);
                }
            });
            return act;
        }

        let spec = theme::current(ctx);
        let sc = &spec.sidebar;

        let mut query_edit = egui::TextEdit::singleline(&mut self.query)
            .desired_width(ui.available_width())
            .hint_text("在工作区中搜索…");
        if self.error.is_some() {
            query_edit = query_edit.text_color(spec.semantic.error);
        }
        let q_stroke = if self.error.is_some() {
            Stroke::new(1.2, spec.semantic.error)
        } else {
            Stroke::NONE
        };
        let q_resp = egui::Frame::new()
            .stroke(q_stroke)
            .corner_radius(3)
            .show(ui, |ui| ui.add(query_edit))
            .inner;

        if self.focus_query {
            q_resp.request_focus();
            self.focus_query = false;
        }

        let mut trigger_now = false;
        if q_resp.changed() {
            self.cancel_running();
            self.error = None;
            if self.query.is_empty() {
                self.pending_search = false;
                self.last_input_at = None;
                self.clear_results();
            } else {
                self.last_input_at = Some(Instant::now());
                self.pending_search = true;
            }
        }

        if q_resp.has_focus() && !self.ime_composing && ui.input(|i| i.key_pressed(Key::Enter)) {
            trigger_now = true;
        }

        ui.add_space(4.0);
        let mut option_changed = false;
        ui.horizontal(|ui| {
            if ui
                .selectable_label(self.case_sensitive, "Aa")
                .on_hover_text("区分大小写")
                .clicked()
            {
                self.case_sensitive = !self.case_sensitive;
                option_changed = true;
            }
            if ui
                .selectable_label(self.whole_word, "W")
                .on_hover_text("全词匹配")
                .clicked()
            {
                self.whole_word = !self.whole_word;
                option_changed = true;
            }
            if ui
                .selectable_label(self.use_regex, ".*")
                .on_hover_text("正则表达式")
                .clicked()
            {
                self.use_regex = !self.use_regex;
                option_changed = true;
            }
            if !self.query.is_empty() {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("×").on_hover_text("清空搜索").clicked() {
                        self.query.clear();
                        self.pending_search = false;
                        self.last_input_at = None;
                        self.cancel_running();
                        self.clear_results();
                    }
                });
            }
        });

        if option_changed && !self.query.is_empty() {
            trigger_now = true;
        }

        if trigger_now {
            let dirty = dirty_docs();
            self.start_search(ctx, &dirty);
        } else if self.pending_search
            && let Some(t) = self.last_input_at
        {
            let elapsed = t.elapsed();
            if elapsed >= SEARCH_DEBOUNCE {
                let dirty = dirty_docs();
                self.start_search(ctx, &dirty);
            } else {
                ctx.request_repaint_after(SEARCH_DEBOUNCE - elapsed);
            }
        }

        if let Some(err) = &self.error {
            ui.add_space(2.0);
            ui.add(
                egui::Label::new(
                    egui::RichText::new(format!("正则错误：{err}"))
                        .small()
                        .color(spec.semantic.error),
                )
                .wrap(),
            );
        } else if self.searching {
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    egui::RichText::new(format!(
                        "正在搜索… {} 条（{} 文件）",
                        self.total_matches,
                        self.groups.len()
                    ))
                    .small()
                    .color(sc.muted_fg),
                );
            });
        } else if !self.query.is_empty() && !self.pending_search {
            ui.add_space(2.0);
            if self.total_matches == 0 {
                ui.label(
                    egui::RichText::new(format!("无匹配结果（已搜索 {} 个文件）", self.files_searched))
                        .small()
                        .color(sc.muted_fg),
                );
            } else {
                ui.label(
                    egui::RichText::new(format!(
                        "{} 个文件中共 {} 条匹配",
                        self.groups.len(),
                        self.total_matches
                    ))
                    .small()
                    .color(sc.muted_fg),
                );
            }
        }

        if self.truncated {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(format!(
                        "⚠ 已达显示上限（{MAX_TOTAL_MATCHES} 条），仅展示前 {MAX_TOTAL_MATCHES} 条结果"
                    ))
                    .small()
                    .color(spec.semantic.warn),
                )
                .wrap(),
            );
        }

        ui.separator();

        let mut action: Option<SearchAction> = None;
        egui::ScrollArea::vertical()
            .id_salt("sidebar_search_scroll")
            .auto_shrink(false)
            .show(ui, |ui| {
                if self.query.is_empty() && self.groups.is_empty() {
                    ui.weak("输入关键字搜索工作区内的 Markdown / 文本文件");
                    return;
                }
                for group in &self.groups {
                    let is_collapsed = self.collapsed_files.contains(&group.path);
                    let arrow = if is_collapsed { "▸" } else { "▾" };
                    let file_name = group
                        .path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| group.rel_path.clone());

                    let hdr_resp = ui
                        .horizontal(|ui| {
                            let (rect, resp) =
                                ui.allocate_exact_size(egui::vec2(ui.available_width(), 22.0), egui::Sense::click());
                            if resp.hovered() {
                                ui.painter().rect_filled(rect, 4.0, sc.hover_bg);
                                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                            }
                            let count_text = format!("{}", group.matches.len());
                            let count_galley = ui.fonts_mut(|f| {
                                f.layout_no_wrap(count_text.clone(), FontId::proportional(11.0), sc.muted_fg)
                            });
                            let count_x = rect.right() - 6.0 - count_galley.size().x;
                            ui.painter().galley(
                                egui::pos2(count_x, rect.center().y - count_galley.size().y * 0.5),
                                count_galley,
                                sc.muted_fg,
                            );

                            let title_text = if group.from_memory {
                                format!("{arrow} {file_name} *")
                            } else {
                                format!("{arrow} {file_name}")
                            };
                            let title_clip = egui::Rect::from_min_max(
                                rect.min,
                                egui::pos2((count_x - 4.0).max(rect.left()), rect.max.y),
                            );
                            let title_galley = ui.fonts_mut(|f| {
                                f.layout_no_wrap(title_text, FontId::new(12.5, bold_family()), sc.strong_fg)
                            });
                            ui.painter().with_clip_rect(title_clip).galley(
                                egui::pos2(rect.left() + 4.0, rect.center().y - title_galley.size().y * 0.5),
                                title_galley,
                                sc.strong_fg,
                            );
                            resp
                        })
                        .inner;

                    if hdr_resp.on_hover_text(&group.rel_path).clicked() {
                        if is_collapsed {
                            self.collapsed_files.remove(&group.path);
                        } else {
                            self.collapsed_files.insert(group.path.clone());
                        }
                    }

                    if is_collapsed {
                        continue;
                    }

                    for m in &group.matches {
                        let avail_w = ui.available_width();
                        let line_label = format!("{:>4}", m.line_no);
                        let line_galley = ui.fonts_mut(|f| {
                            f.layout_no_wrap(line_label, FontId::new(11.0, FontFamily::Monospace), sc.muted_fg)
                        });
                        let ln_w = line_galley.size().x + 6.0;
                        let snippet_max_w = (avail_w - ln_w - 8.0).max(40.0);

                        let mut job = LayoutJob::default();
                        job.wrap.max_width = snippet_max_w;
                        job.wrap.max_rows = 2;
                        job.wrap.break_anywhere = true;

                        let normal_fmt = TextFormat {
                            font_id: FontId::proportional(12.0),
                            color: sc.fg,
                            ..Default::default()
                        };
                        let hl_fmt = TextFormat {
                            font_id: FontId::new(12.0, bold_family()),
                            color: sc.selection_fg,
                            background: sc.selection_bg,
                            ..Default::default()
                        };

                        let s = &m.snippet.text;
                        let r = &m.snippet.match_range;
                        if r.start > 0 {
                            job.append(&s[..r.start], 0.0, normal_fmt.clone());
                        }
                        if r.start < r.end {
                            job.append(&s[r.start..r.end], 0.0, hl_fmt);
                        }
                        if r.end < s.len() {
                            job.append(&s[r.end..], 0.0, normal_fmt);
                        }

                        let snip_galley = ui.fonts_mut(|f| f.layout_job(job));
                        let row_h = snip_galley.size().y.max(line_galley.size().y) + 6.0;
                        let (row_rect, row_resp) =
                            ui.allocate_exact_size(egui::vec2(avail_w, row_h), egui::Sense::click());
                        if row_resp.hovered() {
                            ui.painter().rect_filled(row_rect, 4.0, sc.hover_bg);
                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                        }
                        let text_y = row_rect.top() + 3.0;
                        ui.painter().galley(
                            egui::pos2(row_rect.left() + 4.0, text_y + 1.0),
                            line_galley,
                            sc.muted_fg,
                        );
                        ui.painter().with_clip_rect(row_rect).galley(
                            egui::pos2(row_rect.left() + 4.0 + ln_w, text_y),
                            snip_galley,
                            Color32::WHITE,
                        );

                        if row_resp.clicked() {
                            action = Some(SearchAction::OpenMatch {
                                path: group.path.clone(),
                                byte_range: m.byte_range.clone(),
                            });
                        }
                    }
                    ui.add_space(4.0);
                }
            });

        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_text_case_sensitive_whole_word_and_regex() {
        let text = "Alpha alpha_1 alpha\nALPHABET alpha\n";

        // 1. 不区分大小写普通搜索
        let spec_ci = QuerySpec {
            query: "alpha".into(),
            case_sensitive: false,
            whole_word: false,
            use_regex: false,
        };
        let (m_ci, _) = search_text(text, &spec_ci, 100, None).unwrap();
        assert_eq!(m_ci.len(), 5);
        assert_eq!(m_ci[0].line_no, 1);
        assert_eq!(m_ci[3].line_no, 2);

        // 2. 区分大小写 + 全词匹配
        let spec_ww = QuerySpec {
            query: "alpha".into(),
            case_sensitive: true,
            whole_word: true,
            use_regex: false,
        };
        let (m_ww, _) = search_text(text, &spec_ww, 100, None).unwrap();
        assert_eq!(m_ww.len(), 2);
        assert_eq!(&text[m_ww[0].byte_range.clone()], "alpha");
        assert_eq!(m_ww[0].line_no, 1);
        assert_eq!(m_ww[1].line_no, 2);

        // 3. 正则搜索
        let spec_re = QuerySpec {
            query: r"alpha_\d+".into(),
            case_sensitive: true,
            whole_word: false,
            use_regex: true,
        };
        let (m_re, _) = search_text(text, &spec_re, 100, None).unwrap();
        assert_eq!(m_re.len(), 1);
        assert_eq!(&text[m_re[0].byte_range.clone()], "alpha_1");
    }

    #[test]
    fn search_text_handles_cjk_emoji_and_crlf_lf_line_numbers_and_bytes() {
        let crlf_text = "第一行普通内容\r\n第二行包含 🚀 目标词 😀 结束\r\n第三行 目标词\n";
        let spec = QuerySpec {
            query: "目标词".into(),
            case_sensitive: false,
            whole_word: false,
            use_regex: false,
        };
        let (hits, truncated) = search_text(crlf_text, &spec, 100, None).unwrap();
        assert!(!truncated);
        assert_eq!(hits.len(), 2);

        assert_eq!(hits[0].line_no, 2);
        assert_eq!(&crlf_text[hits[0].byte_range.clone()], "目标词");
        assert!(!hits[0].snippet.text.contains('\r'));
        assert_eq!(&hits[0].snippet.text[hits[0].snippet.match_range.clone()], "目标词");

        assert_eq!(hits[1].line_no, 3);
        assert_eq!(&crlf_text[hits[1].byte_range.clone()], "目标词");
        assert_eq!(&hits[1].snippet.text[hits[1].snippet.match_range.clone()], "目标词");

        // 直接搜索 emoji
        let emoji_spec = QuerySpec {
            query: "🚀".into(),
            case_sensitive: false,
            whole_word: false,
            use_regex: false,
        };
        let (emoji_hits, _) = search_text(crlf_text, &emoji_spec, 100, None).unwrap();
        assert_eq!(emoji_hits.len(), 1);
        assert_eq!(emoji_hits[0].line_no, 2);
        assert_eq!(&crlf_text[emoji_hits[0].byte_range.clone()], "🚀");
        assert_eq!(
            &emoji_hits[0].snippet.text[emoji_hits[0].snippet.match_range.clone()],
            "🚀"
        );
    }

    #[test]
    fn build_line_snippet_truncates_long_lines_safely_around_cjk_and_emoji() {
        let prefix = "前导中文内容😀".repeat(8);
        let suffix = "后续补充说明🚀".repeat(8);
        let line = format!("{prefix}TARGET_WORD{suffix}");
        let start = prefix.len();
        let end = start + "TARGET_WORD".len();

        let snip = build_line_snippet(&line, start, end, 40);
        assert!(snip.text.starts_with('…'));
        assert!(snip.text.ends_with('…'));
        assert_eq!(&snip.text[snip.match_range.clone()], "TARGET_WORD");
        assert!(snip.text.chars().count() <= 42);
    }

    #[test]
    fn search_text_respects_max_matches_and_cancellation() {
        let text = "hit\n".repeat(10);
        let spec = QuerySpec {
            query: "hit".into(),
            case_sensitive: true,
            whole_word: false,
            use_regex: false,
        };
        let (hits, truncated) = search_text(&text, &spec, 4, None).unwrap();
        assert!(truncated);
        assert_eq!(hits.len(), 4);

        let cancel = AtomicBool::new(true);
        let (cancelled_hits, _) = search_text(&text, &spec, 100, Some(&cancel)).unwrap();
        assert!(cancelled_hits.is_empty());
    }

    #[test]
    fn searchable_file_and_skip_dir_filters() {
        assert!(is_searchable_file(Path::new("note.MD")));
        assert!(is_searchable_file(Path::new("readme.markdown")));
        assert!(is_searchable_file(Path::new("todo.txt")));
        assert!(!is_searchable_file(Path::new("image.png")));
        assert!(!is_searchable_file(Path::new("main.rs")));

        assert!(should_skip_dir(".git"));
        assert!(should_skip_dir(".obsidian"));
        assert!(should_skip_dir("node_modules"));
        assert!(should_skip_dir("target"));
        assert!(!should_skip_dir("notes"));
    }

    #[test]
    fn worker_streams_dirty_docs_without_disk_duplicates_and_skips_ignored_dirs_and_large_files() {
        let root = std::env::temp_dir().join(format!("thundermd_search_worker_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("notes")).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("node_modules")).unwrap();
        std::fs::create_dir_all(root.join("target")).unwrap();

        // 1. 磁盘 GBK CRLF 文件
        let gbk_file = winutil::clean_path(&root.join("notes").join("gbk.md"));
        let (gbk_bytes, _, _) = encoding_rs::GBK.encode("第一行\r\n第二行 needle 命中\r\n");
        std::fs::write(&gbk_file, &gbk_bytes).unwrap();

        // 2. 已打开且有未保存修改的文档（磁盘上没有 needle，内存中才包含 needle）
        let dirty_file = winutil::clean_path(&root.join("dirty.md"));
        std::fs::write(&dirty_file, "磁盘旧内容\n").unwrap();

        // 3. 应跳过的目录与大文件
        std::fs::write(root.join(".git").join("ignore.md"), "needle").unwrap();
        std::fs::write(root.join("node_modules").join("pkg.md"), "needle").unwrap();
        std::fs::write(root.join("target").join("out.txt"), "needle").unwrap();
        let big_file = root.join("big.md");
        let mut big_content = vec![b'a'; (MAX_SEARCH_FILE_BYTES as usize) + 64];
        big_content[..6].copy_from_slice(b"needle");
        std::fs::write(&big_file, &big_content).unwrap();

        let ctx = egui::Context::default();
        let mut state = SearchState::default();
        state.set_root(Some(&root));
        state.query = "needle".into();
        let dirty = vec![DirtyDocSnapshot {
            path: dirty_file.clone(),
            text: "未保存第一行\n未保存第二行 needle 快照\n".into(),
        }];
        state.start_search(&ctx, &dirty);

        let deadline = Instant::now() + Duration::from_secs(5);
        while state.searching && Instant::now() < deadline {
            state.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!state.searching);
        assert_eq!(state.groups.len(), 2);
        assert_eq!(state.total_matches, 2);

        let dirty_group = state.groups.iter().find(|g| paths_eq(&g.path, &dirty_file)).unwrap();
        assert!(dirty_group.from_memory);
        assert_eq!(dirty_group.matches[0].line_no, 2);

        let gbk_group = state.groups.iter().find(|g| paths_eq(&g.path, &gbk_file)).unwrap();
        assert!(!gbk_group.from_memory);
        assert_eq!(gbk_group.matches[0].line_no, 2);

        let _ = std::fs::remove_dir_all(&root);
    }
}
