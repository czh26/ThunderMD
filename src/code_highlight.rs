//! 零外部依赖轻量词法语法高亮器（兼容 5 套 `CodePalette` 主题配色）。
//!
//! 支持：C/C++、JS/TS、JSON、Python、Rust、Shell、SQL、TOML、YAML，
//! 以及 Go、Java、C#、Kotlin、Swift、PHP、HTML/XML、CSS、PowerShell、Dockerfile、diff、Markdown。

use eframe::egui::text::LayoutJob;
use egui_extras::syntax_highlighting::{CodeTheme, TokenType};

/// 判断给定围栏代码块语言标识符是否受内置高亮器支持（忽略大小写）。
pub fn is_supported_lang(lang: &str) -> bool {
    Lang::from_name(lang).is_some()
}

/// 使用主题配色对代码进行词法高亮，生成供预览与 HTML 导出共用的 `LayoutJob`。
///
/// 若 `lang` 不受支持，回退为普通 `Literal` 文本段落。
pub fn highlight(theme: &CodeTheme, code: &str, lang: &str) -> LayoutJob {
    let Some(kind) = Lang::from_name(lang) else {
        let mut job = LayoutJob::default();
        if !code.is_empty() {
            job.append(code, 0.0, theme.format(TokenType::Literal).clone());
        }
        return job;
    };

    let mut job = LayoutJob::default();
    match kind {
        Lang::Word(spec) => highlight_word_lang(&mut job, theme, code, spec),
        Lang::HtmlXml => highlight_html_xml(&mut job, theme, code),
        Lang::Css { line_comments } => highlight_css(&mut job, theme, code, line_comments),
        Lang::PowerShell => highlight_powershell(&mut job, theme, code),
        Lang::Diff => highlight_diff(&mut job, theme, code),
        Lang::Markdown => highlight_markdown(&mut job, theme, code),
    }
    job
}

#[derive(Clone, Copy)]
enum Lang {
    Word(&'static WordLang),
    HtmlXml,
    Css { line_comments: bool },
    PowerShell,
    Diff,
    Markdown,
}

impl Lang {
    fn from_name(lang: &str) -> Option<Self> {
        match lang.trim().to_ascii_lowercase().as_str() {
            "c" | "h" | "hpp" | "cpp" | "c++" | "cc" | "cxx" | "hh" => Some(Self::Word(&CPP)),
            "js" | "javascript" | "jsx" | "mjs" | "cjs" | "ts" | "typescript" | "tsx" | "mts" | "cts" => {
                Some(Self::Word(&JAVASCRIPT))
            }
            "json" | "jsonc" | "json5" => Some(Self::Word(&JSON)),
            "py" | "python" | "pyw" => Some(Self::Word(&PYTHON)),
            "rs" | "rust" => Some(Self::Word(&RUST)),
            "bash" | "sh" | "shell" | "zsh" => Some(Self::Word(&SHELL)),
            "sql" => Some(Self::Word(&SQL)),
            "toml" => Some(Self::Word(&TOML)),
            "yaml" | "yml" => Some(Self::Word(&YAML)),
            "go" | "golang" => Some(Self::Word(&GO)),
            "java" => Some(Self::Word(&JAVA)),
            "cs" | "csharp" | "c#" => Some(Self::Word(&CSHARP)),
            "kt" | "kts" | "kotlin" => Some(Self::Word(&KOTLIN)),
            "swift" => Some(Self::Word(&SWIFT)),
            "php" => Some(Self::Word(&PHP)),
            "html" | "htm" | "xhtml" | "xml" | "svg" => Some(Self::HtmlXml),
            "css" => Some(Self::Css { line_comments: false }),
            "scss" | "less" => Some(Self::Css { line_comments: true }),
            "powershell" | "ps1" | "pwsh" | "psm1" => Some(Self::PowerShell),
            "dockerfile" | "docker" => Some(Self::Word(&DOCKERFILE)),
            "diff" | "patch" => Some(Self::Diff),
            "md" | "markdown" => Some(Self::Markdown),
            _ => None,
        }
    }
}

struct WordLang {
    double_slash_comments: bool,
    block_comments: bool,
    double_dash_comments: bool,
    hash_comments: bool,
    /// 长分隔符必须排在短分隔符前面（例如 `"""` 在 `"` 之前）。
    string_delimiters: &'static [&'static str],
    /// 反引号原样字符串（无反斜杠转义，可跨行，如 Go）。
    backtick_raw_string: bool,
    case_insensitive_keywords: bool,
    /// 已按字典序排列（`case_insensitive_keywords == true` 时全小写）。
    keywords: &'static [&'static str],
}

impl WordLang {
    fn is_keyword(&self, word: &str) -> bool {
        if self.case_insensitive_keywords {
            let lower = word.to_ascii_lowercase();
            self.keywords.binary_search(&lower.as_str()).is_ok()
        } else {
            self.keywords.binary_search(&word).is_ok()
        }
    }
}

