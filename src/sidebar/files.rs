//! 侧边栏文件树：懒加载目录、自然排序、新建/内联重命名/移入回收站。

use crate::theme;
use crate::winutil;
use eframe::egui::{self, CursorIcon, Key, Rect, Sense, pos2, vec2};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};

#[derive(Clone, Debug)]
pub struct FsEntry {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
}

#[derive(Default)]
struct DirState {
    children: Option<Arc<[FsEntry]>>,
    expanded: bool,
    dirty: bool,
    loading: bool,
}

struct DirLoadReq {
    generation: u64,
    dir: PathBuf,
    ctx: egui::Context,
}

struct DirLoadRes {
    generation: u64,
    dir: PathBuf,
    entries: Arc<[FsEntry]>,
}

#[derive(Default)]
pub struct FilesState {
    pub root: Option<PathBuf>,
    dirs: HashMap<PathBuf, DirState>,
    req_tx: Option<mpsc::Sender<DirLoadReq>>,
    res_rx: Option<mpsc::Receiver<DirLoadRes>>,
    root_gen: u64,
    renaming: Option<(PathBuf, String, bool)>,
    creating: Option<(PathBuf, bool, String, bool)>,
    confirm_delete: Option<(PathBuf, bool)>,
    pub error: Option<String>,
}

pub enum FilesAction {
    OpenFile(PathBuf),
    OpenFolder,
    Renamed { old: PathBuf, new: PathBuf },
    Deleted(PathBuf),
}

/// 自然排序（大小写不敏感，连续数字按数值大小比较，如 `2.md < 10.md`、`第2章 < 第10章`）。
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ia = a.char_indices().peekable();
    let mut ib = b.char_indices().peekable();

    while let (Some(&(pa, ca)), Some(&(pb, cb))) = (ia.peek(), ib.peek()) {
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let mut ea = pa;
            while let Some(&(idx, ch)) = ia.peek()
                && ch.is_ascii_digit()
            {
                ea = idx + ch.len_utf8();
                ia.next();
            }
            let mut eb = pb;
            while let Some(&(idx, ch)) = ib.peek()
                && ch.is_ascii_digit()
            {
                eb = idx + ch.len_utf8();
                ib.next();
            }
            let sa = &a[pa..ea];
            let sb = &b[pb..eb];
            let ta = sa.trim_start_matches('0');
            let tb = sb.trim_start_matches('0');
            match ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb)) {
                Ordering::Equal => match sb.len().cmp(&sa.len()) {
                    Ordering::Equal => continue,
                    ord => return ord,
                },
                ord => return ord,
            }
        } else {
            ia.next();
            ib.next();
            let la = ca.to_lowercase();
            let lb = cb.to_lowercase();
            match la.cmp(lb) {
                Ordering::Equal => {
                    if ca != cb {
                        return ca.cmp(&cb);
                    }
                }
                ord => return ord,
            }
        }
    }

    ia.peek().is_some().cmp(&ib.peek().is_some())
}

fn read_dir_entries(dir: &Path) -> Vec<FsEntry> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<FsEntry> = rd
        .flatten()
        .map(|e| {
            let path = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
            FsEntry { path, name, is_dir }
        })
        .collect();
    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| natural_cmp(&a.name, &b.name)));
    entries
}

impl FilesState {
    pub fn cached_markdown_paths(&self, root: &Path) -> Vec<PathBuf> {
        let Some(cur_root) = self.root.as_deref() else {
            return Vec::new();
        };
        if !paths_eq(cur_root, root) {
            return Vec::new();
        }
        let mut out = Vec::new();
        for st in self.dirs.values() {
            if let Some(children) = &st.children {
                for entry in children.iter() {
                    if !entry.is_dir && is_markdown_file(&entry.path) {
                        out.push(winutil::clean_path(&entry.path));
                    }
                }
            }
        }
        out
    }

