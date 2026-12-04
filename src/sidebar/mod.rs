//! 侧边栏容器与文件监听协调（文件树 / 文章列表 / 大纲 / 搜索）。

pub mod articles;
pub mod files;
pub mod outline;
pub mod search;

use crate::markdown::{Heading, bold_family};
use crate::settings::SidebarTab;
use crate::theme::{self, SIDEBAR_DEFAULT_W, SIDEBAR_HEADER_H};
use crate::winutil;
use articles::{ArticlesAction, ArticlesState};
use eframe::egui::{self, Align2, Color32, CursorIcon, FontId, Frame, Margin, Rect, Sense, Stroke, pos2, vec2};
use files::{FilesAction, FilesState};
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use outline::OutlineState;
use search::{DirtyDocSnapshot, SearchAction, SearchState};
use std::collections::HashSet;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const WATCH_DEBOUNCE: Duration = Duration::from_millis(400);
const ROOT_SWITCH_DELAY: Duration = Duration::from_secs(1);

pub enum SidebarAction {
    OpenFile(PathBuf),
    OpenFolder,
    Renamed { old: PathBuf, new: PathBuf },
    Deleted(PathBuf),
    JumpToOutline { anchor: String, byte_offset: usize },
    OpenSearchMatch { path: PathBuf, byte_range: Range<usize> },
}

#[derive(Default)]
pub struct SidebarState {
    pub files: FilesState,
    pub articles: ArticlesState,
    pub outline: OutlineState,
    pub search: SearchState,
    watch_root: Option<PathBuf>,
    watcher: Option<RecommendedWatcher>,
    watch_rx: Option<mpsc::Receiver<Vec<PathBuf>>>,
    prev_focused: bool,
    watcher_warned: bool,
    pending_watcher_warning: bool,
    pending_fs_paths: Vec<PathBuf>,
    pending_fs_set: HashSet<PathBuf>,
    pending_fs_last_event: Option<Instant>,
    pending_articles_dirty: bool,
    last_raw_root: Option<PathBuf>,
    last_clean_root: Option<PathBuf>,
    pending_root_switch: Option<(Option<PathBuf>, Instant)>,
}

pub(crate) fn path_affects_articles(
    watch_root: Option<&Path>,
    path: &Path,
    has_cached_under: impl Fn(&Path) -> bool,
) -> bool {
    let rel_buf = watch_root.and_then(|r| files::strip_path_prefix_ci(path, r));
    let rel = rel_buf.as_deref().unwrap_or(path);
    for comp in rel.components() {
        if let Component::Normal(seg) = comp {
            let s = seg.to_string_lossy();
            if s.starts_with('.') || matches!(s.as_ref(), "node_modules" | "target") {
                return false;
            }
        }
    }
    if files::is_markdown_file(path) || path.is_dir() {
        return true;
    }
    if !path.exists() {
        return has_cached_under(path) || path.extension().is_none();
    }
    false
}

impl SidebarState {
    pub fn watch_root(&self) -> Option<&Path> {
        self.watch_root.as_deref()
    }

    pub fn take_watcher_warning(&mut self) -> bool {
        std::mem::take(&mut self.pending_watcher_warning)
    }

    #[allow(dead_code)]
    pub fn sync_root(&mut self, ctx: &egui::Context, root: Option<&Path>) {
        self.sync_root_with_policy(ctx, root, true);
    }

    pub fn sync_root_with_policy(&mut self, ctx: &egui::Context, root: Option<&Path>, immediate: bool) {
        let clean = if self.last_raw_root.as_deref() == root {
            self.last_clean_root.clone()
        } else {
            let c = root.map(winutil::clean_path);
            self.last_raw_root = root.map(Path::to_path_buf);
            self.last_clean_root = c.clone();
            c
        };

        let opt_paths_eq = |a: &Option<PathBuf>, b: &Option<PathBuf>| -> bool {
            match (a, b) {
                (Some(pa), Some(pb)) => files::paths_eq(pa, pb),
                (None, None) => true,
                _ => false,
            }
        };

        if opt_paths_eq(&self.watch_root, &clean) {
            self.pending_root_switch = None;
            return;
        }

        if immediate || self.watch_root.is_none() {
            self.pending_root_switch = None;
            self.apply_root_now(ctx, clean);
            return;
        }

        let now = Instant::now();
        match &self.pending_root_switch {
            Some((target, since)) if opt_paths_eq(target, &clean) => {
                let elapsed = now.saturating_duration_since(*since);
                if elapsed >= ROOT_SWITCH_DELAY {
                    self.pending_root_switch = None;
                    self.apply_root_now(ctx, clean);
                } else {
                    ctx.request_repaint_after(ROOT_SWITCH_DELAY - elapsed);
                }
            }
            _ => {
                self.pending_root_switch = Some((clean, now));
                ctx.request_repaint_after(ROOT_SWITCH_DELAY);
            }
        }
    }

