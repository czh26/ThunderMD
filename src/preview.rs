//! 预览渲染：把 markdown::Doc 画到 egui 上。
//!
//! - 只渲染视口附近的顶层块（其余用上一帧测得的高度占位），大文档也能流畅滚动
//! - 链接 / 脚注 / 目录可点击，任务列表复选框可直接勾选（会回写源码）

use crate::html_inline::MediaKind;
use crate::markdown::{self, Block, Chunk, Doc, Inline, Rich, Target, Theme, bold_family};
use crate::media::{self, MediaCard};
use crate::theme::{self, ThemeId};
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Galley, Rect, RichText, Sense, Stroke, StrokeKind,
    UiBuilder, pos2, text::CCursor, vec2,
};
use pulldown_cmark::{Alignment, BlockQuoteKind};
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct Actions {
    /// 点击了任务复选框：源码中 '[' 的字节偏移
    pub toggle_task: Option<usize>,
    /// 点击了指向本地 .md 文件的链接
    pub open_file: Option<PathBuf>,
}

#[derive(Default)]
pub struct PreviewOutput {
    pub actions: Actions,
    pub scroll_y: f32,
    pub max_scroll_y: f32,
    pub user_scrolled: bool,
    pub scroll_moved: bool,
    pub programmatic_applied: bool,
    pub had_pending_nav: bool,
    pub layout_changed: bool,
}

#[derive(Clone, Copy, Default)]
pub struct PreviewOptions<'a> {
    pub base_dir: Option<&'a Path>,
    pub code_line_numbers: bool,
    pub max_content_width: f32,
    pub allow_local_open: bool,
    pub pending_images: Option<&'a [PathBuf]>,
    /// 预览模式查找当前命中时高亮的顶层块索引
    pub highlight_block: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct PreviewStyleKey {
    theme_id: ThemeId,
    font_size_bits: u32,
    line_height_bits: u32,
    para_spacing_bits: u32,
    code_line_numbers: bool,
    ppp_bits: u32,
    font_gen: u64,
}

#[derive(Default)]
pub struct PreviewState {
    doc_key: u64,
    has_layout: bool,
    style_key: PreviewStyleKey,
    heights_width: f32,
    block_hashes: Vec<u64>,
    mermaid_start_per_block: Vec<usize>,
    mermaid_cards: Vec<(u64, usize)>,
    collapsible_blocks: Vec<usize>,
    heights: Vec<Option<f32>>,
    cum_heights: Vec<f32>,
    height_by_hash: HashMap<u64, f32>,
    scroll_to: Option<String>,
    scroll_to_block: Option<usize>,
    last_scroll_y: f32,
    last_max_scroll_y: f32,
    pub top_block_idx: usize,
}

fn hash_layout_job(job: &egui::text::LayoutJob, h: &mut DefaultHasher) {
    job.text.hash(h);
    job.sections.len().hash(h);
    for s in &job.sections {
        s.byte_range.start.0.hash(h);
        s.byte_range.end.0.hash(h);
        s.leading_space.to_bits().hash(h);
        s.format.font_id.size.to_bits().hash(h);
        s.format.font_id.family.hash(h);
        s.format.italics.hash(h);
        s.format.line_height.map(f32::to_bits).hash(h);
    }
}

fn hash_inline(inl: &Inline, h: &mut DefaultHasher) {
    inl.chunks.len().hash(h);
    for ch in &inl.chunks {
        match ch {
            Chunk::Text(rich) => {
                0u8.hash(h);
                hash_layout_job(&rich.job, h);
            }
            Chunk::Image {
                url,
                alt,
                title,
                width,
                height,
                link,
            } => {
                1u8.hash(h);
                url.hash(h);
                alt.hash(h);
                title.hash(h);
                width.map(f32::to_bits).hash(h);
                height.map(f32::to_bits).hash(h);
                link.is_some().hash(h);
            }
            Chunk::Media(card) => {
                2u8.hash(h);
                hash_media_card(card, h);
            }
            Chunk::DisplayMath(expr) => {
                3u8.hash(h);
                expr.hash(h);
            }
        }
    }
}

fn hash_media_card(card: &MediaCard, h: &mut DefaultHasher) {
    match card.kind {
        MediaKind::Video => 0u8.hash(h),
        MediaKind::Audio => 1u8.hash(h),
    }
    card.url.hash(h);
    card.title.hash(h);
    card.poster.hash(h);
}

fn hash_block_inner(block: &Block, doc: &Doc, h: &mut DefaultHasher) {
    match block {
        Block::Heading { level, inline, anchor } => {
            0u8.hash(h);
            level.hash(h);
            anchor.hash(h);
            hash_inline(inline, h);
        }
        Block::Paragraph(inline) => {
            1u8.hash(h);
            hash_inline(inline, h);
        }
        Block::Code { lang, code } => {
            2u8.hash(h);
            lang.hash(h);
            code.hash(h);
        }
        Block::Quote { kind, blocks } => {
            3u8.hash(h);
            kind.map(|k| match k {
                BlockQuoteKind::Note => 0u8,
                BlockQuoteKind::Tip => 1u8,
                BlockQuoteKind::Important => 2u8,
                BlockQuoteKind::Warning => 3u8,
                BlockQuoteKind::Caution => 4u8,
            })
            .hash(h);
            blocks.len().hash(h);
            for (i, b) in blocks.iter().enumerate() {
                (i == 0).hash(h);
                hash_block_inner(b, doc, h);
            }
        }
        Block::List { start, items } => {
            4u8.hash(h);
            start.hash(h);
            items.len().hash(h);
            for item in items {
                // 故意忽略源码字节偏移 off：前文增删不会影响后文任务项的渲染高度
                item.task.map(|(checked, _off)| checked).hash(h);
                item.blocks.len().hash(h);
                for (i, b) in item.blocks.iter().enumerate() {
                    (i == 0).hash(h);
                    hash_block_inner(b, doc, h);
                }
            }
        }
        Block::Rule => 5u8.hash(h),
        Block::Table { aligns, head, rows } => {
            6u8.hash(h);
            aligns.len().hash(h);
            for a in aligns {
                match a {
                    Alignment::None => 0u8,
                    Alignment::Left => 1u8,
                    Alignment::Center => 2u8,
                    Alignment::Right => 3u8,
                }
                .hash(h);
            }
            head.len().hash(h);
            for cell in head {
                hash_inline(cell, h);
            }
            rows.len().hash(h);
            for row in rows {
                row.len().hash(h);
                for cell in row {
                    hash_inline(cell, h);
                }
            }
        }
        Block::FrontMatter(job) => {
            7u8.hash(h);
            hash_layout_job(job, h);
        }
        Block::Toc => {
            8u8.hash(h);
            doc.headings.len().hash(h);
            for hd in &doc.headings {
                hd.level.hash(h);
                hd.text.hash(h);
                hd.anchor.hash(h);
            }
        }
        Block::Details {
            id,
            summary,
            default_open,
            blocks,
        } => {
            9u8.hash(h);
            id.hash(h);
            summary.hash(h);
            default_open.hash(h);
            blocks.len().hash(h);
            for (i, b) in blocks.iter().enumerate() {
                (i == 0).hash(h);
                hash_block_inner(b, doc, h);
            }
        }
        Block::Aligned { align, blocks } => {
            10u8.hash(h);
            match align {
                Align::Min => 0u8,
                Align::Center => 1u8,
                Align::Max => 2u8,
            }
            .hash(h);
            blocks.len().hash(h);
            for (i, b) in blocks.iter().enumerate() {
                (i == 0).hash(h);
                hash_block_inner(b, doc, h);
            }
        }
        Block::Media(card) => {
            11u8.hash(h);
            hash_media_card(card, h);
        }
        Block::DisplayMath(expr) => {
            12u8.hash(h);
            expr.hash(h);
        }
    }
}

fn hash_block(block: &Block, doc: &Doc, is_first: bool) -> u64 {
    let mut h = DefaultHasher::new();
    is_first.hash(&mut h);
    hash_block_inner(block, doc, &mut h);
    h.finish()
}

fn hash_str(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn mermaid_card_id(uid: u64, code_hash: u64, occ: usize) -> egui::Id {
    egui::Id::unique(("mermaid_card_v2", uid, code_hash, occ))
}

fn details_card_id(uid: u64, id: usize, default_open: bool) -> egui::Id {
    egui::Id::unique(("details", uid, id, default_open))
}

fn collect_mermaid_cards_in_block(block: &Block, counts: &mut HashMap<u64, usize>, out: &mut Vec<(u64, usize)>) {
    match block {
        Block::Code { lang, code } if lang.eq_ignore_ascii_case("mermaid") => {
            let code_hash = hash_str(code);
            let occ = counts.entry(code_hash).or_insert(0);
            out.push((code_hash, *occ));
            *occ += 1;
        }
        Block::Quote { blocks, .. } | Block::Details { blocks, .. } | Block::Aligned { blocks, .. } => {
            for b in blocks {
                collect_mermaid_cards_in_block(b, counts, out);
            }
        }
        Block::List { items, .. } => {
            for item in items {
                for b in &item.blocks {
                    collect_mermaid_cards_in_block(b, counts, out);
                }
            }
        }
        _ => {}
    }
}

fn count_mermaid_in_blocks(blocks: &[Block]) -> usize {
    fn one(b: &Block) -> usize {
        match b {
            Block::Code { lang, .. } if lang.eq_ignore_ascii_case("mermaid") => 1,
            Block::Quote { blocks, .. } | Block::Details { blocks, .. } | Block::Aligned { blocks, .. } => {
                count_mermaid_in_blocks(blocks)
            }
            Block::List { items, .. } => items.iter().map(|it| count_mermaid_in_blocks(&it.blocks)).sum(),
            _ => 0,
        }
    }
    blocks.iter().map(one).sum()
}

fn has_collapsible(block: &Block) -> bool {
    match block {
        Block::Code { lang, .. } => lang.eq_ignore_ascii_case("mermaid"),
        Block::Details { .. } => true,
        Block::Quote { blocks, .. } | Block::Aligned { blocks, .. } => blocks.iter().any(has_collapsible),
        Block::List { items, .. } => items.iter().any(|it| it.blocks.iter().any(has_collapsible)),
        _ => false,
    }
}

fn hash_collapse_states(
    ctx: &egui::Context,
    uid: u64,
    block: &Block,
    mermaid_slice: &[(u64, usize)],
    mermaid_cursor: &mut usize,
    h: &mut DefaultHasher,
) {
    match block {
        Block::Code { lang, .. } if lang.eq_ignore_ascii_case("mermaid") => {
            if let Some(&(code_hash, occ)) = mermaid_slice.get(*mermaid_cursor) {
                *mermaid_cursor += 1;
                let id = mermaid_card_id(uid, code_hash, occ);
                let open = egui::collapsing_header::CollapsingState::load_with_default_open(ctx, id, true).is_open();
                open.hash(h);
            }
        }
        Block::Details {
            id,
            default_open,
            blocks,
            ..
        } => {
            let sid = details_card_id(uid, *id, *default_open);
            let open =
                egui::collapsing_header::CollapsingState::load_with_default_open(ctx, sid, *default_open).is_open();
            open.hash(h);
            for b in blocks {
                hash_collapse_states(ctx, uid, b, mermaid_slice, mermaid_cursor, h);
            }
        }
        Block::Quote { blocks, .. } | Block::Aligned { blocks, .. } => {
            for b in blocks {
                hash_collapse_states(ctx, uid, b, mermaid_slice, mermaid_cursor, h);
            }
        }
        Block::List { items, .. } => {
            for item in items {
                for b in &item.blocks {
                    hash_collapse_states(ctx, uid, b, mermaid_slice, mermaid_cursor, h);
                }
            }
        }
        _ => {}
    }
}

fn effective_block_hash(
    ctx: &egui::Context,
    uid: u64,
    block: &Block,
    doc: &Doc,
    is_first: bool,
    mermaid_slice: &[(u64, usize)],
) -> u64 {
    let base = hash_block(block, doc, is_first);
    if mermaid_slice.is_empty() && !has_collapsible(block) {
        return base;
    }
    let mut h = DefaultHasher::new();
    base.hash(&mut h);
    let mut cursor = 0usize;
    hash_collapse_states(ctx, uid, block, mermaid_slice, &mut cursor, &mut h);
    h.finish()
}

fn rebuild_block_metadata(
    doc: &Doc,
    mermaid_start_per_block: &mut Vec<usize>,
    mermaid_cards: &mut Vec<(u64, usize)>,
    collapsible_blocks: &mut Vec<usize>,
) {
    mermaid_start_per_block.clear();
    mermaid_cards.clear();
    collapsible_blocks.clear();
    mermaid_start_per_block.reserve(doc.blocks.len() + 1);
    let mut counts = HashMap::new();
    for (i, b) in doc.blocks.iter().enumerate() {
        mermaid_start_per_block.push(mermaid_cards.len());
        collect_mermaid_cards_in_block(b, &mut counts, mermaid_cards);
        if has_collapsible(b) {
            collapsible_blocks.push(i);
        }
    }
    mermaid_start_per_block.push(mermaid_cards.len());
}

struct Rcx<'a> {
    th: &'a Theme,
    doc: &'a Doc,
    doc_uid: u64,
    block_idx: usize,
    scroll_sub_idx: usize,
    mermaid_cards: &'a [(u64, usize)],
    mermaid_cursor: usize,
    scroll_to: &'a mut Option<String>,
    nav: &'a mut Option<String>,
    actions: &'a mut Actions,
    base_dir: Option<&'a Path>,
    list_depth: usize,
    code_line_numbers: bool,
    align: Option<Align>,
    allow_local_open: bool,
    pending_images: Option<&'a [PathBuf]>,
}