    pub fn set_root(&mut self, root: Option<&Path>) {
        let clean = root.map(winutil::clean_path);
        if self.root == clean {
            return;
        }
        self.root_gen = self.root_gen.wrapping_add(1);
        self.root = clean.clone();
        self.dirs.clear();
        self.renaming = None;
        self.creating = None;
        self.confirm_delete = None;
        if let Some(r) = clean {
            self.dirs.insert(
                r,
                DirState {
                    children: None,
                    expanded: true,
                    dirty: true,
                    loading: false,
                },
            );
        }
    }

    pub fn mark_dirty(&mut self, path: &Path) {
        let clean = winutil::clean_path(path);
        if let Some(st) = self.dirs.get_mut(&clean) {
            st.dirty = true;
        }
        if let Some(parent) = clean.parent()
            && let Some(st) = self.dirs.get_mut(parent)
        {
            st.dirty = true;
        }
    }

    pub fn refresh_expanded(&mut self) {
        for st in self.dirs.values_mut() {
            if st.expanded {
                st.dirty = true;
            }
        }
    }

    fn ensure_worker(&mut self) {
        if self.req_tx.is_some() {
            return;
        }
        let (req_tx, req_rx) = mpsc::channel::<DirLoadReq>();
        let (res_tx, res_rx) = mpsc::channel::<DirLoadRes>();
        std::thread::spawn(move || {
            while let Ok(req) = req_rx.recv() {
                let entries = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    Arc::<[FsEntry]>::from(read_dir_entries(&req.dir))
                }))
                .unwrap_or_else(|_| Arc::from([]));
                let _ = res_tx.send(DirLoadRes {
                    generation: req.generation,
                    dir: req.dir,
                    entries,
                });
                req.ctx.request_repaint();
            }
        });
        self.req_tx = Some(req_tx);
        self.res_rx = Some(res_rx);
    }

    fn request_load(&mut self, ctx: &egui::Context, dir: &Path) {
        self.ensure_worker();
        let st = self.dirs.entry(dir.to_path_buf()).or_default();
        st.dirty = false;
        st.loading = true;
        let req = DirLoadReq {
            generation: self.root_gen,
            dir: dir.to_path_buf(),
            ctx: ctx.clone(),
        };
        if let Some(tx) = &self.req_tx
            && tx.send(req).is_err()
        {
            self.req_tx = None;
            self.res_rx = None;
            if let Some(st) = self.dirs.get_mut(dir) {
                st.loading = false;
                st.dirty = true;
            }
        }
    }

    pub fn poll(&mut self) {
        let mut disconnected = false;
        if let Some(rx) = &self.res_rx {
            loop {
                match rx.try_recv() {
                    Ok(res) => {
                        if res.generation == self.root_gen
                            && let Some(st) = self.dirs.get_mut(&res.dir)
                        {
                            st.children = Some(res.entries);
                            st.loading = false;
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if disconnected {
            self.req_tx = None;
            self.res_rx = None;
            for st in self.dirs.values_mut() {
                st.loading = false;
            }
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, active_path: Option<&Path>) -> Option<FilesAction> {
        self.poll();
        let mut action: Option<FilesAction> = None;

        let Some(root) = self.root.clone() else {
            ui.vertical_centered(|ui| {
                ui.add_space(24.0);
                ui.weak("尚未打开文件夹");
                ui.add_space(8.0);
                if ui.button("打开文件夹…").clicked() {
                    action = Some(FilesAction::OpenFolder);
                }
            });
            return action;
        };

        ui.horizontal(|ui| {
            let root_name = root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| root.display().to_string());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("↻").on_hover_text("刷新").clicked() {
                    self.refresh_expanded();
                }
                if ui.small_button("📁+").on_hover_text("新建文件夹").clicked() {
                    self.creating = Some((root.clone(), true, "新建文件夹".into(), true));
                }
                if ui.small_button("📄+").on_hover_text("新建笔记").clicked() {
                    self.creating = Some((root.clone(), false, "新建笔记.md".into(), true));
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.set_min_width(0.0);
                    ui.add(egui::Label::new(egui::RichText::new(root_name).strong()).truncate())
                        .on_hover_text(root.display().to_string());
                });
            });
        });
        ui.separator();

        egui::ScrollArea::vertical()
            .id_salt("sidebar_files_scroll")
            .auto_shrink(false)
            .show(ui, |ui| {
                self.render_dir(ui, &root, 0, active_path, &mut action);
            });

        self.delete_confirm_dialog(ctx, &mut action);
        self.error_dialog(ctx);
        action
    }

    fn render_dir(
        &mut self,
        ui: &mut egui::Ui,
        dir: &Path,
        depth: usize,
        active_path: Option<&Path>,
        action: &mut Option<FilesAction>,
    ) {
        let need_load = {
            let st = self.dirs.entry(dir.to_path_buf()).or_default();
            (st.dirty || st.children.is_none()) && !st.loading
        };
        if need_load {
            self.request_load(ui.ctx(), dir);
        }
        let entries = self.dirs.get(dir).and_then(|s| s.children.as_ref().map(Arc::clone));

        // 若正在此目录下新建文件/文件夹，在顶部渲染行内输入框
        let creating_here = self.creating.as_ref().is_some_and(|(p, _, _, _)| p == dir);
        if creating_here {
            self.render_creating_row(ui, depth);
        }

        let Some(entries) = entries else {
            ui.horizontal(|ui| {
                ui.add_space(depth as f32 * 14.0 + 14.0);
                ui.weak("加载中…");
            });
            return;
        };

        for entry in entries.iter() {
            if entry.is_dir {
                let expanded = self.dirs.get(&entry.path).is_some_and(|s| s.expanded);
                let is_renaming = self.renaming.as_ref().is_some_and(|(p, _, _)| p == &entry.path);
                if is_renaming {
                    self.render_rename_row(ui, depth, action);
                } else {
                    let mut toggle = false;
                    let resp = ui
                        .horizontal(|ui| {
                            ui.add_space(depth as f32 * 14.0);
                            let arrow = if expanded { "▾" } else { "▸" };
                            let r = ui.add(
                                egui::Label::new(format!("{arrow} 📁 {}", entry.name))
                                    .sense(Sense::click())
                                    .selectable(false),
                            );
                            if r.hovered() {
                                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                            }
                            if r.clicked() {
                                toggle = true;
                            }
                            r
                        })
                        .inner;

                    resp.context_menu(|ui| {
                        if ui.button("新建笔记").clicked() {
                            self.dirs.entry(entry.path.clone()).or_default().expanded = true;
                            self.creating = Some((entry.path.clone(), false, "新建笔记.md".into(), true));
                            ui.close();
                        }
                        if ui.button("新建文件夹").clicked() {
                            self.dirs.entry(entry.path.clone()).or_default().expanded = true;
                            self.creating = Some((entry.path.clone(), true, "新建文件夹".into(), true));
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("重命名").clicked() {
                            self.renaming = Some((entry.path.clone(), entry.name.clone(), true));
                            ui.close();
                        }
                        if ui.button("移入回收站").clicked() {
                            self.confirm_delete = Some((entry.path.clone(), true));
                            ui.close();
                        }
                        if ui.button("在资源管理器中显示").clicked() {
                            winutil::reveal_in_explorer(&entry.path);
                            ui.close();
                        }
                    });

                    if toggle {
                        let st = self.dirs.entry(entry.path.clone()).or_default();
                        st.expanded = !st.expanded;
                        if st.expanded {
                            st.dirty = true;
                        }
                    }
                }
                if self.dirs.get(&entry.path).is_some_and(|s| s.expanded) {
                    self.render_dir(ui, &entry.path, depth + 1, active_path, action);
                }
            } else {
                let is_renaming = self.renaming.as_ref().is_some_and(|(p, _, _)| p == &entry.path);
                if is_renaming {
                    self.render_rename_row(ui, depth, action);
                } else {
                    let is_active = active_path.is_some_and(|ap| paths_eq(ap, &entry.path));
                    let sc = &theme::current(ui.ctx()).sidebar;
                    let row_resp = ui.horizontal(|ui| {
                        ui.add_space(depth as f32 * 14.0 + 14.0);
                        let icon = if is_markdown_file(&entry.path) { "📝" } else { "📄" };
                        let r = ui.selectable_label(is_active, format!("{icon} {}", entry.name));
                        if r.clicked() {
                            *action = Some(FilesAction::OpenFile(entry.path.clone()));
                        }
                        r
                    });
                    if is_active {
                        let row_r = row_resp.response.rect;
                        let bar_x = ui.max_rect().left() - 10.0;
                        ui.painter().rect_filled(
                            Rect::from_min_size(
                                pos2(bar_x, row_r.top() + 2.0),
                                vec2(2.0, (row_r.height() - 4.0).max(8.0)),
                            ),
                            1.0,
                            sc.active_bar,
                        );
                    }
                    let resp = row_resp.inner;

                    resp.context_menu(|ui| {
                        if ui.button("打开").clicked() {
                            *action = Some(FilesAction::OpenFile(entry.path.clone()));
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("重命名").clicked() {
                            self.renaming = Some((entry.path.clone(), entry.name.clone(), true));
                            ui.close();
                        }
                        if ui.button("移入回收站").clicked() {
                            self.confirm_delete = Some((entry.path.clone(), false));
                            ui.close();
                        }
                        if ui.button("在资源管理器中显示").clicked() {
                            winutil::reveal_in_explorer(&entry.path);
                            ui.close();
                        }
                    });
                }
            }
        }
    }

    fn render_rename_row(&mut self, ui: &mut egui::Ui, depth: usize, action: &mut Option<FilesAction>) {
        let Some((old_path, mut buf, mut need_focus)) = self.renaming.take() else {
            return;
        };
        let mut commit = false;
        let mut cancel = false;

        ui.horizontal(|ui| {
            ui.add_space(depth as f32 * 14.0 + 12.0);
            let resp = ui.add(egui::TextEdit::singleline(&mut buf).desired_width(ui.available_width() - 8.0));
            if need_focus {
                resp.request_focus();
                need_focus = false;
            }
            if resp.lost_focus() {
                if ui.input(|i| i.key_pressed(Key::Enter)) {
                    commit = true;
                } else {
                    cancel = true;
                }
            }
        });

        if cancel {
            return;
        }
        if commit {
            let trimmed = buf.trim();
            if !trimmed.is_empty()
                && let Some(parent) = old_path.parent()
            {
                let new_path = parent.join(trimmed);
                if new_path != old_path {
                    match rename_entry(&old_path, &new_path) {
                        Ok(()) => {
                            self.mark_dirty(&old_path);
                            self.mark_dirty(&new_path);
                            *action = Some(FilesAction::Renamed {
                                old: old_path,
                                new: new_path,
                            });
                        }
                        Err(e) => self.error = Some(e),
                    }
                }
            }
            return;
        }
        self.renaming = Some((old_path, buf, need_focus));
    }

    fn render_creating_row(&mut self, ui: &mut egui::Ui, depth: usize) {
        let Some((parent, is_dir, mut buf, mut need_focus)) = self.creating.take() else {
            return;
        };
        let mut commit = false;
        let mut cancel = false;

        ui.horizontal(|ui| {
            ui.add_space(depth as f32 * 14.0 + 12.0);
            let resp = ui.add(egui::TextEdit::singleline(&mut buf).desired_width(ui.available_width() - 8.0));
            if need_focus {
                resp.request_focus();
                need_focus = false;
            }
            if resp.lost_focus() {
                if ui.input(|i| i.key_pressed(Key::Enter)) {
                    commit = true;
                } else {
                    cancel = true;
                }
            }
        });

        if cancel {
            return;
        }
        if commit {
            let mut name = buf.trim().to_string();
            if !name.is_empty() {
                if !is_dir && !name.contains('.') {
                    name.push_str(".md");
                }
                let target = parent.join(&name);
                let res = if is_dir {
                    std::fs::create_dir(&target)
                } else {
                    std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&target)
                        .map(|_| ())
                };
                match res {
                    Ok(()) => self.mark_dirty(&target),
                    Err(e) => self.error = Some(format!("创建失败：{e}")),
                }
            }
            return;
        }
        self.creating = Some((parent, is_dir, buf, need_focus));
    }

    fn delete_confirm_dialog(&mut self, ctx: &egui::Context, action: &mut Option<FilesAction>) {
        let Some((path, is_dir)) = self.confirm_delete.clone() else {
            return;
        };
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let kind = if is_dir { "文件夹" } else { "文件" };
        let mut choice = None;

        egui::Window::new("确认移入回收站")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(format!("确定将{kind}「{name}」移入回收站吗？"));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("移入回收站").clicked() {
                        choice = Some(true);
                    }
                    if ui.button("取消").clicked() {
                        choice = Some(false);
                    }
                });
            });

        match choice {
            Some(true) => {
                self.confirm_delete = None;
                match winutil::move_to_trash(&path) {
                    Ok(()) => {
                        self.mark_dirty(&path);
                        *action = Some(FilesAction::Deleted(path));
                    }
                    Err(e) => self.error = Some(e),
                }
            }
            Some(false) => self.confirm_delete = None,
            None => {}
        }
    }

    fn error_dialog(&mut self, ctx: &egui::Context) {
        let Some(msg) = self.error.clone() else { return };
        egui::Window::new("文件操作错误")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(msg);
                if ui.button("确定").clicked() {
                    self.error = None;
                }
            });
    }
}