const CPP: WordLang = WordLang {
    double_slash_comments: true,
    block_comments: true,
    double_dash_comments: false,
    hash_comments: false,
    string_delimiters: &["\"", "'"],
    backtick_raw_string: false,
    case_insensitive_keywords: false,
    keywords: &[
        "alignas",
        "alignof",
        "and",
        "and_eq",
        "asm",
        "atomic_cancel",
        "atomic_commit",
        "atomic_noexcept",
        "auto",
        "bitand",
        "bitor",
        "bool",
        "break",
        "case",
        "catch",
        "char",
        "char16_t",
        "char32_t",
        "char8_t",
        "class",
        "co_await",
        "co_return",
        "co_yield",
        "compl",
        "concept",
        "const",
        "const_cast",
        "consteval",
        "constexpr",
        "constinit",
        "continue",
        "decltype",
        "default",
        "delete",
        "do",
        "double",
        "dynamic_cast",
        "else",
        "enum",
        "explicit",
        "export",
        "extern",
        "false",
        "float",
        "for",
        "friend",
        "goto",
        "if",
        "inline",
        "int",
        "long",
        "mutable",
        "namespace",
        "new",
        "noexcept",
        "not",
        "not_eq",
        "nullptr",
        "operator",
        "or",
        "or_eq",
        "private",
        "protected",
        "public",
        "reflexpr",
        "register",
        "reinterpret_cast",
        "requires",
        "return",
        "short",
        "signed",
        "sizeof",
        "static",
        "static_assert",
        "static_cast",
        "struct",
        "switch",
        "synchronized",
        "template",
        "this",
        "thread_local",
        "throw",
        "true",
        "try",
        "typedef",
        "typeid",
        "typename",
        "union",
        "unsigned",
        "using",
        "virtual",
        "void",
        "volatile",
        "wchar_t",
        "while",
        "xor",
        "xor_eq",
    ],
};

const JAVASCRIPT: WordLang = WordLang {
    double_slash_comments: true,
    block_comments: true,
    double_dash_comments: false,
    hash_comments: false,
    string_delimiters: &["\"", "'", "`"],
    backtick_raw_string: false,
    case_insensitive_keywords: false,
    keywords: &[
        "abstract",
        "as",
        "async",
        "await",
        "break",
        "case",
        "catch",
        "class",
        "const",
        "continue",
        "debugger",
        "declare",
        "default",
        "delete",
        "do",
        "else",
        "enum",
        "export",
        "extends",
        "false",
        "finally",
        "for",
        "from",
        "function",
        "if",
        "implements",
        "import",
        "in",
        "instanceof",
        "interface",
        "keyof",
        "let",
        "namespace",
        "new",
        "null",
        "of",
        "private",
        "protected",
        "public",
        "readonly",
        "return",
        "static",
        "super",
        "switch",
        "this",
        "throw",
        "true",
        "try",
        "type",
        "typeof",
        "undefined",
        "var",
        "void",
        "while",
        "with",
        "yield",
    ],
};

const JSON: WordLang = WordLang {
    double_slash_comments: true,
    block_comments: true,
    double_dash_comments: false,
    hash_comments: false,
    string_delimiters: &["\""],
    backtick_raw_string: false,
    case_insensitive_keywords: false,
    keywords: &["false", "null", "true"],
};

const PYTHON: WordLang = WordLang {
    double_slash_comments: false,
    block_comments: false,
    double_dash_comments: false,
    hash_comments: true,
    string_delimiters: &["\"\"\"", "'''", "\"", "'"],
    backtick_raw_string: false,
    case_insensitive_keywords: false,
    keywords: &[
        "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del",
        "elif", "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda", "nonlocal",
        "not", "or", "pass", "raise", "return", "try", "while", "with", "yield",
    ],
};

const RUST: WordLang = WordLang {
    double_slash_comments: true,
    block_comments: true,
    double_dash_comments: false,
    hash_comments: false,
    string_delimiters: &["\""],
    backtick_raw_string: false,
    case_insensitive_keywords: false,
    keywords: &[
        "Self", "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
        "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return",
        "self", "static", "struct", "super", "trait", "true", "type", "unsafe", "use", "where", "while",
    ],
};

const SHELL: WordLang = WordLang {
    double_slash_comments: false,
    block_comments: false,
    double_dash_comments: false,
    hash_comments: true,
    string_delimiters: &["\"", "'"],
    backtick_raw_string: false,
    case_insensitive_keywords: false,
    keywords: &[
        "case", "do", "done", "elif", "else", "esac", "export", "fi", "for", "function", "if", "in", "local", "return",
        "then", "until", "while",
    ],
};

const SQL: WordLang = WordLang {
    double_slash_comments: false,
    block_comments: true,
    double_dash_comments: true,
    hash_comments: false,
    string_delimiters: &["\"", "'"],
    backtick_raw_string: false,
    case_insensitive_keywords: true,
    keywords: &[
        "add",
        "all",
        "alter",
        "and",
        "any",
        "as",
        "asc",
        "between",
        "by",
        "case",
        "cast",
        "check",
        "column",
        "constraint",
        "create",
        "cross",
        "database",
        "default",
        "delete",
        "desc",
        "distinct",
        "drop",
        "else",
        "end",
        "exists",
        "false",
        "foreign",
        "from",
        "full",
        "group",
        "having",
        "if",
        "in",
        "index",
        "inner",
        "insert",
        "intersect",
        "into",
        "is",
        "join",
        "key",
        "left",
        "like",
        "limit",
        "not",
        "null",
        "offset",
        "on",
        "or",
        "order",
        "outer",
        "primary",
        "references",
        "replace",
        "right",
        "select",
        "set",
        "table",
        "then",
        "true",
        "union",
        "unique",
        "update",
        "using",
        "values",
        "view",
        "when",
        "where",
        "with",
    ],
};

const TOML: WordLang = WordLang {
    double_slash_comments: false,
    block_comments: false,
    double_dash_comments: false,
    hash_comments: true,
    string_delimiters: &["\"\"\"", "'''", "\"", "'"],
    backtick_raw_string: false,
    case_insensitive_keywords: false,
    keywords: &["false", "true"],
};

