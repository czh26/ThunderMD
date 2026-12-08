//! 中央工作区面板（欢迎主页、语法说明书、编辑区、预览区、分屏及外部变更横幅）。

use super::MdApp;
use crate::disk_watch::ExternalFileStatus;
use crate::document::{Document, ParseConfig};
use crate::editor::{self, EditorConfig};
use crate::find::{self, FindAction};
use crate::manual::{ManualAction, ManualViewCfg, SettingDep};
use crate::preview::PreviewOptions;
use crate::scroll_sync::{self, PendingEditorScroll, ScrollLeader};
use crate::settings::ViewMode;
use crate::theme::{self, DividerStyle, PANE_INSET};
use crate::welcome::{self, WelcomeAction};
use crate::winutil;
use eframe::egui::{self, Align, CursorIcon, Frame, Margin, Rect, Sense, Stroke, StrokeKind, UiBuilder, pos2, vec2};
use std::path::Path;

impl MdApp {
    pub(super) fn central_panel_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        egui::CentralPanel::default()
            .frame(Frame::NONE.inner_margin(Margin::ZERO))
            .show(ui, |ui| {
                let spec = theme::current(&ctx);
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
                    let mut inner_rect = outer_rect.shrink(PANE_INSET);
                    if inner_rect.max.x < inner_rect.min.x {
                        let cx = outer_rect.center().x;
                        inner_rect.min.x = cx;
                        inner_rect.max.x = cx;
                    }
                    if inner_rect.max.y < inner_rect.min.y {
                        let cy = outer_rect.center().y;
                        inner_rect.min.y = cy;
                        inner_rect.max.y = cy;
                    }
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
                        if inner_rect.width() > radius * 2.0 {
                            ui.painter().hline(
                                (inner_rect.left() + radius)..=(inner_rect.right() - radius),
                                inner_rect.top() + 0.6,
                                Stroke::new(1.0, top_highlight),
                            );
                        }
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

                let allow_replace = self.settings.mode != ViewMode::Preview;
                let find_action = find::bar_ui(ui, &mut self.doc_mut().find, allow_replace);
                if let Some(act) = find_action {
                    match act {
                        FindAction::JumpTo(r) => {
                            if self.settings.mode == ViewMode::Preview {
                                self.sync_preview_to_find_match(&ctx, r);
                            } else {
                                let doc = self.doc_mut();
                                doc.pending_selection = Some(r);
                                doc.scroll_to_selection = true;
                            }
                        }
                        FindAction::ReplaceCurrent => self.replace_current(&ctx),
                        FindAction::ReplaceAll => self.replace_all(&ctx),
                        FindAction::Close => {
                            let doc_uid = {
                                let doc = self.doc_mut();
                                doc.find.open = false;
                                doc.uid
                            };
                            if self.settings.mode != ViewMode::Preview {
                                ctx.memory_mut(|m| m.request_focus(editor::editor_id(doc_uid)));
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
                        let mid_x =
                            scroll_sync::split_divider_x(avail.left(), avail.width(), self.settings.split_ratio);
                        let left_rect = Rect::from_min_max(avail.min, pos2(mid_x, avail.max.y));
                        let right_rect = Rect::from_min_max(pos2(mid_x, avail.min.y), avail.max);
                        render_pane(ui, left_rect, &mut |ui| self.editor_pane(ui));
                        render_pane(ui, right_rect, &mut |ui| self.preview_pane(ui));

                        let half = scroll_sync::SPLIT_DIVIDER_HIT_HALF_PX;
                        let hit_rect = Rect::from_min_max(
                            pos2((mid_x - half).max(avail.left()), avail.top()),
                            pos2((mid_x + half).min(avail.right()), avail.bottom()),
                        );
                        let div_resp = ui.interact(
                            hit_rect,
                            ui.make_persistent_id("split_divider"),
                            Sense::click_and_drag(),
                        );
                        let is_hovered = div_resp.hovered();
                        let is_dragged = div_resp.dragged();
                        if is_hovered || is_dragged {
                            ctx.set_cursor_icon(CursorIcon::ResizeHorizontal);
                        }
                        if div_resp.double_clicked() {
                            self.settings.split_ratio = scroll_sync::DEFAULT_SPLIT_RATIO;
                        } else if is_dragged
                            && div_resp.drag_delta().x != 0.0
                            && let Some(pos) = div_resp.interact_pointer_pos().or_else(|| ctx.pointer_latest_pos())
                        {
                            self.settings.split_ratio =
                                scroll_sync::split_ratio_from_pointer(pos.x, avail.left(), avail.width());
                        }

                        let feedback_color = if is_dragged {
                            spec.accent
                        } else if is_hovered {
                            spec.muted_fg
                        } else {
                            spec.border
                        };
                        match spec.divider {
                            DividerStyle::Dotted { color, step } => {
                                if is_dragged {
                                    ui.painter()
                                        .vline(mid_x, avail.y_range(), Stroke::new(2.0, spec.accent));
                                } else {
                                    let c = if is_hovered { spec.muted_fg } else { color };
                                    theme::paint_dotted_vline(
                                        ui.painter(),
                                        mid_x,
                                        avail.top(),
                                        avail.bottom(),
                                        c,
                                        step,
                                    );
                                }
                            }
                            DividerStyle::Solid(color) => {
                                let stroke = if is_dragged {
                                    Stroke::new(2.0, spec.accent)
                                } else if is_hovered {
                                    Stroke::new(2.0, spec.muted_fg)
                                } else {
                                    Stroke::new(1.0, color)
                                };
                                ui.painter().vline(mid_x, avail.y_range(), stroke);
                            }
                            DividerStyle::GlassInset { top_highlight, .. } => {
                                if is_dragged || is_hovered {
                                    let c = if is_dragged { spec.accent } else { top_highlight };
                                    let w = if is_dragged { 2.0 } else { 1.5 };
                                    let y_top = avail.top() + PANE_INSET;
                                    let y_bot = (avail.bottom() - PANE_INSET).max(y_top);
                                    ui.painter().vline(mid_x, y_top..=y_bot, Stroke::new(w, c));
                                }
                            }
                        }
                        if is_hovered || is_dragged {
                            let grip_h = 36.0_f32.min((avail.height() - 16.0).max(0.0));
                            if grip_h > 4.0 {
                                let grip = Rect::from_center_size(pos2(mid_x, avail.center().y), vec2(4.0, grip_h));
                                ui.painter().rect_filled(grip, 2.0, feedback_color);
                            }
                        }
                    }
                }
            });
    }

    fn editor_pane(&mut self, ui: &mut egui::Ui) {
        self.editor_rect = ui.max_rect();
        let sync_enabled = self.settings.sync_scroll;
        let apply_sync = sync_enabled && self.settings.mode == ViewMode::Split;
        let cfg = EditorConfig {
            font_size: self.settings.editor_font_size,
            max_content_width: self.settings.max_content_width,
            auto_pair: self.settings.auto_pair,
            auto_pair_in_code: self.settings.auto_pair_in_code,
            paste_html_as_md: self.settings.paste_html_as_md,
            show_line_numbers: self.settings.show_line_numbers,
            base_dir: self.doc().base_dir().map(Path::to_path_buf),
        };
        if !sync_enabled {
            self.doc_mut().scroll_sync.clear_pending();
        }
        let out = editor::show_synced(ui, self.doc_mut(), &cfg, apply_sync);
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
        let sync_enabled = self.settings.sync_scroll;
        let is_split = self.settings.mode == ViewMode::Split;
        let ctx = ui.ctx().clone();

        let actions = {
            let pending_imgs = &self.pending_image_saves;
            let preview_find_mode = self.settings.mode == ViewMode::Preview;
            let doc = &mut self.docs[self.active];
            let pcfg = ParseConfig {
                theme,
                font_size,
                line_height,
                para_spacing,
                opts: &opts,
                immediate: true,
            };
            doc.ensure_parsed(&ctx, &pcfg);
            let parsed_synced = doc.parsed.is_synced_with(doc.version);
            if !sync_enabled {
                doc.scroll_sync.clear_pending();
            }
            let base = doc.base_dir().map(Path::to_path_buf);
            let editor_top_byte = doc.editor_top_byte;
            let doc_version = doc.version;
            let doc_text_len = doc.text.len();
            let find_cur = (preview_find_mode && doc.find.open)
                .then(|| doc.find.current_range())
                .flatten();
            if let Some((parsed_doc, th, key)) = doc.parsed.get() {
                let highlight_block =
                    find_cur.and_then(|r| super::commands::block_index_for_byte_range(&parsed_doc.block_ranges, &r));
                let mut pre_sync_y = None;
                if sync_enabled
                    && parsed_synced
                    && doc.scroll_sync.leader == ScrollLeader::Editor
                    && !doc.preview.has_pending_nav()
                {
                    let should_sync_now = is_split
                        || doc.scroll_sync.editor_dirty_sync
                        || doc.scroll_sync.pending_preview_scroll_y.is_some();
                    if should_sync_now {
                        if let Some(pending_y) = doc.scroll_sync.pending_preview_scroll_y.take() {
                            pre_sync_y = Some(pending_y);
                        } else if (doc.scroll_sync.editor_dirty_sync
                            || doc.scroll_sync.last_synced_version != doc_version)
                            && doc.preview.can_precompute_sync(
                                &ctx,
                                key,
                                th,
                                code_line_numbers,
                                ctx.pixels_per_point(),
                                parsed_doc.blocks.len(),
                            )
                        {
                            pre_sync_y = Some(scroll_sync::editor_to_preview_scroll(
                                editor_top_byte,
                                doc.scroll_sync.last_editor_scroll_y,
                                doc.scroll_sync.last_editor_max_scroll_y,
                                &parsed_doc.block_ranges,
                                doc.preview.cum_heights(),
                                doc.preview.last_max_scroll_y(),
                            ));
                        }
                    }
                }

                let preview_opts = PreviewOptions {
                    base_dir: base.as_deref(),
                    code_line_numbers,
                    max_content_width,
                    allow_local_open: true,
                    pending_images: Some(pending_imgs.as_slice()),
                    highlight_block,
                };
                let out = doc
                    .preview
                    .ui_synced(ui, doc.uid, parsed_doc, th, key, preview_opts, pre_sync_y);

                doc.scroll_sync.has_preview_frame = true;
                doc.scroll_sync.last_preview_scroll_y = out.scroll_y;
                doc.scroll_sync.last_preview_max_scroll_y = out.max_scroll_y;

                if sync_enabled && parsed_synced {
                    let preview_drove = out.user_scrolled
                        || (doc.scroll_sync.leader == ScrollLeader::Preview
                            && out.scroll_moved
                            && !out.programmatic_applied);
                    if preview_drove {
                        doc.scroll_sync.leader = ScrollLeader::Preview;
                        doc.scroll_sync.editor_dirty_sync = false;
                        doc.scroll_sync.pending_preview_scroll_y = None;
                        let target_byte = scroll_sync::preview_scroll_to_byte(
                            out.scroll_y,
                            out.max_scroll_y,
                            &parsed_doc.block_ranges,
                            doc.preview.cum_heights(),
                            doc_text_len,
                        );
                        doc.scroll_sync.pending_editor_scroll = Some(PendingEditorScroll {
                            target_byte,
                            preview_scroll_y: out.scroll_y,
                            preview_max_scroll_y: out.max_scroll_y,
                        });
                        if is_split {
                            ctx.request_repaint();
                        }
                    } else if doc.scroll_sync.leader == ScrollLeader::Editor
                        && !out.had_pending_nav
                        && (is_split || doc.scroll_sync.editor_dirty_sync || pre_sync_y.is_some())
                        && (doc.scroll_sync.editor_dirty_sync
                            || doc.scroll_sync.last_synced_version != doc_version
                            || out.layout_changed
                            || pre_sync_y.is_some())
                    {
                        let fresh_target_y = scroll_sync::editor_to_preview_scroll(
                            editor_top_byte,
                            doc.scroll_sync.last_editor_scroll_y,
                            doc.scroll_sync.last_editor_max_scroll_y,
                            &parsed_doc.block_ranges,
                            doc.preview.cum_heights(),
                            out.max_scroll_y,
                        );
                        doc.scroll_sync.editor_dirty_sync = false;
                        doc.scroll_sync.last_synced_version = doc_version;
                        if (fresh_target_y - out.scroll_y).abs() > 0.5 {
                            doc.scroll_sync.pending_preview_scroll_y = Some(fresh_target_y);
                            ctx.request_repaint();
                        } else {
                            doc.scroll_sync.pending_preview_scroll_y = None;
                        }
                    }
                }
                out.actions
            } else {
                Default::default()
            }
        };

        if let Some(off) = actions.toggle_task {
            let doc = self.doc_mut();
            doc.toggle_task(off);
            doc.scroll_sync.ignore_version_for_editor = Some(doc.version);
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
            || self.table_dialog_open
            || !self.pending_decode_fallback.is_empty()
            || !self.pending_large_file_confirm.is_empty()
            || self.pending_utf8_save.is_some()
            || self.pending_overwrite_save.is_some()
            || self.recovery_dialog_open
            || self.stats_popup_open
            || self.goto_line_open
            || self.palette.open;
        let cfg = ManualViewCfg {
            editor_font_size: self.settings.editor_font_size,
            editor_font_family: &self.settings.editor_font_family,
            preview_font_size: self.settings.preview_font_size,
            line_height: self.settings.line_height,
            para_spacing: self.settings.paragraph_spacing,
            sup_sub: self.settings.sup_sub,
            front_matter: self.settings.front_matter,
            math: self.settings.math,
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
                    SettingDep::Math => self.settings.math = true,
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
                    - [ ] 按 `Ctrl+K` 自定义全部快捷键，点击右上角日/夜图标切换 5 套原生主题\n\n\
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
}
