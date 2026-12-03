//! VS Code 式居中命令面板（Ctrl+Shift+P）与快速打开文件（Ctrl+P）。

use crate::commands::Command;
use crate::dialog;
use crate::keymap::Keymap;
use crate::markdown::bold_family;
use crate::settings::RecentFile;
use crate::sidebar::files::{is_markdown_file, natural_cmp, path_starts_with_ci, paths_eq};
use crate::theme::{self, TOP_BAR_H};
use crate::winutil;
use eframe::egui::{
    self, Align, Align2, CornerRadius, CursorIcon, FontId, Frame, Id, Key, LayerId, Margin, Order, Rect, Sense, Stroke,
    StrokeKind, UiBuilder, pos2, vec2,
};
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc;

pub const MAX_WORKSPACE_CANDIDATES: usize = 2000;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PaletteMode {
    #[default]
    Commands,
    Files,
}

#[derive(Clone, Debug)]
pub struct CommandCandidateInput {
    pub cmd: Command,
    pub executable: bool,
    pub disabled_reason: Option<&'static str>,
}

#[derive(Clone, Debug)]
pub struct RankedCommand {
    pub cmd: Command,
    pub shortcut_label: String,
    pub executable: bool,
    pub disabled_reason: Option<&'static str>,
    pub score: i32,
    pub recent_rank: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileCandidate {
    pub path: PathBuf,
    pub file_name: String,
    pub rel_path: String,
    pub pinned: bool,
    pub recent_rank: Option<usize>,
    pub is_open: bool,
    pub is_active: bool,
}

#[derive(Clone, Debug)]
pub struct RankedFile {
    pub item: FileCandidate,
    pub score: i32,
}

pub enum PaletteAction {
    RunCommand(Command),
    OpenFile(PathBuf),
    SwitchToTab(PathBuf),
    Close,
}

struct WorkspaceScanResult {
    root: PathBuf,
    files: Vec<PathBuf>,
}

#[derive(Default)]
pub struct PaletteState {
    pub open: bool,
    pub base_mode: PaletteMode,
    pub query: String,
    pub selected: usize,
    focus_input: bool,
    scroll_to_selected: bool,
    ime_composing: bool,
    ws_root: Option<PathBuf>,
    ws_files: Vec<PathBuf>,
    ws_scan_complete: bool,
    ws_scan_rx: Option<mpsc::Receiver<WorkspaceScanResult>>,
    cached_ws_root: Option<PathBuf>,
}

fn palette_area_id() -> Id {
    Id::unique("thundermd_palette_modal")
}

fn palette_backdrop_id() -> Id {
    Id::unique("thundermd_palette_backdrop")
}

fn palette_input_id() -> Id {
    Id::unique("thundermd_palette_input")
}

impl PaletteState {
    pub fn open_commands(&mut self) {
        self.open = true;
        self.base_mode = PaletteMode::Commands;
        self.query.clear();
        self.selected = 0;
        self.focus_input = true;
        self.scroll_to_selected = true;
    }

    pub fn open_files(&mut self) {
        self.open = true;
        self.base_mode = PaletteMode::Files;
        self.query.clear();
        self.selected = 0;
        self.focus_input = true;
        self.scroll_to_selected = true;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.ime_composing = false;
        self.focus_input = false;
    }

    pub fn sync_workspace_files(
        &mut self,
        ctx: &egui::Context,
        workspace_root: Option<&Path>,
        sidebar_complete: bool,
        sidebar_cached_files: Vec<PathBuf>,
    ) {
        self.poll_workspace_scan();

        let clean_root = workspace_root.map(winutil::clean_path);
        if self.ws_root != clean_root {
            self.ws_root = clean_root.clone();
            self.ws_files.clear();
            self.ws_scan_complete = false;
            self.ws_scan_rx = None;
            self.cached_ws_root = clean_root.clone();
        }

        let Some(root) = clean_root else {
            return;
        };

        if sidebar_complete {
            self.ws_files = sidebar_cached_files
                .into_iter()
                .take(MAX_WORKSPACE_CANDIDATES)
                .collect();
            self.ws_scan_complete = true;
            self.ws_scan_rx = None;
            return;
        }

        // 若侧边栏尚未完成全量扫描，先吸收已有缓存并按需启动后台轻量扫描
        if !self.ws_scan_complete && self.ws_files.is_empty() && !sidebar_cached_files.is_empty() {
            self.ws_files = sidebar_cached_files
                .into_iter()
                .take(MAX_WORKSPACE_CANDIDATES)
                .collect();
        }

        if !self.ws_scan_complete && self.ws_scan_rx.is_none() {
            self.start_workspace_scan(ctx, root);
        }
    }