const YAML: WordLang = WordLang {
    double_slash_comments: false,
    block_comments: false,
    double_dash_comments: false,
    hash_comments: true,
    string_delimiters: &["\"", "'"],
    backtick_raw_string: false,
    case_insensitive_keywords: false,
    keywords: &["false", "null", "true"],
};

const GO: WordLang = WordLang {
    double_slash_comments: true,
    block_comments: true,
    double_dash_comments: false,
    hash_comments: false,
    string_delimiters: &["\"", "'"],
    backtick_raw_string: true,
    case_insensitive_keywords: false,
    keywords: &[
        "any",
        "break",
        "case",
        "chan",
        "comparable",
        "const",
        "continue",
        "default",
        "defer",
        "else",
        "fallthrough",
        "false",
        "for",
        "func",
        "go",
        "goto",
        "if",
        "import",
        "interface",
        "iota",
        "map",
        "nil",
        "package",
        "range",
        "return",
        "select",
        "struct",
        "switch",
        "true",
        "type",
        "var",
    ],
};

const JAVA: WordLang = WordLang {
    double_slash_comments: true,
    block_comments: true,
    double_dash_comments: false,
    hash_comments: false,
    string_delimiters: &["\"\"\"", "\"", "'"],
    backtick_raw_string: false,
    case_insensitive_keywords: false,
    keywords: &[
        "abstract",
        "assert",
        "boolean",
        "break",
        "byte",
        "case",
        "catch",
        "char",
        "class",
        "const",
        "continue",
        "default",
        "do",
        "double",
        "else",
        "enum",
        "extends",
        "false",
        "final",
        "finally",
        "float",
        "for",
        "goto",
        "if",
        "implements",
        "import",
        "instanceof",
        "int",
        "interface",
        "long",
        "native",
        "new",
        "null",
        "package",
        "permits",
        "private",
        "protected",
        "public",
        "record",
        "return",
        "sealed",
        "short",
        "static",
        "strictfp",
        "super",
        "switch",
        "synchronized",
        "this",
        "throw",
        "throws",
        "transient",
        "true",
        "try",
        "var",
        "void",
        "volatile",
        "while",
        "yield",
    ],
};

const CSHARP: WordLang = WordLang {
    double_slash_comments: true,
    block_comments: true,
    double_dash_comments: false,
    hash_comments: false,
    string_delimiters: &["\"\"\"", "\"", "'"],
    backtick_raw_string: false,
    case_insensitive_keywords: false,
    keywords: &[
        "abstract",
        "as",
        "async",
        "await",
        "base",
        "bool",
        "break",
        "byte",
        "case",
        "catch",
        "char",
        "checked",
        "class",
        "const",
        "continue",
        "decimal",
        "default",
        "delegate",
        "do",
        "double",
        "else",
        "enum",
        "event",
        "explicit",
        "extern",
        "false",
        "finally",
        "fixed",
        "float",
        "for",
        "foreach",
        "goto",
        "if",
        "implicit",
        "in",
        "int",
        "interface",
        "internal",
        "is",
        "lock",
        "long",
        "namespace",
        "new",
        "null",
        "object",
        "operator",
        "out",
        "override",
        "params",
        "private",
        "protected",
        "public",
        "readonly",
        "record",
        "ref",
        "return",
        "sbyte",
        "sealed",
        "short",
        "sizeof",
        "stackalloc",
        "static",
        "string",
        "struct",
        "switch",
        "this",
        "throw",
        "true",
        "try",
        "typeof",
        "uint",
        "ulong",
        "unchecked",
        "unsafe",
        "ushort",
        "using",
        "var",
        "virtual",
        "void",
        "volatile",
        "while",
        "yield",
    ],
};

const KOTLIN: WordLang = WordLang {
    double_slash_comments: true,
    block_comments: true,
    double_dash_comments: false,
    hash_comments: false,
    string_delimiters: &["\"\"\"", "\"", "'"],
    backtick_raw_string: false,
    case_insensitive_keywords: false,
    keywords: &[
        "abstract",
        "actual",
        "annotation",
        "as",
        "break",
        "by",
        "catch",
        "class",
        "companion",
        "const",
        "constructor",
        "continue",
        "crossinline",
        "data",
        "delegate",
        "do",
        "dynamic",
        "else",
        "enum",
        "expect",
        "external",
        "false",
        "field",
        "file",
        "final",
        "finally",
        "for",
        "fun",
        "get",
        "if",
        "import",
        "in",
        "infix",
        "init",
        "inline",
        "inner",
        "interface",
        "internal",
        "is",
        "lateinit",
        "noinline",
        "null",
        "object",
        "open",
        "operator",
        "out",
        "override",
        "package",
        "param",
        "private",
        "protected",
        "public",
        "reified",
        "return",
        "sealed",
        "set",
        "super",
        "suspend",
        "tailrec",
        "this",
        "throw",
        "true",
        "try",
        "typealias",
        "typeof",
        "val",
        "var",
        "vararg",
        "when",
        "where",
        "while",
    ],
};