    fn apply_root_now(&mut self, ctx: &egui::Context, clean: Option<PathBuf>) {
        self.watch_root = clean.clone();
        self.watcher = None;
        self.watch_rx = None;
        self.pending_fs_paths.clear();
        self.pending_fs_set.clear();
        self.pending_fs_last_event = None;
        self.pending_articles_dirty = false;

        if let Some(dir) = &clean {
            let (tx, rx) = mpsc::channel();
            let ctx2 = ctx.clone();
            let watcher_res = notify::recommended_watcher(move |res: notify::Result<Event>| {
                if let Ok(ev) = res
                    && !ev.paths.is_empty()
                {
                    let _ = tx.send(ev.paths);
                    ctx2.request_repaint();
                }
            })
            .and_then(|mut w| {
                w.watch(dir, RecursiveMode::Recursive)?;
                Ok(w)
            });
            match watcher_res {
                Ok(w) => {
                    self.watcher = Some(w);
                    self.watch_rx = Some(rx);
                }
                Err(_) => {
                    if !self.watcher_warned {
                        self.watcher_warned = true;
                        self.pending_watcher_warning = true;
                    }
                }
            }
        }
        self.files.set_root(clean.as_deref());
        self.articles.set_root(ctx, clean.as_deref());
        self.search.set_root(clean.as_deref());
    }

