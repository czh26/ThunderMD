//! 文本编码识别、BOM 处理、换行符探测与编解码模块。

use serde::{Deserialize, Serialize};
use std::borrow::Cow;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum TextEncoding {
    #[default]
    Utf8,
    Utf16Le,
    Utf16Be,
    Gbk,
}

impl TextEncoding {
    #[allow(dead_code)]
    pub const ALL: [Self; 4] = [Self::Utf8, Self::Utf16Le, Self::Utf16Be, Self::Gbk];

    pub fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf16Le => "UTF-16 LE",
            Self::Utf16Be => "UTF-16 BE",
            Self::Gbk => "GBK",
        }
    }

    #[allow(dead_code)]
    pub fn display_label(self, has_bom: bool) -> &'static str {
        if self == Self::Utf8 && has_bom {
            "UTF-8 BOM"
        } else {
            self.label()
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum LineEnding {
    #[default]
    Lf,
    CrLf,
}

impl LineEnding {
    #[allow(dead_code)]
    pub const ALL: [Self; 2] = [Self::Lf, Self::CrLf];

    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            Self::Lf => "LF",
            Self::CrLf => "CRLF",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedText {
    pub text: String,
    pub encoding: TextEncoding,
    pub has_bom: bool,
    pub line_ending: LineEnding,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    UnrecognizedEncoding,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EncodeError {
    Unmappable { encoding: TextEncoding },
}

const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];
const UTF16_LE_BOM: &[u8] = &[0xFF, 0xFE];
const UTF16_BE_BOM: &[u8] = &[0xFE, 0xFF];
const UTF32_LE_BOM: &[u8] = &[0xFF, 0xFE, 0x00, 0x00];
const UTF32_BE_BOM: &[u8] = &[0x00, 0x00, 0xFE, 0xFF];

/// 识别 UTF-8 / UTF-16 LE / UTF-16 BE 的 BOM，并返回去掉 BOM 后的字节切片。
pub fn detect_bom(bytes: &[u8]) -> Option<(TextEncoding, &[u8])> {
    if let Some(rest) = bytes.strip_prefix(UTF8_BOM) {
        return Some((TextEncoding::Utf8, rest));
    }
    if bytes.starts_with(UTF32_LE_BOM) {
        return None;
    }
    if let Some(rest) = bytes.strip_prefix(UTF16_LE_BOM) {
        return Some((TextEncoding::Utf16Le, rest));
    }
    if let Some(rest) = bytes.strip_prefix(UTF16_BE_BOM) {
        return Some((TextEncoding::Utf16Be, rest));
    }
    None
}

/// 使用指定编码容错解码（供 HTML 导入在检测到 BOM 后使用）。
pub fn decode_with_encoding_lossy(encoding: TextEncoding, bytes: &[u8]) -> String {
    match encoding {
        TextEncoding::Utf8 => String::from_utf8_lossy(bytes).into_owned(),
        TextEncoding::Utf16Le => encoding_rs::UTF_16LE.decode_without_bom_handling(bytes).0.into_owned(),
        TextEncoding::Utf16Be => encoding_rs::UTF_16BE.decode_without_bom_handling(bytes).0.into_owned(),
        TextEncoding::Gbk => encoding_rs::GB18030.decode_without_bom_handling(bytes).0.into_owned(),
    }
}

/// 无 BOM 文本严格解码：优先合法 UTF-8，其次无替代字符的 GB18030（兼容 GBK）。
pub fn decode_without_bom(bytes: &[u8]) -> Result<(String, TextEncoding), DecodeError> {
    // 拒绝含 NUL 字节的二进制文件或无 BOM 的 UTF-16/UTF-32 数据。
    if bytes.contains(&0) {
        return Err(DecodeError::UnrecognizedEncoding);
    }
    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return Ok((utf8.to_owned(), TextEncoding::Utf8));
    }
    if let Some(cow) = encoding_rs::GB18030.decode_without_bom_handling_and_without_replacement(bytes) {
        return Ok((cow.into_owned(), TextEncoding::Gbk));
    }
    Err(DecodeError::UnrecognizedEncoding)
}

/// 无 BOM 容错解码：合法 UTF-8 → GB18030 回退（供 HTML 导入在无 BOM/meta 时使用）。
pub fn decode_without_bom_lossy(bytes: &[u8]) -> String {
    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return utf8.to_owned();
    }
    encoding_rs::GB18030.decode_without_bom_handling(bytes).0.into_owned()
}