const SWIFT: WordLang = WordLang {
    double_slash_comments: true,
    block_comments: true,
    double_dash_comments: false,
    hash_comments: false,
    string_delimiters: &["\"\"\"", "\""],
    backtick_raw_string: false,
    case_insensitive_keywords: false,
    keywords: &[
        "Self",
        "actor",
        "any",
        "as",
        "associatedtype",
        "async",
        "await",
        "break",
        "case",
        "catch",
        "class",
        "continue",
        "default",
        "defer",
        "deinit",
        "do",
        "else",
        "enum",
        "extension",
        "fallthrough",
        "false",
        "fileprivate",
        "for",
        "func",
        "guard",
        "if",
        "import",
        "in",
        "init",
        "inout",
        "internal",
        "is",
        "let",
        "mutating",
        "nil",
        "nonmutating",
        "open",
        "operator",
        "override",
        "private",
        "protocol",
        "public",
        "repeat",
        "rethrows",
        "return",
        "self",
        "some",
        "static",
        "struct",
        "subscript",
        "super",
        "switch",
        "throw",
        "throws",
        "true",
        "try",
        "typealias",
        "var",
        "where",
        "while",
    ],
};

const PHP: WordLang = WordLang {
    double_slash_comments: true,
    block_comments: true,
    double_dash_comments: false,
    hash_comments: true,
    string_delimiters: &["\"", "'"],
    backtick_raw_string: false,
    case_insensitive_keywords: false,
    keywords: &[
        "abstract",
        "and",
        "array",
        "as",
        "break",
        "callable",
        "case",
        "catch",
        "class",
        "clone",
        "const",
        "continue",
        "declare",
        "default",
        "do",
        "echo",
        "else",
        "elseif",
        "empty",
        "enddeclare",
        "endfor",
        "endforeach",
        "endif",
        "endswitch",
        "endwhile",
        "enum",
        "eval",
        "exit",
        "extends",
        "false",
        "final",
        "finally",
        "fn",
        "for",
        "foreach",
        "function",
        "global",
        "goto",
        "if",
        "implements",
        "include",
        "include_once",
        "instanceof",
        "insteadof",
        "interface",
        "isset",
        "list",
        "match",
        "namespace",
        "new",
        "null",
        "or",
        "print",
        "private",
        "protected",
        "public",
        "readonly",
        "require",
        "require_once",
        "return",
        "static",
        "switch",
        "throw",
        "trait",
        "true",
        "try",
        "unset",
        "use",
        "var",
        "while",
        "xor",
        "yield",
    ],
};

const DOCKERFILE: WordLang = WordLang {
    double_slash_comments: false,
    block_comments: false,
    double_dash_comments: false,
    hash_comments: true,
    string_delimiters: &["\"", "'"],
    backtick_raw_string: false,
    case_insensitive_keywords: true,
    keywords: &[
        "add",
        "arg",
        "as",
        "cmd",
        "copy",
        "entrypoint",
        "env",
        "expose",
        "from",
        "healthcheck",
        "label",
        "maintainer",
        "onbuild",
        "run",
        "shell",
        "stopsignal",
        "user",
        "volume",
        "workdir",
    ],
};

const POWERSHELL_KEYWORDS: &[&str] = &[
    "$false",
    "$null",
    "$true",
    "begin",
    "break",
    "catch",
    "class",
    "continue",
    "data",
    "define",
    "do",
    "dynamicparam",
    "else",
    "elseif",
    "end",
    "enum",
    "exit",
    "false",
    "filter",
    "finally",
    "for",
    "foreach",
    "from",
    "function",
    "if",
    "in",
    "null",
    "param",
    "process",
    "return",
    "switch",
    "throw",
    "trap",
    "true",
    "try",
    "until",
    "using",
    "var",
    "while",
    "workflow",
];

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn string_literal_len(text: &str, delimiter: &str) -> usize {
    let body = &text[delimiter.len()..];
    let mut chars = body.char_indices();
    while let Some((i, c)) = chars.next() {
        if c == '\\' {
            chars.next();
        } else if body[i..].starts_with(delimiter) {
            return delimiter.len() + i + delimiter.len();
        }
    }
    text.find('\n').unwrap_or(text.len())
}

fn raw_backtick_len(text: &str) -> usize {
    let body = &text[1..];
    match body.find('`') {
        Some(i) => 1 + i + 1,
        None => text.len(),
    }
}

fn emit(job: &mut LayoutJob, theme: &CodeTheme, slice: &str, tt: TokenType) {
    if !slice.is_empty() {
        job.append(slice, 0.0, theme.format(tt).clone());
    }
}

fn next_char_len(text: &str) -> usize {
    text.chars().next().map_or(text.len(), char::len_utf8)
}

fn highlight_word_lang(job: &mut LayoutJob, theme: &CodeTheme, mut text: &str, lang: &WordLang) {
    while !text.is_empty() {
        if lang.double_slash_comments && text.starts_with("//")
            || lang.double_dash_comments && text.starts_with("--")
            || lang.hash_comments && text.starts_with('#')
        {
            let end = text.find('\n').unwrap_or(text.len());
            emit(job, theme, &text[..end], TokenType::Comment);
            text = &text[end..];
        } else if lang.block_comments && text.starts_with("/*") {
            let end = text[2..].find("*/").map_or(text.len(), |i| i + 4);
            emit(job, theme, &text[..end], TokenType::Comment);
            text = &text[end..];
        } else if lang.backtick_raw_string && text.starts_with('`') {
            let end = raw_backtick_len(text);
            emit(job, theme, &text[..end], TokenType::StringLiteral);
            text = &text[end..];
        } else if let Some(delimiter) = lang.string_delimiters.iter().find(|d| text.starts_with(**d)) {
            let end = string_literal_len(text, delimiter);
            emit(job, theme, &text[..end], TokenType::StringLiteral);
            text = &text[end..];
        } else if text.starts_with(is_word_char) {
            let end = text[1..].find(|c: char| !is_word_char(c)).map_or(text.len(), |i| i + 1);
            let word = &text[..end];
            let tt = if lang.is_keyword(word) {
                TokenType::Keyword
            } else if text[end..].starts_with('(') && !word.starts_with(|c: char| c.is_ascii_digit()) {
                TokenType::Function
            } else {
                TokenType::Literal
            };
            emit(job, theme, word, tt);
            text = &text[end..];
        } else if text.starts_with(|c: char| c.is_ascii_whitespace()) {
            let end = text[1..]
                .find(|c: char| !c.is_ascii_whitespace())
                .map_or(text.len(), |i| i + 1);
            emit(job, theme, &text[..end], TokenType::Whitespace);
            text = &text[end..];
        } else {
            let end = next_char_len(text);
            emit(job, theme, &text[..end], TokenType::Punctuation);
            text = &text[end..];
        }
    }
}

