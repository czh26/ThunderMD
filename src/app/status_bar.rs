//! 底部状态栏绘制。

use super::{ConfirmAction, MdApp};
use crate::commands::Command;
use crate::editor;
use crate::encoding::{LineEnding, TextEncoding};
use crate::stats;
use crate::theme::{self, CHROME, StatusBarStyle};
use crate::window_frame;
use eframe::egui::{
    self, Align, CursorIcon, FontId, Popup, PopupCloseBehavior, PopupKind, Rect, RectAlign, Sense, Stroke, StrokeKind,
    pos2, vec2,
};

const ENCODING_CHOICES: &[(&str, TextEncoding, bool)] = &[
    ("UTF-8", TextEncoding::Utf8, false),
    ("UTF-8 BOM", TextEncoding::Utf8, true),
    ("UTF-16 LE", TextEncoding::Utf16Le, true),
    ("UTF-16 BE", TextEncoding::Utf16Be, true),
    ("GBK", TextEncoding::Gbk, false),
];

enum StatusBarAction {
    GotoLine,
    ToggleLineEnding(LineEnding),
    SetEncoding { encoding: TextEncoding, has_bom: bool },
    ReopenWithEncoding { encoding: TextEncoding, has_bom: bool },
}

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
        let has_disk_path = doc.path.is_some();
        let doc_dirty = doc.dirty;
        let doc_uid = doc.uid;
        let doc_encoding = doc.encoding();
        let doc_has_bom = doc.has_bom();
        let doc_eol = doc.line_ending();
        let enc_label = doc_encoding.display_label(doc_has_bom);
        let eol_label = doc_eol.label();
        let cursor_pos = (!is_welcome).then(|| editor::cursor_position_cached(&ctx, doc));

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

        let text_galley = ui.fonts_mut(|f| f.layout_no_wrap(stats_text, sb_font.clone(), spec.text_fg));
        let bolt_w = CHROME.status_bolt_size[0];
        let pill_pad_x = CHROME.status_pill_pad_x;
        let pill_w = pill_pad_x * 2.0 + bolt_w + CHROME.status_bolt_gap + text_galley.size().x;
        let (pill_top, pill_bot) = theme::snap_centered_span_px(sb_top_px, sb_bot_px, CHROME.status_pill_height, ppp);
        let pill_right = theme::snap_px(bar_rect.right() - CHROME.status_h_margin, ppp);
        let pill_left = theme::snap_px(pill_right - pill_w, ppp);
        let pill_rect = Rect::from_min_max(pos2(pill_left, pill_top), pos2(pill_right, pill_bot));

        // 为普通编辑文档在右侧统计胶囊左侧依次排布：行/列/选区、编码、换行符
        let chip_pad_x = 7.0;
        let chip_gap = 6.0;
        let right_min_x = if split_left_active {
            bar_rect.left() + left_zone_w + 6.0
        } else {
            bar_rect.left() + CHROME.status_h_margin + 48.0
        };
        let mut right_cursor_x = pill_rect.left() - 8.0;

        let eol_chip = cursor_pos.and_then(|_| {
            let g = ui.fonts_mut(|f| f.layout_no_wrap(eol_label.into(), sb_font.clone(), spec.muted_fg));
            let w = (g.size().x + chip_pad_x * 2.0).ceil();
            let left = theme::snap_px(right_cursor_x - w, ppp);
            (left >= right_min_x).then(|| {
                let rect = Rect::from_min_max(pos2(left, pill_top), pos2(left + w, pill_bot));
                right_cursor_x = left - chip_gap;
                (rect, g)
            })
        });

        let enc_chip = cursor_pos.and_then(|_| {
            let g = ui.fonts_mut(|f| f.layout_no_wrap(enc_label.into(), sb_font.clone(), spec.muted_fg));
            let w = (g.size().x + chip_pad_x * 2.0).ceil();
            let left = theme::snap_px(right_cursor_x - w, ppp);
            (left >= right_min_x).then(|| {
                let rect = Rect::from_min_max(pos2(left, pill_top), pos2(left + w, pill_bot));
                right_cursor_x = left - chip_gap;
                (rect, g)
            })
        });

        let pos_chip = cursor_pos.and_then(|cp| {
            let pos_text = if cp.selected_chars > 0 {
                format!(
                    "行 {}，列 {} · 已选 {} 字",
                    stats::format_thousands(cp.line),
                    stats::format_thousands(cp.col),
                    stats::format_thousands(cp.selected_chars)
                )
            } else {
                format!(
                    "行 {}，列 {}",
                    stats::format_thousands(cp.line),
                    stats::format_thousands(cp.col)
                )
            };
            let g = ui.fonts_mut(|f| f.layout_no_wrap(pos_text, sb_font.clone(), spec.muted_fg));
            let w = (g.size().x + chip_pad_x * 2.0).ceil();
            let left = theme::snap_px(right_cursor_x - w, ppp);
            (left >= right_min_x).then(|| {
                let rect = Rect::from_min_max(pos2(left, pill_top), pos2(left + w, pill_bot));
                right_cursor_x = left - chip_gap;
                (rect, g)
            })
        });

        let right_zone_left = pos_chip
            .as_ref()
            .map(|(r, _)| r.left())
            .or_else(|| enc_chip.as_ref().map(|(r, _)| r.left()))
            .or_else(|| eol_chip.as_ref().map(|(r, _)| r.left()))
            .unwrap_or(pill_rect.left());

        let left_max_x = if split_left_active {
            (bar_rect.left() + left_zone_w - CHROME.status_split_pad_right)
                .min(right_zone_left - CHROME.status_zone_gap)
        } else {
            right_zone_left - CHROME.status_zone_gap
        }
        .max(bar_rect.left());
        let left_clip = Rect::from_min_max(bar_rect.min, pos2(left_max_x, bar_rect.max.y));
        let deleted_reserve = if is_deleted { 58.0 } else { 0.0 };
        let avail_left_w = (left_max_x
            - (bar_rect.left() + CHROME.status_h_margin)
            - if doc_dirty { CHROME.status_dirty_reserve_w } else { 4.0 }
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
        if doc_dirty {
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
        if !is_welcome && has_disk_path {
            ui.interact(left_clip, ui.make_persistent_id("status_path_hover"), Sense::hover())
                .on_hover_text(full_path);
        }

        let mut action: Option<StatusBarAction> = None;
        let div_half_h = 5.5;
        let draw_sep = |painter: &egui::Painter, x: f32| {
            let sx = theme::snap_line_coord(x, 1.0, ppp);
            painter.vline(
                sx,
                (sb_center_y - div_half_h)..=(sb_center_y + div_half_h),
                Stroke::new(1.0, spec.border),
            );
        };

        let paint_chip =
            |ui: &mut egui::Ui, rect: Rect, galley: std::sync::Arc<egui::Galley>, id_salt: &str, active: bool| {
                let resp = ui.interact(rect, ui.make_persistent_id(id_salt), Sense::click());
                let hovered = resp.hovered();
                if hovered {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                }
                if active || hovered {
                    ui.painter().rect_filled(rect, 5.0, spec.hover_bg);
                }
                let fg = if active || hovered {
                    spec.strong_fg
                } else {
                    spec.muted_fg
                };
                let tx = theme::snap_px(rect.center().x - galley.size().x * 0.5, ppp);
                let ty = theme::galley_ink_centered_pos_y(sb_top_px, sb_bot_px, &galley, ppp);
                ui.painter().galley(pos2(tx, ty), galley, fg);
                resp
            };

        if let Some((pos_rect, pos_galley)) = pos_chip {
            let tip = format!("点击跳转到行 ({})", self.keymap.label(Command::GotoLine));
            if paint_chip(ui, pos_rect, pos_galley, "status_cursor_pos", self.goto_line_open)
                .on_hover_text(tip)
                .clicked()
            {
                action = Some(StatusBarAction::GotoLine);
            }
            if enc_chip.is_some() || eol_chip.is_some() {
                draw_sep(ui.painter(), pos_rect.right() + chip_gap * 0.5);
            }
        }

        if let Some((enc_rect, enc_galley)) = enc_chip {
            let enc_id = ui.make_persistent_id("status_encoding_btn");
            let popup_id = enc_id.with("menu");
            let is_popup_open = Popup::is_id_open(&ctx, popup_id);
            let enc_resp = paint_chip(ui, enc_rect, enc_galley, "status_encoding_btn", is_popup_open);
            show_encoding_popup(&enc_resp, popup_id, enc_label, has_disk_path, &mut action);
            enc_resp.on_hover_text(format!("当前编码：{enc_label}\n点击选择重新打开或保存编码"));
            if eol_chip.is_some() {
                draw_sep(ui.painter(), enc_rect.right() + chip_gap * 0.5);
            }
        }

        if let Some((eol_rect, eol_galley)) = eol_chip {
            let next_eol = match doc_eol {
                LineEnding::Lf => LineEnding::CrLf,
                LineEnding::CrLf => LineEnding::Lf,
            };
            let tip = format!("当前换行符：{eol_label}\n点击切换为 {}", next_eol.label());
            if paint_chip(ui, eol_rect, eol_galley, "status_line_ending", false)
                .on_hover_text(tip)
                .clicked()
            {
                action = Some(StatusBarAction::ToggleLineEnding(next_eol));
            }
        }

        let (is_floating_pill, pill_fg, bolt_col, bolt_bg) = match spec.status_bar {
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
        if !is_floating_pill && !is_welcome {
            draw_sep(ui.painter(), pill_rect.left() - 4.0);
        }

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

        if let Some(act) = action {
            match act {
                StatusBarAction::GotoLine => {
                    self.run_command(&ctx, Command::GotoLine);
                }
                StatusBarAction::ToggleLineEnding(next) => {
                    self.doc_mut().set_line_ending(next);
                }
                StatusBarAction::SetEncoding { encoding, has_bom } => {
                    self.doc_mut().set_encoding(encoding, has_bom);
                }
                StatusBarAction::ReopenWithEncoding { encoding, has_bom } => {
                    if doc_dirty {
                        self.confirm = Some(ConfirmAction::ReopenWithEncoding {
                            uid: doc_uid,
                            encoding,
                            has_bom,
                        });
                    } else {
                        self.reopen_doc_with_encoding(&ctx, self.active, encoding, has_bom);
                    }
                }
            }
        }
    }
}

fn show_encoding_popup(
    enc_resp: &egui::Response,
    popup_id: egui::Id,
    enc_label: &str,
    has_disk_path: bool,
    action: &mut Option<StatusBarAction>,
) {
    Popup::from_toggle_button_response(enc_resp)
        .id(popup_id)
        .kind(PopupKind::Menu)
        .layout(egui::Layout::top_down_justified(Align::Min))
        .style(egui::containers::menu::menu_style)
        .align(RectAlign::TOP_END)
        .gap(4.0)
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_min_width(180.0);
            ui.label(egui::RichText::new(format!("当前编码：{enc_label}")).weak());
            ui.separator();

            let reopen_resp = ui.add_enabled_ui(has_disk_path, |ui| {
                ui.menu_button("以其他编码重新打开", |ui| {
                    for &(label, enc, bom) in ENCODING_CHOICES {
                        let selected = enc_label == label;
                        if ui.selectable_label(selected, label).clicked() {
                            *action = Some(StatusBarAction::ReopenWithEncoding {
                                encoding: enc,
                                has_bom: bom,
                            });
                            ui.close();
                        }
                    }
                })
            });
            if !has_disk_path {
                reopen_resp
                    .response
                    .on_disabled_hover_text("未保存的新文档没有磁盘路径，无法重新打开");
            }

            ui.menu_button("以其他编码保存", |ui| {
                for &(label, enc, bom) in ENCODING_CHOICES {
                    let selected = enc_label == label;
                    if ui.selectable_label(selected, label).clicked() {
                        *action = Some(StatusBarAction::SetEncoding {
                            encoding: enc,
                            has_bom: bom,
                        });
                        ui.close();
                    }
                }
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoding_popup_stays_closed_until_chip_is_clicked() {
        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        crate::theme::apply(&ctx, crate::theme::ThemeId::ZenHorizon);

        let chip_rect = Rect::from_min_size(pos2(420.0, 560.0), vec2(60.0, 22.0));
        let mut captured_popup_id = None;

        let run_frame = |events: Vec<egui::Event>, captured_id: &mut Option<egui::Id>| {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 600.0))),
                    focused: true,
                    events,
                    ..Default::default()
                },
                |ui| {
                    let enc_id = ui.make_persistent_id("status_encoding_btn");
                    let popup_id = enc_id.with("menu");
                    *captured_id = Some(popup_id);
                    let resp = ui.interact(chip_rect, enc_id, Sense::click());
                    let mut action = None;
                    show_encoding_popup(&resp, popup_id, "UTF-8", true, &mut action);
                },
            );
            out.textures_delta.clear();
        };

        // 1. 初始未点击时菜单应保持关闭，且不得污染 Popup::is_any_open
        run_frame(Vec::new(), &mut captured_popup_id);
        let popup_id = captured_popup_id.unwrap();
        assert!(!Popup::is_id_open(&ctx, popup_id));
        assert!(!Popup::is_any_open(&ctx));

        // 2. 点击编码标签后菜单打开
        let click = |p: egui::Pos2| {
            vec![
                egui::Event::PointerMoved(p),
                egui::Event::PointerButton {
                    pos: p,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: p,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };
        run_frame(click(chip_rect.center()), &mut captured_popup_id);
        assert!(Popup::is_id_open(&ctx, popup_id));
        assert!(Popup::is_any_open(&ctx));

        // 3. 点击菜单外区域应关闭
        run_frame(click(pos2(10.0, 10.0)), &mut captured_popup_id);
        assert!(!Popup::is_id_open(&ctx, popup_id));
        assert!(!Popup::is_any_open(&ctx));
    }
}
