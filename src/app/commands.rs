//! 统一命令分发、主题切换、源代码模式、查找替换与全局输入/拖放处理。

use super::{ConfirmAction, MdApp};
use crate::commands::Command;
use crate::dialog;
use crate::document::{Document, ParseConfig};
use crate::editor;
use crate::find;
use crate::manual::{self, InsertMode};
use crate::palette::{CommandCandidateInput, PaletteAction};
use crate::settings::{SidebarTab, ViewMode};
use crate::theme::{self, ThemeId};
use crate::winutil;
use eframe::egui::{
    self,
    text::{CCursor, CCursorRange},
};
use std::ops::Range;
use std::path::{Path, PathBuf};

/// 根据源码字节范围在 `block_ranges` 中查找对应的顶层块索引。
pub(crate) fn block_index_for_byte_range(block_ranges: &[Range<usize>], target: &Range<usize>) -> Option<usize> {
    if block_ranges.is_empty() {
        return None;
    }
    if let Some(idx) = block_ranges
        .iter()
        .position(|r| r.start <= target.start && target.start < r.end)
    {
        return Some(idx);
    }
    if let Some(idx) = block_ranges
        .iter()
        .position(|r| r.start < target.end && target.start < r.end)
    {
        return Some(idx);
    }
    block_ranges.iter().rposition(|r| r.start <= target.start).or(Some(0))
}

impl MdApp {
    pub(super) fn set_theme(&mut self, ctx: &egui::Context, id: ThemeId) {
        let changed = self.settings.theme != id;
        self.settings.theme = id;
        if id.is_dark() {
            self.settings.dark_theme = id;
        } else {
            self.settings.light_theme = id;
        }
        theme::apply(ctx, id);
        if changed {
            ctx.request_discard("theme changed");
        }
        ctx.request_repaint();
    }

    pub(super) fn toggle_day_night(&mut self, ctx: &egui::Context) {
        let target = if self.settings.theme.is_dark() {
            if self.settings.light_theme.is_dark() {
                ThemeId::ZenHorizon
            } else {
                self.settings.light_theme
            }
        } else if self.settings.dark_theme.is_dark() {
            self.settings.dark_theme
        } else {
            ThemeId::CarbonGold
        };
        self.set_theme(ctx, target);
    }

    // ---------- 源代码模式与查找替换 ----------

    fn toggle_source_mode(&mut self, ctx: &egui::Context) {
        let theme = self.settings.theme;
        let font_size = self.settings.preview_font_size;
        let opts = self.parse_opts();
        let cur_mode = self.settings.mode;

        if cur_mode == ViewMode::Edit {
            let cur_byte = editor::current_cursor_byte(ctx, self.doc());
            let line_height = self.settings.line_height;
            let para_spacing = self.settings.paragraph_spacing;
            let doc = self.doc_mut();
            let cfg = ParseConfig {
                theme,
                font_size,
                line_height,
                para_spacing,
                opts: &opts,
                immediate: true,
            };
            doc.ensure_parsed(ctx, &cfg);
            if let Some((parsed, _, _)) = doc.parsed.get() {
                let block_idx = parsed
                    .block_ranges
                    .iter()
                    .rposition(|r| r.start <= cur_byte)
                    .unwrap_or(0);
                doc.preview.scroll_to_block(block_idx);
            }
            doc.scroll_sync.reset();
            let prev = doc.view_before_source.take().unwrap_or(ViewMode::Split);
            self.settings.mode = prev;
        } else {
            let line_height = self.settings.line_height;
            let para_spacing = self.settings.paragraph_spacing;
            let doc = self.doc_mut();
            let cfg = ParseConfig {
                theme,
                font_size,
                line_height,
                para_spacing,
                opts: &opts,
                immediate: true,
            };
            doc.ensure_parsed(ctx, &cfg);
            let top_idx = doc.preview.top_block_idx;
            if let Some((parsed, _, _)) = doc.parsed.get()
                && let Some(r) = parsed.block_ranges.get(top_idx)
            {
                doc.pending_selection = Some(r.start..r.start);
                doc.scroll_to_selection = true;
            }
            doc.scroll_sync.reset();
            doc.view_before_source = Some(cur_mode);
            self.settings.mode = ViewMode::Edit;
        }
    }