impl Rcx<'_> {
    fn next_scroll_id(&mut self, kind: &'static str) -> (&'static str, u64, usize, usize) {
        let sub = self.scroll_sub_idx;
        self.scroll_sub_idx += 1;
        (kind, self.doc_uid, self.block_idx, sub)
    }

    fn next_mermaid_card_id(&mut self, code: &str) -> egui::Id {
        if let Some(&(code_hash, occ)) = self.mermaid_cards.get(self.mermaid_cursor) {
            self.mermaid_cursor += 1;
            mermaid_card_id(self.doc_uid, code_hash, occ)
        } else {
            let sub = self.scroll_sub_idx;
            self.scroll_sub_idx += 1;
            egui::Id::unique((
                "mermaid_card_fallback",
                self.doc_uid,
                self.block_idx,
                sub,
                hash_str(code),
            ))
        }
    }

    fn check_scroll(&mut self, ui: &egui::Ui, anchor: &str, rect: Rect) {
        if rect.is_positive() && self.scroll_to.as_deref() == Some(anchor) {
            ui.scroll_to_rect(rect, Some(Align::TOP));
            *self.scroll_to = None;
        }
    }

    fn resolve_anchor(&self, a: &str) -> String {
        let slug = markdown::slugify(a);
        self.doc
            .headings
            .iter()
            .find(|h| h.anchor == a || h.anchor == slug || h.text == a)
            .map(|h| h.anchor.clone())
            .unwrap_or_else(|| a.to_string())
    }

    fn is_external_url(u: &str) -> bool {
        u.starts_with("http://") || u.starts_with("https://") || u.starts_with("mailto:")
    }

    fn follow(&mut self, ui: &egui::Ui, target: &Target) {
        match target {
            Target::Anchor(a) => *self.nav = Some(self.resolve_anchor(a)),
            Target::Url(u) => {
                if Self::is_external_url(u) {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(u));
                } else if u.contains("://") {
                    if self.allow_local_open {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(u));
                    }
                } else if self.allow_local_open {
                    let path_part = u.split('#').next().unwrap_or("");
                    let p = resolve_path(&markdown::percent_decode(path_part), self.base_dir);
                    let is_md = p
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"));
                    if is_md {
                        self.actions.open_file = Some(p);
                    } else {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(file_uri(&p)));
                    }
                }
            }
        }
    }
}

pub fn resolve_path(p: &str, base: Option<&Path>) -> PathBuf {
    let path = Path::new(p);
    match base {
        Some(b) if path.is_relative() => b.join(path),
        _ => path.to_path_buf(),
    }
}

pub fn file_uri(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    if let Some(unc) = s.strip_prefix("//") {
        format!("file://{unc}")
    } else if s.starts_with('/') {
        format!("file://{s}")
    } else {
        format!("file:///{s}")
    }
}

impl PreviewState {
    pub fn scroll_to(&mut self, anchor: String) {
        self.scroll_to = Some(anchor);
    }

    pub fn scroll_to_block(&mut self, idx: usize) {
        self.scroll_to_block = Some(idx);
    }

    pub fn invalidate_heights(&mut self) {
        self.heights.clear();
        self.cum_heights.clear();
        self.height_by_hash.clear();
        self.mermaid_start_per_block.clear();
        self.mermaid_cards.clear();
        self.collapsible_blocks.clear();
        self.has_layout = false;
    }

    pub fn cum_heights(&self) -> &[f32] {
        &self.cum_heights
    }

    pub fn has_pending_nav(&self) -> bool {
        self.scroll_to.is_some() || self.scroll_to_block.is_some()
    }

    pub fn last_max_scroll_y(&self) -> f32 {
        self.last_max_scroll_y
    }

    pub fn can_precompute_sync(
        &self,
        ctx: &egui::Context,
        doc_key: u64,
        th: &Theme,
        code_line_numbers: bool,
        ppp: f32,
        block_count: usize,
    ) -> bool {
        self.has_layout
            && self.doc_key == doc_key
            && self.cum_heights.len() == block_count + 1
            && self.heights.len() == block_count
            && self.heights.iter().all(Option::is_some)
            && self.style_key.theme_id == th.theme_id
            && self.style_key.font_size_bits == th.size.to_bits()
            && self.style_key.line_height_bits == th.line_height_factor.to_bits()
            && self.style_key.para_spacing_bits == th.para_spacing.to_bits()
            && self.style_key.code_line_numbers == code_line_numbers
            && self.style_key.ppp_bits == ppp.to_bits()
            && self.style_key.font_gen == crate::fonts::font_generation_for(ctx)
    }

    #[cfg(test)]
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        uid: u64,
        doc: &Doc,
        th: &Theme,
        doc_key: u64,
        opts: PreviewOptions<'_>,
    ) -> Actions {
        self.ui_synced(ui, uid, doc, th, doc_key, opts, None).actions
    }

    #[allow(clippy::too_many_arguments)]
    pub fn ui_synced(
        &mut self,
        ui: &mut egui::Ui,
        uid: u64,
        doc: &Doc,
        th: &Theme,
        doc_key: u64,
        opts: PreviewOptions<'_>,
        sync_y: Option<f32>,
    ) -> PreviewOutput {
        let cur_style_key = PreviewStyleKey {
            theme_id: th.theme_id,
            font_size_bits: th.size.to_bits(),
            line_height_bits: th.line_height_factor.to_bits(),
            para_spacing_bits: th.para_spacing.to_bits(),
            code_line_numbers: opts.code_line_numbers,
            ppp_bits: ui.ctx().pixels_per_point().to_bits(),
            font_gen: crate::fonts::font_generation_for(ui.ctx()),
        };

        let ctx = ui.ctx().clone();
        let scroll_id = ui.make_persistent_id(("preview_scroll", uid));
        let avail_rect = ui.available_rect_before_wrap();
        let prev_state_y = egui::scroll_area::State::load(&ctx, scroll_id).map_or(0.0, |s| s.clamped_offset().y);
        let prev_max_y = self.last_max_scroll_y;
        let (wheel_over_preview, pointer_pressed_in_preview) = ctx.input(|i| {
            let hovered = i.pointer.latest_pos().is_some_and(|p| avail_rect.contains(p));
            let wheel = hovered && i.smooth_scroll_delta.y.abs() > 0.0;
            let pressed = hovered && i.pointer.primary_pressed();
            (wheel, pressed)
        });

        let Self {
            doc_key: cached_doc_key,
            has_layout,
            style_key,
            heights_width,
            block_hashes,
            mermaid_start_per_block,
            mermaid_cards,
            collapsible_blocks,
            heights,
            cum_heights,
            height_by_hash,
            scroll_to,
            scroll_to_block,
            last_scroll_y,
            last_max_scroll_y,
            top_block_idx,
        } = self;
        let mut actions = Actions::default();
        let mut nav: Option<String> = None;
        let had_pending_nav = scroll_to.is_some() || scroll_to_block.is_some();
        let force = had_pending_nav;
        let apply_sync_y = if !had_pending_nav && !wheel_over_preview {
            sync_y
        } else {
            None
        };
        let mut first_visible: Option<usize> = None;
        let mut layout_changed = false;

        let mut sa = egui::ScrollArea::vertical()
            .id_salt(("preview_scroll", uid))
            .auto_shrink(false);
        if let Some(y) = apply_sync_y {
            sa = sa.vertical_scroll_offset(y);
        }

        let sa_out = sa.show_viewport(ui, |ui, viewport| {
            let origin = ui.max_rect().top();
            egui::Frame::new()
                .inner_margin(egui::Margin {
                    left: 22,
                    right: 22,
                    top: 12,
                    bottom: 54,
                })
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                    let avail_w = ui.available_width();
                    let width = if opts.max_content_width > 0.0 {
                        avail_w.min(opts.max_content_width)
                    } else {
                        avail_w
                    };
                    let side_pad = ((avail_w - width) * 0.5).max(0.0);
                    ui.horizontal(|ui| {
                        if side_pad > 0.0 {
                            ui.add_space(side_pad);
                        }
                        ui.vertical(|ui| {
                            ui.set_width(width);
                            if !*has_layout || *style_key != cur_style_key || (width - *heights_width).abs() > 0.5 {
                                layout_changed = true;
                                height_by_hash.clear();
                                *style_key = cur_style_key;
                                *heights_width = width;
                                *has_layout = true;
                                rebuild_block_metadata(doc, mermaid_start_per_block, mermaid_cards, collapsible_blocks);
                                *block_hashes = doc
                                    .blocks
                                    .iter()
                                    .enumerate()
                                    .map(|(i, b)| {
                                        effective_block_hash(
                                            &ctx,
                                            uid,
                                            b,
                                            doc,
                                            i == 0,
                                            &mermaid_cards[mermaid_start_per_block[i]..mermaid_start_per_block[i + 1]],
                                        )
                                    })
                                    .collect();
                                *heights = vec![None; doc.blocks.len()];
                                *cached_doc_key = doc_key;
                            } else if *cached_doc_key != doc_key
                                || heights.len() != doc.blocks.len()
                                || block_hashes.len() != doc.blocks.len()
                                || mermaid_start_per_block.len() != doc.blocks.len() + 1
                            {
                                layout_changed = true;
                                rebuild_block_metadata(doc, mermaid_start_per_block, mermaid_cards, collapsible_blocks);
                                let new_hashes: Vec<u64> = doc
                                    .blocks
                                    .iter()
                                    .enumerate()
                                    .map(|(i, b)| {
                                        effective_block_hash(
                                            &ctx,
                                            uid,
                                            b,
                                            doc,
                                            i == 0,
                                            &mermaid_cards[mermaid_start_per_block[i]..mermaid_start_per_block[i + 1]],
                                        )
                                    })
                                    .collect();
                                let mut new_heights = Vec::with_capacity(new_hashes.len());
                                for &h in &new_hashes {
                                    new_heights.push(height_by_hash.get(&h).copied());
                                }
                                if height_by_hash.len() > new_hashes.len().saturating_mul(2).max(256) {
                                    let keep: HashSet<u64> = new_hashes.iter().copied().collect();
                                    height_by_hash.retain(|k, _| keep.contains(k));
                                }
                                *block_hashes = new_hashes;
                                *heights = new_heights;
                                *cached_doc_key = doc_key;
                            } else {
                                for &idx in collapsible_blocks.iter() {
                                    let slice =
                                        &mermaid_cards[mermaid_start_per_block[idx]..mermaid_start_per_block[idx + 1]];
                                    let cur_h = effective_block_hash(&ctx, uid, &doc.blocks[idx], doc, idx == 0, slice);
                                    if cur_h != block_hashes[idx] {
                                        block_hashes[idx] = cur_h;
                                        heights[idx] = height_by_hash.get(&cur_h).copied();
                                        layout_changed = true;
                                    }
                                }
                            }
                            let mut rcx = Rcx {
                                th,
                                doc,
                                doc_uid: uid,
                                block_idx: 0,
                                scroll_sub_idx: 0,
                                mermaid_cards: mermaid_cards.as_slice(),
                                mermaid_cursor: 0,
                                scroll_to,
                                nav: &mut nav,
                                actions: &mut actions,
                                base_dir: opts.base_dir,
                                list_depth: 0,
                                code_line_numbers: opts.code_line_numbers,
                                align: None,
                                allow_local_open: opts.allow_local_open,
                                pending_images: opts.pending_images,
                            };
                            for (i, block) in doc.blocks.iter().enumerate() {
                                let y = ui.cursor().top() - origin;
                                if !force
                                    && let Some(h) = heights[i]
                                    && (y + h < viewport.top() - 600.0 || y > viewport.bottom() + 600.0)
                                {
                                    ui.allocate_space(vec2(width, h));
                                    if first_visible.is_none() && y + h >= viewport.top() {
                                        first_visible = Some(i);
                                    }
                                    continue;
                                }
                                let start = ui.cursor().top();
                                rcx.block_idx = i;
                                rcx.scroll_sub_idx = 0;
                                rcx.mermaid_cursor = mermaid_start_per_block[i];
                                let bg_slot =
                                    (opts.highlight_block == Some(i)).then(|| ui.painter().add(egui::Shape::Noop));
                                render_block(ui, block, &mut rcx, i == 0);
                                let end = ui.cursor().top();
                                if let Some(slot) = bg_slot {
                                    let gap = if i == 0 { 0.0 } else { block_gap(block, th, 0) };
                                    let body_top = (start + gap - 4.0).max(start);
                                    let body_bot = (end + 4.0).max(body_top + 12.0);
                                    let hl_rect = Rect::from_min_max(
                                        pos2(ui.max_rect().left() - 8.0, body_top),
                                        pos2(ui.max_rect().right() + 8.0, body_bot),
                                    );
                                    let spec = theme::current(ui.ctx());
                                    let fill_alpha = if spec.is_dark { 0.42 } else { 0.30 };
                                    ui.painter().set(
                                        slot,
                                        egui::Shape::rect_filled(
                                            hl_rect,
                                            6.0,
                                            spec.editor.find_cur_bg.gamma_multiply(fill_alpha),
                                        ),
                                    );
                                    ui.painter().rect_stroke(
                                        hl_rect,
                                        6.0,
                                        Stroke::new(1.5, spec.accent.gamma_multiply(0.8)),
                                        StrokeKind::Inside,
                                    );
                                    ui.painter().rect_filled(
                                        Rect::from_min_size(
                                            pos2(hl_rect.left(), hl_rect.top() + 3.0),
                                            vec2(3.0, (hl_rect.height() - 6.0).max(4.0)),
                                        ),
                                        1.5,
                                        spec.accent,
                                    );
                                }
                                let measured = end - start;
                                if collapsible_blocks.binary_search(&i).is_ok() {
                                    let slice =
                                        &mermaid_cards[mermaid_start_per_block[i]..mermaid_start_per_block[i + 1]];
                                    let post_h = effective_block_hash(&ctx, uid, block, doc, i == 0, slice);
                                    if post_h != block_hashes[i] {
                                        block_hashes[i] = post_h;
                                        layout_changed = true;
                                    }
                                }
                                if heights[i].is_none_or(|old| (old - measured).abs() > 0.5) {
                                    layout_changed = true;
                                }
                                heights[i] = Some(measured);
                                height_by_hash.insert(block_hashes[i], measured);
                                if first_visible.is_none() && (end - origin) >= viewport.top() {
                                    first_visible = Some(i);
                                }
                                if *scroll_to_block == Some(i) {
                                    let rect =
                                        Rect::from_x_y_ranges(ui.max_rect().x_range(), start..=end.max(start + 1.0));
                                    ui.scroll_to_rect(rect, Some(Align::TOP));
                                    *scroll_to_block = None;
                                }
                            }
                            rcx.block_idx = doc.blocks.len();
                            rcx.scroll_sub_idx = 0;
                            render_footnotes(ui, &mut rcx);
                            // 完整渲染过一遍后，找不到的锚点 / 块直接丢弃
                            *rcx.scroll_to = None;
                            *scroll_to_block = None;
                        });
                    });
                });
        });

        let new_prev_y = sa_out.state.clamped_offset().y;
        let new_max_y = (sa_out.content_size.y - sa_out.inner_rect.height()).max(0.0);
        crate::scroll_sync::fill_cumulative_heights(
            heights,
            th.line_height(),
            crate::scroll_sync::PREVIEW_TOP_MARGIN,
            cum_heights,
        );

        if (new_prev_y - prev_state_y).abs() > 0.25 || apply_sync_y.is_some() {
            if let Some(pos) = crate::scroll_sync::block_pos_from_preview_y(new_prev_y, cum_heights) {
                *top_block_idx = pos.index;
            }
        } else if let Some(idx) = first_visible {
            *top_block_idx = idx;
        }

        let dragging_sb = ctx.dragged_id().is_some_and(|did| did == sa_out.id.with(1usize));
        let scroll_delta = (new_prev_y - *last_scroll_y).abs();
        let clamped_by_shrink = new_max_y < prev_max_y - 0.5 && (new_prev_y - new_max_y).abs() < 0.5;
        let scroll_moved = apply_sync_y.is_none() && scroll_delta > 0.25 && !clamped_by_shrink;
        let user_scrolled =
            wheel_over_preview || dragging_sb || had_pending_nav || (pointer_pressed_in_preview && scroll_moved);

        *last_scroll_y = new_prev_y;
        *last_max_scroll_y = new_max_y;

        if let Some(a) = nav {
            self.scroll_to = Some(a);
            ctx.request_repaint();
        }

        PreviewOutput {
            actions,
            scroll_y: new_prev_y,
            max_scroll_y: new_max_y,
            user_scrolled,
            scroll_moved,
            programmatic_applied: apply_sync_y.is_some(),
            had_pending_nav,
            layout_changed,
        }
    }
}

