//! 单文档状态与解析/统计缓存。

use crate::disk_watch::{DiskState, ExternalFileStatus};
use crate::encoding::{self, DecodedText, LineEnding, TextEncoding};
use crate::find::FindState;
use crate::highlight::Highlighter;
use crate::markdown::{self, Doc, ParseOptions, Theme};
use crate::preview::PreviewState;
use crate::settings::ViewMode;
use crate::stats::StatsCache;
use crate::theme::ThemeId;
use eframe::egui;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static NEXT_UID: AtomicU64 = AtomicU64::new(1);

/// 已保存文档文本的轻量指纹：先比对字节长度，仅在长度相等时再计算内容哈希。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContentFingerprint {
    pub len: usize,
    pub hash: u64,
}

impl ContentFingerprint {
    pub fn of(text: &str) -> Self {
        Self {
            len: text.len(),
            hash: hash_text(text),
        }
    }
}

/// 计算文档文本的 64 位内容哈希。
pub fn hash_text(text: &str) -> u64 {
    let mut h = DefaultHasher::new();
    text.as_bytes().hash(&mut h);
    h.finish()
}

pub struct ParseCache {
    key: u64,
    cached: Option<(Arc<Doc>, Theme)>,
    last_version: u64,
    last_parse_ms: f32,
}

impl Default for ParseCache {
    fn default() -> Self {
        Self {
            key: 0,
            cached: None,
            last_version: 0,
            last_parse_ms: 0.2,
        }
    }
}

pub struct ParseConfig<'a> {
    pub theme: ThemeId,
    pub font_size: f32,
    pub line_height: f32,
    pub para_spacing: f32,
    pub opts: &'a ParseOptions,
    pub immediate: bool,
}

impl ParseCache {
    #[allow(clippy::too_many_arguments)]
    pub fn ensure_parsed(
        &mut self,
        ctx: &egui::Context,
        doc_text: &str,
        version: u64,
        cfg: &ParseConfig<'_>,
        last_edit_at: Option<Instant>,
    ) {
        let mut h = DefaultHasher::new();
        (
            version,
            cfg.theme,
            cfg.font_size.to_bits(),
            cfg.line_height.to_bits(),
            cfg.para_spacing.to_bits(),
            cfg.opts.sup_sub,
            cfg.opts.front_matter,
            cfg.opts.math,
        )
            .hash(&mut h);
        let key = h.finish();
        if self.cached.is_some() && self.key == key {
            return;
        }
        if !cfg.immediate && self.cached.is_some() {
            let delay = Duration::from_millis(200);
            if let Some(t) = last_edit_at {
                let elapsed = t.elapsed();
                if elapsed < delay {
                    ctx.request_repaint_after(delay - elapsed);
                    return;
                }
            }
        }
        let started = Instant::now();
        let th = Theme::from_theme(cfg.theme, cfg.font_size, cfg.line_height, cfg.para_spacing);
        let doc = markdown::parse(doc_text, &th, cfg.opts);
        if self.last_version != version || self.cached.is_none() {
            self.last_parse_ms = (started.elapsed().as_secs_f32() * 1000.0).max(0.05);
            self.last_version = version;
        }
        self.cached = Some((Arc::new(doc), th));
        self.key = key;
    }

    pub fn get(&self) -> Option<(&Doc, &Theme, u64)> {
        self.cached.as_ref().map(|(d, t)| (&**d, t, self.key))
    }

    pub fn is_synced_with(&self, version: u64) -> bool {
        self.cached.is_some() && self.last_version == version
    }

    pub fn last_parse_ms(&self) -> f32 {
        self.last_parse_ms
    }
}

