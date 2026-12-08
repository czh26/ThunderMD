//! 顶部栏、菜单、模式切换、主题切换按钮与标签栏。

use super::{APP_NAME, MdApp};
use crate::commands::Command;
use crate::file_assoc::AssocStatus;
use crate::markdown::bold_family;
use crate::settings::ViewMode;
use crate::tabs::{self, TabAction};
use crate::theme::{self, CHROME, ThemeId, TopBarBottomLine};
use crate::window_frame::{self, MANUAL_RIGHT_RESIZE_EDGE_PX, RESIZE_CORNER_PX, RESIZE_EDGE_PX};
use crate::winutil;
use eframe::egui::{
    self, Align, Align2, CursorIcon, FontId, PointerButton, Popup, PopupCloseBehavior, PopupKind, Rect, RectAlign,
    Sense, SetOpenCommand, Stroke, StrokeKind, UiBuilder, ViewportCommand, pos2, vec2,
};

impl MdApp {
    fn menu_btn(&self, ui: &mut egui::Ui, cmd: Command) -> bool {
        let enabled = !self.doc().is_special() || cmd.enabled_on_manual();
        let btn = egui::Button::new(cmd.label()).shortcut_text(self.keymap.label(cmd));
        ui.add_enabled(enabled, btn).clicked()
    }