    pub fn poll_watchers(&mut self, ctx: &egui::Context) -> Vec<PathBuf> {
        let now = Instant::now();
        if let Some(rx) = &self.watch_rx {
            let mut got_batch = false;
            while let Ok(paths) = rx.try_recv() {
                got_batch = true;
                for p in paths {
                    let clean = winutil::clean_path(&p);
                    if !self.pending_articles_dirty
                        && path_affects_articles(self.watch_root.as_deref(), &clean, |pfx| {
                            self.articles.has_article_under(pfx)
                        })
                    {
                        self.pending_articles_dirty = true;
                    }
                    if self.pending_fs_set.insert(clean.clone()) {
                        self.pending_fs_paths.push(clean);
                    }
                }
            }
            if got_batch {
                self.pending_fs_last_event = Some(now);
            }
        }

        let mut changed_paths = Vec::new();
        if let Some(last) = self.pending_fs_last_event {
            let elapsed = now.saturating_duration_since(last);
            if elapsed < WATCH_DEBOUNCE {
                ctx.request_repaint_after(WATCH_DEBOUNCE - elapsed);
            } else {
                self.pending_fs_last_event = None;
                self.pending_fs_set.clear();
                changed_paths = std::mem::take(&mut self.pending_fs_paths);
                for p in &changed_paths {
                    self.files.mark_dirty(p);
                }
                if std::mem::take(&mut self.pending_articles_dirty) {
                    self.articles.trigger_scan(ctx);
                }
            }
        }

        let focused = ctx.input(|i| i.focused);
        if focused && !self.prev_focused && self.watch_root.is_some() {
            self.files.refresh_expanded();
            self.articles.trigger_scan(ctx);
        }
        self.prev_focused = focused;
        changed_paths
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        tab: &mut SidebarTab,
        active_path: Option<&Path>,
        doc_uid: u64,
        headings: &[Heading],
        top_byte: usize,
        dirty_docs: impl FnOnce() -> Vec<DirtyDocSnapshot>,
    ) -> (Option<SidebarAction>, f32) {
        let mut action: Option<SidebarAction> = None;
        let spec = theme::current(ctx);
        let sc = &spec.sidebar;

        let (min_w, max_w) = crate::window_frame::effective_sidebar_bounds(ui.available_width());
        let panel_resp = egui::Panel::left("sidebar")
            .resizable(true)
            .default_size(SIDEBAR_DEFAULT_W.clamp(min_w, max_w))
            .size_range(min_w..=max_w)
            .show_separator_line(false)
            .frame(Frame::new().fill(sc.bg).inner_margin(Margin::ZERO))
            .show(ui, |ui| {
                *ui.visuals_mut() = theme::sidebar_visuals(ctx).clone();

                // 顶部紧凑分段条：文件 | 文章 | 大纲 | 搜索 + 右对齐 📂
                let (hdr_rect, _) =
                    ui.allocate_exact_size(vec2(ui.available_width(), SIDEBAR_HEADER_H), Sense::hover());
                let compact_sb = hdr_rect.width() < 205.0;
                let folder_rect = Rect::from_min_size(
                    pos2(
                        hdr_rect.right() - if compact_sb { 28.0 } else { 32.0 },
                        hdr_rect.top() + 5.0,
                    ),
                    vec2(24.0, 24.0),
                );
                let folder_resp = ui.interact(folder_rect, ui.make_persistent_id("sb_open_folder"), Sense::click());
                if folder_resp.hovered() {
                    ui.painter().rect_filled(folder_rect, 5.0, sc.hover_bg);
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                }
                ui.painter().text(
                    folder_rect.center(),
                    Align2::CENTER_CENTER,
                    "📂",
                    FontId::proportional(13.5),
                    if folder_resp.hovered() {
                        sc.strong_fg
                    } else {
                        sc.muted_fg
                    },
                );
                if folder_resp.on_hover_text("打开文件夹…").clicked() {
                    action = Some(SidebarAction::OpenFolder);
                }

                let tabs = [
                    (SidebarTab::Files, "文件"),
                    (SidebarTab::Articles, "文章"),
                    (SidebarTab::Outline, "大纲"),
                    (SidebarTab::Search, "搜索"),
                ];
                let font_sz = if hdr_rect.width() < 175.0 {
                    11.5
                } else if compact_sb {
                    12.0
                } else {
                    13.0
                };
                let left_margin = if compact_sb { 5.0 } else { 8.0 };
                let avail_tabs_w = (folder_rect.left() - hdr_rect.left() - left_margin - 4.0).max(0.0);
                let mut text_ws = [0.0f32; 4];
                let mut sum_text_w = 0.0f32;
                for (idx, (t_val, t_label)) in tabs.iter().enumerate() {
                    let is_cur = *tab == *t_val;
                    let font = if is_cur {
                        FontId::new(font_sz, bold_family())
                    } else {
                        FontId::proportional(font_sz)
                    };
                    let w = ui
                        .fonts_mut(|f| f.layout_no_wrap((*t_label).into(), font, sc.fg))
                        .size()
                        .x;
                    text_ws[idx] = w;
                    sum_text_w += w;
                }
                let rem = (avail_tabs_w - sum_text_w).max(0.0);
                let tab_gap = (rem * 0.18 / 3.0).clamp(1.0, 4.0);
                let tab_pad = ((rem - tab_gap * 3.0) / 4.0).clamp(2.0, 12.0);
                let tabs_clip = Rect::from_min_max(hdr_rect.min, pos2(folder_rect.left() - 2.0, hdr_rect.max.y));

                let mut x = hdr_rect.left() + left_margin;
                for (idx, (t_val, t_label)) in tabs.into_iter().enumerate() {
                    let is_cur = *tab == t_val;
                    let font = if is_cur {
                        FontId::new(font_sz, bold_family())
                    } else {
                        FontId::proportional(font_sz)
                    };
                    let w = text_ws[idx] + tab_pad;
                    let r = Rect::from_min_size(pos2(x, hdr_rect.top() + 3.0), vec2(w, SIDEBAR_HEADER_H - 4.0));
                    let resp = ui.interact(
                        r.intersect(tabs_clip),
                        ui.make_persistent_id(("sb_tab", t_label)),
                        Sense::click(),
                    );
                    let painter = ui.painter().with_clip_rect(tabs_clip);
                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                        if !is_cur {
                            painter.rect_filled(r.shrink(2.0), 4.0, sc.hover_bg);
                        }
                    }
                    painter.text(
                        r.center(),
                        Align2::CENTER_CENTER,
                        t_label,
                        font,
                        if is_cur { sc.strong_fg } else { sc.muted_fg },
                    );
                    if is_cur {
                        painter.hline(
                            (r.left() + 3.0)..=(r.right() - 3.0),
                            hdr_rect.bottom() - 1.0,
                            Stroke::new(2.0, sc.tab_underline),
                        );
                    }
                    if resp.clicked() {
                        *tab = t_val;
                        if t_val == SidebarTab::Search {
                            self.search.focus_query = true;
                        }
                    }
                    x += w + tab_gap;
                }

                ui.painter()
                    .hline(hdr_rect.x_range(), hdr_rect.bottom() - 0.5, Stroke::new(1.0, sc.border));

                Frame::new()
                    .inner_margin(Margin {
                        left: 10,
                        right: 10,
                        top: 8,
                        bottom: 8,
                    })
                    .show(ui, |ui| match tab {
                        SidebarTab::Files => {
                            if let Some(act) = self.files.ui(ui, ctx, active_path) {
                                action = Some(match act {
                                    FilesAction::OpenFile(p) => SidebarAction::OpenFile(p),
                                    FilesAction::OpenFolder => SidebarAction::OpenFolder,
                                    FilesAction::Renamed { old, new } => SidebarAction::Renamed { old, new },
                                    FilesAction::Deleted(p) => SidebarAction::Deleted(p),
                                });
                            }
                        }
                        SidebarTab::Articles => {
                            if let Some(act) = self.articles.ui(ui, ctx, active_path) {
                                action = Some(match act {
                                    ArticlesAction::OpenFile(p) => SidebarAction::OpenFile(p),
                                    ArticlesAction::OpenFolder => SidebarAction::OpenFolder,
                                });
                            }
                        }
                        SidebarTab::Outline => {
                            if let Some(jump) = self.outline.ui(ui, doc_uid, headings, top_byte) {
                                action = Some(SidebarAction::JumpToOutline {
                                    anchor: jump.anchor,
                                    byte_offset: jump.byte_offset,
                                });
                            }
                        }
                        SidebarTab::Search => {
                            if let Some(act) = self.search.ui(ui, ctx, dirty_docs) {
                                action = Some(match act {
                                    SearchAction::OpenMatch { path, byte_range } => {
                                        SidebarAction::OpenSearchMatch { path, byte_range }
                                    }
                                    SearchAction::OpenFolder => SidebarAction::OpenFolder,
                                });
                            }
                        }
                    });
            });