/// 在现有容器中直接渲染一份已解析的 `Doc`（不创建独立 ScrollArea），供语法说明书卡片复用主预览渲染逻辑。
pub fn render_doc_inline(
    ui: &mut egui::Ui,
    uid: u64,
    doc: &Doc,
    th: &Theme,
    opts: PreviewOptions<'_>,
    scroll_to: &mut Option<String>,
) {
    let mut actions = Actions::default();
    let mut nav: Option<String> = None;
    let mut mermaid_starts = Vec::new();
    let mut mermaid_cards = Vec::new();
    let mut collapsible = Vec::new();
    rebuild_block_metadata(doc, &mut mermaid_starts, &mut mermaid_cards, &mut collapsible);
    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
    let mut rcx = Rcx {
        th,
        doc,
        doc_uid: uid,
        block_idx: 0,
        scroll_sub_idx: 0,
        mermaid_cards: mermaid_cards.as_slice(),
        mermaid_cursor: 0,
        scroll_to,
        nav: &mut nav,
        actions: &mut actions,
        base_dir: opts.base_dir,
        list_depth: 0,
        code_line_numbers: opts.code_line_numbers,
        align: None,
        allow_local_open: opts.allow_local_open,
        pending_images: opts.pending_images,
    };
    for (i, b) in doc.blocks.iter().enumerate() {
        rcx.block_idx = i;
        rcx.scroll_sub_idx = 0;
        rcx.mermaid_cursor = mermaid_starts[i];
        render_block(ui, b, &mut rcx, i == 0);
    }
    rcx.block_idx = doc.blocks.len();
    rcx.scroll_sub_idx = 0;
    render_footnotes(ui, &mut rcx);
    *rcx.scroll_to = None;
    if let Some(a) = nav {
        *scroll_to = Some(a);
        ui.ctx().request_repaint();
    }
}

// ---------------------------------------------------------------- 块

fn render_blocks(ui: &mut egui::Ui, blocks: &[Block], rcx: &mut Rcx) {
    for (i, b) in blocks.iter().enumerate() {
        render_block(ui, b, rcx, i == 0);
    }
}

fn block_gap(block: &Block, th: &Theme, list_depth: usize) -> f32 {
    let size = th.size;
    match block {
        Block::Heading { level, .. } if *level <= 2 => size * (th.para_spacing + 0.55),
        Block::Heading { .. } => size * (th.para_spacing + 0.25),
        _ if list_depth > 0 => size * 0.35,
        _ => size * th.para_spacing,
    }
}

fn render_block(ui: &mut egui::Ui, block: &Block, rcx: &mut Rcx, first: bool) {
    let th = rcx.th;
    let size = th.size;
    if !first {
        ui.add_space(block_gap(block, th, rcx.list_depth));
    }

    match block {
        Block::Heading { level, inline, anchor } => {
            let r = render_inline(ui, inline, rcx);
            if *level <= 2 {
                ui.add_space(5.0);
                let full = ui.available_rect_before_wrap();
                ui.painter()
                    .hline(full.x_range(), full.top(), Stroke::new(1.0, th.border));
                ui.add_space(3.0);
            }
            rcx.check_scroll(ui, anchor, r);
        }
        Block::Paragraph(inline) => {
            render_inline(ui, inline, rcx);
        }
        Block::Code { lang, code } => {
            if lang.eq_ignore_ascii_case("mermaid") {
                let state_id = rcx.next_mermaid_card_id(code);
                render_mermaid_card(ui, code, rcx.th, state_id);
            } else {
                let scroll_id = rcx.next_scroll_id("code_scroll");
                render_code(ui, lang, code, rcx.th, rcx.code_line_numbers, scroll_id);
            }
        }
        Block::Quote { kind, blocks } => {
            let (bar, title_col, title) = match kind {
                Some(k) => {
                    let c = th.alerts.color_of(*k);
                    let (icon, name) = alert_meta(*k);
                    let tcol = match (th.theme_id, *k) {
                        (ThemeId::ZenHorizon, BlockQuoteKind::Tip) => th.theme_id.spec().secondary_accent,
                        (ThemeId::ScarletStreak, BlockQuoteKind::Tip) => th.alerts.warning,
                        _ => c,
                    };
                    (c, tcol, Some((icon, name)))
                }
                None => (th.border, th.border, None),
            };
            let fill = if kind.is_some() {
                th.callout_bg
            } else {
                Color32::TRANSPARENT
            };
            let stroke = if kind.is_some() && matches!(th.theme_id, ThemeId::CarbonGold | ThemeId::TitaniumGlass) {
                Stroke::new(1.0, th.border)
            } else {
                Stroke::NONE
            };
            let resp = egui::Frame::new()
                .fill(fill)
                .stroke(stroke)
                .corner_radius(if kind.is_some() { 8 } else { 0 })
                .inner_margin(egui::Margin {
                    left: 16,
                    right: 12,
                    top: 8,
                    bottom: 8,
                })
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if let Some((icon, name)) = title {
                        ui.label(
                            RichText::new(format!("{icon}  {name}"))
                                .font(FontId::new(size, bold_family()))
                                .color(title_col),
                        );
                        ui.add_space(size * 0.4);
                    }
                    render_blocks(ui, blocks, rcx);
                })
                .response;
            let r = resp.rect;
            let bar_rad = if kind.is_some() {
                CornerRadius {
                    nw: 8,
                    sw: 8,
                    ne: 0,
                    se: 0,
                }
            } else {
                CornerRadius::same(2)
            };
            ui.painter().rect_filled(
                Rect::from_min_max(r.left_top(), pos2(r.left() + 4.0, r.bottom())),
                bar_rad,
                bar,
            );
        }
        Block::List { start, items } => render_list(ui, *start, items, rcx),
        Block::Rule => {
            ui.add_space(size * 0.3);
            let full = ui.available_rect_before_wrap();
            ui.painter()
                .hline(full.x_range(), full.top(), Stroke::new(2.0, th.border));
            ui.add_space(size * 0.3 + 2.0);
        }
        Block::Table { aligns, head, rows } => render_table(ui, aligns, head, rows, rcx),
        Block::FrontMatter(job) => {
            egui::Frame::new()
                .fill(th.panel_bg)
                .stroke(Stroke::new(1.0, th.border))
                .corner_radius(6)
                .inner_margin(egui::Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("Front Matter").size(size * 0.75).color(th.weak));
                    ui.add_space(4.0);
                    let mut job = (**job).clone();
                    job.wrap.max_width = ui.available_width();
                    ui.add(egui::Label::new(job).selectable(true));
                });
        }
        Block::Toc => render_toc(ui, rcx),
        Block::Details {
            id,
            summary,
            default_open,
            blocks,
        } => {
            render_details(ui, *id, summary, *default_open, blocks, rcx);
        }
        Block::Aligned { align, blocks } => {
            let prev = rcx.align;
            rcx.align = Some(*align);
            ui.with_layout(egui::Layout::top_down(*align), |ui| {
                ui.set_width(ui.available_width());
                render_blocks(ui, blocks, rcx);
            });
            rcx.align = prev;
        }
        Block::Media(card) => {
            media::render_card_opts(ui, card, th, rcx.base_dir, rcx.allow_local_open);
        }
        Block::DisplayMath(expr) => {
            render_math_block(ui, expr, th);
        }
    }
}

fn render_mermaid_card(ui: &mut egui::Ui, code: &str, th: &Theme, state_id: egui::Id) {
    let size = th.size;
    let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), state_id, true);

    egui::Frame::new()
        .fill(th.panel_bg)
        .stroke(Stroke::new(1.0, th.border))
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let arrow = if state.is_open() { "▾" } else { "▸" };
            let hdr_rect = ui
                .horizontal(|ui| {
                    ui.set_width(ui.available_width());
                    ui.add(egui::Label::new(RichText::new(arrow).size(size * 0.95).color(th.weak)).selectable(false));
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new("Mermaid 图表（导出 HTML 后渲染）")
                                .font(FontId::new(size * 0.95, bold_family()))
                                .color(th.heading),
                        )
                        .selectable(false),
                    );
                })
                .response
                .rect;
            let hdr_resp = ui.interact(hdr_rect, state_id.with("hdr"), Sense::click());
            if hdr_resp.hovered() {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            if hdr_resp.clicked() {
                state.toggle(ui);
                state.store(ui.ctx());
                ui.ctx().request_repaint();
            }
            if state.is_open() {
                ui.add_space(size * 0.45);
                let full = ui.available_rect_before_wrap();
                ui.painter().hline(
                    full.x_range(),
                    full.top(),
                    Stroke::new(1.0, th.border.gamma_multiply(0.6)),
                );
                ui.add_space(size * 0.45);
                let code_size = size * 0.86;
                let line_h = size * 1.42;
                let mut job = egui::text::LayoutJob::simple(
                    code.to_string(),
                    FontId::monospace(code_size),
                    th.text,
                    f32::INFINITY,
                );
                for s in &mut job.sections {
                    s.format.line_height = Some(line_h);
                }
                let galley = ui.fonts_mut(|f| f.layout_job(job));
                ui.scope(|ui| {
                    let needs_scroll = galley.size().x > ui.available_width() + 0.5;
                    let vis = theme::configure_horizontal_scroll(ui, needs_scroll);
                    egui::ScrollArea::horizontal()
                        .id_salt(("mermaid_code_scroll", state_id))
                        .scroll_bar_visibility(vis)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.add(egui::Label::new(galley).selectable(true));
                        });
                });
            }
        });
}

