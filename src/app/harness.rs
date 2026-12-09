//! 截图自测与性能基准测试支持。

use super::MdApp;
use crate::commands::Command;
use crate::document::Document;
use crate::settings::RecentFile;
use crate::winutil;
use eframe::egui;
use std::path::PathBuf;
use std::time::Instant;

pub(super) struct ShotRunner {
    pub(super) path: PathBuf,
    pub(super) frames: u32,
    pub(super) settled_frames: u32,
    pub(super) started: Instant,
    pub(super) requested: bool,
    pub(super) commands: Vec<String>,
    pub(super) ran_commands: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum BenchMode {
    Typing,
    Idle,
}

impl BenchMode {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Typing => "typing",
            Self::Idle => "idle",
        }
    }
}

pub(super) struct BenchRunner {
    pub(super) mode: BenchMode,
    pub(super) frame: u32,
    pub(super) last_frame_start: Option<Instant>,
    pub(super) cpu_ms: Vec<f64>,
    pub(super) wall_ms: Vec<f64>,
    pub(super) out_path: Option<PathBuf>,
}

impl BenchRunner {
    pub(super) fn new(mode: BenchMode, out_path: Option<PathBuf>) -> Self {
        Self {
            mode,
            frame: 0,
            last_frame_start: None,
            cpu_ms: Vec::with_capacity(200),
            wall_ms: Vec::with_capacity(200),
            out_path,
        }
    }
}

impl MdApp {
    pub(super) fn init_bench_doc(&mut self) {
        let bench_doc = if let Some(path) = winutil::app_env_os("BENCH_FILE").map(PathBuf::from)
            && let Ok(doc) = Self::read_doc_from_disk(&path)
        {
            doc
        } else if winutil::app_env("BENCH_DOC").as_deref() == Some("10k") {
            Document::from_file(PathBuf::from("bench_10k.md"), build_10k_rich_bench_doc(None))
        } else {
            Document::from_file(PathBuf::from("bench_100k.md"), build_100k_bench_doc())
        };
        self.docs.push(bench_doc);
        self.active = 0;
        if let Some(q) = winutil::app_env("FIND_QUERY") {
            let doc = &mut self.docs[0];
            doc.find.query = q;
            doc.find.open = true;
            if winutil::app_env_os("FIND_REGEX").is_some() {
                doc.find.use_regex = true;
            }
            if winutil::app_env_os("FIND_REPLACE").is_some() {
                doc.find.show_replace = true;
            }
        }
    }

    pub(super) fn self_test_screenshot(&mut self, ctx: &egui::Context) {
        let Some(shot) = self.shot.as_mut() else { return };
        if ctx.will_discard() {
            return;
        }
        shot.frames += 1;
        let frames = shot.frames;
        let commands = if !shot.ran_commands && frames == 4 {
            shot.ran_commands = true;
            Some(shot.commands.clone())
        } else {
            None
        };
        if !shot.requested {
            let pending_imgs = ctx.has_pending_images();
            let timed_out = shot.started.elapsed() >= std::time::Duration::from_secs(6);
            if frames >= 20 && (!pending_imgs || timed_out) {
                shot.settled_frames += 1;
            } else {
                shot.settled_frames = 0;
            }
            if shot.settled_frames >= 2 || (frames >= 20 && timed_out) {
                shot.requested = true;
                let (path, ctx2) = (shot.path.clone(), ctx.clone());
                ctx.request_screenshot(move |img| {
                    let [w, h] = img.size;
                    let _ = image::save_buffer(&path, img.as_raw(), w as u32, h as u32, image::ColorType::Rgba8);
                    ctx2.send_viewport_cmd(egui::ViewportCommand::Close);
                });
            } else {
                ctx.request_repaint();
            }
        }
        if let Some(cmds) = commands {
            for id in cmds {
                if id == "open_menu" {
                    self.open_menu_once = true;
                } else if id == "open_theme_menu" {
                    self.open_theme_menu_once = true;
                } else if id == "demo_shortcuts_states" {
                    // 演示已修改、未绑定、录制态与冲突提示条（仅截图自测触发）
                    self.keymap.set(
                        Command::NewTab,
                        Some(crate::keymap::Shortcut::new(true, true, false, egui::Key::F5)),
                    );
                    self.keymap.set(Command::CloseTab, None);
                    self.shortcuts_ui.debug_set_capturing(Some(Command::New));
                    self.shortcuts_ui.debug_set_conflict(
                        Command::Open,
                        Command::Save,
                        crate::keymap::Shortcut::new(true, false, false, egui::Key::S),
                    );
                } else if id == "demo_settings_scroll_bottom" {
                    // 仅截图自测：将设置窗口内滑块与开关状态设为代表性演示并向下滚动以展示下半部分卡片
                    self.settings.max_content_width = 860.0;
                    self.settings.use_system_titlebar = !self.use_system_titlebar_active;
                    self.settings.sup_sub = true;
                    self.demo_settings_scroll_frames = 6;
                } else if id == "demo_welcome_recents" {
                    let now = Settings::now_unix_secs();
                    self.settings.recent_files = vec![
                        RecentFile {
                            path: PathBuf::from(r"C:\Notes\Tech-Notes\ThunderMD 渲染管线优化.md"),
                            pinned: true,
                            last_opened_unix: now.saturating_sub(720),
                        },
                        RecentFile {
                            path: PathBuf::from(r"C:\Notes\Reading\2026 年度阅读书单.md"),
                            pinned: false,
                            last_opened_unix: now.saturating_sub(90_000),
                        },
                        RecentFile {
                            path: PathBuf::from(r"C:\Docs\Product-Docs\API 接口规范 v2.md"),
                            pinned: false,
                            last_opened_unix: now.saturating_sub(3 * 86_400),
                        },
                        RecentFile {
                            path: PathBuf::from(r"C:\Work\个人周报-W48.md"),
                            pinned: false,
                            last_opened_unix: now.saturating_sub(6 * 86_400),
                        },
                    ];
                } else if let Some(cmd) = Command::from_id(&id) {
                    self.run_command(ctx, cmd);
                }
            }
        }
    }