/// 统计文本中的换行符类型（CRLF 与 LF 混合时取多数；相等或无换行时取 LF）。
pub fn detect_line_ending(text: &str) -> LineEnding {
    let bytes = text.as_bytes();
    let mut crlf = 0usize;
    let mut lf_only = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            if i > 0 && bytes[i - 1] == b'\r' {
                crlf += 1;
            } else {
                lf_only += 1;
            }
        }
    }
    if crlf > lf_only {
        LineEnding::CrLf
    } else {
        LineEnding::Lf
    }
}

/// 将文本中的 `\r\n` 统一归一化为编辑器内部使用的 `\n`。
pub fn normalize_line_endings(text: String) -> String {
    if text.contains("\r\n") {
        text.replace("\r\n", "\n")
    } else {
        text
    }
}

/// 按目标换行符格式化文本（先清理可能混入的 `\r\n`，避免出现 `\r\r\n`）。
pub fn apply_line_ending(text: &str, line_ending: LineEnding) -> Cow<'_, str> {
    let normalized = if text.contains("\r\n") {
        Cow::Owned(text.replace("\r\n", "\n"))
    } else {
        Cow::Borrowed(text)
    };
    match line_ending {
        LineEnding::Lf => normalized,
        LineEnding::CrLf => {
            if normalized.contains('\n') {
                Cow::Owned(normalized.replace('\n', "\r\n"))
            } else {
                normalized
            }
        }
    }
}

fn decode_utf16_strict(bytes: &[u8], little_endian: bool) -> Result<String, DecodeError> {
    if !bytes.len().is_multiple_of(2) {
        return Err(DecodeError::UnrecognizedEncoding);
    }
    let (chunks, _) = bytes.as_chunks::<2>();
    let units = chunks.iter().map(|&c| {
        if little_endian {
            u16::from_le_bytes(c)
        } else {
            u16::from_be_bytes(c)
        }
    });
    char::decode_utf16(units)
        .collect::<Result<String, _>>()
        .map_err(|_| DecodeError::UnrecognizedEncoding)
}

/// 严格解码 `.md` / 纯文本字节流：BOM（UTF-8 / UTF-16 LE / UTF-16 BE）→ 合法 UTF-8 → GB18030。
pub fn decode_text_bytes(bytes: &[u8]) -> Result<DecodedText, DecodeError> {
    if bytes.starts_with(UTF32_LE_BOM) || bytes.starts_with(UTF32_BE_BOM) {
        return Err(DecodeError::UnrecognizedEncoding);
    }

    let (raw, encoding, has_bom) = if let Some((enc, rest)) = detect_bom(bytes) {
        let s = match enc {
            TextEncoding::Utf8 => std::str::from_utf8(rest)
                .map_err(|_| DecodeError::UnrecognizedEncoding)?
                .to_owned(),
            TextEncoding::Utf16Le => decode_utf16_strict(rest, true)?,
            TextEncoding::Utf16Be => decode_utf16_strict(rest, false)?,
            TextEncoding::Gbk => unreachable!("detect_bom never returns Gbk"),
        };
        (s, enc, true)
    } else {
        let (s, enc) = decode_without_bom(bytes)?;
        (s, enc, false)
    };

    let line_ending = detect_line_ending(&raw);
    let text = normalize_line_endings(raw);
    Ok(DecodedText {
        text,
        encoding,
        has_bom,
        line_ending,
    })
}

/// 按用户显式指定的编码严格解码字节流（供状态栏「以其他编码重新打开」使用）。
pub fn decode_text_bytes_as(
    bytes: &[u8],
    encoding: TextEncoding,
    prefer_bom: bool,
) -> Result<DecodedText, DecodeError> {
    let (raw, has_bom) = match encoding {
        TextEncoding::Utf8 => {
            if bytes.contains(&0) {
                return Err(DecodeError::UnrecognizedEncoding);
            }
            let slice = bytes.strip_prefix(UTF8_BOM).unwrap_or(bytes);
            let s = std::str::from_utf8(slice)
                .map_err(|_| DecodeError::UnrecognizedEncoding)?
                .to_owned();
            (s, prefer_bom)
        }
        TextEncoding::Utf16Le => {
            if bytes.starts_with(UTF32_LE_BOM) {
                return Err(DecodeError::UnrecognizedEncoding);
            }
            let (has_bom, slice) = match bytes.strip_prefix(UTF16_LE_BOM) {
                Some(rest) => (true, rest),
                None => (false, bytes),
            };
            (decode_utf16_strict(slice, true)?, has_bom)
        }
        TextEncoding::Utf16Be => {
            if bytes.starts_with(UTF32_BE_BOM) {
                return Err(DecodeError::UnrecognizedEncoding);
            }
            let (has_bom, slice) = match bytes.strip_prefix(UTF16_BE_BOM) {
                Some(rest) => (true, rest),
                None => (false, bytes),
            };
            (decode_utf16_strict(slice, false)?, has_bom)
        }
        TextEncoding::Gbk => {
            if bytes.contains(&0) {
                return Err(DecodeError::UnrecognizedEncoding);
            }
            let cow = encoding_rs::GB18030
                .decode_without_bom_handling_and_without_replacement(bytes)
                .ok_or(DecodeError::UnrecognizedEncoding)?;
            (cow.into_owned(), false)
        }
    };

    let line_ending = detect_line_ending(&raw);
    let text = normalize_line_endings(raw);
    Ok(DecodedText {
        text,
        encoding,
        has_bom,
        line_ending,
    })
}