fn rename_entry(old_path: &Path, new_path: &Path) -> Result<(), String> {
    if new_path == old_path {
        return Ok(());
    }
    if !paths_eq(old_path, new_path) && std::fs::symlink_metadata(new_path).is_ok() {
        return Err("已存在同名文件".to_string());
    }
    std::fs::rename(old_path, new_path).map_err(|e| format!("重命名失败：{e}"))
}

pub fn is_markdown_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "md" | "markdown" | "mdown"))
}

fn str_eq_ci(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(b)
    } else {
        a.to_lowercase() == b.to_lowercase()
    }
}

pub fn paths_eq(a: &Path, b: &Path) -> bool {
    let ca = winutil::clean_path(a);
    let cb = winutil::clean_path(b);
    let mut pa = ca.components().filter(|c| !matches!(c, std::path::Component::CurDir));
    let mut pb = cb.components().filter(|c| !matches!(c, std::path::Component::CurDir));
    loop {
        match (pa.next(), pb.next()) {
            (Some(x), Some(y)) => {
                if !component_eq_ci(x, y) {
                    return false;
                }
            }
            (None, None) => return true,
            _ => return false,
        }
    }
}

fn component_eq_ci(a: std::path::Component<'_>, b: std::path::Component<'_>) -> bool {
    use std::path::Component;
    match (a, b) {
        (Component::Prefix(pa), Component::Prefix(pb)) => {
            str_eq_ci(&pa.as_os_str().to_string_lossy(), &pb.as_os_str().to_string_lossy())
        }
        (Component::RootDir, Component::RootDir)
        | (Component::CurDir, Component::CurDir)
        | (Component::ParentDir, Component::ParentDir) => true,
        (Component::Normal(na), Component::Normal(nb)) => str_eq_ci(&na.to_string_lossy(), &nb.to_string_lossy()),
        _ => false,
    }
}

