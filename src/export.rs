//! Markdown → HTML 导出（完整带样式文档 & 正文片段 + Base64 图片/代码高亮/GFM 提示块/TOC）。

use crate::html_inline::detect_media_kind;
use crate::markdown;
use crate::preview::{alert_meta, is_supported_highlight_lang, resolve_path};
use crate::settings::ExportMathMode;
use crate::textproc::{self, Segment, html_escape};
use crate::theme::ThemeId;
use eframe::egui::Color32;
use pulldown_cmark::{BlockQuoteKind, CodeBlockKind, CowStr, Event, Options, Parser, Tag, TagEnd};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub struct ExportOptions {
    pub full_document: bool,
    pub theme: ThemeId,
    pub embed_images_base64: bool,
    pub sanitize_raw_html: bool,
    pub base_dir: Option<PathBuf>,
    pub sup_sub: bool,
    pub math: bool,
    pub math_mode: ExportMathMode,
    pub fallback_title: String,
}

#[derive(Clone, Debug, Default)]
pub struct ExportReport {
    pub html: String,
    pub failed_images: Vec<String>,
    pub removed_tags: Vec<String>,
    pub removed_attrs: Vec<String>,
}

pub fn format_failed_images_notice(failed: &[String]) -> Option<String> {
    if failed.is_empty() {
        return None;
    }
    const MAX_LISTED: usize = 5;
    let listed: Vec<&str> = failed.iter().take(MAX_LISTED).map(String::as_str).collect();
    let suffix = if failed.len() > MAX_LISTED { " 等" } else { "" };
    Some(format!(
        "导出成功，但有 {} 张图片无法内嵌：{}{}",
        failed.len(),
        listed.join("、"),
        suffix
    ))
}

pub fn format_sanitized_html_notice(removed_tags: &[String], removed_attrs: &[String]) -> Option<String> {
    if removed_tags.is_empty() && removed_attrs.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    if !removed_tags.is_empty() {
        let tags: Vec<String> = removed_tags.iter().map(|t| format!("<{t}>")).collect();
        parts.push(format!("移除标签 {}", tags.join("、")));
    }
    if !removed_attrs.is_empty() {
        parts.push(format!("移除/清理属性 {}", removed_attrs.join("、")));
    }
    Some(format!("已过滤原始 HTML：{}", parts.join("；")))
}

pub fn format_export_warning(
    failed_images: &[String],
    removed_tags: &[String],
    removed_attrs: &[String],
) -> Option<String> {
    let img_notice = format_failed_images_notice(failed_images);
    let sanitize_notice = format_sanitized_html_notice(removed_tags, removed_attrs);
    match (img_notice, sanitize_notice) {
        (Some(img), Some(san)) => Some(format!("{img}；{san}")),
        (Some(img), None) => Some(img),
        (None, Some(san)) => Some(format!("导出成功，{san}")),
        (None, None) => None,
    }
}

pub fn to_html_fragment(md: &str, base_dir: Option<&Path>, sup_sub: bool, math: bool) -> String {
    export_markdown(
        md,
        &ExportOptions {
            full_document: false,
            theme: ThemeId::ZenHorizon,
            embed_images_base64: false,
            sanitize_raw_html: false,
            base_dir: base_dir.map(Path::to_path_buf),
            sup_sub,
            math,
            math_mode: ExportMathMode::RawSource,
            fallback_title: "ThunderMD 导出".into(),
        },
    )
}

pub fn export_markdown(md: &str, opts: &ExportOptions) -> String {
    export_markdown_with_report(md, opts).html
}

pub fn export_markdown_with_report(md: &str, opts: &ExportOptions) -> ExportReport {
    let p_opts = markdown::parser_options(opts.sup_sub, opts.math);
    let toc = TocBuilder::prescan(md, p_opts);
    let mut translator = ExportEventTranslator::new(opts, toc);

    for ev in Parser::new_ext(md, p_opts) {
        translator.process_event(ev);
    }

    let (doc_title, out_events, failed_images, has_math, has_mermaid) = translator.finish();

    let mut body = String::new();
    pulldown_cmark::html::push_html(&mut body, out_events.into_iter());

    let (removed_tags, removed_attrs) = if opts.sanitize_raw_html {
        let sanitized = crate::convert::sanitize_html_with_report(&body);
        body = sanitized.html;
        (sanitized.removed_tags, sanitized.removed_attrs)
    } else {
        (Vec::new(), Vec::new())
    };

    let html = if opts.full_document {
        wrap_full_document(&doc_title, &body, opts.theme, has_math, opts.math_mode, has_mermaid)
    } else {
        body
    };
    ExportReport {
        html,
        failed_images,
        removed_tags,
        removed_attrs,
    }
}

#[derive(Clone)]
struct HeadingInfo {
    level: u8,
    text: String,
    id: String,
}

struct TocBuilder {
    headings: Vec<HeadingInfo>,
    heading_idx: usize,
    fm_title: Option<String>,
    first_h1: Option<String>,
}

impl TocBuilder {
    fn prescan(md: &str, opts: Options) -> Self {
        let (headings, fm_title, first_h1) = prescan_doc(md, opts);
        Self {
            headings,
            heading_idx: 0,
            fm_title,
            first_h1,
        }
    }

    fn doc_title(&self, fallback: &str) -> String {
        self.fm_title
            .as_deref()
            .or(self.first_h1.as_deref())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(fallback)
            .to_string()
    }

    fn next_heading_open_html(&mut self, level: u8) -> String {
        let id = self.headings.get(self.heading_idx).map(|h| h.id.as_str()).unwrap_or("");
        self.heading_idx += 1;
        format!("<h{} id=\"{}\">", level, html_escape(id))
    }

    fn render_toc_html(&self) -> String {
        render_toc_html(&self.headings)
    }

    fn is_toc_placeholder(plain: &str) -> bool {
        let upper = plain.trim().to_ascii_uppercase();
        matches!(upper.as_str(), "[TOC]" | "[[TOC]]" | "[[_TOC_]]")
    }
}

struct CodeScanState {
    active_lang: Option<String>,
    buf: String,
    has_mermaid: bool,
    theme: egui_extras::syntax_highlighting::CodeTheme,
}

impl CodeScanState {
    fn new(theme: ThemeId) -> Self {
        Self {
            active_lang: None,
            buf: String::new(),
            has_mermaid: false,
            theme: theme.spec().code.to_code_theme(14.0),
        }
    }

    fn is_active(&self) -> bool {
        self.active_lang.is_some()
    }

    fn start(&mut self, kind: CodeBlockKind<'_>) {
        let lang = match kind {
            CodeBlockKind::Fenced(info) => info.split_whitespace().next().unwrap_or("").to_string(),
            CodeBlockKind::Indented => String::new(),
        };
        self.buf.clear();
        self.active_lang = Some(lang);
    }

    fn handle_event(&mut self, ev: Event<'_>) -> Option<Event<'static>> {
        match ev {
            Event::Text(t) | Event::Code(t) => {
                self.buf.push_str(&t);
                None
            }
            Event::End(TagEnd::CodeBlock) => {
                let lang = self.active_lang.take().unwrap_or_default();
                let raw_code = self.buf.strip_suffix('\n').unwrap_or(&self.buf);
                let html = if lang.eq_ignore_ascii_case("mermaid") {
                    self.has_mermaid = true;
                    format!("<pre class=\"mermaid\">{}</pre>\n", html_escape(raw_code))
                } else {
                    render_code_html(&lang, raw_code, &self.theme)
                };
                self.buf.clear();
                Some(Event::Html(html.into()))
            }
            _ => None,
        }
    }
}

#[derive(Default)]
struct ParagraphBuffer {
    depth: usize,
    capturing: bool,
    events: Vec<Event<'static>>,
    plain: String,
}

impl ParagraphBuffer {
    fn push(&mut self, ev: Event<'static>, out: &mut Vec<Event<'static>>) {
        if self.capturing {
            self.events.push(ev);
        } else {
            out.push(ev);
        }
    }

    fn push_plain(&mut self, text: &str) {
        if self.capturing {
            self.plain.push_str(text);
        }
    }

    fn start_paragraph(&mut self, out: &mut Vec<Event<'static>>) {
        self.depth += 1;
        if !self.capturing && self.depth == 1 {
            self.capturing = true;
            self.events.clear();
            self.plain.clear();
        } else {
            self.push(Event::Start(Tag::Paragraph), out);
        }
    }