    fn start_workspace_scan(&mut self, ctx: &egui::Context, root: PathBuf) {
        let (tx, rx) = mpsc::channel();
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let files = collect_workspace_markdown_files(&root, MAX_WORKSPACE_CANDIDATES);
                WorkspaceScanResult { root, files }
            }));
            if let Ok(out) = res {
                let _ = tx.send(out);
            }
            ctx2.request_repaint();
        });
        self.ws_scan_rx = Some(rx);
    }

    fn poll_workspace_scan(&mut self) {
        let Some(rx) = &self.ws_scan_rx else { return };
        match rx.try_recv() {
            Ok(out) => {
                self.ws_scan_rx = None;
                if self.ws_root.as_ref() == Some(&out.root) {
                    self.ws_files = out.files;
                    self.ws_scan_complete = true;
                }
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.ws_scan_rx = None;
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        keymap: &Keymap,
        recent_commands: &[String],
        command_inputs: &[CommandCandidateInput],
        recent_files: &[RecentFile],
        open_docs: &[(PathBuf, bool)],
        workspace_root: Option<&Path>,
    ) -> Option<PaletteAction> {
        if !self.open {
            return None;
        }

        let (effective_mode, effective_query) = resolve_mode_and_query(self.base_mode, &self.query);

        // 先构建排序后的候选列表，便于键盘上下选择与 Enter 确认
        let ranked_cmds: Vec<RankedCommand> = if effective_mode == PaletteMode::Commands {
            rank_commands(effective_query, command_inputs, keymap, recent_commands)
        } else {
            Vec::new()
        };
        let ranked_files: Vec<RankedFile> = if effective_mode == PaletteMode::Files {
            let merged = merge_and_dedup_file_candidates(
                recent_files,
                open_docs,
                &self.ws_files,
                workspace_root,
                MAX_WORKSPACE_CANDIDATES,
            );
            rank_file_candidates(effective_query, &merged)
        } else {
            Vec::new()
        };

        let item_count = match effective_mode {
            PaletteMode::Commands => ranked_cmds.len(),
            PaletteMode::Files => ranked_files.len(),
        };
        if item_count == 0 {
            self.selected = 0;
        } else if self.selected >= item_count {
            self.selected = item_count - 1;
        }

        // 检查 IME 组字状态：组字期间绝不拦截 Enter / Tab / 方向键 / Esc
        let was_composing = self.ime_composing;
        let mut saw_nonempty_preedit = false;
        let mut next_composing = self.ime_composing;
        ctx.input(|i| {
            for ev in &i.events {
                match ev {
                    egui::Event::Ime(egui::ImeEvent::Preedit { text, .. }) => {
                        let active = !text.is_empty();
                        if active {
                            saw_nonempty_preedit = true;
                        }
                        next_composing = active;
                    }
                    egui::Event::Ime(egui::ImeEvent::Commit(_)) => {
                        next_composing = false;
                    }
                    _ => {}
                }
            }
        });
        let composing_now = was_composing || saw_nonempty_preedit;
        self.ime_composing = next_composing;

        let mut action: Option<PaletteAction> = None;
        if !composing_now {
            ctx.input_mut(|i| {
                let mut idx = 0;
                while idx < i.events.len() {
                    let consume = match &i.events[idx] {
                        egui::Event::Key {
                            key,
                            pressed: true,
                            modifiers,
                            ..
                        } if !modifiers.ctrl && !modifiers.command && !modifiers.alt => match key {
                            Key::Escape if !modifiers.shift => {
                                action = Some(PaletteAction::Close);
                                true
                            }
                            Key::ArrowUp if !modifiers.shift && item_count > 0 => {
                                self.selected = if self.selected == 0 {
                                    item_count - 1
                                } else {
                                    self.selected - 1
                                };
                                self.scroll_to_selected = true;
                                true
                            }
                            Key::ArrowDown if !modifiers.shift && item_count > 0 => {
                                self.selected = (self.selected + 1) % item_count;
                                self.scroll_to_selected = true;
                                true
                            }
                            Key::Enter if !modifiers.shift => {
                                match effective_mode {
                                    PaletteMode::Commands => {
                                        if let Some(entry) = ranked_cmds.get(self.selected)
                                            && entry.executable
                                        {
                                            action = Some(PaletteAction::RunCommand(entry.cmd));
                                        }
                                    }
                                    PaletteMode::Files => {
                                        if let Some(entry) = ranked_files.get(self.selected) {
                                            action = Some(if entry.item.is_open {
                                                PaletteAction::SwitchToTab(entry.item.path.clone())
                                            } else {
                                                PaletteAction::OpenFile(entry.item.path.clone())
                                            });
                                        }
                                    }
                                }
                                true
                            }
                            _ => false,
                        },
                        _ => false,
                    };
                    if consume {
                        i.events.remove(idx);
                    } else {
                        idx += 1;
                    }
                }
            });
        }

        if action.is_some() {
            return action;
        }

        let spec = theme::current(ctx);
        let screen = ctx.content_rect();
        let scrim_id = palette_backdrop_id();
        let modal_id = palette_area_id();
        let scrim_layer = LayerId::new(Order::Foreground, scrim_id);
        let modal_layer = LayerId::new(Order::Foreground, modal_id);

        let mut clicked_outside = false;
        egui::Area::new(scrim_id)
            .order(Order::Foreground)
            .fixed_pos(screen.min)
            .default_size(screen.size())
            .movable(false)
            .interactable(true)
            .fade_in(false)
            .constrain(false)
            .show(ctx, |ui| {
                let (rect, resp) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter().rect_filled(rect, 0.0, spec.dialog.scrim);
                if resp.clicked() {
                    clicked_outside = true;
                }
            });

        let panel_w = 580.0_f32.min((screen.width() - 32.0).max(280.0));
        let max_panel_h = (screen.height() * 0.72).clamp(220.0, 480.0);
        let top_y = (screen.top() + (screen.height() * 0.14).max(TOP_BAR_H + 8.0))
            .min((screen.bottom() - max_panel_h - 12.0).max(screen.top() + 8.0));
        let anchor_pos = pos2(screen.center().x, top_y);

        let area_resp = egui::Area::new(modal_id)
            .order(Order::Foreground)
            .pivot(Align2::CENTER_TOP)
            .fixed_pos(anchor_pos)
            .constrain_to(screen)
            .fade_in(false)
            .show(ctx, |ui| {
                let frame = Frame::new()
                    .fill(spec.dialog.bg)
                    .stroke(Stroke::new(1.0, spec.dialog.border))
                    .corner_radius(CornerRadius::same(10))
                    .shadow(spec.window_shadow)
                    .inner_margin(Margin::ZERO);

                frame.show(ui, |ui| {
                    ui.set_width(panel_w);
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);

                    // 顶部搜索栏区
                    egui::Frame::new()
                        .fill(spec.dialog.chrome_bg)
                        .corner_radius(CornerRadius {
                            nw: 9,
                            ne: 9,
                            sw: 0,
                            se: 0,
                        })
                        .inner_margin(Margin::symmetric(12, 10))
                        .show(ui, |ui| {
                            ui.set_width(panel_w - 24.0);
                            self.render_input_header(ui, effective_mode);
                        });

                    let hdr_line_y = ui.cursor().top();
                    ui.painter()
                        .hline(ui.max_rect().x_range(), hdr_line_y, Stroke::new(1.0, spec.border));

                    // 滚动结果列表
                    let list_max_h = (max_panel_h - 92.0).max(120.0);
                    let list_id = ui.make_persistent_id(("palette_scroll", effective_mode as u8));
                    egui::ScrollArea::vertical()
                        .id_salt(list_id)
                        .max_height(list_max_h)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.set_width(panel_w);
                            egui::Frame::new().inner_margin(Margin::symmetric(6, 6)).show(ui, |ui| {
                                ui.set_width(panel_w - 12.0);
                                ui.spacing_mut().item_spacing = vec2(0.0, 2.0);
                                match effective_mode {
                                    PaletteMode::Commands => {
                                        if let Some(act) = self.render_command_rows(ui, &ranked_cmds) {
                                            action = Some(act);
                                        }
                                    }
                                    PaletteMode::Files => {
                                        if let Some(act) = self.render_file_rows(ui, &ranked_files) {
                                            action = Some(act);
                                        }
                                    }
                                }
                            });
                        });

                    self.scroll_to_selected = false;

                    // 底部操作提示栏
                    let ftr_line_y = ui.cursor().top();
                    ui.painter()
                        .hline(ui.max_rect().x_range(), ftr_line_y, Stroke::new(1.0, spec.border));
                    egui::Frame::new()
                        .fill(spec.dialog.chrome_bg)
                        .corner_radius(CornerRadius {
                            nw: 0,
                            ne: 0,
                            sw: 9,
                            se: 9,
                        })
                        .inner_margin(Margin::symmetric(12, 6))
                        .show(ui, |ui| {
                            ui.set_width(panel_w - 24.0);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing = vec2(6.0, 0.0);
                                dialog::keycap(ui, "↑↓", 0.85, true);
                                ui.label(egui::RichText::new("选择").size(11.0).color(spec.muted_fg));
                                dialog::keycap(ui, "Enter", 0.85, true);
                                ui.label(egui::RichText::new("执行").size(11.0).color(spec.muted_fg));
                                dialog::keycap(ui, "Esc", 0.85, true);
                                ui.label(egui::RichText::new("关闭").size(11.0).color(spec.muted_fg));
                                if effective_mode == PaletteMode::Files {
                                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                        let scanning_hint = if self.ws_scan_rx.is_some() {
                                            "正在扫描工作区… · 输入 > 切到命令"
                                        } else {
                                            "输入 > 切换到命令面板"
                                        };
                                        ui.label(egui::RichText::new(scanning_hint).size(11.0).color(spec.muted_fg));
                                    });
                                }
                            });
                        });
                });
            });

        let r = area_resp.response.rect;
        if let Some(hi) = spec.dialog.top_highlight {
            let painter = ctx.layer_painter(modal_layer);
            painter.hline(
                (r.left() + 10.0)..=(r.right() - 10.0),
                r.top() + 1.0,
                Stroke::new(1.0, hi),
            );
        }

        ctx.memory_mut(|mem| {
            let areas = mem.areas_mut();
            areas.move_to_top(scrim_layer);
            areas.move_to_top(modal_layer);
            areas.set_sublayer(scrim_layer, modal_layer);
        });

        if action.is_none() && clicked_outside {
            action = Some(PaletteAction::Close);
        }
        action
    }

    fn render_input_header(&mut self, ui: &mut egui::Ui, effective_mode: PaletteMode) {
        let spec = theme::current(ui.ctx());
        let input_id = palette_input_id();
        let has_focus = ui.memory(|m| m.has_focus(input_id));

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 0.0);

            let badge_text = match effective_mode {
                PaletteMode::Commands => "命令",
                PaletteMode::Files => "文件",
            };
            let badge_bg = spec.accent.gamma_multiply(if spec.is_dark { 0.22 } else { 0.14 });
            egui::Frame::new()
                .fill(badge_bg)
                .stroke(Stroke::new(1.0, spec.accent.gamma_multiply(0.45)))
                .corner_radius(5)
                .inner_margin(Margin::symmetric(7, 3))
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(badge_text)
                            .size(11.5)
                            .font(FontId::new(11.5, bold_family()))
                            .color(spec.accent),
                    );
                });

            let avail_w = ui.available_width().max(120.0);
            let (rect, _) = ui.allocate_exact_size(vec2(avail_w, 32.0), Sense::hover());
            let border_col = if has_focus { spec.accent } else { spec.border };
            ui.painter().rect_filled(rect, 6.0, spec.input_bg);
            ui.painter().rect_stroke(
                rect,
                6.0,
                Stroke::new(if has_focus { 1.3 } else { 1.0 }, border_col),
                StrokeKind::Inside,
            );

            let right_pad = if self.query.is_empty() { 8.0 } else { 28.0 };
            let edit_rect = Rect::from_min_max(
                pos2(rect.left() + 10.0, rect.top() + 4.0),
                pos2(rect.right() - right_pad, rect.bottom() - 4.0),
            );
            let mut edit_ui = ui.new_child(
                UiBuilder::new()
                    .max_rect(edit_rect)
                    .layout(egui::Layout::left_to_right(Align::Center)),
            );
            let hint = match effective_mode {
                PaletteMode::Commands => "输入命令名称、英文别名或拼音首字母…",
                PaletteMode::Files => "输入文件名或路径（输入 > 切换到命令面板）…",
            };
            let resp = edit_ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .id(input_id)
                    .frame(Frame::NONE)
                    .desired_width(edit_rect.width())
                    .hint_text(egui::RichText::new(hint).color(spec.muted_fg)),
            );
            if self.focus_input {
                resp.request_focus();
                self.focus_input = false;
            }
            if resp.changed() {
                self.selected = 0;
                self.scroll_to_selected = true;
            }

            if !self.query.is_empty() {
                let clear_rect = Rect::from_center_size(pos2(rect.right() - 14.0, rect.center().y), vec2(18.0, 18.0));
                let clear_resp = ui.interact(clear_rect, input_id.with("clear"), Sense::click());
                if clear_resp.hovered() {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    ui.painter().circle_filled(clear_rect.center(), 8.0, spec.hover_bg);
                }
                theme::paint_close_x_icon(
                    ui.painter(),
                    clear_rect.center(),
                    3.3,
                    1.4,
                    if clear_resp.hovered() {
                        spec.strong_fg
                    } else {
                        spec.muted_fg
                    },
                );
                if clear_resp.on_hover_text("清除输入").clicked() {
                    self.query.clear();
                    self.selected = 0;
                    self.scroll_to_selected = true;
                    ui.memory_mut(|m| m.request_focus(input_id));
                }
            }
        });
    }

    fn render_command_rows(&mut self, ui: &mut egui::Ui, rows: &[RankedCommand]) -> Option<PaletteAction> {
        let spec = theme::current(ui.ctx());
        if rows.is_empty() {
            ui.add_space(16.0);
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new("没有匹配的命令").color(spec.muted_fg));
            });
            ui.add_space(16.0);
            return None;
        }

        let mut action = None;
        let row_w = ui.available_width();
        for (idx, entry) in rows.iter().enumerate() {
            let selected = idx == self.selected;
            let sense = if entry.executable {
                Sense::click()
            } else {
                Sense::hover()
            };
            let (rect, resp) = ui.allocate_exact_size(vec2(row_w, 34.0), sense);
            if selected && self.scroll_to_selected {
                resp.scroll_to_me(Some(Align::Center));
            }
            if selected {
                ui.painter().rect_filled(rect, 6.0, spec.active_bg);
                ui.painter().rect_filled(
                    Rect::from_min_size(
                        pos2(rect.left() + 2.0, rect.top() + 6.0),
                        vec2(2.5, rect.height() - 12.0),
                    ),
                    1.5,
                    spec.accent,
                );
            } else if resp.hovered() && entry.executable {
                ui.painter().rect_filled(rect, 6.0, spec.dialog.row_hover_bg);
            }
            if resp.hovered() && entry.executable {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }

            let mut row_ui = ui.new_child(
                UiBuilder::new()
                    .max_rect(rect.shrink2(vec2(10.0, 4.0)))
                    .layout(egui::Layout::left_to_right(Align::Center)),
            );
            row_ui.spacing_mut().item_spacing = vec2(8.0, 0.0);

            let cat_col = if entry.executable {
                spec.muted_fg
            } else {
                spec.disabled_fg
            };
            row_ui.label(egui::RichText::new(entry.cmd.category()).size(11.5).color(cat_col));

            let label_col = if !entry.executable {
                spec.disabled_fg
            } else if selected {
                spec.strong_fg
            } else {
                spec.text_fg
            };
            let label_font = if selected && entry.executable {
                FontId::new(13.5, bold_family())
            } else {
                FontId::proportional(13.5)
            };
            row_ui.label(egui::RichText::new(entry.cmd.label()).font(label_font).color(label_col));

            if let Some(reason) = entry.disabled_reason.filter(|_| !entry.executable) {
                row_ui.label(
                    egui::RichText::new(format!("({reason})"))
                        .size(11.0)
                        .color(spec.disabled_fg),
                );
            }

            if !entry.shortcut_label.is_empty() {
                row_ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    let fg = if entry.executable {
                        spec.muted_fg
                    } else {
                        spec.disabled_fg
                    };
                    egui::Frame::new()
                        .fill(spec.dialog.keycap_bg)
                        .stroke(Stroke::new(1.0, spec.dialog.keycap_border))
                        .corner_radius(4)
                        .inner_margin(Margin::symmetric(6, 2))
                        .show(ui, |ui| {
                            ui.label(
                                egui::RichText::new(&entry.shortcut_label)
                                    .size(11.0)
                                    .monospace()
                                    .color(fg),
                            );
                        });
                });
            }

            if entry.executable && resp.clicked() {
                self.selected = idx;
                action = Some(PaletteAction::RunCommand(entry.cmd));
            }
        }
        action
    }

    fn render_file_rows(&mut self, ui: &mut egui::Ui, rows: &[RankedFile]) -> Option<PaletteAction> {
        let spec = theme::current(ui.ctx());
        if rows.is_empty() {
            ui.add_space(16.0);
            ui.vertical_centered(|ui| {
                let msg = if self.ws_scan_rx.is_some() {
                    "正在扫描工作区文件…"
                } else {
                    "没有匹配的文件"
                };
                ui.label(egui::RichText::new(msg).color(spec.muted_fg));
            });
            ui.add_space(16.0);
            return None;
        }

        let mut action = None;
        let row_w = ui.available_width();
        for (idx, entry) in rows.iter().enumerate() {
            let selected = idx == self.selected;
            let (rect, resp) = ui.allocate_exact_size(vec2(row_w, 42.0), Sense::click());
            if selected && self.scroll_to_selected {
                resp.scroll_to_me(Some(Align::Center));
            }
            if selected {
                ui.painter().rect_filled(rect, 6.0, spec.active_bg);
                ui.painter().rect_filled(
                    Rect::from_min_size(
                        pos2(rect.left() + 2.0, rect.top() + 7.0),
                        vec2(2.5, rect.height() - 14.0),
                    ),
                    1.5,
                    spec.accent,
                );
            } else if resp.hovered() {
                ui.painter().rect_filled(rect, 6.0, spec.dialog.row_hover_bg);
            }
            if resp.hovered() {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }

            let inner_rect = rect.shrink2(vec2(10.0, 4.0));
            let mut row_ui = ui.new_child(
                UiBuilder::new()
                    .max_rect(inner_rect)
                    .layout(egui::Layout::top_down(Align::Min)),
            );
            row_ui.spacing_mut().item_spacing = vec2(6.0, 1.0);

            row_ui.horizontal(|ui| {
                let name_col = if selected { spec.strong_fg } else { spec.text_fg };
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(&entry.item.file_name)
                            .font(FontId::new(13.5, bold_family()))
                            .color(name_col),
                    )
                    .truncate(),
                );
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    if entry.item.is_open {
                        let tag = if entry.item.is_active {
                            "当前标签"
                        } else {
                            "已打开"
                        };
                        let col = if entry.item.is_active {
                            spec.accent
                        } else {
                            spec.semantic.success
                        };
                        ui.label(egui::RichText::new(tag).size(11.0).color(col));
                    }
                    if entry.item.pinned {
                        ui.label(egui::RichText::new("置顶").size(11.0).color(spec.accent));
                    }
                });
            });

            row_ui.add(
                egui::Label::new(
                    egui::RichText::new(&entry.item.rel_path)
                        .size(11.5)
                        .color(spec.muted_fg),
                )
                .truncate(),
            );

            if resp.clicked() {
                self.selected = idx;
                action = Some(if entry.item.is_open {
                    PaletteAction::SwitchToTab(entry.item.path.clone())
                } else {
                    PaletteAction::OpenFile(entry.item.path.clone())
                });
            }
        }
        action
    }
}

