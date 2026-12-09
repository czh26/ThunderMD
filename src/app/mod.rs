//! ThunderMD 顶层应用状态、布局与统一命令分发。

use crate::backup::{self, BackupHub, RecoveryItem};
use crate::commands::Command;
use crate::dialog;
use crate::disk_watch::DiskWatchHub;
use crate::document::{Document, ParseConfig};
use crate::editor;
use crate::file_assoc::{self, AssocStatus};
use crate::fonts::{self, FontCatalog, FontChoice};
use crate::keymap::Keymap;
use crate::manual::ManualState;
use crate::markdown::ParseOptions;
use crate::settings::{Settings, SidebarTab, ViewMode};
use crate::sidebar::search::DirtyDocSnapshot;
use crate::sidebar::{SidebarAction, SidebarState};
use crate::single_instance::{self, SingleInstanceHost};
use crate::stats::StatsOptions;
use crate::theme::{self, SIDEBAR_DEFAULT_W, STATUS_BAR_H, TOP_BAR_H, ThemeId};
use crate::window_frame::{self, WindowControlBtn};
use crate::winutil;
use eframe::egui::{self, Frame, Rect, ViewportCommand};
use std::collections::VecDeque;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

mod commands;
mod dialogs;
mod file_ops;
mod harness;
mod panes;
mod session;
mod settings_window;
mod status_bar;
mod top_bar;
use dialogs::ConfirmAction;
use file_ops::{AfterSaveAction, PendingOverwriteSave, PendingUtf8Save, ReadDocError};
use harness::{BenchMode, BenchRunner, ShotRunner};

pub const APP_NAME: &str = "ThunderMD";

#[derive(Clone, Copy)]
enum NoticeKind {
    Success,
    Warn,
}

pub struct MdApp {
    ctx: egui::Context,
    docs: Vec<Document>,
    active: usize,
    closed_stack: Vec<PathBuf>,
    settings: Settings,
    keymap: Keymap,
    title: String,
    confirm: Option<ConfirmAction>,
    allow_close: bool,
    error: Option<String>,
    pending_decode_fallback: VecDeque<PathBuf>,
    pending_large_file_confirm: VecDeque<(PathBuf, u64)>,
    pending_utf8_save: Option<PendingUtf8Save>,
    pending_overwrite_save: Option<PendingOverwriteSave>,
    pending_image_saves: Vec<PathBuf>,
    pending_search_jump: Option<(PathBuf, Range<usize>)>,
    disk_watch: DiskWatchHub,
    last_disk_poll: Instant,
    backup: BackupHub,
    backup_timer_start: Option<Instant>,
    recovery_items: Vec<RecoveryItem>,
    recovery_dialog_open: bool,
    editor_rect: Rect,
    preview_rect: Rect,
    font_catalog: Option<FontCatalog>,
    font_scan_rx: Option<mpsc::Receiver<FontCatalog>>,
    settings_open: bool,
    font_search: String,
    stats_popup_open: bool,
    goto_line_open: bool,
    goto_line_input: String,
    goto_line_focus: bool,
    goto_line_error: Option<String>,
    goto_line_ime_composing: bool,
    sidebar: SidebarState,
    jobs: crate::jobs::JobHub,
    export_dialog_open: bool,
    table_dialog_open: bool,
    table_rows: usize,
    table_cols: usize,
    shortcuts_ui: crate::shortcuts_ui::ShortcutsUiState,
    manual: ManualState,
    palette: crate::palette::PaletteState,
    last_doc_uid: Option<u64>,
    sidebar_width: f32,
    open_menu_once: bool,
    open_theme_menu_once: bool,
    demo_settings_scroll_frames: u8,
    use_system_titlebar_active: bool,
    dwm_rounded: bool,
    dwm_checked: bool,
    hwnd_raw: Option<isize>,
    single_instance: Option<SingleInstanceHost>,
    file_assoc_status: AssocStatus,
    was_focused: bool,
    notice: Option<(NoticeKind, String, Instant)>,
    test_hover_btn: Option<WindowControlBtn>,
    test_unfocused: bool,
    shot: Option<ShotRunner>,
    bench: Option<BenchRunner>,
}