/// 用户确认后，强制按 UTF-8（替换非法字节）打开文件。
pub fn decode_lossy_utf8(bytes: &[u8]) -> DecodedText {
    let (has_bom, slice) = match bytes.strip_prefix(UTF8_BOM) {
        Some(rest) => (true, rest),
        None => (false, bytes),
    };
    let raw = String::from_utf8_lossy(slice).into_owned();
    let line_ending = detect_line_ending(&raw);
    let text = normalize_line_endings(raw);
    DecodedText {
        text,
        encoding: TextEncoding::Utf8,
        has_bom,
        line_ending,
    }
}

/// 解码文件前缀用于侧边栏文章列表摘要预览（支持截断的 UTF-8 多字节字符、UTF-16 BOM 与 GBK）。
pub fn decode_text_preview(bytes: &[u8]) -> String {
    if let Some((enc, rest)) = detect_bom(bytes) {
        let slice = if matches!(enc, TextEncoding::Utf16Le | TextEncoding::Utf16Be) && !rest.len().is_multiple_of(2) {
            &rest[..rest.len() - 1]
        } else {
            rest
        };
        return decode_with_encoding_lossy(enc, slice);
    }

    // 截断读入前 8 KB 时可能在 UTF-8 多字节序列中间断开，最多裁掉末尾 3 个字节再尝试 UTF-8。
    let min_end = bytes.len().saturating_sub(3);
    for end in (min_end..=bytes.len()).rev() {
        if let Ok(s) = std::str::from_utf8(&bytes[..end]) {
            return s.to_owned();
        }
    }

    encoding_rs::GB18030.decode_without_bom_handling(bytes).0.into_owned()
}

