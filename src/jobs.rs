//! 后台任务调度中心（HTML 导入导出、异步图片编码写盘与大文件异步加载）。

use crate::disk_watch::DiskState;
use crate::encoding::DecodedText;
use crate::import::ImportedDoc;
use crate::theme::{self, STATUS_BAR_H};
use crate::winutil;
use eframe::egui::{self, Align2, Frame, Id, Margin, Stroke};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

pub enum FileLoadError {
    Io(String),
    UnrecognizedEncoding(PathBuf),
}

pub struct LoadedFileResult {
    pub path: PathBuf,
    pub silent: bool,
    pub result: Result<(DecodedText, DiskState), FileLoadError>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExportKind {
    Html,
    Pdf,
}

pub enum JobResult {
    ExportDone {
        path: PathBuf,
        failed_images: Vec<String>,
        removed_tags: Vec<String>,
        removed_attrs: Vec<String>,
    },
    PdfExportDone {
        path: PathBuf,
        failed_images: Vec<String>,
        removed_tags: Vec<String>,
        removed_attrs: Vec<String>,
    },
    ImportDone(ImportedDoc),
    ImageSaved {
        path: PathBuf,
    },
    ImageSaveFailed {
        path: PathBuf,
        error: String,
    },
    FileLoaded(LoadedFileResult),
    Failed(String),
    PdfFailed(String),
}

#[derive(Clone)]
pub struct LastExport {
    pub kind: ExportKind,
    pub path: PathBuf,
    pub warning: Option<String>,
}

pub struct PollEvents {
    pub imports: Vec<ImportedDoc>,
    pub saved_images: Vec<PathBuf>,
    pub failed_image_saves: Vec<(PathBuf, String)>,
    pub loaded_files: Vec<LoadedFileResult>,
    pub error: Option<String>,
}

pub struct JobHub {
    tx: mpsc::Sender<JobResult>,
    rx: mpsc::Receiver<JobResult>,
    pub running: usize,
    running_html: usize,
    running_pdf: usize,
    loading_files: Vec<PathBuf>,
    pub last_exported: Option<LastExport>,
}

impl Default for JobHub {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            running: 0,
            running_html: 0,
            running_pdf: 0,
            loading_files: Vec::new(),
            last_exported: None,
        }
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
        self.running_html += 1;
        self.spawn_inner(ctx, work, |msg| JobResult::Failed(format!("后台任务异常：{msg}")));
    }

    pub fn spawn_pdf(&mut self, ctx: egui::Context, work: impl FnOnce() -> JobResult + Send + 'static) {
        self.running_pdf += 1;
        self.spawn_inner(
            ctx,
            move || match work() {
                JobResult::Failed(e) => JobResult::PdfFailed(e),
                other => other,
            },
            |msg| JobResult::PdfFailed(format!("后台导出 PDF 异常：{msg}")),
        );
    }

    pub fn spawn_image_save(
        &mut self,
        ctx: egui::Context,
        path: PathBuf,
        work: impl FnOnce() -> Result<PathBuf, String> + Send + 'static,
    ) {
        let fallback_path = path.clone();
        self.spawn_inner(
            ctx,
            move || match work() {
                Ok(saved) => JobResult::ImageSaved { path: saved },
                Err(error) => JobResult::ImageSaveFailed { path, error },
            },
            move |msg| JobResult::ImageSaveFailed {
                path: fallback_path,
                error: format!("后台任务异常：{msg}"),
            },
        );
    }

    pub fn spawn_file_load(
        &mut self,
        ctx: egui::Context,
        path: PathBuf,
        silent: bool,
        work: impl FnOnce() -> Result<(DecodedText, DiskState), FileLoadError> + Send + 'static,
    ) {
        self.loading_files.push(path.clone());
        let fallback_path = path.clone();
        self.spawn_inner(
            ctx,
            move || {
                JobResult::FileLoaded(LoadedFileResult {
                    path,
                    silent,
                    result: work(),
                })
            },
            move |msg| {
                JobResult::FileLoaded(LoadedFileResult {
                    path: fallback_path,
                    silent,
                    result: Err(FileLoadError::Io(format!("读取文件异常：{msg}"))),
                })
            },
        );
    }

    pub fn is_loading_file(&self, path: &Path) -> bool {
        self.loading_files
            .iter()
            .any(|p| crate::sidebar::files::paths_eq(p, path))
    }

    fn spawn_inner(
        &mut self,
        ctx: egui::Context,
        work: impl FnOnce() -> JobResult + Send + 'static,
        on_panic: impl FnOnce(String) -> JobResult + Send + 'static,
    ) {
        let tx = self.tx.clone();
        self.running += 1;
        std::thread::spawn(move || {
            let res = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)) {
                Ok(res) => res,
                Err(payload) => on_panic(panic_payload_to_string(payload)),
            };
            let _ = tx.send(res);
            ctx.request_repaint();
        });
    }

    pub fn poll(&mut self) -> PollEvents {
        let mut imports = Vec::new();
        let mut saved_images = Vec::new();
        let mut failed_image_saves = Vec::new();
        let mut loaded_files = Vec::new();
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
                    self.running_html = self.running_html.saturating_sub(1);
                    self.last_exported = Some(LastExport {
                        kind: ExportKind::Html,
                        path,
                        warning: crate::export::format_export_warning(&failed_images, &removed_tags, &removed_attrs),
                    });
                }
                JobResult::PdfExportDone {
                    path,
                    failed_images,
                    removed_tags,
                    removed_attrs,
                } => {
                    self.running_pdf = self.running_pdf.saturating_sub(1);
                    self.last_exported = Some(LastExport {
                        kind: ExportKind::Pdf,
                        path,
                        warning: crate::export::format_export_warning(&failed_images, &removed_tags, &removed_attrs),
                    });
                }
                JobResult::ImportDone(doc) => {
                    self.running_html = self.running_html.saturating_sub(1);
                    imports.push(doc);
                }
                JobResult::ImageSaved { path } => saved_images.push(path),
                JobResult::ImageSaveFailed { path, error } => failed_image_saves.push((path, error)),
                JobResult::FileLoaded(loaded) => {
                    if let Some(pos) = self
                        .loading_files
                        .iter()
                        .position(|p| crate::sidebar::files::paths_eq(p, &loaded.path))
                    {
                        self.loading_files.remove(pos);
                    }
                    loaded_files.push(loaded);
                }
                JobResult::Failed(e) => {
                    self.running_html = self.running_html.saturating_sub(1);
                    error = Some(e);
                }
                JobResult::PdfFailed(e) => {
                    self.running_pdf = self.running_pdf.saturating_sub(1);
                    error = Some(e);
                }
            }
        }
        PollEvents {
            imports,
            saved_images,
            failed_image_saves,
            loaded_files,
            error,
        }
    }

    pub fn is_busy(&self) -> bool {
        self.running_html > 0 || self.running_pdf > 0 || !self.loading_files.is_empty()
    }

    pub fn has_banner(&self) -> bool {
        self.is_busy() || self.last_exported.is_some()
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
                        if let Some(path) = self.loading_files.first() {
                            let name = path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| path.display().to_string());
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(format!("正在读取文件：{name}…"));
                            });
                            return;
                        }
                        if self.running_pdf > 0 {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label("正在后台导出 PDF…");
                            });
                            return;
                        }
                        if self.running_html > 0 {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label("正在后台处理 HTML 任务…");
                            });
                            return;
                        }
                        let Some(exported) = self.last_exported.clone() else {
                            return;
                        };

                        let path = exported.path;
                        let name = path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| path.display().to_string());
                        let (open_btn_label, done_label) = match exported.kind {
                            ExportKind::Html => ("用浏览器打开", format!("✓ 已导出 HTML：{name}")),
                            ExportKind::Pdf => ("打开文件", format!("✓ 已导出 PDF：{name}")),
                        };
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
                                if ui.button(open_btn_label).clicked() {
                                    let _ = winutil::open_default(&path.to_string_lossy());
                                }
                                if ui.button("打开所在文件夹").clicked() {
                                    winutil::reveal_in_explorer(&path);
                                }
                            });
                        } else {
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new(done_label).strong().color(spec.semantic.success));
                                if ui.button(open_btn_label).clicked() {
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

    #[test]
    fn file_load_and_image_save_jobs_update_loading_state_and_events() {
        let mut hub = JobHub::default();
        let target = PathBuf::from(r"C:\tmp\large.md");
        hub.spawn_file_load(egui::Context::default(), target.clone(), false, || {
            Err(FileLoadError::Io("simulated".into()))
        });
        assert!(hub.is_loading_file(&target));
        assert!(hub.has_banner());

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut loaded = Vec::new();
        while Instant::now() < deadline {
            let ev = hub.poll();
            loaded.extend(ev.loaded_files);
            if !loaded.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(loaded.len(), 1);
        assert!(!hub.is_loading_file(&target));
        assert!(!hub.has_banner());

        let img_path = PathBuf::from(r"C:\tmp\assets\paste_1.png");
        let img_ret = img_path.clone();
        hub.spawn_image_save(egui::Context::default(), img_path.clone(), move || Ok(img_ret));
        assert!(!hub.has_banner(), "后台图片落盘不应触发 HTML 任务浮条");

        let deadline2 = Instant::now() + Duration::from_secs(5);
        let mut saved = Vec::new();
        while Instant::now() < deadline2 {
            let ev = hub.poll();
            saved.extend(ev.saved_images);
            if !saved.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(saved, vec![img_path]);
    }

    #[test]
    fn spawn_pdf_updates_last_exported_and_handles_pdf_failure() {
        let mut hub = JobHub::default();
        hub.spawn_pdf(egui::Context::default(), || JobResult::PdfExportDone {
            path: PathBuf::from("out.pdf"),
            failed_images: vec!["missing.png".into()],
            removed_tags: Vec::new(),
            removed_attrs: Vec::new(),
        });
        assert_eq!(hub.running, 1);

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let _ = hub.poll();
            if hub.last_exported.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        let exported = hub.last_exported.take().expect("应收到 PdfExportDone");
        assert_eq!(exported.kind, ExportKind::Pdf);
        assert_eq!(exported.path, PathBuf::from("out.pdf"));
        assert!(exported.warning.expect("应包含图片警告").contains("missing.png"));
        assert_eq!(hub.running_pdf, 0);

        hub.spawn_pdf(egui::Context::default(), || JobResult::Failed("模拟超时".into()));
        let deadline2 = Instant::now() + Duration::from_secs(5);
        let mut err = None;
        while Instant::now() < deadline2 {
            let ev = hub.poll();
            if ev.error.is_some() {
                err = ev.error;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(err.as_deref(), Some("模拟超时"));
        assert_eq!(hub.running_pdf, 0);
        assert!(!hub.has_banner());
    }

    #[test]
    fn is_busy_and_banner_prioritize_active_jobs_over_last_exported() {
        let mut hub = JobHub::default();
        assert!(!hub.is_busy());

        hub.last_exported = Some(LastExport {
            kind: ExportKind::Html,
            path: PathBuf::from(r"C:\notes\out.html"),
            warning: None,
        });
        assert!(hub.has_banner());
        assert!(!hub.is_busy());

        // 存在大文件加载任务时，is_busy 必须为 true，且浮层应优先展示加载进度而非旧导出结果
        hub.loading_files.push(PathBuf::from(r"C:\notes\huge.md"));
        assert!(hub.is_busy());

        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        crate::theme::apply(&ctx, crate::theme::ThemeId::ZenHorizon);
        let mut texts = Vec::new();
        fn collect(s: &egui::Shape, out: &mut Vec<String>) {
            match s {
                egui::Shape::Text(t) => out.push(t.galley.text().to_string()),
                egui::Shape::Vec(v) => v.iter().for_each(|x| collect(x, out)),
                _ => {}
            }
        }
        // egui::Area::anchor 首帧测量尺寸，第二帧正式绘制到目标区域
        for _ in 0..2 {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::pos2(0.0, 0.0),
                        egui::vec2(800.0, 600.0),
                    )),
                    focused: true,
                    ..Default::default()
                },
                |ui| {
                    hub.floating_banner_ui(ui.ctx());
                },
            );
            out.textures_delta.clear();
            texts.clear();
            for clipped in &out.shapes {
                collect(&clipped.shape, &mut texts);
            }
        }
        assert!(
            texts.iter().any(|t| t.contains("正在读取文件：huge.md")),
            "active file loading banner should take precedence over last_exported: {texts:?}"
        );

        hub.loading_files.clear();
        hub.running_pdf = 1;
        assert!(hub.is_busy());
    }
}