// ---------------------------------------------------------------- 模式解析与模糊匹配算法

/// 解析快速打开输入框文本：当处于 `Files` 模式且输入以 `>` 开头时切换到 `Commands` 模式并去掉前导 `>`。
pub fn resolve_mode_and_query(base_mode: PaletteMode, raw_query: &str) -> (PaletteMode, &str) {
    match base_mode {
        PaletteMode::Files => {
            if let Some(rest) = raw_query.strip_prefix('>') {
                (PaletteMode::Commands, rest.trim_start())
            } else {
                (PaletteMode::Files, raw_query)
            }
        }
        PaletteMode::Commands => {
            if let Some(rest) = raw_query.strip_prefix('>') {
                (PaletteMode::Commands, rest.trim_start())
            } else {
                (PaletteMode::Commands, raw_query)
            }
        }
    }
}

fn should_skip_dir(name: &str) -> bool {
    name.starts_with('.') || matches!(name, "node_modules" | "target")
}

/// 在后台线程中递归收集工作区 Markdown 文件路径，最多收集 `limit` 条。
pub fn collect_workspace_markdown_files(root: &Path, limit: usize) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if out.len() >= limit {
            break;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut subdirs = Vec::new();
        for entry in rd.flatten() {
            if out.len() >= limit {
                break;
            }
            let Ok(ft) = entry.file_type() else { continue };
            let path = entry.path();
            if ft.is_dir() {
                let name = entry.file_name();
                if !should_skip_dir(&name.to_string_lossy()) {
                    subdirs.push(path);
                }
            } else if ft.is_file() && is_markdown_file(&path) {
                out.push(winutil::clean_path(&path));
            }
        }
        // 逆序压栈保持自然扫描顺序相对稳定
        for sd in subdirs.into_iter().rev() {
            stack.push(sd);
        }
    }
    out
}