/// 按文档记录的编码、BOM 与换行符编码为字节流；存在无法表示的字符时返回错误。
pub fn encode_text_bytes(
    text: &str,
    encoding: TextEncoding,
    has_bom: bool,
    line_ending: LineEnding,
) -> Result<Vec<u8>, EncodeError> {
    let converted = apply_line_ending(text, line_ending);
    match encoding {
        TextEncoding::Utf8 => {
            let mut out = Vec::with_capacity(converted.len() + if has_bom { UTF8_BOM.len() } else { 0 });
            if has_bom {
                out.extend_from_slice(UTF8_BOM);
            }
            out.extend_from_slice(converted.as_bytes());
            Ok(out)
        }
        TextEncoding::Utf16Le => {
            let mut out = Vec::with_capacity(converted.len() * 2 + if has_bom { UTF16_LE_BOM.len() } else { 0 });
            if has_bom {
                out.extend_from_slice(UTF16_LE_BOM);
            }
            for unit in converted.encode_utf16() {
                out.extend_from_slice(&unit.to_le_bytes());
            }
            Ok(out)
        }
        TextEncoding::Utf16Be => {
            let mut out = Vec::with_capacity(converted.len() * 2 + if has_bom { UTF16_BE_BOM.len() } else { 0 });
            if has_bom {
                out.extend_from_slice(UTF16_BE_BOM);
            }
            for unit in converted.encode_utf16() {
                out.extend_from_slice(&unit.to_be_bytes());
            }
            Ok(out)
        }
        TextEncoding::Gbk => {
            let (cow, _, had_errors) = encoding_rs::GBK.encode(&converted);
            if had_errors {
                return Err(EncodeError::Unmappable {
                    encoding: TextEncoding::Gbk,
                });
            }
            Ok(cow.into_owned())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_utf16_bytes(text: &str, le: bool, with_bom: bool) -> Vec<u8> {
        let mut out = Vec::new();
        if with_bom {
            out.extend_from_slice(if le { UTF16_LE_BOM } else { UTF16_BE_BOM });
        }
        for u in text.encode_utf16() {
            out.extend_from_slice(&if le { u.to_le_bytes() } else { u.to_be_bytes() });
        }
        out
    }

    #[test]
    fn roundtrip_preserves_bytes_for_all_encodings_and_line_endings() {
        let sample_crlf = "# 标题\r\n\r\n正文内容 Hello World\r\n第二行\r\n";
        let sample_lf = "# 标题\n\n正文内容 Hello World\n第二行\n";

        // 1. UTF-8 无 BOM + LF / CRLF
        for &(raw, expected_le) in &[(sample_lf, LineEnding::Lf), (sample_crlf, LineEnding::CrLf)] {
            let dec = decode_text_bytes(raw.as_bytes()).unwrap();
            assert_eq!(dec.encoding, TextEncoding::Utf8);
            assert!(!dec.has_bom);
            assert_eq!(dec.line_ending, expected_le);
            assert_eq!(dec.text, sample_lf);
            let enc = encode_text_bytes(&dec.text, dec.encoding, dec.has_bom, dec.line_ending).unwrap();
            assert_eq!(enc, raw.as_bytes());
        }

        // 2. UTF-8 带 BOM + CRLF
        let mut utf8_bom = UTF8_BOM.to_vec();
        utf8_bom.extend_from_slice(sample_crlf.as_bytes());
        let dec = decode_text_bytes(&utf8_bom).unwrap();
        assert_eq!(dec.encoding, TextEncoding::Utf8);
        assert!(dec.has_bom);
        assert_eq!(dec.line_ending, LineEnding::CrLf);
        let enc = encode_text_bytes(&dec.text, dec.encoding, dec.has_bom, dec.line_ending).unwrap();
        assert_eq!(enc, utf8_bom);

        // 3. UTF-16 LE 带 BOM（含 emoji 代理对与 CRLF）
        let utf16_text = "# 标题 ⚡\r\n第二行 😀\r\n";
        let utf16_le = to_utf16_bytes(utf16_text, true, true);
        let dec = decode_text_bytes(&utf16_le).unwrap();
        assert_eq!(dec.encoding, TextEncoding::Utf16Le);
        assert!(dec.has_bom);
        assert_eq!(dec.line_ending, LineEnding::CrLf);
        assert_eq!(dec.text, "# 标题 ⚡\n第二行 😀\n");
        let enc = encode_text_bytes(&dec.text, dec.encoding, dec.has_bom, dec.line_ending).unwrap();
        assert_eq!(enc, utf16_le);

        // 4. UTF-16 BE 带 BOM + LF
        let utf16_be = to_utf16_bytes("# 标题 ⚡\n第二行\n", false, true);
        let dec = decode_text_bytes(&utf16_be).unwrap();
        assert_eq!(dec.encoding, TextEncoding::Utf16Be);
        assert!(dec.has_bom);
        assert_eq!(dec.line_ending, LineEnding::Lf);
        let enc = encode_text_bytes(&dec.text, dec.encoding, dec.has_bom, dec.line_ending).unwrap();
        assert_eq!(enc, utf16_be);

        // 5. GBK + CRLF / LF
        for &(raw, expected_le) in &[(sample_crlf, LineEnding::CrLf), (sample_lf, LineEnding::Lf)] {
            let (gbk_bytes, _, had_err) = encoding_rs::GBK.encode(raw);
            assert!(!had_err);
            let dec = decode_text_bytes(&gbk_bytes).unwrap();
            assert_eq!(dec.encoding, TextEncoding::Gbk);
            assert!(!dec.has_bom);
            assert_eq!(dec.line_ending, expected_le);
            let enc = encode_text_bytes(&dec.text, dec.encoding, dec.has_bom, dec.line_ending).unwrap();
            assert_eq!(enc, gbk_bytes.as_ref());
        }
    }

    #[test]
    fn mixed_line_endings_choose_majority() {
        let mostly_crlf = "a\r\nb\r\nc\nd";
        let dec = decode_text_bytes(mostly_crlf.as_bytes()).unwrap();
        assert_eq!(dec.line_ending, LineEnding::CrLf);
        assert_eq!(dec.text, "a\nb\nc\nd");
        let enc = encode_text_bytes(&dec.text, dec.encoding, dec.has_bom, dec.line_ending).unwrap();
        assert_eq!(enc, b"a\r\nb\r\nc\r\nd");

        let mostly_lf = "a\nb\nc\r\nd";
        let dec2 = decode_text_bytes(mostly_lf.as_bytes()).unwrap();
        assert_eq!(dec2.line_ending, LineEnding::Lf);
        assert_eq!(dec2.text, "a\nb\nc\nd");
        let enc2 = encode_text_bytes(&dec2.text, dec2.encoding, dec2.has_bom, dec2.line_ending).unwrap();
        assert_eq!(enc2, b"a\nb\nc\nd");

        let tied = "a\r\nb\nc";
        assert_eq!(detect_line_ending(tied), LineEnding::Lf);
    }

    #[test]
    fn gbk_with_emoji_returns_unmappable_error() {
        let (gbk_bytes, _, _) = encoding_rs::GBK.encode("中文内容\n");
        let mut dec = decode_text_bytes(&gbk_bytes).unwrap();
        dec.text.push('😀');
        let err = encode_text_bytes(&dec.text, dec.encoding, dec.has_bom, dec.line_ending).unwrap_err();
        assert_eq!(
            err,
            EncodeError::Unmappable {
                encoding: TextEncoding::Gbk
            }
        );
    }

    #[test]
    fn unrecognized_encodings_return_error_instead_of_replacement() {
        // 含 NUL 字节的二进制 / 无 BOM UTF-16 数据
        assert_eq!(
            decode_text_bytes(&[0x41, 0x00, 0x42, 0x00]),
            Err(DecodeError::UnrecognizedEncoding)
        );
        // UTF-32 LE BOM
        assert_eq!(
            decode_text_bytes(&[0xFF, 0xFE, 0x00, 0x00, 0x41, 0x00, 0x00, 0x00]),
            Err(DecodeError::UnrecognizedEncoding)
        );
        // 带 UTF-8 BOM 但正文含非法 UTF-8 序列
        assert_eq!(
            decode_text_bytes(&[0xEF, 0xBB, 0xBF, 0xFF, 0xFE]),
            Err(DecodeError::UnrecognizedEncoding)
        );
        // 奇数长度的 UTF-16 LE
        assert_eq!(
            decode_text_bytes(&[0xFF, 0xFE, 0x41]),
            Err(DecodeError::UnrecognizedEncoding)
        );
        // 既不是 UTF-8 也不是合法 GB18030 的字节序列
        assert_eq!(
            decode_text_bytes(&[0x80, 0x20, 0xFF, 0xFE]),
            Err(DecodeError::UnrecognizedEncoding)
        );
    }

    #[test]
    fn decode_text_bytes_as_explicit_encodings_and_errors() {
        let (gbk_bytes, _, _) = encoding_rs::GBK.encode("你好世界\r\n");
        let dec_gbk = decode_text_bytes_as(&gbk_bytes, TextEncoding::Gbk, false).unwrap();
        assert_eq!(dec_gbk.text, "你好世界\n");
        assert_eq!(dec_gbk.encoding, TextEncoding::Gbk);
        assert_eq!(dec_gbk.line_ending, LineEnding::CrLf);

        // GBK 字节强行按 UTF-8 解码必须失败
        assert_eq!(
            decode_text_bytes_as(&gbk_bytes, TextEncoding::Utf8, false),
            Err(DecodeError::UnrecognizedEncoding)
        );

        // 无 BOM UTF-16 LE / BE 显式指定编码时可成功解码
        let utf16_le_no_bom = to_utf16_bytes("测试⚡\n", true, false);
        assert_eq!(
            decode_text_bytes(&utf16_le_no_bom),
            Err(DecodeError::UnrecognizedEncoding)
        );
        let dec_le = decode_text_bytes_as(&utf16_le_no_bom, TextEncoding::Utf16Le, true).unwrap();
        assert_eq!(dec_le.text, "测试⚡\n");
        assert!(!dec_le.has_bom);

        let utf16_be_bom = to_utf16_bytes("测试⚡\n", false, true);
        let dec_be = decode_text_bytes_as(&utf16_be_bom, TextEncoding::Utf16Be, true).unwrap();
        assert_eq!(dec_be.text, "测试⚡\n");
        assert!(dec_be.has_bom);

        // UTF-8 与 UTF-8 BOM 互转重开
        let mut utf8_bom = UTF8_BOM.to_vec();
        utf8_bom.extend_from_slice("内容".as_bytes());
        let as_utf8 = decode_text_bytes_as(&utf8_bom, TextEncoding::Utf8, false).unwrap();
        assert_eq!(as_utf8.text, "内容");
        assert!(!as_utf8.has_bom);
        let as_utf8_bom = decode_text_bytes_as(&utf8_bom, TextEncoding::Utf8, true).unwrap();
        assert_eq!(as_utf8_bom.text, "内容");
        assert!(as_utf8_bom.has_bom);
    }
}