fn render_math_block(ui: &mut egui::Ui, expr: &str, th: &Theme) -> Rect {
    let math_size = th.size * 1.12;
    let line_h = th.size * 1.55;
    let mut job = egui::text::LayoutJob::default();
    job.append(
        expr.trim(),
        0.0,
        egui::TextFormat {
            font_id: FontId::new(math_size, egui::FontFamily::Name("math".into())),
            color: th.math_fg,
            italics: true,
            line_height: Some(line_h),
            ..Default::default()
        },
    );
    job.halign = Align::Center;
    egui::Frame::new()
        .fill(th.math_block_bg)
        .stroke(Stroke::new(1.0, th.math_block_border))
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            job.wrap.max_width = ui.available_width();
            ui.vertical_centered(|ui| {
                ui.add(egui::Label::new(job).selectable(true));
            });
        })
        .response
        .rect
}

fn render_details(ui: &mut egui::Ui, id: usize, summary: &str, default_open: bool, blocks: &[Block], rcx: &mut Rcx) {
    let th = rcx.th;
    let size = th.size;
    let state_id = egui::Id::unique(("details", rcx.doc_uid, id, default_open));
    let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), state_id, default_open);
    let summary_text = if summary.trim().is_empty() {
        "详细信息"
    } else {
        summary.trim()
    };

    egui::Frame::new()
        .fill(th.panel_bg.gamma_multiply(0.55))
        .stroke(Stroke::new(1.0, th.border))
        .corner_radius(6)
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let arrow = if state.is_open() { "▾" } else { "▸" };
            let hdr_resp = ui
                .horizontal(|ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new(arrow).size(size * 0.95).color(th.weak));
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(summary_text)
                            .font(FontId::new(size, bold_family()))
                            .color(th.heading),
                    );
                })
                .response
                .interact(Sense::click());
            if hdr_resp.hovered() {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            if hdr_resp.clicked() {
                state.toggle(ui);
                state.store(ui.ctx());
                ui.ctx().request_repaint();
            }
            if state.is_open() && !blocks.is_empty() {
                ui.add_space(size * 0.45);
                let full = ui.available_rect_before_wrap();
                ui.painter().hline(
                    full.x_range(),
                    full.top(),
                    Stroke::new(1.0, th.border.gamma_multiply(0.6)),
                );
                ui.add_space(size * 0.45);
                render_blocks(ui, blocks, rcx);
            } else if !blocks.is_empty() {
                rcx.mermaid_cursor += count_mermaid_in_blocks(blocks);
            }
        });
}

pub fn alert_meta(k: BlockQuoteKind) -> (&'static str, &'static str) {
    match k {
        BlockQuoteKind::Note => ("ℹ", "备注 Note"),
        BlockQuoteKind::Tip => ("💡", "提示 Tip"),
        BlockQuoteKind::Important => ("❗", "重要 Important"),
        BlockQuoteKind::Warning => ("⚠", "警告 Warning"),
        BlockQuoteKind::Caution => ("⛔", "注意 Caution"),
    }
}

pub fn is_supported_highlight_lang(lang: &str) -> bool {
    crate::code_highlight::is_supported_lang(lang)
}

fn render_code(
    ui: &mut egui::Ui,
    lang: &str,
    code: &str,
    th: &Theme,
    line_numbers: bool,
    scroll_id: (&'static str, u64, usize, usize),
) {
    let spec = th.theme_id.spec();
    let code_size = th.size * 0.88;
    let line_h = th.size * 1.45;
    let font_id = FontId::monospace(code_size);
    let mut job = if is_supported_highlight_lang(lang) {
        let theme = spec.code.to_code_theme(code_size);
        crate::code_highlight::highlight(&theme, code, lang)
    } else {
        egui::text::LayoutJob::simple(code.to_string(), font_id.clone(), th.text, f32::INFINITY)
    };
    for s in &mut job.sections {
        s.format.line_height = Some(line_h);
    }
    job.wrap.max_width = f32::INFINITY;
    job.halign = Align::LEFT;
    let code_galley = ui.fonts_mut(|f| f.layout_job(job));

    let resp = egui::Frame::new()
        .fill(th.code_bg)
        .stroke(Stroke::new(1.0, th.code_border))
        .corner_radius(8)
        .inner_margin(egui::Margin {
            left: 14,
            right: 14,
            top: 12,
            bottom: 12,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let show_code_scroll = |ui: &mut egui::Ui| {
                ui.scope(|ui| {
                    let needs_scroll = code_galley.size().x > ui.available_width() + 0.5;
                    let vis = theme::configure_horizontal_scroll(ui, needs_scroll);
                    egui::ScrollArea::horizontal()
                        .id_salt(scroll_id)
                        .scroll_bar_visibility(vis)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.add(egui::Label::new(code_galley).selectable(true));
                        });
                });
            };
            if line_numbers {
                let n_lines = code.split('\n').count().max(1);
                let digits = n_lines.to_string().len().max(2);
                let nums: String = (1..=n_lines)
                    .map(|n| format!("{n:>digits$}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                let mut num_job = egui::text::LayoutJob::simple(nums, font_id, th.weak, f32::INFINITY);
                for s in &mut num_job.sections {
                    s.format.line_height = Some(line_h);
                }
                ui.horizontal_top(|ui| {
                    ui.add(egui::Label::new(num_job).selectable(false));
                    ui.add_space(8.0);
                    let x = ui.cursor().left();
                    let top = ui.cursor().top();
                    let h = n_lines as f32 * line_h;
                    ui.painter().vline(x, top..=(top + h), Stroke::new(1.0, th.border));
                    ui.add_space(10.0);
                    show_code_scroll(ui);
                });
            } else {
                show_code_scroll(ui);
            }
        })
        .response;

    let r = resp.rect;
    let btn = Rect::from_min_size(pos2(r.right() - 30.0, r.top() + 5.0), vec2(24.0, 22.0));
    let id = ui.scope_id().with(("copy", scroll_id));
    let b = ui.interact(btn, id, Sense::click());
    if b.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let copied_at: Option<Instant> = ui.ctx().data(|d| d.get_temp(id));
    let copied = copied_at.is_some_and(|t| t.elapsed() < Duration::from_millis(1500));
    if copied {
        ui.ctx().request_repaint_after(Duration::from_millis(300));
    }

    if copied {
        ui.painter().text(
            btn.center(),
            Align2::CENTER_CENTER,
            "✓",
            FontId::proportional(th.size * 0.9),
            spec.semantic.success,
        );
    } else {
        let hovered = b.hovered() || resp.hovered() || ui.rect_contains_pointer(r);
        let color = if b.hovered() {
            th.text
        } else if hovered {
            th.weak
        } else {
            th.weak.gamma_multiply(0.70)
        };
        theme::paint_copy_icon(ui.painter(), btn.center(), 13.0, color);
    }
    if !lang.is_empty() && (b.hovered() || resp.hovered() || ui.rect_contains_pointer(r)) {
        ui.painter().text(
            pos2(btn.left() - 5.0, r.top() + 8.0),
            Align2::RIGHT_TOP,
            lang,
            FontId::proportional(th.size * 0.72),
            th.weak,
        );
    }
    if b.on_hover_text(if copied { "已复制" } else { "复制代码" }).clicked() {
        ui.ctx().copy_text(code.to_string());
        ui.ctx().data_mut(|d| d.insert_temp(id, Instant::now()));
        ui.ctx().request_repaint_after(Duration::from_millis(1550));
    }
}

fn render_list(ui: &mut egui::Ui, start: Option<u64>, items: &[markdown::Item], rcx: &mut Rcx) {
    let th = rcx.th;
    let size = th.size;
    rcx.list_depth += 1;
    let depth = rcx.list_depth;
    let marker_w = if start.is_some() { size * 2.0 } else { size * 1.5 };
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            ui.add_space(size * 0.3);
        }
        ui.horizontal_top(|ui| {
            let line_h = th.line_height();
            let sense = if item.task.is_some() && rcx.allow_local_open {
                Sense::click()
            } else {
                Sense::hover()
            };
            let (rect, resp) = ui.allocate_exact_size(vec2(marker_w, line_h), sense);
            let painter = ui.painter().clone();
            let cy = rect.center().y;
            match (item.task, start) {
                (Some((checked, off)), _) => {
                    let bx = Rect::from_center_size(pos2(rect.left() + size * 0.55, cy), vec2(size * 0.9, size * 0.9));
                    if checked {
                        painter.rect_filled(bx, 3, th.accent);
                        let p = |x: f32, y: f32| pos2(bx.left() + bx.width() * x, bx.top() + bx.height() * y);
                        painter.line(
                            vec![p(0.22, 0.52), p(0.42, 0.72), p(0.78, 0.30)],
                            Stroke::new(2.0, th.on_accent),
                        );
                    } else {
                        let stroke = if resp.hovered() && rcx.allow_local_open {
                            th.accent
                        } else {
                            th.weak
                        };
                        painter.rect_stroke(bx, 3, Stroke::new(1.5, stroke), StrokeKind::Inside);
                    }
                    if rcx.allow_local_open {
                        if resp.hovered() {
                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                        }
                        if resp.clicked() {
                            rcx.actions.toggle_task = Some(off);
                        }
                    }
                }
                (None, Some(s)) => {
                    painter.text(
                        pos2(rect.right() - size * 0.4, cy),
                        Align2::RIGHT_CENTER,
                        format!("{}.", s + i as u64),
                        FontId::proportional(size),
                        th.text,
                    );
                }
                (None, None) => {
                    let c = pos2(rect.left() + size * 0.6, cy);
                    let r = size * 0.18;
                    match depth {
                        1 => {
                            painter.circle_filled(c, r, th.text);
                        }
                        2 => {
                            painter.circle_stroke(c, r, Stroke::new(1.2, th.text));
                        }
                        _ => {
                            painter.rect_filled(Rect::from_center_size(c, vec2(r * 1.8, r * 1.8)), 0, th.text);
                        }
                    }
                }
            }
            ui.vertical(|ui| render_blocks(ui, &item.blocks, rcx));
        });
    }
    rcx.list_depth -= 1;
}

fn layout_rich(ui: &egui::Ui, rich: &Rich, width: f32, halign: Option<Align>) -> Arc<Galley> {
    let mut job = (*rich.job).clone();
    job.wrap.max_width = width;
    if let Some(a) = halign {
        job.halign = a;
    }
    ui.fonts_mut(|f| f.layout_job(job))
}

/// 显示一个已排版的段落，并处理链接悬停 / 点击
fn show_galley(ui: &mut egui::Ui, galley: Arc<Galley>, rich: &Rich, rcx: &mut Rcx) -> Rect {
    let resp = ui.add(egui::Label::new(galley.clone()).selectable(true));
    let rect = resp.rect;
    if !rich.links.is_empty()
        && let Some(pos) = resp.hover_pos()
    {
        let rel = pos - resp.rect.min;
        let c = galley.cursor_from_pos(rel);
        let here = galley.pos_from_cursor(c);
        let idx = if rel.x < here.min.x {
            c.index.0.saturating_sub(1)
        } else {
            c.index.0
        };
        let a = galley.pos_from_cursor(CCursor::new(idx));
        let b = galley.pos_from_cursor(CCursor::new(idx + 1));
        let right = if (b.min.y - a.min.y).abs() < 1.0 && b.min.x > a.min.x {
            b.min.x
        } else {
            a.min.x + rcx.th.size
        };
        let over_char =
            rel.x >= a.min.x - 1.0 && rel.x <= right + 1.0 && rel.y >= a.min.y - 2.0 && rel.y <= a.max.y + 2.0;
        if over_char && let Some(ls) = rich.links.iter().find(|l| l.range.contains(&idx)) {
            let can_follow = match &ls.target {
                Target::Anchor(_) => true,
                Target::Url(u) => Rcx::is_external_url(u) || rcx.allow_local_open,
            };
            if can_follow {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            let base_tip = match &ls.target {
                Target::Url(u) if !can_follow => format!("{u}（本地路径示例，说明书预览中不打开）"),
                Target::Url(u) => u.clone(),
                Target::Anchor(a) => format!("#{a}"),
            };
            let tip = match &ls.title {
                Some(title) if !title.is_empty() => format!("{title}\n{base_tip}"),
                _ => base_tip,
            };
            let clicked = resp.clicked();
            resp.on_hover_text_at_pointer(tip);
            if clicked && can_follow {
                rcx.follow(ui, &ls.target);
            }
        }
    }
    rect
}

fn render_rich(ui: &mut egui::Ui, rich: &Rich, rcx: &mut Rcx) -> Rect {
    let galley = layout_rich(ui, rich, ui.available_width(), rcx.align);
    let top = ui.cursor().top();
    show_galley(ui, galley, rich, rcx);
    let bottom = ui.cursor().top();
    let full = ui.max_rect();
    Rect::from_x_y_ranges(full.x_range(), top..=bottom.max(top + 1.0))
}

struct ImageRef<'a> {
    url: &'a str,
    alt: &'a str,
    title: Option<&'a str>,
    width: Option<f32>,
    height: Option<f32>,
    link: Option<&'a Target>,
}