/// 计算单字拼音首字母（基于 GB2312 一级字库音序表 + 少量常见二级字补充）。
pub fn cjk_pinyin_initial(ch: char) -> Option<char> {
    if ch.is_ascii() {
        return None;
    }
    match ch {
        '钛' => return Some('t'),
        '重' => return Some('c'),
        _ => {}
    }
    let mut utf8 = [0u8; 4];
    let s = ch.encode_utf8(&mut utf8);
    let (bytes, _, had_errors) = encoding_rs::GBK.encode(s);
    if had_errors || bytes.len() != 2 {
        return None;
    }
    let code = ((bytes[0] as u16) << 8) | (bytes[1] as u16);
    if !(0xB0A1..=0xD7F9).contains(&code) {
        return None;
    }
    const PINYIN_BOUNDS: &[(u16, char)] = &[
        (0xB0A1, 'a'),
        (0xB0C5, 'b'),
        (0xB2C1, 'c'),
        (0xB4EE, 'd'),
        (0xB6EA, 'e'),
        (0xB7A2, 'f'),
        (0xB8C1, 'g'),
        (0xB9FE, 'h'),
        (0xBBF7, 'j'),
        (0xBFA6, 'k'),
        (0xC0AC, 'l'),
        (0xC2E8, 'm'),
        (0xC4C3, 'n'),
        (0xC5B6, 'o'),
        (0xC5BE, 'p'),
        (0xC6DA, 'q'),
        (0xC8BB, 'r'),
        (0xC8F6, 's'),
        (0xCBFA, 't'),
        (0xCDDA, 'w'),
        (0xCEF4, 'x'),
        (0xD1B9, 'y'),
        (0xD4D1, 'z'),
    ];
    PINYIN_BOUNDS
        .iter()
        .rev()
        .find(|&&(bound, _)| code >= bound)
        .map(|&(_, letter)| letter)
}

