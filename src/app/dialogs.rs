//! 通知横幅与各类弹窗（未保存确认、编码回退、大文件确认、导出、恢复、字数统计与错误提示）。

use super::{AfterSaveAction, MdApp, NoticeKind};
use crate::backup::{self, DiskComparison};
use crate::dialog;
use crate::encoding::TextEncoding;
use crate::settings::{ExportMathMode, Settings};
use crate::stats;
use crate::theme::{self, CHROME, STATUS_BAR_H, ThemeId};
use crate::window_frame;
use crate::winutil;
use eframe::egui::{self, Align, Align2, Frame, Margin, Stroke};
use std::path::Path;
use std::time::Instant;

#[derive(Clone)]
pub(super) enum ConfirmAction {
    CloseTab(u64),
    CloseBatch(Vec<u64>),
    Quit,
    ReopenWithEncoding {
        uid: u64,
        encoding: TextEncoding,
        has_bom: bool,
    },
}

impl MdApp {
    pub(super) fn notice_banner_ui(&mut self, ctx: &egui::Context) {
        if self.jobs.is_busy() {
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

    pub(super) fn confirm_dialog(&mut self, ctx: &egui::Context) {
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
                let names: Vec<String> = uids
                    .iter()
                    .filter_map(|&u| self.idx_by_uid(u).map(|i| self.docs[i].display_name()))
                    .collect();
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
                let dirty_list: Vec<(u64, String)> = self
                    .docs
                    .iter()
                    .filter(|d| d.dirty)
                    .map(|d| (d.uid, d.display_name()))
                    .collect();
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
            ConfirmAction::ReopenWithEncoding { uid, encoding, has_bom } => {
                let Some(idx) = self.idx_by_uid(uid) else {
                    self.confirm = None;
                    return;
                };
                let name = self.docs[idx].display_name();
                let enc_label = encoding.display_label(has_bom);
                let mut choice = None;
                egui::Window::new("重新打开并放弃修改")
                    .order(egui::Order::Foreground)
                    .collapsible(false)
                    .resizable(false)
                    .default_width(380.0)
                    .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                    .show(ctx, |ui| {
                        ui.label(format!(
                            "文档「{name}」有未保存的修改。按 {enc_label} 重新打开将放弃所有未保存改动，是否继续？"
                        ));
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            if ui.button("放弃改动并重新打开").clicked() {
                                choice = Some(0);
                            }
                            if ui.button("取消").clicked() {
                                choice = Some(1);
                            }
                        });
                    });
                match choice {
                    Some(0) => {
                        self.confirm = None;
                        self.reopen_doc_with_encoding(ctx, idx, encoding, has_bom);
                    }
                    Some(_) => self.confirm = None,
                    None => {}
                }
            }
        }
    }

    pub(super) fn decode_fallback_dialog(&mut self, ctx: &egui::Context) {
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
                ui.label(format!(
                    "文件「{name}」既不是合法的 UTF-8 / UTF-16，也不是可识别的 GBK 文本。"
                ));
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
            } else {
                self.clear_pending_search_jump_for(&path);
            }
        }
    }

    pub(super) fn large_file_confirm_dialog(&mut self, ctx: &egui::Context) {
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
            } else {
                self.clear_pending_search_jump_for(&path);
            }
        }
    }

    pub(super) fn utf8_save_dialog(&mut self, ctx: &egui::Context) {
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

    pub(super) fn overwrite_save_dialog(&mut self, ctx: &egui::Context) {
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
                ui.label(egui::RichText::new("若选择覆盖，磁盘上的外部修改将被永久替换。").color(spec.semantic.warn));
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

    pub(super) fn error_dialog(&mut self, ctx: &egui::Context) {
        let Some(msg) = self.error.clone() else { return };
        egui::Window::new("错误")
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .max_width(460.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(msg);
                ui.add_space(6.0);
                if ui.button("确定").clicked() {
                    self.error = None;
                }
            });
    }

    fn doc_export_stem(doc: &crate::document::Document) -> String {
        doc.path
            .as_deref()
            .and_then(Path::file_stem)
            .map(|s| s.to_string_lossy().into_owned())
            .or_else(|| doc.title_hint.clone())
            .unwrap_or_else(|| "export".into())
    }

    fn build_print_export_options(
        &self,
        doc: &crate::document::Document,
        stem: String,
    ) -> crate::export::ExportOptions {
        crate::export::ExportOptions {
            full_document: true,
            theme: ThemeId::ZenHorizon,
            embed_images_base64: true,
            sanitize_raw_html: self.settings.export_sanitize_raw_html,
            base_dir: doc.base_dir().map(Path::to_path_buf),
            sup_sub: self.settings.sup_sub,
            math: self.settings.math,
            math_mode: self.settings.export_math_mode,
            fallback_title: stem,
        }
    }

    pub(super) fn start_export_dialog(&mut self, ctx: &egui::Context, full_document: bool) {
        let doc = self.doc();
        let stem = Self::doc_export_stem(doc);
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
            math: self.settings.math,
            math_mode: self.settings.export_math_mode,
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

    pub(super) fn start_export_pdf(&mut self, ctx: &egui::Context) {
        let Some(edge_exe) = crate::pdf_export::find_edge_executable() else {
            self.error = Some(crate::pdf_export::EDGE_NOT_FOUND_MESSAGE.to_string());
            return;
        };

        let doc = self.doc();
        let stem = Self::doc_export_stem(doc);
        let default_name = format!("{stem}.pdf");

        let Some(picked) = rfd::FileDialog::new()
            .add_filter("PDF 文档", &["pdf"])
            .add_filter("所有文件", &["*"])
            .set_file_name(default_name)
            .save_file()
        else {
            return;
        };

        let out_path = winutil::clean_path(&picked);
        let md = doc.text.clone();
        let opts = self.build_print_export_options(doc, stem);
        self.jobs.spawn_pdf(ctx.clone(), move || {
            let report = crate::export::export_markdown_with_report(&md, &opts);
            let temp_html = match crate::pdf_export::write_temp_print_html(&report.html) {
                Ok(p) => crate::pdf_export::TempFileGuard::new(p),
                Err(e) => return crate::jobs::JobResult::Failed(e),
            };
            if let Err(e) = crate::pdf_export::export_html_to_pdf(&edge_exe, temp_html.path(), &out_path) {
                return crate::jobs::JobResult::Failed(e);
            }
            crate::jobs::JobResult::PdfExportDone {
                path: out_path,
                failed_images: report.failed_images,
                removed_tags: report.removed_tags,
                removed_attrs: report.removed_attrs,
            }
        });
    }

    pub(super) fn print_current_doc(&mut self) {
        let doc = self.doc();
        let stem = Self::doc_export_stem(doc);
        let opts = self.build_print_export_options(doc, stem);
        let report = crate::export::export_markdown_with_report(&doc.text, &opts);
        let printable_html = crate::pdf_export::inject_print_script(&report.html);
        let temp_path = match crate::pdf_export::write_temp_print_html(&printable_html) {
            Ok(p) => p,
            Err(e) => {
                self.error = Some(e);
                return;
            }
        };
        if let Err(e) = winutil::open_default(&temp_path.to_string_lossy()) {
            let _ = std::fs::remove_file(&temp_path);
            self.error = Some(format!("无法在系统默认浏览器中打开打印页：{e}"));
            return;
        }
        if let Some(warn) =
            crate::export::format_export_warning(&report.failed_images, &report.removed_tags, &report.removed_attrs)
        {
            self.show_warn_notice(warn);
        }
    }

    pub(super) fn export_dialog_window(&mut self, ctx: &egui::Context) {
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
                ui.add_space(8.0);
                ui.label(egui::RichText::new("公式渲染").strong());
                ui.horizontal(|ui| {
                    ui.radio_value(
                        &mut self.settings.export_math_mode,
                        ExportMathMode::KatexCdn,
                        "KaTeX（CDN）",
                    );
                    ui.radio_value(
                        &mut self.settings.export_math_mode,
                        ExportMathMode::RawSource,
                        "不渲染（保留源码）",
                    );
                });
                if self.settings.export_embed_images && self.settings.export_math_mode == ExportMathMode::KatexCdn {
                    let spec = theme::current(ctx);
                    ui.label(
                        egui::RichText::new("提示：当前已开启图片离线内嵌，但 KaTeX（CDN）公式渲染仍需联网加载。")
                            .small()
                            .color(spec.semantic.warn),
                    );
                }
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

    pub(super) fn recovery_dialog_window(&mut self, ctx: &egui::Context) {
        let backdrop_active =
            self.recovery_dialog_open && !self.settings_open && !self.shortcuts_ui.open && !self.palette.open;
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
        let subtitle = format!(
            "检测到 {} 个未正常退出的文档快照，请选择恢复或丢弃",
            self.recovery_items.len()
        );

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

    pub(super) fn table_dialog_window(&mut self, ctx: &egui::Context) {
        let backdrop_active =
            self.table_dialog_open && !self.settings_open && !self.shortcuts_ui.open && !self.recovery_dialog_open;
        dialog::paint_single_dialog_backdrop(ctx, dialog::table_dialog_id(), backdrop_active);

        if !self.table_dialog_open || self.doc().is_special() {
            if self.doc().is_special() {
                self.table_dialog_open = false;
            }
            dialog::reset_dialog_drag_offset(ctx, dialog::table_dialog_id());
            return;
        }

        let mut open = self.table_dialog_open;
        let mut insert_clicked = false;
        let mut cancel_clicked = false;
        let spec = theme::current(ctx);

        if !self.settings_open
            && !self.shortcuts_ui.open
            && !self.recovery_dialog_open
            && !egui::Popup::is_any_open(ctx)
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter))
        {
            insert_clicked = true;
        }

        dialog::dialog_shell(
            ctx,
            dialog::table_dialog_id(),
            430.0,
            370.0,
            "table_dialog_scroll",
            "插入 Markdown 表格",
            "设置行数与列数，确认后在光标处插入 GFM 表格",
            &mut open,
            |ui, section| match section {
                dialog::DialogSection::SubHeader => {}
                dialog::DialogSection::Body => {
                    egui::Frame::new()
                        .inner_margin(Margin::symmetric(16, 14))
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 10.0;
                            dialog::section_card(ui, "表格尺寸", Some("GFM 表格"), |ui| {
                                ui.spacing_mut().item_spacing.y = 6.0;
                                dialog::setting_row(ui, "行数（含表头）", |ui| {
                                    let mut r_f = (self.table_rows.clamp(2, 20)) as f32;
                                    let txt = format!("{} 行", self.table_rows.clamp(2, 20));
                                    let (changed, _) = dialog::value_slider(
                                        ui,
                                        "slider_table_rows",
                                        &mut r_f,
                                        2.0..=20.0,
                                        1.0,
                                        &txt,
                                        60.0,
                                    );
                                    if changed {
                                        self.table_rows = (r_f.round() as usize).clamp(2, 20);
                                    }
                                });
                                dialog::setting_row(ui, "列数", |ui| {
                                    let mut c_f = (self.table_cols.clamp(1, 12)) as f32;
                                    let txt = format!("{} 列", self.table_cols.clamp(1, 12));
                                    let (changed, _) = dialog::value_slider(
                                        ui,
                                        "slider_table_cols",
                                        &mut c_f,
                                        1.0..=12.0,
                                        1.0,
                                        &txt,
                                        60.0,
                                    );
                                    if changed {
                                        self.table_cols = (c_f.round() as usize).clamp(1, 12);
                                    }
                                });
                            });

                            let rows = self.table_rows.clamp(2, 20);
                            let cols = self.table_cols.clamp(1, 12);
                            let summary = format!("将插入 {} 行 × {} 列（1 行表头 + {} 行数据）", rows, cols, rows - 1);
                            Frame::new()
                                .fill(spec.input_bg)
                                .stroke(Stroke::new(1.0, spec.border))
                                .corner_radius(6)
                                .inner_margin(Margin::symmetric(12, 8))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(egui::RichText::new(summary).size(12.5).color(spec.text_fg));
                                    ui.add_space(2.0);
                                    ui.label(
                                        egui::RichText::new("支持 Ctrl+Z 一步撤销 · 按 Enter 确认插入")
                                            .size(11.5)
                                            .color(spec.muted_fg),
                                    );
                                });
                        });
                }
                dialog::DialogSection::Footer => {
                    if dialog::secondary_button(ui, "重置 3×3").clicked() {
                        self.table_rows = 3;
                        self.table_cols = 3;
                    }
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        if dialog::primary_button(ui, "插入表格").clicked() {
                            insert_clicked = true;
                        }
                        if dialog::secondary_button(ui, "取消").clicked() {
                            cancel_clicked = true;
                        }
                    });
                }
            },
        );

        self.table_dialog_open = open && !insert_clicked && !cancel_clicked;
        if insert_clicked {
            let rows = self.table_rows.clamp(2, 20);
            let cols = self.table_cols.clamp(1, 12);
            self.run_editor_format(ctx, |c, d| crate::editor::insert_table(c, d, rows, cols));
            ctx.request_repaint();
        }
        if !self.table_dialog_open {
            dialog::reset_dialog_drag_offset(ctx, dialog::table_dialog_id());
        }
    }

    pub(super) fn stats_popup_window(&mut self, ctx: &egui::Context) {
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
        let popup_offset = [
            CHROME.stats_popup_offset[0],
            CHROME.stats_popup_offset[1] - bot_occluded_pt,
        ];
        egui::Window::new("字数统计")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::RIGHT_BOTTOM, popup_offset)
            .show(ctx, |ui| {
                ui.weak(format!("统计范围：{title_note}（已排除 Front Matter）"));
                ui.add_space(4.0);
                egui::Grid::new("stats_detail_grid")
                    .num_columns(2)
                    .spacing([24.0, 4.0])
                    .show(ui, |ui| {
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

    pub(super) fn goto_line_window(&mut self, ctx: &egui::Context) {
        if !self.goto_line_open || self.doc().is_special() {
            self.goto_line_open = false;
            self.goto_line_ime_composing = false;
            return;
        }

        let was_composing = self.goto_line_ime_composing;
        let mut next_composing = was_composing;
        let mut saw_nonempty_preedit = false;
        ctx.input(|i| {
            for ev in &i.events {
                match ev {
                    egui::Event::Ime(egui::ImeEvent::Preedit { text, .. }) => {
                        let composing = !text.is_empty();
                        next_composing = composing;
                        saw_nonempty_preedit |= composing;
                    }
                    egui::Event::Ime(egui::ImeEvent::Commit(_)) => {
                        next_composing = false;
                    }
                    _ => {}
                }
            }
        });
        let ime_blocking = was_composing || saw_nonempty_preedit;
        self.goto_line_ime_composing = next_composing;

        let other_modal = self.settings_open
            || self.shortcuts_ui.open
            || self.confirm.is_some()
            || self.error.is_some()
            || self.export_dialog_open
            || self.recovery_dialog_open
            || !self.pending_decode_fallback.is_empty()
            || !self.pending_large_file_confirm.is_empty()
            || self.pending_utf8_save.is_some()
            || self.pending_overwrite_save.is_some();

        if !other_modal
            && !ime_blocking
            && !egui::Popup::is_any_open(ctx)
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.goto_line_open = false;
            self.goto_line_error = None;
            self.goto_line_ime_composing = false;
            let ed_id = crate::editor::editor_id(self.doc().uid);
            ctx.memory_mut(|m| m.request_focus(ed_id));
            ctx.request_repaint();
            return;
        }

        let spec = theme::current(ctx);
        let total_lines = self.doc().hl.line_count();
        let goto_win_id = egui::Id::unique("thundermd_goto_line_window");
        let goto_input_id = egui::Id::unique("thundermd_goto_line_input");
        let mut close_requested = false;
        let mut confirm_requested = false;

        let frame = Frame::new()
            .fill(spec.popup_bg)
            .stroke(Stroke::new(1.0, spec.border))
            .shadow(spec.popup_shadow)
            .corner_radius(egui::CornerRadius::same(10))
            .inner_margin(Margin::symmetric(14, 12));

        egui::Window::new("跳转到行")
            .id(goto_win_id)
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .order(egui::Order::Foreground)
            .anchor(Align2::CENTER_TOP, [0.0, crate::theme::TOP_BAR_H + 16.0])
            .frame(frame)
            .show(ctx, |ui| {
                ui.set_width(320.0);
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("跳转到行")
                            .size(13.5)
                            .strong()
                            .color(spec.strong_fg),
                    );
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("×").on_hover_text("关闭 (Esc)").clicked() {
                            close_requested = true;
                        }
                        ui.label(
                            egui::RichText::new(format!("共 {} 行", stats::format_thousands(total_lines)))
                                .size(11.5)
                                .color(spec.muted_fg),
                        );
                    });
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let edit = egui::TextEdit::singleline(&mut self.goto_line_input)
                        .id(goto_input_id)
                        .desired_width(228.0)
                        .hint_text("行号 或 行:列（如 42 或 42:10）");
                    let resp = ui.add(edit);
                    if self.goto_line_focus {
                        resp.request_focus();
                        if !self.goto_line_input.is_empty()
                            && let Some(mut state) = egui::TextEdit::load_state(ctx, goto_input_id)
                        {
                            let len = self.goto_line_input.chars().count();
                            state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                                egui::text::CCursor::new(0),
                                egui::text::CCursor::new(len),
                            )));
                            state.store(ctx, goto_input_id);
                        }
                        self.goto_line_focus = false;
                    }
                    if resp.changed() {
                        self.goto_line_error = None;
                    }
                    if dialog::primary_button(ui, "跳转").clicked() {
                        confirm_requested = true;
                    }
                });
                if let Some(err) = &self.goto_line_error {
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new(err).small().color(spec.semantic.error));
                }
            });

        if !other_modal
            && !ime_blocking
            && !egui::Popup::is_any_open(ctx)
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter))
        {
            confirm_requested = true;
        }

        if close_requested {
            self.goto_line_open = false;
            self.goto_line_error = None;
            self.goto_line_ime_composing = false;
            let ed_id = crate::editor::editor_id(self.doc().uid);
            ctx.memory_mut(|m| m.request_focus(ed_id));
            ctx.request_repaint();
        } else if confirm_requested {
            if let Some((line, col)) = crate::editor::parse_goto_line_input(&self.goto_line_input) {
                let byte_off = crate::editor::resolve_goto_byte_offset(&self.doc().text, line, col);
                let doc = self.doc_mut();
                doc.scroll_sync.reset();
                doc.pending_selection = Some(byte_off..byte_off);
                doc.scroll_to_selection = true;
                let uid = doc.uid;
                self.goto_line_open = false;
                self.goto_line_error = None;
                self.goto_line_ime_composing = false;
                ctx.memory_mut(|m| m.request_focus(crate::editor::editor_id(uid)));
                ctx.request_repaint();
            } else {
                self.goto_line_error = Some("请输入有效行号，如 42 或 42:10".into());
                ctx.memory_mut(|m| m.request_focus(goto_input_id));
                ctx.request_repaint();
            }
        }
    }
}
