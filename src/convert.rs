//! HTML ↔ Markdown 清理与转换。

use htmd::node::{Node, NodeType};
use regex::Regex;
use std::sync::OnceLock;

/// HTML DOM 安全过滤结果：包含过滤后的 HTML 以及被移除的标签/属性去重清单。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SanitizeReport {
    pub html: String,
    pub removed_tags: Vec<String>,
    pub removed_attrs: Vec<String>,
}

fn push_unique(list: &mut Vec<String>, item: String) {
    if !list.iter().any(|existing| existing == &item) {
        list.push(item);
    }
}

/// 判断是否为必须整节点连同内容一并移除的危险 HTML 标签（大小写不敏感）。
pub fn is_dangerous_tag(tag: &str) -> bool {
    matches!(
        tag.to_ascii_lowercase().as_str(),
        "script"
            | "style"
            | "noscript"
            | "iframe"
            | "object"
            | "embed"
            | "svg"
            | "math"
            | "form"
            | "base"
            | "meta"
            | "link"
    )
}

fn is_void_tag(tag_lower: &str) -> bool {
    matches!(
        tag_lower,
        "area" | "br" | "col" | "hr" | "img" | "input" | "param" | "source" | "track" | "wbr"
    )
}

fn is_url_attr(attr_lower: &str) -> bool {
    matches!(
        attr_lower,
        "href" | "src" | "xlink:href" | "action" | "formaction" | "poster"
    )
}

/// URL 白名单校验：仅允许 `http:`、`https:`、`mailto:`、相对路径/锚点，以及非 SVG 的 `data:image/`。
pub(crate) fn is_safe_url(raw: &str) -> bool {
    // 剥离 ASCII 控制字符（如 Tab / 换行）防止 `java\tscript:` 绕过协议识别
    let cleaned: String = raw.chars().filter(|c| !c.is_ascii_control()).collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return true;
    }

    let Some(sep_idx) = trimmed.find([':', '/', '?', '#']) else {
        return true;
    };
    if trimmed.as_bytes()[sep_idx] != b':' {
        // 先出现 `/`、`?` 或 `#` 说明是相对路径、查询串或页内锚点
        return true;
    }

    let scheme = trimmed[..sep_idx].trim().to_ascii_lowercase();
    match scheme.as_str() {
        "http" | "https" | "mailto" => true,
        "data" => {
            let rest = trimmed[sep_idx + 1..].trim_start().to_ascii_lowercase();
            rest.starts_with("image/") && !rest.starts_with("image/svg")
        }
        _ => false,
    }
}