    pub(super) fn sync_preview_to_find_match(&mut self, ctx: &egui::Context, target: Range<usize>) {
        if self.doc().is_special() {
            return;
        }
        let theme = self.settings.theme;
        let font_size = self.settings.preview_font_size;
        let line_height = self.settings.line_height;
        let para_spacing = self.settings.paragraph_spacing;
        let opts = self.parse_opts();
        let doc = self.doc_mut();
        let cfg = ParseConfig {
            theme,
            font_size,
            line_height,
            para_spacing,
            opts: &opts,
            immediate: true,
        };
        doc.ensure_parsed(ctx, &cfg);
        if let Some((parsed, _, _)) = doc.parsed.get()
            && let Some(block_idx) = block_index_for_byte_range(&parsed.block_ranges, &target)
        {
            doc.preview.scroll_to_block(block_idx);
        }
    }

    fn open_find(&mut self, ctx: &egui::Context, replace: bool) {
        let preview_mode = self.settings.mode == ViewMode::Preview;
        let sel = editor::current_selection_chars(ctx, self.doc().uid, &self.doc().text);
        let doc = self.doc_mut();
        if sel.start < sel.end {
            let b0 = editor::char_to_byte(&doc.text, sel.start);
            let b1 = editor::char_to_byte(&doc.text, sel.end);
            let s = &doc.text[b0..b1];
            if !s.contains('\n') && s.len() <= 200 {
                doc.find.query = s.to_string();
                doc.find.invalidate();
            }
        }
        doc.find.open = true;
        if replace {
            doc.find.show_replace = true;
        }
        doc.find.focus_query = true;
        doc.find.ensure_updated(ctx, &doc.text, doc.version, true);
        let preview_range = preview_mode.then(|| doc.find.current_range()).flatten();
        if let Some(r) = preview_range {
            self.sync_preview_to_find_match(ctx, r);
        }
    }

    fn open_goto_line(&mut self) {
        if self.doc().is_special() {
            return;
        }
        if self.settings.mode == ViewMode::Preview {
            self.settings.mode = ViewMode::Split;
        }
        self.goto_line_open = true;
        self.goto_line_focus = true;
        self.goto_line_error = None;
        self.goto_line_ime_composing = false;
    }

    fn step_find(&mut self, ctx: &egui::Context, forward: bool) {
        let preview_mode = self.settings.mode == ViewMode::Preview;
        let doc = self.doc_mut();
        if !doc.find.open {
            doc.find.open = true;
            doc.find.focus_query = true;
            doc.find.ensure_updated(ctx, &doc.text, doc.version, true);
            let preview_range = preview_mode.then(|| doc.find.current_range()).flatten();
            if let Some(r) = preview_range {
                self.sync_preview_to_find_match(ctx, r);
            }
            return;
        }
        doc.find.ensure_updated(ctx, &doc.text, doc.version, true);
        if let Some(r) = doc.find.step(forward) {
            if preview_mode {
                self.sync_preview_to_find_match(ctx, r);
            } else {
                doc.pending_selection = Some(r);
                doc.scroll_to_selection = true;
            }
        }
    }

    pub(super) fn replace_current(&mut self, ctx: &egui::Context) {
        if self.settings.mode == ViewMode::Preview {
            return;
        }
        let doc = self.doc_mut();
        doc.find.ensure_updated(ctx, &doc.text, doc.version, true);
        let Some(range) = doc.find.current_range() else { return };
        let spec = doc.find.spec();
        let rep = doc.find.replacement.clone();
        let Ok((new_text, new_range)) = find::replace_one(&doc.text, range, &rep, &spec) else {
            return;
        };

        editor::apply_edit(ctx, doc, |text, _| {
            *text = new_text;
            let c0 = editor::byte_to_char(text, new_range.start);
            let c1 = editor::byte_to_char(text, new_range.end);
            CCursorRange::two(CCursor::new(c0), CCursor::new(c1))
        });

        doc.find.ensure_updated(ctx, &doc.text, doc.version, true);
        doc.find.select_near_offset(new_range.end);
        if let Some(next_r) = doc.find.current_range() {
            doc.pending_selection = Some(next_r);
            doc.scroll_to_selection = true;
        }
    }

    pub(super) fn replace_all(&mut self, ctx: &egui::Context) {
        if self.settings.mode == ViewMode::Preview {
            return;
        }
        let doc = self.doc_mut();
        doc.find.ensure_updated(ctx, &doc.text, doc.version, true);
        if doc.find.matches.is_empty() {
            return;
        }
        let spec = doc.find.spec();
        let rep = doc.find.replacement.clone();
        let Ok((new_text, count)) = find::replace_all(&doc.text, &doc.find.matches, &rep, &spec) else {
            return;
        };
        if count == 0 {
            return;
        }
        editor::apply_edit(ctx, doc, |text, before| {
            *text = new_text;
            let max_c = text.chars().count();
            let c = before.primary.index.0.min(max_c);
            CCursorRange::one(CCursor::new(c))
        });
        doc.find.ensure_updated(ctx, &doc.text, doc.version, true);
    }