fn is_xml_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':' | '.')
}

fn highlight_html_xml(job: &mut LayoutJob, theme: &CodeTheme, mut text: &str) {
    while !text.is_empty() {
        if text.starts_with("<!--") {
            let end = text[4..].find("-->").map_or(text.len(), |i| i + 7);
            emit(job, theme, &text[..end], TokenType::Comment);
            text = &text[end..];
        } else if text.starts_with("<![CDATA[") {
            let end = text[9..].find("]]>").map_or(text.len(), |i| i + 12);
            emit(job, theme, &text[..end], TokenType::StringLiteral);
            text = &text[end..];
        } else if text.starts_with("<!") || text.starts_with("<?") {
            let close = if text.starts_with("<?") { "?>" } else { ">" };
            let end = text[2..].find(close).map_or(text.len(), |i| i + 2 + close.len());
            emit(job, theme, &text[..end], TokenType::Comment);
            text = &text[end..];
        } else if text.starts_with('<') {
            let open = if text.starts_with("</") { "</" } else { "<" };
            emit(job, theme, open, TokenType::Punctuation);
            text = &text[open.len()..];

            if text.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
                let end = text[1..]
                    .find(|c: char| !is_xml_name_char(c))
                    .map_or(text.len(), |i| i + 1);
                emit(job, theme, &text[..end], TokenType::Keyword);
                text = &text[end..];
            }

            // 标签内部属性列表直到 `>`
            while !text.is_empty() {
                if text.starts_with("/>") {
                    emit(job, theme, "/>", TokenType::Punctuation);
                    text = &text[2..];
                    break;
                } else if text.starts_with('>') {
                    emit(job, theme, ">", TokenType::Punctuation);
                    text = &text[1..];
                    break;
                } else if text.starts_with(|c: char| c.is_ascii_whitespace()) {
                    let end = text[1..]
                        .find(|c: char| !c.is_ascii_whitespace())
                        .map_or(text.len(), |i| i + 1);
                    emit(job, theme, &text[..end], TokenType::Whitespace);
                    text = &text[end..];
                } else if text.starts_with('"') || text.starts_with('\'') {
                    let delim = &text[..1];
                    let end = string_literal_len(text, delim);
                    emit(job, theme, &text[..end], TokenType::StringLiteral);
                    text = &text[end..];
                } else if text.starts_with(is_xml_name_char) {
                    let end = text[1..]
                        .find(|c: char| !is_xml_name_char(c))
                        .map_or(text.len(), |i| i + 1);
                    emit(job, theme, &text[..end], TokenType::Function);
                    text = &text[end..];
                } else {
                    let end = next_char_len(text);
                    emit(job, theme, &text[..end], TokenType::Punctuation);
                    text = &text[end..];
                }
            }
        } else if text.starts_with(|c: char| c.is_ascii_whitespace()) {
            let end = text[1..]
                .find(|c: char| !c.is_ascii_whitespace())
                .map_or(text.len(), |i| i + 1);
            emit(job, theme, &text[..end], TokenType::Whitespace);
            text = &text[end..];
        } else {
            let first = next_char_len(text);
            let end = text[first..]
                .find(|c: char| c == '<' || c.is_ascii_whitespace())
                .map_or(text.len(), |i| first + i);
            emit(job, theme, &text[..end], TokenType::Literal);
            text = &text[end..];
        }
    }
}

fn is_css_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_'
}

fn highlight_css(job: &mut LayoutJob, theme: &CodeTheme, mut text: &str, line_comments: bool) {
    while !text.is_empty() {
        if line_comments && text.starts_with("//") {
            let end = text.find('\n').unwrap_or(text.len());
            emit(job, theme, &text[..end], TokenType::Comment);
            text = &text[end..];
        } else if text.starts_with("/*") {
            let end = text[2..].find("*/").map_or(text.len(), |i| i + 4);
            emit(job, theme, &text[..end], TokenType::Comment);
            text = &text[end..];
        } else if text.starts_with('"') || text.starts_with('\'') {
            let delim = &text[..1];
            let end = string_literal_len(text, delim);
            emit(job, theme, &text[..end], TokenType::StringLiteral);
            text = &text[end..];
        } else if (text.starts_with('@') || text.starts_with('!')) && text[1..].starts_with(is_css_ident_char) {
            let end = text[1..]
                .find(|c: char| !is_css_ident_char(c))
                .map_or(text.len(), |i| i + 1);
            emit(job, theme, &text[..end], TokenType::Keyword);
            text = &text[end..];
        } else if text.starts_with('#')
            && text[1..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            let end = text[1..]
                .find(|c: char| !is_css_ident_char(c))
                .map_or(text.len(), |i| i + 1);
            emit(job, theme, &text[..end], TokenType::Literal);
            text = &text[end..];
        } else if text.starts_with(is_css_ident_char) {
            let end = text[1..]
                .find(|c: char| !is_css_ident_char(c))
                .map_or(text.len(), |i| i + 1);
            let word = &text[..end];
            let rest = text[end..].trim_start_matches([' ', '\t']);
            let tt = if text[end..].starts_with('(') {
                TokenType::Function
            } else if rest.starts_with(':') && !word.starts_with(|c: char| c.is_ascii_digit()) {
                TokenType::Keyword
            } else {
                TokenType::Literal
            };
            emit(job, theme, word, tt);
            text = &text[end..];
        } else if text.starts_with(|c: char| c.is_ascii_whitespace()) {
            let end = text[1..]
                .find(|c: char| !c.is_ascii_whitespace())
                .map_or(text.len(), |i| i + 1);
            emit(job, theme, &text[..end], TokenType::Whitespace);
            text = &text[end..];
        } else {
            let end = next_char_len(text);
            emit(job, theme, &text[..end], TokenType::Punctuation);
            text = &text[end..];
        }
    }
}