/// 提取中文拼音首字母与 ASCII 字母数字混合序列（用于支持中文拼音首字母搜索）。
pub fn pinyin_initials(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if let Some(py) = cjk_pinyin_initial(ch) {
            out.push(py);
        } else if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        }
    }
    out
}

/// 提取英文单词/分隔符首字母（如 `"toggle sidebar"` -> `"ts"`）。
pub fn english_word_initials(s: &str) -> String {
    let mut out = String::new();
    let mut prev_sep = true;
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            if prev_sep {
                out.push(ch.to_ascii_lowercase());
            }
            prev_sep = false;
        } else {
            prev_sep = true;
        }
    }
    out
}

fn is_word_boundary(prev_lower: char, cur_orig: char, cur_lower: char) -> bool {
    matches!(prev_lower, ' ' | '_' | '-' | '/' | '\\' | '.' | ':' | '：' | '（' | '(')
        || (prev_lower.is_ascii_lowercase() && cur_orig.is_ascii_uppercase())
        || (!prev_lower.is_ascii() && cur_lower.is_ascii_alphanumeric())
}

fn score_single_token(token_chars: &[char], orig_chars: &[char], lower_chars: &[char]) -> Option<i32> {
    if token_chars.is_empty() {
        return Some(0);
    }
    let q_len = token_chars.len();
    let c_len = lower_chars.len();
    if q_len > c_len {
        return None;
    }

    // 1. 子序列 DP，自动偏爱词首边界与连续命中
    let mut prev_dp = vec![i32::MIN / 4; c_len];
    let mut cur_dp = vec![i32::MIN / 4; c_len];

    for (qi, &qc) in token_chars.iter().enumerate() {
        cur_dp.fill(i32::MIN / 4);
        let mut best_before = i32::MIN / 4;
        let mut any_match = false;

        for (ci, (&cl, &co)) in lower_chars.iter().zip(orig_chars.iter()).enumerate() {
            if qi > 0 && ci > 0 {
                best_before = best_before.max(prev_dp[ci - 1]);
            }
            if cl != qc {
                continue;
            }
            let boundary_bonus = if ci == 0 || is_word_boundary(lower_chars[ci - 1], co, cl) {
                32
            } else {
                0
            };
            let pos_bonus = (24_i32 - ci as i32).max(0);
            let base = 12 + boundary_bonus + pos_bonus;

            if qi == 0 {
                cur_dp[ci] = base;
                any_match = true;
            } else {
                let non_consec = if best_before > i32::MIN / 8 {
                    best_before + base
                } else {
                    i32::MIN / 4
                };
                let consec = if ci > 0 && prev_dp[ci - 1] > i32::MIN / 8 {
                    prev_dp[ci - 1] + base + 28
                } else {
                    i32::MIN / 4
                };
                let best = non_consec.max(consec);
                if best > i32::MIN / 8 {
                    cur_dp[ci] = best;
                    any_match = true;
                }
            }
        }
        if !any_match {
            return None;
        }
        std::mem::swap(&mut prev_dp, &mut cur_dp);
    }

    let mut best = prev_dp.into_iter().max().unwrap_or(i32::MIN / 4);
    if best <= i32::MIN / 8 {
        return None;
    }

    // 2. 精确 / 前缀 / 连续子串加分
    if lower_chars == token_chars {
        best += 4000;
    } else if lower_chars.starts_with(token_chars) {
        best += 1800;
    } else if let Some(pos) = lower_chars.windows(q_len).position(|w| w == token_chars) {
        best += 750 - (pos as i32).min(200);
    }

    // 3. 短候选微弱优先（减少长噪声字符串胜出）
    best -= (c_len as i32).min(60);
    Some(best)
}

