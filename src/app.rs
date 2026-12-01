//! ThunderMD 顶层应用状态、布局与统一命令分发。

use crate::backup::{self, BackupHub, DiskComparison, RecoveryItem, SnapshotJob, SnapshotMeta};
use crate::commands::Command;
use crate::dialog;
use crate::disk_watch::{
    self, DiskState, DiskWatchHub, ExternalChangeAction, ExternalFileStatus, PreSaveDecision,
};
use crate::document::{Document, ParseConfig};
use crate::editor::{self, EditorConfig};
use crate::encoding::{self, DecodedText, EncodeError, TextEncoding};
use crate::file_assoc::{self, AssocStatus};
use crate::file_io;
use crate::find::{self, FindAction};
use crate::fonts::{self, FontCatalog, FontChoice};
use crate::keymap::Keymap;
use crate::manual::{self, InsertMode, ManualAction, ManualState, ManualViewCfg, SettingDep};
use crate::markdown::{bold_family, ParseOptions};
use crate::preview::PreviewOptions;
use crate::settings::{RecentFile, Settings, SidebarTab, ViewMode};
use crate::sidebar::{SidebarAction, SidebarState};
use crate::single_instance::{self, SingleInstanceHost};
use crate::stats::{self, StatsOptions};
use crate::tabs::{self, TabAction};
use crate::theme::{
    self, DividerStyle, StatusBarStyle, ThemeId, TopBarBottomLine, CHROME, PANE_INSET, SIDEBAR_DEFAULT_W,
    STATUS_BAR_H, TOP_BAR_H,
};
use crate::welcome::{self, WelcomeAction};
use crate::window_frame::{
    self, WindowControlBtn, MANUAL_RIGHT_RESIZE_EDGE_PX, RESIZE_CORNER_PX, RESIZE_EDGE_PX,
};
use crate::winutil;
use eframe::egui::{
    self,
    text::{CCursor, CCursorRange},
    pos2, vec2, Align, Align2, CursorIcon, FontId, Frame, Margin, PointerButton, Popup, PopupCloseBehavior,
    PopupKind, Rect, RectAlign, Sense, SetOpenCommand, Stroke, StrokeKind, UiBuilder, ViewportCommand,
};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub const APP_NAME: &str = "ThunderMD";

const ASYNC_OPEN_BYTES: u64 = 2 * 1024 * 1024;
const LARGE_FILE_CONFIRM_BYTES: u64 = 20 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum OpenFileStrategy {
    Sync,
    Async,
    ConfirmThenAsync,
}

fn classify_open_size(len: u64) -> OpenFileStrategy {
    if len > LARGE_FILE_CONFIRM_BYTES {
        OpenFileStrategy::ConfirmThenAsync
    } else if len > ASYNC_OPEN_BYTES {
        OpenFileStrategy::Async
    } else {
        OpenFileStrategy::Sync
    }
}

#[derive(Clone)]
enum ConfirmAction {
    CloseTab(u64),
    CloseBatch(Vec<u64>),
    Quit,
}

enum ReadDocError {
    Io(String),
    UnrecognizedEncoding(PathBuf),
}

#[derive(Clone)]
enum AfterSaveAction {
    None,
    CloseTab(u64),
    CloseBatch(Vec<u64>),
    Quit(Vec<u64>),
}

#[derive(Clone)]
struct PendingUtf8Save {
    doc_uid: u64,
    path: PathBuf,
    encoding: TextEncoding,
    after: AfterSaveAction,
}

#[derive(Clone)]
struct PendingOverwriteSave {
    doc_uid: u64,
    path: PathBuf,
    #[allow(dead_code)]
    disk: DiskState,
    after: AfterSaveAction,
}

struct ShotRunner {
    path: PathBuf,
    frames: u32,
    commands: Vec<String>,
    ran_commands: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BenchMode {
    Typing,
    Idle,
}

impl BenchMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Typing => "typing",
            Self::Idle => "idle",
        }
    }
}

struct BenchRunner {
    mode: BenchMode,
    frame: u32,
    last_frame_start: Option<Instant>,
    cpu_ms: Vec<f64>,
    wall_ms: Vec<f64>,
    out_path: Option<PathBuf>,
}