fn resolve_image_uri(ctx: &egui::Context, url: &str, rcx: &Rcx) -> (String, bool, bool) {
    let mut local_fallback = false;
    let (uri, is_pending) = if url.starts_with("bytes://") {
        if url.starts_with("bytes://thundermd/") {
            crate::manual::ensure_demo_images(ctx);
        }
        (url.to_string(), false)
    } else if url.starts_with("http://") || url.starts_with("https://") || url.starts_with("file://") {
        (url.to_string(), false)
    } else {
        let p = resolve_path(&markdown::percent_decode(url), rcx.base_dir);
        let pending = rcx.pending_images.is_some_and(|list| {
            list.iter()
                .any(|pending_p| crate::sidebar::files::paths_eq(pending_p, &p))
        });
        if pending {
            (file_uri(&p), true)
        } else if !rcx.allow_local_open && !p.is_file() {
            crate::manual::ensure_demo_images(ctx);
            local_fallback = true;
            ("bytes://thundermd/local-demo.png".to_string(), false)
        } else {
            (file_uri(&p), false)
        }
    };
    (uri, is_pending, local_fallback)
}

fn build_image_widget(uri: String, avail: f32, width: Option<f32>, height: Option<f32>) -> egui::Image<'static> {
    let img = egui::Image::new(uri).corner_radius(4);
    match (width, height) {
        (Some(w), Some(h)) if w > 0.0 && h > 0.0 => {
            let scale = (avail / w).min(1.0);
            img.fit_to_exact_size(vec2(w * scale, h * scale))
                .maintain_aspect_ratio(false)
        }
        (Some(w), None) if w > 0.0 => {
            let w = w.min(avail);
            img.fit_to_exact_size(vec2(w, 10_000.0)).maintain_aspect_ratio(true)
        }
        (None, Some(h)) if h > 0.0 => img.fit_to_exact_size(vec2(avail, h)).maintain_aspect_ratio(true),
        _ => img.fit_to_original_size(1.0).max_width(avail),
    }
}

fn render_image(ui: &mut egui::Ui, im: ImageRef<'_>, rcx: &mut Rcx, max_w: f32) -> Rect {
    let ImageRef {
        url,
        alt,
        title,
        width,
        height,
        link,
    } = im;
    let (uri, is_pending, local_fallback) = resolve_image_uri(ui.ctx(), url, rcx);
    if is_pending {
        let resp = egui::Frame::new()
            .fill(rcx.th.panel_bg)
            .stroke(Stroke::new(1.0, rcx.th.border))
            .corner_radius(6)
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("正在保存图片…").color(rcx.th.weak));
                });
            })
            .response;
        return resp.rect;
    }
    let reload_uri = (!local_fallback).then(|| uri.clone());
    let mut img = build_image_widget(uri, max_w, width, height);
    let can_click_link = link.is_some_and(|t| match t {
        Target::Anchor(_) => true,
        Target::Url(u) => Rcx::is_external_url(u) || rcx.allow_local_open,
    });
    if can_click_link || reload_uri.is_some() {
        img = img.sense(Sense::click());
    }
    let resp = ui.add(img);
    let r = resp.rect;
    if can_click_link && resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let clicked = can_click_link && resp.clicked();
    let mut tip_parts: Vec<String> = Vec::new();
    if let Some(t) = title.filter(|s| !s.is_empty()) {
        tip_parts.push(t.to_string());
    } else if !alt.is_empty() {
        tip_parts.push(alt.to_string());
    }
    if local_fallback {
        tip_parts.push(format!("本地相对路径示例：{url}（请替换成你自己的文件路径）"));
    }
    if let Some(t) = link {
        let dst = match t {
            Target::Url(u) => u.clone(),
            Target::Anchor(a) => format!("#{a}"),
        };
        tip_parts.push(format!("点击跳转：{dst}"));
    }
    if let Some(uri_to_reload) = reload_uri {
        resp.context_menu(|ui| {
            if ui.button("重新加载图片").clicked() {
                ui.ctx().forget_image(&uri_to_reload);
                ui.ctx().request_repaint();
                ui.close();
            }
        });
    }
    if !tip_parts.is_empty() {
        resp.on_hover_text(tip_parts.join("\n"));
    }
    if clicked && let Some(t) = link {
        rcx.follow(ui, t);
    }
    r
}

fn render_image_chunk(ui: &mut egui::Ui, chunk: &Chunk, rcx: &mut Rcx, max_w: f32) -> Rect {
    let Chunk::Image {
        url,
        alt,
        title,
        width,
        height,
        link,
    } = chunk
    else {
        return Rect::NOTHING;
    };
    render_image(
        ui,
        ImageRef {
            url,
            alt,
            title: title.as_deref(),
            width: *width,
            height: *height,
            link: link.as_ref(),
        },
        rcx,
        max_w,
    )
}

fn estimate_image_row_width(ui: &egui::Ui, run: &[Chunk], max_w: f32, gap_x: f32, rcx: &Rcx) -> Option<f32> {
    let mut total = 0.0_f32;
    let avail = vec2(max_w, f32::INFINITY);
    for (idx, chunk) in run.iter().enumerate() {
        let Chunk::Image { url, width, height, .. } = chunk else {
            return None;
        };
        let (uri, is_pending, _) = resolve_image_uri(ui.ctx(), url, rcx);
        if is_pending {
            return None;
        }
        let img = build_image_widget(uri, max_w, *width, *height);
        let sz = img.load_and_calc_size(ui, avail)?;
        if idx > 0 {
            total += gap_x;
        }
        total += sz.x;
    }
    Some(total)
}

fn render_image_row(ui: &mut egui::Ui, run: &[Chunk], rcx: &mut Rcx, max_w: f32) -> Rect {
    let gap = vec2(6.0, 6.0);
    if matches!(rcx.align, Some(Align::Center | Align::Max))
        && let Some(total_w) = estimate_image_row_width(ui, run, max_w, gap.x, rcx)
        && total_w <= max_w
    {
        let pad = if rcx.align == Some(Align::Center) {
            ((max_w - total_w) * 0.5).max(0.0)
        } else {
            (max_w - total_w).max(0.0)
        };
        return ui
            .horizontal(|ui| {
                ui.set_width(max_w);
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                if pad > 0.0 {
                    ui.add_space(pad);
                }
                ui.spacing_mut().item_spacing = gap;
                for chunk in run {
                    render_image_chunk(ui, chunk, rcx, max_w);
                }
            })
            .response
            .rect;
    }
    ui.horizontal_wrapped(|ui| {
        ui.set_width(max_w);
        ui.spacing_mut().item_spacing = gap;
        for chunk in run {
            render_image_chunk(ui, chunk, rcx, max_w);
        }
    })
    .response
    .rect
}

fn render_inline(ui: &mut egui::Ui, inl: &Inline, rcx: &mut Rcx) -> Rect {
    let mut rect = Rect::NOTHING;
    let max_w = ui.available_width();
    let mut i = 0;
    while i < inl.chunks.len() {
        if i > 0 {
            ui.add_space(rcx.th.size * 0.3);
        }
        if matches!(inl.chunks[i], Chunk::Image { .. }) {
            let start = i;
            while i < inl.chunks.len() && matches!(inl.chunks[i], Chunk::Image { .. }) {
                i += 1;
            }
            let run = &inl.chunks[start..i];
            let r = if run.len() == 1 {
                render_image_chunk(ui, &run[0], rcx, max_w)
            } else {
                render_image_row(ui, run, rcx, max_w)
            };
            rect = rect.union(r);
            continue;
        }
        let r = match &inl.chunks[i] {
            Chunk::Text(rich) => render_rich(ui, rich, rcx),
            Chunk::Media(card) => {
                let top = ui.cursor().top();
                media::render_card_opts(ui, card, rcx.th, rcx.base_dir, rcx.allow_local_open);
                let bottom = ui.cursor().top();
                Rect::from_x_y_ranges(ui.max_rect().x_range(), top..=bottom.max(top + 1.0))
            }
            Chunk::DisplayMath(expr) => render_math_block(ui, expr, rcx.th),
            Chunk::Image { .. } => unreachable!(),
        };
        rect = rect.union(r);
        i += 1;
    }
    for a in &inl.anchors {
        rcx.check_scroll(ui, a, rect);
    }
    rect
}

fn measure_cell_width(ui: &egui::Ui, cell: &Inline, max_cell: f32, rcx: &Rcx) -> f32 {
    let mut w = 0.0_f32;
    let mut i = 0;
    while i < cell.chunks.len() {
        if matches!(cell.chunks[i], Chunk::Image { .. }) {
            let start = i;
            while i < cell.chunks.len() && matches!(cell.chunks[i], Chunk::Image { .. }) {
                i += 1;
            }
            let mut row_w = 0.0_f32;
            for (k, chunk) in cell.chunks[start..i].iter().enumerate() {
                if let Chunk::Image { url, width, height, .. } = chunk {
                    let (uri, is_pending, _) = resolve_image_uri(ui.ctx(), url, rcx);
                    let iw = if is_pending {
                        140.0_f32.min(max_cell)
                    } else {
                        let img = build_image_widget(uri, max_cell, *width, *height);
                        let avail = vec2(max_cell, f32::INFINITY);
                        let sz = img
                            .load_and_calc_size(ui, avail)
                            .unwrap_or_else(|| img.calc_size(avail, None));
                        sz.x
                    };
                    if k > 0 {
                        row_w += 6.0;
                    }
                    row_w += iw;
                }
            }
            w = w.max(row_w.min(max_cell));
            continue;
        }
        let cw = match &cell.chunks[i] {
            Chunk::Text(r) => layout_rich(ui, r, max_cell, None).size().x,
            Chunk::Media(_) => max_cell.min(260.0),
            Chunk::DisplayMath(expr) => {
                let mut job = egui::text::LayoutJob::simple(
                    expr.trim().to_string(),
                    FontId::new(rcx.th.size * 1.12, egui::FontFamily::Name("math".into())),
                    rcx.th.math_fg,
                    max_cell,
                );
                for s in &mut job.sections {
                    s.format.italics = true;
                }
                ui.fonts_mut(|f| f.layout_job(job)).size().x + 32.0
            }
            Chunk::Image { .. } => unreachable!(),
        };
        w = w.max(cw.min(max_cell));
        i += 1;
    }
    w
}

fn render_table_cell(ui: &mut egui::Ui, cell: &Inline, col_w: f32, rcx: &mut Rcx) {
    let mut ci = 0;
    while ci < cell.chunks.len() {
        if ci > 0 {
            ui.add_space(rcx.th.size * 0.3);
        }
        if matches!(cell.chunks[ci], Chunk::Image { .. }) {
            let start = ci;
            while ci < cell.chunks.len() && matches!(cell.chunks[ci], Chunk::Image { .. }) {
                ci += 1;
            }
            let run = &cell.chunks[start..ci];
            if run.len() == 1 {
                render_image_chunk(ui, &run[0], rcx, col_w);
            } else {
                render_image_row(ui, run, rcx, col_w);
            }
            continue;
        }
        match &cell.chunks[ci] {
            Chunk::Text(rich) => {
                let g = layout_rich(ui, rich, col_w, None);
                show_galley(ui, g, rich, rcx);
            }
            Chunk::Media(card) => {
                media::render_card_opts(ui, card, rcx.th, rcx.base_dir, rcx.allow_local_open);
            }
            Chunk::DisplayMath(expr) => {
                render_math_block(ui, expr, rcx.th);
            }
            Chunk::Image { .. } => unreachable!(),
        }
        ci += 1;
    }
}