        let panel_rect = panel_resp.response.rect;
        if sc.outer_border != Color32::TRANSPARENT {
            ui.painter().vline(
                panel_rect.right() - 0.5,
                panel_rect.y_range(),
                Stroke::new(1.0, sc.outer_border),
            );
        }
        if let theme::DividerStyle::GlassInset { top_highlight, .. } = spec.divider {
            ui.painter().hline(
                panel_rect.x_range(),
                panel_rect.top() + 0.6,
                Stroke::new(1.0, top_highlight),
            );
        }

        (action, panel_rect.width())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_root_warns_only_once_when_watcher_fails() {
        let mut sb = SidebarState::default();
        let ctx = egui::Context::default();
        let missing1 = std::env::temp_dir().join(format!("thundermd_no_such_dir_1_{}", std::process::id()));
        let missing2 = std::env::temp_dir().join(format!("thundermd_no_such_dir_2_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&missing1);
        let _ = std::fs::remove_dir_all(&missing2);

        sb.sync_root(&ctx, Some(&missing1));
        assert!(sb.take_watcher_warning(), "首次 watch 失败应触发一次提示");
        assert!(!sb.take_watcher_warning(), "take 后不应重复提示");

        sb.sync_root(&ctx, Some(&missing2));
        assert!(!sb.take_watcher_warning(), "后续失败不应再提示");
    }

    #[test]
    fn path_affects_articles_ignores_images_and_hidden_dirs_but_keeps_markdown() {
        let root = std::env::temp_dir().join(format!("thundermd_mod_filter_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let assets = root.join("assets");
        let hidden = root.join(".git");
        let sub = root.join("notes");
        std::fs::create_dir_all(&assets).unwrap();
        std::fs::create_dir_all(&hidden).unwrap();
        std::fs::create_dir_all(&sub).unwrap();

        let png = assets.join("shot.png");
        let md = sub.join("post.md");
        let git_idx = hidden.join("index");
        std::fs::write(&png, b"png").unwrap();
        std::fs::write(&md, b"# post").unwrap();
        std::fs::write(&git_idx, b"idx").unwrap();

        assert!(!path_affects_articles(Some(&root), &png, |_| false));
        assert!(!path_affects_articles(Some(&root), &git_idx, |_| false));
        assert!(path_affects_articles(Some(&root), &md, |_| false));
        assert!(path_affects_articles(Some(&root), &sub, |_| false));

        // 即使根目录本身在临时目录里，删除的已知文章目录仍应触发文章扫描
        let removed_dir = root.join("deleted_sub");
        assert!(path_affects_articles(Some(&root), &removed_dir, |_| false));
        let removed_png = assets.join("gone.png");
        assert!(!path_affects_articles(Some(&root), &removed_png, |_| false));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn poll_watchers_debounces_events_for_400ms() {
        let root = std::env::temp_dir().join(format!("thundermd_watch_debounce_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let ctx = egui::Context::default();
        let (tx, rx) = mpsc::channel();
        let mut sb = SidebarState::default();
        sb.sync_root(&ctx, Some(&root));
        sb.watch_rx = Some(rx);

        let png = root.join("a.png");
        tx.send(vec![png.clone(), png.clone()]).unwrap();
        let immediate = sb.poll_watchers(&ctx);
        assert!(immediate.is_empty(), "400ms 防抖窗口内不应立即触发刷新");
        assert_eq!(sb.pending_fs_paths.len(), 1);
        assert!(!sb.pending_articles_dirty);

        // 手动回拨时间戳模拟安静超过 400ms
        sb.pending_fs_last_event = Some(Instant::now() - Duration::from_millis(450));
        let flushed = sb.poll_watchers(&ctx);
        assert_eq!(flushed.len(), 1);
        assert!(!sb.pending_articles_dirty);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn non_immediate_root_switch_delays_1s_and_cancels_when_returning() {
        let root = std::env::temp_dir().join(format!("thundermd_root_delay_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir_a = root.join("a");
        let dir_b = root.join("b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();

        let ctx = egui::Context::default();
        let mut sb = SidebarState::default();

        // 首次从 None 切换到 dir_a：立即生效
        sb.sync_root_with_policy(&ctx, Some(&dir_a), false);
        assert_eq!(sb.watch_root, Some(winutil::clean_path(&dir_a)));

        // 短暂切到 dir_b 后在 1 秒内切回 dir_a：不应切换 watch_root，也不重建 watcher
        sb.sync_root_with_policy(&ctx, Some(&dir_b), false);
        assert_eq!(sb.watch_root, Some(winutil::clean_path(&dir_a)));
        assert!(sb.pending_root_switch.is_some());

        sb.sync_root_with_policy(&ctx, Some(&dir_a), false);
        assert_eq!(sb.watch_root, Some(winutil::clean_path(&dir_a)));
        assert!(sb.pending_root_switch.is_none());

        // 再次切到 dir_b 并等待超过 1 秒：应真正切换
        sb.sync_root_with_policy(&ctx, Some(&dir_b), false);
        if let Some((_, since)) = &mut sb.pending_root_switch {
            *since -= Duration::from_secs(2);
        }
        sb.sync_root_with_policy(&ctx, Some(&dir_b), false);
        assert_eq!(sb.watch_root, Some(winutil::clean_path(&dir_b)));
        assert!(sb.pending_root_switch.is_none());

        let _ = std::fs::remove_dir_all(&root);
    }
}