    fn open_welcome(&mut self) {
        if let Some(idx) = self.docs.iter().position(|d| d.is_welcome) {
            self.active = idx;
        } else if !self.docs.is_empty() && self.docs[self.active].can_reuse_as_blank() {
            self.docs[self.active] = Document::new_welcome();
        } else {
            self.docs.push(Document::new_welcome());
            self.active = self.docs.len() - 1;
        }
    }

    fn open_manual(&mut self) {
        self.manual.ensure_loaded();
        self.manual.focus_search = true;
        if let Some(idx) = self.docs.iter().position(|d| d.is_manual) {
            self.active = idx;
        } else {
            self.manual.reset_scroll_if_idle();
            self.docs.push(Document::new_manual());
            self.active = self.docs.len() - 1;
        }
    }

    fn ensure_editable_doc_idx(&mut self) -> usize {
        if !self.docs.is_empty() && !self.doc().is_special() {
            return self.active;
        }
        let idx = self
            .last_doc_uid
            .and_then(|uid| self.idx_by_uid(uid))
            .filter(|&i| !self.docs[i].is_special())
            .or_else(|| self.docs.iter().rposition(|d| !d.is_special()))
            .unwrap_or_else(|| {
                if let Some(wi) = self.docs.iter().position(|d| d.is_welcome) {
                    self.docs[wi] = Document::new_empty();
                    wi
                } else {
                    self.docs.push(Document::new_empty());
                    self.docs.len() - 1
                }
            });
        self.active = idx;
        idx
    }

    pub(super) fn insert_from_manual(&mut self, ctx: &egui::Context, code: &str, mode: InsertMode) {
        let target_idx = self.ensure_editable_doc_idx();
        if self.settings.mode == ViewMode::Preview {
            self.settings.mode = ViewMode::Split;
        }
        let sel = editor::current_selection_chars(ctx, self.docs[target_idx].uid, &self.docs[target_idx].text);
        let patch = manual::build_insert_patch(&self.docs[target_idx].text, sel, code, mode);
        let cur_chars = patch.new_sel_chars.start;
        editor::apply_text_patch(ctx, &mut self.docs[target_idx], patch);
        let b_cur = editor::char_to_byte(&self.docs[target_idx].text, cur_chars);
        self.docs[target_idx].pending_selection = Some(b_cur..b_cur);
        self.docs[target_idx].scroll_to_selection = true;
        let ed_id = editor::editor_id(self.docs[target_idx].uid);
        ctx.memory_mut(|m| m.request_focus(ed_id));
        self.last_doc_uid = Some(self.docs[target_idx].uid);
    }

    // ---------- 命令分发与字号调节 ----------

    fn adjust_font(&mut self, ctx: &egui::Context, delta: Option<f32>) {
        let pointer = ctx.pointer_latest_pos();
        let target_preview = if self.doc().is_special() {
            true
        } else {
            match self.settings.mode {
                ViewMode::Edit => false,
                ViewMode::Preview => true,
                ViewMode::Split => pointer.is_some_and(|p| self.preview_rect.contains(p)),
            }
        };
        let size = if target_preview {
            &mut self.settings.preview_font_size
        } else {
            &mut self.settings.editor_font_size
        };
        match delta {
            Some(d) => *size = (*size + d).clamp(10.0, 32.0),
            None => *size = if target_preview { 16.0 } else { 15.0 },
        }
    }

    pub(super) fn run_editor_format(&mut self, ctx: &egui::Context, f: impl FnOnce(&egui::Context, &mut Document)) {
        if self.settings.mode == ViewMode::Preview {
            self.settings.mode = ViewMode::Split;
        }
        let doc = self.doc_mut();
        f(ctx, doc);
        let ed_id = editor::editor_id(doc.uid);
        ctx.memory_mut(|m| m.request_focus(ed_id));
    }

    pub(super) fn command_availability(&self, cmd: Command) -> (bool, Option<&'static str>) {
        if self.doc().is_special() && !cmd.enabled_on_manual() {
            return (false, Some("当前页面不可用"));
        }
        match cmd {
            Command::ReopenClosedTab if self.closed_stack.is_empty() => (false, Some("暂无已关闭标签")),
            Command::NextTab | Command::PrevTab if self.docs.len() <= 1 => (false, Some("仅有一个标签页")),
            Command::PastePlain => {
                if self.settings.mode == ViewMode::Preview {
                    (false, Some("预览模式不可编辑"))
                } else {
                    (true, None)
                }
            }
            Command::Save if self.doc().path.is_none() && !self.doc().dirty && self.doc().text.is_empty() => {
                (false, Some("空白未修改"))
            }
            _ => (true, None),
        }
    }