    pub(super) fn top_bar_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let spec = theme::current(&ctx);
        let (top_rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), theme::TOP_BAR_H), Sense::hover());

        let ppp = ctx.pixels_per_point().max(1.0);
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        let focused = if self.shot.is_some() {
            !self.test_unfocused
        } else {
            ctx.input(|i| i.focused)
        };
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
            ui.interact(
                drag_rect,
                ui.make_persistent_id("top_bar_drag"),
                Sense::click_and_drag(),
            )
        });

        let split_left_active = spec.top_bar_left_bg.is_some() && self.settings.sidebar_open;
        if let Some(left_bg) = spec.top_bar_left_bg.filter(|_| split_left_active) {
            let left_bg_r = Rect::from_min_max(
                top_rect.min,
                pos2(top_rect.left() + layout.split_bg_width, top_rect.max.y),
            );
            let right_bg_r = Rect::from_min_max(
                pos2(top_rect.left() + layout.split_bg_width, top_rect.min.y),
                top_rect.max,
            );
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
        let left_fg = if split_left_active {
            spec.top_bar_left_fg
        } else {
            spec.text_fg
        };
        let left_hover = if split_left_active {
            spec.sidebar.hover_bg
        } else {
            spec.hover_bg
        };
        let left_bg = if split_left_active {
            spec.top_bar_left_bg.unwrap_or(spec.top_bar_bg)
        } else {
            spec.top_bar_bg
        };

        theme::paint_brand_badge(ui.painter(), layout.badge_rect, spec, left_bg);
        let avail_wordmark_w =
            (layout.menu_btn_rect.left() - CHROME.wordmark_safe_gap - layout.wordmark_pos.x).max(0.0);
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
        let mut wm_galley =
            ui.fonts_mut(|f| f.layout_no_wrap(APP_NAME.into(), FontId::new(candidates[0], bold_family()), left_fg));
        for &sz in &candidates[1..] {
            if wm_galley.size().x <= avail_wordmark_w {
                break;
            }
            wm_galley = ui.fonts_mut(|f| f.layout_no_wrap(APP_NAME.into(), FontId::new(sz, bold_family()), left_fg));
        }
        let wm_y = theme::galley_ink_centered_pos_y(layout.content_top_px, layout.content_bot_px, &wm_galley, ppp);
        let wordmark_clip = Rect::from_min_max(top_rect.min, pos2(layout.menu_btn_rect.left() - 3.0, top_rect.max.y));
        ui.painter().with_clip_rect(wordmark_clip).galley(
            pos2(theme::snap_px(layout.wordmark_pos.x, ppp), wm_y),
            wm_galley,
            left_fg,
        );

        let menu_btn_rect = layout.menu_btn_rect;
        let menu_resp = ui.interact(
            menu_btn_rect,
            ui.make_persistent_id("top_hamburger_menu"),
            Sense::click(),
        );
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
        Popup::menu(&menu_resp).gap(4.0).open_memory(menu_open_cmd).show(|ui| {
            ui.set_min_width(148.0);
            ui.menu_button("文件", |ui| {
                for cmd in [
                    Command::NewTab,
                    Command::New,
                    Command::Open,
                    Command::QuickOpen,
                    Command::OpenFolder,
                ] {
                    if self.menu_btn(ui, cmd) {
                        pending_cmd = Some(cmd);
                        ui.close();
                    }
                }
                ui.separator();
                for cmd in [
                    Command::Save,
                    Command::SaveAs,
                    Command::CloseTab,
                    Command::ReopenClosedTab,
                ] {
                    if self.menu_btn(ui, cmd) {
                        pending_cmd = Some(cmd);
                        ui.close();
                    }
                }
                ui.separator();
                for cmd in [
                    Command::ImportHtml,
                    Command::ExportHtml,
                    Command::ExportHtmlFragment,
                    Command::ExportPdf,
                ] {
                    if self.menu_btn(ui, cmd) {
                        pending_cmd = Some(cmd);
                        ui.close();
                    }
                }
                ui.separator();
                if self.menu_btn(ui, Command::Print) {
                    pending_cmd = Some(Command::Print);
                    ui.close();
                }
                ui.separator();
                if self.menu_btn(ui, Command::Quit) {
                    pending_cmd = Some(Command::Quit);
                    ui.close();
                }
            });

            ui.menu_button("编辑", |ui| {
                for cmd in [
                    Command::Find,
                    Command::Replace,
                    Command::FindNext,
                    Command::FindPrev,
                    Command::GotoLine,
                ] {
                    if self.menu_btn(ui, cmd) {
                        pending_cmd = Some(cmd);
                        ui.close();
                    }
                }
                ui.separator();
                for cmd in [
                    Command::Bold,
                    Command::Italic,
                    Command::Strikethrough,
                    Command::Highlight,
                    Command::InlineCode,
                ] {
                    if self.menu_btn(ui, cmd) {
                        pending_cmd = Some(cmd);
                        ui.close();
                    }
                }
                ui.menu_button("标题", |ui| {
                    for cmd in [
                        Command::Heading1,
                        Command::Heading2,
                        Command::Heading3,
                        Command::Heading4,
                        Command::Heading5,
                        Command::Heading6,
                    ] {
                        if self.menu_btn(ui, cmd) {
                            pending_cmd = Some(cmd);
                            ui.close();
                        }
                    }
                    ui.separator();
                    for cmd in [Command::HeadingPromote, Command::HeadingDemote] {
                        if self.menu_btn(ui, cmd) {
                            pending_cmd = Some(cmd);
                            ui.close();
                        }
                    }
                });
                for cmd in [
                    Command::BlockQuote,
                    Command::BulletList,
                    Command::OrderedList,
                    Command::TaskList,
                    Command::CodeBlock,
                    Command::InsertLink,
                    Command::InsertImage,
                    Command::InsertTable,
                ] {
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
                for cmd in [
                    Command::ViewEdit,
                    Command::ViewSplit,
                    Command::ViewPreview,
                    Command::ToggleSourceMode,
                ] {
                    if self.menu_btn(ui, cmd) {
                        pending_cmd = Some(cmd);
                        ui.close();
                    }
                }
                ui.separator();
                for cmd in [
                    Command::ToggleSidebar,
                    Command::SidebarFiles,
                    Command::SidebarArticles,
                    Command::SidebarOutline,
                    Command::SidebarSearch,
                ] {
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
                .config(
                    egui::containers::menu::MenuConfig::new().close_behavior(PopupCloseBehavior::CloseOnClickOutside),
                )
                .ui(ui, |ui| {
                    if self.menu_btn(ui, Command::CommandPalette) {
                        pending_cmd = Some(Command::CommandPalette);
                        ui.close();
                    }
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
                    ui.checkbox(&mut self.settings.math, "数学公式 $…$");
                    ui.checkbox(&mut self.settings.front_matter, "预览中显示 YAML Front Matter");
                    ui.checkbox(&mut self.settings.code_line_numbers, "代码块显示行号");
                    ui.separator();
                    ui.label(egui::RichText::new("编辑器与标签").strong());
                    ui.checkbox(&mut self.settings.show_line_numbers, "显示行号");
                    ui.checkbox(&mut self.settings.auto_pair, "自动闭合括号与引号");
                    ui.add_enabled(
                        self.settings.auto_pair,
                        egui::Checkbox::new(&mut self.settings.auto_pair_in_code, "代码块内也自动补全"),
                    );
                    ui.checkbox(&mut self.settings.restore_tabs, "启动时恢复上次打开的标签");
                    ui.checkbox(&mut self.settings.auto_reload_external, "外部修改时自动重新加载");
                    if ui
                        .checkbox(
                            &mut self.settings.single_instance,
                            "单窗口模式（双击文件在已有窗口打开）",
                        )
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

        // 右区：分段模式胶囊（编辑 | 分屏 | 预览）+ 日/夜主题切换钮 + 自定义窗口三按钮
        self.paint_mode_switch(ui, layout.mode_rect, spec, layout.content_top_px, layout.content_bot_px);
        self.theme_toggle_button_at(ui, layout.theme_btn_rect);
        if let Some(btns) = &layout.window_buttons {
            let split_x = split_left_active.then_some(top_rect.left() + layout.split_bg_width);
            if let Some(vp_cmd) =
                window_frame::paint_window_controls(ui, btns, spec, split_x, maximized, focused, self.test_hover_btn)
            {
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
        let font_sz = if compact {
            CHROME.mode_font_size_compact
        } else {
            CHROME.mode_font_size
        };
        ui.painter().add(ms.container_shadow.as_shape(rect, ms.outer_radius));
        ui.painter().rect_filled(rect, ms.outer_radius, ms.container_bg);
        ui.painter()
            .rect_stroke(rect, ms.outer_radius, ms.container_stroke, StrokeKind::Inside);

        let items = [
            (ViewMode::Edit, "编辑"),
            (ViewMode::Split, "分屏"),
            (ViewMode::Preview, "预览"),
        ];
        let seg_w = rect.width() / 3.0;
        for (idx, (mode_val, label)) in items.iter().enumerate() {
            let seg_r = Rect::from_min_size(
                pos2(rect.left() + idx as f32 * seg_w, rect.top()),
                vec2(seg_w, rect.height()),
            );
            let sense = if is_special { Sense::hover() } else { Sense::click() };
            let resp = ui.interact(seg_r, ui.make_persistent_id(("mode_seg", label)), sense);
            let active = !is_special && self.settings.mode == *mode_val;

            let inner_r = seg_r.shrink(CHROME.mode_inner_inset);
            if active {
                ui.painter().rect_filled(inner_r, ms.inner_radius, ms.active_bg);
                ui.painter()
                    .rect_stroke(inner_r, ms.inner_radius, ms.active_stroke, StrokeKind::Inside);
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
            let font = if active {
                FontId::new(font_sz, bold_family())
            } else {
                FontId::proportional(font_sz)
            };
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
        ui.painter()
            .rect_stroke(rect, ms.outer_radius, ms.container_stroke, StrokeKind::Inside);
        let icon_side = (rect.width().min(rect.height()) - CHROME.theme_icon_inset * 2.0).max(12.0);
        let icon_rect = Rect::from_center_size(rect.center(), vec2(icon_side, icon_side));
        let active_or_hovered = resp.hovered() || resp.is_pointer_button_down_on();
        theme::paint_theme_mode_icon(ui.painter(), icon_rect, spec.is_dark, active_or_hovered);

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
                ui.weak("左键日/夜图标快速切换 · 右键打开列表");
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
                    ui.painter()
                        .rect_stroke(sw, 3.0, Stroke::new(1.0, spec.border), StrokeKind::Inside);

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
        let Some(action) = action_opt else {
            return occupied_right;
        };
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
}
