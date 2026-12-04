//! 应用持久化设置。

use crate::theme::{ThemeId, deserialize_dark_theme_fallback};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_RECENT_FILES: usize = 20;
pub const MAX_RECENT_COMMANDS: usize = 20;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentFile {
    pub path: PathBuf,
    #[serde(default)]
    pub pinned: bool,
    /// Unix 秒级时间戳（打开或保存文件时记录）
    #[serde(default)]
    pub last_opened_unix: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum ViewMode {
    Edit,
    Split,
    Preview,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum SidebarTab {
    Files,
    Articles,
    Outline,
    Search,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum ExportMathMode {
    #[default]
    KatexCdn,
    RawSource,
}

fn default_dark_theme() -> ThemeId {
    ThemeId::CarbonGold
}

fn default_true() -> bool {
    true
}

fn default_auto_backup_interval_secs() -> u32 {
    30
}

fn default_split_ratio() -> f32 {
    crate::scroll_sync::DEFAULT_SPLIT_RATIO
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// 当前激活的主题（默认 01 无界疾风）
    #[serde(default)]
    pub theme: ThemeId,
    /// 日/夜热切换：日间偏好主题（默认 01 无界疾风）
    #[serde(default)]
    pub light_theme: ThemeId,
    /// 日/夜热切换：夜间偏好主题（默认 04 黑金疾电）
    #[serde(default = "default_dark_theme", deserialize_with = "deserialize_dark_theme_fallback")]
    pub dark_theme: ThemeId,
    /// 是否回退使用 Windows 系统原生标题栏（修改后重启生效）
    #[serde(default)]
    pub use_system_titlebar: bool,
    pub mode: ViewMode,
    pub editor_font_size: f32,
    pub preview_font_size: f32,
    pub preview_font_family: String,
    pub editor_font_family: String,
    pub code_font_family: String,
    pub line_height: f32,
    pub paragraph_spacing: f32,
    /// 最大内容宽度（0.0 表示不限制）
    pub max_content_width: f32,
    pub ui_zoom: f32,
    /// 上标 ^x^ / 下标 ~x~ 语法（开启后单个 ~ 不再表示删除线）
    pub sup_sub: bool,
    /// 数学公式 $...$ / $$...$$ 语法（默认开启）
    #[serde(default = "default_true")]
    pub math: bool,
    /// 预览中显示 YAML Front Matter
    pub front_matter: bool,
    /// 启动时恢复上次打开的文件标签
    pub restore_tabs: bool,
    /// 单窗口模式：双击或命令行打开文件时复用已有窗口
    #[serde(default = "default_true")]
    pub single_instance: bool,
    pub session_paths: Vec<PathBuf>,
    pub session_active: usize,
    pub session_manual_open: bool,
    pub session_manual_active: bool,
    /// 侧边栏状态
    pub sidebar_open: bool,
    pub sidebar_tab: SidebarTab,
    pub workspace_folder: Option<PathBuf>,
    /// 自动闭合括号与引号
    pub auto_pair: bool,
    /// 在围栏代码块内也自动闭合括号与引号
    pub auto_pair_in_code: bool,
    /// 粘贴网页/富文本剪贴板内容时自动转为 Markdown（默认关闭）
    #[serde(default)]
    pub paste_html_as_md: bool,
    /// 一次性默认项迁移标记：将旧版默认开启的 `paste_html_as_md` 迁移为默认关闭
    #[serde(default)]
    pub paste_html_default_v2: bool,
    /// 代码块预览显示行号
    pub code_line_numbers: bool,
    /// 编辑区显示行号
    #[serde(default = "default_true")]
    pub show_line_numbers: bool,
    /// 字数统计选项
    pub stats_exclude_code: bool,
    pub stats_exclude_syntax: bool,
    /// 自定义快捷键覆盖表（command_id -> shortcut 字符串，"" 表示解绑）
    pub keybindings: BTreeMap<String, String>,
    /// 最近打开/保存的文件记录（置顶项优先）
    #[serde(default)]
    pub recent_files: Vec<RecentFile>,
    /// 最近执行过的命令 id（按最近使用倒序排列，最多 20 条）
    #[serde(default)]
    pub recent_commands: Vec<String>,
    /// 导出 HTML 时跟随当前主题（关闭则固定为浅色主题 01 无界疾风）
    #[serde(default = "default_true")]
    pub export_follow_theme: bool,
    /// 导出 HTML 时将本地图片转为 Base64 内嵌
    #[serde(default)]
    pub export_embed_images: bool,
    /// 导出 HTML 时过滤文档中的原始 HTML 危险标签、事件属性与不安全链接（默认关闭）
    #[serde(default)]
    pub export_sanitize_raw_html: bool,
    /// 导出 HTML 时的数学公式渲染方式（默认 KaTeX CDN）
    #[serde(default)]
    pub export_math_mode: ExportMathMode,
    /// 外部程序修改当前文件且文档无未保存修改时自动重新加载（默认开启）
    #[serde(default = "default_true")]
    pub auto_reload_external: bool,
    /// 自动备份间隔（秒），默认 30，设为 0 表示关闭
    #[serde(default = "default_auto_backup_interval_secs")]
    pub auto_backup_interval_secs: u32,
    /// 分屏模式下编辑区与预览区同步滚动
    #[serde(default = "default_true")]
    pub sync_scroll: bool,
    /// 分屏模式下左右栏宽度比例（编辑区占可用宽度比例）
    #[serde(default = "default_split_ratio")]
    pub split_ratio: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemeId::ZenHorizon,
            light_theme: ThemeId::ZenHorizon,
            dark_theme: ThemeId::CarbonGold,
            use_system_titlebar: false,
            mode: ViewMode::Split,
            editor_font_size: 15.0,
            preview_font_size: 16.0,
            preview_font_family: String::new(),
            editor_font_family: String::new(),
            code_font_family: String::new(),
            line_height: 1.6,
            paragraph_spacing: 0.75,
            max_content_width: 0.0,
            ui_zoom: 1.0,
            sup_sub: false,
            math: true,
            front_matter: true,
            restore_tabs: true,
            single_instance: true,
            session_paths: Vec::new(),
            session_active: 0,
            session_manual_open: false,
            session_manual_active: false,
            sidebar_open: false,
            sidebar_tab: SidebarTab::Files,
            workspace_folder: None,
            auto_pair: true,
            auto_pair_in_code: true,
            paste_html_as_md: false,
            paste_html_default_v2: true,
            code_line_numbers: true,
            show_line_numbers: true,
            stats_exclude_code: false,
            stats_exclude_syntax: true,
            keybindings: BTreeMap::new(),
            recent_files: Vec::new(),
            recent_commands: Vec::new(),
            export_follow_theme: true,
            export_embed_images: false,
            export_sanitize_raw_html: false,
            export_math_mode: ExportMathMode::KatexCdn,
            auto_reload_external: true,
            auto_backup_interval_secs: 30,
            sync_scroll: true,
            split_ratio: crate::scroll_sync::DEFAULT_SPLIT_RATIO,
        }
    }
}

impl Settings {
    pub fn now_unix_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    fn sort_recent_files(&mut self) {
        self.recent_files.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| b.last_opened_unix.cmp(&a.last_opened_unix))
        });
    }

    fn truncate_recent_files(&mut self) {
        while self.recent_files.len() > MAX_RECENT_FILES {
            if let Some(idx) = self.recent_files.iter().rposition(|r| !r.pinned) {
                self.recent_files.remove(idx);
            } else {
                self.recent_files.pop();
            }
        }
    }

    pub fn record_recent_command(&mut self, id: &str) {
        self.recent_commands.retain(|c| c != id);
        self.recent_commands.insert(0, id.to_string());
        self.recent_commands.truncate(MAX_RECENT_COMMANDS);
    }

    pub fn record_recent_file(&mut self, path: &Path) {
        self.record_recent_file_at(path, Self::now_unix_secs());
    }

    pub fn record_recent_file_at(&mut self, path: &Path, now_unix: u64) {
        let clean = crate::winutil::clean_path(path);
        let mut pinned = false;
        if let Some(pos) = self
            .recent_files
            .iter()
            .position(|r| crate::sidebar::files::paths_eq(&r.path, &clean))
        {
            pinned = self.recent_files[pos].pinned;
            self.recent_files.remove(pos);
        }
        let entry = RecentFile {
            path: clean,
            pinned,
            last_opened_unix: now_unix,
        };
        if pinned {
            self.recent_files.insert(0, entry);
        } else {
            let idx = self
                .recent_files
                .iter()
                .position(|r| !r.pinned)
                .unwrap_or(self.recent_files.len());
            self.recent_files.insert(idx, entry);
        }
        self.truncate_recent_files();
    }

    /// 会话恢复时为尚未收录的老标签补记一条最近记录，不打乱已有历史顺序。
    pub fn ensure_recent_seeded(&mut self, path: &Path) {
        let clean = crate::winutil::clean_path(path);
        if self
            .recent_files
            .iter()
            .any(|r| crate::sidebar::files::paths_eq(&r.path, &clean))
        {
            return;
        }
        let mtime_secs = std::fs::metadata(&clean)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or_else(Self::now_unix_secs);
        self.recent_files.push(RecentFile {
            path: clean,
            pinned: false,
            last_opened_unix: mtime_secs,
        });
        self.sort_recent_files();
        self.truncate_recent_files();
    }

    pub fn toggle_pin_recent(&mut self, path: &Path) {
        if let Some(item) = self
            .recent_files
            .iter_mut()
            .find(|r| crate::sidebar::files::paths_eq(&r.path, path))
        {
            item.pinned = !item.pinned;
            self.sort_recent_files();
        }
    }

    pub fn remove_recent(&mut self, path: &Path) {
        self.recent_files
            .retain(|r| !crate::sidebar::files::paths_eq(&r.path, path));
    }

    pub fn clear_unpinned_recents(&mut self) {
        self.recent_files.retain(|r| r.pinned);
    }

    pub fn rename_recent(&mut self, old: &Path, new: &Path) {
        let old_clean = crate::winutil::clean_path(old);
        let new_clean = crate::winutil::clean_path(new);
        for r in &mut self.recent_files {
            if crate::sidebar::files::paths_eq(&r.path, &old_clean) {
                r.path = new_clean.clone();
            } else if let Some(rel) = crate::sidebar::files::strip_path_prefix_ci(&r.path, &old_clean) {
                r.path = new_clean.join(rel);
            }
        }
        let mut deduped: Vec<RecentFile> = Vec::with_capacity(self.recent_files.len());
        for item in self.recent_files.drain(..) {
            if let Some(existing) = deduped
                .iter_mut()
                .find(|d| crate::sidebar::files::paths_eq(&d.path, &item.path))
            {
                existing.pinned |= item.pinned;
                existing.last_opened_unix = existing.last_opened_unix.max(item.last_opened_unix);
            } else {
                deduped.push(item);
            }
        }
        self.recent_files = deduped;
        self.sort_recent_files();
    }

    pub fn delete_recent_prefix(&mut self, deleted: &Path) {
        let del_clean = crate::winutil::clean_path(deleted);
        self.recent_files
            .retain(|r| !crate::sidebar::files::path_starts_with_ci(&r.path, &del_clean));
    }

    /// 对持久化配置做一次性默认值迁移：旧版 `paste_html_as_md` 默认是 `true`，
    /// 若存档中尚无 `paste_html_default_v2` 标记，则将其重置为新默认值 `false`，
    /// 此后用户在设置里手动重新勾选时将正常保留。
    pub fn migrate_legacy_defaults(&mut self) {
        if !self.paste_html_default_v2 {
            self.paste_html_as_md = false;
            self.paste_html_default_v2 = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_unknown_theme_falls_back_to_zen_horizon_preserving_settings() {
        let empty: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(empty.theme, ThemeId::ZenHorizon);
        assert_eq!(empty.light_theme, ThemeId::ZenHorizon);
        assert_eq!(empty.dark_theme, ThemeId::CarbonGold);
        assert!(empty.single_instance);

        let single_off: Settings = serde_json::from_str(r#"{ "single_instance": false }"#).unwrap();
        assert!(!single_off.single_instance);

        let legacy_json = r#"{
            "mode": "Preview",
            "editor_font_size": 19.0,
            "sup_sub": true,
            "restore_tabs": false,
            "keybindings": { "save": "Ctrl+Alt+S" }
        }"#;
        let legacy: Settings = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(legacy.theme, ThemeId::ZenHorizon);
        assert_eq!(legacy.light_theme, ThemeId::ZenHorizon);
        assert_eq!(legacy.dark_theme, ThemeId::CarbonGold);
        assert_eq!(legacy.mode, ViewMode::Preview);
        assert!((legacy.editor_font_size - 19.0).abs() < 1e-6);
        assert!(legacy.sup_sub);
        assert!(!legacy.restore_tabs);
        assert_eq!(legacy.keybindings.get("save").map(String::as_str), Some("Ctrl+Alt+S"));

        let invalid_json = r#"{ "theme": "no_such_theme_xyz", "editor_font_size": 21.0 }"#;
        let invalid: Settings = serde_json::from_str(invalid_json).unwrap();
        assert!(!invalid.use_system_titlebar);
        assert_eq!(invalid.theme, ThemeId::ZenHorizon);

        let sys_on: Settings = serde_json::from_str(r#"{ "use_system_titlebar": true }"#).unwrap();
        assert!(sys_on.use_system_titlebar);
        assert!((invalid.editor_font_size - 21.0).abs() < 1e-6);
    }

    #[test]
    fn paste_html_as_md_defaults_to_false_and_migrates_legacy_once() {
        let def = Settings::default();
        assert!(!def.paste_html_as_md);
        assert!(def.paste_html_default_v2);

        let empty: Settings = serde_json::from_str("{}").unwrap();
        assert!(!empty.paste_html_as_md);

        let mut legacy: Settings = serde_json::from_str(r#"{ "paste_html_as_md": true }"#).unwrap();
        legacy.migrate_legacy_defaults();
        assert!(!legacy.paste_html_as_md);
        assert!(legacy.paste_html_default_v2);

        let mut opted_in: Settings =
            serde_json::from_str(r#"{ "paste_html_as_md": true, "paste_html_default_v2": true }"#).unwrap();
        opted_in.migrate_legacy_defaults();
        assert!(opted_in.paste_html_as_md);
        assert!(opted_in.paste_html_default_v2);
    }

    #[test]
    fn recent_files_dedup_pin_cap_and_clear() {
        let mut s: Settings = serde_json::from_str("{}").unwrap();
        assert!(s.recent_files.is_empty());

        let p_a = PathBuf::from(r"C:\notes\alpha.md");
        let p_b = PathBuf::from(r"C:\notes\beta.md");
        s.record_recent_file_at(&p_a, 100);
        s.record_recent_file_at(&p_b, 200);
        assert_eq!(s.recent_files.len(), 2);
        assert_eq!(s.recent_files[0].path, p_b);

        // 置顶 alpha 后保持在最前面，即使之后又打开 beta
        s.toggle_pin_recent(&p_a);
        assert!(s.recent_files[0].pinned);
        assert_eq!(s.recent_files[0].path, p_a);

        // 大小写不同路径应去重并保留置顶状态
        s.record_recent_file_at(Path::new(r"C:\Notes\ALPHA.md"), 300);
        assert_eq!(s.recent_files.len(), 2);
        assert!(s.recent_files[0].pinned);
        assert_eq!(s.recent_files[0].last_opened_unix, 300);

        // 超过 MAX_RECENT_FILES 时只裁剪未置顶尾部
        for i in 0..25 {
            s.record_recent_file_at(&PathBuf::from(format!(r"C:\notes\doc_{i}.md")), 400 + i as u64);
        }
        assert_eq!(s.recent_files.len(), MAX_RECENT_FILES);
        assert!(s.recent_files[0].pinned);

        s.remove_recent(&PathBuf::from(r"C:\notes\doc_24.md"));
        assert_eq!(s.recent_files.len(), MAX_RECENT_FILES - 1);

        s.clear_unpinned_recents();
        assert_eq!(s.recent_files.len(), 1);
        assert!(s.recent_files[0].pinned);
    }

    #[test]
    fn export_options_default_and_persist_roundtrip() {
        let empty: Settings = serde_json::from_str("{}").unwrap();
        assert!(empty.export_follow_theme);
        assert!(!empty.export_embed_images);
        assert!(!empty.export_sanitize_raw_html);
        assert!(empty.math);
        assert_eq!(empty.export_math_mode, ExportMathMode::KatexCdn);

        let custom = Settings {
            export_follow_theme: false,
            export_embed_images: true,
            export_sanitize_raw_html: true,
            math: false,
            export_math_mode: ExportMathMode::RawSource,
            ..Default::default()
        };
        let json = serde_json::to_string(&custom).unwrap();
        let loaded: Settings = serde_json::from_str(&json).unwrap();
        assert!(!loaded.export_follow_theme);
        assert!(loaded.export_embed_images);
        assert!(loaded.export_sanitize_raw_html);
        assert!(!loaded.math);
        assert_eq!(loaded.export_math_mode, ExportMathMode::RawSource);
    }

    #[test]
    fn auto_reload_external_defaults_to_true_and_roundtrips() {
        let empty: Settings = serde_json::from_str("{}").unwrap();
        assert!(empty.auto_reload_external);
        assert!(Settings::default().auto_reload_external);

        let custom = Settings {
            auto_reload_external: false,
            ..Default::default()
        };
        let json = serde_json::to_string(&custom).unwrap();
        let loaded: Settings = serde_json::from_str(&json).unwrap();
        assert!(!loaded.auto_reload_external);
    }

    #[test]
    fn auto_backup_interval_defaults_to_30_and_roundtrips() {
        let empty: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(empty.auto_backup_interval_secs, 30);
        assert_eq!(Settings::default().auto_backup_interval_secs, 30);

        let off: Settings = serde_json::from_str(r#"{ "auto_backup_interval_secs": 0 }"#).unwrap();
        assert_eq!(off.auto_backup_interval_secs, 0);

        let custom = Settings {
            auto_backup_interval_secs: 120,
            ..Default::default()
        };
        let json = serde_json::to_string(&custom).unwrap();
        let loaded: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(loaded.auto_backup_interval_secs, 120);
    }

    #[test]
    fn sync_scroll_and_split_ratio_default_and_roundtrip() {
        let empty: Settings = serde_json::from_str("{}").unwrap();
        assert!(empty.sync_scroll);
        assert!((empty.split_ratio - 0.5).abs() < 1e-6);

        let def = Settings::default();
        assert!(def.sync_scroll);
        assert!((def.split_ratio - 0.5).abs() < 1e-6);

        let custom = Settings {
            sync_scroll: false,
            split_ratio: 0.35,
            ..Default::default()
        };
        let json = serde_json::to_string(&custom).unwrap();
        let loaded: Settings = serde_json::from_str(&json).unwrap();
        assert!(!loaded.sync_scroll);
        assert!((loaded.split_ratio - 0.35).abs() < 1e-6);
    }

    #[test]
    fn show_line_numbers_defaults_to_true_and_roundtrips() {
        let empty: Settings = serde_json::from_str("{}").unwrap();
        assert!(empty.show_line_numbers);
        assert!(Settings::default().show_line_numbers);

        let custom = Settings {
            show_line_numbers: false,
            ..Default::default()
        };
        let json = serde_json::to_string(&custom).unwrap();
        let loaded: Settings = serde_json::from_str(&json).unwrap();
        assert!(!loaded.show_line_numbers);
    }

    #[test]
    fn recent_commands_defaults_dedups_and_caps_at_20() {
        let mut empty: Settings = serde_json::from_str("{}").unwrap();
        assert!(empty.recent_commands.is_empty());

        for i in 0..25 {
            empty.record_recent_command(&format!("cmd_{i}"));
        }
        assert_eq!(empty.recent_commands.len(), MAX_RECENT_COMMANDS);
        assert_eq!(empty.recent_commands[0], "cmd_24");
        assert_eq!(empty.recent_commands[19], "cmd_5");

        empty.record_recent_command("cmd_10");
        assert_eq!(empty.recent_commands.len(), MAX_RECENT_COMMANDS);
        assert_eq!(empty.recent_commands[0], "cmd_10");
        assert_eq!(empty.recent_commands.iter().filter(|c| *c == "cmd_10").count(), 1);
    }

    #[test]
    fn sidebar_tab_search_roundtrips_and_preserves_legacy_variants() {
        let legacy: Settings = serde_json::from_str(r#"{ "sidebar_tab": "Articles" }"#).unwrap();
        assert_eq!(legacy.sidebar_tab, SidebarTab::Articles);

        let search = Settings {
            sidebar_tab: SidebarTab::Search,
            ..Default::default()
        };
        let json = serde_json::to_string(&search).unwrap();
        let loaded: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(loaded.sidebar_tab, SidebarTab::Search);
    }

    #[test]
    fn rename_recent_and_delete_prefix_are_case_insensitive_on_windows() {
        let mut s = Settings::default();
        s.record_recent_file(Path::new(r"C:\Notes\Dir\Sub\one.md"));
        s.record_recent_file(Path::new(r"C:\Notes\Other\keep.md"));

        s.rename_recent(Path::new(r"c:\notes\dir"), Path::new(r"C:\Notes\Renamed"));
        assert!(
            s.recent_files
                .iter()
                .any(|r| crate::sidebar::files::paths_eq(&r.path, Path::new(r"C:\Notes\Renamed\Sub\one.md"))),
            "renamed path should update child recent entry: {:?}",
            s.recent_files
        );

        s.delete_recent_prefix(Path::new(r"c:\notes\RENAMED"));
        assert_eq!(s.recent_files.len(), 1);
        assert!(crate::sidebar::files::paths_eq(
            &s.recent_files[0].path,
            Path::new(r"C:\Notes\Other\keep.md")
        ));
    }
}