/// 对任意候选文本进行模糊匹配打分：支持大小写不敏感、多词、连续命中加分、前缀命中加分与词首边界加分。
pub fn fuzzy_score(query: &str, candidate: &str) -> Option<i32> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Some(0);
    }

    let orig_chars: Vec<char> = candidate.chars().collect();
    let lower_chars: Vec<char> = candidate.chars().flat_map(|c| c.to_lowercase()).collect();
    // 使用原字符长度做对齐（对于 1:1 小写化场景一致，若存在 1:N 展开则退化使用 lower_chars）
    let aligned_orig: Vec<char> = if orig_chars.len() == lower_chars.len() {
        orig_chars
    } else {
        lower_chars.clone()
    };

    let tokens: Vec<Vec<char>> = trimmed
        .split_whitespace()
        .map(|t| t.chars().flat_map(|c| c.to_lowercase()).collect())
        .filter(|v: &Vec<char>| !v.is_empty())
        .collect();
    if tokens.is_empty() {
        return Some(0);
    }

    let mut total = 0i32;
    for tok in &tokens {
        total += score_single_token(tok, &aligned_orig, &lower_chars)?;
    }
    if tokens.len() > 1 {
        let full_lower: Vec<char> = trimmed.chars().flat_map(|c| c.to_lowercase()).collect();
        if let Some(full_score) = score_single_token(&full_lower, &aligned_orig, &lower_chars) {
            total = total.max(full_score + 120);
        }
    }
    Some(total)
}

fn fuzzy_score_with_initials(query: &str, text: &str) -> Option<i32> {
    let direct = fuzzy_score(query, text);
    let q_trim = query.trim();
    if q_trim.is_empty() {
        return Some(0);
    }
    if !q_trim
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c.is_ascii_whitespace())
    {
        return direct;
    }

    let initials = english_word_initials(text);
    let init_score = (!initials.is_empty())
        .then(|| fuzzy_score(q_trim, &initials).map(|s| s - 120))
        .flatten();

    let py = pinyin_initials(text);
    let py_score = (!py.is_empty())
        .then(|| fuzzy_score(q_trim, &py).map(|s| s - 80))
        .flatten();

    [direct, init_score, py_score].into_iter().flatten().max()
}

pub fn score_command(query: &str, cmd: Command) -> Option<i32> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Some(0);
    }

    let label_score = fuzzy_score_with_initials(trimmed, cmd.label()).map(|s| s + 240);
    let alias_score = fuzzy_score_with_initials(trimmed, cmd.english_alias()).map(|s| s + 180);
    let id_score = fuzzy_score(trimmed, cmd.id()).map(|s| s + 80);
    let cat_score = fuzzy_score_with_initials(trimmed, cmd.category()).map(|s| s - 160);

    [label_score, alias_score, id_score, cat_score]
        .into_iter()
        .flatten()
        .max()
}

pub fn rank_commands(
    query: &str,
    inputs: &[CommandCandidateInput],
    keymap: &Keymap,
    recent_commands: &[String],
) -> Vec<RankedCommand> {
    let trimmed = query.trim();
    let mut ranked: Vec<(usize, RankedCommand)> = Vec::new();

    for (natural_idx, input) in inputs.iter().enumerate() {
        let Some(score) = score_command(trimmed, input.cmd) else {
            continue;
        };
        let recent_rank = recent_commands.iter().position(|id| id == input.cmd.id());
        ranked.push((
            natural_idx,
            RankedCommand {
                cmd: input.cmd,
                shortcut_label: keymap.label(input.cmd),
                executable: input.executable,
                disabled_reason: input.disabled_reason,
                score,
                recent_rank,
            },
        ));
    }

    ranked.sort_by(|(idx_a, a), (idx_b, b)| {
        b.score
            .cmp(&a.score)
            .then_with(|| match (a.recent_rank, b.recent_rank) {
                (Some(ra), Some(rb)) => ra.cmp(&rb),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            })
            .then_with(|| idx_a.cmp(idx_b))
    });

    ranked.into_iter().map(|(_, item)| item).collect()
}

fn relative_display_path(path: &Path, root: Option<&Path>) -> String {
    if let Some(r) = root {
        if let Ok(rel) = path.strip_prefix(r) {
            let s = rel.to_string_lossy().replace('\\', "/");
            if !s.is_empty() {
                return s;
            }
        } else if path_starts_with_ci(path, r) {
            let root_comps = r.components().filter(|c| !matches!(c, Component::CurDir)).count();
            let rel: PathBuf = path
                .components()
                .filter(|c| !matches!(c, Component::CurDir))
                .skip(root_comps)
                .collect();
            let s = rel.to_string_lossy().replace('\\', "/");
            if !s.is_empty() {
                return s;
            }
        }
    }
    path.display().to_string()
}

fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.display().to_string())
}

/// 合并并去重（按 `paths_eq`）快速打开候选项：置顶/最近文件优先，其次已打开标签，再补充工作区文件（上限 `max_workspace_files`）。
pub fn merge_and_dedup_file_candidates(
    recent_files: &[RecentFile],
    open_docs: &[(PathBuf, bool)],
    workspace_files: &[PathBuf],
    workspace_root: Option<&Path>,
    max_workspace_files: usize,
) -> Vec<FileCandidate> {
    let mut out: Vec<FileCandidate> = Vec::new();
    let mut seen_lower: HashSet<String> = HashSet::new();

    let push_if_new = |out: &mut Vec<FileCandidate>,
                       seen: &mut HashSet<String>,
                       path: PathBuf,
                       pinned: bool,
                       recent_rank: Option<usize>| {
        let key = winutil::clean_path(&path).to_string_lossy().to_ascii_lowercase();
        if !seen.insert(key) {
            return;
        }
        let file_name = file_name_of(&path);
        let rel_path = relative_display_path(&path, workspace_root);
        out.push(FileCandidate {
            path,
            file_name,
            rel_path,
            pinned,
            recent_rank,
            is_open: false,
            is_active: false,
        });
    };

    for (idx, rf) in recent_files.iter().enumerate() {
        push_if_new(&mut out, &mut seen_lower, rf.path.clone(), rf.pinned, Some(idx));
    }

    for (open_path, is_active) in open_docs {
        if let Some(existing) = out.iter_mut().find(|c| paths_eq(&c.path, open_path)) {
            existing.is_open = true;
            existing.is_active |= *is_active;
        } else {
            let clean = winutil::clean_path(open_path);
            push_if_new(&mut out, &mut seen_lower, clean, false, None);
            if let Some(last) = out.last_mut() {
                last.is_open = true;
                last.is_active = *is_active;
            }
        }
    }

    for ws_path in workspace_files.iter().take(max_workspace_files) {
        if out.iter().any(|c| paths_eq(&c.path, ws_path)) {
            continue;
        }
        push_if_new(&mut out, &mut seen_lower, ws_path.clone(), false, None);
    }

    out
}

pub fn score_file_candidate(query: &str, cand: &FileCandidate) -> Option<i32> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Some(0);
    }
    let name_score = fuzzy_score_with_initials(trimmed, &cand.file_name).map(|s| s + 1000);
    let path_score = fuzzy_score(trimmed, &cand.rel_path);
    match (name_score, path_score) {
        (Some(ns), Some(ps)) => Some(ns.max(ps) + 60),
        (Some(ns), None) => Some(ns),
        (None, Some(ps)) => Some(ps),
        (None, None) => None,
    }
}