impl BenchRunner {
    fn new(mode: BenchMode, out_path: Option<PathBuf>) -> Self {
        Self {
            mode,
            frame: 0,
            last_frame_start: None,
            cpu_ms: Vec::with_capacity(200),
            wall_ms: Vec::with_capacity(200),
            out_path,
        }
    }
}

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
    sidebar: SidebarState,
    jobs: crate::jobs::JobHub,
    export_dialog_open: bool,
    shortcuts_ui: crate::shortcuts_ui::ShortcutsUiState,
    manual: ManualState,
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
        egui_extras::install_image_loaders(&cc.egui_ctx);
        cc.egui_ctx.options_mut(|o| {
            o.zoom_with_keyboard = false;
            o.quit_shortcuts.clear();
        });

        let bench_out = winutil::app_env_os("BENCH_OUT").map(PathBuf::from);
        let test_cmds: Vec<String> = winutil::app_env("TEST_COMMANDS")
            .map(|s| s.split(';').map(str::trim).filter(|c| !c.is_empty()).map(str::to_string).collect())
            .unwrap_or_default();

        let mut settings: Settings =
            cc.storage.and_then(|s| eframe::get_value(s, eframe::APP_KEY)).unwrap_or_default();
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
        let dwm_rounded = if use_system_titlebar { true } else { winutil::try_enable_rounded_corners(cc) };
        let test_hover_btn = winutil::app_env("TEST_HOVER").and_then(|s| WindowControlBtn::from_env_str(&s));
        let test_unfocused = winutil::app_env("TEST_UNFOCUSED").as_deref() == Some("1");
        let shot = shot_path.map(|path| ShotRunner { path, frames: 0, commands: test_cmds, ran_commands: false });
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
            sidebar: SidebarState::default(),
            jobs: crate::jobs::JobHub::default(),
            export_dialog_open: false,
            shortcuts_ui: crate::shortcuts_ui::ShortcutsUiState::default(),
            manual: ManualState::default(),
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
            let bench_doc = if let Some(path) = winutil::app_env_os("BENCH_FILE").map(PathBuf::from)
                && let Ok(doc) = Self::read_doc_from_disk(&path)
            {
                doc
            } else if winutil::app_env("BENCH_DOC").as_deref() == Some("10k") {
                Document::from_file(PathBuf::from("bench_10k.md"), build_10k_rich_bench_doc(None))
            } else {
                Document::from_file(PathBuf::from("bench_100k.md"), build_100k_bench_doc())
            };
            app.docs.push(bench_doc);
            app.active = 0;
            if let Some(q) = winutil::app_env("FIND_QUERY") {
                let doc = &mut app.docs[0];
                doc.find.query = q;
                doc.find.open = true;
                if winutil::app_env_os("FIND_REGEX").is_some() {
                    doc.find.use_regex = true;
                }
                if winutil::app_env_os("FIND_REPLACE").is_some() {
                    doc.find.show_replace = true;
                }
            }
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
            let paths = app.settings.session_paths.clone();
            let saved_active = app.settings.session_active;
            let restore_manual = app.settings.session_manual_open;
            let manual_active = app.settings.session_manual_active;
            for p in paths {
                if p.is_file() {
                    app.open_file_silent(p);
                }
            }
            if !app.docs.is_empty() {
                app.active = saved_active.min(app.docs.len() - 1);
                app.last_doc_uid = Some(app.docs[app.active].uid);
            }
            if restore_manual {
                app.manual.ensure_loaded();
                app.docs.push(Document::new_manual());
                if manual_active || app.docs.len() == 1 {
                    app.active = app.docs.len() - 1;
                    app.manual.focus_search = true;
                }
            }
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
        if !is_test
            && !bench_active
            && let Some(backup_dir) = app.backup.backup_dir().map(Path::to_path_buf)
        {
            app.recovery_items =
                backup::scan_crash_snapshots(&backup_dir, app.backup.pid(), app.backup.session_id());
            app.recovery_dialog_open = !app.recovery_items.is_empty();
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
        ParseOptions { sup_sub: self.settings.sup_sub, front_matter: self.settings.front_matter }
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
        self.notice = Some((NoticeKind::Success, msg.into(), Instant::now() + Duration::from_secs(4)));
    }

    fn show_warn_notice(&mut self, msg: impl Into<String>) {
        self.notice = Some((NoticeKind::Warn, msg.into(), Instant::now() + Duration::from_secs(6)));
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
        if self.settings.single_instance && self.single_instance.is_none() && self.shot.is_none() && self.bench.is_none() {
            self.single_instance = single_instance::try_claim_host_runtime(ctx.clone(), self.hwnd_raw);
        }
    }

    fn notice_banner_ui(&mut self, ctx: &egui::Context) {
        if self.jobs.has_banner() {
            return;
        }
        let Some((kind, msg, deadline)) = self.notice.clone() else {
            return;
        };
        let now = Instant::now();
        if now >= deadline {
            self.notice = None;
            return;
        }
        ctx.request_repaint_after(deadline.saturating_duration_since(now));
        let spec = theme::current(ctx);
        let (icon, col) = match kind {
            NoticeKind::Success => ("✓", spec.semantic.success),
            NoticeKind::Warn => ("⚠", spec.semantic.warn),
        };
        let mut dismiss = false;
        egui::Area::new(egui::Id::unique("thundermd_notice_banner"))
            .anchor(Align2::RIGHT_BOTTOM, [-14.0, -(STATUS_BAR_H + 10.0)])
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(spec.popup_bg)
                    .stroke(Stroke::new(1.0, spec.border))
                    .shadow(spec.popup_shadow)
                    .corner_radius(8)
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new(format!("{icon} {msg}")).strong().color(col));
                            if ui.small_button("×").on_hover_text("关闭提示").clicked() {
                                dismiss = true;
                            }
                        });
                    });
            });
        if dismiss {
            self.notice = None;
        }
    }

    // ---------- 文件与标签操作 ----------

    fn read_decoded_with_state(path: &Path) -> Result<(DecodedText, DiskState), ReadDocError> {
        let meta = std::fs::metadata(path)
            .map_err(|e| ReadDocError::Io(format!("无法打开文件：{}\n{e}", path.display())))?;
        let mut mtime = meta.modified().ok();
        let bytes = std::fs::read(path)
            .map_err(|e| ReadDocError::Io(format!("无法打开文件：{}\n{e}", path.display())))?;
        if bytes.len() as u64 != meta.len()
            && let Ok(m2) = std::fs::metadata(path)
        {
            mtime = m2.modified().ok();
        }
        let disk_state = disk_watch::disk_state_from_parts(mtime, &bytes);
        let clean = winutil::clean_path(path);
        match encoding::decode_text_bytes(&bytes) {
            Ok(decoded) => Ok((decoded, disk_state)),
            Err(_) => Err(ReadDocError::UnrecognizedEncoding(clean)),
        }
    }

    fn read_lossy_utf8_with_state(path: &Path) -> Result<(DecodedText, DiskState), ReadDocError> {
        let meta = std::fs::metadata(path)
            .map_err(|e| ReadDocError::Io(format!("无法打开文件：{}\n{e}", path.display())))?;
        let mut mtime = meta.modified().ok();
        let bytes = std::fs::read(path)
            .map_err(|e| ReadDocError::Io(format!("无法打开文件：{}\n{e}", path.display())))?;
        if bytes.len() as u64 != meta.len()
            && let Ok(m2) = std::fs::metadata(path)
        {
            mtime = m2.modified().ok();
        }
        let disk_state = disk_watch::disk_state_from_parts(mtime, &bytes);
        let decoded = encoding::decode_lossy_utf8(&bytes);
        Ok((decoded, disk_state))
    }

    fn read_doc_from_disk(path: &Path) -> Result<Document, ReadDocError> {
        let clean = winutil::clean_path(path);
        let (decoded, disk_state) = Self::read_decoded_with_state(&clean)?;
        Ok(Document::from_decoded_with_state(clean, decoded, disk_state))
    }

    fn queue_decode_fallback(&mut self, p: PathBuf) {
        if !self
            .pending_decode_fallback
            .iter()
            .any(|q| crate::sidebar::files::paths_eq(q, &p))
        {
            self.pending_decode_fallback.push_back(p);
        }
    }

    fn queue_large_file_confirm(&mut self, p: PathBuf, len: u64) {
        if !self
            .pending_large_file_confirm
            .iter()
            .any(|(q, _)| crate::sidebar::files::paths_eq(q, &p))
        {
            self.pending_large_file_confirm.push_back((p, len));
        }
    }

    fn spawn_open_file_async(&mut self, clean: PathBuf, silent: bool, lossy_utf8: bool) {
        if self.jobs.is_loading_file(&clean) {
            return;
        }
        let path_for_work = clean.clone();
        self.jobs.spawn_file_load(self.ctx.clone(), clean, silent, move || {
            let res = if lossy_utf8 {
                Self::read_lossy_utf8_with_state(&path_for_work)
            } else {
                Self::read_decoded_with_state(&path_for_work)
            };
            res.map_err(|e| match e {
                ReadDocError::Io(msg) => crate::jobs::FileLoadError::Io(msg),
                ReadDocError::UnrecognizedEncoding(p) => crate::jobs::FileLoadError::UnrecognizedEncoding(p),
            })
        });
    }

    fn open_file_silent(&mut self, path: PathBuf) {
        let clean = winutil::clean_path(&path);
        if let Some(idx) = self.find_open_tab(&clean) {
            self.active = idx;
            self.settings.ensure_recent_seeded(&clean);
            self.enqueue_doc_disk_check(idx, true);
            return;
        }
        let Ok(meta) = std::fs::metadata(&clean) else {
            return;
        };
        match classify_open_size(meta.len()) {
            OpenFileStrategy::Sync => {
                if let Ok(doc) = Self::read_doc_from_disk(&clean) {
                    self.settings.ensure_recent_seeded(&clean);
                    self.push_or_activate_doc(doc);
                }
            }
            OpenFileStrategy::Async => self.spawn_open_file_async(clean, true, false),
            OpenFileStrategy::ConfirmThenAsync => self.queue_large_file_confirm(clean, meta.len()),
        }
    }

    pub fn open_file(&mut self, path: PathBuf) {
        let clean = winutil::clean_path(&path);
        if let Some(idx) = self.find_open_tab(&clean) {
            self.active = idx;
            self.settings.record_recent_file(&clean);
            self.enqueue_doc_disk_check(idx, true);
            return;
        }
        if self.jobs.is_loading_file(&clean) {
            return;
        }
        let meta = match std::fs::metadata(&clean) {
            Ok(m) => m,
            Err(e) => {
                self.error = Some(format!("无法打开文件：{}\n{e}", clean.display()));
                return;
            }
        };
        match classify_open_size(meta.len()) {
            OpenFileStrategy::Sync => match Self::read_doc_from_disk(&clean) {
                Ok(doc) => {
                    self.settings.record_recent_file(&clean);
                    self.push_or_activate_doc(doc);
                }
                Err(ReadDocError::Io(msg)) => self.error = Some(msg),
                Err(ReadDocError::UnrecognizedEncoding(p)) => self.queue_decode_fallback(p),
            },
            OpenFileStrategy::Async => self.spawn_open_file_async(clean, false, false),
            OpenFileStrategy::ConfirmThenAsync => self.queue_large_file_confirm(clean, meta.len()),
        }
    }

    fn open_file_lossy_utf8(&mut self, path: PathBuf) {
        let clean = winutil::clean_path(&path);
        if let Some(idx) = self.find_open_tab(&clean) {
            self.active = idx;
            self.settings.record_recent_file(&clean);
            self.enqueue_doc_disk_check(idx, true);
            return;
        }
        let len = std::fs::metadata(&clean).map(|m| m.len()).unwrap_or(0);
        if len > ASYNC_OPEN_BYTES {
            self.spawn_open_file_async(clean, false, true);
            return;
        }
        match Self::read_lossy_utf8_with_state(&clean) {
            Ok((decoded, disk_state)) => {
                let doc = Document::from_decoded_with_state(clean.clone(), decoded, disk_state);
                self.settings.record_recent_file(&clean);
                self.push_or_activate_doc(doc);
            }
            Err(ReadDocError::Io(msg)) => self.error = Some(msg),
            Err(ReadDocError::UnrecognizedEncoding(_)) => {}
        }
    }

    fn find_open_tab(&self, clean: &Path) -> Option<usize> {
        let target = clean.to_string_lossy().to_ascii_lowercase();
        self.docs.iter().position(|d| {
            d.path.as_ref().is_some_and(|p| p.to_string_lossy().to_ascii_lowercase() == target)
        })
    }

    fn push_or_activate_doc(&mut self, doc: Document) {
        if let Some(p) = &doc.path
            && let Some(idx) = self.find_open_tab(p)
        {
            self.active = idx;
            return;
        }
        if !self.docs.is_empty() && self.docs[self.active].can_reuse_as_blank() {
            self.docs[self.active] = doc;
        } else {
            self.docs.push(doc);
            self.active = self.docs.len() - 1;
        }
    }

    fn open_dialog(&mut self) {
        let picked = rfd::FileDialog::new()
            .add_filter("Markdown", &["md", "markdown", "mdown", "txt"])
            .add_filter("所有文件", &["*"])
            .pick_files();
        if let Some(paths) = picked {
            for p in paths {
                self.open_file(p);
            }
        }
    }

    fn new_tab(&mut self, ctx: &egui::Context) {
        if !self.docs.is_empty() && self.docs[self.active].is_welcome {
            self.docs[self.active] = Document::new_empty();
        } else {
            self.docs.push(Document::new_empty());
            self.active = self.docs.len() - 1;
        }
        if self.settings.mode != ViewMode::Preview {
            let ed_id = editor::editor_id(self.docs[self.active].uid);
            ctx.memory_mut(|m| m.request_focus(ed_id));
        }
    }

    fn save_doc(&mut self, idx: usize) -> bool {
        self.save_doc_with_continuation(idx, AfterSaveAction::None)
    }

    fn save_doc_with_continuation(&mut self, idx: usize, after: AfterSaveAction) -> bool {
        if self.docs.get(idx).is_none_or(|d| d.is_special()) {
            return false;
        }
        if let Some(path) = self.docs[idx].path.clone() {
            self.write_doc_inner(idx, path, after, true)
        } else {
            self.save_doc_as_with_continuation(idx, after)
        }
    }

    fn save_doc_as(&mut self, idx: usize) -> bool {
        self.save_doc_as_with_continuation(idx, AfterSaveAction::None)
    }

    fn save_doc_as_with_continuation(&mut self, idx: usize, after: AfterSaveAction) -> bool {
        if self.docs.get(idx).is_none_or(|d| d.is_special()) {
            return false;
        }
        let name = self.docs[idx]
            .path
            .as_deref()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
            .or_else(|| self.docs[idx].title_hint.as_ref().map(|t| format!("{t}.md")))
            .unwrap_or_else(|| "未命名.md".into());
        let picked = rfd::FileDialog::new()
            .add_filter("Markdown", &["md", "markdown"])
            .add_filter("所有文件", &["*"])
            .set_file_name(name)
            .save_file();
        match picked {
            Some(p) => self.write_doc_inner(idx, winutil::clean_path(&p), after, false),
            None => false,
        }
    }

    fn write_doc(&mut self, idx: usize, path: PathBuf) -> bool {
        self.write_doc_inner(idx, path, AfterSaveAction::None, false)
    }

    fn write_doc_inner(
        &mut self,
        idx: usize,
        path: PathBuf,
        after: AfterSaveAction,
        check_external: bool,
    ) -> bool {
        if check_external {
            match disk_watch::probe_file_for_pre_save(&path, self.docs[idx].disk_state.as_ref()) {
                PreSaveDecision::ConfirmOverwrite(disk) => {
                    self.docs[idx].external_status = ExternalFileStatus::Modified { disk };
                    self.pending_overwrite_save = Some(PendingOverwriteSave {
                        doc_uid: self.docs[idx].uid,
                        path,
                        disk,
                        after,
                    });
                    return false;
                }
                PreSaveDecision::Proceed { recreate_deleted } => {
                    if recreate_deleted
                        && let Some(parent) = path.parent()
                        && !parent.as_os_str().is_empty()
                    {
                        let _ = std::fs::create_dir_all(parent);
                    }
                }
            }
        }

        let rebased = self.docs[idx]
            .base_dir_hint
            .as_deref()
            .zip(path.parent())
            .map(|(old_base, new_base)| crate::import::rewrite_relative_image_paths(&self.docs[idx].text, old_base, new_base));
        let new_base = path.parent().filter(|p| !p.as_os_str().is_empty());
        let migration = new_base.map(|dir| {
            let after_rebase = rebased.as_deref().unwrap_or(&self.docs[idx].text);
            crate::assets::migrate_temp_assets_default(after_rebase, dir)
        });
        let (bytes_res, next_text, migrated_pairs, failed_assets) = {
            let effective_text = migration
                .as_ref()
                .map(|m| m.text.as_str())
                .or(rebased.as_deref())
                .unwrap_or(&self.docs[idx].text);
            let res = encoding::encode_text_bytes(
                effective_text,
                self.docs[idx].encoding,
                self.docs[idx].has_bom,
                self.docs[idx].line_ending,
            );
            let (migrated_pairs, failed_assets, mig_text) = match migration {
                Some(m) => (m.migrated, m.failed, Some(m.text)),
                None => (Vec::new(), Vec::new(), None),
            };
            (res, mig_text.or(rebased), migrated_pairs, failed_assets)
        };

        let bytes = match bytes_res {
            Ok(b) => b,
            Err(EncodeError::Unmappable { encoding }) => {
                if let Some(dir) = new_base
                    && !migrated_pairs.is_empty()
                {
                    crate::assets::rollback_migrated_assets(&migrated_pairs, dir);
                }
                self.pending_utf8_save = Some(PendingUtf8Save {
                    doc_uid: self.docs[idx].uid,
                    path,
                    encoding,
                    after,
                });
                return false;
            }
        };

        match file_io::atomic_write(&path, &bytes) {
            Ok(()) => {
                self.docs[idx].base_dir_hint = None;
                if let Some(new_text) = next_text
                    && new_text != self.docs[idx].text
                {
                    self.docs[idx].text = new_text;
                    self.docs[idx].bump_version();
                    self.docs[idx].find.invalidate();
                }
                self.settings.record_recent_file(&path);
                let new_state = disk_watch::disk_state_after_write(&path, &bytes);
                let saved_uid = self.docs[idx].uid;
                self.docs[idx].path = Some(path);
                self.docs[idx].title_hint = None;
                self.docs[idx].mark_saved();
                self.docs[idx].last_backed_up_version = None;
                self.docs[idx].disk_state = Some(new_state);
                self.docs[idx].external_status = ExternalFileStatus::Synced;
                self.docs[idx].deleted_banner_dismissed = false;
                self.backup.enqueue_delete(saved_uid);
                if let Some(warn) = crate::assets::format_migration_warning(&failed_assets) {
                    self.show_warn_notice(warn);
                }
                true
            }
            Err(e) => {
                if let Some(dir) = new_base
                    && !migrated_pairs.is_empty()
                {
                    crate::assets::rollback_migrated_assets(&migrated_pairs, dir);
                }
                self.error = Some(format!("保存失败：{}\n{e}", path.display()));
                false
            }
        }
    }

    fn finish_after_save(&mut self, ctx: &egui::Context, after: AfterSaveAction) {
        match after {
            AfterSaveAction::None => {}
            AfterSaveAction::CloseTab(uid) => {
                if let Some(cur) = self.idx_by_uid(uid) {
                    self.force_close_idx(cur);
                }
            }
            AfterSaveAction::CloseBatch(uids) => {
                if let Some((&first, rest)) = uids.split_first() {
                    if let Some(cur) = self.idx_by_uid(first) {
                        self.force_close_idx(cur);
                    }
                    self.save_and_close_batch(rest);
                }
            }
            AfterSaveAction::Quit(uids) => {
                if let Some((_, rest)) = uids.split_first() {
                    self.save_and_quit(ctx, rest);
                }
            }
        }
    }

    fn reload_doc_from_disk(
        &mut self,
        ctx: &egui::Context,
        idx: usize,
        preloaded: Option<(DecodedText, DiskState)>,
        show_toast: bool,
    ) -> bool {
        let Some(path) = self.docs.get(idx).and_then(|d| d.path.clone()) else {
            return false;
        };
        let (decoded, disk_state) = match preloaded {
            Some(pair) => pair,
            None => match Self::read_decoded_with_state(&path) {
                Ok(pair) => pair,
                Err(ReadDocError::Io(msg)) => {
                    self.error = Some(msg);
                    return false;
                }
                Err(ReadDocError::UnrecognizedEncoding(p)) => {
                    self.error = Some(format!(
                        "重新加载失败：无法识别文件「{}」的编码（既不是 UTF-8 / UTF-16，也不是 GBK）。",
                        p.display()
                    ));
                    return false;
                }
            },
        };

        let prev_cursor_byte = editor::current_cursor_byte(ctx, &self.docs[idx]);
        let prev_top_byte = self.docs[idx].editor_top_byte;
        let doc = &mut self.docs[idx];
        let clamped_cursor = disk_watch::clamp_byte_offset(&decoded.text, prev_cursor_byte);
        let clamped_top = disk_watch::clamp_byte_offset(&decoded.text, prev_top_byte);

        doc.text = decoded.text;
        doc.encoding = decoded.encoding;
        doc.has_bom = decoded.has_bom;
        doc.line_ending = decoded.line_ending;
        doc.mark_saved();
        doc.last_backed_up_version = None;
        doc.disk_state = Some(disk_state);
        doc.external_status = ExternalFileStatus::Synced;
        doc.deleted_banner_dismissed = false;
        doc.bump_version();
        doc.find.invalidate();
        doc.pending_selection = Some(clamped_cursor..clamped_cursor);
        doc.scroll_to_selection = false;
        doc.editor_top_byte = clamped_top;
        let reloaded_uid = doc.uid;
        self.backup.enqueue_delete(reloaded_uid);

        if show_toast {
            let msg = if idx == self.active {
                "已从磁盘重新加载".to_string()
            } else {
                format!("「{}」已从磁盘重新加载", self.docs[idx].display_name())
            };
            self.show_notice(msg);
        }
        true
    }

    fn enqueue_doc_disk_check(&mut self, idx: usize, metadata_only_fast_path: bool) {
        let Some(doc) = self.docs.get(idx) else { return };
        if doc.is_special() {
            return;
        }
        let (Some(path), Some(recorded)) = (doc.path.clone(), doc.disk_state) else {
            return;
        };
        self.disk_watch.enqueue(disk_watch::CheckRequest {
            doc_uid: doc.uid,
            path,
            recorded,
            metadata_only_fast_path,
            decode_on_modify: !doc.dirty && self.settings.auto_reload_external,
        });
    }

    fn check_all_open_docs_disk(&mut self, metadata_only_fast_path: bool) {
        for idx in 0..self.docs.len() {
            self.enqueue_doc_disk_check(idx, metadata_only_fast_path);
        }
    }

    fn check_open_docs_matching_paths(&mut self, changed_paths: &[PathBuf]) {
        if changed_paths.is_empty() {
            return;
        }
        let cleaned: Vec<PathBuf> = changed_paths.iter().map(|p| winutil::clean_path(p)).collect();
        for idx in 0..self.docs.len() {
            let matches = self.docs[idx]
                .path
                .as_ref()
                .is_some_and(|dp| cleaned.iter().any(|cp| crate::sidebar::files::paths_eq(dp, cp)));
            if matches {
                self.enqueue_doc_disk_check(idx, false);
            }
        }
    }

    fn poll_active_doc_timer(&mut self, ctx: &egui::Context) {
        let active_has_disk = !self.doc().is_special()
            && self.doc().path.is_some()
            && self.doc().disk_state.is_some();
        if !active_has_disk {
            return;
        }
        let interval = Duration::from_secs(3);
        let elapsed = self.last_disk_poll.elapsed();
        if elapsed >= interval {
            self.last_disk_poll = Instant::now();
            self.enqueue_doc_disk_check(self.active, true);
            ctx.request_repaint_after(interval);
        } else {
            ctx.request_repaint_after(interval - elapsed);
        }
    }

    fn poll_disk_watch(&mut self, ctx: &egui::Context) {
        let (outcomes, rechecks) = self.disk_watch.poll();
        for outcome in outcomes {
            let Some(idx) = self.idx_by_uid(outcome.doc_uid) else { continue };
            let same_path = self.docs[idx]
                .path
                .as_ref()
                .is_some_and(|p| crate::sidebar::files::paths_eq(p, &outcome.path));
            if !same_path || self.docs[idx].disk_state != Some(outcome.checked_against) {
                continue;
            }
            let dirty = self.docs[idx].dirty;
            let auto_reload = self.settings.auto_reload_external;
            match disk_watch::decide_external_change(outcome.probe, dirty, auto_reload) {
                ExternalChangeAction::None {
                    refreshed_state,
                    clear_external_status,
                } => {
                    if let Some(st) = refreshed_state {
                        self.docs[idx].disk_state = Some(st);
                    }
                    if clear_external_status
                        && !matches!(self.docs[idx].external_status, ExternalFileStatus::Synced)
                    {
                        self.docs[idx].external_status = ExternalFileStatus::Synced;
                        self.docs[idx].deleted_banner_dismissed = false;
                    }
                }
                ExternalChangeAction::AutoReload(disk) => match outcome.decoded {
                    Some(Ok(decoded)) => {
                        self.reload_doc_from_disk(ctx, idx, Some((decoded, disk)), true);
                    }
                    Some(Err(_)) => {
                        self.docs[idx].external_status = ExternalFileStatus::Modified { disk };
                    }
                    None => {
                        self.reload_doc_from_disk(ctx, idx, None, true);
                    }
                },
                ExternalChangeAction::PromptConflict(disk) => {
                    self.docs[idx].external_status = ExternalFileStatus::Modified { disk };
                }
                ExternalChangeAction::MarkDeleted => {
                    self.docs[idx].external_status = ExternalFileStatus::Deleted;
                }
            }
        }
        for (uid, meta_only) in rechecks {
            if let Some(idx) = self.idx_by_uid(uid) {
                self.enqueue_doc_disk_check(idx, meta_only);
            }
        }
    }

    fn poll_auto_backup(&mut self, ctx: &egui::Context) {
        for doc in &mut self.docs {
            if !doc.dirty && doc.last_backed_up_version.is_some() {
                doc.last_backed_up_version = None;
                self.backup.enqueue_delete(doc.uid);
            }
        }

        let interval_secs = self.settings.auto_backup_interval_secs;
        if interval_secs == 0 {
            self.backup_timer_start = None;
            return;
        }

        let has_pending = self
            .docs
            .iter()
            .any(|d| !d.is_special() && d.dirty && d.last_backed_up_version != Some(d.version));
        if !has_pending {
            self.backup_timer_start = None;
            return;
        }

        let interval = Duration::from_secs(u64::from(interval_secs));
        let start = *self.backup_timer_start.get_or_insert_with(Instant::now);
        let elapsed = start.elapsed();
        if elapsed < interval {
            ctx.request_repaint_after(interval - elapsed);
            return;
        }

        self.backup_timer_start = None;
        let now_unix = Settings::now_unix_secs();
        let pid = self.backup.pid();
        let session_id = self.backup.session_id();
        for doc in &mut self.docs {
            if !doc.is_special() && doc.dirty && doc.last_backed_up_version != Some(doc.version) {
                let meta = SnapshotMeta {
                    uid: doc.uid,
                    session_id,
                    path: doc.path.clone(),
                    title: doc.display_name(),
                    encoding: doc.encoding,
                    has_bom: doc.has_bom,
                    line_ending: doc.line_ending,
                    timestamp_unix: now_unix,
                    pid,
                };
                self.backup.enqueue_write(SnapshotJob { meta, text: doc.text.clone() });
                doc.last_backed_up_version = Some(doc.version);
            }
        }
    }

    fn restore_recovery_item(&mut self, item: RecoveryItem) {
        backup::delete_snapshot_files(&item.content_path, &item.meta_path);

        let existing_path = item.meta.path.as_ref().filter(|p| p.is_file()).cloned();
        let (target_path, disk_state) = if let Some(ref p) = existing_path {
            let clean = winutil::clean_path(p);
            let ds = match std::fs::metadata(&clean).and_then(|m| std::fs::read(&clean).map(|b| (m.modified().ok(), b))) {
                Ok((mtime, bytes)) => Some(disk_watch::disk_state_from_parts(mtime, &bytes)),
                Err(_) => None,
            };
            (Some(clean), ds)
        } else {
            (None, None)
        };

        let title_hint = if target_path.is_some() {
            None
        } else if item.meta.path.is_some() {
            // 原路径在磁盘上已不存在时，作为未命名文档打开
            None
        } else {
            Some(item.meta.title.clone()).filter(|t| !t.trim().is_empty() && t != "未命名")
        };

        let mut doc = Document::from_recovered(
            target_path.clone(),
            title_hint,
            item.text,
            item.meta.encoding,
            item.meta.has_bom,
            item.meta.line_ending,
            disk_state,
        );

        let backup_job = (self.settings.auto_backup_interval_secs > 0).then(|| {
            let meta = SnapshotMeta {
                uid: doc.uid,
                session_id: self.backup.session_id(),
                path: doc.path.clone(),
                title: doc.display_name(),
                encoding: doc.encoding,
                has_bom: doc.has_bom,
                line_ending: doc.line_ending,
                timestamp_unix: Settings::now_unix_secs(),
                pid: self.backup.pid(),
            };
            doc.last_backed_up_version = Some(doc.version);
            SnapshotJob { meta, text: doc.text.clone() }
        });

        if let Some(ref p) = target_path
            && let Some(existing_idx) = self.find_open_tab(p)
            && !self.docs[existing_idx].dirty
        {
            self.docs[existing_idx] = doc;
            self.active = existing_idx;
        } else if !self.docs.is_empty() && self.docs[self.active].can_reuse_as_blank() {
            self.docs[self.active] = doc;
        } else {
            self.docs.push(doc);
            self.active = self.docs.len() - 1;
        }

        if let Some(job) = backup_job {
            self.backup.enqueue_write(job);
        }
    }

    fn request_close_tab(&mut self, idx: usize) {
        if idx >= self.docs.len() {
            return;
        }
        if self.docs[idx].dirty {
            self.confirm = Some(ConfirmAction::CloseTab(self.docs[idx].uid));
        } else {
            self.force_close_idx(idx);
        }
    }

    fn request_close_batch(&mut self, indices: Vec<usize>) {
        let mut dirty_uids = Vec::new();
        let mut clean_uids = Vec::new();
        for idx in indices {
            if let Some(d) = self.docs.get(idx) {
                if d.dirty {
                    dirty_uids.push(d.uid);
                } else {
                    clean_uids.push(d.uid);
                }
            }
        }
        for uid in clean_uids {
            if let Some(idx) = self.idx_by_uid(uid) {
                self.force_close_idx(idx);
            }
        }
        if !dirty_uids.is_empty() {
            self.confirm = Some(ConfirmAction::CloseBatch(dirty_uids));
        }
    }

    fn force_close_idx(&mut self, idx: usize) {
        if idx >= self.docs.len() {
            return;
        }
        let removed = self.docs.remove(idx);
        self.backup.enqueue_delete(removed.uid);
        if let Some(p) = removed.path {
            self.closed_stack.push(p);
        }
        if self.docs.is_empty() {
            if removed.is_welcome {
                self.docs.push(Document::new_empty());
            } else {
                self.docs.push(Document::new_welcome());
            }
            self.active = 0;
        } else if self.active >= self.docs.len() {
            self.active = self.docs.len() - 1;
        } else if idx < self.active {
            self.active -= 1;
        }
    }

    fn reopen_closed_tab(&mut self) {
        while let Some(path) = self.closed_stack.pop() {
            if path.is_file() {
                self.open_file(path);
                return;
            }
        }
    }

    fn sync_tabs_after_rename(&mut self, old: &Path, new: &Path) {
        let old_clean = winutil::clean_path(old);
        let new_clean = winutil::clean_path(new);
        self.settings.rename_recent(&old_clean, &new_clean);
        for d in &mut self.docs {
            if let Some(p) = &d.path {
                if crate::sidebar::files::paths_eq(p, &old_clean) {
                    d.path = Some(new_clean.clone());
                    if matches!(d.external_status, ExternalFileStatus::Deleted) {
                        d.external_status = ExternalFileStatus::Synced;
                        d.deleted_banner_dismissed = false;
                    }
                    if d.dirty {
                        d.bump_version();
                    }
                } else if let Ok(rel) = p.strip_prefix(&old_clean) {
                    d.path = Some(new_clean.join(rel));
                    if matches!(d.external_status, ExternalFileStatus::Deleted) {
                        d.external_status = ExternalFileStatus::Synced;
                        d.deleted_banner_dismissed = false;
                    }
                    if d.dirty {
                        d.bump_version();
                    }
                }
            }
        }
    }

    fn sync_tabs_after_delete(&mut self, deleted: &Path) {
        let del_clean = winutil::clean_path(deleted);
        self.settings.delete_recent_prefix(&del_clean);
        let mut to_close = Vec::new();
        for (i, d) in self.docs.iter_mut().enumerate() {
            let affected = d.path.as_ref().is_some_and(|p| {
                crate::sidebar::files::paths_eq(p, &del_clean)
                    || crate::sidebar::files::path_starts_with_ci(p, &del_clean)
            });
            if affected {
                if d.dirty {
                    d.path = None;
                    d.disk_state = None;
                    d.external_status = ExternalFileStatus::Synced;
                    d.deleted_banner_dismissed = false;
                    d.mark_dirty_unmatched();
                    d.bump_version();
                } else {
                    to_close.push(i);
                }
            }
        }
        for idx in to_close.into_iter().rev() {
            let removed = self.docs.remove(idx);
            self.backup.enqueue_delete(removed.uid);
            if self.docs.is_empty() {
                self.docs.push(Document::new_welcome());
                self.active = 0;
            } else if self.active >= self.docs.len() {
                self.active = self.docs.len() - 1;
            } else if idx < self.active {
                self.active -= 1;
            }
        }
    }

    fn move_tab(&mut self, from: usize, to: usize) {
        if from >= self.docs.len() || to >= self.docs.len() || from == to {
            return;
        }
        let active_uid = self.docs[self.active].uid;
        let doc = self.docs.remove(from);
        self.docs.insert(to, doc);
        if let Some(new_active) = self.idx_by_uid(active_uid) {
            self.active = new_active;
        }
    }

    fn request_quit(&mut self, ctx: &egui::Context) {
        if self.docs.iter().any(|d| d.dirty) {
            self.confirm = Some(ConfirmAction::Quit);
        } else {
            self.allow_close = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn set_theme(&mut self, ctx: &egui::Context, id: ThemeId) {
        self.settings.theme = id;
        if id.is_dark() {
            self.settings.dark_theme = id;
        } else {
            self.settings.light_theme = id;
        }
        theme::apply(ctx, id);
        ctx.request_repaint();
    }

    fn toggle_day_night(&mut self, ctx: &egui::Context) {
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
            let cfg = ParseConfig { theme, font_size, line_height, para_spacing, opts: &opts, immediate: true };
            doc.ensure_parsed(ctx, &cfg);
            if let Some((parsed, _, _)) = doc.parsed.get() {
                let block_idx = parsed
                    .block_ranges
                    .iter()
                    .rposition(|r| r.start <= cur_byte)
                    .unwrap_or(0);
                doc.preview.scroll_to_block(block_idx);
            }
            let prev = doc.view_before_source.take().unwrap_or(ViewMode::Split);
            self.settings.mode = prev;
        } else {
            let line_height = self.settings.line_height;
            let para_spacing = self.settings.paragraph_spacing;
            let doc = self.doc_mut();
            let cfg = ParseConfig { theme, font_size, line_height, para_spacing, opts: &opts, immediate: true };
            doc.ensure_parsed(ctx, &cfg);
            let top_idx = doc.preview.top_block_idx;
            if let Some((parsed, _, _)) = doc.parsed.get()
                && let Some(r) = parsed.block_ranges.get(top_idx)
            {
                doc.pending_selection = Some(r.start..r.start);
                doc.scroll_to_selection = true;
            }
            doc.view_before_source = Some(cur_mode);
            self.settings.mode = ViewMode::Edit;
        }
    }

    fn open_find(&mut self, ctx: &egui::Context, replace: bool) {
        if self.settings.mode == ViewMode::Preview {
            self.settings.mode = ViewMode::Split;
        }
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
    }

    fn step_find(&mut self, ctx: &egui::Context, forward: bool) {
        if self.settings.mode == ViewMode::Preview {
            self.settings.mode = ViewMode::Split;
        }
        let doc = self.doc_mut();
        if !doc.find.open {
            doc.find.open = true;
            doc.find.focus_query = true;
            doc.find.ensure_updated(ctx, &doc.text, doc.version, true);
            return;
        }
        doc.find.ensure_updated(ctx, &doc.text, doc.version, true);
        if let Some(r) = doc.find.step(forward) {
            doc.pending_selection = Some(r);
            doc.scroll_to_selection = true;
        }
    }

    fn replace_current(&mut self, ctx: &egui::Context) {
        let doc = self.doc_mut();
        doc.find.ensure_updated(ctx, &doc.text, doc.version, true);
        let Some(range) = doc.find.current_range() else { return };
        let spec = doc.find.spec();
        let rep = doc.find.replacement.clone();
        let Ok((new_text, new_range)) = find::replace_one(&doc.text, range, &rep, &spec) else { return };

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

    fn replace_all(&mut self, ctx: &egui::Context) {
        let doc = self.doc_mut();
        doc.find.ensure_updated(ctx, &doc.text, doc.version, true);
        if doc.find.matches.is_empty() {
            return;
        }
        let spec = doc.find.spec();
        let rep = doc.find.replacement.clone();
        let Ok((new_text, count)) = find::replace_all(&doc.text, &doc.find.matches, &rep, &spec) else { return };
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

    fn insert_from_manual(&mut self, ctx: &egui::Context, code: &str, mode: InsertMode) {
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

    pub fn run_command(&mut self, ctx: &egui::Context, cmd: Command) {
        if self.doc().is_special() && !cmd.enabled_on_manual() {
            return;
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
            Command::InlineCode => editor::toggle_inline_code(ctx, self.doc_mut()),
            Command::CodeBlock => editor::insert_code_block(ctx, self.doc_mut()),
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
                let html = crate::export::to_html_fragment(&md, doc.base_dir(), self.settings.sup_sub);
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
                    self.jobs.spawn(ctx.clone(), move || match crate::import::import_html_file(&src) {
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
            Command::OpenShortcuts => {
                self.shortcuts_ui.open = true;
            }
            Command::OpenWelcome => self.open_welcome(),
            Command::OpenManual => self.open_manual(),
        }
    }

    // ---------- 输入处理 ----------

    fn translate_clipboard_shortcuts(&self, ctx: &egui::Context) {
        let editor_focused = !self.doc().is_special()
            && !self.settings_open
            && !self.shortcuts_ui.open
            && !self.recovery_dialog_open
            && self.confirm.is_none()
            && self.error.is_none()
            && !self.export_dialog_open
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
                    egui::Event::Key { key, pressed: true, modifiers, .. }
                        if *key == egui::Key::Cut || (modifiers.command_only() && *key == egui::Key::X) =>
                    {
                        next.push(egui::Event::Cut);
                    }
                    egui::Event::Key { key, pressed: true, modifiers, .. }
                        if *key == egui::Key::Copy || (modifiers.command_only() && *key == egui::Key::C) =>
                    {
                        next.push(egui::Event::Copy);
                    }
                    egui::Event::Key { key, pressed: true, modifiers, .. }
                        if *key == egui::Key::Paste || (modifiers.command_only() && *key == egui::Key::V) =>
                    {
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

    fn handle_input(&mut self, ctx: &egui::Context) {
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
            || self.pending_overwrite_save.is_some();
        if self.recovery_dialog_open
            && !other_blocking_overlay
            && !egui::Popup::is_any_open(ctx)
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.recovery_dialog_open = false;
            return;
        }
        let blocking_overlay = other_blocking_overlay || self.recovery_dialog_open;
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
        if self.recovery_dialog_open {
            return;
        }
        let cmds = ctx.input_mut(|i| self.keymap.match_and_consume(&mut i.events));
        for cmd in cmds {
            self.run_command(ctx, cmd);
        }

        // 拖放文件或文件夹（支持一次拖入多个：图片/音视频插入光标处、文档打开、.html 导入、文件夹设为工作目录）
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect()
        });
        if !dropped.is_empty() {
            self.handle_dropped_files(ctx, dropped);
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
            self.jobs.spawn(ctx.clone(), move || match crate::import::import_html_file(&src) {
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

    fn update_title(&mut self, ctx: &egui::Context) {
        let doc = self.doc();
        let name = doc.display_name();
        let title = format!("{}{name} - {APP_NAME}", if doc.dirty { "● " } else { "" });
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }
    }

    // ---------- 界面 ----------

    fn menu_btn(&self, ui: &mut egui::Ui, cmd: Command) -> bool {
        let enabled = !self.doc().is_special() || cmd.enabled_on_manual();
        let btn = egui::Button::new(cmd.label()).shortcut_text(self.keymap.label(cmd));
        ui.add_enabled(enabled, btn).clicked()
    }

    fn top_bar_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let spec = theme::current(&ctx);
        let (top_rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), TOP_BAR_H), Sense::hover());

        let ppp = ctx.pixels_per_point().max(1.0);
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        let focused = if self.shot.is_some() { !self.test_unfocused } else { ctx.input(|i| i.focused) };
        let top_decor_px = if !self.use_system_titlebar_active && !self.dwm_rounded && !maximized {
            (1.0 * ppp).round().max(1.0)
        } else {
            0.0
        };
        let bot_decor_px = match spec.top_bar_bottom_line {
            TopBarBottomLine::None => 0.0,
            TopBarBottomLine::Solid { .. } => (1.0 * ppp).round().max(1.0),
            TopBarBottomLine::Gradient { width, .. } => (width * ppp).round().max(1.0),
        };
        let layout = window_frame::compute_top_bar_layout(
            top_rect,
            self.settings.sidebar_open,
            self.sidebar_width,
            !self.use_system_titlebar_active,
            maximized,
            top_decor_px,
            bot_decor_px,
            ppp,
        );

        // 最先注册顶栏空白区域拖拽/双击/右键热区（未最大化时避开外围 5px 缩放感应条），后续子按钮与标签会自动覆盖其各自区域
        let bar_bg_resp = (!self.use_system_titlebar_active).then(|| {
            let edge = if maximized { 0.0 } else { RESIZE_EDGE_PX };
            let drag_rect = Rect::from_min_max(
                pos2(top_rect.left() + edge, top_rect.top() + edge),
                pos2(top_rect.right() - edge, top_rect.bottom()),
            );
            ui.interact(drag_rect, ui.make_persistent_id("top_bar_drag"), Sense::click_and_drag())
        });

        let split_left_active = spec.top_bar_left_bg.is_some() && self.settings.sidebar_open;
        if let Some(left_bg) = spec.top_bar_left_bg.filter(|_| split_left_active) {
            let left_bg_r = Rect::from_min_max(top_rect.min, pos2(top_rect.left() + layout.split_bg_width, top_rect.max.y));
            let right_bg_r = Rect::from_min_max(pos2(top_rect.left() + layout.split_bg_width, top_rect.min.y), top_rect.max);
            ui.painter().rect_filled(left_bg_r, 0.0, left_bg);
            ui.painter().rect_filled(right_bg_r, 0.0, spec.top_bar_bg);
        } else {
            ui.painter().rect_filled(top_rect, 0.0, spec.top_bar_bg);
        }

        // 底缘线条（按物理像素边界贴底绘制，避免 125%/150% 缩放下半像素渗色）
        let bot_px = (top_rect.bottom() * ppp).round();
        let line_top = (bot_px - bot_decor_px) / ppp;
        let line_bot = bot_px / ppp;
        match spec.top_bar_bottom_line {
            TopBarBottomLine::None => {}
            TopBarBottomLine::Solid { color, left_override } => {
                if split_left_active && let Some(lc) = left_override {
                    let div_x = theme::snap_px(top_rect.left() + layout.split_bg_width, ppp);
                    ui.painter().rect_filled(
                        Rect::from_min_max(pos2(top_rect.left(), line_top), pos2(div_x, line_bot)),
                        0.0,
                        lc,
                    );
                    ui.painter().rect_filled(
                        Rect::from_min_max(pos2(div_x, line_top), pos2(top_rect.right(), line_bot)),
                        0.0,
                        color,
                    );
                } else {
                    ui.painter().rect_filled(
                        Rect::from_min_max(pos2(top_rect.left(), line_top), pos2(top_rect.right(), line_bot)),
                        0.0,
                        color,
                    );
                }
            }
            TopBarBottomLine::Gradient { left, right, .. } => {
                theme::paint_horizontal_gradient_line(
                    ui.painter(),
                    top_rect.left(),
                    top_rect.right(),
                    line_top,
                    (line_bot - line_top).max(1.0 / ppp),
                    left,
                    right,
                );
            }
        }

        // 左区：徽标 + ThunderMD 字标 + ≡ 菜单钮
        let left_fg = if split_left_active { spec.top_bar_left_fg } else { spec.text_fg };
        let left_hover = if split_left_active { spec.sidebar.hover_bg } else { spec.hover_bg };
        let left_bg = if split_left_active {
            spec.top_bar_left_bg.unwrap_or(spec.top_bar_bg)
        } else {
            spec.top_bar_bg
        };

        theme::paint_brand_badge(ui.painter(), layout.badge_rect, spec, left_bg);
        let avail_wordmark_w = (layout.menu_btn_rect.left() - CHROME.wordmark_safe_gap - layout.wordmark_pos.x).max(0.0);
        let mut candidates = [
            CHROME.wordmark_font_size,
            CHROME.wordmark_font_size_mid,
            CHROME.wordmark_font_size_compact,
        ];
        if avail_wordmark_w < CHROME.wordmark_full_avail_w {
            candidates[0] = candidates[1];
        }
        if avail_wordmark_w < CHROME.wordmark_mid_avail_w {
            candidates[0] = candidates[2];
            candidates[1] = candidates[2];
        }
        let mut wm_galley = ui.fonts_mut(|f| {
            f.layout_no_wrap(APP_NAME.into(), FontId::new(candidates[0], bold_family()), left_fg)
        });
        for &sz in &candidates[1..] {
            if wm_galley.size().x <= avail_wordmark_w {
                break;
            }
            wm_galley = ui.fonts_mut(|f| f.layout_no_wrap(APP_NAME.into(), FontId::new(sz, bold_family()), left_fg));
        }
        let wm_y = theme::galley_ink_centered_pos_y(layout.content_top_px, layout.content_bot_px, &wm_galley, ppp);
        let wordmark_clip = Rect::from_min_max(top_rect.min, pos2(layout.menu_btn_rect.left() - 3.0, top_rect.max.y));
        ui.painter()
            .with_clip_rect(wordmark_clip)
            .galley(pos2(theme::snap_px(layout.wordmark_pos.x, ppp), wm_y), wm_galley, left_fg);

        let menu_btn_rect = layout.menu_btn_rect;
        let menu_resp = ui.interact(menu_btn_rect, ui.make_persistent_id("top_hamburger_menu"), Sense::click());
        if menu_resp.hovered() {
            ui.painter()
                .rect_filled(menu_btn_rect, CHROME.menu_btn_radius, left_hover);
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        theme::paint_hamburger_icon(ui.painter(), menu_btn_rect.center(), left_fg);

        let menu_open_cmd = if self.open_menu_once {
            self.open_menu_once = false;
            Some(SetOpenCommand::Bool(true))
        } else if menu_resp.clicked() {
            Some(SetOpenCommand::Toggle)
        } else {
            None
        };

        let mut pending_cmd: Option<Command> = None;
        let mut picked_theme: Option<ThemeId> = None;
        Popup::menu(&menu_resp)
            .gap(4.0)
            .open_memory(menu_open_cmd)
            .show(|ui| {
                ui.set_min_width(148.0);
                ui.menu_button("文件", |ui| {
                    for cmd in [Command::NewTab, Command::New, Command::Open, Command::OpenFolder] {
                        if self.menu_btn(ui, cmd) {
                            pending_cmd = Some(cmd);
                            ui.close();
                        }
                    }
                    ui.separator();
                    for cmd in [Command::Save, Command::SaveAs, Command::CloseTab, Command::ReopenClosedTab] {
                        if self.menu_btn(ui, cmd) {
                            pending_cmd = Some(cmd);
                            ui.close();
                        }
                    }
                    ui.separator();
                    for cmd in [Command::ImportHtml, Command::ExportHtml, Command::ExportHtmlFragment] {
                        if self.menu_btn(ui, cmd) {
                            pending_cmd = Some(cmd);
                            ui.close();
                        }
                    }
                    ui.separator();
                    if self.menu_btn(ui, Command::Quit) {
                        pending_cmd = Some(Command::Quit);
                        ui.close();
                    }
                });

                ui.menu_button("编辑", |ui| {
                    for cmd in [Command::Find, Command::Replace, Command::FindNext, Command::FindPrev] {
                        if self.menu_btn(ui, cmd) {
                            pending_cmd = Some(cmd);
                            ui.close();
                        }
                    }
                    ui.separator();
                    for cmd in [Command::InlineCode, Command::CodeBlock] {
                        if self.menu_btn(ui, cmd) {
                            pending_cmd = Some(cmd);
                            ui.close();
                        }
                    }
                    ui.separator();
                    for cmd in [Command::PastePlain, Command::CopyAsMarkdown, Command::CopyAsHtml] {
                        if self.menu_btn(ui, cmd) {
                            pending_cmd = Some(cmd);
                            ui.close();
                        }
                    }
                });

                ui.menu_button("视图", |ui| {
                    for cmd in [Command::ViewEdit, Command::ViewSplit, Command::ViewPreview, Command::ToggleSourceMode] {
                        if self.menu_btn(ui, cmd) {
                            pending_cmd = Some(cmd);
                            ui.close();
                        }
                    }
                    ui.separator();
                    for cmd in [Command::ToggleSidebar, Command::SidebarFiles, Command::SidebarArticles, Command::SidebarOutline] {
                        if self.menu_btn(ui, cmd) {
                            pending_cmd = Some(cmd);
                            ui.close();
                        }
                    }
                    ui.separator();
                    for cmd in [Command::NextTab, Command::PrevTab] {
                        if self.menu_btn(ui, cmd) {
                            pending_cmd = Some(cmd);
                            ui.close();
                        }
                    }
                    ui.separator();
                    for cmd in [Command::FontBigger, Command::FontSmaller, Command::FontReset] {
                        if self.menu_btn(ui, cmd) {
                            pending_cmd = Some(cmd);
                            ui.close();
                        }
                    }
                });

                ui.menu_button("主题", |ui| {
                    if self.menu_btn(ui, Command::ToggleDayNight) {
                        pending_cmd = Some(Command::ToggleDayNight);
                        ui.close();
                    }
                    ui.separator();
                    for id in ThemeId::ALL {
                        let selected = self.settings.theme == id;
                        if ui.selectable_label(selected, id.full_label()).clicked() {
                            picked_theme = Some(id);
                            ui.close();
                        }
                    }
                });

                egui::containers::menu::SubMenuButton::new("设置")
                    .config(egui::containers::menu::MenuConfig::new().close_behavior(PopupCloseBehavior::CloseOnClickOutside))
                    .ui(ui, |ui| {
                        if self.menu_btn(ui, Command::OpenSettings) {
                            pending_cmd = Some(Command::OpenSettings);
                            ui.close();
                        }
                        if self.menu_btn(ui, Command::OpenShortcuts) {
                            pending_cmd = Some(Command::OpenShortcuts);
                            ui.close();
                        }
                        ui.separator();
                        ui.label(egui::RichText::new("Markdown 扩展语法").strong());
                        ui.checkbox(&mut self.settings.sup_sub, "上标 / 下标（^上标^、~下标~）")
                            .on_hover_text("开启后单个 ~ 表示下标，删除线请使用 ~~文本~~");
                        ui.checkbox(&mut self.settings.front_matter, "预览中显示 YAML Front Matter");
                        ui.checkbox(&mut self.settings.code_line_numbers, "代码块显示行号");
                        ui.separator();
                        ui.label(egui::RichText::new("编辑器与标签").strong());
                        ui.checkbox(&mut self.settings.auto_pair, "自动闭合括号与引号");
                        ui.add_enabled(
                            self.settings.auto_pair,
                            egui::Checkbox::new(&mut self.settings.auto_pair_in_code, "代码块内也自动补全"),
                        );
                        ui.checkbox(&mut self.settings.restore_tabs, "启动时恢复上次打开的标签");
                        ui.checkbox(&mut self.settings.auto_reload_external, "外部修改时自动重新加载");
                        if ui
                            .checkbox(&mut self.settings.single_instance, "单窗口模式（双击文件在已有窗口打开）")
                            .changed()
                        {
                            self.on_single_instance_toggled(&ctx);
                        }
                        ui.separator();
                        ui.label(egui::RichText::new("文件关联").strong());
                        let status = self.file_assoc_status;
                        let status_color = match status {
                            AssocStatus::IsDefault => spec.semantic.success,
                            AssocStatus::RegisteredPendingDefault => spec.semantic.warn,
                            AssocStatus::NotRegistered => spec.muted_fg,
                        };
                        ui.horizontal(|ui| {
                            if ui.button("设为默认 Markdown 编辑器").clicked() {
                                pending_cmd = Some(Command::SetDefaultEditor);
                                ui.close();
                            }
                            ui.label(egui::RichText::new(status.label()).size(11.5).color(status_color));
                        });
                        let is_reg = status != AssocStatus::NotRegistered;
                        if ui.add_enabled(is_reg, egui::Button::new("取消关联")).clicked() {
                            self.unregister_file_association();
                            ui.close();
                        }
                    });

                ui.menu_button("帮助", |ui| {
                    if self.menu_btn(ui, Command::OpenWelcome) {
                        pending_cmd = Some(Command::OpenWelcome);
                        ui.close();
                    }
                    if self.menu_btn(ui, Command::OpenManual) {
                        pending_cmd = Some(Command::OpenManual);
                        ui.close();
                    }
                });
            });
        menu_resp.on_hover_text("菜单（文件 / 编辑 / 视图 / 主题 / 设置 / 帮助）");

        // 右区：分段模式胶囊（编辑 | 分屏 | 预览）+ ⚡ 主题切换钮 + 自定义窗口三按钮
        self.paint_mode_switch(ui, layout.mode_rect, spec, layout.content_top_px, layout.content_bot_px);
        self.theme_toggle_button_at(ui, layout.theme_btn_rect);
        if let Some(btns) = &layout.window_buttons {
            let split_x = split_left_active.then_some(top_rect.left() + layout.split_bg_width);
            if let Some(vp_cmd) = window_frame::paint_window_controls(
                ui,
                btns,
                spec,
                split_x,
                maximized,
                focused,
                self.test_hover_btn,
            ) {
                ctx.send_viewport_cmd(vp_cmd);
            }
        }

        // 中区：水平滚动多文档标签栏（03 下激活标签直通 top_rect.bottom()）
        let mut occupied_tabs_right = layout.tabs_rect.left();
        if layout.tabs_rect.width() > 24.0 {
            let mut center_ui = ui.new_child(
                UiBuilder::new()
                    .max_rect(layout.tabs_rect)
                    .layout(egui::Layout::left_to_right(Align::Center)),
            );
            center_ui.set_clip_rect(ui.clip_rect().intersect(layout.tabs_rect));
            occupied_tabs_right = self.tab_bar(&mut center_ui, top_rect.bottom(), layout.pill_top, layout.pill_bot);
        }

        // 处理顶栏空白区域拖动、双击最大化/还原、仿系统右键菜单
        if let Some(bg_resp) = bar_bg_resp {
            let in_blank_zone = |p: eframe::egui::Pos2| {
                let on_resize = !maximized
                    && window_frame::hit_test_resize_border(
                        ctx.content_rect(),
                        p,
                        RESIZE_EDGE_PX,
                        RESIZE_CORNER_PX,
                        None,
                        MANUAL_RIGHT_RESIZE_EDGE_PX,
                    )
                    .is_some();
                let in_occupied_tabs = p.x >= layout.tabs_rect.left() && p.x <= occupied_tabs_right;
                !on_resize && !in_occupied_tabs
            };
            if bg_resp.drag_started_by(PointerButton::Primary)
                && bg_resp.interact_pointer_pos().is_some_and(in_blank_zone)
            {
                ctx.send_viewport_cmd(ViewportCommand::StartDrag);
            } else if bg_resp.double_clicked() && bg_resp.interact_pointer_pos().is_some_and(in_blank_zone) {
                ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
            }
            bg_resp.context_menu(|ui| {
                if ui.add_enabled(maximized, egui::Button::new("还原")).clicked() {
                    ctx.send_viewport_cmd(ViewportCommand::Maximized(false));
                    ui.close();
                }
                if ui.button("最小化").clicked() {
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                    ui.close();
                }
                if ui.add_enabled(!maximized, egui::Button::new("最大化")).clicked() {
                    ctx.send_viewport_cmd(ViewportCommand::Maximized(true));
                    ui.close();
                }
                ui.separator();
                if ui.add(egui::Button::new("关闭").shortcut_text("Alt+F4")).clicked() {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                    ui.close();
                }
            });
        }

        if let Some(cmd) = pending_cmd {
            self.run_command(&ctx, cmd);
        }
        if let Some(id) = picked_theme {
            self.set_theme(&ctx, id);
        }
    }

    fn paint_mode_switch(
        &mut self,
        ui: &mut egui::Ui,
        rect: Rect,
        spec: &theme::ThemeSpec,
        content_top_px: f32,
        content_bot_px: f32,
    ) {
        let ms = &spec.mode_switch;
        let is_special = self.doc().is_special();
        let ppp = ui.ctx().pixels_per_point().max(1.0);
        let compact = rect.width() <= CHROME.mode_switch_width_compact + 2.0;
        let font_sz = if compact { CHROME.mode_font_size_compact } else { CHROME.mode_font_size };
        ui.painter().add(ms.container_shadow.as_shape(rect, ms.outer_radius));
        ui.painter().rect_filled(rect, ms.outer_radius, ms.container_bg);
        ui.painter().rect_stroke(rect, ms.outer_radius, ms.container_stroke, StrokeKind::Inside);

        let items = [
            (ViewMode::Edit, "编辑"),
            (ViewMode::Split, "分屏"),
            (ViewMode::Preview, "预览"),
        ];
        let seg_w = rect.width() / 3.0;
        for (idx, (mode_val, label)) in items.iter().enumerate() {
            let seg_r = Rect::from_min_size(pos2(rect.left() + idx as f32 * seg_w, rect.top()), vec2(seg_w, rect.height()));
            let sense = if is_special { Sense::hover() } else { Sense::click() };
            let resp = ui.interact(seg_r, ui.make_persistent_id(("mode_seg", label)), sense);
            let active = !is_special && self.settings.mode == *mode_val;

            let inner_r = seg_r.shrink(CHROME.mode_inner_inset);
            if active {
                ui.painter().rect_filled(inner_r, ms.inner_radius, ms.active_bg);
                ui.painter().rect_stroke(inner_r, ms.inner_radius, ms.active_stroke, StrokeKind::Inside);
            } else if !is_special && resp.hovered() {
                ui.painter().rect_filled(inner_r, ms.inner_radius, spec.hover_bg);
            }
            if !is_special && resp.hovered() {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            if idx > 0 {
                let prev_active = !is_special && self.settings.mode == items[idx - 1].0;
                if !active && !prev_active {
                    ui.painter().vline(
                        seg_r.left(),
                        (rect.top() + CHROME.mode_divider_v_inset)..=(rect.bottom() - CHROME.mode_divider_v_inset),
                        Stroke::new(1.0, spec.border),
                    );
                }
            }

            let fg = if is_special {
                spec.disabled_fg
            } else if active {
                ms.active_fg
            } else {
                ms.inactive_fg
            };
            let font = if active { FontId::new(font_sz, bold_family()) } else { FontId::proportional(font_sz) };
            let label_galley = ui.fonts_mut(|f| f.layout_no_wrap((*label).to_string(), font, fg));
            let label_x = theme::snap_px(seg_r.center().x - label_galley.size().x * 0.5, ppp);
            let label_y = theme::galley_ink_centered_pos_y(content_top_px, content_bot_px, &label_galley, ppp);
            ui.painter().galley(pos2(label_x, label_y), label_galley, fg);
            if !is_special && resp.clicked() {
                self.settings.mode = *mode_val;
            }
        }
    }

    fn theme_toggle_button_at(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let ctx = ui.ctx().clone();
        let spec = theme::current(&ctx);
        let ms = &spec.mode_switch;
        let resp = ui.interact(rect, ui.make_persistent_id("top_theme_toggle"), Sense::click());
        if resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        let bg = if resp.is_pointer_button_down_on() {
            spec.active_bg
        } else if resp.hovered() {
            spec.hover_bg
        } else {
            ms.container_bg
        };
        ui.painter().add(ms.container_shadow.as_shape(rect, ms.outer_radius));
        ui.painter().rect_filled(rect, ms.outer_radius, bg);
        ui.painter().rect_stroke(rect, ms.outer_radius, ms.container_stroke, StrokeKind::Inside);
        let bolt_side = (rect.width().min(rect.height()) - CHROME.theme_bolt_inset * 2.0).max(12.0);
        let bolt_rect = Rect::from_center_size(rect.center(), vec2(bolt_side, bolt_side));
        theme::paint_bolt_on(ui.painter(), bolt_rect, theme::BOLT_YELLOW, bg);

        if resp.clicked() {
            self.toggle_day_night(&ctx);
        }

        let open_cmd = if self.open_theme_menu_once {
            self.open_theme_menu_once = false;
            Some(SetOpenCommand::Bool(true))
        } else if resp.secondary_clicked() {
            Some(SetOpenCommand::Toggle)
        } else {
            None
        };

        let mut picked: Option<ThemeId> = None;
        Popup::from_response(&resp)
            .kind(PopupKind::Menu)
            .layout(egui::Layout::top_down_justified(Align::Min))
            .style(egui::containers::menu::menu_style)
            .align(RectAlign::BOTTOM_END)
            .gap(4.0)
            .open_memory(open_cmd)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_min_width(256.0);
                ui.label(egui::RichText::new("选择界面主题").strong());
                ui.weak("左键 ⚡ 快速切换日/夜 · 右键打开列表");
                ui.separator();
                for id in ThemeId::ALL {
                    let s = id.spec();
                    let active = id == self.settings.theme;
                    let (row_r, row_resp) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::click());
                    if row_resp.hovered() {
                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                        ui.painter().rect_filled(row_r, 5.0, spec.hover_bg);
                    } else if active {
                        ui.painter().rect_filled(row_r, 5.0, spec.active_bg);
                    }
                    let sw = Rect::from_min_size(pos2(row_r.left() + 6.0, row_r.center().y - 7.0), vec2(20.0, 14.0));
                    let left_sw = Rect::from_min_max(sw.min, pos2(sw.center().x, sw.max.y));
                    let right_sw = Rect::from_min_max(pos2(sw.center().x, sw.min.y), sw.max);
                    ui.painter().rect_filled(left_sw, 2.0, s.sidebar.bg);
                    ui.painter().rect_filled(right_sw, 2.0, s.accent);
                    ui.painter().rect_stroke(sw, 3.0, Stroke::new(1.0, spec.border), StrokeKind::Inside);

                    let mark = if active { "✓ " } else { "" };
                    let text_col = if active { spec.strong_fg } else { spec.text_fg };
                    ui.painter().text(
                        pos2(sw.right() + 8.0, row_r.center().y),
                        Align2::LEFT_CENTER,
                        format!("{mark}{}", id.short_label()),
                        FontId::proportional(13.0),
                        text_col,
                    );
                    ui.painter().text(
                        pos2(row_r.right() - 6.0, row_r.center().y),
                        Align2::RIGHT_CENTER,
                        id.mode_tag(),
                        FontId::proportional(11.5),
                        spec.muted_fg,
                    );
                    if row_resp.clicked() {
                        picked = Some(id);
                        ui.close();
                    }
                    row_resp.on_hover_text(format!("{} ({}) · {}", id.cn_name(), id.en_name(), id.mode_tag()));
                }
            });
        if let Some(id) = picked {
            self.set_theme(&ctx, id);
        }

        resp.on_hover_text(format!(
            "当前主题：{}\n左键：日/夜热切换（{}）\n右键：选择 5 套主题",
            self.settings.theme.full_label(),
            self.keymap.label(Command::ToggleDayNight),
        ));
    }

    fn tab_bar(&mut self, ui: &mut egui::Ui, top_bar_bottom: f32, pill_top: f32, pill_bot: f32) -> f32 {
        let (action_opt, occupied_right) = tabs::show(ui, top_bar_bottom, pill_top, pill_bot, &self.docs, self.active);
        let Some(action) = action_opt else { return occupied_right };
        match action {
            TabAction::Select(i) => {
                if i < self.docs.len() {
                    self.active = i;
                    self.enqueue_doc_disk_check(self.active, true);
                }
            }
            TabAction::Close(i) => self.request_close_tab(i),
            TabAction::CloseOthers(keep) => {
                let others: Vec<usize> = (0..self.docs.len()).filter(|&i| i != keep).collect();
                self.request_close_batch(others);
            }
            TabAction::CloseRight(idx) => {
                let right: Vec<usize> = ((idx + 1)..self.docs.len()).collect();
                self.request_close_batch(right);
            }
            TabAction::NewTab => self.new_tab(ui.ctx()),
            TabAction::Save(i) => {
                if i < self.docs.len() {
                    self.save_doc(i);
                }
            }
            TabAction::CopyPath(p) => ui.ctx().copy_text(p.display().to_string()),
            TabAction::Reveal(p) => winutil::reveal_in_explorer(&p),
            TabAction::Move { from, to } => self.move_tab(from, to),
        }
        occupied_right
    }

    fn status_bar(&mut self, ui: &mut egui::Ui, panel_h: f32, bot_occluded_px: f32) {
        let ctx = ui.ctx().clone();
        let spec = theme::current(&ctx);
        let (bar_rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), panel_h), Sense::hover());

        let ppp = ctx.pixels_per_point().max(1.0);
        let (base_bg, top_border) = match spec.status_bar {
            StatusBarStyle::FloatingPill { bar_bg, top_border, .. } => (bar_bg, top_border),
            StatusBarStyle::FlushTelemetry { bar_bg, top_border, .. } => (bar_bg, Some(top_border)),
        };

        let left_zone_w = window_frame::clamp_sidebar_width(bar_rect.width(), self.sidebar_width);
        let split_left_active = spec.top_bar_left_bg.is_some() && self.settings.sidebar_open;
        if let Some(left_bg) = spec.top_bar_left_bg.filter(|_| split_left_active) {
            let l_rect = Rect::from_min_max(bar_rect.min, pos2(bar_rect.left() + left_zone_w, bar_rect.max.y));
            let r_rect = Rect::from_min_max(pos2(bar_rect.left() + left_zone_w, bar_rect.min.y), bar_rect.max);
            ui.painter().rect_filled(l_rect, 0.0, left_bg);
            ui.painter().rect_filled(r_rect, 0.0, base_bg);
        } else {
            ui.painter().rect_filled(bar_rect, 0.0, base_bg);
        }

        // 扣除顶部分割线与 Windows 无边框还原态底部裁剪/底边框占用后的物理像素可见净内容区 [sb_top_px, sb_bot_px]
        let top_decor_px = if top_border.is_some() { (1.0 * ppp).round().max(1.0) } else { 0.0 };
        let bar_top_px = (bar_rect.top() * ppp).round();
        let bar_bot_px = (bar_rect.bottom() * ppp).round();
        let sb_top_px = bar_top_px + top_decor_px;
        let sb_bot_px = (bar_bot_px - bot_occluded_px).max(sb_top_px + 1.0);
        let sb_center_y = theme::snap_px((sb_top_px + sb_bot_px) * 0.5 / ppp, ppp);

        if let Some(tb) = top_border {
            ui.painter().rect_filled(
                Rect::from_min_max(pos2(bar_rect.left(), bar_top_px / ppp), pos2(bar_rect.right(), sb_top_px / ppp)),
                0.0,
                tb,
            );
        }

        let left_fg = if split_left_active { spec.sidebar.muted_fg } else { spec.muted_fg };
        let sb_font = FontId::proportional(CHROME.status_font_size);
        let doc = self.doc();

        if doc.is_manual {
            let left_text = "内置语法说明书 · 只读 · Esc 清空搜索 · 支持复制与一键插入到当前文档";
            let right_text = format!("{} 个分类 · {} 条语法", self.manual.category_count(), self.manual.entry_count());
            let lg = ui.fonts_mut(|f| f.layout_no_wrap(left_text.into(), sb_font.clone(), left_fg));
            let rg = ui.fonts_mut(|f| f.layout_no_wrap(right_text, sb_font, spec.muted_fg));
            let ly = theme::galley_ink_centered_pos_y(sb_top_px, sb_bot_px, &lg, ppp);
            let ry = theme::galley_ink_centered_pos_y(sb_top_px, sb_bot_px, &rg, ppp);
            ui.painter()
                .galley(pos2(theme::snap_px(bar_rect.left() + CHROME.status_h_margin, ppp), ly), lg, left_fg);
            ui.painter().galley(
                pos2(theme::snap_px(bar_rect.right() - CHROME.status_h_margin - rg.size().x, ppp), ry),
                rg,
                spec.muted_fg,
            );
            return;
        }

        let is_welcome = doc.is_welcome;
        let full_path = if is_welcome {
            if let Some(ws) = &self.settings.workspace_folder {
                format!("工作目录：{} · 拖入文件即可打开", ws.display())
            } else {
                "准备就绪 · 支持拖入 .md / .html / 文件夹到窗口".into()
            }
        } else {
            doc.path.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "未保存的新文件".into())
        };
        let dirty = doc.dirty;
        let is_deleted = doc.is_externally_deleted();
        let full = doc.stats.full;
        let sel = doc.stats.sel;
        let ms = if self.shot.is_some() { 0.2 } else { doc.parsed.last_parse_ms().max(0.1) };

        let stats_text = if is_welcome {
            format!("{ms:.1} ms · 极速引擎就绪")
        } else if let Some(s) = sel {
            format!(
                "{ms:.1} ms · 已选 {} 字 / 共 {} 字 · {} 行",
                stats::format_thousands(s.words),
                stats::format_thousands(full.words),
                stats::format_thousands(full.lines)
            )
        } else {
            format!(
                "{ms:.1} ms · {} 行 · {} 字 · {} 字符",
                stats::format_thousands(full.lines),
                stats::format_thousands(full.words),
                stats::format_thousands(full.chars_with_spaces)
            )
        };

        let text_galley = ui.fonts_mut(|f| f.layout_no_wrap(stats_text.clone(), sb_font.clone(), spec.text_fg));
        let bolt_w = CHROME.status_bolt_size[0];
        let pill_pad_x = CHROME.status_pill_pad_x;
        let pill_w = pill_pad_x * 2.0 + bolt_w + CHROME.status_bolt_gap + text_galley.size().x;
        let (pill_top, pill_bot) =
            theme::snap_centered_span_px(sb_top_px, sb_bot_px, CHROME.status_pill_height, ppp);
        let pill_right = theme::snap_px(bar_rect.right() - CHROME.status_h_margin, ppp);
        let pill_left = theme::snap_px(pill_right - pill_w, ppp);
        let pill_rect = Rect::from_min_max(pos2(pill_left, pill_top), pos2(pill_right, pill_bot));

        let left_max_x = if split_left_active {
            (bar_rect.left() + left_zone_w - CHROME.status_split_pad_right).min(pill_rect.left() - CHROME.status_zone_gap)
        } else {
            pill_rect.left() - CHROME.status_zone_gap
        }
        .max(bar_rect.left());
        let left_clip = Rect::from_min_max(bar_rect.min, pos2(left_max_x, bar_rect.max.y));
        let deleted_reserve = if is_deleted { 58.0 } else { 0.0 };
        let avail_left_w = (left_max_x
            - (bar_rect.left() + CHROME.status_h_margin)
            - if dirty { CHROME.status_dirty_reserve_w } else { 4.0 }
            - deleted_reserve)
            .max(24.0);
        let display_path = if split_left_active
            && ui.fonts_mut(|f| f.layout_no_wrap(full_path.clone(), sb_font.clone(), left_fg)).size().x > avail_left_w
            && let Some(p) = &doc.path
        {
            let name = p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let with_parent = p
                .parent()
                .and_then(|par| par.file_name())
                .map(|s| format!("…\\{}\\{name}", s.to_string_lossy()))
                .unwrap_or_else(|| name.clone());
            if ui.fonts_mut(|f| f.layout_no_wrap(with_parent.clone(), sb_font.clone(), left_fg)).size().x <= avail_left_w {
                with_parent
            } else {
                format!("…\\{name}")
            }
        } else {
            full_path.clone()
        };

        let clipped = ui.painter().with_clip_rect(left_clip);
        let path_galley = ui.fonts_mut(|f| f.layout_no_wrap(display_path, sb_font.clone(), left_fg));
        let path_x = theme::snap_px(bar_rect.left() + CHROME.status_h_margin, ppp);
        let path_y = theme::galley_ink_centered_pos_y(sb_top_px, sb_bot_px, &path_galley, ppp);
        clipped.galley(pos2(path_x, path_y), path_galley.clone(), left_fg);
        let mut cursor_x = path_x + path_galley.size().x;
        if is_deleted {
            let del_galley = ui.fonts_mut(|f| f.layout_no_wrap("(已删除)".into(), sb_font.clone(), spec.semantic.error));
            let del_y = theme::galley_ink_centered_pos_y(sb_top_px, sb_bot_px, &del_galley, ppp);
            let del_x = theme::snap_px(cursor_x + CHROME.status_dirty_gap, ppp);
            cursor_x = del_x + del_galley.size().x;
            clipped.galley(pos2(del_x, del_y), del_galley, spec.semantic.error);
        }
        if dirty {
            let dot_cx = cursor_x + CHROME.status_dirty_gap + CHROME.status_dirty_dot_radius;
            clipped.circle_filled(pos2(dot_cx, sb_center_y), CHROME.status_dirty_dot_radius, spec.semantic.dirty_dot);
            let dirty_galley = ui.fonts_mut(|f| f.layout_no_wrap("未保存".into(), sb_font, spec.semantic.dirty_dot));
            let dirty_y = theme::galley_ink_centered_pos_y(sb_top_px, sb_bot_px, &dirty_galley, ppp);
            let dirty_x = theme::snap_px(dot_cx + CHROME.status_dirty_dot_radius + CHROME.status_dirty_dot_text_gap, ppp);
            clipped.galley(pos2(dirty_x, dirty_y), dirty_galley, spec.semantic.dirty_dot);
        }
        if !is_welcome && doc.path.is_some() {
            ui.interact(left_clip, ui.make_persistent_id("status_path_hover"), Sense::hover())
                .on_hover_text(full_path);
        }

        let (_is_floating_pill, pill_fg, bolt_col, bolt_bg) = match spec.status_bar {
            StatusBarStyle::FloatingPill {
                pill_bg,
                pill_fg,
                bolt_color,
                pill_stroke,
                pill_shadow,
                ..
            } => {
                ui.painter().add(pill_shadow.as_shape(pill_rect, CHROME.status_pill_radius));
                ui.painter().rect_filled(pill_rect, CHROME.status_pill_radius, pill_bg);
                ui.painter()
                    .rect_stroke(pill_rect, CHROME.status_pill_radius, pill_stroke, StrokeKind::Inside);
                (true, pill_fg, bolt_color, pill_bg)
            }
            StatusBarStyle::FlushTelemetry { bolt_color, text_color, .. } => (false, text_color, bolt_color, base_bg),
        };

        // 左右底栏所有文字与 ⚡ 统一按 [sb_top_px, sb_bot_px] 净内容中心线居中对齐
        let (bolt_top, bolt_bot) =
            theme::snap_centered_span_px(sb_top_px, sb_bot_px, CHROME.status_bolt_size[1], ppp);
        let bolt_x = theme::snap_px(pill_rect.left() + pill_pad_x, ppp);
        let bolt_rect = Rect::from_min_max(pos2(bolt_x, bolt_top), pos2(bolt_x + bolt_w, bolt_bot));
        theme::paint_bolt_on(ui.painter(), bolt_rect, bolt_col, bolt_bg);
        let stats_x = theme::snap_px(bolt_rect.right() + CHROME.status_bolt_gap, ppp);
        let stats_y = theme::galley_ink_centered_pos_y(sb_top_px, sb_bot_px, &text_galley, ppp);
        ui.painter().galley(pos2(stats_x, stats_y), text_galley, pill_fg);

        if !is_welcome {
            let r = ui.interact(pill_rect, ui.make_persistent_id("status_stats_pill"), Sense::click());
            if r.hovered() {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            if r.on_hover_text("点击查看详细字数统计").clicked() {
                self.stats_popup_open = !self.stats_popup_open;
            }
        }
    }

    fn editor_pane(&mut self, ui: &mut egui::Ui) {
        self.editor_rect = ui.max_rect();
        let cfg = EditorConfig {
            font_size: self.settings.editor_font_size,
            max_content_width: self.settings.max_content_width,
            auto_pair: self.settings.auto_pair,
            auto_pair_in_code: self.settings.auto_pair_in_code,
            paste_html_as_md: self.settings.paste_html_as_md,
            base_dir: self.doc().base_dir().map(Path::to_path_buf),
        };
        let out = editor::show(ui, self.doc_mut(), &cfg);
        if !out.pending_images.is_empty() {
            let ctx = ui.ctx().clone();
            for pending in out.pending_images {
                let path = winutil::clean_path(&pending.full_path);
                self.pending_image_saves.push(path.clone());
                self.jobs.spawn_image_save(ctx.clone(), path, move || {
                    crate::clipboard::write_pending_rgba_image(pending)
                });
            }
        }
        if let Some(cmd) = out.command {
            let ctx = ui.ctx().clone();
            self.run_command(&ctx, cmd);
        }
    }

    fn preview_pane(&mut self, ui: &mut egui::Ui) {
        self.preview_rect = ui.max_rect();
        let theme = self.settings.theme;
        let font_size = self.settings.preview_font_size;
        let line_height = self.settings.line_height;
        let para_spacing = self.settings.paragraph_spacing;
        let opts = self.parse_opts();
        let code_line_numbers = self.settings.code_line_numbers;
        let max_content_width = self.settings.max_content_width;
        let ctx = ui.ctx().clone();

        let actions = {
            let pending_imgs = &self.pending_image_saves;
            let doc = &mut self.docs[self.active];
            let pcfg = ParseConfig { theme, font_size, line_height, para_spacing, opts: &opts, immediate: true };
            doc.ensure_parsed(&ctx, &pcfg);
            let base = doc.base_dir().map(Path::to_path_buf);
            if let Some((parsed_doc, th, key)) = doc.parsed.get() {
                let preview_opts = PreviewOptions {
                    base_dir: base.as_deref(),
                    code_line_numbers,
                    max_content_width,
                    allow_local_open: true,
                    pending_images: Some(pending_imgs.as_slice()),
                };
                doc.preview.ui(ui, doc.uid, parsed_doc, th, key, preview_opts)
            } else {
                Default::default()
            }
        };

        if let Some(off) = actions.toggle_task {
            self.doc_mut().toggle_task(off);
        }
        if let Some(p) = actions.open_file {
            self.open_file(p);
        }
    }

    fn manual_pane(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let has_modal = self.settings_open
            || self.shortcuts_ui.open
            || self.confirm.is_some()
            || self.error.is_some()
            || self.export_dialog_open
            || !self.pending_decode_fallback.is_empty()
            || !self.pending_large_file_confirm.is_empty()
            || self.pending_utf8_save.is_some()
            || self.pending_overwrite_save.is_some()
            || self.recovery_dialog_open
            || self.stats_popup_open;
        let cfg = ManualViewCfg {
            editor_font_size: self.settings.editor_font_size,
            editor_font_family: &self.settings.editor_font_family,
            preview_font_size: self.settings.preview_font_size,
            line_height: self.settings.line_height,
            para_spacing: self.settings.paragraph_spacing,
            sup_sub: self.settings.sup_sub,
            front_matter: self.settings.front_matter,
            code_line_numbers: self.settings.code_line_numbers,
            max_content_width: self.settings.max_content_width,
            allow_esc_clear: !has_modal,
        };
        if let Some(act) = self.manual.show(ui, &cfg) {
            match act {
                ManualAction::Insert { code, mode } => self.insert_from_manual(&ctx, &code, mode),
                ManualAction::EnableSetting(dep) => match dep {
                    SettingDep::SupSub => self.settings.sup_sub = true,
                    SettingDep::FrontMatter => self.settings.front_matter = true,
                },
            }
        }
    }

    fn welcome_pane(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let files_hovered = ctx.input(|i| !i.raw.hovered_files.is_empty());
        let Some(act) = welcome::show(ui, &self.settings.recent_files, &self.keymap, files_hovered) else {
            return;
        };
        match act {
            WelcomeAction::RunCommand(cmd) => self.run_command(&ctx, cmd),
            WelcomeAction::OpenRecent(path) => {
                if path.is_file() {
                    self.open_file(path);
                } else {
                    self.error = Some(format!("无法打开文件（文件不存在或已被移动）：\n{}", path.display()));
                }
            }
            WelcomeAction::TogglePin(path) => self.settings.toggle_pin_recent(&path),
            WelcomeAction::RemoveRecent(path) => self.settings.remove_recent(&path),
            WelcomeAction::ClearUnpinnedRecents => self.settings.clear_unpinned_recents(),
            WelcomeAction::CopyPath(path) => ctx.copy_text(path.display().to_string()),
            WelcomeAction::RevealInExplorer(path) => winutil::reveal_in_explorer(&path),
            WelcomeAction::CreateSampleDoc => {
                let sample = "# ⚡ 欢迎使用 ThunderMD\n\n\
                    这是一款由 **Rust + egui** 驱动的极速 Markdown 编辑器，专为高帧率长文编辑与舒适阅读而设计。\n\n\
                    > [!TIP]\n\
                    > 右侧预览中的任务复选框可以直接点击勾选，修改会即时同步到左侧源码。\n\n\
                    ## 快速体验功能\n\n\
                    - [x] 分屏实时渲染与 ==高亮标记== 语法\n\
                    - [ ] 按 `F1` 打开内置语法说明书，支持一键插入片段\n\
                    - [ ] 按 `Ctrl+K` 自定义全部快捷键，点击右上角 `⚡` 切换 5 套原生主题\n\n\
                    ```rust\n\
                    fn speed_of_light() -> &'static str {\n\
                        \"ThunderMD · 毫秒级实时渲染\"\n\
                    }\n\
                    ```\n";
                let mut doc = Document::from_imported("欢迎体验 ThunderMD".into(), sample.into(), None);
                doc.mark_saved();
                self.settings.mode = ViewMode::Split;
                self.push_or_activate_doc(doc);
                let ed_id = editor::editor_id(self.doc().uid);
                ctx.memory_mut(|m| m.request_focus(ed_id));
            }
        }
    }

    fn confirm_dialog(&mut self, ctx: &egui::Context) {
        let Some(action) = self.confirm.clone() else { return };

        match action {
            ConfirmAction::CloseTab(uid) => {
                let Some(idx) = self.idx_by_uid(uid) else {
                    self.confirm = None;
                    return;
                };
                let name = self.docs[idx].display_name();
                let mut choice = None;
                egui::Window::new("未保存的修改")
                    .order(egui::Order::Foreground)
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                    .show(ctx, |ui| {
                        ui.label(format!("文档「{name}」有未保存的修改，是否保存？"));
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui.button("保存").clicked() {
                                choice = Some(0);
                            }
                            if ui.button("不保存").clicked() {
                                choice = Some(1);
                            }
                            if ui.button("取消").clicked() {
                                choice = Some(2);
                            }
                        });
                    });
                match choice {
                    Some(0) => {
                        self.confirm = None;
                        if self.save_doc_with_continuation(idx, AfterSaveAction::CloseTab(uid))
                            && let Some(cur) = self.idx_by_uid(uid)
                        {
                            self.force_close_idx(cur);
                        }
                    }
                    Some(1) => {
                        self.confirm = None;
                        self.force_close_idx(idx);
                    }
                    Some(_) => self.confirm = None,
                    None => {}
                }
            }
            ConfirmAction::CloseBatch(uids) => {
                let names: Vec<String> =
                    uids.iter().filter_map(|&u| self.idx_by_uid(u).map(|i| self.docs[i].display_name())).collect();
                if names.is_empty() {
                    self.confirm = None;
                    return;
                }
                let mut choice = None;
                egui::Window::new("未保存的修改")
                    .order(egui::Order::Foreground)
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                    .show(ctx, |ui| {
                        ui.label("以下文档有未保存的修改：");
                        ui.add_space(4.0);
                        for n in &names {
                            ui.label(format!("  ● {n}"));
                        }
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui.button("全部保存").clicked() {
                                choice = Some(0);
                            }
                            if ui.button("全部不保存").clicked() {
                                choice = Some(1);
                            }
                            if ui.button("取消").clicked() {
                                choice = Some(2);
                            }
                        });
                    });
                match choice {
                    Some(0) => {
                        self.confirm = None;
                        self.save_and_close_batch(&uids);
                    }
                    Some(1) => {
                        self.confirm = None;
                        for uid in uids {
                            if let Some(idx) = self.idx_by_uid(uid) {
                                self.force_close_idx(idx);
                            }
                        }
                    }
                    Some(_) => self.confirm = None,
                    None => {}
                }
            }
            ConfirmAction::Quit => {
                let dirty_list: Vec<(u64, String)> =
                    self.docs.iter().filter(|d| d.dirty).map(|d| (d.uid, d.display_name())).collect();
                if dirty_list.is_empty() {
                    self.confirm = None;
                    self.allow_close = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    return;
                }
                let mut choice = None;
                egui::Window::new("退出前保存")
                    .order(egui::Order::Foreground)
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                    .show(ctx, |ui| {
                        ui.label("以下文档有未保存的修改，退出前是否保存？");
                        ui.add_space(4.0);
                        for (_, n) in &dirty_list {
                            ui.label(format!("  ● {n}"));
                        }
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui.button("全部保存").clicked() {
                                choice = Some(0);
                            }
                            if ui.button("全部不保存").clicked() {
                                choice = Some(1);
                            }
                            if ui.button("取消").clicked() {
                                choice = Some(2);
                            }
                        });
                    });
                match choice {
                    Some(0) => {
                        self.confirm = None;
                        let dirty_uids: Vec<u64> = dirty_list.into_iter().map(|(u, _)| u).collect();
                        self.save_and_quit(ctx, &dirty_uids);
                    }
                    Some(1) => {
                        self.confirm = None;
                        self.allow_close = true;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    Some(_) => self.confirm = None,
                    None => {}
                }
            }
        }
    }

    fn save_and_close_batch(&mut self, uids: &[u64]) {
        for (i, &uid) in uids.iter().enumerate() {
            if let Some(idx) = self.idx_by_uid(uid) {
                if !self.save_doc_with_continuation(idx, AfterSaveAction::CloseBatch(uids[i..].to_vec())) {
                    return;
                }
                if let Some(cur) = self.idx_by_uid(uid) {
                    self.force_close_idx(cur);
                }
            }
        }
    }

    fn save_and_quit(&mut self, ctx: &egui::Context, dirty_uids: &[u64]) {
        for (i, &uid) in dirty_uids.iter().enumerate() {
            if let Some(idx) = self.idx_by_uid(uid)
                && !self.save_doc_with_continuation(idx, AfterSaveAction::Quit(dirty_uids[i..].to_vec()))
            {
                return;
            }
        }
        self.allow_close = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn decode_fallback_dialog(&mut self, ctx: &egui::Context) {
        let Some(path) = self.pending_decode_fallback.front().cloned() else {
            return;
        };
        let spec = theme::current(ctx);
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        let mut choice = None;
        egui::Window::new("无法识别文件编码")
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .default_width(420.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(format!("文件「{name}」既不是合法的 UTF-8 / UTF-16，也不是可识别的 GBK 文本。"));
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(path.display().to_string())
                        .small()
                        .color(spec.muted_fg),
                );
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new("若强行按 UTF-8 打开，内容可能出现乱码；之后保存将覆盖原文件。")
                        .color(spec.semantic.warn),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("按 UTF-8 打开（可能乱码，保存会损坏原文件）").clicked() {
                        choice = Some(0);
                    }
                    if ui.button("取消").clicked() {
                        choice = Some(1);
                    }
                });
            });
        if let Some(c) = choice {
            self.pending_decode_fallback.pop_front();
            if c == 0 {
                self.open_file_lossy_utf8(path);
            }
        }
    }

    fn large_file_confirm_dialog(&mut self, ctx: &egui::Context) {
        let Some((path, size_bytes)) = self.pending_large_file_confirm.front().cloned() else {
            return;
        };
        let spec = theme::current(ctx);
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        let size_mb = size_bytes as f64 / (1024.0 * 1024.0);
        let mut choice = None;
        egui::Window::new("打开超大文件")
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .default_width(420.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(format!("文件「{name}」体积为 {size_mb:.1} MB（超过 20 MB）。"));
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(path.display().to_string())
                        .small()
                        .color(spec.muted_fg),
                );
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new("打开超大文件可能需要较多内存并在排版时出现短暂卡顿，是否继续打开？")
                        .color(spec.semantic.warn),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("继续打开").clicked() {
                        choice = Some(0);
                    }
                    if ui.button("取消").clicked() {
                        choice = Some(1);
                    }
                });
            });
        if let Some(c) = choice {
            self.pending_large_file_confirm.pop_front();
            if c == 0 {
                self.spawn_open_file_async(path, false, false);
            }
        }
    }

    fn utf8_save_dialog(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.pending_utf8_save.clone() else {
            return;
        };
        let Some(idx) = self.idx_by_uid(pending.doc_uid) else {
            self.pending_utf8_save = None;
            return;
        };
        let spec = theme::current(ctx);
        let name = self.docs[idx].display_name();
        let mut choice = None;
        egui::Window::new("编码无法表示部分字符")
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .default_width(400.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(format!(
                    "文档「{name}」当前使用 {} 编码，其中包含该编码无法表示的字符（例如生僻字或 Emoji）。",
                    pending.encoding.label()
                ));
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new("为避免静默丢失字符，请确认是否将文档转为 UTF-8 后再保存。")
                        .color(spec.semantic.warn),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("转为 UTF-8 保存").clicked() {
                        choice = Some(0);
                    }
                    if ui.button("取消").clicked() {
                        choice = Some(1);
                    }
                });
            });
        match choice {
            Some(0) => {
                self.pending_utf8_save = None;
                let prev_encoding = self.docs[idx].encoding;
                let prev_bom = self.docs[idx].has_bom;
                self.docs[idx].encoding = TextEncoding::Utf8;
                self.docs[idx].has_bom = false;
                if self.write_doc(idx, pending.path) {
                    self.finish_after_save(ctx, pending.after);
                } else {
                    self.docs[idx].encoding = prev_encoding;
                    self.docs[idx].has_bom = prev_bom;
                }
            }
            Some(_) => {
                self.pending_utf8_save = None;
            }
            None => {}
        }
    }

    fn overwrite_save_dialog(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.pending_overwrite_save.clone() else {
            return;
        };
        let Some(idx) = self.idx_by_uid(pending.doc_uid) else {
            self.pending_overwrite_save = None;
            return;
        };
        let spec = theme::current(ctx);
        let name = self.docs[idx].display_name();
        let mut choice = None;
        egui::Window::new("文件已被修改")
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .default_width(400.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(format!("文件「{name}」已被其他程序修改，仍要覆盖吗？"));
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(pending.path.display().to_string())
                        .small()
                        .color(spec.muted_fg),
                );
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new("若选择覆盖，磁盘上的外部修改将被永久替换。")
                        .color(spec.semantic.warn),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("覆盖").clicked() {
                        choice = Some(0);
                    }
                    if ui.button("另存为…").clicked() {
                        choice = Some(1);
                    }
                    if ui.button("取消").clicked() {
                        choice = Some(2);
                    }
                });
            });
        match choice {
            Some(0) => {
                self.pending_overwrite_save = None;
                if self.write_doc_inner(idx, pending.path, pending.after.clone(), false) {
                    self.finish_after_save(ctx, pending.after);
                }
            }
            Some(1) => {
                self.pending_overwrite_save = None;
                if self.save_doc_as_with_continuation(idx, pending.after.clone()) {
                    self.finish_after_save(ctx, pending.after);
                }
            }
            Some(_) => {
                self.pending_overwrite_save = None;
            }
            None => {}
        }
    }

    fn external_change_banner_ui(&mut self, ui: &mut egui::Ui) {
        let status = self.doc().external_status;
        if matches!(status, ExternalFileStatus::Synced) {
            return;
        }
        if matches!(status, ExternalFileStatus::Deleted) && self.doc().deleted_banner_dismissed {
            return;
        }

        let ctx = ui.ctx().clone();
        let spec = theme::current(&ctx);
        let dirty = self.doc().dirty;
        let (accent_col, msg) = match status {
            ExternalFileStatus::Synced => return,
            ExternalFileStatus::Modified { .. } => {
                let text = if dirty {
                    "文件已被其他程序修改，当前文档有未保存的改动。"
                } else {
                    "文件已被其他程序修改。"
                };
                (spec.semantic.warn, text)
            }
            ExternalFileStatus::Deleted => (
                spec.semantic.error,
                "此文件已在磁盘上被删除或移走，保存将按原路径重新创建。",
            ),
        };

        let frame_resp = egui::Frame::new()
            .fill(spec.find_bar_bg)
            .stroke(Stroke::new(1.0, spec.border))
            .inner_margin(Margin::symmetric(12, 7))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
                    ui.label(egui::RichText::new("⚠").strong().color(accent_col));
                    ui.label(egui::RichText::new(msg).color(spec.strong_fg));

                    match status {
                        ExternalFileStatus::Synced => {}
                        ExternalFileStatus::Modified { disk } => {
                            let reload_label = if dirty {
                                "重新加载（放弃我的修改）"
                            } else {
                                "重新加载"
                            };
                            if ui.button(reload_label).clicked() {
                                self.reload_doc_from_disk(&ctx, self.active, None, true);
                            }
                            if ui.button("保留我的版本").clicked() {
                                let doc = self.doc_mut();
                                doc.disk_state = Some(disk);
                                doc.external_status = ExternalFileStatus::Synced;
                                doc.mark_dirty_unmatched();
                            }
                            if ui.button("另存为…").clicked() {
                                self.save_doc_as(self.active);
                            }
                        }
                        ExternalFileStatus::Deleted => {
                            if ui.button("保存（重新创建）").clicked() {
                                self.save_doc(self.active);
                            }
                            if ui.button("另存为…").clicked() {
                                self.save_doc_as(self.active);
                            }
                            if ui.small_button("×").on_hover_text("暂不提示").clicked() {
                                self.doc_mut().deleted_banner_dismissed = true;
                            }
                        }
                    }
                });
            });

        let r = frame_resp.response.rect;
        ui.painter().rect_filled(
            Rect::from_min_max(r.min, pos2(r.left() + 3.0, r.max.y)),
            0.0,
            accent_col,
        );
    }

    fn error_dialog(&mut self, ctx: &egui::Context) {
        let Some(msg) = self.error.clone() else { return };
        egui::Window::new("错误")
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(msg);
                if ui.button("确定").clicked() {
                    self.error = None;
                }
            });
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        if !self.settings_open {
            dialog::reset_dialog_drag_offset(ctx, dialog::settings_dialog_id());
            return;
        }
        let mut open = self.settings_open;
        let mut fonts_changed = false;
        let all_fonts = self.font_catalog.as_ref().map(FontCatalog::all_names).unwrap_or_default();
        let mono_fonts = self.font_catalog.as_ref().map(FontCatalog::mono_names).unwrap_or_default();
        let scanning = self.font_scan_rx.is_some();
        let spec = theme::current(ctx);

        let mut close_clicked = false;
        let mut open_shortcuts = false;
        let mut theme_to_apply: Option<ThemeId> = None;
        let mut zoom_to_apply: Option<f32> = None;
        let mut single_instance_changed = false;
        let mut set_default_clicked = false;
        let mut unregister_clicked = false;
        let prev_sys_titlebar = self.settings.use_system_titlebar;
        let demo_scroll = self.demo_settings_scroll_frames > 0;
        if self.demo_settings_scroll_frames > 0 {
            self.demo_settings_scroll_frames -= 1;
        }

        dialog::dialog_shell(
            ctx,
            dialog::settings_dialog_id(),
            560.0,
            680.0,
            "settings_dialog_scroll",
            "外观与编辑器设置",
            "调整主题、字体与编辑体验，修改即时生效",
            &mut open,
            |ui, section| match section {
                dialog::DialogSection::SubHeader => {}
                dialog::DialogSection::Body => {
                    egui::Frame::new()
                        .inner_margin(Margin::symmetric(16, 14))
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 12.0;

                            // 1. 主题与外观
                            dialog::section_card(ui, "主题与外观", None, |ui| {
                                ui.spacing_mut().item_spacing.y = 6.0;
                                ui.label(egui::RichText::new("当前界面主题").size(12.5).color(spec.muted_fg));

                                let gap = 8.0;
                                let avail_w = ui.available_width();
                                let card_w = if avail_w >= 460.0 {
                                    ((avail_w - gap * 4.0) / 5.0).floor()
                                } else {
                                    ((avail_w - gap * 2.0) / 3.0).floor().max(84.0)
                                };
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = vec2(gap, gap);
                                    for id in ThemeId::ALL {
                                        let selected = self.settings.theme == id;
                                        if dialog::theme_swatch(ui, id, selected, card_w).clicked() && !selected {
                                            theme_to_apply = Some(id);
                                        }
                                    }
                                });

                                dialog::card_divider(ui);

                                dialog::setting_row(ui, "日间热切换偏好", |ui| {
                                    dialog::segmented_control(
                                        ui,
                                        "settings_light_pair_seg",
                                        &mut self.settings.light_theme,
                                        &[
                                            (ThemeId::ZenHorizon, "01 无界疾风"),
                                            (ThemeId::ScarletStreak, "02 白昼疾影"),
                                            (ThemeId::AtelierContrast, "03 半山书房"),
                                        ],
                                    );
                                });

                                dialog::setting_row(ui, "夜间热切换偏好", |ui| {
                                    dialog::segmented_control(
                                        ui,
                                        "settings_dark_pair_seg",
                                        &mut self.settings.dark_theme,
                                        &[
                                            (ThemeId::CarbonGold, "04 黑金疾电"),
                                            (ThemeId::TitaniumGlass, "05 钛晶流光"),
                                        ],
                                    );
                                });

                                let sys_changed = self.settings.use_system_titlebar != self.use_system_titlebar_active;
                                dialog::setting_toggle_row(
                                    ui,
                                    "settings_sys_titlebar_toggle",
                                    "使用系统标题栏",
                                    &mut self.settings.use_system_titlebar,
                                    true,
                                    0,
                                    None,
                                    |ui| {
                                        if sys_changed {
                                            ui.add_space(8.0);
                                            dialog::pill(ui, "重启后生效", spec.semantic.warn);
                                        }
                                    },
                                );
                            });

                            // 2. 字体
                            let font_count_note = (!scanning)
                                .then(|| self.font_catalog.as_ref().map(|c| format!("共 {} 个字体族", c.families.len())))
                                .flatten();
                            dialog::section_card(ui, "字体", font_count_note.as_deref(), |ui| {
                                ui.spacing_mut().item_spacing.y = 4.0;
                                if scanning {
                                    ui.label(egui::RichText::new("正在后台扫描系统字体…").size(12.5).color(spec.muted_fg));
                                } else if self.font_catalog.is_some() {
                                    dialog::setting_row(ui, "筛选字体", |ui| {
                                        dialog::search_input(
                                            ui,
                                            "settings_font_search",
                                            &mut self.font_search,
                                            ui.available_width(),
                                            "输入字体名筛选…",
                                        );
                                    });
                                }

                                let filter = self.font_search.trim().to_ascii_lowercase();
                                let filter_list = |src: &[String]| -> Vec<String> {
                                    if filter.is_empty() {
                                        src.to_vec()
                                    } else {
                                        src.iter().filter(|n| n.to_ascii_lowercase().contains(&filter)).cloned().collect()
                                    }
                                };
                                let filtered_all = filter_list(&all_fonts);
                                let filtered_mono = if mono_fonts.is_empty() { &filtered_all } else { &filter_list(&mono_fonts) };

                                dialog::setting_row(ui, "预览正文字体", |ui| {
                                    fonts_changed |= font_combo(
                                        ui,
                                        "preview_font_combo",
                                        &mut self.settings.preview_font_family,
                                        &filtered_all,
                                        "系统默认（Segoe UI + 微软雅黑）",
                                    );
                                });
                                dialog::setting_row(ui, "编辑器字体", |ui| {
                                    fonts_changed |= font_combo(
                                        ui,
                                        "editor_font_combo",
                                        &mut self.settings.editor_font_family,
                                        &filtered_all,
                                        "系统默认（Consolas + 微软雅黑）",
                                    );
                                });
                                dialog::setting_row(ui, "代码块字体", |ui| {
                                    fonts_changed |= font_combo(
                                        ui,
                                        "code_font_combo",
                                        &mut self.settings.code_font_family,
                                        filtered_mono,
                                        "系统默认（Consolas + 微软雅黑）",
                                    );
                                });
                            });

                            // 3. 排版与缩放
                            dialog::section_card(ui, "排版与缩放", None, |ui| {
                                ui.spacing_mut().item_spacing.y = 4.0;
                                dialog::setting_row(ui, "编辑器字号", |ui| {
                                    let txt = format!("{:.0} pt", self.settings.editor_font_size);
                                    dialog::value_slider(
                                        ui,
                                        "slider_editor_fs",
                                        &mut self.settings.editor_font_size,
                                        10.0..=32.0,
                                        1.0,
                                        &txt,
                                        64.0,
                                    );
                                });
                                dialog::setting_row(ui, "预览字号", |ui| {
                                    let txt = format!("{:.0} pt", self.settings.preview_font_size);
                                    dialog::value_slider(
                                        ui,
                                        "slider_preview_fs",
                                        &mut self.settings.preview_font_size,
                                        10.0..=32.0,
                                        1.0,
                                        &txt,
                                        64.0,
                                    );
                                });
                                dialog::setting_row(ui, "预览行高", |ui| {
                                    let txt = format!("{:.2} ×", self.settings.line_height);
                                    dialog::value_slider(
                                        ui,
                                        "slider_line_height",
                                        &mut self.settings.line_height,
                                        1.2..=2.2,
                                        0.05,
                                        &txt,
                                        64.0,
                                    );
                                });
                                dialog::setting_row(ui, "预览段距", |ui| {
                                    let txt = format!("{:.2} em", self.settings.paragraph_spacing);
                                    dialog::value_slider(
                                        ui,
                                        "slider_para_spacing",
                                        &mut self.settings.paragraph_spacing,
                                        0.3..=1.5,
                                        0.05,
                                        &txt,
                                        64.0,
                                    );
                                });
                                dialog::setting_row(ui, "界面缩放", |ui| {
                                    let pct = (self.settings.ui_zoom * 100.0).round();
                                    let txt = format!("{pct:.0} %");
                                    let (_, committed) = dialog::value_slider(
                                        ui,
                                        "slider_ui_zoom",
                                        &mut self.settings.ui_zoom,
                                        0.75..=2.0,
                                        0.05,
                                        &txt,
                                        64.0,
                                    );
                                    if committed {
                                        zoom_to_apply = Some(self.settings.ui_zoom);
                                    }
                                });

                                dialog::card_divider(ui);

                                let mut limit_width = self.settings.max_content_width > 0.0;
                                if dialog::setting_toggle_row(
                                    ui,
                                    "toggle_limit_width",
                                    "限制最大阅读/编辑行宽（居中显示）",
                                    &mut limit_width,
                                    true,
                                    0,
                                    None,
                                    |_| {},
                                )
                                .changed()
                                {
                                    self.settings.max_content_width = if limit_width { 820.0 } else { 0.0 };
                                }
                                if limit_width {
                                    dialog::setting_row(ui, "  最大行宽", |ui| {
                                        let txt = format!("{:.0} px", self.settings.max_content_width);
                                        dialog::value_slider(
                                            ui,
                                            "slider_max_width",
                                            &mut self.settings.max_content_width,
                                            560.0..=1400.0,
                                            20.0,
                                            &txt,
                                            72.0,
                                        );
                                    });
                                }
                            });

                            // 4. Markdown 与编辑器
                            dialog::section_card(ui, "Markdown 与编辑器", None, |ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                dialog::setting_toggle_row(
                                    ui,
                                    "toggle_sup_sub",
                                    "上标 / 下标（^上标^、~下标~）",
                                    &mut self.settings.sup_sub,
                                    true,
                                    0,
                                    Some("开启后单个 ~ 表示下标，删除线请使用 ~~文本~~"),
                                    |_| {},
                                );
                                dialog::setting_toggle_row(
                                    ui,
                                    "toggle_front_matter",
                                    "预览中显示 YAML Front Matter",
                                    &mut self.settings.front_matter,
                                    true,
                                    0,
                                    None,
                                    |_| {},
                                );
                                dialog::setting_toggle_row(
                                    ui,
                                    "toggle_code_ln",
                                    "代码块显示行号",
                                    &mut self.settings.code_line_numbers,
                                    true,
                                    0,
                                    None,
                                    |_| {},
                                );
                                dialog::setting_toggle_row(
                                    ui,
                                    "toggle_auto_pair",
                                    "自动闭合括号与引号",
                                    &mut self.settings.auto_pair,
                                    true,
                                    0,
                                    None,
                                    |_| {},
                                );
                                dialog::setting_toggle_row(
                                    ui,
                                    "toggle_auto_pair_code",
                                    "代码块内也自动补全",
                                    &mut self.settings.auto_pair_in_code,
                                    self.settings.auto_pair,
                                    1,
                                    None,
                                    |_| {},
                                );
                                dialog::setting_toggle_row(
                                    ui,
                                    "toggle_paste_html",
                                    "粘贴网页/富文本时自动转为 Markdown",
                                    &mut self.settings.paste_html_as_md,
                                    true,
                                    0,
                                    None,
                                    |_| {},
                                );
                                dialog::setting_toggle_row(
                                    ui,
                                    "toggle_restore_tabs",
                                    "启动时恢复上次打开的标签",
                                    &mut self.settings.restore_tabs,
                                    true,
                                    0,
                                    None,
                                    |_| {},
                                );
                                dialog::setting_toggle_row(
                                    ui,
                                    "toggle_auto_reload_external",
                                    "外部修改时自动重新加载",
                                    &mut self.settings.auto_reload_external,
                                    true,
                                    0,
                                    Some("当文件被其他程序修改且当前无未保存改动时自动重载；关闭后改为在顶部提示询问"),
                                    |_| {},
                                );
                                if dialog::setting_toggle_row(
                                    ui,
                                    "toggle_single_instance",
                                    "单窗口模式（双击文件在已有窗口打开）",
                                    &mut self.settings.single_instance,
                                    true,
                                    0,
                                    Some("开启后双击或从命令行打开文件会在当前窗口新建标签；关闭则每次打开新窗口"),
                                    |_| {},
                                )
                                .changed()
                                {
                                    single_instance_changed = true;
                                }

                                dialog::card_divider(ui);

                                let mut interval_f = (self.settings.auto_backup_interval_secs as f32).clamp(0.0, 300.0);
                                let interval_txt = if self.settings.auto_backup_interval_secs == 0 {
                                    "关闭".to_string()
                                } else {
                                    format!("{} 秒", self.settings.auto_backup_interval_secs)
                                };
                                dialog::setting_row(ui, "自动备份间隔（秒）", |ui| {
                                    let (changed, _) = dialog::value_slider(
                                        ui,
                                        "slider_auto_backup_interval",
                                        &mut interval_f,
                                        0.0..=300.0,
                                        5.0,
                                        &interval_txt,
                                        64.0,
                                    );
                                    if changed {
                                        self.settings.auto_backup_interval_secs =
                                            interval_f.round().clamp(0.0, 300.0) as u32;
                                        self.backup_timer_start = None;
                                    }
                                });
                                ui.horizontal(|ui| {
                                    ui.add_space(6.0);
                                    ui.label(
                                        egui::RichText::new("默认 30 秒，设为 0 表示关闭；仅在有未保存改动时于后台生成崩溃恢复快照")
                                            .size(11.5)
                                            .color(spec.muted_fg),
                                    );
                                });
                            });

                            // 5. 字数统计
                            dialog::section_card(ui, "字数统计", None, |ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                dialog::setting_toggle_row(
                                    ui,
                                    "toggle_stats_code",
                                    "统计时排除代码块与行内代码",
                                    &mut self.settings.stats_exclude_code,
                                    true,
                                    0,
                                    None,
                                    |_| {},
                                );
                                dialog::setting_toggle_row(
                                    ui,
                                    "toggle_stats_syntax",
                                    "统计时忽略 Markdown 标记符号",
                                    &mut self.settings.stats_exclude_syntax,
                                    true,
                                    0,
                                    None,
                                    |_| {},
                                );
                            });

                            // 6. 文件关联
                            dialog::section_card(ui, "文件关联", Some(".md / .markdown / .mdown / .mkd"), |ui| {
                                ui.spacing_mut().item_spacing.y = 8.0;
                                let status = self.file_assoc_status;
                                let status_color = match status {
                                    AssocStatus::IsDefault => spec.semantic.success,
                                    AssocStatus::RegisteredPendingDefault => spec.semantic.warn,
                                    AssocStatus::NotRegistered => spec.muted_fg,
                                };
                                dialog::setting_row(ui, "当前状态", |ui| {
                                    dialog::pill(ui, status.label(), status_color);
                                });
                                ui.horizontal(|ui| {
                                    ui.add_space(6.0);
                                    if dialog::primary_button(ui, "设为默认 Markdown 编辑器").clicked() {
                                        set_default_clicked = true;
                                    }
                                    let is_reg = status != AssocStatus::NotRegistered;
                                    if dialog::secondary_button_enabled(ui, "取消关联", is_reg).clicked() {
                                        unregister_clicked = true;
                                    }
                                });
                            });
                        });
                    if demo_scroll {
                        ui.scroll_to_cursor(Some(Align::BOTTOM));
                    }
                }
                dialog::DialogSection::Footer => {
                    if dialog::secondary_button(ui, "自定义快捷键… (Ctrl+K)").clicked() {
                        open_shortcuts = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        if dialog::primary_button(ui, "完成").clicked() {
                            close_clicked = true;
                        }
                    });
                }
            },
        );

        if let Some(id) = theme_to_apply {
            self.set_theme(ctx, id);
        }
        if let Some(z) = zoom_to_apply {
            ctx.set_zoom_factor(z);
        } else if !ctx.input(|i| i.pointer.primary_down())
            && (ctx.zoom_factor() - self.settings.ui_zoom).abs() > 1e-4
        {
            ctx.set_zoom_factor(self.settings.ui_zoom);
        }
        if self.settings.use_system_titlebar != prev_sys_titlebar {
            window_frame::save_startup_use_system_titlebar(APP_NAME, self.settings.use_system_titlebar);
        }
        if single_instance_changed {
            self.on_single_instance_toggled(ctx);
        }
        if set_default_clicked {
            self.set_default_markdown_editor();
        }
        if unregister_clicked {
            self.unregister_file_association();
        }
        if open_shortcuts {
            self.shortcuts_ui.open = true;
        }
        self.settings_open = open && !close_clicked;
        if !self.settings_open {
            dialog::reset_dialog_drag_offset(ctx, dialog::settings_dialog_id());
        }

        if fonts_changed {
            let choice = self.font_choice();
            fonts::apply_choice(ctx, self.font_catalog.as_ref(), &choice);
        }
    }

    fn start_export_dialog(&mut self, ctx: &egui::Context, full_document: bool) {
        let doc = self.doc();
        let stem = doc
            .path
            .as_deref()
            .and_then(Path::file_stem)
            .map(|s| s.to_string_lossy().into_owned())
            .or_else(|| doc.title_hint.clone())
            .unwrap_or_else(|| "export".into());
        let suffix = if full_document { ".html" } else { ".fragment.html" };
        let default_name = format!("{stem}{suffix}");

        let Some(picked) = rfd::FileDialog::new()
            .add_filter("HTML 网页", &["html", "htm"])
            .add_filter("所有文件", &["*"])
            .set_file_name(default_name)
            .save_file()
        else {
            return;
        };

        let out_path = winutil::clean_path(&picked);
        let md = doc.text.clone();
        let export_theme = if full_document && self.settings.export_follow_theme {
            self.settings.theme
        } else {
            ThemeId::ZenHorizon
        };
        let opts = crate::export::ExportOptions {
            full_document,
            theme: export_theme,
            embed_images_base64: full_document && self.settings.export_embed_images,
            sanitize_raw_html: self.settings.export_sanitize_raw_html,
            base_dir: doc.base_dir().map(Path::to_path_buf),
            sup_sub: self.settings.sup_sub,
            fallback_title: stem,
        };
        self.jobs.spawn(ctx.clone(), move || {
            let report = crate::export::export_markdown_with_report(&md, &opts);
            match std::fs::write(&out_path, report.html.as_bytes()) {
                Ok(()) => crate::jobs::JobResult::ExportDone {
                    path: out_path,
                    failed_images: report.failed_images,
                    removed_tags: report.removed_tags,
                    removed_attrs: report.removed_attrs,
                },
                Err(e) => crate::jobs::JobResult::Failed(format!("导出 HTML 失败：{}\n{e}", out_path.display())),
            }
        });
    }

    fn export_dialog_window(&mut self, ctx: &egui::Context) {
        if !self.export_dialog_open {
            return;
        }
        let mut open = self.export_dialog_open;
        let mut do_export = false;
        let mut cancel = false;

        egui::Window::new("导出完整 HTML")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(360.0)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(egui::RichText::new("页面配色").strong());
                ui.horizontal(|ui| {
                    ui.radio_value(&mut self.settings.export_follow_theme, true, "跟随当前主题");
                    ui.radio_value(&mut self.settings.export_follow_theme, false, "固定为浅色主题（01 无界疾风）");
                });
                ui.add_space(8.0);
                ui.label(egui::RichText::new("图片资源").strong());
                ui.checkbox(&mut self.settings.export_embed_images, "将本地图片转为 Base64 内嵌到 HTML")
                    .on_hover_text("开启后可生成单文件 HTML，方便离线分享；关闭则保留相对路径。");
                ui.add_space(8.0);
                ui.label(egui::RichText::new("安全过滤").strong());
                ui.checkbox(&mut self.settings.export_sanitize_raw_html, "过滤文档中的原始 HTML")
                    .on_hover_text("开启后在导出时移除 <script>、<iframe>、<svg> 等危险标签、on* 事件属性及不安全链接，并在导出提示中列出被移除项；默认关闭以保留存量文档中的合法内嵌 HTML。");
                ui.add_space(10.0);
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("选择保存路径并导出…").clicked() {
                        do_export = true;
                    }
                    if ui.button("取消").clicked() {
                        cancel = true;
                    }
                });
            });

        self.export_dialog_open = open && !cancel && !do_export;
        if do_export {
            self.start_export_dialog(ctx, true);
        }
    }

    fn recovery_dialog_window(&mut self, ctx: &egui::Context) {
        let backdrop_active = self.recovery_dialog_open && !self.settings_open && !self.shortcuts_ui.open;
        dialog::paint_single_dialog_backdrop(ctx, dialog::recovery_dialog_id(), backdrop_active);

        if !self.recovery_dialog_open || self.recovery_items.is_empty() {
            if self.recovery_items.is_empty() {
                self.recovery_dialog_open = false;
            }
            dialog::reset_dialog_drag_offset(ctx, dialog::recovery_dialog_id());
            return;
        }

        enum RecoveryAction {
            RestoreOne(usize),
            DiscardOne(usize),
            RestoreAll,
            DiscardAll,
        }

        let mut open = self.recovery_dialog_open;
        let mut action: Option<RecoveryAction> = None;
        let spec = theme::current(ctx);
        let now_unix = Settings::now_unix_secs();
        let subtitle = format!("检测到 {} 个未正常退出的文档快照，请选择恢复或丢弃", self.recovery_items.len());

        dialog::dialog_shell(
            ctx,
            dialog::recovery_dialog_id(),
            600.0,
            520.0,
            "recovery_dialog_scroll",
            "恢复未保存的文档",
            &subtitle,
            &mut open,
            |ui, section| match section {
                dialog::DialogSection::SubHeader => {}
                dialog::DialogSection::Body => {
                    egui::Frame::new()
                        .inner_margin(Margin::symmetric(16, 12))
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 10.0;
                            for (idx, item) in self.recovery_items.iter().enumerate() {
                                let status_col = match item.disk_comparison {
                                    DiskComparison::DiffersFromDisk => spec.semantic.warn,
                                    DiskComparison::FileMissing | DiskComparison::DiskUnreadable => spec.semantic.error,
                                    DiskComparison::MatchesDisk => spec.semantic.success,
                                    DiskComparison::Unnamed => spec.accent,
                                };
                                let path_text = item
                                    .meta
                                    .path
                                    .as_ref()
                                    .map(|p| p.display().to_string())
                                    .unwrap_or_else(|| "未命名文档（无原文件路径）".to_string());
                                let time_text = format!(
                                    "上次备份：{}",
                                    backup::format_snapshot_time(item.meta.timestamp_unix, now_unix)
                                );

                                let card_resp = egui::Frame::new()
                                    .fill(spec.dialog.card_bg)
                                    .stroke(Stroke::new(1.0, spec.dialog.card_border))
                                    .corner_radius(egui::CornerRadius::same(8))
                                    .inner_margin(Margin::symmetric(14, 10))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.push_id(("recovery_item", item.meta.uid, idx), |ui| {
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    egui::RichText::new(&item.meta.title)
                                                        .size(13.5)
                                                        .strong()
                                                        .color(spec.strong_fg),
                                                );
                                                dialog::pill(ui, item.disk_comparison.label(), status_col);
                                                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                                    if dialog::danger_button(ui, "丢弃", false).clicked() {
                                                        action = Some(RecoveryAction::DiscardOne(idx));
                                                    }
                                                    if dialog::secondary_button(ui, "恢复").clicked() {
                                                        action = Some(RecoveryAction::RestoreOne(idx));
                                                    }
                                                });
                                            });
                                            ui.add_space(4.0);
                                            ui.label(egui::RichText::new(path_text).size(12.0).color(spec.text_fg));
                                            ui.add_space(2.0);
                                            ui.label(egui::RichText::new(time_text).size(11.5).color(spec.muted_fg));
                                        });
                                    });
                                if let Some(hi) = spec.dialog.glass_highlight {
                                    let r = card_resp.response.rect;
                                    ui.painter().hline(
                                        (r.left() + 8.0)..=(r.right() - 8.0),
                                        r.top() + 0.6,
                                        Stroke::new(1.0, hi),
                                    );
                                }
                            }
                        });
                }
                dialog::DialogSection::Footer => {
                    if dialog::danger_button(ui, "全部丢弃", false).clicked() {
                        action = Some(RecoveryAction::DiscardAll);
                    }
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        if dialog::primary_button(ui, "全部恢复").clicked() {
                            action = Some(RecoveryAction::RestoreAll);
                        }
                    });
                }
            },
        );

        self.recovery_dialog_open = open;
        if let Some(act) = action {
            match act {
                RecoveryAction::RestoreOne(idx) => {
                    if idx < self.recovery_items.len() {
                        let item = self.recovery_items.remove(idx);
                        self.restore_recovery_item(item);
                    }
                }
                RecoveryAction::DiscardOne(idx) => {
                    if idx < self.recovery_items.len() {
                        let item = self.recovery_items.remove(idx);
                        backup::delete_snapshot_files(&item.content_path, &item.meta_path);
                    }
                }
                RecoveryAction::RestoreAll => {
                    let items = std::mem::take(&mut self.recovery_items);
                    for item in items {
                        self.restore_recovery_item(item);
                    }
                }
                RecoveryAction::DiscardAll => {
                    let items = std::mem::take(&mut self.recovery_items);
                    for item in items {
                        backup::delete_snapshot_files(&item.content_path, &item.meta_path);
                    }
                }
            }
            if self.recovery_items.is_empty() {
                self.recovery_dialog_open = false;
            }
        }
        if !self.recovery_dialog_open {
            dialog::reset_dialog_drag_offset(ctx, dialog::recovery_dialog_id());
        }
    }

    fn stats_popup_window(&mut self, ctx: &egui::Context) {
        if !self.stats_popup_open || self.doc().is_special() {
            return;
        }
        let mut open = self.stats_popup_open;
        let doc = self.doc();
        let (title_note, s) = match doc.stats.sel {
            Some(sel) => ("当前选区", sel),
            None => ("全文", doc.stats.full),
        };
        let ppp = ctx.pixels_per_point().max(1.0);
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        let bot_occluded_pt =
            window_frame::bottom_frame_occluded_px(self.use_system_titlebar_active, maximized, ppp) / ppp;
        let popup_offset = [CHROME.stats_popup_offset[0], CHROME.stats_popup_offset[1] - bot_occluded_pt];
        egui::Window::new("字数统计")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::RIGHT_BOTTOM, popup_offset)
            .show(ctx, |ui| {
                ui.weak(format!("统计范围：{title_note}（已排除 Front Matter）"));
                ui.add_space(4.0);
                egui::Grid::new("stats_detail_grid").num_columns(2).spacing([24.0, 4.0]).show(ui, |ui| {
                    ui.label("总字数（中文 + 英文词）");
                    ui.strong(stats::format_thousands(s.words));
                    ui.end_row();
                    ui.label("中日韩字符");
                    ui.label(stats::format_thousands(s.cjk_chars));
                    ui.end_row();
                    ui.label("英文词数");
                    ui.label(stats::format_thousands(s.en_words));
                    ui.end_row();
                    ui.label("字符数（含空格）");
                    ui.label(stats::format_thousands(s.chars_with_spaces));
                    ui.end_row();
                    ui.label("字符数（不含空格）");
                    ui.label(stats::format_thousands(s.chars_no_spaces));
                    ui.end_row();
                    ui.label("行数");
                    ui.label(stats::format_thousands(s.lines));
                    ui.end_row();
                    ui.label("段落数");
                    ui.label(stats::format_thousands(s.paragraphs));
                    ui.end_row();
                    ui.label("预计阅读时长");
                    ui.label(stats::format_read_time(s.read_minutes, s.words));
                    ui.end_row();
                });
                ui.separator();
                ui.checkbox(&mut self.settings.stats_exclude_code, "排除代码块");
                ui.checkbox(&mut self.settings.stats_exclude_syntax, "忽略 Markdown 标记");
            });
        self.stats_popup_open = open;
    }

    fn self_test_screenshot(&mut self, ctx: &egui::Context) {
        let Some(shot) = self.shot.as_mut() else { return };
        shot.frames += 1;
        let frames = shot.frames;
        let commands = if !shot.ran_commands && frames == 4 {
            shot.ran_commands = true;
            Some(shot.commands.clone())
        } else {
            None
        };
        if frames == 20 {
            let (path, ctx2) = (shot.path.clone(), ctx.clone());
            ctx.request_screenshot(move |img| {
                let [w, h] = img.size;
                let _ = image::save_buffer(&path, img.as_raw(), w as u32, h as u32, image::ColorType::Rgba8);
                ctx2.send_viewport_cmd(egui::ViewportCommand::Close);
            });
        }
        if frames < 20 {
            ctx.request_repaint();
        }
        if let Some(cmds) = commands {
            for id in cmds {
                if id == "open_menu" {
                    self.open_menu_once = true;
                } else if id == "open_theme_menu" {
                    self.open_theme_menu_once = true;
                } else if id == "demo_shortcuts_states" {
                    // 演示已修改、未绑定、录制态与冲突提示条（仅截图自测触发）
                    self.keymap.set(Command::NewTab, Some(crate::keymap::Shortcut::new(true, true, false, egui::Key::F5)));
                    self.keymap.set(Command::CloseTab, None);
                    self.shortcuts_ui.debug_set_capturing(Some(Command::New));
                    self.shortcuts_ui.debug_set_conflict(
                        Command::Open,
                        Command::Save,
                        crate::keymap::Shortcut::new(true, false, false, egui::Key::S),
                    );
                } else if id == "demo_settings_scroll_bottom" {
                    // 仅截图自测：将设置窗口内滑块与开关状态设为代表性演示并向下滚动以展示下半部分卡片
                    self.settings.max_content_width = 860.0;
                    self.settings.use_system_titlebar = !self.use_system_titlebar_active;
                    self.settings.sup_sub = true;
                    self.demo_settings_scroll_frames = 6;
                } else if id == "demo_welcome_recents" {
                    let now = Settings::now_unix_secs();
                    self.settings.recent_files = vec![
                        RecentFile {
                            path: PathBuf::from(r"C:\Notes\Tech-Notes\ThunderMD 渲染管线优化.md"),
                            pinned: true,
                            last_opened_unix: now.saturating_sub(720),
                        },
                        RecentFile {
                            path: PathBuf::from(r"C:\Notes\Reading\2026 年度阅读书单.md"),
                            pinned: false,
                            last_opened_unix: now.saturating_sub(90_000),
                        },
                        RecentFile {
                            path: PathBuf::from(r"C:\Docs\Product-Docs\API 接口规范 v2.md"),
                            pinned: false,
                            last_opened_unix: now.saturating_sub(3 * 86_400),
                        },
                        RecentFile {
                            path: PathBuf::from(r"C:\Work\个人周报-W48.md"),
                            pinned: false,
                            last_opened_unix: now.saturating_sub(6 * 86_400),
                        },
                    ];
                } else if let Some(cmd) = Command::from_id(&id) {
                    self.run_command(ctx, cmd);
                }
            }
        }
    }

    fn bench_pre_frame(&mut self) -> Option<Instant> {
        let b = self.bench.as_mut()?;
        let now = Instant::now();
        b.frame += 1;
        if b.frame > 5 && b.frame <= 205 {
            if let Some(prev) = b.last_frame_start {
                b.wall_ms.push(now.duration_since(prev).as_secs_f64() * 1000.0);
            }
            b.last_frame_start = Some(now);
            if b.mode == BenchMode::Typing {
                let ch = if b.frame.is_multiple_of(2) { "a" } else { "字" };
                let doc = self.doc_mut();
                let pos = doc.text.len() / 2;
                let mut safe = pos;
                while safe > 0 && !doc.text.is_char_boundary(safe) {
                    safe -= 1;
                }
                doc.text.insert_str(safe, ch);
                doc.bump_version();
            }
            return Some(now);
        }
        None
    }

    fn bench_post_frame(&mut self, ctx: &egui::Context, cpu_start: Option<Instant>) {
        let chars = self.doc().text.chars().count();
        let lines = self.doc().text.lines().count();
        let parse_ms = self.doc().parsed.last_parse_ms();
        let Some(b) = self.bench.as_mut() else { return };
        if let Some(start) = cpu_start {
            b.cpu_ms.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        if b.frame < 206 {
            ctx.request_repaint();
        } else if b.frame == 206 {
            let report = format_bench_report(b.mode.as_str(), chars, lines, parse_ms, &b.cpu_ms, &b.wall_ms);
            if let Some(p) = &b.out_path {
                let _ = std::fs::write(p, &report);
            }
            println!("{report}");
            self.allow_close = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

fn font_combo(
    ui: &mut egui::Ui,
    id_salt: &str,
    selected: &mut String,
    names: &[String],
    default_label: &str,
) -> bool {
    let mut changed = false;
    let display = if selected.is_empty() {
        default_label.to_string()
    } else {
        selected.clone()
    };
    let w = ui.available_width().min(290.0);
    dialog::styled_combo(ui, id_salt, w, &display, |ui| {
        if ui.selectable_label(selected.is_empty(), default_label).clicked() && !selected.is_empty() {
            selected.clear();
            changed = true;
        }
        for name in names {
            if ui.selectable_label(selected == name, name).clicked() && selected != name {
                *selected = name.clone();
                changed = true;
            }
        }
    });
    changed
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn format_bench_report(
    mode: &str,
    chars: usize,
    lines: usize,
    parse_ms: f32,
    cpu: &[f64],
    wall: &[f64],
) -> String {
    let mut cpu_s = cpu.to_vec();
    let mut wall_s = wall.to_vec();
    cpu_s.sort_by(f64::total_cmp);
    wall_s.sort_by(f64::total_cmp);
    let avg = |v: &[f64]| if v.is_empty() { 0.0 } else { v.iter().sum::<f64>() / v.len() as f64 };
    format!(
        "THUNDERMD_BENCH={mode} chars={chars} lines={lines} samples={} parse_ms={parse_ms:.2}\ncpu_ms:  avg={:.2} p50={:.2} p95={:.2}\nwall_ms: avg={:.2} p50={:.2} p95={:.2}\n",
        cpu.len(),
        avg(cpu),
        percentile(&cpu_s, 0.50),
        percentile(&cpu_s, 0.95),
        avg(wall),
        percentile(&wall_s, 0.50),
        percentile(&wall_s, 0.95),
    )
}

pub(crate) fn build_10k_rich_bench_doc(img_url: Option<&str>) -> String {
    use std::fmt::Write as _;

    let img = img_url.unwrap_or("bytes://thundermd/local-demo.png");
    let mut s = String::with_capacity(420_000);
    for i in 1..=435usize {
        let _ = writeln!(s, "## 第 {i} 章：性能基准测试\n");
        let _ = writeln!(
            s,
            "这是一段用于测试 **1万行** Markdown 编辑器性能基准的样本，包含 *斜体*、`行内代码` 与 [示例链接](https://example.com) 等中英文混排内容。\n"
        );
        let _ = writeln!(
            s,
            "```rust\n\
             fn bench_sample_{i}(n: usize) -> usize {{\n\
                 let mut sum = 0usize;\n\
                 for k in 0..n {{\n\
                     sum += k * 2 + 1;\n\
                 }}\n\
                 sum\n\
             }}\n\
             ```\n"
        );
        let _ = writeln!(
            s,
            "| 指标 | 编辑态 | 分屏态 | 备注 |\n\
             |---|---|---|---|\n\
             | 高亮耗时 | 0.8 ms | 1.1 ms | 第 {i} 节 |\n\
             | 预览布局 | 1.2 ms | 1.5 ms | 缓存命中 |\n"
        );
        let _ = writeln!(
            s,
            "- 列表项一：Rust + egui 渲染管线校验\n\
             - [ ] 待办事项：检查第 {i} 节虚拟化高度复用\n\
             - [x] 已完成：解析结构与样式构建\n"
        );
        if i % 10 == 0 {
            let _ = writeln!(s, "![基准示例图]({img})\n");
        }
    }
    s
}

fn build_100k_bench_doc() -> String {
    let chunk = "## 性能测试章节\n\n这是一段用于测试 **10万字** Markdown 编辑器输入性能的样本，包含 `行内代码`、[示例链接](https://example.com) 与常规中英文混排段落。\n\n- 列表项一：Rust + egui 渲染管线\n- 列表项二：按版本号缓存语法高亮\n\n";
    let mut s = String::with_capacity(140_000);
    while s.chars().count() < 100_000 {
        s.push_str(chunk);
    }
    s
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

        let polled = self.jobs.poll();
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
                }
                Err(crate::jobs::FileLoadError::Io(msg)) => {
                    if !loaded.silent {
                        self.error = Some(msg);
                    }
                }
                Err(crate::jobs::FileLoadError::UnrecognizedEncoding(p)) => {
                    if !loaded.silent {
                        self.queue_decode_fallback(p);
                    }
                }
            }
        }
        if let Some(e) = polled.error {
            self.error = Some(e);
        }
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
        if !self.doc().is_special() {
            let sel_chars = editor::current_selection_chars(ctx, self.doc().uid, &self.doc().text);
            let doc = self.doc_mut();
            if doc.find.open {
                doc.find.ensure_updated(ctx, &doc.text, doc.version, false);
            }
            doc.stats.ensure_full(ctx, &doc.text, doc.version, stats_opts, doc.last_edit_at);
            let sel_bytes = (sel_chars.start < sel_chars.end).then(|| {
                editor::char_to_byte(&doc.text, sel_chars.start)..editor::char_to_byte(&doc.text, sel_chars.end)
            });
            doc.stats.update_selection(&doc.text, doc.version, sel_bytes, stats_opts);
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
            let pcfg = ParseConfig { theme, font_size, line_height, para_spacing, opts: &opts, immediate };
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
        let bot_occluded_px =
            window_frame::bottom_frame_occluded_px(self.use_system_titlebar_active, maximized, ppp);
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

            let (act_opt, sb_w) = self.sidebar.show(
                ui,
                ctx,
                &mut self.settings.sidebar_tab,
                active_path.as_deref(),
                doc_uid,
                &headings,
                top_byte,
            );
            self.sidebar_width = sb_w;
            if let Some(act) = act_opt {
                match act {
                    SidebarAction::OpenFile(p) => self.open_file(p),
                    SidebarAction::OpenFolder => self.run_command(ctx, Command::OpenFolder),
                    SidebarAction::Renamed { old, new } => self.sync_tabs_after_rename(&old, &new),
                    SidebarAction::Deleted(p) => self.sync_tabs_after_delete(&p),
                    SidebarAction::JumpToOutline { anchor, byte_offset } => {
                        let doc = self.doc_mut();
                        doc.preview.scroll_to(anchor);
                        doc.pending_selection = Some(byte_offset..byte_offset);
                        doc.scroll_to_selection = true;
                    }
                }
            }
        }

        self.editor_rect = Rect::NOTHING;
        self.preview_rect = Rect::NOTHING;

        egui::CentralPanel::default()
            .frame(Frame::NONE.inner_margin(Margin::ZERO))
            .show(ui, |ui| {
                let spec = theme::current(ctx);
                let central_rect = ui.available_rect_before_wrap();
                let bg = match spec.divider {
                    DividerStyle::GlassInset { chassis_bg, .. } => chassis_bg,
                    _ => spec.canvas_bg,
                };
                ui.painter().rect_filled(central_rect, 0.0, bg);

                if self.doc().is_manual {
                    self.manual_pane(ui);
                    return;
                }

                let avail = ui.available_rect_before_wrap();
                let render_pane = |ui: &mut egui::Ui, outer_rect: Rect, body: &mut dyn FnMut(&mut egui::Ui)| {
                    let inner_rect = outer_rect.shrink(PANE_INSET);
                    if let DividerStyle::GlassInset {
                        plate_bg,
                        rim_stroke,
                        top_highlight,
                        radius,
                        ..
                    } = spec.divider
                    {
                        ui.painter().rect_filled(inner_rect, radius, plate_bg);
                        ui.painter()
                            .rect_stroke(inner_rect, radius, Stroke::new(1.0, rim_stroke), StrokeKind::Inside);
                        ui.painter().hline(
                            (inner_rect.left() + radius)..=(inner_rect.right() - radius),
                            inner_rect.top() + 0.6,
                            Stroke::new(1.0, top_highlight),
                        );
                    }
                    let mut child = ui.new_child(
                        UiBuilder::new()
                            .max_rect(inner_rect)
                            .layout(egui::Layout::top_down(Align::Min)),
                    );
                    child.set_clip_rect(ui.clip_rect().intersect(inner_rect));
                    body(&mut child);
                };

                if self.doc().is_welcome {
                    render_pane(ui, avail, &mut |ui| self.welcome_pane(ui));
                    return;
                }

                self.external_change_banner_ui(ui);

                if self.settings.mode != ViewMode::Preview {
                    let find_action = find::bar_ui(ui, &mut self.doc_mut().find);
                    if let Some(act) = find_action {
                        match act {
                            FindAction::JumpTo(r) => {
                                let doc = self.doc_mut();
                                doc.pending_selection = Some(r);
                                doc.scroll_to_selection = true;
                            }
                            FindAction::ReplaceCurrent => self.replace_current(ctx),
                            FindAction::ReplaceAll => self.replace_all(ctx),
                            FindAction::Close => {
                                let doc = self.doc_mut();
                                doc.find.open = false;
                                ctx.memory_mut(|m| m.request_focus(editor::editor_id(doc.uid)));
                            }
                        }
                    }
                }

                let avail = ui.available_rect_before_wrap();
                match self.settings.mode {
                    ViewMode::Edit => {
                        render_pane(ui, avail, &mut |ui| self.editor_pane(ui));
                    }
                    ViewMode::Preview => {
                        render_pane(ui, avail, &mut |ui| self.preview_pane(ui));
                    }
                    ViewMode::Split => {
                        let mid_x = avail.center().x.round();
                        let left_rect = Rect::from_min_max(avail.min, pos2(mid_x, avail.max.y));
                        let right_rect = Rect::from_min_max(pos2(mid_x, avail.min.y), avail.max);
                        render_pane(ui, left_rect, &mut |ui| self.editor_pane(ui));
                        render_pane(ui, right_rect, &mut |ui| self.preview_pane(ui));

                        match spec.divider {
                            DividerStyle::Dotted { color, step } => {
                                theme::paint_dotted_vline(ui.painter(), mid_x, avail.top(), avail.bottom(), color, step);
                            }
                            DividerStyle::Solid(color) => {
                                ui.painter().vline(mid_x, avail.y_range(), Stroke::new(1.0, color));
                            }
                            DividerStyle::GlassInset { .. } => {}
                        }
                    }
                }
            });

        self.jobs.floating_banner_ui(ctx);
        self.notice_banner_ui(ctx);
        self.confirm_dialog(ctx);
        self.decode_fallback_dialog(ctx);
        self.large_file_confirm_dialog(ctx);
        self.utf8_save_dialog(ctx);
        self.overwrite_save_dialog(ctx);
        self.error_dialog(ctx);
        self.export_dialog_window(ctx);
        self.recovery_dialog_window(ctx);
        dialog::paint_backdrop_and_sync_layers(ctx, self.settings_open, self.shortcuts_ui.open);
        self.settings_window(ctx);
        self.shortcuts_ui.window_ui(ctx, &mut self.keymap, &mut self.error);
        self.stats_popup_window(ctx);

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
        if self.shot.is_none() && self.bench.is_none() {
            window_frame::save_startup_use_system_titlebar(APP_NAME, self.settings.use_system_titlebar);
            single_instance::save_startup_single_instance(APP_NAME, self.settings.single_instance);
            self.settings.keybindings = self.keymap.to_overrides();
            if self.settings.restore_tabs {
                let mut paths = Vec::new();
                let mut active = 0usize;
                for (i, d) in self.docs.iter().enumerate() {
                    if let Some(p) = &d.path {
                        if i == self.active {
                            active = paths.len();
                        }
                        paths.push(p.clone());
                    }
                }
                self.settings.session_paths = paths;
                self.settings.session_active = active;
                self.settings.session_manual_open = self.docs.iter().any(|d| d.is_manual);
                self.settings.session_manual_active = self.doc().is_manual;
            }
            eframe::set_value(storage, eframe::APP_KEY, &self.settings);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::LineEnding;

    #[test]
    fn disk_roundtrip_preserves_encoding_bom_and_line_ending() {
        let dir = std::env::temp_dir().join(format!("thundermd_app_roundtrip_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let (gbk_crlf, _, _) = encoding_rs::GBK.encode("# 标题\r\n正文\r\n");
        let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
        utf8_bom.extend_from_slice("# 标题\r\n正文\r\n".as_bytes());
        let mut utf16_le = vec![0xFF, 0xFE];
        for u in "# 标题 ⚡\r\n正文\r\n".encode_utf16() {
            utf16_le.extend_from_slice(&u.to_le_bytes());
        }
        let mut utf16_be = vec![0xFE, 0xFF];
        for u in "# 标题 ⚡\n正文\n".encode_utf16() {
            utf16_be.extend_from_slice(&u.to_be_bytes());
        }

        let cases: &[(&str, &[u8], TextEncoding, bool, LineEnding)] = &[
            ("gbk.md", &gbk_crlf, TextEncoding::Gbk, false, LineEnding::CrLf),
            ("utf8_bom.md", &utf8_bom, TextEncoding::Utf8, true, LineEnding::CrLf),
            ("utf8_lf.md", "# 标题\n正文\n".as_bytes(), TextEncoding::Utf8, false, LineEnding::Lf),
            ("utf16_le.md", &utf16_le, TextEncoding::Utf16Le, true, LineEnding::CrLf),
            ("utf16_be.md", &utf16_be, TextEncoding::Utf16Be, true, LineEnding::Lf),
        ];

        for &(name, raw, enc, bom, le) in cases {
            let p = dir.join(name);
            std::fs::write(&p, raw).unwrap();
            let doc = match MdApp::read_doc_from_disk(&p) {
                Ok(d) => d,
                Err(_) => panic!("failed to decode {name}"),
            };
            assert_eq!(doc.encoding(), enc, "{name}");
            assert_eq!(doc.has_bom(), bom, "{name}");
            assert_eq!(doc.line_ending(), le, "{name}");
            assert!(!doc.text.contains("\r\n"), "{name} internal text must use LF");

            let out = encoding::encode_text_bytes(&doc.text, doc.encoding(), doc.has_bom(), doc.line_ending()).unwrap();
            file_io::atomic_write(&p, &out).unwrap();
            assert_eq!(std::fs::read(&p).unwrap(), raw, "{name} bytes mismatch after save");
        }

        let new_doc = Document::new_empty();
        assert_eq!(new_doc.encoding(), TextEncoding::Utf8);
        assert!(!new_doc.has_bom());
        assert_eq!(new_doc.line_ending(), LineEnding::Lf);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reload_read_preserves_encoding_bom_and_line_ending() {
        let dir = std::env::temp_dir().join(format!("thundermd_app_reload_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let p = dir.join("gbk_reload.md");
        let (v1, _, _) = encoding_rs::GBK.encode("# 初始标题\r\n第一版\r\n");
        std::fs::write(&p, &v1).unwrap();
        let doc = match MdApp::read_doc_from_disk(&p) {
            Ok(d) => d,
            Err(_) => panic!("failed to read initial GBK file"),
        };
        let state1 = doc.disk_state.expect("disk_state should be populated on read");
        assert_eq!(doc.encoding(), TextEncoding::Gbk);
        assert_eq!(doc.line_ending(), LineEnding::CrLf);

        let (v2, _, _) = encoding_rs::GBK.encode("# 外部修改后标题\r\n第二版内容\r\n");
        std::fs::write(&p, &v2).unwrap();
        let (decoded2, state2) = match MdApp::read_decoded_with_state(&p) {
            Ok(pair) => pair,
            Err(_) => panic!("failed to reload GBK file"),
        };
        assert_eq!(decoded2.encoding, TextEncoding::Gbk);
        assert!(!decoded2.has_bom);
        assert_eq!(decoded2.line_ending, LineEnding::CrLf);
        assert_eq!(decoded2.text, "# 外部修改后标题\n第二版内容\n");
        assert_ne!(state2.content_hash, state1.content_hash);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore]
    fn perf_bench_suite() {
        let root = std::env::temp_dir().join(format!("thundermd_perf_bench_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let doc_dir = root.join("doc");
        let assets_dir = doc_dir.join("assets");
        let big_dir = root.join("big_dir");
        let articles_ws = root.join("articles_ws");
        std::fs::create_dir_all(&assets_dir).unwrap();
        std::fs::create_dir_all(&big_dir).unwrap();
        std::fs::create_dir_all(&articles_ws).unwrap();

        let img = image::RgbaImage::from_raw(
            2,
            2,
            vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255],
        )
        .unwrap();
        img.save(assets_dir.join("sample.png")).unwrap();

        for i in 0..500 {
            std::fs::write(big_dir.join(format!("file_{i:04}.md")), "# Title\nbody\n").unwrap();
        }
        for i in 0..300 {
            std::fs::write(
                articles_ws.join(format!("art_{i:04}.md")),
                format!("# 文章 {i}\n\n这是第 {i} 篇用于侧边栏扫描基准测试的 Markdown 文章。\n"),
            )
            .unwrap();
        }

        let text = build_10k_rich_bench_doc(Some("assets/sample.png"));
        let lines = text.lines().count();
        assert!(lines >= 9500, "expected ~10k lines, got {lines}");

        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        crate::theme::apply(&ctx, ThemeId::ZenHorizon);
        let mut warm = ctx.run_ui(egui::RawInput::default(), |_| {});
        warm.textures_delta.clear();

        let th = crate::markdown::Theme::from_theme(ThemeId::ZenHorizon, 16.0, 1.6, 0.75);
        let opts = ParseOptions { sup_sub: false, front_matter: true };

        let t0 = Instant::now();
        for _ in 0..5 {
            let _ = std::hint::black_box(crate::markdown::parse(&text, &th, &opts));
        }
        let parse_10k_ms = t0.elapsed().as_secs_f64() * 1000.0 / 5.0;

        // P1: Highlighter idle path (layout_galley with version + fingerprint + Arc<Galley> cache)
        let mut hl = crate::highlight::Highlighter::default();
        let font = FontId::new(15.0, egui::FontFamily::Name("editor".into()));
        let mut warm_p1 = ctx.run_ui(egui::RawInput::default(), |ui| {
            let _ = hl.layout_galley(ui, 1, &text, ThemeId::ZenHorizon, &font, 720.0, None, false);
        });
        warm_p1.textures_delta.clear();
        let t1 = Instant::now();
        let mut p1_out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for _ in 0..100 {
                let _ = std::hint::black_box(hl.layout_galley(
                    ui,
                    1,
                    &text,
                    ThemeId::ZenHorizon,
                    &font,
                    720.0,
                    None,
                    false,
                ));
            }
        });
        p1_out.textures_delta.clear();
        let p1_highlight_idle_ms = t1.elapsed().as_secs_f64() * 1000.0 / 100.0;

        // P2: Editor with open Find bar (idle)
        let mut doc = Document::from_file(doc_dir.join("bench_10k.md"), text.clone());
        doc.find.open = true;
        doc.find.query = "性能基准".into();
        doc.find.ensure_updated(&ctx, &doc.text, doc.version, true);
        let ed_cfg = EditorConfig {
            font_size: 15.0,
            max_content_width: 0.0,
            auto_pair: true,
            auto_pair_in_code: true,
            paste_html_as_md: false,
            base_dir: Some(doc_dir.clone()),
        };
        let mut run_ed = || {
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(720.0, 800.0))),
                focused: true,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let _ = editor::show(ui, &mut doc, &ed_cfg);
                });
            });
            out.textures_delta.clear();
        };
        for _ in 0..3 {
            run_ed();
        }
        let t2 = Instant::now();
        for _ in 0..30 {
            run_ed();
        }
        let p2_editor_find_idle_ms = t2.elapsed().as_secs_f64() * 1000.0 / 30.0;

        // P3: Preview reparse height cache behavior (edit paragraph 1 and alternate doc_key)
        let mut text_b = text.clone();
        if let Some(pos) = text_b.find("1万行") {
            text_b.insert(pos, '!');
        }
        let doc_a = crate::markdown::parse(&text, &th, &opts);
        let doc_b = crate::markdown::parse(&text_b, &th, &opts);
        let mut preview = crate::preview::PreviewState::default();
        let preview_opts = PreviewOptions {
            base_dir: Some(&doc_dir),
            code_line_numbers: true,
            max_content_width: 0.0,
            allow_local_open: true,
            pending_images: None,
        };
        let mut run_prev = |d: &crate::markdown::Doc, key: u64| {
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(720.0, 800.0))),
                focused: true,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let _ = preview.ui(ui, 99, d, &th, key, preview_opts);
                });
            });
            out.textures_delta.clear();
        };
        run_prev(&doc_a, 1);
        run_prev(&doc_a, 1);
        let t3 = Instant::now();
        for i in 0..20u64 {
            let d = if i.is_multiple_of(2) { &doc_b } else { &doc_a };
            run_prev(d, 2 + i);
        }
        let p3_preview_reparse_ms = t3.elapsed().as_secs_f64() * 1000.0 / 20.0;

        // P4: FilesState 500-file directory render loop
        let mut files = crate::sidebar::files::FilesState::default();
        files.set_root(Some(&big_dir));
        let mut run_files = || {
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(260.0, 800.0))),
                focused: true,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let _ = files.ui(ui, &ctx, None);
                });
            });
            out.textures_delta.clear();
        };
        for _ in 0..20 {
            run_files();
            std::thread::sleep(Duration::from_millis(5));
        }
        let t4 = Instant::now();
        for _ in 0..200 {
            run_files();
        }
        let p4_files_frame_ms = t4.elapsed().as_secs_f64() * 1000.0 / 200.0;

        // P5: ArticlesState incremental scan (300 files cached)
        let mut articles = crate::sidebar::articles::ArticlesState::default();
        articles.set_root(&ctx, Some(&articles_ws));
        while articles.is_scanning() {
            articles.poll(&ctx);
            std::thread::sleep(Duration::from_millis(2));
        }
        let t5 = Instant::now();
        for _ in 0..10 {
            articles.trigger_scan(&ctx);
            while articles.is_scanning() {
                articles.poll(&ctx);
                std::thread::yield_now();
            }
        }
        let p5_articles_scan_ms = t5.elapsed().as_secs_f64() * 1000.0 / 10.0;

        println!(
            "PERF_BENCH_SUITE lines={lines} chars={}\n\
             parse_10k_ms={parse_10k_ms:.3}\n\
             p1_highlight_idle_ms={p1_highlight_idle_ms:.3}\n\
             p2_editor_find_idle_ms={p2_editor_find_idle_ms:.3}\n\
             p3_preview_reparse_ms={p3_preview_reparse_ms:.3}\n\
             p4_files_frame_ms={p4_files_frame_ms:.3}\n\
             p5_articles_scan_ms={p5_articles_scan_ms:.3}",
            text.chars().count()
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn classify_open_size_respects_2mb_and_20mb_thresholds() {
        assert_eq!(classify_open_size(0), OpenFileStrategy::Sync);
        assert_eq!(classify_open_size(2 * 1024 * 1024), OpenFileStrategy::Sync);
        assert_eq!(classify_open_size(2 * 1024 * 1024 + 1), OpenFileStrategy::Async);
        assert_eq!(classify_open_size(20 * 1024 * 1024), OpenFileStrategy::Async);
        assert_eq!(
            classify_open_size(20 * 1024 * 1024 + 1),
            OpenFileStrategy::ConfirmThenAsync
        );
    }
}