    fn end_paragraph(&mut self, toc: &TocBuilder, out: &mut Vec<Event<'static>>) {
        if self.capturing && self.depth == 1 {
            self.capturing = false;
            if TocBuilder::is_toc_placeholder(&self.plain) {
                out.push(Event::Html(toc.render_toc_html().into()));
            } else if self.events.len() == 1
                && let Event::InlineHtml(s) = &self.events[0]
                && s.starts_with("<div class=\"math display\">")
            {
                let html = format!("{s}\n");
                self.events.clear();
                out.push(Event::Html(html.into()));
            } else {
                out.push(Event::Start(Tag::Paragraph));
                emit_with_marks(std::mem::take(&mut self.events), out);
                out.push(Event::End(TagEnd::Paragraph));
            }
            self.plain.clear();
        } else {
            self.push(Event::End(TagEnd::Paragraph), out);
        }
        self.depth = self.depth.saturating_sub(1);
    }

    fn flush_remaining(&mut self, out: &mut Vec<Event<'static>>) {
        if !self.events.is_empty() {
            emit_with_marks(std::mem::take(&mut self.events), out);
        }
    }
}

struct ExportEventTranslator<'a> {
    opts: &'a ExportOptions,
    toc: TocBuilder,
    code: CodeScanState,
    para: ParagraphBuffer,
    out_events: Vec<Event<'static>>,
    failed_images: Vec<String>,
    has_math: bool,
    in_meta: bool,
    in_image: bool,
    in_media_image: bool,
    link_depth: usize,
    quote_is_alert: Vec<bool>,
}

impl<'a> ExportEventTranslator<'a> {
    fn new(opts: &'a ExportOptions, toc: TocBuilder) -> Self {
        Self {
            opts,
            toc,
            code: CodeScanState::new(opts.theme),
            para: ParagraphBuffer::default(),
            out_events: Vec::new(),
            failed_images: Vec::new(),
            has_math: false,
            in_meta: false,
            in_image: false,
            in_media_image: false,
            link_depth: 0,
            quote_is_alert: Vec::new(),
        }
    }

    fn process_event(&mut self, ev: Event<'_>) {
        if self.in_meta {
            if matches!(ev, Event::End(TagEnd::MetadataBlock(_))) {
                self.in_meta = false;
            }
            return;
        }
        if self.code.is_active() {
            if let Some(code_ev) = self.code.handle_event(ev) {
                self.para.push(code_ev, &mut self.out_events);
            }
            return;
        }
        if self.in_media_image {
            if matches!(ev, Event::End(TagEnd::Image)) {
                self.in_media_image = false;
            }
            return;
        }

        match ev {
            Event::Start(Tag::MetadataBlock(_)) => {
                self.in_meta = true;
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                self.code.start(kind);
            }
            Event::Start(Tag::Heading { level, .. }) => {
                let html = self.toc.next_heading_open_html(level as u8);
                self.out_events.push(Event::Html(html.into()));
            }
            Event::End(TagEnd::Heading(level)) => {
                self.out_events
                    .push(Event::Html(format!("</h{}>\n", level as u8).into()));
            }
            Event::Start(Tag::Paragraph) => {
                self.para.start_paragraph(&mut self.out_events);
            }
            Event::End(TagEnd::Paragraph) => {
                self.para.end_paragraph(&self.toc, &mut self.out_events);
            }
            Event::Start(Tag::BlockQuote(kind)) => {
                self.handle_blockquote_start(kind);
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                if self.quote_is_alert.pop() == Some(true) {
                    self.out_events.push(Event::Html("</div>\n".into()));
                } else {
                    self.out_events.push(Event::End(TagEnd::BlockQuote(None)));
                }
            }
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            }) => {
                self.link_depth += 1;
                self.para.push(
                    Event::Start(Tag::Link {
                        link_type,
                        dest_url: dest_url.into_string().into(),
                        title: title.into_string().into(),
                        id: id.into_string().into(),
                    }),
                    &mut self.out_events,
                );
            }
            Event::End(TagEnd::Link) => {
                self.link_depth = self.link_depth.saturating_sub(1);
                self.para.push(Event::End(TagEnd::Link), &mut self.out_events);
            }
            Event::Start(Tag::Image {
                link_type,
                dest_url,
                title,
                id,
            }) => {
                self.handle_image_start(link_type, dest_url, title, id);
            }
            Event::End(TagEnd::Image) => {
                self.in_image = false;
                self.para.push(Event::End(TagEnd::Image), &mut self.out_events);
            }
            Event::Text(t) => {
                self.handle_text(t);
            }
            Event::InlineMath(t) => {
                self.has_math = true;
                self.para.push_plain(&t);
                let h = format!(r#"<span class="math inline">\({}\)</span>"#, html_escape(&t));
                self.para.push(Event::InlineHtml(h.into()), &mut self.out_events);
            }
            Event::DisplayMath(t) => {
                self.has_math = true;
                let trimmed = t.trim();
                self.para.push_plain(trimmed);
                let h = format!(r#"<div class="math display">\[{}\]</div>"#, html_escape(trimmed));
                self.para.push(Event::InlineHtml(h.into()), &mut self.out_events);
            }
            Event::Html(h) => {
                let fixed = normalize_media_html(&h, self.opts, &mut self.failed_images);
                self.para.push(Event::Html(fixed.into()), &mut self.out_events);
            }
            Event::InlineHtml(h) => {
                let fixed = normalize_media_html(&h, self.opts, &mut self.failed_images);
                self.para.push(Event::InlineHtml(fixed.into()), &mut self.out_events);
            }
            other => {
                self.para.push(into_owned_event(other), &mut self.out_events);
            }
        }
    }

    fn handle_blockquote_start(&mut self, kind: Option<BlockQuoteKind>) {
        if let Some(k) = kind {
            self.quote_is_alert.push(true);
            let (icon, label) = alert_meta(k);
            let cls = alert_class(k);
            let h = format!(
                "<div class=\"alert alert-{cls}\">\n<p class=\"alert-title\">{icon} {}</p>\n",
                html_escape(label)
            );
            self.out_events.push(Event::Html(h.into()));
        } else {
            self.quote_is_alert.push(false);
            self.out_events.push(Event::Start(Tag::BlockQuote(None)));
        }
    }

    fn handle_image_start(
        &mut self,
        link_type: pulldown_cmark::LinkType,
        dest_url: CowStr<'_>,
        title: CowStr<'_>,
        id: CowStr<'_>,
    ) {
        if let Some(kind) = detect_media_kind(&dest_url) {
            self.in_media_image = true;
            let tag = match kind {
                crate::html_inline::MediaKind::Video => "video",
                crate::html_inline::MediaKind::Audio => "audio",
            };
            let src = html_escape(&dest_url);
            let h = format!("<{tag} controls src=\"{src}\"></{tag}>");
            self.para.push(Event::Html(h.into()), &mut self.out_events);
        } else {
            self.in_image = true;
            let final_url = if self.opts.embed_images_base64 {
                embed_image_if_local(&dest_url, self.opts.base_dir.as_deref(), &mut self.failed_images)
            } else {
                dest_url.into_string()
            };
            self.para.push(
                Event::Start(Tag::Image {
                    link_type,
                    dest_url: final_url.into(),
                    title: title.into_string().into(),
                    id: id.into_string().into(),
                }),
                &mut self.out_events,
            );
        }
    }

    fn handle_text(&mut self, t: CowStr<'_>) {
        self.para.push_plain(&t);
        if self.in_image {
            self.para
                .push(Event::Text(t.into_string().into()), &mut self.out_events);
            return;
        }
        let allow_auto = self.link_depth == 0;
        for seg in textproc::tokenize(&t, self.opts.sup_sub, allow_auto) {
            let ev = match seg {
                Segment::Plain(s) => Event::Text(s.to_owned().into()),
                Segment::MarkToggle => Event::InlineHtml("__THUNDERMD_MARK_TOGGLE__".into()),
                Segment::Sup(s) => Event::InlineHtml(format!("<sup>{}</sup>", html_escape(s)).into()),
                Segment::Sub(s) => Event::InlineHtml(format!("<sub>{}</sub>", html_escape(s)).into()),
                Segment::Emoji(e) => Event::Text(e.into()),
                Segment::Autolink { text, url } => {
                    Event::InlineHtml(format!("<a href=\"{}\">{}</a>", html_escape(&url), html_escape(text)).into())
                }
            };
            self.para.push(ev, &mut self.out_events);
        }
    }

