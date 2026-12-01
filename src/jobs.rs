//! 后台任务调度中心（HTML 导入 / 导出异步执行 + 完成提示条）。

use crate::import::ImportedDoc;
use crate::theme::{self, STATUS_BAR_H};
use crate::winutil;
use eframe::egui::{self, Align2, Frame, Id, Margin, Stroke};
use std::path::PathBuf;
use std::sync::mpsc;

pub enum JobResult {
    ExportDone {
        path: PathBuf,
        failed_images: Vec<String>,
        removed_tags: Vec<String>,
        removed_attrs: Vec<String>,
    },
    ImportDone(ImportedDoc),
    Failed(String),
}

#[derive(Clone)]
pub struct LastExport {
    pub path: PathBuf,
    pub warning: Option<String>,
}

pub struct PollEvents {
    pub imports: Vec<ImportedDoc>,
    pub error: Option<String>,
}

pub struct JobHub {
    tx: mpsc::Sender<JobResult>,
    rx: mpsc::Receiver<JobResult>,
    pub running: usize,
    pub last_exported: Option<LastExport>,
}

impl Default for JobHub {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self { tx, rx, running: 0, last_exported: None }
    }
}

fn panic_payload_to_string(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "未知 panic".to_string()
    }
}

impl JobHub {
    pub fn spawn(&mut self, ctx: egui::Context, work: impl FnOnce() -> JobResult + Send + 'static) {
        let tx = self.tx.clone();
        self.running += 1;
        std::thread::spawn(move || {
            let res = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)) {
                Ok(res) => res,
                Err(payload) => JobResult::Failed(format!("后台任务异常：{}", panic_payload_to_string(payload))),
            };
            let _ = tx.send(res);
            ctx.request_repaint();
        });
    }

    pub fn poll(&mut self) -> PollEvents {
        let mut imports = Vec::new();
        let mut error = None;
        while let Ok(res) = self.rx.try_recv() {
            self.running = self.running.saturating_sub(1);
            match res {
                JobResult::ExportDone {
                    path,
                    failed_images,
                    removed_tags,
                    removed_attrs,
                } => {
                    self.last_exported = Some(LastExport {
                        path,
                        warning: crate::export::format_export_warning(
                            &failed_images,
                            &removed_tags,
                            &removed_attrs,
                        ),
                    });
                }
                JobResult::ImportDone(doc) => imports.push(doc),
                JobResult::Failed(e) => error = Some(e),
            }
        }
        PollEvents { imports, error }
    }

    pub fn has_banner(&self) -> bool {
        self.running > 0 || self.last_exported.is_some()
    }

    pub fn floating_banner_ui(&mut self, ctx: &egui::Context) {
        if !self.has_banner() {
            return;
        }
        let spec = theme::current(ctx);
        egui::Area::new(Id::unique("jobs_floating_banner"))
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
                        let Some(exported) = self.last_exported.clone() else {
                            if self.running > 0 {
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.label("正在后台处理 HTML 任务…");
                                });
                            }
                            return;
                        };

                        let path = exported.path;
                        let name = path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| path.display().to_string());
                        let mut dismiss = false;
                        if let Some(warn_msg) = exported.warning {
                            ui.set_max_width(520.0);
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(format!("⚠ {warn_msg}"))
                                            .strong()
                                            .color(spec.semantic.warn),
                                    )
                                    .wrap(),
                                );
                                if ui.small_button("×").on_hover_text("关闭提示").clicked() {
                                    dismiss = true;
                                }
                            });
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new(&name).color(spec.muted_fg));
                                if ui.button("用浏览器打开").clicked() {
                                    let _ = winutil::open_default(&path.to_string_lossy());
                                }
                                if ui.button("打开所在文件夹").clicked() {
                                    winutil::reveal_in_explorer(&path);
                                }
                            });
                        } else {
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(format!("✓ 已导出 HTML：{name}"))
                                        .strong()
                                        .color(spec.semantic.success),
                                );
                                if ui.button("用浏览器打开").clicked() {
                                    let _ = winutil::open_default(&path.to_string_lossy());
                                }
                                if ui.button("打开所在文件夹").clicked() {
                                    winutil::reveal_in_explorer(&path);
                                }
                                if ui.small_button("×").on_hover_text("关闭提示").clicked() {
                                    dismiss = true;
                                }
                            });
                        }
                        if dismiss {
                            self.last_exported = None;
                        }
                    });
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn spawn_catches_panic_and_decrements_running_count() {
        let mut hub = JobHub::default();
        hub.spawn(egui::Context::default(), || -> JobResult {
            panic!("模拟后台任务崩溃");
        });
        assert_eq!(hub.running, 1);

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut error = None;
        while Instant::now() < deadline {
            let polled = hub.poll();
            if polled.error.is_some() {
                error = polled.error;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        assert_eq!(hub.running, 0);
        let msg = error.expect("panic 应转化为 JobResult::Failed");
        assert!(msg.contains("后台任务异常："), "实际错误：{msg}");
        assert!(msg.contains("模拟后台任务崩溃"), "实际错误：{msg}");
    }

    #[test]
    fn export_done_populates_sanitization_warning_notice() {
        let mut hub = JobHub::default();
        hub.spawn(egui::Context::default(), || JobResult::ExportDone {
            path: PathBuf::from("out.html"),
            failed_images: Vec::new(),
            removed_tags: vec!["script".into(), "iframe".into()],
            removed_attrs: vec!["onerror".into()],
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let _ = hub.poll();
            if hub.last_exported.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let exported = hub.last_exported.expect("应收到 ExportDone");
        let warn = exported.warning.expect("有过滤项时必须生成提示");
        assert!(warn.contains("<script>"));
        assert!(warn.contains("<iframe>"));
        assert!(warn.contains("onerror"));
    }
}