fn ps_double_string_len(text: &str) -> usize {
    let body = &text[1..];
    let mut chars = body.char_indices();
    while let Some((i, c)) = chars.next() {
        if c == '`' {
            chars.next();
        } else if c == '"' {
            return 1 + i + 1;
        }
    }
    text.find('\n').unwrap_or(text.len())
}

fn ps_single_string_len(text: &str) -> usize {
    let body = &text[1..];
    let mut chars = body.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c == '\'' {
            if chars.peek().is_some_and(|&(_, nc)| nc == '\'') {
                chars.next();
            } else {
                return 1 + i + 1;
            }
        }
    }
    text.find('\n').unwrap_or(text.len())
}

fn is_ps_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn highlight_powershell(job: &mut LayoutJob, theme: &CodeTheme, mut text: &str) {
    while !text.is_empty() {
        if text.starts_with("<#") {
            let end = text[2..].find("#>").map_or(text.len(), |i| i + 4);
            emit(job, theme, &text[..end], TokenType::Comment);
            text = &text[end..];
        } else if text.starts_with('#') {
            let end = text.find('\n').unwrap_or(text.len());
            emit(job, theme, &text[..end], TokenType::Comment);
            text = &text[end..];
        } else if text.starts_with('"') {
            let end = ps_double_string_len(text);
            emit(job, theme, &text[..end], TokenType::StringLiteral);
            text = &text[end..];
        } else if text.starts_with('\'') {
            let end = ps_single_string_len(text);
            emit(job, theme, &text[..end], TokenType::StringLiteral);
            text = &text[end..];
        } else if text.starts_with('$') && text[1..].starts_with(|c: char| is_word_char(c) || c == ':') {
            let end = text[1..]
                .find(|c: char| !is_word_char(c) && c != ':')
                .map_or(text.len(), |i| i + 1);
            let var = &text[..end];
            let lower = var.to_ascii_lowercase();
            let tt = if POWERSHELL_KEYWORDS.binary_search(&lower.as_str()).is_ok() {
                TokenType::Keyword
            } else {
                TokenType::Literal
            };
            emit(job, theme, var, tt);
            text = &text[end..];
        } else if text.starts_with(is_word_char) {
            let end = text[1..]
                .find(|c: char| !is_ps_word_char(c))
                .map_or(text.len(), |i| i + 1);
            let word = &text[..end];
            let lower = word.to_ascii_lowercase();
            let tt = if POWERSHELL_KEYWORDS.binary_search(&lower.as_str()).is_ok() {
                TokenType::Keyword
            } else if (text[end..].starts_with('(') || (word.contains('-') && !word.ends_with('-')))
                && !word.starts_with(|c: char| c.is_ascii_digit())
            {
                TokenType::Function
            } else {
                TokenType::Literal
            };
            emit(job, theme, word, tt);
            text = &text[end..];
        } else if text.starts_with(|c: char| c.is_ascii_whitespace()) {
            let end = text[1..]
                .find(|c: char| !c.is_ascii_whitespace())
                .map_or(text.len(), |i| i + 1);
            emit(job, theme, &text[..end], TokenType::Whitespace);
            text = &text[end..];
        } else {
            let end = next_char_len(text);
            emit(job, theme, &text[..end], TokenType::Punctuation);
            text = &text[end..];
        }
    }
}

fn highlight_diff(job: &mut LayoutJob, theme: &CodeTheme, text: &str) {
    for segment in text.split_inclusive('\n') {
        let (line, nl) = match segment.strip_suffix('\n') {
            Some(l) => (l, "\n"),
            None => (segment, ""),
        };
        let tt =
            if line.starts_with("+++") || line.starts_with("---") || line.starts_with("diff ") || line.starts_with('-')
            {
                TokenType::Keyword
            } else if line.starts_with("@@") {
                TokenType::Function
            } else if line.starts_with('+') {
                TokenType::StringLiteral
            } else if line.starts_with("index ") {
                TokenType::Comment
            } else {
                TokenType::Literal
            };
        emit(job, theme, line, tt);
        emit(job, theme, nl, TokenType::Whitespace);
    }
}