/// 若 `path` 以 `base` 为祖先前缀（Windows 大小写与斜杠不敏感），返回去掉 `base` 后的相对路径。
pub fn strip_path_prefix_ci(path: &Path, base: &Path) -> Option<PathBuf> {
    let clean_p = winutil::clean_path(path);
    let clean_b = winutil::clean_path(base);
    let mut pc = clean_p
        .components()
        .filter(|c| !matches!(c, std::path::Component::CurDir));
    for bc in clean_b
        .components()
        .filter(|c| !matches!(c, std::path::Component::CurDir))
    {
        let c = pc.next()?;
        if !component_eq_ci(c, bc) {
            return None;
        }
    }
    Some(pc.collect())
}

pub fn path_starts_with_ci(path: &Path, base: &Path) -> bool {
    strip_path_prefix_ci(path, base).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_sorting_orders_numbers_and_cjk_correctly() {
        let mut names = ["10.md", "2.md", "1.md", "a20.md", "a3.md", "第10章.md", "第2章.md"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            names,
            ["1.md", "2.md", "10.md", "a3.md", "a20.md", "第2章.md", "第10章.md"]
        );
    }

    #[test]
    fn path_starts_with_ci_handles_case_boundaries_and_trailing_separators() {
        assert!(path_starts_with_ci(
            Path::new(r"c:\Notes\Sub\a.md"),
            Path::new(r"C:\notes")
        ));
        assert!(path_starts_with_ci(Path::new(r"C:\notes"), Path::new(r"c:\NOTES")));
        assert!(!path_starts_with_ci(Path::new(r"C:\ab\file.md"), Path::new(r"C:\a")));
        assert!(!path_starts_with_ci(Path::new(r"C:\ab"), Path::new(r"C:\a")));
        assert!(path_starts_with_ci(Path::new(r"C:\a\b.md"), Path::new(r"C:\a\")));
        assert!(path_starts_with_ci(Path::new(r"C:\a\"), Path::new(r"C:\a")));
        assert!(path_starts_with_ci(Path::new(r"C:\a"), Path::new(r"C:\a\")));
        assert!(!path_starts_with_ci(Path::new(r"C:\ab\b.md"), Path::new(r"C:\a\")));
        assert!(path_starts_with_ci(
            Path::new(r"c:/Notes/sub/a.md"),
            Path::new(r"C:\notes\SUB\")
        ));
        assert!(!path_starts_with_ci(Path::new(r"D:\a\b.md"), Path::new(r"C:\a")));
        assert!(path_starts_with_ci(Path::new(r"C:\a\b.md"), Path::new(r"C:\")));
    }

    #[test]
    fn rename_entry_rejects_existing_target_and_allows_case_only_rename() {
        let dir = std::env::temp_dir().join(format!("thundermd_rename_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let a = dir.join("a.md");
        let b = dir.join("b.md");
        std::fs::write(&a, "content a").unwrap();
        std::fs::write(&b, "content b").unwrap();

        // 目标已存在（同大小写 / 仅大小写不同）均应拒绝并保留原文件
        let err = rename_entry(&a, &b).unwrap_err();
        assert_eq!(err, "已存在同名文件");
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "content a");
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "content b");

        let err_ci = rename_entry(&a, &dir.join("B.md")).unwrap_err();
        assert_eq!(err_ci, "已存在同名文件");
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "content b");

        // 仅修改大小写（a.md -> A.md）必须成功
        let upper_a = dir.join("A.md");
        rename_entry(&a, &upper_a).unwrap();
        assert_eq!(std::fs::read_to_string(&upper_a).unwrap(), "content a");
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(names.iter().any(|n| n == "A.md"));
        assert!(!names.iter().any(|n| n == "a.md"));

        // 重命名为不存在的新文件名应成功
        let c = dir.join("c.md");
        rename_entry(&upper_a, &c).unwrap();
        assert_eq!(std::fs::read_to_string(&c).unwrap(), "content a");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn async_dir_load_shows_loading_then_reuses_arc_and_ignores_stale_generation() {
        let root = std::env::temp_dir().join(format!("thundermd_files_async_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let root_a = root.join("a");
        let root_b = root.join("b");
        std::fs::create_dir_all(&root_a).unwrap();
        std::fs::create_dir_all(&root_b).unwrap();
        std::fs::write(root_a.join("10.md"), "10").unwrap();
        std::fs::write(root_a.join("2.md"), "2").unwrap();
        std::fs::write(root_b.join("only_b.md"), "b").unwrap();

        let ctx = egui::Context::default();
        let mut files = FilesState::default();
        files.set_root(Some(&root_a));

        let frame = |fs: &mut FilesState| -> Vec<String> {
            let mut texts = Vec::new();
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(260.0, 400.0))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let _ = fs.ui(ui, &ctx, None);
                });
            });
            out.textures_delta.clear();
            fn walk(s: &egui::Shape, out: &mut Vec<String>) {
                match s {
                    egui::Shape::Text(t) => out.push(t.galley.text().to_string()),
                    egui::Shape::Vec(v) => {
                        for x in v {
                            walk(x, out);
                        }
                    }
                    _ => {}
                }
            }
            for cs in &out.shapes {
                walk(&cs.shape, &mut texts);
            }
            texts
        };

        // 首帧尚未完成后台读取时应显示“加载中…”
        let first_texts = frame(&mut files);
        assert!(
            first_texts.iter().any(|t| t.contains("加载中")),
            "expected loading indicator, got {first_texts:?}"
        );

        let clean_a = winutil::clean_path(&root_a);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            files.poll();
            if files.dirs.get(&clean_a).and_then(|d| d.children.as_ref()).is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        let loaded_texts = frame(&mut files);
        assert!(loaded_texts.iter().any(|t| t.contains("2.md")));
        assert!(loaded_texts.iter().any(|t| t.contains("10.md")));
        let arc_1 = Arc::clone(files.dirs.get(&clean_a).unwrap().children.as_ref().unwrap());

        // 空闲帧应复用同一个 Arc<[FsEntry]>（零分配）
        let _ = frame(&mut files);
        let arc_2 = Arc::clone(files.dirs.get(&clean_a).unwrap().children.as_ref().unwrap());
        assert!(Arc::ptr_eq(&arc_1, &arc_2));
        assert_eq!(arc_1[0].name, "2.md");
        assert_eq!(arc_1[1].name, "10.md");

        // 切换 root 后，旧 generation 的后台结果不得污染新 root
        let stale_gen = files.root_gen;
        files.set_root(Some(&root_b));
        assert_ne!(files.root_gen, stale_gen);
        let clean_b = winutil::clean_path(&root_b);
        let deadline2 = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline2 {
            let texts = frame(&mut files);
            if texts.iter().any(|t| t.contains("only_b.md")) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(files.dirs.contains_key(&clean_b));
        assert!(!files.dirs.contains_key(&clean_a));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn strip_path_prefix_ci_and_paths_eq_handle_windows_case_and_curdir() {
        assert_eq!(
            strip_path_prefix_ci(Path::new(r"c:\Notes\.\Sub\a.md"), Path::new(r"C:\notes")),
            Some(PathBuf::from(r"Sub\a.md"))
        );
        assert_eq!(
            strip_path_prefix_ci(Path::new(r"C:\Notes\我的笔记\日记.md"), Path::new(r"c:\notes\我的笔记")),
            Some(PathBuf::from("日记.md"))
        );
        assert_eq!(
            strip_path_prefix_ci(Path::new(r"C:\Notes2\a.md"), Path::new(r"C:\Notes")),
            None
        );
        assert!(paths_eq(Path::new(r"c:\Notes\.\a.md"), Path::new(r"C:\NOTES\a.md")));
    }
}