    fn finish(mut self) -> (String, Vec<Event<'static>>, Vec<String>, bool, bool) {
        self.para.flush_remaining(&mut self.out_events);
        let doc_title = self.toc.doc_title(&self.opts.fallback_title);
        (
            doc_title,
            self.out_events,
            self.failed_images,
            self.has_math,
            self.code.has_mermaid,
        )
    }
}

fn prescan_doc(md: &str, opts: Options) -> (Vec<HeadingInfo>, Option<String>, Option<String>) {
    let mut headings = Vec::new();
    let mut used: HashMap<String, usize> = HashMap::new();
    let mut fm_title = None;
    let mut first_h1 = None;

    let mut in_meta = false;
    let mut meta_buf = String::new();
    let mut heading_lvl: Option<(u8, Option<String>)> = None;
    let mut h_buf = String::new();

    for ev in Parser::new_ext(md, opts) {
        if in_meta {
            match ev {
                Event::Text(t) => meta_buf.push_str(&t),
                Event::End(TagEnd::MetadataBlock(_)) => {
                    in_meta = false;
                    if fm_title.is_none() {
                        fm_title = extract_front_matter_title(&meta_buf);
                    }
                    meta_buf.clear();
                }
                _ => {}
            }
            continue;
        }
        if let Some((lv, explicit_id)) = heading_lvl.as_ref() {
            match ev {
                Event::Text(t) | Event::Code(t) | Event::InlineMath(t) | Event::DisplayMath(t) => {
                    h_buf.push_str(&t);
                }
                Event::SoftBreak | Event::HardBreak => h_buf.push(' '),
                Event::End(TagEnd::Heading(_)) => {
                    let clean_text = expand_emojis_in_plain(h_buf.trim());
                    let base = explicit_id.clone().unwrap_or_else(|| markdown::slugify(&clean_text));
                    let n = used.entry(base.clone()).or_insert(0);
                    let id = if *n == 0 { base } else { format!("{base}-{n}") };
                    *n += 1;
                    if *lv == 1 && first_h1.is_none() {
                        first_h1 = Some(clean_text.clone());
                    }
                    headings.push(HeadingInfo {
                        level: *lv,
                        text: clean_text,
                        id,
                    });
                    heading_lvl = None;
                    h_buf.clear();
                }
                _ => {}
            }
            continue;
        }
        match ev {
            Event::Start(Tag::MetadataBlock(_)) => {
                in_meta = true;
                meta_buf.clear();
            }
            Event::Start(Tag::Heading { level, id, .. }) => {
                heading_lvl = Some((level as u8, id.map(|s| s.into_string())));
                h_buf.clear();
            }
            _ => {}
        }
    }
    (headings, fm_title, first_h1)
}

fn expand_emojis_in_plain(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for seg in textproc::tokenize(s, false, false) {
        match seg {
            Segment::Plain(p) => out.push_str(p),
            Segment::MarkToggle => out.push_str("=="),
            Segment::Emoji(e) => out.push_str(e),
            Segment::Sup(x) | Segment::Sub(x) => out.push_str(x),
            Segment::Autolink { text, .. } => out.push_str(text),
        }
    }
    out
}

fn extract_front_matter_title(raw: &str) -> Option<String> {
    for line in raw.lines() {
        let trimmed = line.trim();
        let rest = trimmed
            .strip_prefix("title:")
            .or_else(|| trimmed.strip_prefix("title ="))
            .map(str::trim);
        if let Some(val) = rest {
            let unquoted = val.trim_matches('"').trim_matches('\'').trim();
            if !unquoted.is_empty() {
                return Some(unquoted.to_string());
            }
        }
    }
    None
}

fn emit_with_marks(buf: Vec<Event<'static>>, out: &mut Vec<Event<'static>>) {
    let total_toggles = buf
        .iter()
        .filter(|e| matches!(e, Event::InlineHtml(s) if s.as_ref() == "__THUNDERMD_MARK_TOGGLE__"))
        .count();
    let pairs = total_toggles / 2;
    let mut emitted_toggles = 0usize;
    let mut open = false;

    for ev in buf {
        if let Event::InlineHtml(ref s) = ev
            && s.as_ref() == "__THUNDERMD_MARK_TOGGLE__"
        {
            if emitted_toggles < pairs * 2 {
                emitted_toggles += 1;
                open = !open;
                out.push(Event::InlineHtml(if open { "<mark>" } else { "</mark>" }.into()));
            } else {
                out.push(Event::Text("==".into()));
            }
        } else {
            out.push(ev);
        }
    }
}

fn render_toc_html(headings: &[HeadingInfo]) -> String {
    if headings.is_empty() {
        return String::from("<nav class=\"toc\"></nav>\n");
    }
    let min_level = headings.iter().map(|h| h.level).min().unwrap_or(1);
    let mut out = String::from("<nav class=\"toc\">\n<ul>\n");
    for h in headings {
        let indent = h.level.saturating_sub(min_level) as usize;
        out.push_str(&format!(
            "<li style=\"margin-left:{}em\"><a href=\"#{}\">{}</a></li>\n",
            indent * 12 / 10,
            html_escape(&h.id),
            html_escape(&h.text)
        ));
    }
    out.push_str("</ul>\n</nav>\n");
    out
}

fn render_code_html(lang: &str, code: &str, theme: &egui_extras::syntax_highlighting::CodeTheme) -> String {
    let class_attr = if lang.is_empty() {
        String::new()
    } else {
        format!(" class=\"language-{}\"", html_escape(lang))
    };
    if !is_supported_highlight_lang(lang) {
        return format!("<pre><code{class_attr}>{}</code></pre>\n", html_escape(code));
    }
    let job = crate::code_highlight::highlight(theme, code, lang);
    let mut out = format!("<pre><code{class_attr}>");
    for sec in &job.sections {
        let range = sec.byte_range.start.0..sec.byte_range.end.0;
        let slice = job.text.get(range).unwrap_or("");
        if slice.is_empty() {
            continue;
        }
        let c = sec.format.color;
        let escaped = html_escape(slice);
        if c != eframe::egui::Color32::TRANSPARENT {
            out.push_str(&format!(
                "<span style=\"color:#{:02x}{:02x}{:02x}\">{}</span>",
                c.r(),
                c.g(),
                c.b(),
                escaped
            ));
        } else {
            out.push_str(&escaped);
        }
    }
    out.push_str("</code></pre>\n");
    out
}

fn alert_class(k: BlockQuoteKind) -> &'static str {
    match k {
        BlockQuoteKind::Note => "note",
        BlockQuoteKind::Tip => "tip",
        BlockQuoteKind::Important => "important",
        BlockQuoteKind::Warning => "warning",
        BlockQuoteKind::Caution => "caution",
    }
}

fn normalize_media_html(raw: &str, opts: &ExportOptions, failed: &mut Vec<String>) -> String {
    let mut s = raw.to_string();
    let lower = s.to_ascii_lowercase();
    for tag in ["<video", "<audio"] {
        if let Some(pos) = lower.find(tag)
            && !lower[pos..].contains("controls")
            && let Some(gt) = s[pos..].find('>')
        {
            s.insert_str(pos + gt, " controls");
            break;
        }
    }
    if opts.embed_images_base64 && lower.contains("<img") {
        // 尽量把行内 <img src="relative"> 也转换为 data URI
        if let Some(parsed) = crate::html_inline::parse_html_tag(&s)
            && parsed.name == "img"
            && let Some(src) = parsed.attr("src")
        {
            let data_url = embed_image_if_local(src, opts.base_dir.as_deref(), failed);
            if data_url != src {
                s = s.replacen(src, &data_url, 1);
            }
        }
    }
    s
}

fn embed_image_if_local(url: &str, base_dir: Option<&Path>, failed: &mut Vec<String>) -> String {
    if url.starts_with("http://")
        || url.starts_with("https://")
        || url.starts_with("data:")
        || url.starts_with("file://")
    {
        return url.to_string();
    }
    let decoded = markdown::percent_decode(url);
    let path = resolve_path(&decoded, base_dir);
    let Ok(bytes) = std::fs::read(&path) else {
        let display = if decoded.is_empty() { url.to_string() } else { decoded };
        if !failed.iter().any(|p| p == &display) {
            failed.push(display);
        }
        return url.to_string();
    };
    let mime = match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        Some("svg") => "image/svg+xml",
        _ => "application/octet-stream",
    };
    format!("data:{mime};base64,{}", base64_encode(&bytes))
}

pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = *chunk.get(1).unwrap_or(&0) as usize;
        let b2 = *chunk.get(2).unwrap_or(&0) as usize;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[(n >> 18) & 63] as char);
        out.push(TABLE[(n >> 12) & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 { TABLE[n & 63] as char } else { '=' });
    }
    out
}

fn into_owned_cow(c: CowStr<'_>) -> CowStr<'static> {
    c.into_string().into()
}

fn into_owned_tag(tag: Tag<'_>) -> Tag<'static> {
    match tag {
        Tag::Paragraph => Tag::Paragraph,
        Tag::Heading {
            level,
            id,
            classes,
            attrs,
        } => Tag::Heading {
            level,
            id: id.map(into_owned_cow),
            classes: classes.into_iter().map(into_owned_cow).collect(),
            attrs: attrs
                .into_iter()
                .map(|(k, v)| (into_owned_cow(k), v.map(into_owned_cow)))
                .collect(),
        },
        Tag::BlockQuote(k) => Tag::BlockQuote(k),
        Tag::CodeBlock(kind) => Tag::CodeBlock(match kind {
            CodeBlockKind::Indented => CodeBlockKind::Indented,
            CodeBlockKind::Fenced(info) => CodeBlockKind::Fenced(into_owned_cow(info)),
        }),
        Tag::HtmlBlock => Tag::HtmlBlock,
        Tag::List(s) => Tag::List(s),
        Tag::Item => Tag::Item,
        Tag::FootnoteDefinition(l) => Tag::FootnoteDefinition(into_owned_cow(l)),
        Tag::DefinitionList => Tag::DefinitionList,
        Tag::DefinitionListTitle => Tag::DefinitionListTitle,
        Tag::DefinitionListDefinition => Tag::DefinitionListDefinition,
        Tag::Table(a) => Tag::Table(a),
        Tag::TableHead => Tag::TableHead,
        Tag::TableRow => Tag::TableRow,
        Tag::TableCell => Tag::TableCell,
        Tag::Emphasis => Tag::Emphasis,
        Tag::Strong => Tag::Strong,
        Tag::Strikethrough => Tag::Strikethrough,
        Tag::Superscript => Tag::Superscript,
        Tag::Subscript => Tag::Subscript,
        Tag::Link {
            link_type,
            dest_url,
            title,
            id,
        } => Tag::Link {
            link_type,
            dest_url: into_owned_cow(dest_url),
            title: into_owned_cow(title),
            id: into_owned_cow(id),
        },
        Tag::Image {
            link_type,
            dest_url,
            title,
            id,
        } => Tag::Image {
            link_type,
            dest_url: into_owned_cow(dest_url),
            title: into_owned_cow(title),
            id: into_owned_cow(id),
        },
        Tag::MetadataBlock(k) => Tag::MetadataBlock(k),
    }
}

fn into_owned_event(ev: Event<'_>) -> Event<'static> {
    match ev {
        Event::Start(t) => Event::Start(into_owned_tag(t)),
        Event::End(e) => Event::End(e),
        Event::Text(s) => Event::Text(into_owned_cow(s)),
        Event::Code(s) => Event::Code(into_owned_cow(s)),
        Event::InlineMath(s) => Event::InlineMath(into_owned_cow(s)),
        Event::DisplayMath(s) => Event::DisplayMath(into_owned_cow(s)),
        Event::Html(s) => Event::Html(into_owned_cow(s)),
        Event::InlineHtml(s) => Event::InlineHtml(into_owned_cow(s)),
        Event::FootnoteReference(s) => Event::FootnoteReference(into_owned_cow(s)),
        Event::SoftBreak => Event::SoftBreak,
        Event::HardBreak => Event::HardBreak,
        Event::Rule => Event::Rule,
        Event::TaskListMarker(b) => Event::TaskListMarker(b),
    }
}

fn css_hex(c: Color32) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b())
}

const KATEX_VERSION: &str = "0.16.11";
const MERMAID_VERSION: &str = "11.6.0";

fn wrap_full_document(
    title: &str,
    body: &str,
    theme: ThemeId,
    has_math: bool,
    math_mode: ExportMathMode,
    has_mermaid: bool,
) -> String {
    let css = &theme.spec().export_css;
    let bg = css_hex(css.bg);
    let fg = css_hex(css.fg);
    let heading = css_hex(css.heading);
    let muted = css_hex(css.muted);
    let border = css_hex(css.border);
    let panel = css_hex(css.panel);
    let code_bg = css_hex(css.code_bg);
    let link = css_hex(css.link);
    let mark_bg = css_hex(css.mark_bg);
    let mark_fg = css_hex(css.mark_fg);
    let callout_bg = css_hex(css.callout_bg);
    let alert_note = css_hex(css.alerts.note);
    let alert_tip = css_hex(css.alerts.tip);
    let alert_important = css_hex(css.alerts.important);
    let alert_warning = css_hex(css.alerts.warning);
    let alert_caution = css_hex(css.alerts.caution);
    let math_css = if has_math {
        "\n  .math.display { text-align: center; margin: 1em 0; overflow-x: auto; }"
    } else {
        ""
    };
    let mermaid_css = if has_mermaid {
        "\n  pre.mermaid { background: transparent; border: none; text-align: center; }"
    } else {
        ""
    };
    let inject_katex = has_math && math_mode == ExportMathMode::KatexCdn;
    let math_head = if inject_katex {
        format!(
            "<link rel=\"stylesheet\" href=\"https://cdn.jsdelivr.net/npm/katex@{KATEX_VERSION}/dist/katex.min.css\">\n"
        )
    } else {
        String::new()
    };
    let mut extra_scripts = String::new();
    if inject_katex {
        extra_scripts.push_str(&format!(
            "<script defer src=\"https://cdn.jsdelivr.net/npm/katex@{KATEX_VERSION}/dist/katex.min.js\"></script>\n<script defer src=\"https://cdn.jsdelivr.net/npm/katex@{KATEX_VERSION}/dist/contrib/auto-render.min.js\" onload=\"renderMathInElement(document.body,{{delimiters:[{{left:'\\\\[',right:'\\\\]',display:true}},{{left:'\\\\(',right:'\\\\)',display:false}}],throwOnError:false}});\"></script>\n"
        ));
    }
    if has_mermaid {
        let mermaid_theme = if theme.is_dark() { "dark" } else { "default" };
        extra_scripts.push_str(&format!(
            "<script src=\"https://cdn.jsdelivr.net/npm/mermaid@{MERMAID_VERSION}/dist/mermaid.min.js\"></script>\n<script>mermaid.initialize({{ startOnLoad: true, theme: '{mermaid_theme}' }});</script>\n"
        ));
    }
    let light_css = &ThemeId::ZenHorizon.spec().export_css;
    let print_bg = css_hex(light_css.bg);
    let print_fg = css_hex(light_css.fg);
    let print_heading = css_hex(light_css.heading);
    let print_muted = css_hex(light_css.muted);
    let print_border = css_hex(light_css.border);
    let print_panel = css_hex(light_css.panel);
    let print_code_bg = css_hex(light_css.code_bg);
    let print_link = css_hex(light_css.link);
    let print_mark_bg = css_hex(light_css.mark_bg);
    let print_mark_fg = css_hex(light_css.mark_fg);
    let print_callout_bg = css_hex(light_css.callout_bg);
    format!(
        r#"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{}</title>
{math_head}<style>
  :root {{ color-scheme: {}; }}
  body {{ margin: 0; padding: 32px 20px 64px; background: {bg}; color: {fg}; font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", "Microsoft YaHei UI", sans-serif; line-height: 1.7; }}
  .markdown-body {{ max-width: 860px; margin: 0 auto; }}
  h1, h2, h3, h4, h5, h6 {{ color: {heading}; margin: 1.4em 0 0.6em; line-height: 1.3; }}
  h1, h2 {{ border-bottom: 1px solid {border}; padding-bottom: 0.3em; }}
  a {{ color: {link}; text-decoration: none; }}
  a:hover {{ text-decoration: underline; }}
  p, ul, ol, blockquote, pre, table, details {{ margin: 0 0 1em; }}
  code {{ background: {code_bg}; padding: 0.15em 0.4em; border-radius: 4px; font-family: Consolas, "Cascadia Mono", monospace; font-size: 0.9em; }}
  pre {{ background: {code_bg}; border: 1px solid {border}; border-radius: 8px; padding: 14px 16px; overflow-x: auto; }}
  pre code {{ background: transparent; padding: 0; font-size: 0.9em; }}
  blockquote {{ border-left: 4px solid {border}; margin-left: 0; padding: 4px 16px; color: {muted}; }}
  mark {{ background: {mark_bg}; color: {mark_fg}; padding: 0 3px; border-radius: 3px; }}
  kbd {{ background: {panel}; border: 1px solid {border}; border-radius: 4px; padding: 1px 6px; font-family: Consolas, monospace; font-size: 0.88em; }}
  table {{ border-collapse: collapse; width: 100%; }}
  th, td {{ border: 1px solid {border}; padding: 8px 12px; }}
  th {{ background: {panel}; }}
  img, video, audio {{ max-width: 100%; border-radius: 6px; }}
  details {{ background: {panel}; border: 1px solid {border}; border-radius: 6px; padding: 10px 14px; }}
  details summary {{ cursor: pointer; font-weight: 600; color: {heading}; }}
  nav.toc {{ background: {panel}; border: 1px solid {border}; border-radius: 6px; padding: 12px 18px; margin-bottom: 1.2em; }}
  nav.toc ul {{ list-style: none; padding: 0; margin: 0; }}
  .alert {{ border-left: 4px solid {alert_note}; background: {callout_bg}; padding: 10px 16px; border-radius: 0 8px 8px 0; margin-bottom: 1em; }}
  .alert-title {{ font-weight: 600; margin-bottom: 4px; }}
  .alert-note {{ border-left-color: {alert_note}; }}
  .alert-tip {{ border-left-color: {alert_tip}; }}
  .alert-important {{ border-left-color: {alert_important}; }}
  .alert-warning {{ border-left-color: {alert_warning}; }}
  .alert-caution {{ border-left-color: {alert_caution}; }}{math_css}{mermaid_css}
  @media print {{
    :root {{ color-scheme: light; }}
    body {{ background: {print_bg} !important; color: {print_fg} !important; padding: 0; }}
    .markdown-body {{ max-width: none; }}
    h1, h2, h3, h4, h5, h6 {{ color: {print_heading} !important; break-after: avoid; page-break-after: avoid; }}
    h1, h2 {{ border-bottom-color: {print_border} !important; }}
    a {{ color: {print_link} !important; }}
    code {{ background: {print_code_bg} !important; color: {print_fg} !important; }}
    pre {{ background: {print_code_bg} !important; border-color: {print_border} !important; white-space: pre-wrap; overflow-wrap: anywhere; overflow-x: visible; }}
    pre code {{ background: transparent !important; white-space: pre-wrap; overflow-wrap: anywhere; }}
    blockquote {{ border-left-color: {print_border} !important; color: {print_muted} !important; }}
    mark {{ background: {print_mark_bg} !important; color: {print_mark_fg} !important; }}
    kbd, th, details, nav.toc {{ background: {print_panel} !important; border-color: {print_border} !important; color: {print_fg} !important; }}
    td {{ border-color: {print_border} !important; }}
    .alert {{ background: {print_callout_bg} !important; color: {print_fg} !important; }}
    tr, img {{ break-inside: avoid; page-break-inside: avoid; }}
  }}
</style>
</head>
<body>
<article class="markdown-body">
{body}
</article>
{extra_scripts}</body>
</html>
"#,
        html_escape(title),
        css.color_scheme,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert;

    #[test]
    fn base64_matches_rfc4648_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn full_export_handles_front_matter_toc_mark_alerts_and_code() {
        let md = "---\ntitle: 测试导出标题\n---\n\n[TOC]\n\n# 第一节\n\n这是 ==高亮文本== 与 H~2~O。\n\n> [!NOTE]\n> 提示内容\n\n```rust\nlet x = 42;\n```\n";
        let html = export_markdown(
            md,
            &ExportOptions {
                full_document: true,
                theme: ThemeId::ZenHorizon,
                embed_images_base64: false,
                sanitize_raw_html: false,
                base_dir: None,
                sup_sub: true,
                math: true,
                math_mode: ExportMathMode::KatexCdn,
                fallback_title: "默认标题".into(),
            },
        );
        assert!(html.contains("<title>测试导出标题</title>"));
        assert!(!html.contains("title: 测试导出标题"));
        assert!(html.contains("<nav class=\"toc\">"));
        assert!(html.contains("<h1 id=\"第一节\">"));
        assert!(html.contains("<mark>高亮文本</mark>"));
        assert!(html.contains("<sub>2</sub>"));
        assert!(html.contains("alert-note"));
        assert!(html.contains("<span style=\"color:"));
    }

    /// 往返一致性测试：Markdown -> HTML 片段 -> Markdown 后比较 pulldown-cmark 事件骨架。
    fn event_skeleton(md: &str) -> Vec<String> {
        let opts = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
        let mut skel = Vec::new();
        let mut text_acc = String::new();
        let flush = |acc: &mut String, out: &mut Vec<String>| {
            let clean = acc.split_whitespace().collect::<Vec<_>>().join(" ");
            if !clean.is_empty() {
                out.push(format!("T:{clean}"));
            }
            acc.clear();
        };
        for ev in Parser::new_ext(md, opts) {
            match ev {
                Event::Text(s) | Event::Code(s) => text_acc.push_str(&s),
                Event::SoftBreak | Event::HardBreak => text_acc.push(' '),
                Event::Start(t) => {
                    flush(&mut text_acc, &mut skel);
                    let tag_name = match t {
                        Tag::Paragraph => "P".into(),
                        Tag::Heading { level, .. } => format!("H{}", level as u8),
                        Tag::List(Some(_)) => "OL".into(),
                        Tag::List(None) => "UL".into(),
                        Tag::Item => "LI".into(),
                        Tag::Table(_) => "TBL".into(),
                        Tag::TableHead => "TH".into(),
                        Tag::TableRow => "TR".into(),
                        Tag::TableCell => "TD".into(),
                        Tag::CodeBlock(_) => "CODE".into(),
                        Tag::Link { dest_url, .. } => format!("A({dest_url})"),
                        Tag::Strong => "B".into(),
                        Tag::Emphasis => "I".into(),
                        other => format!("{other:?}"),
                    };
                    skel.push(format!("+{tag_name}"));
                }
                Event::End(e) => {
                    flush(&mut text_acc, &mut skel);
                    let end_name = match e {
                        TagEnd::Paragraph => "P",
                        TagEnd::Heading(_) => "H",
                        TagEnd::List(_) => "L",
                        TagEnd::Item => "LI",
                        TagEnd::Table => "TBL",
                        TagEnd::TableHead => "TH",
                        TagEnd::TableRow => "TR",
                        TagEnd::TableCell => "TD",
                        TagEnd::CodeBlock => "CODE",
                        TagEnd::Link => "A",
                        TagEnd::Strong => "B",
                        TagEnd::Emphasis => "I",
                        _ => "OTHER",
                    };
                    skel.push(format!("-{end_name}"));
                }
                _ => {}
            }
        }
        flush(&mut text_acc, &mut skel);
        skel
    }

    #[test]
    fn markdown_html_markdown_roundtrip_preserves_structure() {
        let src = "\
# 主标题

包含 **加粗**、*斜体* 与 [示例链接](https://example.com) 的段落。

## 子列表与表格

- 列表项一
- 列表项二

| 列甲 | 列乙 |
| --- | --- |
| A | B |

```rust
fn demo() {}
```
";
        let html = to_html_fragment(src, None, false, true);
        let back_md = convert::html_to_markdown(&html);
        assert_eq!(event_skeleton(src), event_skeleton(&back_md));
    }

    #[test]
    fn export_heading_explicit_anchor_sets_id_and_strips_attr_text() {
        let md = "# 标题 {#my-id}\n\n[TOC]\n";
        let html = export_markdown(
            md,
            &ExportOptions {
                full_document: true,
                theme: ThemeId::ZenHorizon,
                embed_images_base64: false,
                sanitize_raw_html: false,
                base_dir: None,
                sup_sub: false,
                math: true,
                math_mode: ExportMathMode::KatexCdn,
                fallback_title: "默认标题".into(),
            },
        );
        assert!(
            html.contains("<h1 id=\"my-id\">标题</h1>"),
            "HTML 中未找到预期标题 id：\n{html}"
        );
        assert!(
            !html.contains("{#my-id}"),
            "标题文字或 HTML 不应残留 {{#my-id}}：\n{html}"
        );
        assert!(
            html.contains("<a href=\"#my-id\">标题</a>"),
            "TOC 应链接到 #my-id：\n{html}"
        );

        let frag = to_html_fragment("# 标题 {#my-id}", None, false, true);
        assert!(frag.contains("<h1 id=\"my-id\">标题</h1>"));
        assert!(!frag.contains("{#my-id}"));
    }

    #[test]
    fn embed_images_collects_missing_files_and_formats_notice_up_to_five() {
        let dir = std::env::temp_dir().join(format!("thundermd_export_img_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let md = "\
![remote](https://example.com/ok.png)
![m1](missing1.png)
![m2](missing2.png)
![m3](missing3.png)
![m4](missing4.png)
![m5](missing5.png)
![m1_dup](missing1.png)
<img src=\"missing6.png\" alt=\"m6\">
";
        let report = export_markdown_with_report(
            md,
            &ExportOptions {
                full_document: true,
                theme: ThemeId::ZenHorizon,
                embed_images_base64: true,
                sanitize_raw_html: false,
                base_dir: Some(dir.clone()),
                sup_sub: false,
                math: true,
                math_mode: ExportMathMode::KatexCdn,
                fallback_title: "导出测试".into(),
            },
        );

        assert!(report.html.contains("src=\"missing1.png\""));
        assert!(report.html.contains("src=\"https://example.com/ok.png\""));
        assert_eq!(
            report.failed_images,
            vec![
                "missing1.png",
                "missing2.png",
                "missing3.png",
                "missing4.png",
                "missing5.png",
                "missing6.png"
            ]
        );

        let notice = format_failed_images_notice(&report.failed_images).unwrap();
        assert_eq!(
            notice,
            "导出成功，但有 6 张图片无法内嵌：missing1.png、missing2.png、missing3.png、missing4.png、missing5.png 等"
        );
        assert!(!notice.contains("missing6.png"));

        let notice_two = format_failed_images_notice(&report.failed_images[..2]).unwrap();
        assert_eq!(
            notice_two,
            "导出成功，但有 2 张图片无法内嵌：missing1.png、missing2.png"
        );
        assert!(format_failed_images_notice(&[]).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_raw_html_preserved_by_default_and_sanitized_when_enabled() {
        let md = "\
# 安全导出

<iframe src=\"https://example.com/embed\"></iframe>
<svg width=\"16\" height=\"16\" onload=\"alert(1)\"><circle r=\"4\"/></svg>
<img src=\"x\" onerror=\"alert(1)\" alt=\"img\">
<a href=\"javascript:alert(1)\">bad</a>
<span style=\"width:expression(alert(1)); color:red\">红字</span>

```rust
let html = \"<script>not_executed</script>\";
```
";

        // 1. 默认关闭过滤：保留原始 <iframe> / <svg> 等，不产生移除清单
        let raw_report = export_markdown_with_report(
            md,
            &ExportOptions {
                full_document: false,
                theme: ThemeId::ZenHorizon,
                embed_images_base64: false,
                sanitize_raw_html: false,
                base_dir: None,
                sup_sub: false,
                math: true,
                math_mode: ExportMathMode::KatexCdn,
                fallback_title: "默认导出".into(),
            },
        );
        assert!(raw_report.html.contains("<iframe"));
        assert!(raw_report.html.contains("<svg"));
        assert!(raw_report.removed_tags.is_empty());
        assert!(raw_report.removed_attrs.is_empty());

        // 2. 开启过滤：移除危险标签与属性，保留安全内容与代码块，并返回完整清单提示
        let safe_report = export_markdown_with_report(
            md,
            &ExportOptions {
                full_document: true,
                theme: ThemeId::ZenHorizon,
                embed_images_base64: false,
                sanitize_raw_html: true,
                base_dir: None,
                sup_sub: false,
                math: true,
                math_mode: ExportMathMode::KatexCdn,
                fallback_title: "安全导出".into(),
            },
        );
        assert!(!safe_report.html.contains("<iframe"));
        assert!(!safe_report.html.contains("<svg"));
        assert!(!safe_report.html.contains("onerror"));
        assert!(!safe_report.html.contains("javascript:alert"));
        assert!(!safe_report.html.contains("expression("));
        // 完整 HTML 文档主题 <style> 不受影响，正文代码块与安全 style 保留
        assert!(safe_report.html.contains("<style>"));
        assert!(safe_report.html.contains("not_executed"));
        assert!(safe_report.html.contains(r#"style="color:red""#));
        assert!(safe_report.removed_tags.contains(&"iframe".to_string()));
        assert!(safe_report.removed_tags.contains(&"svg".to_string()));
        assert!(safe_report.removed_attrs.contains(&"onerror".to_string()));
        assert!(safe_report.removed_attrs.contains(&"href".to_string()));
        assert!(safe_report.removed_attrs.contains(&"style".to_string()));

        let warn = format_export_warning(&[], &safe_report.removed_tags, &safe_report.removed_attrs).unwrap();
        assert!(warn.contains("<iframe>"));
        assert!(warn.contains("<svg>"));
        assert!(warn.contains("onerror"));
        assert!(warn.contains("href"));
        assert!(warn.contains("style"));

        let combined = format_export_warning(
            &["missing.png".to_string()],
            &safe_report.removed_tags,
            &safe_report.removed_attrs,
        )
        .unwrap();
        assert!(combined.contains("missing.png"));
        assert!(combined.contains("<iframe>"));
    }

    #[test]
    fn export_sanitization_has_zero_false_positives_on_normal_markdown() {
        let md = "\
# 正常文档

[TOC]

> [!NOTE]
> 这是一条提示块

- [x] 完成事项
- [ ] 待办事项

<span style=\"color:red\">红字</span>

```rust
fn main() {
    let html = \"<script>x</script>\";
}
```
";
        let report = export_markdown_with_report(
            md,
            &ExportOptions {
                full_document: true,
                theme: ThemeId::ZenHorizon,
                embed_images_base64: false,
                sanitize_raw_html: true,
                base_dir: None,
                sup_sub: false,
                math: true,
                math_mode: ExportMathMode::KatexCdn,
                fallback_title: "正常文档".into(),
            },
        );
        assert!(
            report.removed_tags.is_empty(),
            "不应误删标签: {:?}",
            report.removed_tags
        );
        assert!(
            report.removed_attrs.is_empty(),
            "不应误删属性: {:?}",
            report.removed_attrs
        );
        assert!(format_export_warning(&[], &report.removed_tags, &report.removed_attrs).is_none());
        assert!(report.html.contains(r#"<nav class="toc">"#));
        assert!(report.html.contains("alert-note"));
        assert!(report.html.contains(r#"style="color:red""#));
        assert!(report.html.contains("type=\"checkbox\""));
    }

    #[test]
    fn snapshot_rich_markdown_fragment_exact() {
        let md = "\
---
title: 快照文档
---

[TOC]

# 一级标题 :rocket:

## 重复标题

## 重复标题

### 自定义锚点 {#custom-anchor}

正文包含 ==高亮==、x^2^、H~2~O、裸链接 https://example.com/a 与 [链接内 https://b.test](https://b.test)。

> [!TIP]
> 提示块内容

> 普通引用

```rust
let n = 1;
```

```txt
plain & <tag>
```

    indented_code()

![图片 alt ==不转标记==](img.png)

![演示视频](demo.mp4)

![演示音频](clip.mp3)

<video src=\"v.mp4\"></video>

<audio src=\"a.mp3\" controls></audio>

- [x] 已完成
- [ ] 待办

| 列A | 列B |
| --- | --- |
| 1 | 2 |
";
        let actual = export_markdown(
            md,
            &ExportOptions {
                full_document: false,
                theme: ThemeId::ZenHorizon,
                embed_images_base64: false,
                sanitize_raw_html: false,
                base_dir: None,
                sup_sub: true,
                math: true,
                math_mode: ExportMathMode::KatexCdn,
                fallback_title: "回退标题".into(),
            },
        );
        let expected = "<nav class=\"toc\">\n<ul>\n<li style=\"margin-left:0em\"><a href=\"#一级标题-\">一级标题 🚀</a></li>\n<li style=\"margin-left:1em\"><a href=\"#重复标题\">重复标题</a></li>\n<li style=\"margin-left:1em\"><a href=\"#重复标题-1\">重复标题</a></li>\n<li style=\"margin-left:2em\"><a href=\"#custom-anchor\">自定义锚点</a></li>\n</ul>\n</nav>\n<h1 id=\"一级标题-\">一级标题 🚀</h1>\n<h2 id=\"重复标题\">重复标题</h2>\n<h2 id=\"重复标题-1\">重复标题</h2>\n<h3 id=\"custom-anchor\">自定义锚点</h3>\n<p>正文包含 <mark>高亮</mark>、x^2^、H<sub>2</sub>O、裸链接 <a href=\"https://example.com/a\">https://example.com/a</a> 与 <a href=\"https://b.test\">链接内 https://b.test</a>。</p>\n<div class=\"alert alert-tip\">\n<p class=\"alert-title\">💡 提示 Tip</p>\n<p>提示块内容</p>\n</div>\n<blockquote>\n<p>普通引用</p>\n</blockquote>\n<pre><code class=\"language-rust\"><span style=\"color:#9a3412\">let</span> <span style=\"color:#0f766e\">n</span> <span style=\"color:#57534e\">=</span> <span style=\"color:#0f766e\">1</span><span style=\"color:#57534e\">;</span></code></pre>\n<pre><code class=\"language-txt\">plain &amp; &lt;tag&gt;</code></pre>\n<pre><code>indented_code()</code></pre>\n<p><img src=\"img.png\" alt=\"图片 alt ==不转标记==\" /></p>\n<p><video controls src=\"demo.mp4\"></video></p>\n<p><audio controls src=\"clip.mp3\"></audio></p>\n<p><video src=\"v.mp4\" controls></video></p>\n<p><audio src=\"a.mp3\" controls></audio></p>\n<ul>\n<li><input disabled=\"\" type=\"checkbox\" checked=\"\"/>\n已完成</li>\n<li><input disabled=\"\" type=\"checkbox\"/>\n待办</li>\n</ul>\n<table><thead><tr><th>列A</th><th>列B</th></tr></thead><tbody>\n<tr><td>1</td><td>2</td></tr>\n</tbody></table>\n";
        assert_eq!(actual, expected);
    }

    #[test]
    fn snapshot_full_document_zen_horizon_exact() {
        let md = "\
---
title: \"完整文档标题\"
---

[TOC]

# 章节一

> [!WARNING]
> 注意事项

```rust
fn hi() {}
```
";
        let actual = export_markdown(
            md,
            &ExportOptions {
                full_document: true,
                theme: ThemeId::ZenHorizon,
                embed_images_base64: false,
                sanitize_raw_html: false,
                base_dir: None,
                sup_sub: false,
                math: true,
                math_mode: ExportMathMode::KatexCdn,
                fallback_title: "默认标题".into(),
            },
        );
        let expected = concat!(
            "<!DOCTYPE html>\n",
            "<html lang=\"zh-CN\">\n",
            "<head>\n",
            "<meta charset=\"utf-8\">\n",
            "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n",
            "<title>完整文档标题</title>\n",
            "<style>\n",
            "  :root { color-scheme: light; }\n",
            "  body { margin: 0; padding: 32px 20px 64px; background: #faf9f5; color: #1c1917; font-family: -apple-system, BlinkMacSystemFont, \"Segoe UI\", \"Microsoft YaHei UI\", sans-serif; line-height: 1.7; }\n",
            "  .markdown-body { max-width: 860px; margin: 0 auto; }\n",
            "  h1, h2, h3, h4, h5, h6 { color: #110f0e; margin: 1.4em 0 0.6em; line-height: 1.3; }\n",
            "  h1, h2 { border-bottom: 1px solid #e5e0d5; padding-bottom: 0.3em; }\n",
            "  a { color: #ea580c; text-decoration: none; }\n",
            "  a:hover { text-decoration: underline; }\n",
            "  p, ul, ol, blockquote, pre, table, details { margin: 0 0 1em; }\n",
            "  code { background: #f2efe7; padding: 0.15em 0.4em; border-radius: 4px; font-family: Consolas, \"Cascadia Mono\", monospace; font-size: 0.9em; }\n",
            "  pre { background: #f2efe7; border: 1px solid #e5e0d5; border-radius: 8px; padding: 14px 16px; overflow-x: auto; }\n",
            "  pre code { background: transparent; padding: 0; font-size: 0.9em; }\n",
            "  blockquote { border-left: 4px solid #e5e0d5; margin-left: 0; padding: 4px 16px; color: #78716c; }\n",
            "  mark { background: #fef08a; color: #1c1917; padding: 0 3px; border-radius: 3px; }\n",
            "  kbd { background: #ffffff; border: 1px solid #e5e0d5; border-radius: 4px; padding: 1px 6px; font-family: Consolas, monospace; font-size: 0.88em; }\n",
            "  table { border-collapse: collapse; width: 100%; }\n",
            "  th, td { border: 1px solid #e5e0d5; padding: 8px 12px; }\n",
            "  th { background: #ffffff; }\n",
            "  img, video, audio { max-width: 100%; border-radius: 6px; }\n",
            "  details { background: #ffffff; border: 1px solid #e5e0d5; border-radius: 6px; padding: 10px 14px; }\n",
            "  details summary { cursor: pointer; font-weight: 600; color: #110f0e; }\n",
            "  nav.toc { background: #ffffff; border: 1px solid #e5e0d5; border-radius: 6px; padding: 12px 18px; margin-bottom: 1.2em; }\n",
            "  nav.toc ul { list-style: none; padding: 0; margin: 0; }\n",
            "  .alert { border-left: 4px solid #0284c7; background: #f2efe7; padding: 10px 16px; border-radius: 0 8px 8px 0; margin-bottom: 1em; }\n",
            "  .alert-title { font-weight: 600; margin-bottom: 4px; }\n",
            "  .alert-note { border-left-color: #0284c7; }\n",
            "  .alert-tip { border-left-color: #f97316; }\n",
            "  .alert-important { border-left-color: #7c3aed; }\n",
            "  .alert-warning { border-left-color: #d97706; }\n",
            "  .alert-caution { border-left-color: #dc2626; }\n",
            "  @media print {\n",
            "    :root { color-scheme: light; }\n",
            "    body { background: #faf9f5 !important; color: #1c1917 !important; padding: 0; }\n",
            "    .markdown-body { max-width: none; }\n",
            "    h1, h2, h3, h4, h5, h6 { color: #110f0e !important; break-after: avoid; page-break-after: avoid; }\n",
            "    h1, h2 { border-bottom-color: #e5e0d5 !important; }\n",
            "    a { color: #ea580c !important; }\n",
            "    code { background: #f2efe7 !important; color: #1c1917 !important; }\n",
            "    pre { background: #f2efe7 !important; border-color: #e5e0d5 !important; white-space: pre-wrap; overflow-wrap: anywhere; overflow-x: visible; }\n",
            "    pre code { background: transparent !important; white-space: pre-wrap; overflow-wrap: anywhere; }\n",
            "    blockquote { border-left-color: #e5e0d5 !important; color: #78716c !important; }\n",
            "    mark { background: #fef08a !important; color: #1c1917 !important; }\n",
            "    kbd, th, details, nav.toc { background: #ffffff !important; border-color: #e5e0d5 !important; color: #1c1917 !important; }\n",
            "    td { border-color: #e5e0d5 !important; }\n",
            "    .alert { background: #f2efe7 !important; color: #1c1917 !important; }\n",
            "    tr, img { break-inside: avoid; page-break-inside: avoid; }\n",
            "  }\n",
            "</style>\n",
            "</head>\n",
            "<body>\n",
            "<article class=\"markdown-body\">\n",
            "<nav class=\"toc\">\n",
            "<ul>\n",
            "<li style=\"margin-left:0em\"><a href=\"#章节一\">章节一</a></li>\n",
            "</ul>\n",
            "</nav>\n",
            "<h1 id=\"章节一\">章节一</h1>\n",
            "<div class=\"alert alert-warning\">\n",
            "<p class=\"alert-title\">⚠ 警告 Warning</p>\n",
            "<p>注意事项</p>\n",
            "</div>\n",
            "<pre><code class=\"language-rust\"><span style=\"color:#9a3412\">fn</span> <span style=\"color:#ea580c\">hi</span><span style=\"color:#57534e\">()</span> <span style=\"color:#57534e\">{}</span></code></pre>\n\n",
            "</article>\n",
            "</body>\n",
            "</html>\n",
        );
        assert_eq!(actual, expected);
    }

    #[test]
    fn snapshot_unpaired_marks_and_title_fallback_exact() {
        let md_h1 = "\
[[TOC]]

# 首个一级标题

==成对== 与 ==未闭合

==**加粗高亮**==
";
        let html_h1 = export_markdown(
            md_h1,
            &ExportOptions {
                full_document: true,
                theme: ThemeId::ZenHorizon,
                embed_images_base64: false,
                sanitize_raw_html: false,
                base_dir: None,
                sup_sub: false,
                math: true,
                math_mode: ExportMathMode::KatexCdn,
                fallback_title: "兜底标题".into(),
            },
        );
        let md_fallback = "[[_TOC_]]\n\n## 二级标题\n\n普通段落。\n";
        let html_fallback = export_markdown(
            md_fallback,
            &ExportOptions {
                full_document: true,
                theme: ThemeId::ZenHorizon,
                embed_images_base64: false,
                sanitize_raw_html: false,
                base_dir: None,
                sup_sub: false,
                math: true,
                math_mode: ExportMathMode::KatexCdn,
                fallback_title: "兜底标题".into(),
            },
        );
        assert!(html_h1.contains("<title>首个一级标题</title>"));
        assert!(html_h1.ends_with(
            "<nav class=\"toc\">\n<ul>\n<li style=\"margin-left:0em\"><a href=\"#首个一级标题\">首个一级标题</a></li>\n</ul>\n</nav>\n<h1 id=\"首个一级标题\">首个一级标题</h1>\n<p><mark>成对</mark> 与 ==未闭合</p>\n<p><mark><strong>加粗高亮</strong></mark></p>\n\n</article>\n</body>\n</html>\n"
        ));
        assert!(html_fallback.contains("<title>兜底标题</title>"));
        assert!(html_fallback.ends_with(
            "<nav class=\"toc\">\n<ul>\n<li style=\"margin-left:0em\"><a href=\"#二级标题\">二级标题</a></li>\n</ul>\n</nav>\n<h2 id=\"二级标题\">二级标题</h2>\n<p>普通段落。</p>\n\n</article>\n</body>\n</html>\n"
        ));
    }

    #[test]
    fn export_math_outputs_escaped_tags_and_injects_katex_only_when_needed() {
        let md_with_math = "行内 $x < y & z$ 与价格 $5 和 $10。\n\n$$\n\\frac{a}{b} > 0\n$$\n";
        let md_without_math = "只有价格 $5 和 $10，没有公式。\n";

        // 1. 有公式 + KatexCdn：输出转义公式标签，并注入固定版本 KaTeX CSS/JS/auto-render
        let katex_html = export_markdown(
            md_with_math,
            &ExportOptions {
                full_document: true,
                theme: ThemeId::ZenHorizon,
                embed_images_base64: false,
                sanitize_raw_html: false,
                base_dir: None,
                sup_sub: false,
                math: true,
                math_mode: ExportMathMode::KatexCdn,
                fallback_title: "数学测试".into(),
            },
        );
        assert!(katex_html.contains(r#"<span class="math inline">\(x &lt; y &amp; z\)</span>"#));
        assert!(katex_html.contains(r#"<div class="math display">\[\frac{a}{b} &gt; 0\]</div>"#));
        assert!(katex_html.contains("价格 $5 和 $10"));
        assert!(katex_html.contains(&format!("katex@{KATEX_VERSION}/dist/katex.min.css")));
        assert!(katex_html.contains(&format!("katex@{KATEX_VERSION}/dist/katex.min.js")));
        assert!(katex_html.contains(&format!("katex@{KATEX_VERSION}/dist/contrib/auto-render.min.js")));

        // 2. 有公式 + RawSource：保留转义公式标签，不注入任何 KaTeX 脚本/样式
        let raw_html = export_markdown(
            md_with_math,
            &ExportOptions {
                full_document: true,
                theme: ThemeId::ZenHorizon,
                embed_images_base64: false,
                sanitize_raw_html: false,
                base_dir: None,
                sup_sub: false,
                math: true,
                math_mode: ExportMathMode::RawSource,
                fallback_title: "数学测试".into(),
            },
        );
        assert!(raw_html.contains(r#"<span class="math inline">\(x &lt; y &amp; z\)</span>"#));
        assert!(raw_html.contains(r#"<div class="math display">\[\frac{a}{b} &gt; 0\]</div>"#));
        assert!(!raw_html.contains("katex.min.css"));
        assert!(!raw_html.contains("katex.min.js"));
        assert!(!raw_html.contains("auto-render.min.js"));

        // 3. 文档中无公式（哪怕开启 KatexCdn 且含价格 $5 和 $10）：不注入 KaTeX
        let no_math_html = export_markdown(
            md_without_math,
            &ExportOptions {
                full_document: true,
                theme: ThemeId::ZenHorizon,
                embed_images_base64: false,
                sanitize_raw_html: false,
                base_dir: None,
                sup_sub: false,
                math: true,
                math_mode: ExportMathMode::KatexCdn,
                fallback_title: "无公式".into(),
            },
        );
        assert!(no_math_html.contains("价格 $5 和 $10"));
        assert!(!no_math_html.contains("katex"));
        assert!(!no_math_html.contains("math inline"));
    }

    #[test]
    fn export_mermaid_escapes_html_and_injects_script_with_theme_only_when_present() {
        let md_mermaid = "```Mermaid\ngraph LR\n    A[\"x < y & z\"] --> B\n```\n";
        let light_html = export_markdown(
            md_mermaid,
            &ExportOptions {
                full_document: true,
                theme: ThemeId::ZenHorizon,
                embed_images_base64: false,
                sanitize_raw_html: false,
                base_dir: None,
                sup_sub: false,
                math: true,
                math_mode: ExportMathMode::KatexCdn,
                fallback_title: "Mermaid 浅色".into(),
            },
        );
        assert!(
            light_html.contains("<pre class=\"mermaid\">graph LR\n    A[&quot;x &lt; y &amp; z&quot;] --&gt; B</pre>")
        );
        assert!(light_html.contains(&format!("mermaid@{MERMAID_VERSION}/dist/mermaid.min.js")));
        assert!(light_html.contains("mermaid.initialize({ startOnLoad: true, theme: 'default' });"));

        let dark_html = export_markdown(
            md_mermaid,
            &ExportOptions {
                full_document: true,
                theme: ThemeId::CarbonGold,
                embed_images_base64: false,
                sanitize_raw_html: false,
                base_dir: None,
                sup_sub: false,
                math: true,
                math_mode: ExportMathMode::KatexCdn,
                fallback_title: "Mermaid 深色".into(),
            },
        );
        assert!(dark_html.contains("mermaid.initialize({ startOnLoad: true, theme: 'dark' });"));

        let plain_html = export_markdown(
            "```rust\nlet x = 1;\n```\n",
            &ExportOptions {
                full_document: true,
                theme: ThemeId::CarbonGold,
                embed_images_base64: false,
                sanitize_raw_html: false,
                base_dir: None,
                sup_sub: false,
                math: true,
                math_mode: ExportMathMode::KatexCdn,
                fallback_title: "无 Mermaid".into(),
            },
        );
        assert!(!plain_html.contains("mermaid"));
    }

    #[test]
    fn export_highlights_newly_added_languages() {
        let md = "```go\npackage main\nfunc main() {}\n```\n\n```html\n<div class=\"x\">ok</div>\n```\n";
        let html = to_html_fragment(md, None, false, true);
        assert!(html.contains(r#"<code class="language-go"><span style="color:"#));
        assert!(html.contains(r#"<code class="language-html"><span style="color:"#));
    }

    #[test]
    fn full_export_includes_media_print_rules_and_forces_light_print_palette() {
        let html = export_markdown(
            "# 标题\n\n```rust\nlet long_line = 1;\n```\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n",
            &ExportOptions {
                full_document: true,
                theme: ThemeId::CarbonGold,
                embed_images_base64: false,
                sanitize_raw_html: false,
                base_dir: None,
                sup_sub: false,
                math: true,
                math_mode: ExportMathMode::KatexCdn,
                fallback_title: "打印测试".into(),
            },
        );
        let (_, print_css) = html.split_once("@media print").expect("应包含 @media print 规则");
        assert!(print_css.contains("color-scheme: light"));
        assert!(print_css.contains("#faf9f5"));
        assert!(print_css.contains("#1c1917"));
        assert!(print_css.contains("white-space: pre-wrap"));
        assert!(print_css.contains("overflow-wrap: anywhere"));
        assert!(print_css.contains("break-after: avoid"));
        assert!(print_css.contains("page-break-after: avoid"));
        assert!(print_css.contains("break-inside: avoid"));
    }
}