pub fn rank_file_candidates(query: &str, candidates: &[FileCandidate]) -> Vec<RankedFile> {
    let trimmed = query.trim();
    let mut ranked: Vec<RankedFile> = candidates
        .iter()
        .filter_map(|item| {
            score_file_candidate(trimmed, item).map(|score| RankedFile {
                item: item.clone(),
                score,
            })
        })
        .collect();

    ranked.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| b.item.pinned.cmp(&a.item.pinned))
            .then_with(|| match (a.item.recent_rank, b.item.recent_rank) {
                (Some(ra), Some(rb)) => ra.cmp(&rb),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            })
            .then_with(|| b.item.is_open.cmp(&a.item.is_open))
            .then_with(|| natural_cmp(&a.item.rel_path, &b.item.rel_path))
    });

    ranked
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_command_inputs() -> Vec<CommandCandidateInput> {
        Command::ALL
            .iter()
            .copied()
            .map(|cmd| CommandCandidateInput {
                cmd,
                executable: true,
                disabled_reason: None,
            })
            .collect()
    }

    #[test]
    fn fuzzy_score_supports_chinese_english_subsequence_initials_and_bonuses() {
        // 中文精确与子序列匹配
        let exact_cn = fuzzy_score("保存", "保存").unwrap();
        let subseq_cn = fuzzy_score("保存", "另存为…").unwrap_or(0);
        assert!(exact_cn > subseq_cn);
        assert!(fuzzy_score("外设", "外观与编辑器设置…").is_some());

        // 拼音首字母匹配
        assert_eq!(pinyin_initials("设置"), "sz");
        assert_eq!(pinyin_initials("命令面板…"), "mlmb");
        assert!(score_command("mlmb", Command::CommandPalette).is_some());
        assert!(score_command("sz", Command::OpenSettings).is_some());

        // 英文别名与词首字母匹配
        assert_eq!(english_word_initials("toggle sidebar"), "ts");
        assert!(score_command("toggle sidebar", Command::ToggleSidebar).is_some());
        assert!(score_command("ts", Command::ToggleSidebar).is_some());
        assert!(score_command("os", Command::OpenSettings).is_some());

        // 连续命中与前缀命中加分高于分散子序列
        let prefix_hit = fuzzy_score("save", "save as").unwrap();
        let scattered_hit = fuzzy_score("save", "show all view exports").unwrap();
        assert!(prefix_hit > scattered_hit);
    }

    #[test]
    fn command_ranking_respects_recent_commands_on_empty_and_ties() {
        let inputs = all_command_inputs();
        let keymap = Keymap::default();
        let recent = vec![Command::OpenManual.id().to_string(), Command::SaveAs.id().to_string()];

        // 无查询时最近使用的命令排在最前面且保持最近顺序
        let empty_ranked = rank_commands("", &inputs, &keymap, &recent);
        assert_eq!(empty_ranked[0].cmd, Command::OpenManual);
        assert_eq!(empty_ranked[1].cmd, Command::SaveAs);

        // 相同打分时（构造同分测试项）recent_commands 仍决定稳定前排
        let tied = vec![
            CommandCandidateInput {
                cmd: Command::ViewEdit,
                executable: true,
                disabled_reason: None,
            },
            CommandCandidateInput {
                cmd: Command::ViewPreview,
                executable: true,
                disabled_reason: None,
            },
        ];
        let recent_preview = vec![Command::ViewPreview.id().to_string()];
        let tied_ranked = rank_commands("视图", &tied, &keymap, &recent_preview);
        assert_eq!(tied_ranked[0].score, tied_ranked[1].score);
        assert_eq!(tied_ranked[0].cmd, Command::ViewPreview);
        assert_eq!(tied_ranked[1].cmd, Command::ViewEdit);
    }

    #[test]
    fn quick_open_mode_switch_parsing_handles_leading_gt() {
        assert_eq!(resolve_mode_and_query(PaletteMode::Files, ""), (PaletteMode::Files, ""));
        assert_eq!(
            resolve_mode_and_query(PaletteMode::Files, "readme"),
            (PaletteMode::Files, "readme")
        );
        assert_eq!(
            resolve_mode_and_query(PaletteMode::Files, ">"),
            (PaletteMode::Commands, "")
        );
        assert_eq!(
            resolve_mode_and_query(PaletteMode::Files, ">save"),
            (PaletteMode::Commands, "save")
        );
        assert_eq!(
            resolve_mode_and_query(PaletteMode::Files, ">  toggle sidebar"),
            (PaletteMode::Commands, "toggle sidebar")
        );
        assert_eq!(
            resolve_mode_and_query(PaletteMode::Commands, ">open"),
            (PaletteMode::Commands, "open")
        );
    }

    #[test]
    fn quick_open_dedup_and_filename_priority_sorting() {
        let ws_root = PathBuf::from(r"C:\notes");
        let recents = vec![
            RecentFile {
                path: PathBuf::from(r"C:\notes\pinned.md"),
                pinned: true,
                last_opened_unix: 100,
            },
            RecentFile {
                path: PathBuf::from(r"C:\notes\sub\alpha.md"),
                pinned: false,
                last_opened_unix: 200,
            },
        ];
        // Windows 大小写不同重复路径 + 一个未在 recent 中的已打开标签 + 工作区重复与新文件
        let open_docs = vec![
            (PathBuf::from(r"c:\Notes\SUB\ALPHA.md"), true),
            (PathBuf::from(r"C:\notes\open_only.md"), false),
        ];
        let ws_files = vec![
            PathBuf::from(r"C:\notes\PINNED.md"),
            PathBuf::from(r"C:\notes\guide\notes.md"),
            PathBuf::from(r"C:\notes\notes\guide.md"),
        ];

        let merged = merge_and_dedup_file_candidates(&recents, &open_docs, &ws_files, Some(&ws_root), 2000);
        // pinned.md, alpha.md, open_only.md, guide/notes.md, notes/guide.md 共 5 个唯一项
        assert_eq!(merged.len(), 5);

        let alpha = merged
            .iter()
            .find(|c| c.file_name.eq_ignore_ascii_case("alpha.md"))
            .unwrap();
        assert!(alpha.is_open);
        assert!(alpha.is_active);
        assert_eq!(alpha.recent_rank, Some(1));

        // 无查询排序：置顶 > 最近 > 已打开 > 工作区自然排序
        let empty = rank_file_candidates("", &merged);
        assert_eq!(empty[0].item.file_name, "pinned.md");
        assert_eq!(empty[1].item.file_name, "alpha.md");
        assert_eq!(empty[2].item.file_name, "open_only.md");

        // 查询 "guide"：文件名 `guide.md` 优先于仅路径包含 `guide` 的 `guide/notes.md`
        let queried = rank_file_candidates("guide", &merged);
        assert_eq!(queried.len(), 2);
        assert_eq!(queried[0].item.file_name, "guide.md");
        assert_eq!(queried[0].item.rel_path, "notes/guide.md");
        assert_eq!(queried[1].item.rel_path, "guide/notes.md");
    }

    #[test]
    fn palette_ui_respects_ime_composing_and_navigates_with_keys() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let prop = fonts
            .families
            .get(&egui::FontFamily::Proportional)
            .cloned()
            .unwrap_or_default();
        fonts.families.insert(bold_family(), prop);
        ctx.set_fonts(fonts);
        crate::theme::apply(&ctx, crate::theme::ThemeId::ZenHorizon);

        let keymap = Keymap::default();
        let inputs = all_command_inputs();
        let mut palette = PaletteState::default();
        palette.open_commands();

        let run_palette = |palette: &mut PaletteState, events: Vec<egui::Event>| -> Option<PaletteAction> {
            let mut act = None;
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 640.0))),
                focused: true,
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |_ui| {
                act = palette.show(&ctx, &keymap, &[], &inputs, &[], &[], None);
            });
            out.textures_delta.clear();
            act
        };

        // 首帧初始化并聚焦输入框
        assert!(run_palette(&mut palette, Vec::new()).is_none());

        // IME 组字期间按下 ArrowDown / Enter / Escape 不得被拦截或触发执行/关闭
        assert!(
            run_palette(
                &mut palette,
                vec![egui::Event::Ime(egui::ImeEvent::Preedit {
                    text: "sh".into(),
                    active_range_chars: None,
                })]
            )
            .is_none()
        );
        let during_ime = run_palette(
            &mut palette,
            vec![
                egui::Event::Key {
                    key: Key::ArrowDown,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::Key {
                    key: Key::Enter,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert!(during_ime.is_none());
        assert!(palette.open);
        assert_eq!(palette.selected, 0);

        // 组字提交后，ArrowDown + Enter 正常移动选中并执行第二条命令
        assert!(run_palette(&mut palette, vec![egui::Event::Ime(egui::ImeEvent::Commit("".into()))]).is_none());
        let after_down = run_palette(
            &mut palette,
            vec![egui::Event::Key {
                key: Key::ArrowDown,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(after_down.is_none());
        assert_eq!(palette.selected, 1);

        let after_enter = run_palette(
            &mut palette,
            vec![egui::Event::Key {
                key: Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        let expected_cmd = rank_commands(&palette.query, &inputs, &keymap, &[])[1].cmd;
        match after_enter {
            Some(PaletteAction::RunCommand(cmd)) => assert_eq!(cmd, expected_cmd),
            Some(_) => panic!("unexpected non-command palette action"),
            None => panic!(
                "expected RunCommand on Enter after IME commit (query={:?})",
                palette.query
            ),
        }
    }
}
