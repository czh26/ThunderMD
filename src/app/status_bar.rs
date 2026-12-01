//! 底部状态栏绘制。

use super::MdApp;
use crate::stats;
use crate::theme::{self, CHROME, StatusBarStyle};
use crate::window_frame;
use eframe::egui::{self, CursorIcon, FontId, Rect, Sense, StrokeKind, pos2, vec2};

impl MdApp {
    pub(super) fn status_bar(&mut self, ui: &mut egui::Ui, panel_h: f32, bot_occluded_px: f32) {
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
        let top_decor_px = if top_border.is_some() {
            (1.0 * ppp).round().max(1.0)
        } else {
            0.0
        };
        let bar_top_px = (bar_rect.top() * ppp).round();
        let bar_bot_px = (bar_rect.bottom() * ppp).round();
        let sb_top_px = bar_top_px + top_decor_px;
        let sb_bot_px = (bar_bot_px - bot_occluded_px).max(sb_top_px + 1.0);
        let sb_center_y = theme::snap_px((sb_top_px + sb_bot_px) * 0.5 / ppp, ppp);

        if let Some(tb) = top_border {
            ui.painter().rect_filled(
                Rect::from_min_max(
                    pos2(bar_rect.left(), bar_top_px / ppp),
                    pos2(bar_rect.right(), sb_top_px / ppp),
                ),
                0.0,
                tb,
            );
        }

        let left_fg = if split_left_active {
            spec.sidebar.muted_fg
        } else {
            spec.muted_fg
        };
        let sb_font = FontId::proportional(CHROME.status_font_size);
        let doc = self.doc();

        if doc.is_manual {
            let left_text = "内置语法说明书 · 只读 · Esc 清空搜索 · 支持复制与一键插入到当前文档";
            let right_text = format!(
                "{} 个分类 · {} 条语法",
                self.manual.category_count(),
                self.manual.entry_count()
            );
            let lg = ui.fonts_mut(|f| f.layout_no_wrap(left_text.into(), sb_font.clone(), left_fg));
            let rg = ui.fonts_mut(|f| f.layout_no_wrap(right_text, sb_font, spec.muted_fg));
            let ly = theme::galley_ink_centered_pos_y(sb_top_px, sb_bot_px, &lg, ppp);
            let ry = theme::galley_ink_centered_pos_y(sb_top_px, sb_bot_px, &rg, ppp);
            ui.painter().galley(
                pos2(theme::snap_px(bar_rect.left() + CHROME.status_h_margin, ppp), ly),
                lg,
                left_fg,
            );
            ui.painter().galley(
                pos2(
                    theme::snap_px(bar_rect.right() - CHROME.status_h_margin - rg.size().x, ppp),
                    ry,
                ),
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
            doc.path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "未保存的新文件".into())
        };
        let dirty = doc.dirty;
        let is_deleted = doc.is_externally_deleted();
        let full = doc.stats.full;
        let sel = doc.stats.sel;
        let ms = if self.shot.is_some() {
            0.2
        } else {
            doc.parsed.last_parse_ms().max(0.1)
        };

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
        let (pill_top, pill_bot) = theme::snap_centered_span_px(sb_top_px, sb_bot_px, CHROME.status_pill_height, ppp);
        let pill_right = theme::snap_px(bar_rect.right() - CHROME.status_h_margin, ppp);
        let pill_left = theme::snap_px(pill_right - pill_w, ppp);
        let pill_rect = Rect::from_min_max(pos2(pill_left, pill_top), pos2(pill_right, pill_bot));

        let left_max_x = if split_left_active {
            (bar_rect.left() + left_zone_w - CHROME.status_split_pad_right)
                .min(pill_rect.left() - CHROME.status_zone_gap)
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
            && ui
                .fonts_mut(|f| f.layout_no_wrap(full_path.clone(), sb_font.clone(), left_fg))
                .size()
                .x
                > avail_left_w
            && let Some(p) = &doc.path
        {
            let name = p
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let with_parent = p
                .parent()
                .and_then(|par| par.file_name())
                .map(|s| format!("…\\{}\\{name}", s.to_string_lossy()))
                .unwrap_or_else(|| name.clone());
            if ui
                .fonts_mut(|f| f.layout_no_wrap(with_parent.clone(), sb_font.clone(), left_fg))
                .size()
                .x
                <= avail_left_w
            {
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
            let del_galley =
                ui.fonts_mut(|f| f.layout_no_wrap("(已删除)".into(), sb_font.clone(), spec.semantic.error));
            let del_y = theme::galley_ink_centered_pos_y(sb_top_px, sb_bot_px, &del_galley, ppp);
            let del_x = theme::snap_px(cursor_x + CHROME.status_dirty_gap, ppp);
            cursor_x = del_x + del_galley.size().x;
            clipped.galley(pos2(del_x, del_y), del_galley, spec.semantic.error);
        }
        if dirty {
            let dot_cx = cursor_x + CHROME.status_dirty_gap + CHROME.status_dirty_dot_radius;
            clipped.circle_filled(
                pos2(dot_cx, sb_center_y),
                CHROME.status_dirty_dot_radius,
                spec.semantic.dirty_dot,
            );
            let dirty_galley = ui.fonts_mut(|f| f.layout_no_wrap("未保存".into(), sb_font, spec.semantic.dirty_dot));
            let dirty_y = theme::galley_ink_centered_pos_y(sb_top_px, sb_bot_px, &dirty_galley, ppp);
            let dirty_x = theme::snap_px(
                dot_cx + CHROME.status_dirty_dot_radius + CHROME.status_dirty_dot_text_gap,
                ppp,
            );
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
                ui.painter()
                    .add(pill_shadow.as_shape(pill_rect, CHROME.status_pill_radius));
                ui.painter().rect_filled(pill_rect, CHROME.status_pill_radius, pill_bg);
                ui.painter()
                    .rect_stroke(pill_rect, CHROME.status_pill_radius, pill_stroke, StrokeKind::Inside);
                (true, pill_fg, bolt_color, pill_bg)
            }
            StatusBarStyle::FlushTelemetry {
                bolt_color, text_color, ..
            } => (false, text_color, bolt_color, base_bg),
        };

        // 左右底栏所有文字与 ⚡ 统一按 [sb_top_px, sb_bot_px] 净内容中心线居中对齐
        let (bolt_top, bolt_bot) = theme::snap_centered_span_px(sb_top_px, sb_bot_px, CHROME.status_bolt_size[1], ppp);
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
}
