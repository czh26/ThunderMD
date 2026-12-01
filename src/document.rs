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
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

static NEXT_UID: AtomicU64 = AtomicU64::new(1);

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
    pub view_before_source: Option<ViewMode>,
}

impl Document {
    pub fn ensure_parsed(&mut self, ctx: &egui::Context, cfg: &ParseConfig<'_>) {
        self.parsed.ensure_parsed(ctx, &self.text, self.version, cfg, self.last_edit_at);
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
        doc
    }

    pub fn from_decoded(path: PathBuf, decoded: DecodedText) -> Self {
        let mut doc = Self::new_empty();
        doc.text = decoded.text;
        doc.path = Some(path);
        doc.encoding = decoded.encoding;
        doc.has_bom = decoded.has_bom;
        doc.line_ending = decoded.line_ending;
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
        doc.dirty = true;
        doc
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
            self.dirty = true;
        }
    }

    #[allow(dead_code)]
    pub fn set_line_ending(&mut self, line_ending: LineEnding) {
        if self.line_ending != line_ending {
            self.line_ending = line_ending;
            self.dirty = true;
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
            self.dirty = true;
            self.bump_version();
        }
    }
}
