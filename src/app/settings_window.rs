//! 外观与编辑器设置弹窗。

use super::{APP_NAME, MdApp};
use crate::dialog;
use crate::file_assoc::AssocStatus;
use crate::fonts::{self, FontCatalog};
use crate::theme::{self, ThemeId};
use crate::window_frame;
use eframe::egui::{self, Align, Margin, vec2};

impl MdApp {
    pub(super) fn settings_window(&mut self, ctx: &egui::Context) {
        if !self.settings_open {
            dialog::reset_dialog_drag_offset(ctx, dialog::settings_dialog_id());
            return;
        }
        let mut open = self.settings_open;
        let mut fonts_changed = false;
        let all_fonts = self
            .font_catalog
            .as_ref()
            .map(FontCatalog::all_names)
            .unwrap_or_default();
        let mono_fonts = self
            .font_catalog
            .as_ref()
            .map(FontCatalog::mono_names)
            .unwrap_or_default();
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
                                .then(|| {
                                    self.font_catalog
                                        .as_ref()
                                        .map(|c| format!("共 {} 个字体族", c.families.len()))
                                })
                                .flatten();
                            dialog::section_card(ui, "字体", font_count_note.as_deref(), |ui| {
                                ui.spacing_mut().item_spacing.y = 4.0;
                                if scanning {
                                    ui.label(
                                        egui::RichText::new("正在后台扫描系统字体…")
                                            .size(12.5)
                                            .color(spec.muted_fg),
                                    );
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
                                        src.iter()
                                            .filter(|n| n.to_ascii_lowercase().contains(&filter))
                                            .cloned()
                                            .collect()
                                    }
                                };
                                let filtered_all = filter_list(&all_fonts);
                                let filtered_mono = if mono_fonts.is_empty() {
                                    &filtered_all
                                } else {
                                    &filter_list(&mono_fonts)
                                };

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
                                    "toggle_math",
                                    "数学公式 $…$",
                                    &mut self.settings.math,
                                    true,
                                    0,
                                    Some("支持行内 $...$ 与块级 $$...$$ 数学公式"),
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
                                    "toggle_sync_scroll",
                                    "分屏同步滚动",
                                    &mut self.settings.sync_scroll,
                                    true,
                                    0,
                                    Some("分屏模式下编辑区与预览区按对应内容位置双向同步滚动"),
                                    |_| {},
                                );
                                dialog::setting_toggle_row(
                                    ui,
                                    "toggle_show_line_numbers",
                                    "显示行号",
                                    &mut self.settings.show_line_numbers,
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
                                        egui::RichText::new(
                                            "默认 30 秒，设为 0 表示关闭；仅在有未保存改动时于后台生成崩溃恢复快照",
                                        )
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
        } else if !ctx.input(|i| i.pointer.primary_down()) && (ctx.zoom_factor() - self.settings.ui_zoom).abs() > 1e-4 {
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
            ctx.request_discard("fonts changed");
        }
    }
}

fn font_combo(ui: &mut egui::Ui, id_salt: &str, selected: &mut String, names: &[String], default_label: &str) -> bool {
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