    pub(super) fn bench_pre_frame(&mut self) -> Option<Instant> {
        let b = self.bench.as_mut()?;
        let now = Instant::now();
        b.frame += 1;
        if b.frame > 5 && b.frame <= 205 {
            if let Some(prev) = b.last_frame_start {
                b.wall_ms.push(now.duration_since(prev).as_secs_f64() * 1000.0);
            }
            b.last_frame_start = Some(now);
            if b.mode == BenchMode::Typing {
                let ch = if b.frame.is_multiple_of(2) { "a" } else { "字" };
                let doc = self.doc_mut();
                let pos = doc.text.len() / 2;
                let mut safe = pos;
                while safe > 0 && !doc.text.is_char_boundary(safe) {
                    safe -= 1;
                }
                doc.text.insert_str(safe, ch);
                doc.bump_version();
            }
            return Some(now);
        }
        None
    }

    pub(super) fn bench_post_frame(&mut self, ctx: &egui::Context, cpu_start: Option<Instant>) {
        let chars = self.doc().text.chars().count();
        let lines = self.doc().text.lines().count();
        let parse_ms = self.doc().parsed.last_parse_ms();
        let Some(b) = self.bench.as_mut() else { return };
        if let Some(start) = cpu_start {
            b.cpu_ms.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        if b.frame < 206 {
            ctx.request_repaint();
        } else if b.frame == 206 {
            let report = format_bench_report(b.mode.as_str(), chars, lines, parse_ms, &b.cpu_ms, &b.wall_ms);
            if let Some(p) = &b.out_path {
                let _ = std::fs::write(p, &report);
            }
            println!("{report}");
            self.allow_close = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

use crate::settings::Settings;

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn format_bench_report(mode: &str, chars: usize, lines: usize, parse_ms: f32, cpu: &[f64], wall: &[f64]) -> String {
    let mut cpu_s = cpu.to_vec();
    let mut wall_s = wall.to_vec();
    cpu_s.sort_by(f64::total_cmp);
    wall_s.sort_by(f64::total_cmp);
    let avg = |v: &[f64]| {
        if v.is_empty() {
            0.0
        } else {
            v.iter().sum::<f64>() / v.len() as f64
        }
    };
    format!(
        "THUNDERMD_BENCH={mode} chars={chars} lines={lines} samples={} parse_ms={parse_ms:.2}\ncpu_ms:  avg={:.2} p50={:.2} p95={:.2}\nwall_ms: avg={:.2} p50={:.2} p95={:.2}\n",
        cpu.len(),
        avg(cpu),
        percentile(&cpu_s, 0.50),
        percentile(&cpu_s, 0.95),
        avg(wall),
        percentile(&wall_s, 0.50),
        percentile(&wall_s, 0.95),
    )
}

pub(crate) fn build_10k_rich_bench_doc(img_url: Option<&str>) -> String {
    use std::fmt::Write as _;

    let img = img_url.unwrap_or("bytes://thundermd/local-demo.png");
    let mut s = String::with_capacity(420_000);
    for i in 1..=435usize {
        let _ = writeln!(s, "## 第 {i} 章：性能基准测试\n");
        let _ = writeln!(
            s,
            "这是一段用于测试 **1万行** Markdown 编辑器性能基准的样本，包含 *斜体*、`行内代码` 与 [示例链接](https://example.com) 等中英文混排内容。\n"
        );
        let _ = writeln!(
            s,
            "```rust\n\
             fn bench_sample_{i}(n: usize) -> usize {{\n\
                 let mut sum = 0usize;\n\
                 for k in 0..n {{\n\
                     sum += k * 2 + 1;\n\
                 }}\n\
                 sum\n\
             }}\n\
             ```\n"
        );
        let _ = writeln!(
            s,
            "| 指标 | 编辑态 | 分屏态 | 备注 |\n\
             |---|---|---|---|\n\
             | 高亮耗时 | 0.8 ms | 1.1 ms | 第 {i} 节 |\n\
             | 预览布局 | 1.2 ms | 1.5 ms | 缓存命中 |\n"
        );
        let _ = writeln!(
            s,
            "- 列表项一：Rust + egui 渲染管线校验\n\
             - [ ] 待办事项：检查第 {i} 节虚拟化高度复用\n\
             - [x] 已完成：解析结构与样式构建\n"
        );
        if i % 10 == 0 {
            let _ = writeln!(s, "![基准示例图]({img})\n");
        }
    }
    s
}

fn build_100k_bench_doc() -> String {
    let chunk = "## 性能测试章节\n\n这是一段用于测试 **10万字** Markdown 编辑器输入性能的样本，包含 `行内代码`、[示例链接](https://example.com) 与常规中英文混排段落。\n\n- 列表项一：Rust + egui 渲染管线\n- 列表项二：按版本号缓存语法高亮\n\n";
    let mut s = String::with_capacity(140_000);
    while s.chars().count() < 100_000 {
        s.push_str(chunk);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::{self, EditorConfig};
    use crate::markdown::ParseOptions;
    use crate::preview::PreviewOptions;
    use crate::theme::ThemeId;
    use eframe::egui::{FontId, Rect, pos2, vec2};
    use std::time::Duration;

    #[test]
    #[ignore]
    fn perf_bench_suite() {
        let root = std::env::temp_dir().join(format!("thundermd_perf_bench_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let doc_dir = root.join("doc");
        let assets_dir = doc_dir.join("assets");
        let big_dir = root.join("big_dir");
        let articles_ws = root.join("articles_ws");
        std::fs::create_dir_all(&assets_dir).unwrap();
        std::fs::create_dir_all(&big_dir).unwrap();
        std::fs::create_dir_all(&articles_ws).unwrap();

        let img = image::RgbaImage::from_raw(
            2,
            2,
            vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255],
        )
        .unwrap();
        img.save(assets_dir.join("sample.png")).unwrap();

        for i in 0..500 {
            std::fs::write(big_dir.join(format!("file_{i:04}.md")), "# Title\nbody\n").unwrap();
        }
        for i in 0..300 {
            std::fs::write(
                articles_ws.join(format!("art_{i:04}.md")),
                format!("# 文章 {i}\n\n这是第 {i} 篇用于侧边栏扫描基准测试的 Markdown 文章。\n"),
            )
            .unwrap();
        }

        let text = build_10k_rich_bench_doc(Some("assets/sample.png"));
        let lines = text.lines().count();
        assert!(lines >= 9500, "expected ~10k lines, got {lines}");

        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        crate::theme::apply(&ctx, ThemeId::ZenHorizon);
        let mut warm = ctx.run_ui(egui::RawInput::default(), |_| {});
        warm.textures_delta.clear();

        let th = crate::markdown::Theme::from_theme(ThemeId::ZenHorizon, 16.0, 1.6, 0.75);
        let opts = ParseOptions {
            sup_sub: false,
            front_matter: true,
            math: true,
        };

        let t0 = Instant::now();
        for _ in 0..5 {
            let _ = std::hint::black_box(crate::markdown::parse(&text, &th, &opts));
        }
        let parse_10k_ms = t0.elapsed().as_secs_f64() * 1000.0 / 5.0;

        // P1: Highlighter idle path (layout_galley with version + fingerprint + Arc<Galley> cache)
        let mut hl = crate::highlight::Highlighter::default();
        let font = FontId::new(15.0, egui::FontFamily::Name("editor".into()));
        let mut warm_p1 = ctx.run_ui(egui::RawInput::default(), |ui| {
            let _ = hl.layout_galley(ui, 1, &text, ThemeId::ZenHorizon, &font, 720.0, None, false);
        });
        warm_p1.textures_delta.clear();
        let t1 = Instant::now();
        let mut p1_out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for _ in 0..100 {
                let _ = std::hint::black_box(hl.layout_galley(
                    ui,
                    1,
                    &text,
                    ThemeId::ZenHorizon,
                    &font,
                    720.0,
                    None,
                    false,
                ));
            }
        });
        p1_out.textures_delta.clear();
        let p1_highlight_idle_ms = t1.elapsed().as_secs_f64() * 1000.0 / 100.0;

        // P2: Editor with open Find bar (idle)
        let mut doc = Document::from_file(doc_dir.join("bench_10k.md"), text.clone());
        doc.find.open = true;
        doc.find.query = "性能基准".into();
        doc.find.ensure_updated(&ctx, &doc.text, doc.version, true);
        let ed_cfg = EditorConfig {
            font_size: 15.0,
            max_content_width: 0.0,
            auto_pair: true,
            auto_pair_in_code: true,
            paste_html_as_md: false,
            show_line_numbers: true,
            base_dir: Some(doc_dir.clone()),
        };
        let mut run_ed = || {
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(720.0, 800.0))),
                focused: true,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let _ = editor::show(ui, &mut doc, &ed_cfg);
                });
            });
            out.textures_delta.clear();
        };
        for _ in 0..3 {
            run_ed();
        }
        let t2 = Instant::now();
        for _ in 0..30 {
            run_ed();
        }
        let p2_editor_find_idle_ms = t2.elapsed().as_secs_f64() * 1000.0 / 30.0;

        // P3: Preview reparse height cache behavior (edit paragraph 1 and alternate doc_key)
        let mut text_b = text.clone();
        if let Some(pos) = text_b.find("1万行") {
            text_b.insert(pos, '!');
        }
        let doc_a = crate::markdown::parse(&text, &th, &opts);
        let doc_b = crate::markdown::parse(&text_b, &th, &opts);
        let mut preview = crate::preview::PreviewState::default();
        let preview_opts = PreviewOptions {
            base_dir: Some(&doc_dir),
            code_line_numbers: true,
            max_content_width: 0.0,
            allow_local_open: true,
            pending_images: None,
            highlight_block: None,
        };
        let mut run_prev = |d: &crate::markdown::Doc, key: u64| {
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(720.0, 800.0))),
                focused: true,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let _ = preview.ui(ui, 99, d, &th, key, preview_opts);
                });
            });
            out.textures_delta.clear();
        };
        run_prev(&doc_a, 1);
        run_prev(&doc_a, 1);
        let t3 = Instant::now();
        for i in 0..20u64 {
            let d = if i.is_multiple_of(2) { &doc_b } else { &doc_a };
            run_prev(d, 2 + i);
        }
        let p3_preview_reparse_ms = t3.elapsed().as_secs_f64() * 1000.0 / 20.0;

        // P4: FilesState 500-file directory render loop
        let mut files = crate::sidebar::files::FilesState::default();
        files.set_root(Some(&big_dir));
        let mut run_files = || {
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(260.0, 800.0))),
                focused: true,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let _ = files.ui(ui, &ctx, None);
                });
            });
            out.textures_delta.clear();
        };
        for _ in 0..20 {
            run_files();
            std::thread::sleep(Duration::from_millis(5));
        }
        let t4 = Instant::now();
        for _ in 0..200 {
            run_files();
        }
        let p4_files_frame_ms = t4.elapsed().as_secs_f64() * 1000.0 / 200.0;

        // P5: ArticlesState incremental scan (300 files cached)
        let mut articles = crate::sidebar::articles::ArticlesState::default();
        articles.set_root(&ctx, Some(&articles_ws));
        while articles.is_scanning() {
            articles.poll(&ctx);
            std::thread::sleep(Duration::from_millis(2));
        }
        let t5 = Instant::now();
        for _ in 0..10 {
            articles.trigger_scan(&ctx);
            while articles.is_scanning() {
                articles.poll(&ctx);
                std::thread::yield_now();
            }
        }
        let p5_articles_scan_ms = t5.elapsed().as_secs_f64() * 1000.0 / 10.0;

        println!(
            "PERF_BENCH_SUITE lines={lines} chars={}\n\
             parse_10k_ms={parse_10k_ms:.3}\n\
             p1_highlight_idle_ms={p1_highlight_idle_ms:.3}\n\
             p2_editor_find_idle_ms={p2_editor_find_idle_ms:.3}\n\
             p3_preview_reparse_ms={p3_preview_reparse_ms:.3}\n\
             p4_files_frame_ms={p4_files_frame_ms:.3}\n\
             p5_articles_scan_ms={p5_articles_scan_ms:.3}",
            text.chars().count()
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