pub struct Document {
    pub uid: u64,
    pub text: String,
    pub path: Option<PathBuf>,
    pub base_dir_hint: Option<PathBuf>,
    pub title_hint: Option<String>,
    pub dirty: bool,
    pub encoding: TextEncoding,
    pub has_bom: bool,
    pub line_ending: LineEnding,
    saved_fingerprint: Option<ContentFingerprint>,
    saved_encoding: TextEncoding,
    saved_has_bom: bool,
    saved_line_ending: LineEnding,
    pub last_backed_up_version: Option<u64>,
    pub disk_state: Option<DiskState>,
    pub external_status: ExternalFileStatus,
    pub deleted_banner_dismissed: bool,
    pub is_manual: bool,
    pub is_welcome: bool,
    pub version: u64,
    pub last_edit_at: Option<Instant>,
    pub parsed: ParseCache,
    pub stats: StatsCache,
    pub preview: PreviewState,
    pub hl: Highlighter,
    pub find: FindState,
    pub pending_selection: Option<Range<usize>>,
    pub scroll_to_selection: bool,
    pub editor_top_byte: usize,
    pub scroll_sync: crate::scroll_sync::ScrollSyncState,
    pub view_before_source: Option<ViewMode>,
}

impl Document {
    pub fn ensure_parsed(&mut self, ctx: &egui::Context, cfg: &ParseConfig<'_>) {
        self.parsed
            .ensure_parsed(ctx, &self.text, self.version, cfg, self.last_edit_at);
    }

    pub fn new_empty() -> Self {
        Self {
            uid: NEXT_UID.fetch_add(1, Ordering::Relaxed),
            text: String::new(),
            path: None,
            base_dir_hint: None,
            title_hint: None,
            dirty: false,
            encoding: TextEncoding::Utf8,
            has_bom: false,
            line_ending: LineEnding::Lf,
            saved_fingerprint: Some(ContentFingerprint::of("")),
            saved_encoding: TextEncoding::Utf8,
            saved_has_bom: false,
            saved_line_ending: LineEnding::Lf,
            last_backed_up_version: None,
            disk_state: None,
            external_status: ExternalFileStatus::Synced,
            deleted_banner_dismissed: false,
            is_manual: false,
            is_welcome: false,
            version: 1,
            last_edit_at: None,
            parsed: ParseCache::default(),
            stats: StatsCache::default(),
            preview: PreviewState::default(),
            hl: Highlighter::default(),
            find: FindState::default(),
            pending_selection: None,
            scroll_to_selection: false,
            editor_top_byte: 0,
            scroll_sync: crate::scroll_sync::ScrollSyncState::default(),
            view_before_source: None,
        }
    }

    pub fn new_manual() -> Self {
        let mut doc = Self::new_empty();
        doc.is_manual = true;
        doc.title_hint = Some("📖 语法说明书".into());
        doc
    }

    pub fn new_welcome() -> Self {
        let mut doc = Self::new_empty();
        doc.is_welcome = true;
        doc.title_hint = Some("欢迎".into());
        doc
    }

    pub fn is_special(&self) -> bool {
        self.is_manual || self.is_welcome
    }

    pub fn from_file(path: PathBuf, text: String) -> Self {
        let mut doc = Self::new_empty();
        doc.text = text;
        doc.path = Some(path);
        doc.mark_saved();
        doc
    }

    pub fn from_decoded(path: PathBuf, decoded: DecodedText) -> Self {
        let mut doc = Self::new_empty();
        doc.text = decoded.text;
        doc.path = Some(path);
        doc.encoding = decoded.encoding;
        doc.has_bom = decoded.has_bom;
        doc.line_ending = decoded.line_ending;
        doc.mark_saved();
        doc
    }

    pub fn from_decoded_with_state(path: PathBuf, decoded: DecodedText, disk_state: DiskState) -> Self {
        let mut doc = Self::from_decoded(path, decoded);
        doc.disk_state = Some(disk_state);
        doc
    }

    pub fn is_externally_deleted(&self) -> bool {
        matches!(self.external_status, ExternalFileStatus::Deleted)
    }

    pub fn from_imported(title: String, text: String, base_dir: Option<PathBuf>) -> Self {
        let mut doc = Self::new_empty();
        doc.text = encoding::normalize_line_endings(text);
        doc.base_dir_hint = base_dir;
        doc.title_hint = (!title.trim().is_empty()).then_some(title);
        doc.mark_dirty_unmatched();
        doc
    }