fn render_table(ui: &mut egui::Ui, aligns: &[Alignment], head: &[Inline], rows: &[Vec<Inline>], rcx: &mut Rcx) {
    let th = rcx.th;
    let pad = vec2(12.0, 6.0);
    let ncols = aligns
        .len()
        .max(head.len())
        .max(rows.iter().map(Vec::len).max().unwrap_or(0));
    if ncols == 0 {
        return;
    }
    let max_cell = (ui.available_width() * 0.6).clamp(160.0, 520.0);

    let all: Vec<&[Inline]> = std::iter::once(head).chain(rows.iter().map(Vec::as_slice)).collect();
    let mut widths = vec![th.size; ncols];
    for row in &all {
        for (c, cell) in row.iter().enumerate() {
            widths[c] = widths[c].max(measure_cell_width(ui, cell, max_cell, rcx));
        }
    }
    let total_w: f32 = widths.iter().map(|w| w + pad.x * 2.0).sum();

    let scroll_id = rcx.next_scroll_id("table_scroll");
    ui.scope(|ui| {
        let needs_scroll = total_w > ui.available_width() + 0.5;
        let vis = theme::configure_horizontal_scroll(ui, needs_scroll);
        egui::ScrollArea::horizontal()
            .id_salt(scroll_id)
            .scroll_bar_visibility(vis)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                let mut table_rect = Rect::NOTHING;
                for (ri, row) in all.iter().enumerate() {
                    let row_top_left = ui.cursor().min;
                    let bg_idx = ui.painter().add(egui::Shape::Noop);
                    let mut max_cell_h = th.line_height();
                    let mut x = row_top_left.x;
                    for (c, &w) in widths.iter().enumerate() {
                        let cw = w + pad.x * 2.0;
                        if let Some(cell) = row.get(c) {
                            let cell_align = match aligns.get(c) {
                                Some(Alignment::Center) => Align::Center,
                                Some(Alignment::Right) => Align::Max,
                                _ => Align::Min,
                            };
                            let cell_origin = pos2(x + pad.x, row_top_left.y + pad.y);
                            let mut child = ui.new_child(
                                UiBuilder::new()
                                    .max_rect(Rect::from_min_size(cell_origin, vec2(w, 100_000.0)))
                                    .layout(egui::Layout::top_down(cell_align)),
                            );
                            child.spacing_mut().item_spacing = vec2(0.0, 0.0);
                            render_table_cell(&mut child, cell, w, rcx);
                            let cell_h = (child.cursor().top() - cell_origin.y).max(0.0);
                            max_cell_h = max_cell_h.max(cell_h);
                        }
                        x += cw;
                    }
                    let row_h = max_cell_h + pad.y * 2.0;
                    let (row_rect, _) = ui.allocate_exact_size(vec2(total_w, row_h), Sense::hover());
                    table_rect = table_rect.union(row_rect);
                    if ri == 0 {
                        ui.painter()
                            .set(bg_idx, egui::Shape::rect_filled(row_rect, 0, th.table_head_bg));
                    } else if ri % 2 == 0 {
                        ui.painter()
                            .set(bg_idx, egui::Shape::rect_filled(row_rect, 0, th.table_stripe_bg));
                    }
                    let mut div_x = row_rect.left();
                    for (c, &w) in widths.iter().enumerate() {
                        if c > 0 {
                            ui.painter()
                                .vline(div_x, row_rect.y_range(), Stroke::new(1.0, th.border));
                        }
                        div_x += w + pad.x * 2.0;
                    }
                    if ri > 0 {
                        ui.painter()
                            .hline(row_rect.x_range(), row_rect.top(), Stroke::new(1.0, th.border));
                    }
                    for cell in *row {
                        for a in &cell.anchors {
                            rcx.check_scroll(ui, a, row_rect);
                        }
                    }
                }
                ui.painter()
                    .rect_stroke(table_rect, 4, Stroke::new(1.0, th.border), StrokeKind::Inside);
            });
    });
}

fn render_toc(ui: &mut egui::Ui, rcx: &mut Rcx) {
    let th = rcx.th;
    let size = th.size;
    let headings = &rcx.doc.headings;
    egui::Frame::new()
        .fill(th.panel_bg)
        .stroke(Stroke::new(1.0, th.border))
        .corner_radius(6)
        .inner_margin(egui::Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("目录")
                    .font(FontId::new(size * 1.05, bold_family()))
                    .color(th.heading),
            );
            ui.add_space(6.0);
            if headings.is_empty() {
                ui.label(RichText::new("（文档中还没有标题）").color(th.weak));
            }
            let min_level = headings.iter().map(|h| h.level).min().unwrap_or(1);
            for h in headings {
                ui.horizontal(|ui| {
                    ui.add_space((h.level - min_level) as f32 * size * 1.3);
                    let r = ui.add(
                        egui::Label::new(RichText::new(&h.text).size(size * 0.95).color(th.link))
                            .sense(Sense::click())
                            .selectable(false),
                    );
                    if r.hovered() {
                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    }
                    if r.clicked() {
                        *rcx.nav = Some(h.anchor.clone());
                    }
                });
                ui.add_space(3.0);
            }
        });
}