/// 按顶层 `;` 切分 CSS 行内样式声明（感知引号、圆括号与反斜杠转义，避免截断 `data:image/png;base64,...`）。
fn split_css_declarations(raw: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let bytes = raw.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    let mut paren_depth = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            i += 1;
            if let Some(ch) = raw[i..].chars().next() {
                i += ch.len_utf8();
            }
            continue;
        }
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' | b'"' => quote = Some(b),
            b'(' => paren_depth += 1,
            b')' => paren_depth = paren_depth.saturating_sub(1),
            b';' if paren_depth == 0 => {
                parts.push(&raw[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < raw.len() {
        parts.push(&raw[start..]);
    }
    parts
}

fn strip_css_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find("/*") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 2..];
        if let Some(end) = after.find("*/") {
            rest = &after[end + 2..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

/// 解码 CSS 反斜杠转义并去掉控制字符、转为小写，用于对抗 `\65 xpression(...)` 等混淆写法。
fn normalize_css_for_check(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            let mut hex = String::new();
            while hex.len() < 6 && chars.peek().is_some_and(|ch| ch.is_ascii_hexdigit()) {
                hex.push(chars.next().unwrap());
            }
            if !hex.is_empty() {
                // CSS 规范：十六进制转义后允许紧跟一个空白分隔符
                if chars
                    .peek()
                    .is_some_and(|ch| matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0c'))
                {
                    chars.next();
                }
                if let Ok(code) = u32::from_str_radix(&hex, 16)
                    && let Some(decoded) = char::from_u32(code)
                    && !decoded.is_ascii_control()
                {
                    out.push(decoded.to_ascii_lowercase());
                }
            } else if let Some(next_ch) = chars.next()
                && !next_ch.is_ascii_control()
            {
                out.push(next_ch.to_ascii_lowercase());
            }
        } else if !c.is_ascii_control() {
            out.push(c.to_ascii_lowercase());
        }
    }
    out
}

fn is_css_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')
}

fn has_unsafe_css_url(norm: &str) -> bool {
    let bytes = norm.as_bytes();
    let mut i = 0usize;
    while i + 4 <= bytes.len() {
        if bytes[i..].starts_with(b"url") && (i == 0 || !is_css_ident_char(bytes[i - 1])) {
            let mut j = i + 3;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'(' {
                j += 1;
                let arg_start = j;
                let mut quote: Option<u8> = None;
                let mut depth = 1usize;
                while j < bytes.len() && depth > 0 {
                    let b = bytes[j];
                    if let Some(q) = quote {
                        if b == q {
                            quote = None;
                        }
                    } else {
                        match b {
                            b'\'' | b'"' => quote = Some(b),
                            b'(' => depth += 1,
                            b')' => depth -= 1,
                            _ => {}
                        }
                    }
                    if depth > 0 {
                        j += 1;
                    }
                }
                if depth > 0 {
                    // 未闭合的 `url(` 视为异常/可疑声明
                    return true;
                }
                let raw_inner = norm[arg_start..j].trim();
                let unquoted = raw_inner
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .or_else(|| raw_inner.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
                    .unwrap_or(raw_inner);
                if !is_safe_url(unquoted) {
                    return true;
                }
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    false
}

fn is_safe_css_declaration(no_comments: &str) -> bool {
    let norm = normalize_css_for_check(no_comments);
    let compact: String = norm.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    if compact.contains("expression(")
        || compact.contains("-moz-binding")
        || compact.contains("behavior:")
        || compact.contains("@import")
    {
        return false;
    }
    !has_unsafe_css_url(&norm)
}

/// 清理 `style` 属性值中的 `expression()`、不安全 `url(...)` 等声明。
/// 返回 `(清理后的样式, 是否剥离了不安全声明)`。
fn sanitize_style_attr(raw: &str) -> (Option<String>, bool) {
    let mut kept: Vec<String> = Vec::new();
    let mut modified = false;

    for decl in split_css_declarations(raw) {
        let no_comments = strip_css_comments(decl);
        let trimmed = no_comments.trim();
        if trimmed.is_empty() {
            continue;
        }
        if is_safe_css_declaration(trimmed) {
            kept.push(trimmed.to_string());
        } else {
            modified = true;
        }
    }

    if kept.is_empty() {
        (None, modified)
    } else {
        (Some(kept.join("; ")), modified)
    }
}

fn collect_stripped_container_attrs(node: &Node<'_>, report: &mut SanitizeReport) {
    for (name, val) in node.attrs().iter() {
        let name_lower = name.to_ascii_lowercase();
        if name_lower.starts_with("on")
            || name_lower == "srcdoc"
            || (is_url_attr(&name_lower) && !is_safe_url(val))
            || (name_lower == "style" && sanitize_style_attr(val).1)
        {
            push_unique(&mut report.removed_attrs, name_lower);
        }
    }
}

fn sanitize_node(node: &Node<'_>, extra_skip_tags: &[&str], report: &mut SanitizeReport) {
    match node.node_type() {
        NodeType::Document => {
            for ch in node.children().iter() {
                sanitize_node(&ch, extra_skip_tags, report);
            }
        }
        NodeType::Text => {
            if let Some(t) = node.text() {
                report.html.push_str(&crate::textproc::html_escape(&t));
            }
        }
        NodeType::Element => {
            let tag_lower = node.tag_name().unwrap_or("").to_ascii_lowercase();
            // `html5ever::parse_document` 会为片段补全 html/head/body 容器，此处只透传其子节点
            if matches!(tag_lower.as_str(), "html" | "head" | "body") {
                if extra_skip_tags.iter().any(|s| s.eq_ignore_ascii_case(&tag_lower)) {
                    return;
                }
                collect_stripped_container_attrs(node, report);
                for ch in node.children().iter() {
                    sanitize_node(&ch, extra_skip_tags, report);
                }
                return;
            }
            if is_dangerous_tag(&tag_lower) {
                push_unique(&mut report.removed_tags, tag_lower);
                return;
            }
            if extra_skip_tags.iter().any(|s| s.eq_ignore_ascii_case(&tag_lower)) {
                return;
            }

            report.html.push('<');
            report.html.push_str(&tag_lower);
            for (name, val) in node.attrs().iter() {
                let name_lower = name.to_ascii_lowercase();
                if name_lower.starts_with("on") || name_lower == "srcdoc" {
                    push_unique(&mut report.removed_attrs, name_lower);
                    continue;
                }
                if is_url_attr(&name_lower) && !is_safe_url(val) {
                    push_unique(&mut report.removed_attrs, name_lower);
                    continue;
                }
                if name_lower == "style" {
                    let (cleaned_opt, modified) = sanitize_style_attr(val);
                    if modified {
                        push_unique(&mut report.removed_attrs, name_lower);
                        if let Some(cleaned) = cleaned_opt {
                            report.html.push_str(" style=\"");
                            report.html.push_str(&crate::textproc::html_escape(&cleaned));
                            report.html.push('"');
                        }
                        continue;
                    }
                }
                report.html.push(' ');
                report.html.push_str(&name_lower);
                report.html.push_str("=\"");
                report.html.push_str(&crate::textproc::html_escape(val));
                report.html.push('"');
            }
            if is_void_tag(&tag_lower) {
                report.html.push('>');
                return;
            }
            report.html.push('>');
            for ch in node.children().iter() {
                sanitize_node(&ch, extra_skip_tags, report);
            }
            report.html.push_str("</");
            report.html.push_str(&tag_lower);
            report.html.push('>');
        }
        _ => {}
    }
}

/// 对已解析 DOM 节点的子节点执行安全过滤并序列化为 HTML（供 `import` 等复用同一棵 DOM 树）。
pub(crate) fn sanitize_node_children(parent: &Node<'_>, extra_skip_tags: &[&str]) -> SanitizeReport {
    let mut report = SanitizeReport::default();
    for ch in parent.children().iter() {
        sanitize_node(&ch, extra_skip_tags, &mut report);
    }
    report
}

/// 基于 `html5ever` DOM 对 HTML 执行安全过滤，并返回过滤后 HTML 及被剥离的标签/属性清单。
pub fn sanitize_html_with_report(html: &str) -> SanitizeReport {
    match htmd::HtmlToMarkdown::new().html_to_tree(html) {
        Ok(tree) => sanitize_node_children(&tree.root(), &[]),
        // 极端情况下树构造失败时，仅保留纯文本转义以防原始恶意标签穿透
        Err(_) => SanitizeReport {
            html: crate::textproc::html_escape(html),
            removed_tags: Vec::new(),
            removed_attrs: Vec::new(),
        },
    }
}

/// 对 HTML 片段执行 DOM 级安全过滤，剥离危险标签、事件属性与不安全 URL/样式。
pub fn sanitize_html(html: &str) -> String {
    sanitize_html_with_report(html).html
}

/// 转换前清理 HTML：删除 `<script>`、`<style>`、`<noscript>`、Word 条件注释、普通注释、`<o:p>` 与 `mso-*` 样式。
pub fn clean_html_input(html: &str) -> String {
    static RE_SCRIPT: OnceLock<Regex> = OnceLock::new();
    static RE_STYLE: OnceLock<Regex> = OnceLock::new();
    static RE_NOSCRIPT: OnceLock<Regex> = OnceLock::new();
    static RE_WORD_COND: OnceLock<Regex> = OnceLock::new();
    static RE_COMMENT: OnceLock<Regex> = OnceLock::new();
    static RE_OFFICE_TAG: OnceLock<Regex> = OnceLock::new();
    static RE_MSO_PROP: OnceLock<Regex> = OnceLock::new();

    let re_script = RE_SCRIPT.get_or_init(|| Regex::new(r"(?is)<script\b[^>]*>[\s\S]*?</script>").unwrap());
    let re_style = RE_STYLE.get_or_init(|| Regex::new(r"(?is)<style\b[^>]*>[\s\S]*?</style>").unwrap());
    let re_noscript = RE_NOSCRIPT.get_or_init(|| Regex::new(r"(?is)<noscript\b[^>]*>[\s\S]*?</noscript>").unwrap());
    let re_word_cond = RE_WORD_COND.get_or_init(|| Regex::new(r"(?is)<!--\[if[\s\S]*?<!\[endif\]-->").unwrap());
    let re_comment = RE_COMMENT.get_or_init(|| Regex::new(r"<!--[\s\S]*?-->").unwrap());
    let re_office_tag = RE_OFFICE_TAG.get_or_init(|| Regex::new(r"(?is)</?o:\w+[^>]*>").unwrap());
    let re_mso_prop = RE_MSO_PROP.get_or_init(|| Regex::new(r#"(?i)\bmso-[a-z0-9-]+\s*:\s*[^;"']*;?\s*"#).unwrap());

    let s = re_script.replace_all(html, "");
    let s = re_style.replace_all(&s, "");
    let s = re_noscript.replace_all(&s, "");
    let s = re_word_cond.replace_all(&s, "");
    let s = re_comment.replace_all(&s, "");
    let s = re_office_tag.replace_all(&s, "");
    re_mso_prop.replace_all(&s, "").into_owned()
}

/// 将已通过 `sanitize_html` 过滤的 HTML 转换为干净 Markdown。
pub(crate) fn sanitized_html_to_markdown(sanitized_html: &str) -> String {
    let converter = htmd::HtmlToMarkdown::builder()
        .skip_tags(vec![
            "script", "style", "noscript", "iframe", "object", "embed", "svg", "math", "form", "base", "meta", "link",
        ])
        .build();
    let raw = converter.convert(sanitized_html).unwrap_or_default();
    postprocess_markdown(&raw)
}

/// HTML 片段转干净 Markdown：Word/Office 预清理 + DOM 安全过滤 + `htmd` + 后清理。
pub fn html_to_markdown(html: &str) -> String {
    let cleaned = clean_html_input(html);
    let sanitized = sanitize_html(&cleaned);
    sanitized_html_to_markdown(&sanitized)
}

pub fn postprocess_markdown(raw: &str) -> String {
    let norm = raw.replace("\r\n", "\n").replace('\r', "\n");
    let norm = norm.replace("&nbsp;", " ").replace('\u{00a0}', " ");

    let mut lines: Vec<&str> = Vec::new();
    let mut blank_run = 0usize;
    let mut in_fence = false;

    for line in norm.split('\n') {
        let trimmed_start = line.trim_start();
        if trimmed_start.starts_with("```") || trimmed_start.starts_with("~~~") {
            in_fence = !in_fence;
        }
        if in_fence {
            blank_run = 0;
            lines.push(line);
            continue;
        }
        let clean_line = line.trim_end_matches([' ', '\t']);
        if clean_line.is_empty() {
            blank_run += 1;
            // 合并连续空行：最多保留 1 个空行（避免出现 3+ 连续空行）
            if blank_run <= 1 && !lines.is_empty() {
                lines.push("");
            }
        } else {
            blank_run = 0;
            lines.push(clean_line);
        }
    }

    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_scripts_styles_comments_and_word_markup() {
        let word_html = r#"
        <html><head><style>.MsoNormal{margin:0;}</style></head>
        <body>
        <!--[if gte mso 9]><xml><w:WordDocument></w:WordDocument></xml><![endif]-->
        <!-- 普通注释 -->
        <script>alert('xss')</script>
        <h2 style="mso-spacerun:yes; color:red;">标题</h2>
        <p class="MsoNormal">第一段&nbsp;&nbsp;内容<o:p></o:p></p>
        <p><br></p><p><br></p><p><br></p><p><br></p>
        <p>第二段</p>
        </body></html>
        "#;
        let md = html_to_markdown(word_html);
        assert!(!md.contains("alert"));
        assert!(!md.contains("WordDocument"));
        assert!(!md.contains("普通注释"));
        assert!(!md.contains("mso-"));
        assert!(!md.contains("o:p"));
        assert!(!md.contains("&nbsp;"));
        assert!(!md.contains('\u{00a0}'));
        assert!(md.contains("## 标题") || md.contains("标题"));
        assert!(md.contains("第一段"));
        assert!(md.contains("第二段"));
        assert!(!md.contains("\n\n\n"));
    }

    #[test]
    fn postprocess_strips_trailing_spaces_and_collapses_blanks() {
        let dirty = "  \n# Hello   \r\n\r\n\r\n\r\n\r\nWorld\t \n\n  \n";
        let clean = postprocess_markdown(dirty);
        assert_eq!(clean, "# Hello\n\nWorld");
    }

    fn legacy_html_to_markdown(html: &str) -> String {
        let cleaned = clean_html_input(html);
        let converter = htmd::HtmlToMarkdown::builder()
            .skip_tags(vec!["script", "style", "noscript"])
            .build();
        let raw = converter.convert(&cleaned).unwrap_or_default();
        postprocess_markdown(&raw)
    }

    #[test]
    fn html_to_markdown_sanitizes_dangerous_markup_table() {
        struct Case {
            name: &'static str,
            input: &'static str,
            exact: Option<&'static str>,
            must_contain: &'static [&'static str],
            must_not_contain: &'static [&'static str],
        }

        let cases = [
            Case {
                name: "img onerror without alt",
                input: "<img src=x onerror=alert(1)>",
                exact: None,
                must_contain: &["![](x)"],
                must_not_contain: &["onerror", "alert"],
            },
            Case {
                name: "img onerror with alt",
                input: r#"<img src=x onerror=alert(1) alt="pic">"#,
                exact: None,
                must_contain: &["![pic](x)"],
                must_not_contain: &["onerror", "alert"],
            },
            Case {
                name: "script before text",
                input: "<script>alert(1)</script>正文",
                exact: Some("正文"),
                must_contain: &["正文"],
                must_not_contain: &["script", "alert"],
            },
            Case {
                name: "nested script bypass",
                input: "<scr<script></script>ipt>alert(1)</script>安全内容",
                exact: None,
                must_contain: &["安全内容"],
                must_not_contain: &["script", "alert"],
            },
            Case {
                name: "javascript href link",
                input: r#"<a href="javascript:alert(1)">x</a>"#,
                exact: Some("x"),
                must_contain: &["x"],
                must_not_contain: &["javascript", "[", "(", "href", "alert"],
            },
            Case {
                name: "obfuscated javascript href",
                input: "<a href=\"  JaVa&#x09;ScRiPt:alert(1)\">混淆链接</a>",
                exact: Some("混淆链接"),
                must_contain: &["混淆链接"],
                must_not_contain: &["javascript", "[", "(", "alert"],
            },
            Case {
                name: "vbscript href",
                input: r#"<a href="vbscript:msgbox(1)">vb</a>"#,
                exact: Some("vb"),
                must_contain: &["vb"],
                must_not_contain: &["vbscript", "[", "(", "msgbox"],
            },
            Case {
                name: "data text html href",
                input: r#"<a href="data:text/html,<script>alert(1)</script>">html数据</a>"#,
                exact: Some("html数据"),
                must_contain: &["html数据"],
                must_not_contain: &["data:text/html", "script", "alert", "[", "("],
            },
            Case {
                name: "data image svg blocked",
                input: r#"<img src="data:image/svg+xml,<svg onload=alert(1)>" alt="bad">正文"#,
                exact: None,
                must_contain: &["正文"],
                must_not_contain: &["svg", "onload", "alert", "data:image/svg"],
            },
            Case {
                name: "data image png allowed",
                input: r#"<img src="data:image/png;base64,iVBORw0KGgo=" alt="ok">"#,
                exact: None,
                must_contain: &["![ok](data:image/png;base64,iVBORw0KGgo=)"],
                must_not_contain: &[],
            },
            Case {
                name: "svg onload unclosed",
                input: "<svg onload=alert(1)>",
                exact: Some(""),
                must_contain: &[],
                must_not_contain: &["svg", "onload", "alert"],
            },
            Case {
                name: "svg onload",
                input: r#"<svg onload=alert(1)><circle r="10"/></svg>正文"#,
                exact: None,
                must_contain: &["正文"],
                must_not_contain: &["svg", "onload", "alert", "circle"],
            },
            Case {
                name: "iframe embed object math form base meta link",
                input: r#"<iframe src="https://evil.example">x</iframe><object data="x">y</object><embed src="x"><math><mi>m</mi></math><form action="https://evil.example"><input type="text"></form><base href="https://evil.example"><meta http-equiv="refresh" content="0;url=evil"><link rel="stylesheet" href="https://evil.example">保留文本"#,
                exact: None,
                must_contain: &["保留文本"],
                must_not_contain: &[
                    "iframe", "object", "embed", "math", "form", "base", "meta", "link", "evil",
                ],
            },
            Case {
                name: "style expression and javascript url",
                input: r#"<span style="width:expression(alert(1)); background:url(javascript:alert(2)); color:red">样式文本</span>"#,
                exact: None,
                must_contain: &["样式文本"],
                must_not_contain: &["expression", "javascript", "alert"],
            },
        ];

        for case in &cases {
            let md = html_to_markdown(case.input);
            if let Some(expected) = case.exact {
                assert_eq!(md, expected, "[{}] 精确匹配失败", case.name);
            }
            for pat in case.must_contain {
                assert!(
                    md.contains(pat),
                    "[{}] 预期包含 `{}`，实际输出：{:?}",
                    case.name,
                    pat,
                    md
                );
            }
            let lower = md.to_ascii_lowercase();
            for pat in case.must_not_contain {
                assert!(
                    !lower.contains(&pat.to_ascii_lowercase()),
                    "[{}] 不应包含 `{}`，实际输出：{:?}",
                    case.name,
                    pat,
                    md
                );
            }
        }
    }

    #[test]
    fn sanitize_html_with_report_handles_css_obfuscation_and_reports_removals() {
        struct Case {
            name: &'static str,
            input: &'static str,
            expected_tags: &'static [&'static str],
            expected_attrs: &'static [&'static str],
            must_contain: &'static [&'static str],
            must_not_contain: &'static [&'static str],
        }

        let cases = [
            Case {
                name: "css expression and comment/escape bypass",
                input: r#"<p style="width:ex/*x*/pression(alert(1)); height:\65 xpression(alert(2)); color:red">文字</p>"#,
                expected_tags: &[],
                expected_attrs: &["style"],
                must_contain: &[r#"style="color:red""#, "文字"],
                must_not_contain: &["expression", "alert"],
            },
            Case {
                name: "css url javascript and data svg",
                input: r#"<div style="background:url('javascript:alert(1)'); border-image:url(data:image/svg+xml,abc); font-weight:bold">块</div>"#,
                expected_tags: &[],
                expected_attrs: &["style"],
                must_contain: &[r#"style="font-weight:bold""#, "块"],
                must_not_contain: &["javascript", "svg+xml", "alert"],
            },
            Case {
                name: "safe data png style preserved untouched",
                input: r#"<span style="background:url(data:image/png;base64,AAAA); color:#112233">图</span>"#,
                expected_tags: &[],
                expected_attrs: &[],
                must_contain: &["data:image/png;base64,AAAA", "color:#112233", "图"],
                must_not_contain: &[],
            },
            Case {
                name: "multiple dangerous tags and attrs",
                input: r#"<script>a()</script><iframe src="https://x.test"></iframe><img src="x" onerror="b()"><a href="vbscript:c()">link</a>"#,
                expected_tags: &["script", "iframe"],
                expected_attrs: &["onerror", "href"],
                must_contain: &[r#"<img src="x">"#, "<a>link</a>"],
                must_not_contain: &["script", "iframe", "onerror", "vbscript"],
            },
        ];

        for case in &cases {
            let report = sanitize_html_with_report(case.input);
            let exp_tags: Vec<String> = case.expected_tags.iter().map(|s| (*s).to_string()).collect();
            let exp_attrs: Vec<String> = case.expected_attrs.iter().map(|s| (*s).to_string()).collect();
            assert_eq!(report.removed_tags, exp_tags, "[{}] removed_tags", case.name);
            assert_eq!(report.removed_attrs, exp_attrs, "[{}] removed_attrs", case.name);
            for pat in case.must_contain {
                assert!(
                    report.html.contains(pat),
                    "[{}] 缺少 `{}`: {}",
                    case.name,
                    pat,
                    report.html
                );
            }
            for pat in case.must_not_contain {
                assert!(
                    !report.html.to_ascii_lowercase().contains(&pat.to_ascii_lowercase()),
                    "[{}] 不应含 `{}`: {}",
                    case.name,
                    pat,
                    report.html
                );
            }
        }
    }

    #[test]
    fn word_typical_html_cleans_mso_and_office_tags() {
        let word_fragment = r#"
        <!--[if gte mso 9]><xml><o:OfficeDocumentSettings><o:AllowPNG/></o:OfficeDocumentSettings></xml><![endif]-->
        <h1 style="mso-bidi-font-size:16.0pt; mso-line-height-rule:exactly">周报标题<o:p></o:p></h1>
        <p class="MsoNormal" style="margin-bottom:0cm; mso-pagination:widow-orphan">工作内容&nbsp;进展正常<o:p></o:p></p>
        "#;
        let md = html_to_markdown(word_fragment);
        assert_eq!(md, legacy_html_to_markdown(word_fragment));
        assert!(md.contains("# 周报标题"));
        assert!(md.contains("工作内容"));
        assert!(md.contains("进展正常"));
        assert!(!md.contains("mso-"));
        assert!(!md.contains("o:p"));
        assert!(!md.contains("OfficeDocumentSettings"));
        assert!(!md.contains("&nbsp;"));
    }

    #[test]
    fn common_html_elements_convert_consistently_table() {
        struct Case {
            name: &'static str,
            input: &'static str,
            must_contain: &'static [&'static str],
        }

        let cases = [
            Case {
                name: "headings",
                input: "<h1>一级</h1><h2>二级</h2>",
                must_contain: &["# 一级", "## 二级"],
            },
            Case {
                name: "lists",
                input: "<ul><li>甲</li><li>乙</li></ul><ol><li>一</li><li>二</li></ol>",
                must_contain: &["甲", "乙", "一", "二"],
            },
            Case {
                name: "table",
                input: "<table><thead><tr><th>列A</th><th>列B</th></tr></thead><tbody><tr><td>1</td><td>2</td></tr></tbody></table>",
                must_contain: &["列A", "列B", "1", "2"],
            },
            Case {
                name: "safe links and image",
                input: r#"<p><a href="https://example.com">官网</a> <a href="mailto:hi@example.com">邮箱</a> <a href="./guide.md">指南</a> <img src="assets/a.png" alt="图"></p>"#,
                must_contain: &[
                    "[官网](https://example.com)",
                    "[邮箱](mailto:hi@example.com)",
                    "[指南](./guide.md)",
                    "![图](assets/a.png)",
                ],
            },
            Case {
                name: "code block with escaped tags",
                input: r#"<pre><code class="language-rust">let tag = "&lt;script&gt;";</code></pre>"#,
                must_contain: &["```rust", "<script>"],
            },
        ];

        for case in &cases {
            let md = html_to_markdown(case.input);
            assert_eq!(
                md,
                legacy_html_to_markdown(case.input),
                "[{}] 应与改动前完全一致",
                case.name
            );
            for pat in case.must_contain {
                assert!(
                    md.contains(pat),
                    "[{}] 预期包含 `{}`，实际输出：{:?}",
                    case.name,
                    pat,
                    md
                );
            }
        }
    }
}