    /// 从崩溃快照恢复文档：默认处于未保存状态（`dirty = true`），等待用户决定是否保存。
    pub fn from_recovered(
        path: Option<PathBuf>,
        title_hint: Option<String>,
        text: String,
        encoding: TextEncoding,
        has_bom: bool,
        line_ending: LineEnding,
        disk_state: Option<DiskState>,
    ) -> Self {
        let mut doc = Self::new_empty();
        doc.text = encoding::normalize_line_endings(text);
        doc.path = path;
        doc.title_hint = title_hint.filter(|t| !t.trim().is_empty());
        doc.encoding = encoding;
        doc.has_bom = has_bom;
        doc.line_ending = line_ending;
        doc.disk_state = disk_state;
        doc.last_backed_up_version = None;
        doc.mark_dirty_unmatched();
        doc
    }

    /// 打开或保存成功后更新基线指纹与格式状态，并清除未保存标记。
    pub fn mark_saved(&mut self) {
        self.saved_fingerprint = Some(ContentFingerprint::of(&self.text));
        self.saved_encoding = self.encoding;
        self.saved_has_bom = self.has_bom;
        self.saved_line_ending = self.line_ending;
        self.dirty = false;
    }

    /// 标记为与任何磁盘保存基线均不匹配（例如导入、崩溃恢复、放弃外部改动或原文件被删除）。
    pub fn mark_dirty_unmatched(&mut self) {
        self.saved_fingerprint = None;
        self.dirty = true;
    }

    /// 根据已保存指纹重新计算 `dirty` 状态，返回 `dirty` 是否发生变化。
    ///
    /// 大文档性能保证：先比对长度（O(1)），仅当长度与基线完全一致时才计算哈希。
    pub fn refresh_dirty(&mut self) -> bool {
        let next_dirty = if self.is_special() {
            false
        } else if let Some(saved) = self.saved_fingerprint {
            if self.encoding != self.saved_encoding
                || self.has_bom != self.saved_has_bom
                || self.line_ending != self.saved_line_ending
                || self.text.len() != saved.len
            {
                true
            } else {
                hash_text(&self.text) != saved.hash
            }
        } else {
            true
        };
        let changed = self.dirty != next_dirty;
        self.dirty = next_dirty;
        changed
    }

    #[allow(dead_code)]
    pub fn encoding(&self) -> TextEncoding {
        self.encoding
    }

    #[allow(dead_code)]
    pub fn has_bom(&self) -> bool {
        self.has_bom
    }

    #[allow(dead_code)]
    pub fn line_ending(&self) -> LineEnding {
        self.line_ending
    }

    #[allow(dead_code)]
    pub fn set_encoding(&mut self, encoding: TextEncoding, has_bom: bool) {
        let has_bom = if encoding == TextEncoding::Gbk { false } else { has_bom };
        if self.encoding != encoding || self.has_bom != has_bom {
            self.encoding = encoding;
            self.has_bom = has_bom;
            self.refresh_dirty();
            self.bump_version();
        }
    }

    #[allow(dead_code)]
    pub fn set_line_ending(&mut self, line_ending: LineEnding) {
        if self.line_ending != line_ending {
            self.line_ending = line_ending;
            self.refresh_dirty();
            self.bump_version();
        }
    }

    pub fn bump_version(&mut self) {
        self.version = self.version.wrapping_add(1);
        self.last_edit_at = Some(Instant::now());
    }

    pub fn display_name(&self) -> String {
        self.path
            .as_deref()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
            .or_else(|| self.title_hint.clone())
            .unwrap_or_else(|| "未命名".into())
    }

    pub fn base_dir(&self) -> Option<&Path> {
        self.path
            .as_deref()
            .and_then(Path::parent)
            .or(self.base_dir_hint.as_deref())
    }

    pub fn can_reuse_as_blank(&self) -> bool {
        self.is_welcome || (!self.is_manual && self.path.is_none() && !self.dirty && self.text.is_empty())
    }

