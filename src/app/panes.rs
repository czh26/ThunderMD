//! 中央工作区面板（欢迎主页、语法说明书、编辑区、预览区、分屏及外部变更横幅）。

use super::MdApp;
use crate::disk_watch::ExternalFileStatus;
use crate::document::{Document, ParseConfig};
use crate::editor::{self, EditorConfig};
use crate::find::{self, FindAction};
use crate::manual::{ManualAction, ManualViewCfg, SettingDep};
use crate::preview::PreviewOptions;
use crate::settings::ViewMode;
use crate::theme::{self, DividerStyle, PANE_INSET};
use crate::welcome::{self, WelcomeAction};
use crate::winutil;
use eframe::egui::{self, Align, Frame, Margin, Rect, Stroke, StrokeKind, UiBuilder, pos2, vec2};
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
                        let mid_x = avail.center().x.round();
                        let left_rect = Rect::from_min_max(avail.min, pos2(mid_x, avail.max.y));
                        let right_rect = Rect::from_min_max(pos2(mid_x, avail.min.y), avail.max);
                        render_pane(ui, left_rect, &mut |ui| self.editor_pane(ui));
                        render_pane(ui, right_rect, &mut |ui| self.preview_pane(ui));

                        match spec.divider {
                            DividerStyle::Dotted { color, step } => {
                                theme::paint_dotted_vline(
                                    ui.painter(),
                                    mid_x,
                                    avail.top(),
                                    avail.bottom(),
                                    color,
                                    step,
                                );
                            }
                            DividerStyle::Solid(color) => {
                                ui.painter().vline(mid_x, avail.y_range(), Stroke::new(1.0, color));
                            }
                            DividerStyle::GlassInset { .. } => {}
                        }
                    }
                }
            });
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
            let base = doc.base_dir().map(Path::to_path_buf);
            let find_cur = (preview_find_mode && doc.find.open)
                .then(|| doc.find.current_range())
                .flatten();
            if let Some((parsed_doc, th, key)) = doc.parsed.get() {
                let highlight_block =
                    find_cur.and_then(|r| super::commands::block_index_for_byte_range(&parsed_doc.block_ranges, &r));
                let preview_opts = PreviewOptions {
                    base_dir: base.as_deref(),
                    code_line_numbers,
                    max_content_width,
                    allow_local_open: true,
                    pending_images: Some(pending_imgs.as_slice()),
                    highlight_block,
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
            || self.stats_popup_open
            || self.palette.open;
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