    pub fn run_command(&mut self, ctx: &egui::Context, cmd: Command) {
        if self.doc().is_special() && !cmd.enabled_on_manual() {
            return;
        }
        if !matches!(cmd, Command::CommandPalette | Command::QuickOpen) {
            self.settings.record_recent_command(cmd.id());
        }
        match cmd {
            Command::NewTab | Command::New => self.new_tab(ctx),
            Command::CloseTab => self.request_close_tab(self.active),
            Command::ReopenClosedTab => self.reopen_closed_tab(),
            Command::NextTab => {
                if !self.docs.is_empty() {
                    self.active = (self.active + 1) % self.docs.len();
                    self.enqueue_doc_disk_check(self.active, true);
                }
            }
            Command::PrevTab => {
                if !self.docs.is_empty() {
                    self.active = (self.active + self.docs.len() - 1) % self.docs.len();
                    self.enqueue_doc_disk_check(self.active, true);
                }
            }
            Command::Open => self.open_dialog(),
            Command::OpenFolder => {
                if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                    self.settings.workspace_folder = Some(winutil::clean_path(&folder));
                    self.settings.sidebar_open = true;
                    self.settings.sidebar_tab = SidebarTab::Files;
                }
            }
            Command::Save => {
                self.save_doc(self.active);
            }
            Command::SaveAs => {
                self.save_doc_as(self.active);
            }
            Command::Quit => self.request_quit(ctx),
            Command::ViewEdit => self.settings.mode = ViewMode::Edit,
            Command::ViewSplit => self.settings.mode = ViewMode::Split,
            Command::ViewPreview => self.settings.mode = ViewMode::Preview,
            Command::ToggleSourceMode => self.toggle_source_mode(ctx),
            Command::Find => self.open_find(ctx, false),
            Command::Replace => self.open_find(ctx, true),
            Command::FindNext => self.step_find(ctx, true),
            Command::FindPrev => self.step_find(ctx, false),
            Command::GotoLine => self.open_goto_line(),
            Command::Bold => self.run_editor_format(ctx, editor::toggle_bold),
            Command::Italic => self.run_editor_format(ctx, editor::toggle_italic),
            Command::Strikethrough => self.run_editor_format(ctx, editor::toggle_strikethrough),
            Command::Highlight => self.run_editor_format(ctx, editor::toggle_highlight),
            Command::InlineCode => self.run_editor_format(ctx, editor::toggle_inline_code),
            Command::CodeBlock => self.run_editor_format(ctx, editor::insert_code_block),
            Command::InsertLink => self.run_editor_format(ctx, editor::insert_link),
            Command::InsertImage => self.run_editor_format(ctx, editor::insert_image),
            Command::Heading1 => self.run_editor_format(ctx, |c, d| editor::toggle_heading(c, d, 1)),
            Command::Heading2 => self.run_editor_format(ctx, |c, d| editor::toggle_heading(c, d, 2)),
            Command::Heading3 => self.run_editor_format(ctx, |c, d| editor::toggle_heading(c, d, 3)),
            Command::Heading4 => self.run_editor_format(ctx, |c, d| editor::toggle_heading(c, d, 4)),
            Command::Heading5 => self.run_editor_format(ctx, |c, d| editor::toggle_heading(c, d, 5)),
            Command::Heading6 => self.run_editor_format(ctx, |c, d| editor::toggle_heading(c, d, 6)),
            Command::HeadingPromote => self.run_editor_format(ctx, editor::promote_heading),
            Command::HeadingDemote => self.run_editor_format(ctx, editor::demote_heading),
            Command::BlockQuote => self.run_editor_format(ctx, editor::toggle_blockquote),
            Command::OrderedList => self.run_editor_format(ctx, editor::toggle_ordered_list),
            Command::BulletList => self.run_editor_format(ctx, editor::toggle_bullet_list),
            Command::TaskList => self.run_editor_format(ctx, editor::toggle_task_list),
            Command::InsertTable => {
                if self.settings.mode == ViewMode::Preview {
                    self.settings.mode = ViewMode::Split;
                }
                self.table_dialog_open = true;
            }
            Command::ToggleSidebar => self.settings.sidebar_open = !self.settings.sidebar_open,
            Command::SidebarFiles => {
                self.settings.sidebar_open = true;
                self.settings.sidebar_tab = SidebarTab::Files;
            }
            Command::SidebarArticles => {
                self.settings.sidebar_open = true;
                self.settings.sidebar_tab = SidebarTab::Articles;
            }
            Command::SidebarOutline => {
                self.settings.sidebar_open = true;
                self.settings.sidebar_tab = SidebarTab::Outline;
            }
            Command::SidebarSearch => {
                self.settings.sidebar_open = true;
                self.settings.sidebar_tab = SidebarTab::Search;
                self.sidebar.search.focus_query = true;
            }
            Command::FontBigger => self.adjust_font(ctx, Some(1.0)),
            Command::FontSmaller => self.adjust_font(ctx, Some(-1.0)),
            Command::FontReset => self.adjust_font(ctx, None),
            Command::ToggleDayNight => self.toggle_day_night(ctx),
            Command::Theme01 => self.set_theme(ctx, ThemeId::ZenHorizon),
            Command::Theme02 => self.set_theme(ctx, ThemeId::ScarletStreak),
            Command::Theme03 => self.set_theme(ctx, ThemeId::AtelierContrast),
            Command::Theme04 => self.set_theme(ctx, ThemeId::CarbonGold),
            Command::Theme05 => self.set_theme(ctx, ThemeId::TitaniumGlass),
            Command::OpenSettings => {
                self.settings_open = true;
                self.ensure_font_scan(ctx);
                self.refresh_file_assoc_status();
            }
            Command::SetDefaultEditor => self.set_default_markdown_editor(),
            Command::CopyAsMarkdown => {
                let doc = self.doc();
                let md = editor::selected_text(ctx, doc).unwrap_or_else(|| doc.text.clone());
                if let Err(e) = crate::clipboard::set_text(&md) {
                    self.error = Some(e);
                }
            }
            Command::CopyAsHtml => {
                let doc = self.doc();
                let md = editor::selected_text(ctx, doc).unwrap_or_else(|| doc.text.clone());
                let html =
                    crate::export::to_html_fragment(&md, doc.base_dir(), self.settings.sup_sub, self.settings.math);
                if let Err(e) = crate::clipboard::set_html(&html, &md) {
                    self.error = Some(e);
                }
            }
            Command::PastePlain => {
                if self.settings.mode != ViewMode::Preview
                    && let Some(text) = crate::clipboard::get_text()
                {
                    let doc = self.doc_mut();
                    editor::insert_text(ctx, doc, &text);
                }
            }
            Command::ImportHtml => {
                if let Some(src) = rfd::FileDialog::new()
                    .add_filter("HTML 网页", &["html", "htm"])
                    .add_filter("所有文件", &["*"])
                    .pick_file()
                {
                    let src = winutil::clean_path(&src);
                    self.jobs
                        .spawn(ctx.clone(), move || match crate::import::import_html_file(&src) {
                            Ok(doc) => crate::jobs::JobResult::ImportDone(doc),
                            Err(e) => crate::jobs::JobResult::Failed(e),
                        });
                }
            }
            Command::ExportHtml => {
                self.export_dialog_open = true;
            }
            Command::ExportHtmlFragment => {
                self.start_export_dialog(ctx, false);
            }
            Command::ExportPdf => {
                self.start_export_pdf(ctx);
            }
            Command::Print => {
                self.print_current_doc();
            }
            Command::OpenShortcuts => {
                self.shortcuts_ui.open = true;
            }
            Command::OpenWelcome => self.open_welcome(),
            Command::OpenManual => self.open_manual(),
            Command::CommandPalette => {
                self.settings_open = false;
                self.shortcuts_ui.open = false;
                self.palette.open_commands();
            }
            Command::QuickOpen => {
                self.settings_open = false;
                self.shortcuts_ui.open = false;
                self.sync_palette_workspace(ctx);
                self.palette.open_files();
            }
        }
    }

    fn restore_editor_focus(&self, ctx: &egui::Context) {
        if !self.doc().is_special() && self.settings.mode != ViewMode::Preview {
            let ed_id = editor::editor_id(self.doc().uid);
            ctx.memory_mut(|m| m.request_focus(ed_id));
        }
    }

    pub(super) fn sync_palette_workspace(&mut self, ctx: &egui::Context) {
        let ws_root = self
            .settings
            .workspace_folder
            .as_deref()
            .or_else(|| self.sidebar.watch_root())
            .or_else(|| self.doc().base_dir())
            .map(winutil::clean_path);
        let (complete, cached) = if let Some(root) = ws_root.as_deref() {
            if self.sidebar.articles.is_scan_complete_for(root) {
                (true, self.sidebar.articles.cached_paths(root))
            } else {
                let mut combined = self.sidebar.articles.cached_paths(root);
                combined.extend(self.sidebar.files.cached_markdown_paths(root));
                (false, combined)
            }
        } else {
            (true, Vec::new())
        };
        self.palette
            .sync_workspace_files(ctx, ws_root.as_deref(), complete, cached);
    }

    pub(super) fn palette_ui(&mut self, ctx: &egui::Context) {
        if !self.palette.open {
            return;
        }
        let blocking_overlay = self.confirm.is_some()
            || self.error.is_some()
            || self.export_dialog_open
            || self.table_dialog_open
            || self.goto_line_open
            || self.recovery_dialog_open
            || !self.pending_decode_fallback.is_empty()
            || !self.pending_large_file_confirm.is_empty()
            || self.pending_utf8_save.is_some()
            || self.pending_overwrite_save.is_some();
        if blocking_overlay {
            return;
        }

        let command_inputs: Vec<CommandCandidateInput> = Command::ALL
            .iter()
            .copied()
            .map(|cmd| {
                let (executable, disabled_reason) = self.command_availability(cmd);
                CommandCandidateInput {
                    cmd,
                    executable,
                    disabled_reason,
                }
            })
            .collect();
        let open_docs: Vec<(PathBuf, bool)> = self
            .docs
            .iter()
            .enumerate()
            .filter_map(|(i, d)| d.path.clone().map(|p| (p, i == self.active)))
            .collect();
        let ws_root = self
            .settings
            .workspace_folder
            .as_deref()
            .or_else(|| self.sidebar.watch_root())
            .or_else(|| self.doc().base_dir())
            .map(winutil::clean_path);

        let Some(action) = self.palette.show(
            ctx,
            &self.keymap,
            &self.settings.recent_commands,
            &command_inputs,
            &self.settings.recent_files,
            &open_docs,
            ws_root.as_deref(),
        ) else {
            return;
        };

        match action {
            PaletteAction::Close => {
                self.palette.close();
                self.restore_editor_focus(ctx);
            }
            PaletteAction::RunCommand(cmd) => {
                self.palette.close();
                self.run_command(ctx, cmd);
                if !self.palette.open
                    && !self.settings_open
                    && !self.shortcuts_ui.open
                    && !self.export_dialog_open
                    && !self.table_dialog_open
                    && !self.goto_line_open
                    && !self.doc().is_special()
                {
                    self.restore_editor_focus(ctx);
                }
            }
            PaletteAction::SwitchToTab(path) => {
                self.palette.close();
                let clean = winutil::clean_path(&path);
                if let Some(idx) = self.find_open_tab(&clean) {
                    self.active = idx;
                    self.enqueue_doc_disk_check(idx, true);
                } else {
                    self.open_file(clean);
                }
                self.restore_editor_focus(ctx);
            }
            PaletteAction::OpenFile(path) => {
                self.palette.close();
                self.open_file(path);
                self.restore_editor_focus(ctx);
            }
        }
        ctx.request_repaint();
    }

    // ---------- 输入处理 ----------

    fn translate_clipboard_shortcuts(&self, ctx: &egui::Context) {
        let editor_focused = !self.doc().is_special()
            && !self.palette.open
            && !self.settings_open
            && !self.shortcuts_ui.open
            && !self.recovery_dialog_open
            && !self.goto_line_open
            && self.confirm.is_none()
            && self.error.is_none()
            && !self.export_dialog_open
            && !self.table_dialog_open
            && self.pending_decode_fallback.is_empty()
            && self.pending_large_file_confirm.is_empty()
            && self.pending_utf8_save.is_none()
            && self.pending_overwrite_save.is_none()
            && ctx.memory(|m| m.has_focus(editor::editor_id(self.doc().uid)));

        ctx.input_mut(|i| {
            let old = std::mem::take(&mut i.events);
            let mut next = Vec::with_capacity(old.len());
            for ev in old {
                match &ev {
                    egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } if *key == egui::Key::Cut || (modifiers.command_only() && *key == egui::Key::X) => {
                        next.push(egui::Event::Cut);
                    }
                    egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } if *key == egui::Key::Copy || (modifiers.command_only() && *key == egui::Key::C) => {
                        next.push(egui::Event::Copy);
                    }
                    egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } if *key == egui::Key::Paste || (modifiers.command_only() && *key == egui::Key::V) => {
                        if let Some(text) = crate::clipboard::get_text() {
                            next.push(egui::Event::Paste(text.replace("\r\n", "\n")));
                        } else if editor_focused {
                            // 资源管理器复制文件（仅含 CF_HDROP、无文本）或纯图片剪贴板时触发 smart_paste
                            next.push(egui::Event::Paste(String::new()));
                        }
                    }
                    _ => next.push(ev),
                }
            }
            i.events = next;
        });
    }

    pub(super) fn handle_input(&mut self, ctx: &egui::Context) {
        self.translate_clipboard_shortcuts(ctx);
        if self.shortcuts_ui.capture_input(ctx, &mut self.keymap) {
            return;
        }
        let other_blocking_overlay = self.confirm.is_some()
            || self.error.is_some()
            || self.export_dialog_open
            || !self.pending_decode_fallback.is_empty()
            || !self.pending_large_file_confirm.is_empty()
            || self.pending_utf8_save.is_some()
            || self.pending_overwrite_save.is_some()
            || self.goto_line_open;
        if self.table_dialog_open
            && !other_blocking_overlay
            && !egui::Popup::is_any_open(ctx)
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.table_dialog_open = false;
            return;
        }
        if self.recovery_dialog_open
            && !other_blocking_overlay
            && !self.table_dialog_open
            && !egui::Popup::is_any_open(ctx)
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.recovery_dialog_open = false;
            return;
        }
        let blocking_overlay = other_blocking_overlay || self.recovery_dialog_open || self.table_dialog_open;
        let mut has_conflict = self.shortcuts_ui.has_conflict();
        if dialog::handle_dialogs_escape(
            ctx,
            &mut self.settings_open,
            &mut self.shortcuts_ui.open,
            &mut has_conflict,
            blocking_overlay,
        ) {
            if !has_conflict {
                self.shortcuts_ui.dismiss_conflict();
            }
            if !self.shortcuts_ui.open {
                self.shortcuts_ui.clear_transient_state();
            }
            return;
        }
        if !blocking_overlay {
            if self.palette.open {
                let cmds = ctx.input_mut(|i| {
                    self.keymap.match_and_consume_filtered(&mut i.events, |cmd| {
                        matches!(cmd, Command::CommandPalette | Command::QuickOpen)
                    })
                });
                for cmd in cmds {
                    self.run_command(ctx, cmd);
                }
            } else {
                let ed_id = editor::editor_id(self.doc().uid);
                let other_text_edit_focused = ctx.memory(|m| m.focused()).is_some_and(|fid| {
                    (self.doc().is_special() || fid != ed_id) && egui::TextEdit::load_state(ctx, fid).is_some()
                });
                let non_editor_focused = self.settings_open || self.shortcuts_ui.open || other_text_edit_focused;
                let cmds = ctx.input_mut(|i| {
                    self.keymap.match_and_consume_filtered(&mut i.events, |cmd| {
                        !non_editor_focused || !cmd.is_editor_mutation_shortcut()
                    })
                });
                for cmd in cmds {
                    self.run_command(ctx, cmd);
                }
            }

            // 拖放文件或文件夹（支持一次拖入多个：图片/音视频插入光标处、文档打开、.html 导入、文件夹设为工作目录）
            let dropped: Vec<PathBuf> = ctx.input(|i| {
                i.raw
                    .dropped_files
                    .iter()
                    .map(|f| f.path().to_path_buf())
                    .filter(|p| !p.as_os_str().is_empty())
                    .collect()
            });
            if !dropped.is_empty() {
                self.handle_dropped_files(ctx, dropped);
            }
        }

        // 关闭窗口时若有未保存文档，拦截并弹窗确认
        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close && self.docs.iter().any(|d| d.dirty) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.confirm = Some(ConfirmAction::Quit);
        }
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context, dropped: Vec<PathBuf>) {
        use crate::assets::{AssetKind, DropFileKind};

        let mut dirs = Vec::new();
        let mut htmls = Vec::new();
        let mut text_docs = Vec::new();
        let mut asset_files: Vec<(AssetKind, PathBuf)> = Vec::new();
        let mut unsupported_names = Vec::new();

        for p in dropped {
            match crate::assets::classify_drop_file(&p, p.is_dir()) {
                DropFileKind::Directory => dirs.push(p),
                DropFileKind::Html => htmls.push(p),
                DropFileKind::Asset(kind) => asset_files.push((kind, p)),
                DropFileKind::TextDocument => text_docs.push(p),
                DropFileKind::Unsupported => {
                    let name = p
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| p.display().to_string());
                    unsupported_names.push(name);
                }
            }
        }

        let mut copy_errors = Vec::new();
        if !asset_files.is_empty() {
            let target_idx = self.ensure_editable_doc_idx();
            let base_dir = self.docs[target_idx].base_dir().map(Path::to_path_buf);
            let temp_dir = crate::assets::temp_assets_dir();
            let mut snippets = Vec::with_capacity(asset_files.len());

            for (kind, p) in asset_files {
                match crate::assets::stage_asset_file(&p, base_dir.as_deref(), &temp_dir) {
                    Ok(url) => snippets.push(crate::assets::format_asset_markdown(kind, &p, &url)),
                    Err(e) => copy_errors.push(e),
                }
            }

            if !snippets.is_empty() {
                let insertion = snippets.join("\n");
                editor::insert_text(ctx, &mut self.docs[target_idx], &insertion);
                if self.settings.mode != ViewMode::Preview {
                    let ed_id = editor::editor_id(self.docs[target_idx].uid);
                    ctx.memory_mut(|m| m.request_focus(ed_id));
                }
                self.last_doc_uid = Some(self.docs[target_idx].uid);
            }
        }

        for dir in dirs {
            self.settings.workspace_folder = Some(winutil::clean_path(&dir));
            self.settings.sidebar_open = true;
            self.settings.sidebar_tab = SidebarTab::Files;
        }
        for html in htmls {
            let src = winutil::clean_path(&html);
            self.jobs
                .spawn(ctx.clone(), move || match crate::import::import_html_file(&src) {
                    Ok(doc) => crate::jobs::JobResult::ImportDone(doc),
                    Err(e) => crate::jobs::JobResult::Failed(e),
                });
        }
        for doc_path in text_docs {
            self.open_file(doc_path);
        }

        let mut warnings = Vec::new();
        if let Some(msg) = crate::assets::format_unsupported_files_notice(&unsupported_names) {
            warnings.push(msg);
        }
        if !copy_errors.is_empty() {
            warnings.push(format!("部分媒体文件插入失败：{}", copy_errors.join("；")));
        }
        if !warnings.is_empty() {
            self.show_warn_notice(warnings.join("；"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::block_index_for_byte_range;
    use crate::markdown::{self, ParseOptions, Theme};
    use crate::theme::ThemeId;

    #[test]
    fn block_index_for_byte_range_maps_hits_gaps_and_parsed_blocks() {
        assert_eq!(block_index_for_byte_range(&[], &(0..3)), None);

        let ranges = vec![0..10, 12..24, 26..40];
        assert_eq!(block_index_for_byte_range(&ranges, &(0..5)), Some(0));
        assert_eq!(block_index_for_byte_range(&ranges, &(12..15)), Some(1));
        assert_eq!(block_index_for_byte_range(&ranges, &(23..24)), Some(1));
        // 跨边界重叠应命中重叠块
        assert_eq!(block_index_for_byte_range(&ranges, &(10..14)), Some(1));
        // 空行间隙回退到前一个不晚于 start 的块
        assert_eq!(block_index_for_byte_range(&ranges, &(10..12)), Some(0));
        assert_eq!(block_index_for_byte_range(&ranges, &(50..55)), Some(2));

        let md = "# 标题一\n\n第一段包含目标关键词。\n\n```rust\nlet needle = 42;\n```\n";
        let th = Theme::from_theme(ThemeId::ZenHorizon, 16.0, 1.6, 0.75);
        let parsed = markdown::parse(
            md,
            &th,
            &ParseOptions {
                sup_sub: false,
                front_matter: false,
                math: false,
            },
        );
        let kw_start = md.find("目标关键词").unwrap();
        let kw_range = kw_start..(kw_start + "目标关键词".len());
        assert_eq!(block_index_for_byte_range(&parsed.block_ranges, &kw_range), Some(1));

        let code_start = md.find("needle").unwrap();
        let code_range = code_start..(code_start + "needle".len());
        assert_eq!(block_index_for_byte_range(&parsed.block_ranges, &code_range), Some(2));
    }

    #[test]
    fn keymap_filter_blocks_editor_mutations_when_non_editor_focused() {
        use crate::commands::Command;
        let km = crate::keymap::Keymap::default();
        let mut events = vec![
            egui::Event::Key {
                key: egui::Key::B,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::CTRL | egui::Modifiers::SHIFT,
            },
            egui::Event::Key {
                key: egui::Key::S,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::CTRL,
            },
        ];

        assert!(Command::Bold.is_editor_mutation_shortcut());
        assert!(!Command::Save.is_editor_mutation_shortcut());
        assert!(!Command::GotoLine.is_editor_mutation_shortcut());
        assert!(!Command::CommandPalette.is_editor_mutation_shortcut());

        let matched = km.match_and_consume_filtered(&mut events, |cmd| !cmd.is_editor_mutation_shortcut());
        assert_eq!(matched, vec![Command::Save]);
        // Bold 事件应被保留而未被消费/执行
        assert_eq!(events.len(), 1);
    }
}