fn highlight_markdown_inline(job: &mut LayoutJob, theme: &CodeTheme, mut line: &str) {
    while !line.is_empty() {
        if line.starts_with('`') {
            let end = line[1..].find('`').map_or(line.len(), |i| i + 2);
            emit(job, theme, &line[..end], TokenType::StringLiteral);
            line = &line[end..];
        } else if line.starts_with("**") || line.starts_with("__") {
            let delim = &line[..2];
            if let Some(close) = line[2..].find(delim) {
                let end = 2 + close + 2;
                emit(job, theme, &line[..end], TokenType::Keyword);
                line = &line[end..];
            } else {
                emit(job, theme, delim, TokenType::Punctuation);
                line = &line[2..];
            }
        } else if line.starts_with('[')
            && let Some(mid) = line[1..].find("](")
            && let Some(close) = line[1 + mid + 2..].find(')')
        {
            let text_end = 1 + mid + 1;
            let url_end = 1 + mid + 2 + close + 1;
            emit(job, theme, &line[..text_end], TokenType::Function);
            emit(job, theme, &line[text_end..url_end], TokenType::StringLiteral);
            line = &line[url_end..];
        } else if line.starts_with(|c: char| c.is_ascii_whitespace()) {
            let end = line[1..]
                .find(|c: char| !c.is_ascii_whitespace())
                .map_or(line.len(), |i| i + 1);
            emit(job, theme, &line[..end], TokenType::Whitespace);
            line = &line[end..];
        } else {
            let first = next_char_len(line);
            let end = line[first..]
                .find(|c: char| matches!(c, '`' | '*' | '_' | '[') || c.is_ascii_whitespace())
                .map_or(line.len(), |i| first + i);
            emit(job, theme, &line[..end], TokenType::Literal);
            line = &line[end..];
        }
    }
}