impl MdApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        use_system_titlebar: bool,
        single_instance: Option<SingleInstanceHost>,
    ) -> Self {
        let shot_path = winutil::app_env_os("SCREENSHOT").map(PathBuf::from);
        let bench_mode = match winutil::app_env("BENCH").as_deref() {
            Some("typing") => Some(BenchMode::Typing),
            Some("idle") => Some(BenchMode::Idle),
            _ => None,
        };
        let bench_active = bench_mode.is_some();
        let is_test = shot_path.is_some() || bench_active;
        if is_test {
            cc.egui_ctx.data_mut(|d| d.clear());
        }

        crate::fonts::setup(&cc.egui_ctx);
        crate::image_loaders::install(&cc.egui_ctx);
        cc.egui_ctx.options_mut(|o| {
            o.zoom_with_keyboard = false;
            o.quit_shortcuts.clear();
        });

        let bench_out = winutil::app_env_os("BENCH_OUT").map(PathBuf::from);
        let test_cmds: Vec<String> = winutil::app_env("TEST_COMMANDS")
            .map(|s| {
                s.split(';')
                    .map(str::trim)
                    .filter(|c| !c.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();

        let mut settings: Settings = cc
            .storage
            .and_then(|s| eframe::get_value(s, eframe::APP_KEY))
            .unwrap_or_default();
        settings.migrate_legacy_defaults();

        if is_test {
            settings = Settings::default();
            settings.use_system_titlebar = use_system_titlebar;
            match winutil::app_env("MODE").as_deref() {
                Some("edit") => settings.mode = ViewMode::Edit,
                Some("preview") => settings.mode = ViewMode::Preview,
                Some("split") => settings.mode = ViewMode::Split,
                _ if bench_active => settings.mode = ViewMode::Edit,
                _ => {}
            }
            settings.sup_sub = winutil::app_env_os("SUPSUB").is_some();
            if let Some(folder) = winutil::app_env("FOLDER") {
                settings.workspace_folder = Some(winutil::clean_path(Path::new(&folder)));
            }
        }

        let env_theme = winutil::app_env("THEME")
            .and_then(|s| ThemeId::from_env_str(&s))
            .or_else(|| winutil::app_env_os("DARK").map(|_| ThemeId::CarbonGold));
        if let Some(t) = env_theme {
            settings.theme = t;
        }
        theme::apply(&cc.egui_ctx, settings.theme);

        if let Some(z) = winutil::app_env("ZOOM").and_then(|s| s.trim().parse::<f32>().ok()) {
            settings.ui_zoom = z;
        }
        settings.ui_zoom = settings.ui_zoom.clamp(0.75, 2.5);
        cc.egui_ctx.set_zoom_factor(settings.ui_zoom);

        let keymap = Keymap::from_overrides(&settings.keybindings);
        let hwnd_raw = winutil::extract_hwnd(cc);
        if let Some(host) = &single_instance {
            host.attach_context(cc.egui_ctx.clone());
            if let Some(hwnd) = hwnd_raw {
                host.set_hwnd(hwnd);
            }
        }
        let file_assoc_status = if is_test {
            AssocStatus::NotRegistered
        } else {
            file_assoc::query_status()
        };
        let dwm_rounded = if use_system_titlebar {
            true
        } else {
            winutil::try_enable_rounded_corners(cc)
        };
        let test_hover_btn = winutil::app_env("TEST_HOVER").and_then(|s| WindowControlBtn::from_env_str(&s));
        let test_unfocused = winutil::app_env("TEST_UNFOCUSED").as_deref() == Some("1");
        let shot = shot_path.map(|path| ShotRunner {
            path,
            frames: 0,
            settled_frames: 0,
            started: Instant::now(),
            requested: false,
            commands: test_cmds,
            ran_commands: false,
        });
        let bench = bench_mode.map(|mode| BenchRunner::new(mode, bench_out));
        let needs_custom_fonts = !settings.preview_font_family.is_empty()
            || !settings.editor_font_family.is_empty()
            || !settings.code_font_family.is_empty();
        let font_scan_rx = needs_custom_fonts.then(|| fonts::start_scan(cc.egui_ctx.clone()));
        let stats_popup_open = winutil::app_env_os("STATS_POPUP").is_some();
        let backup = if is_test || bench_active {
            BackupHub::disabled()
        } else {
            BackupHub::new(backup::default_backup_dir())
        };

        let mut app = Self {
            ctx: cc.egui_ctx.clone(),
            docs: Vec::new(),
            active: 0,
            closed_stack: Vec::new(),
            settings,
            keymap,
            title: String::new(),
            confirm: None,
            allow_close: false,
            error: None,
            pending_decode_fallback: VecDeque::new(),
            pending_large_file_confirm: VecDeque::new(),
            pending_utf8_save: None,
            pending_overwrite_save: None,
            pending_image_saves: Vec::new(),
            pending_search_jump: None,
            disk_watch: DiskWatchHub::new(cc.egui_ctx.clone()),
            last_disk_poll: Instant::now(),
            backup,
            backup_timer_start: None,
            recovery_items: Vec::new(),
            recovery_dialog_open: false,
            editor_rect: Rect::NOTHING,
            preview_rect: Rect::NOTHING,
            font_catalog: None,
            font_scan_rx,
            settings_open: false,
            font_search: String::new(),
            stats_popup_open,
            goto_line_open: false,
            goto_line_input: String::new(),
            goto_line_focus: false,
            goto_line_error: None,
            goto_line_ime_composing: false,
            sidebar: SidebarState::default(),
            jobs: crate::jobs::JobHub::default(),
            export_dialog_open: false,
            table_dialog_open: false,
            table_rows: 3,
            table_cols: 3,
            shortcuts_ui: crate::shortcuts_ui::ShortcutsUiState::default(),
            manual: ManualState::default(),
            palette: crate::palette::PaletteState::default(),
            last_doc_uid: None,
            sidebar_width: SIDEBAR_DEFAULT_W,
            open_menu_once: false,
            open_theme_menu_once: false,
            demo_settings_scroll_frames: 0,
            use_system_titlebar_active: use_system_titlebar,
            dwm_rounded,
            dwm_checked: false,
            hwnd_raw,
            single_instance,
            file_assoc_status,
            was_focused: false,
            notice: None,
            test_hover_btn,
            test_unfocused,
            shot,
            bench,
        };

        if bench_active {
            app.init_bench_doc();
            return app;
        }

        let cli_args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
        if !cli_args.is_empty() {
            for p in cli_args {
                app.open_file(p);
            }
        } else if !is_test
            && app.settings.restore_tabs
            && (!app.settings.session_paths.is_empty() || app.settings.session_manual_open)
        {
            app.restore_session();
        }

        if app.docs.is_empty() {
            let needs_editor_for_test =
                winutil::app_env_os("FIND_QUERY").is_some() || winutil::app_env_os("ANCHOR").is_some();
            if needs_editor_for_test {
                app.docs.push(Document::new_empty());
            } else {
                app.docs.push(Document::new_welcome());
            }
            app.active = 0;
        }
        if !app.doc().is_special() {
            app.last_doc_uid = Some(app.doc().uid);
        }

        if let Some(anchor) = winutil::app_env("ANCHOR") {
            app.docs[app.active].preview.scroll_to(anchor);
        }
        if let Some(q) = winutil::app_env("FIND_QUERY") {
            let doc = &mut app.docs[app.active];
            doc.find.query = q;
            doc.find.open = true;
            if winutil::app_env_os("FIND_REGEX").is_some() {
                doc.find.use_regex = true;
            }
            if winutil::app_env_os("FIND_REPLACE").is_some() {
                doc.find.show_replace = true;
            }
        }
        if let Some(q) = winutil::app_env("MANUAL_QUERY") {
            app.manual.query = q;
        }
        if let Some(cat) = winutil::app_env("MANUAL_CATEGORY") {
            app.manual.scroll_to_category_name(&cat);
        }
        if let Some(entry) = winutil::app_env("MANUAL_ENTRY") {
            app.manual.scroll_to_entry_id(&entry);
        }
        if !is_test && !bench_active {
            app.scan_crash_recovery();
        }
        app
    }

    fn doc(&self) -> &Document {
        &self.docs[self.active]
    }

    fn doc_mut(&mut self) -> &mut Document {
        &mut self.docs[self.active]
    }

    fn idx_by_uid(&self, uid: u64) -> Option<usize> {
        self.docs.iter().position(|d| d.uid == uid)
    }

    fn parse_opts(&self) -> ParseOptions {
        ParseOptions {
            sup_sub: self.settings.sup_sub,
            front_matter: self.settings.front_matter,
            math: self.settings.math,
        }
    }

    fn font_choice(&self) -> FontChoice {
        FontChoice {
            preview: self.settings.preview_font_family.clone(),
            editor: self.settings.editor_font_family.clone(),
            code: self.settings.code_font_family.clone(),
        }
    }

    fn stats_opts(&self) -> StatsOptions {
        StatsOptions {
            exclude_code: self.settings.stats_exclude_code,
            exclude_syntax: self.settings.stats_exclude_syntax,
        }
    }

    fn ensure_font_scan(&mut self, ctx: &egui::Context) {
        if self.font_catalog.is_none() && self.font_scan_rx.is_none() {
            self.font_scan_rx = Some(fonts::start_scan(ctx.clone()));
        }
    }

    fn show_notice(&mut self, msg: impl Into<String>) {
        self.jobs.last_exported = None;
        self.notice = Some((NoticeKind::Success, msg.into(), Instant::now() + Duration::from_secs(4)));
    }

    fn show_warn_notice(&mut self, msg: impl Into<String>) {
        self.jobs.last_exported = None;
        self.notice = Some((NoticeKind::Warn, msg.into(), Instant::now() + Duration::from_secs(6)));
    }

    pub(super) fn process_polled_jobs(&mut self, ctx: &egui::Context) {
        let had_exported = self.jobs.last_exported.is_some();
        let polled = self.jobs.poll();
        if !had_exported && self.jobs.last_exported.is_some() {
            self.notice = None;
        }
        for imp in polled.imports {
            self.push_or_activate_doc(Document::from_imported(imp.title, imp.markdown, imp.base_dir));
        }
        if !polled.saved_images.is_empty() {
            for saved in polled.saved_images {
                self.pending_image_saves
                    .retain(|p| !crate::sidebar::files::paths_eq(p, &saved));
                ctx.forget_image(&crate::preview::file_uri(&saved));
            }
            for d in &mut self.docs {
                d.preview.invalidate_heights();
            }
            ctx.request_repaint();
        }
        for (failed_path, err) in polled.failed_image_saves {
            self.pending_image_saves
                .retain(|p| !crate::sidebar::files::paths_eq(p, &failed_path));
            self.error = Some(format!("{err}\n文档中的图片引用已保留，请自行处理。"));
        }
        for loaded in polled.loaded_files {
            match loaded.result {
                Ok((decoded, disk_state)) => {
                    let clean = winutil::clean_path(&loaded.path);
                    let doc = Document::from_decoded_with_state(clean.clone(), decoded, disk_state);
                    if loaded.silent {
                        self.settings.ensure_recent_seeded(&clean);
                    } else {
                        self.settings.record_recent_file(&clean);
                    }
                    self.push_or_activate_doc(doc);
                    self.apply_pending_search_jump_for(ctx, &clean);
                }
                Err(crate::jobs::FileLoadError::Io(msg)) => {
                    self.clear_pending_search_jump_for(&loaded.path);
                    if !loaded.silent {
                        self.error = Some(msg);
                    }
                }
                Err(crate::jobs::FileLoadError::UnrecognizedEncoding(p)) => {
                    if !loaded.silent {
                        self.queue_decode_fallback(p);
                    } else {
                        self.clear_pending_search_jump_for(&p);
                    }
                }
            }
        }
        if let Some(e) = polled.error {
            self.error = Some(e);
        }
    }

    fn refresh_file_assoc_status(&mut self) {
        self.file_assoc_status = file_assoc::query_status();
    }

    fn set_default_markdown_editor(&mut self) {
        if let Err(e) = file_assoc::register_file_association() {
            self.error = Some(e);
            return;
        }
        self.refresh_file_assoc_status();
        if let Err(e) = file_assoc::prompt_user_choose_default() {
            self.error = Some(e);
            return;
        }
        self.show_notice("已写入文件关联，请在系统设置中选择 ThunderMD");
    }

    fn unregister_file_association(&mut self) {
        if let Err(e) = file_assoc::unregister_file_association() {
            self.error = Some(e);
            return;
        }
        self.refresh_file_assoc_status();
        self.show_notice("已取消 ThunderMD 文件关联");
    }

    fn on_single_instance_toggled(&mut self, ctx: &egui::Context) {
        single_instance::save_startup_single_instance(APP_NAME, self.settings.single_instance);
        if self.settings.single_instance
            && self.single_instance.is_none()
            && self.shot.is_none()
            && self.bench.is_none()
        {
            self.single_instance = single_instance::try_claim_host_runtime(ctx.clone(), self.hwnd_raw);
        }
    }

    fn apply_search_jump(&mut self, ctx: &egui::Context, idx: usize, byte_range: Range<usize>) {
        if self.settings.mode == ViewMode::Preview {
            self.settings.mode = ViewMode::Split;
        }
        let doc = &mut self.docs[idx];
        doc.scroll_sync.reset();
        let max_b = doc.text.len();
        let start = byte_range.start.min(max_b);
        let end = byte_range.end.min(max_b).max(start);
        doc.pending_selection = Some(start..end);
        doc.scroll_to_selection = true;
        let ed_id = editor::editor_id(doc.uid);
        ctx.memory_mut(|m| m.request_focus(ed_id));
    }

    fn update_title(&mut self, ctx: &egui::Context) {
        let doc = self.doc();
        let name = doc.display_name();
        let title = format!("{}{name} - {APP_NAME}", if doc.dirty { "● " } else { "" });
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }
    }
}

impl eframe::App for MdApp {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let cpu_start = self.bench_pre_frame();
        if !self.dwm_checked {
            self.dwm_checked = true;
            if self.hwnd_raw.is_none() {
                self.hwnd_raw = winutil::extract_hwnd(frame);
            }
            if let Some(host) = &self.single_instance
                && let Some(hwnd) = self.hwnd_raw
            {
                host.set_hwnd(hwnd);
            }
            if !self.use_system_titlebar_active && !self.dwm_rounded {
                self.dwm_rounded = winutil::try_enable_rounded_corners(frame);
            }
        }
        let ctx = ui.ctx().clone();
        let ctx = &ctx;

        // 接收次实例通过命名管道发来的打开文件请求，并恢复/前置主窗口
        let mut ipc_batches = Vec::new();
        if let Some(host) = &self.single_instance {
            while let Ok(paths) = host.try_recv() {
                ipc_batches.push(paths);
            }
        }
        if !ipc_batches.is_empty() {
            for paths in ipc_batches {
                for p in paths {
                    self.open_file(p);
                }
            }
            ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(ViewportCommand::Focus);
            winutil::bring_window_to_front(frame);
        }

        // 从系统默认应用设置页切回时刷新文件关联状态；同时对所有已打开文档做轻量磁盘检查
        let cur_focused = ctx.input(|i| i.focused);
        if cur_focused && !self.was_focused && self.shot.is_none() && self.bench.is_none() {
            self.refresh_file_assoc_status();
            self.check_all_open_docs_disk(true);
        }
        self.was_focused = cur_focused;

        if let Some(rx) = &self.font_scan_rx {
            match rx.try_recv() {
                Ok(cat) => {
                    self.font_catalog = Some(cat);
                    self.font_scan_rx = None;
                    let choice = self.font_choice();
                    fonts::apply_choice(ctx, self.font_catalog.as_ref(), &choice);
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.font_catalog = Some(FontCatalog::default());
                    self.font_scan_rx = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }

        self.process_polled_jobs(ctx);
        self.poll_disk_watch(ctx);

        let theme_before_input = self.settings.theme;
        self.handle_input(ctx);
        if self.settings.theme != theme_before_input {
            *ui.style_mut() = (*ctx.global_style()).clone();
        }
        self.update_title(ctx);
        if !self.doc().is_special() {
            self.last_doc_uid = Some(self.doc().uid);
        }

        let stats_opts = self.stats_opts();
        let preview_find_sync_range = if !self.doc().is_special() {
            let doc = self.doc_mut();
            doc.hl.ensure_line_index(doc.version, &doc.text);
            let sel_chars = editor::current_cursor_and_selection_chars_cached(ctx, doc).1;
            let updated_find = doc.find.open && doc.find.ensure_updated(ctx, &doc.text, doc.version, false);
            doc.stats
                .ensure_full(ctx, &doc.text, doc.version, stats_opts, doc.last_edit_at);
            let sel_bytes = (sel_chars.start < sel_chars.end).then(|| {
                doc.hl.char_to_byte_fast(&doc.text, sel_chars.start)..doc.hl.char_to_byte_fast(&doc.text, sel_chars.end)
            });
            doc.stats
                .update_selection(&doc.text, doc.version, sel_bytes, stats_opts);
            updated_find.then(|| doc.find.current_range()).flatten()
        } else {
            None
        };
        if self.settings.mode == ViewMode::Preview
            && let Some(r) = preview_find_sync_range
        {
            self.sync_preview_to_find_match(ctx, r);
        }

        if !self.doc().is_special()
            && (self.settings.mode == ViewMode::Edit
                || (self.settings.sidebar_open && self.settings.sidebar_tab == SidebarTab::Outline))
        {
            let theme = self.settings.theme;
            let font_size = self.settings.preview_font_size;
            let line_height = self.settings.line_height;
            let para_spacing = self.settings.paragraph_spacing;
            let opts = self.parse_opts();
            let immediate = self.settings.mode != ViewMode::Edit;
            let doc = self.doc_mut();
            let pcfg = ParseConfig {
                theme,
                font_size,
                line_height,
                para_spacing,
                opts: &opts,
                immediate,
            };
            doc.ensure_parsed(ctx, &pcfg);
        }

        let (effective_root, immediate_root) = if let Some(ws) = self.settings.workspace_folder.as_deref() {
            (Some(ws), true)
        } else {
            (self.docs[self.active].base_dir(), false)
        };
        self.sidebar.sync_root_with_policy(ctx, effective_root, immediate_root);
        if self.sidebar.take_watcher_warning() {
            self.show_warn_notice("文件监听不可用，文件树不会自动刷新");
        }
        let changed_paths = self.sidebar.poll_watchers(ctx);
        self.sidebar.articles.poll(ctx);
        if self.palette.open {
            self.sync_palette_workspace(ctx);
        }
        if self.shot.is_none() && self.bench.is_none() {
            self.check_open_docs_matching_paths(&changed_paths);
            self.poll_active_doc_timer(ctx);
            self.poll_auto_backup(ctx);
        }

        if self.settings.sidebar_open {
            let win_w = ctx.content_rect().width();
            self.sidebar_width = egui::containers::panel::PanelState::load(ctx, ui.make_persistent_id("sidebar"))
                .map_or(self.sidebar_width, |s| s.size().x);
            self.sidebar_width = window_frame::clamp_sidebar_width(win_w, self.sidebar_width);
        }

        let theme_before_top = self.settings.theme;
        egui::Panel::top("top_bar")
            .exact_size(TOP_BAR_H)
            .show_separator_line(false)
            .frame(Frame::NONE)
            .show(ui, |ui| self.top_bar_ui(ui));
        if self.settings.theme != theme_before_top {
            *ui.style_mut() = (*ctx.global_style()).clone();
        }
        if !self.doc().is_special() {
            self.last_doc_uid = Some(self.doc().uid);
        }
        let ppp = ctx.pixels_per_point().max(1.0);
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        let bot_occluded_px = window_frame::bottom_frame_occluded_px(self.use_system_titlebar_active, maximized, ppp);
        let status_panel_h = STATUS_BAR_H + bot_occluded_px / ppp;
        egui::Panel::bottom("status_bar")
            .exact_size(status_panel_h)
            .show_separator_line(false)
            .frame(Frame::NONE)
            .show(ui, |ui| self.status_bar(ui, status_panel_h, bot_occluded_px));

        if self.settings.sidebar_open {
            let active_path = self.doc().path.clone();
            let doc_uid = self.doc().uid;
            let top_byte = if self.settings.mode == ViewMode::Preview {
                let top_idx = self.doc().preview.top_block_idx;
                self.doc()
                    .parsed
                    .get()
                    .and_then(|(d, _, _)| d.block_ranges.get(top_idx))
                    .map(|r| r.start)
                    .unwrap_or(0)
            } else {
                self.doc().editor_top_byte
            };
            let headings = self
                .doc()
                .parsed
                .get()
                .map(|(d, _, _)| d.headings.clone())
                .unwrap_or_default();

            let (act_opt, sb_w) = {
                let docs_ref = &self.docs;
                let collect_dirty_docs = || -> Vec<DirtyDocSnapshot> {
                    docs_ref
                        .iter()
                        .filter(|d| !d.is_special() && d.dirty)
                        .filter_map(|d| {
                            d.path.as_ref().map(|p| DirtyDocSnapshot {
                                path: winutil::clean_path(p),
                                text: d.text.clone(),
                            })
                        })
                        .collect()
                };

                self.sidebar.show(
                    ui,
                    ctx,
                    &mut self.settings.sidebar_tab,
                    active_path.as_deref(),
                    doc_uid,
                    &headings,
                    top_byte,
                    collect_dirty_docs,
                )
            };
            self.sidebar_width = sb_w;
            if let Some(act) = act_opt {
                match act {
                    SidebarAction::OpenFile(p) => self.open_file(p),
                    SidebarAction::OpenFolder => self.run_command(ctx, Command::OpenFolder),
                    SidebarAction::Renamed { old, new } => self.sync_tabs_after_rename(&old, &new),
                    SidebarAction::Deleted(p) => self.sync_tabs_after_delete(&p),
                    SidebarAction::JumpToOutline { anchor, byte_offset } => {
                        let doc = self.doc_mut();
                        doc.scroll_sync.reset();
                        doc.preview.scroll_to(anchor);
                        doc.pending_selection = Some(byte_offset..byte_offset);
                        doc.scroll_to_selection = true;
                    }
                    SidebarAction::OpenSearchMatch { path, byte_range } => {
                        let clean = winutil::clean_path(&path);
                        self.open_file(clean.clone());
                        if let Some(idx) = self.find_open_tab(&clean) {
                            self.active = idx;
                            self.pending_search_jump = None;
                            self.apply_search_jump(ctx, idx, byte_range);
                        } else if self.jobs.is_loading_file(&clean)
                            || self.is_pending_large_file_confirm(&clean)
                            || self.is_pending_decode_fallback(&clean)
                        {
                            self.pending_search_jump = Some((clean, byte_range));
                        }
                    }
                }
            }
        }

        self.editor_rect = Rect::NOTHING;
        self.preview_rect = Rect::NOTHING;

        self.central_panel_ui(ui);

        self.jobs.floating_banner_ui(ctx);
        self.notice_banner_ui(ctx);
        self.confirm_dialog(ctx);
        self.decode_fallback_dialog(ctx);
        self.large_file_confirm_dialog(ctx);
        self.utf8_save_dialog(ctx);
        self.overwrite_save_dialog(ctx);
        self.error_dialog(ctx);
        self.export_dialog_window(ctx);
        self.table_dialog_window(ctx);
        self.recovery_dialog_window(ctx);
        dialog::paint_backdrop_and_sync_layers(ctx, self.settings_open, self.shortcuts_ui.open);
        self.settings_window(ctx);
        self.shortcuts_ui.window_ui(ctx, &mut self.keymap, &mut self.error);
        self.stats_popup_window(ctx);
        self.goto_line_window(ctx);
        self.palette_ui(ctx);

        let manual_body_y = self.doc().is_manual.then(|| {
            let win_r = ctx.content_rect();
            let top = win_r.top() + TOP_BAR_H;
            let bot = (win_r.bottom() - status_panel_h).max(top);
            top..=bot
        });
        window_frame::handle_window_frame_chrome(
            ctx,
            self.use_system_titlebar_active,
            self.dwm_rounded,
            maximized,
            manual_body_y,
        );

        self.self_test_screenshot(ctx);
        self.bench_post_frame(ctx, cpu_start);
    }

    fn persist_egui_memory(&self) -> bool {
        self.shot.is_none() && self.bench.is_none()
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if self.shot.is_none() && self.bench.is_none() && !std::thread::panicking() {
            self.backup.shutdown_clean();
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        self.save_session(storage);
    }
}