    pub fn toggle_task(&mut self, offset: usize) {
        let b = self.text.as_bytes();
        if b.get(offset) == Some(&b'[') && b.get(offset + 2) == Some(&b']') {
            let new = match b[offset + 1] {
                b' ' => "x",
                b'x' | b'X' => " ",
                _ => return,
            };
            self.text.replace_range(offset + 1..offset + 2, new);
            self.refresh_dirty();
            self.bump_version();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirty_clears_when_reverted_to_saved_content() {
        let mut doc = Document::from_file(PathBuf::from("note.md"), "hello world".into());
        assert!(!doc.dirty);

        doc.text.push('!');
        assert!(doc.refresh_dirty());
        assert!(doc.dirty);

        doc.text.pop();
        assert!(doc.refresh_dirty());
        assert!(!doc.dirty);
        assert!(!doc.refresh_dirty());
    }

    #[test]
    fn dirty_handles_empty_new_doc_and_same_length_different_content() {
        let mut empty = Document::new_empty();
        assert!(!empty.dirty);
        empty.text.push_str("abc");
        assert!(empty.refresh_dirty());
        assert!(empty.dirty);
        empty.text.clear();
        assert!(empty.refresh_dirty());
        assert!(!empty.dirty);

        let mut doc = Document::from_file(PathBuf::from("same_len.md"), "abcd".into());
        assert!(!doc.dirty);

        // 长度相同但内容不同时必须判定为 dirty
        doc.text = "abce".into();
        assert!(doc.refresh_dirty());
        assert!(doc.dirty);

        // 改回原内容后 dirty 清除
        doc.text = "abcd".into();
        assert!(doc.refresh_dirty());
        assert!(!doc.dirty);
    }

    #[test]
    fn dirty_tracks_encoding_line_ending_task_toggle_and_unmatched_docs() {
        let mut doc = Document::from_file(PathBuf::from("task.md"), "- [ ] todo".into());
        assert!(!doc.dirty);

        doc.toggle_task(2);
        assert!(doc.dirty);
        assert_eq!(doc.text, "- [x] todo");

        doc.toggle_task(2);
        assert!(!doc.dirty);
        assert_eq!(doc.text, "- [ ] todo");

        doc.set_line_ending(LineEnding::CrLf);
        assert!(doc.dirty);
        doc.set_line_ending(LineEnding::Lf);
        assert!(!doc.dirty);

        doc.set_encoding(TextEncoding::Utf8, true);
        assert!(doc.dirty);
        doc.set_encoding(TextEncoding::Utf8, false);
        assert!(!doc.dirty);

        let mut imported = Document::from_imported("导入".into(), "body".into(), None);
        assert!(imported.dirty);
        imported.text = "body".into();
        imported.refresh_dirty();
        assert!(imported.dirty);

        let mut recovered = Document::from_recovered(
            Some(PathBuf::from("r.md")),
            None,
            "recovered".into(),
            TextEncoding::Utf8,
            false,
            LineEnding::Lf,
            None,
        );
        assert!(recovered.dirty);
        recovered.refresh_dirty();
        assert!(recovered.dirty);

        doc.mark_dirty_unmatched();
        assert!(doc.dirty);
        doc.refresh_dirty();
        assert!(doc.dirty);
    }

    #[test]
    fn parse_cache_is_synced_with_detects_debounce_mismatch() {
        let ctx = egui::Context::default();
        let opts = ParseOptions {
            sup_sub: false,
            front_matter: false,
            math: true,
        };
        let mut doc = Document::from_file(PathBuf::from("debounce.md"), "# 标题\n\n正文\n".into());
        assert!(!doc.parsed.is_synced_with(doc.version));

        let immediate_cfg = ParseConfig {
            theme: ThemeId::ZenHorizon,
            font_size: 16.0,
            line_height: 1.6,
            para_spacing: 0.75,
            opts: &opts,
            immediate: true,
        };
        doc.ensure_parsed(&ctx, &immediate_cfg);
        assert!(doc.parsed.is_synced_with(doc.version));

        // 模拟编辑后处于 200ms 防抖期，非 immediate 解析不会提前覆盖缓存版本号
        doc.text.push_str("新增内容\n");
        doc.bump_version();
        let debounced_cfg = ParseConfig {
            immediate: false,
            ..immediate_cfg
        };
        doc.ensure_parsed(&ctx, &debounced_cfg);
        assert!(!doc.parsed.is_synced_with(doc.version));

        doc.ensure_parsed(&ctx, &immediate_cfg);
        assert!(doc.parsed.is_synced_with(doc.version));
    }
}