fn highlight_markdown(job: &mut LayoutJob, theme: &CodeTheme, text: &str) {
    let mut in_fence = false;
    for segment in text.split_inclusive('\n') {
        let (line, nl) = match segment.strip_suffix('\n') {
            Some(l) => (l, "\n"),
            None => (segment, ""),
        };
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            emit(job, theme, line, TokenType::Keyword);
        } else if in_fence {
            emit(job, theme, line, TokenType::StringLiteral);
        } else if trimmed.starts_with('#') {
            emit(job, theme, line, TokenType::Keyword);
        } else if trimmed.starts_with('>') {
            emit(job, theme, line, TokenType::Comment);
        } else if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("+ "))
        {
            let marker_end = line.len() - rest.len();
            emit(job, theme, &line[..marker_end], TokenType::Punctuation);
            highlight_markdown_inline(job, theme, rest);
        } else {
            highlight_markdown_inline(job, theme, line);
        }
        emit(job, theme, nl, TokenType::Whitespace);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ThemeId;

    fn token_type_of(text: &str, lang: &str, token: &str) -> Option<TokenType> {
        let theme = ThemeId::CarbonGold.spec().code.to_code_theme(14.0);
        let job = highlight(&theme, text, lang);
        assert_eq!(job.text, text);
        let start = text.find(token).expect("token must exist in text");
        let end = start + token.len();
        let sec = job
            .sections
            .iter()
            .find(|s| s.byte_range.start.0 <= start && s.byte_range.end.0 >= end)?;
        [
            TokenType::Comment,
            TokenType::Function,
            TokenType::Keyword,
            TokenType::Literal,
            TokenType::StringLiteral,
            TokenType::Punctuation,
            TokenType::Whitespace,
        ]
        .into_iter()
        .find(|&tt| theme.format(tt).color == sec.format.color)
    }

    fn assert_full_coverage(text: &str, lang: &str) {
        let theme = ThemeId::ZenHorizon.spec().code.to_code_theme(14.0);
        let job = highlight(&theme, text, lang);
        assert_eq!(job.text, text, "lang={lang}");
        let mut cursor = 0usize;
        for sec in &job.sections {
            assert_eq!(sec.byte_range.start.0, cursor, "gap in lang={lang}");
            assert!(sec.byte_range.end.0 >= sec.byte_range.start.0);
            assert!(text.is_char_boundary(sec.byte_range.end.0));
            cursor = sec.byte_range.end.0;
        }
        assert_eq!(cursor, text.len(), "incomplete coverage in lang={lang}");
    }

    #[test]
    fn preserves_existing_languages_and_rust_lifetimes() {
        assert_eq!(
            token_type_of("fn f<'a>(x: &'a str) {}", "rust", "fn"),
            Some(TokenType::Keyword)
        );
        assert_eq!(
            token_type_of("fn f<'a>(x: &'a str) {}", "rust", "str"),
            Some(TokenType::Literal)
        );
        assert_eq!(
            token_type_of(r#"let s = "say \"hi\""; done()"#, "rs", r#""say \"hi\"""#),
            Some(TokenType::StringLiteral)
        );
        assert_eq!(
            token_type_of(r#"let s = "say \"hi\""; done()"#, "rs", "done"),
            Some(TokenType::Function)
        );
        assert_eq!(
            token_type_of("SELECT id FROM t -- 注释", "sql", "SELECT"),
            Some(TokenType::Keyword)
        );
        assert_eq!(
            token_type_of("SELECT id FROM t -- 注释", "sql", "-- 注释"),
            Some(TokenType::Comment)
        );
        assert_eq!(
            token_type_of("const s = `hi`; log(s)", "tsx", "`hi`"),
            Some(TokenType::StringLiteral)
        );
        assert_eq!(
            token_type_of(r#"x = """doc""" # c"#, "python", r#""""doc""""#),
            Some(TokenType::StringLiteral)
        );
    }

    #[test]
    fn highlights_all_twelve_new_languages_and_aliases() {
        // 1. Go
        assert!(is_supported_lang("golang"));
        assert_eq!(
            token_type_of("package main\nfunc greet() { s := `raw` }", "go", "package"),
            Some(TokenType::Keyword)
        );
        assert_eq!(
            token_type_of("package main\nfunc greet() { s := `raw` }", "golang", "greet"),
            Some(TokenType::Function)
        );
        assert_eq!(
            token_type_of("package main\nfunc greet() { s := `raw` }", "go", "`raw`"),
            Some(TokenType::StringLiteral)
        );

        // 2. Java
        assert_eq!(
            token_type_of("public class App { String s = \"hi\"; }", "java", "public"),
            Some(TokenType::Keyword)
        );

        // 3. C#
        assert!(is_supported_lang("cs"));
        assert!(is_supported_lang("csharp"));
        assert_eq!(
            token_type_of("public async Task RunAsync() {}", "cs", "async"),
            Some(TokenType::Keyword)
        );
        assert_eq!(
            token_type_of("public async Task RunAsync() {}", "csharp", "RunAsync"),
            Some(TokenType::Function)
        );

        // 4. Kotlin
        assert!(is_supported_lang("kt"));
        assert_eq!(
            token_type_of("data class User(val name: String)", "kt", "data"),
            Some(TokenType::Keyword)
        );

        // 5. Swift
        assert_eq!(
            token_type_of("struct Point { let x = 1 }", "swift", "struct"),
            Some(TokenType::Keyword)
        );

        // 6. PHP
        assert_eq!(
            token_type_of("<?php\nfunction greet() { echo 'hi'; }\n", "php", "echo"),
            Some(TokenType::Keyword)
        );
        assert_eq!(
            token_type_of("<?php\nfunction greet() { echo 'hi'; }\n", "php", "'hi'"),
            Some(TokenType::StringLiteral)
        );

        // 7. HTML / XML / SVG
        assert!(is_supported_lang("xml"));
        assert!(is_supported_lang("svg"));
        let html = "<!-- 注 -->\n<div class=\"box\">hi</div>";
        assert_eq!(token_type_of(html, "html", "<!-- 注 -->"), Some(TokenType::Comment));
        assert_eq!(token_type_of(html, "html", "div"), Some(TokenType::Keyword));
        assert_eq!(token_type_of(html, "html", "class"), Some(TokenType::Function));
        assert_eq!(token_type_of(html, "html", "\"box\""), Some(TokenType::StringLiteral));

        // 8. CSS
        let css = "@media screen { .btn { color: rgb(1, 2, 3); /* ok */ } }";
        assert_eq!(token_type_of(css, "css", "@media"), Some(TokenType::Keyword));
        assert_eq!(token_type_of(css, "css", "color"), Some(TokenType::Keyword));
        assert_eq!(token_type_of(css, "css", "rgb"), Some(TokenType::Function));
        assert_eq!(token_type_of(css, "css", "/* ok */"), Some(TokenType::Comment));

        // 9. PowerShell
        assert!(is_supported_lang("ps1"));
        assert!(is_supported_lang("pwsh"));
        let ps = "<# block #>\nIf ($true) { Write-Host \"你好\" }";
        assert_eq!(token_type_of(ps, "pwsh", "<# block #>"), Some(TokenType::Comment));
        assert_eq!(token_type_of(ps, "ps1", "If"), Some(TokenType::Keyword));
        assert_eq!(token_type_of(ps, "powershell", "$true"), Some(TokenType::Keyword));
        assert_eq!(token_type_of(ps, "ps1", "Write-Host"), Some(TokenType::Function));
        assert_eq!(token_type_of(ps, "ps1", "\"你好\""), Some(TokenType::StringLiteral));

        // 10. Dockerfile
        assert!(is_supported_lang("docker"));
        let df = "# base\nFROM rust:1.95 AS builder\nRUN cargo build";
        assert_eq!(token_type_of(df, "dockerfile", "# base"), Some(TokenType::Comment));
        assert_eq!(token_type_of(df, "dockerfile", "FROM"), Some(TokenType::Keyword));
        assert_eq!(token_type_of(df, "docker", "RUN"), Some(TokenType::Keyword));

        // 11. diff
        assert!(is_supported_lang("patch"));
        let diff = "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new\n ctx";
        assert_eq!(token_type_of(diff, "diff", "@@ -1 +1 @@"), Some(TokenType::Function));
        assert_eq!(token_type_of(diff, "diff", "-old"), Some(TokenType::Keyword));
        assert_eq!(token_type_of(diff, "diff", "+new"), Some(TokenType::StringLiteral));

        // 12. Markdown
        assert!(is_supported_lang("md"));
        let md = "# 标题\n> 引用\n- [链接](https://example.com) `code`\n```rust\nlet x = 1;\n```";
        assert_eq!(token_type_of(md, "md", "# 标题"), Some(TokenType::Keyword));
        assert_eq!(token_type_of(md, "markdown", "> 引用"), Some(TokenType::Comment));
        assert_eq!(token_type_of(md, "md", "[链接]"), Some(TokenType::Function));
        assert_eq!(token_type_of(md, "md", "`code`"), Some(TokenType::StringLiteral));
    }

    #[test]
    fn all_supported_languages_cover_utf8_and_unterminated_inputs_safely() {
        let sample = "中文 🚀 \"未闭合\n/* 未闭合注释\n'未闭合\n<!-- 未闭合\n<# 未闭合\n";
        for lang in [
            "c",
            "cpp",
            "js",
            "ts",
            "json",
            "py",
            "rs",
            "bash",
            "sql",
            "toml",
            "yaml",
            "go",
            "java",
            "cs",
            "kt",
            "swift",
            "php",
            "html",
            "xml",
            "css",
            "scss",
            "ps1",
            "dockerfile",
            "diff",
            "md",
        ] {
            assert_full_coverage(sample, lang);
        }
    }
}