fn render_footnotes(ui: &mut egui::Ui, rcx: &mut Rcx) {
    let doc = rcx.doc;
    if doc.footnotes.is_empty() {
        return;
    }
    let th = rcx.th;
    let size = th.size;
    ui.add_space(size * 2.0);
    let full = ui.available_rect_before_wrap();
    ui.painter()
        .hline(full.x_range(), full.top(), Stroke::new(1.0, th.border));
    ui.add_space(size * 0.6);
    ui.label(RichText::new("脚注").size(size * 0.85).color(th.weak));
    ui.add_space(size * 0.4);
    for f in &doc.footnotes {
        let resp = ui
            .horizontal_top(|ui| {
                let (rect, _) = ui.allocate_exact_size(vec2(size * 2.2, th.line_height()), Sense::hover());
                ui.painter().text(
                    pos2(rect.right() - size * 0.5, rect.center().y),
                    Align2::RIGHT_CENTER,
                    format!("{}.", f.number),
                    FontId::proportional(size * 0.9),
                    th.weak,
                );
                ui.vertical(|ui| {
                    render_blocks(ui, &f.blocks, rcx);
                    let back = ui.add(
                        egui::Label::new(RichText::new("↩ 返回正文").size(size * 0.8).color(th.link))
                            .sense(Sense::click())
                            .selectable(false),
                    );
                    if back.hovered() {
                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    }
                    if back.clicked() {
                        *rcx.nav = Some(format!("fnref-{}", f.label));
                    }
                });
            })
            .response;
        rcx.check_scroll(ui, &format!("fn-{}", f.label), resp.rect);
        ui.add_space(size * 0.5);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::ParseOptions;

    fn collect_clipped_rects_and_texts<'a>(
        shape: &'a egui::Shape,
        clip_rect: Rect,
        rects: &mut Vec<(Rect, &'a egui::epaint::RectShape)>,
        texts: &mut Vec<&'a egui::epaint::TextShape>,
    ) {
        match shape {
            egui::Shape::Rect(r) => rects.push((clip_rect, r)),
            egui::Shape::Text(t) => texts.push(t),
            egui::Shape::Vec(v) => {
                for s in v {
                    collect_clipped_rects_and_texts(s, clip_rect, rects, texts);
                }
            }
            _ => {}
        }
    }

    fn visible_h_scroll_handles(shapes: &[egui::epaint::ClippedShape]) -> Vec<Rect> {
        let mut rects = Vec::new();
        let mut texts = Vec::new();
        for cs in shapes {
            collect_clipped_rects_and_texts(&cs.shape, cs.clip_rect, &mut rects, &mut texts);
        }
        rects
            .into_iter()
            .filter_map(|(clip, r)| {
                let is_h_handle =
                    r.rect.width() >= 20.0 && r.rect.height() >= 1.5 && r.rect.height() <= 8.0 && r.fill.a() > 0;
                (is_h_handle && clip.is_positive() && clip.intersect(r.rect).is_positive()).then_some(r.rect)
            })
            .collect()
    }

    #[test]
    fn offscreen_wide_blocks_never_leak_horizontal_scrollbar_while_typing() {
        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        crate::theme::apply(&ctx, ThemeId::ZenHorizon);

        let mut body = String::new();
        for i in 0..18 {
            body.push_str(&format!(
                "这是第 {i} 段普通正文，用来把后续较宽的表格与代码块完全推到首屏视口下方之外。\n\n"
            ));
        }
        // 在 +600px 预渲染区及更下方分别放置超宽表格与超宽代码块
        body.push_str("| 列1 very_long_header_alpha | 列2 very_long_header_beta | 列3 very_long_header_gamma |\n|---|---|---|\n| aaa | bbb | ccc |\n\n");
        for i in 18..34 {
            body.push_str(&format!(
                "这是第 {i} 段间隔正文，确保下一处超宽内容远在视口底部之外。\n\n"
            ));
        }
        body.push_str(
            "| 远端列1 super_wide_column_alpha | 远端列2 super_wide_column_beta | 远端列3 super_wide_column_gamma |\n|---|---|---|\n| 111 | 222 | 333 |\n\n\
             ```rust\nlet very_long_offscreen_code_line = \"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ_0123456789\";\n```\n",
        );

        let th = Theme::from_theme(ThemeId::ZenHorizon, 16.0, 1.6, 0.75);
        let opts = ParseOptions {
            sup_sub: false,
            front_matter: false,
            math: true,
        };
        let parsed1 = markdown::parse(&body, &th, &opts);
        let mut edited = body;
        let first_para_end = edited.find("\n\n").unwrap();
        edited.insert(first_para_end, 'p');
        let parsed2 = markdown::parse(&edited, &th, &opts);

        let mut preview = PreviewState::default();
        let preview_opts = PreviewOptions {
            base_dir: None,
            code_line_numbers: true,
            max_content_width: 0.0,
            allow_local_open: true,
            pending_images: None,
            highlight_block: None,
        };

        let run = |preview: &mut PreviewState, doc: &Doc, doc_key: u64| {
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(460.0, 420.0))),
                focused: true,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let _ = preview.ui(ui, 1, doc, &th, doc_key, preview_opts);
                });
            });
            out.textures_delta.clear();
            visible_h_scroll_handles(&out.shapes)
        };

        for (step, (doc, key)) in [(&parsed1, 1), (&parsed1, 1), (&parsed2, 2), (&parsed2, 2)]
            .into_iter()
            .enumerate()
        {
            let handles = run(&mut preview, doc, key);
            assert!(
                handles.is_empty(),
                "frame {step} (doc_key={key}) leaked offscreen horizontal scrollbar handles: {handles:?}"
            );
        }
    }

    #[test]
    fn visible_wide_table_and_code_preserve_horizontal_scroll_across_reparse() {
        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        crate::theme::apply(&ctx, ThemeId::ZenHorizon);

        let base = "| 列一 very_long_header_alpha | 列二 very_long_header_beta | 列三 very_long_header_gamma | 列四 very_long_header_delta |\n\
                    |---|---|---|---|\n\
                    | 单元格ALPHA_UNIQUE | 单元格BETA | 单元格GAMMA | 单元格DELTA |\n\n\
                    ```rust\n\
                    let CODE_UNIQUE_TOKEN = \"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ_0123456789\";\n\
                    ```\n\n\
                    底部普通段落。\n";
        let th = Theme::from_theme(ThemeId::ZenHorizon, 16.0, 1.6, 0.75);
        let opts = ParseOptions {
            sup_sub: false,
            front_matter: false,
            math: true,
        };
        let parsed1 = markdown::parse(base, &th, &opts);
        let edited = format!("{base}p");
        let parsed2 = markdown::parse(&edited, &th, &opts);

        let mut preview = PreviewState::default();
        let preview_opts = PreviewOptions {
            base_dir: None,
            code_line_numbers: true,
            max_content_width: 0.0,
            allow_local_open: true,
            pending_images: None,
            highlight_block: None,
        };

        let run = |preview: &mut PreviewState, doc: &Doc, doc_key: u64, events: Vec<egui::Event>| {
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 500.0))),
                focused: true,
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let _ = preview.ui(ui, 7, doc, &th, doc_key, preview_opts);
                });
            });
            out.textures_delta.clear();
            let handles = visible_h_scroll_handles(&out.shapes);
            let mut rects = Vec::new();
            let mut texts = Vec::new();
            for cs in &out.shapes {
                collect_clipped_rects_and_texts(&cs.shape, cs.clip_rect, &mut rects, &mut texts);
            }
            let cell_pos = texts
                .iter()
                .find(|t| t.galley.text().contains("单元格ALPHA_UNIQUE"))
                .expect("table cell should be painted")
                .pos;
            let code_pos = texts
                .iter()
                .find(|t| t.galley.text().contains("CODE_UNIQUE_TOKEN"))
                .expect("code line should be painted")
                .pos;
            (handles, cell_pos, code_pos)
        };

        // 第 1 帧：确认可见的宽表格与宽代码块正常绘制横向滚动条滑块
        let (handles1, cell1, code1) = run(&mut preview, &parsed1, 1, Vec::new());
        assert!(
            handles1.len() >= 2,
            "expected visible horizontal scroll handles for table & code, got {handles1:?}"
        );

        let wheel_left = |pos: egui::Pos2| {
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: vec2(-80.0, 0.0),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };

        // 第 2-3 帧：分别横向滚动表格和代码块，并等待平滑滚动动画完全收敛
        let _ = run(&mut preview, &parsed1, 1, wheel_left(cell1 + vec2(40.0, 4.0)));
        let _ = run(&mut preview, &parsed1, 1, wheel_left(code1 + vec2(40.0, 4.0)));
        for _ in 0..15 {
            let _ = run(&mut preview, &parsed1, 1, Vec::new());
        }
        let (_, cell_scrolled, code_scrolled) = run(&mut preview, &parsed1, 1, Vec::new());
        assert!(
            cell_scrolled.x < cell1.x - 5.0,
            "table did not scroll horizontally: {cell1:?} -> {cell_scrolled:?}"
        );
        assert!(
            code_scrolled.x < code1.x - 5.0,
            "code block did not scroll horizontally: {code1:?} -> {code_scrolled:?}"
        );

        // 文档编辑后重新解析（Doc 处于全新堆地址、doc_key=2），横向滚动位置必须保持不重置
        let (handles_after, cell_after, code_after) = run(&mut preview, &parsed2, 2, Vec::new());
        assert!(handles_after.len() >= 2);
        assert!(
            (cell_after.x - cell_scrolled.x).abs() < 1.0,
            "table horizontal scroll reset across reparse: before={cell_scrolled:?}, after={cell_after:?}"
        );
        assert!(
            (code_after.x - code_scrolled.x).abs() < 1.0,
            "code horizontal scroll reset across reparse: before={code_scrolled:?}, after={code_after:?}"
        );
    }

    #[test]
    fn height_cache_reuses_unchanged_blocks_across_reparse_and_invalidates_on_style_or_width_change() {
        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        crate::theme::apply(&ctx, ThemeId::ZenHorizon);

        let mut body = String::from("首段正文，这是一段足够长的文本用来在较窄宽度下发生换行，并在变宽后减少行数。\n\n");
        for i in 0..40 {
            body.push_str(&format!("第 {i} 段未修改正文，用于测试高度缓存复用。\n\n"));
        }
        body.push_str("- [ ] 末尾任务项\n");

        let th = Theme::from_theme(ThemeId::ZenHorizon, 16.0, 1.6, 0.75);
        let opts = ParseOptions {
            sup_sub: false,
            front_matter: false,
            math: true,
        };
        let parsed1 = markdown::parse(&body, &th, &opts);
        let edited = body.replacen("首段正文", "首段正文已改", 1);
        let parsed2 = markdown::parse(&edited, &th, &opts);

        let mut preview = PreviewState::default();
        let preview_opts = PreviewOptions {
            base_dir: None,
            code_line_numbers: true,
            max_content_width: 0.0,
            allow_local_open: true,
            pending_images: None,
            highlight_block: None,
        };
        let run = |preview: &mut PreviewState, doc: &Doc, doc_key: u64, theme: &Theme, width: f32| {
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 400.0))),
                focused: true,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let _ = preview.ui(ui, 11, doc, theme, doc_key, preview_opts);
                });
            });
            out.textures_delta.clear();
        };

        run(&mut preview, &parsed1, 1, &th, 320.0);
        let cached_count_1 = preview.heights.iter().filter(|h| h.is_some()).count();
        assert_eq!(cached_count_1, parsed1.blocks.len());
        let tail_height_before = preview.heights.last().copied().flatten().unwrap();

        // 注入哨兵高度以验证文档重解析时保留缓存，而宽度/样式变化时整体清空
        let sentinel_key = 0xDEAD_BEEF_CAFE_BABEu64;
        preview.height_by_hash.insert(sentinel_key, 123.0);

        // 文档第一段编辑导致重新解析，尾部未改块与任务项（尽管源码偏移变化）高度应直接命中缓存
        run(&mut preview, &parsed2, 2, &th, 320.0);
        let tail_height_after = preview.heights.last().copied().flatten().unwrap();
        assert_eq!(tail_height_before, tail_height_after);
        assert!(preview.height_by_hash.contains_key(&sentinel_key));
        assert!(
            preview.heights.iter().all(Option::is_some),
            "expected all unchanged blocks to retain cached heights across doc_key bump"
        );

        // 宽度变化时应整体失效，哨兵与旧高度全部清除并按新宽度重测
        let first_h_narrow = preview.heights[0].unwrap();
        run(&mut preview, &parsed2, 2, &th, 700.0);
        assert!(!preview.height_by_hash.contains_key(&sentinel_key));
        assert!(preview.heights[0].unwrap() < first_h_narrow);

        // 字号变化时也应整体失效
        preview.height_by_hash.insert(sentinel_key, 123.0);
        let th_big = Theme::from_theme(ThemeId::ZenHorizon, 22.0, 1.6, 0.75);
        let parsed_big = markdown::parse(&edited, &th_big, &opts);
        run(&mut preview, &parsed_big, 3, &th_big, 700.0);
        assert!(!preview.height_by_hash.contains_key(&sentinel_key));
        assert!(preview.heights.last().copied().flatten().unwrap() > tail_height_after);
    }

    #[test]
    fn pending_image_renders_placeholder_without_caching_missing_file_error() {
        let root = std::env::temp_dir().join(format!("thundermd_prev_pending_img_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let assets = root.join("assets");
        std::fs::create_dir_all(&assets).unwrap();
        let img_path = assets.join("shot.png");

        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        crate::theme::apply(&ctx, ThemeId::ZenHorizon);
        crate::image_loaders::install(&ctx);

        let md = "![截图](assets/shot.png)\n";
        let th = Theme::from_theme(ThemeId::ZenHorizon, 16.0, 1.6, 0.75);
        let opts = ParseOptions {
            sup_sub: false,
            front_matter: false,
            math: true,
        };
        let parsed = markdown::parse(md, &th, &opts);
        let mut preview = PreviewState::default();

        let run_with_pending = |preview: &mut PreviewState, pending: &[PathBuf]| -> Vec<String> {
            let mut texts = Vec::new();
            let po = PreviewOptions {
                base_dir: Some(&root),
                code_line_numbers: true,
                max_content_width: 0.0,
                allow_local_open: true,
                pending_images: Some(pending),
                highlight_block: None,
            };
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(480.0, 300.0))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let _ = preview.ui(ui, 77, &parsed, &th, 1, po);
                });
            });
            out.textures_delta.clear();
            let mut rects = Vec::new();
            let mut ts = Vec::new();
            for cs in &out.shapes {
                collect_clipped_rects_and_texts(&cs.shape, cs.clip_rect, &mut rects, &mut ts);
            }
            for t in ts {
                texts.push(t.galley.text().to_string());
            }
            texts
        };

        // 1. 文件尚未写盘、在 pending_images 列表内时，应渲染占位提示而不触发 FileLoader 缓存错误
        let pending_texts = run_with_pending(&mut preview, std::slice::from_ref(&img_path));
        assert!(
            pending_texts.iter().any(|t| t.contains("正在保存图片")),
            "expected pending placeholder, got {pending_texts:?}"
        );

        // 2. 写盘完成并移除 pending 后，首次加载不会命中永久失败缓存
        let img = image::RgbaImage::from_raw(
            2,
            2,
            vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255],
        )
        .unwrap();
        img.save(&img_path).unwrap();
        ctx.forget_image(&file_uri(&img_path));
        preview.invalidate_heights();

        let uri = file_uri(&img_path);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut ready = false;
        while Instant::now() < deadline {
            let texts = run_with_pending(&mut preview, &[]);
            assert!(!texts.iter().any(|t| t.contains("正在保存图片")));
            match ctx.try_load_image(&uri, egui::SizeHint::default()) {
                Ok(egui::load::ImagePoll::Ready { .. }) => {
                    ready = true;
                    break;
                }
                Ok(egui::load::ImagePoll::Pending { .. }) => {}
                Err(e) => panic!("expected image to load after save, got error: {e}"),
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(ready, "image texture did not become Ready within 5s");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ui_synced_programmatic_scroll_does_not_mark_user_scrolled() {
        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        crate::theme::apply(&ctx, ThemeId::ZenHorizon);

        let mut body = String::new();
        for i in 0..80 {
            body.push_str(&format!("## 章节 {i}\n\n第 {i} 段用于测试预览区同步滚动。\n\n"));
        }
        let th = Theme::from_theme(ThemeId::ZenHorizon, 16.0, 1.6, 0.75);
        let opts = ParseOptions {
            sup_sub: false,
            front_matter: false,
            math: true,
        };
        let parsed = markdown::parse(&body, &th, &opts);
        let mut preview = PreviewState::default();
        let po = PreviewOptions {
            base_dir: None,
            code_line_numbers: true,
            max_content_width: 0.0,
            allow_local_open: true,
            pending_images: None,
            highlight_block: None,
        };

        let mut run = |sync_y: Option<f32>, events: Vec<egui::Event>| -> PreviewOutput {
            let mut pout = PreviewOutput::default();
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(480.0, 360.0))),
                focused: true,
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    pout = preview.ui_synced(ui, 88, &parsed, &th, 1, po, sync_y);
                });
            });
            out.textures_delta.clear();
            pout
        };

        let init = run(None, Vec::new());
        assert!(init.max_scroll_y > 500.0);
        assert!(!init.user_scrolled);

        let prog = run(Some(320.0), Vec::new());
        assert!(prog.programmatic_applied);
        assert!(
            !prog.user_scrolled,
            "programmatic scroll must not trigger user_scrolled"
        );
        assert!((prog.scroll_y - 320.0).abs() < 1.0);

        let wheel = run(
            None,
            vec![
                egui::Event::PointerMoved(pos2(200.0, 180.0)),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: vec2(0.0, -60.0),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert!(wheel.user_scrolled);
        assert!(wheel.scroll_y > 320.0);
    }

    #[test]
    fn table_mixed_text_and_image_chunks_scale_and_keep_exact_height() {
        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        crate::theme::apply(&ctx, ThemeId::ZenHorizon);
        crate::image_loaders::install(&ctx);
        crate::manual::ensure_demo_images(&ctx);

        let md = "\
| 徽章列 | 混排说明列 |
|---|---|
| [![徽章](bytes://thundermd/badge.png)](https://example.com) | 前缀TEXT_ALPHA ![风景](bytes://thundermd/landscape.png) 后缀TEXT_BETA |

TABLE_AFTER_PARAGRAPH
";
        let th = Theme::from_theme(ThemeId::ZenHorizon, 16.0, 1.6, 0.75);
        let opts = ParseOptions {
            sup_sub: false,
            front_matter: false,
            math: true,
        };
        let doc = markdown::parse(md, &th, &opts);
        assert_eq!(doc.blocks.len(), 2);

        let mut preview = PreviewState::default();
        let preview_opts = PreviewOptions {
            base_dir: None,
            code_line_numbers: true,
            max_content_width: 0.0,
            allow_local_open: true,
            pending_images: None,
            highlight_block: None,
        };

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 600.0))),
                focused: true,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let _ = preview.ui(ui, 88, &doc, &th, 1, preview_opts);
                });
            });
            out.textures_delta.clear();
            let badge_ready = matches!(
                ctx.try_load_image(crate::manual::DEMO_BADGE_URI, egui::SizeHint::default()),
                Ok(egui::load::ImagePoll::Ready { .. })
            );
            let land_ready = matches!(
                ctx.try_load_image(crate::manual::DEMO_LANDSCAPE_URI, egui::SizeHint::default()),
                Ok(egui::load::ImagePoll::Ready { .. })
            );
            if badge_ready && land_ready {
                break;
            }
            assert!(Instant::now() < deadline, "demo images did not load within 5s");
            std::thread::sleep(Duration::from_millis(10));
        }

        // 多跑一帧确保表格按已就绪的纹理尺寸完成最终布局与高度缓存
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 600.0))),
            focused: true,
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                let _ = preview.ui(ui, 88, &doc, &th, 1, preview_opts);
            });
        });
        out.textures_delta.clear();

        let mut rects = Vec::new();
        let mut texts = Vec::new();
        for cs in &out.shapes {
            collect_clipped_rects_and_texts(&cs.shape, cs.clip_rect, &mut rects, &mut texts);
        }

        let prefix_text = texts
            .iter()
            .find(|t| t.galley.text().contains("前缀TEXT_ALPHA"))
            .expect("prefix text chunk in table cell should render");
        let suffix_text = texts
            .iter()
            .find(|t| t.galley.text().contains("后缀TEXT_BETA"))
            .expect("suffix text chunk after image in table cell should render");
        let after_para = texts
            .iter()
            .find(|t| t.galley.text().contains("TABLE_AFTER_PARAGRAPH"))
            .expect("paragraph after table should render");

        // 两个图片纹理矩形都应绘制出来，且宽图 landscape (360x160) 应按列最大宽度等比缩放
        let image_rects: Vec<&egui::epaint::RectShape> = rects
            .iter()
            .filter_map(|(_, r)| {
                r.brush
                    .as_ref()
                    .is_some_and(|b| b.uv.width() > 0.0 && b.fill_texture_id != egui::TextureId::default())
                    .then_some(*r)
            })
            .collect();
        assert!(
            image_rects.len() >= 2,
            "expected >= 2 image rects inside table cells, got {}",
            image_rects.len()
        );
        // max_cell = (avail_w * 0.6).clamp(160.0, 520.0); avail_w ≈ 420 - 44 = 376 => max_cell ≈ 225.6
        let land_rect = image_rects
            .iter()
            .find(|r| (r.rect.width() / r.rect.height() - (360.0 / 160.0)).abs() < 0.08)
            .expect("landscape image in cell should maintain 360:160 aspect ratio");
        assert!(
            land_rect.rect.width() <= 230.0 && land_rect.rect.width() >= 210.0,
            "expected landscape image scaled to column max width ~225.6, got {}",
            land_rect.rect.width()
        );

        // 混排顺序与高度一致性：前缀在上、图片居中、后缀在下，且表格外框底边不超过下一段顶部
        assert!(prefix_text.pos.y < land_rect.rect.top());
        assert!(land_rect.rect.bottom() < suffix_text.pos.y);

        // 表格外框（带 4px 圆角 stroke 的矩形）
        let table_border = rects
            .iter()
            .map(|(_, r)| r)
            .filter(|r| r.stroke.width > 0.0 && r.fill == Color32::TRANSPARENT && r.rect.height() > 100.0)
            .max_by(|a, b| a.rect.height().total_cmp(&b.rect.height()))
            .expect("table outer border rect should exist");
        assert!(
            suffix_text.pos.y + suffix_text.galley.size().y <= table_border.rect.bottom() + 1.0,
            "suffix text overflowed table row/border: suffix_bottom={}, table_bottom={}",
            suffix_text.pos.y + suffix_text.galley.size().y,
            table_border.rect.bottom()
        );
        assert!(
            after_para.pos.y >= table_border.rect.bottom(),
            "paragraph after table overlapped table border: para_y={}, table_bottom={}",
            after_para.pos.y,
            table_border.rect.bottom()
        );

        let cached_table_h = preview.heights[0].expect("table height should be cached");
        let para_gap = th.size * th.para_spacing;
        let actual_advance = after_para.pos.y - table_border.rect.top() - para_gap;
        assert!(
            (cached_table_h - actual_advance).abs() <= 0.5,
            "cached height ({cached_table_h}) must equal actual layout advance ({actual_advance})"
        );
        assert!(
            cached_table_h >= table_border.rect.height() - 0.5,
            "cached height ({cached_table_h}) must cover table border height ({})",
            table_border.rect.height()
        );
    }

    #[test]
    fn math_inline_and_display_render_distinct_from_code_across_all_themes() {
        let md = "行内 $x^2 + y^2$ 与 `code` 以及 $5 和 $10。\n\n$$\nE = mc^2\n$$\n\n```rust\nlet k = 1;\n```\n";
        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        for theme_id in ThemeId::ALL {
            crate::theme::apply(&ctx, theme_id);
            let th = Theme::from_theme(theme_id, 16.0, 1.6, 0.75);
            let opts = ParseOptions {
                sup_sub: false,
                front_matter: false,
                math: true,
            };
            let doc = markdown::parse(md, &th, &opts);
            let mut preview = PreviewState::default();
            let preview_opts = PreviewOptions {
                base_dir: None,
                code_line_numbers: true,
                max_content_width: 0.0,
                allow_local_open: true,
                pending_images: None,
                highlight_block: None,
            };
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(520.0, 500.0))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let _ = preview.ui(ui, 300 + theme_id.index() as u64, &doc, &th, 1, preview_opts);
                });
            });
            out.textures_delta.clear();

            let mut rects = Vec::new();
            let mut texts = Vec::new();
            for cs in &out.shapes {
                collect_clipped_rects_and_texts(&cs.shape, cs.clip_rect, &mut rects, &mut texts);
            }

            assert!(
                texts.iter().any(|t| t.galley.text().contains("$5 和 $10")),
                "{theme_id:?}: price text should remain intact"
            );
            let display_text = texts
                .iter()
                .find(|t| t.galley.text().trim() == "E = mc^2")
                .expect("display math text should render");
            let has_math_card = rects
                .iter()
                .any(|(_, r)| r.fill == th.math_block_bg && r.rect.contains(display_text.pos + vec2(4.0, 4.0)));
            assert!(
                has_math_card,
                "{theme_id:?}: display math should render inside themed math_block_bg card"
            );
            let has_code_card = rects.iter().any(|(_, r)| r.fill == th.code_bg);
            assert!(has_code_card, "{theme_id:?}: code block should render with code_bg");
            assert_ne!(th.math_block_bg, th.code_bg);
        }
    }

    #[test]
    fn mermaid_code_block_renders_collapsible_placeholder_card_across_themes() {
        let md = "```MeRmAiD\ngraph TD\n    A --> B\n```\n";
        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        for theme_id in ThemeId::ALL {
            crate::theme::apply(&ctx, theme_id);
            let th = Theme::from_theme(theme_id, 16.0, 1.6, 0.75);
            let opts = ParseOptions {
                sup_sub: false,
                front_matter: false,
                math: true,
            };
            let doc = markdown::parse(md, &th, &opts);
            let mut preview = PreviewState::default();
            let preview_opts = PreviewOptions {
                base_dir: None,
                code_line_numbers: true,
                max_content_width: 0.0,
                allow_local_open: true,
                pending_images: None,
                highlight_block: None,
            };
            let run = |preview: &mut PreviewState, events: Vec<egui::Event>| {
                let raw = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(520.0, 400.0))),
                    focused: true,
                    events,
                    ..Default::default()
                };
                let mut out = ctx.run_ui(raw, |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        let _ = preview.ui(ui, 400 + theme_id.index() as u64, &doc, &th, 1, preview_opts);
                    });
                });
                out.textures_delta.clear();
                let mut rects = Vec::new();
                let mut texts = Vec::new();
                for cs in &out.shapes {
                    collect_clipped_rects_and_texts(&cs.shape, cs.clip_rect, &mut rects, &mut texts);
                }
                let owned_rects: Vec<(Rect, Color32)> = rects.into_iter().map(|(_, r)| (r.rect, r.fill)).collect();
                let owned_texts: Vec<(egui::Pos2, String)> = texts
                    .into_iter()
                    .map(|t| (t.pos, t.galley.text().to_string()))
                    .collect();
                (owned_rects, owned_texts)
            };

            // 1. 默认展开：标题 + 源码均显示，且使用主题 panel_bg
            let (rects1, texts1) = run(&mut preview, Vec::new());
            let title_pos = texts1
                .iter()
                .find(|(_, txt)| txt.contains("Mermaid 图表（导出 HTML 后渲染）"))
                .expect("mermaid placeholder title should render")
                .0;
            assert!(
                texts1.iter().any(|(_, txt)| txt.contains("A --> B")),
                "{theme_id:?}: mermaid source should be visible when expanded"
            );
            assert!(
                rects1
                    .iter()
                    .any(|(rect, fill)| *fill == th.panel_bg && rect.contains(title_pos + vec2(4.0, 4.0))),
                "{theme_id:?}: mermaid card should use themed panel_bg"
            );

            // 2. 点击标题折叠后源码隐藏，再次点击恢复展开
            let click_at = |p: egui::Pos2| {
                vec![
                    egui::Event::PointerMoved(p),
                    egui::Event::PointerButton {
                        pos: p,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                    egui::Event::PointerButton {
                        pos: p,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]
            };
            let (_, texts2) = run(&mut preview, click_at(title_pos + vec2(10.0, 6.0)));
            assert!(
                !texts2.iter().any(|(_, txt)| txt.contains("A --> B")),
                "{theme_id:?}: mermaid source should hide when collapsed"
            );
            let (_, texts3) = run(&mut preview, click_at(title_pos + vec2(10.0, 6.0)));
            assert!(
                texts3.iter().any(|(_, txt)| txt.contains("A --> B")),
                "{theme_id:?}: mermaid source should show again when re-expanded"
            );
        }
    }

    #[test]
    fn collapsible_mermaid_and_details_keep_distinct_cached_heights_across_toggle() {
        let md_v1 = "<details>\n<summary>折叠详情</summary>\n\n内部详情段落\n\n</details>\n\n```mermaid\nflowchart TD\n  Start --> Middle\n  Middle --> End\n```\n";
        let md_v2 = format!("新增前导段落\n\n{md_v1}");

        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        crate::theme::apply(&ctx, ThemeId::ZenHorizon);
        let th = Theme::from_theme(ThemeId::ZenHorizon, 16.0, 1.6, 0.75);
        let opts = ParseOptions {
            sup_sub: false,
            front_matter: false,
            math: true,
        };
        let doc1 = markdown::parse(md_v1, &th, &opts);
        let doc2 = markdown::parse(&md_v2, &th, &opts);

        let mut preview = PreviewState::default();
        let preview_opts = PreviewOptions {
            base_dir: None,
            code_line_numbers: true,
            max_content_width: 0.0,
            allow_local_open: true,
            pending_images: None,
            highlight_block: None,
        };
        let click_at = |p: egui::Pos2| {
            vec![
                egui::Event::PointerMoved(p),
                egui::Event::PointerButton {
                    pos: p,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: p,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };
        let run = |preview: &mut PreviewState, doc: &Doc, doc_key: u64, events: Vec<egui::Event>| {
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(560.0, 640.0))),
                focused: true,
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let _ = preview.ui(ui, 999, doc, &th, doc_key, preview_opts);
                });
            });
            out.textures_delta.clear();
            let mut rects = Vec::new();
            let mut texts = Vec::new();
            for cs in &out.shapes {
                collect_clipped_rects_and_texts(&cs.shape, cs.clip_rect, &mut rects, &mut texts);
            }
            texts
                .into_iter()
                .map(|t| (t.pos, t.galley.text().to_string()))
                .collect::<Vec<_>>()
        };

        let t1 = run(&mut preview, &doc1, 1, Vec::new());
        let mermaid_expanded_hash = preview.block_hashes[1];
        let mermaid_expanded_h = preview.heights[1].unwrap();
        assert_eq!(
            preview.height_by_hash.get(&mermaid_expanded_hash).copied(),
            Some(mermaid_expanded_h)
        );

        // 折叠 Mermaid 卡片后，height_by_hash 应保留原展开高度，并用不同 hash 存储折叠高度
        let m_title = t1
            .iter()
            .find(|(_, txt)| txt.contains("Mermaid 图表（导出 HTML 后渲染）"))
            .unwrap()
            .0;
        let t2 = run(&mut preview, &doc1, 1, click_at(m_title + vec2(10.0, 6.0)));
        assert!(!t2.iter().any(|(_, txt)| txt.contains("Start --> Middle")));
        let mermaid_collapsed_hash = preview.block_hashes[1];
        let mermaid_collapsed_h = preview.heights[1].unwrap();
        assert_ne!(mermaid_collapsed_hash, mermaid_expanded_hash);
        assert!(mermaid_collapsed_h < mermaid_expanded_h);
        assert_eq!(
            preview.height_by_hash.get(&mermaid_expanded_hash).copied(),
            Some(mermaid_expanded_h)
        );
        assert_eq!(
            preview.height_by_hash.get(&mermaid_collapsed_hash).copied(),
            Some(mermaid_collapsed_h)
        );

        // 在上方插入新段落后，Mermaid 索引右移，但其折叠状态（隐藏源码）应保持不变！
        let t3 = run(&mut preview, &doc2, 2, Vec::new());
        assert!(
            !t3.iter().any(|(_, txt)| txt.contains("Start --> Middle")),
            "inserting a paragraph above should not reset Mermaid collapsed state"
        );
    }

    #[test]
    fn consecutive_inline_badge_images_render_horizontally_on_same_row() {
        let ctx = egui::Context::default();
        crate::fonts::setup(&ctx);
        crate::theme::apply(&ctx, ThemeId::ZenHorizon);
        crate::image_loaders::install(&ctx);

        let svg_a = br##"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="20"><rect width="80" height="20" fill="#0078D6"/></svg>"##;
        let svg_b = br##"<svg xmlns="http://www.w3.org/2000/svg" width="70" height="20"><rect width="70" height="20" fill="#FFC131"/></svg>"##;
        let svg_c = br##"<svg xmlns="http://www.w3.org/2000/svg" width="90" height="20"><rect width="90" height="20" fill="#2EA44F"/></svg>"##;
        ctx.include_bytes("bytes://test/badge_a", svg_a.as_slice());
        ctx.include_bytes("bytes://test/badge_b", svg_b.as_slice());
        ctx.include_bytes("bytes://test/badge_c", svg_c.as_slice());

        let md = "\
[![A](bytes://test/badge_a)](https://example.com/a)
[![B](bytes://test/badge_b)](https://example.com/b)
[![C](bytes://test/badge_c)](https://example.com/c)

FOLLOW_UP_PARAGRAPH
";
        let th = Theme::from_theme(ThemeId::ZenHorizon, 16.0, 1.6, 0.75);
        let opts = ParseOptions {
            sup_sub: false,
            front_matter: false,
            math: true,
        };
        let doc = markdown::parse(md, &th, &opts);
        assert_eq!(doc.blocks.len(), 2);

        let mut preview = PreviewState::default();
        let preview_opts = PreviewOptions {
            base_dir: None,
            code_line_numbers: true,
            max_content_width: 0.0,
            allow_local_open: true,
            pending_images: None,
            highlight_block: None,
        };

        let run_frame = |preview: &mut PreviewState, width: f32| -> Vec<Rect> {
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 400.0))),
                focused: true,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let _ = preview.ui(ui, 321, &doc, &th, 1, preview_opts);
                });
            });
            out.textures_delta.clear();
            let mut rects = Vec::new();
            let mut texts = Vec::new();
            for cs in &out.shapes {
                collect_clipped_rects_and_texts(&cs.shape, cs.clip_rect, &mut rects, &mut texts);
            }
            rects
                .into_iter()
                .filter_map(|(_, r)| (r.fill_texture_id() != egui::TextureId::default()).then_some(r.rect))
                .collect()
        };

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut img_rects = Vec::new();
        while Instant::now() < deadline {
            img_rects = run_frame(&mut preview, 520.0);
            if img_rects.len() == 3 {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(img_rects.len(), 3, "expected all 3 extensionless SVG badges to render");

        // 宽视口（520px）下 3 个徽章应横向并排在同一行，而不是纵向堆叠成 3 行
        img_rects.sort_by(|a, b| a.left().total_cmp(&b.left()));
        assert!(
            (img_rects[0].top() - img_rects[1].top()).abs() < 1.0
                && (img_rects[1].top() - img_rects[2].top()).abs() < 1.0,
            "badges should share the same row: {img_rects:?}"
        );
        assert!(img_rects[1].left() > img_rects[0].right());
        assert!(img_rects[2].left() > img_rects[1].right());

        // 窄视口（200px）下 3 个徽章总宽超限，应自动折行
        let narrow_rects = run_frame(&mut preview, 200.0);
        assert_eq!(narrow_rects.len(), 3);
        let min_top = narrow_rects.iter().map(|r| r.top()).fold(f32::INFINITY, f32::min);
        let max_top = narrow_rects.iter().map(|r| r.top()).fold(f32::NEG_INFINITY, f32::max);
        assert!(
            max_top - min_top >= 20.0,
            "badges should wrap onto a second line in narrow viewport: {narrow_rects:?}"
        );
    }
}
