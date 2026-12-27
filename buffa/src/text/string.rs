//! Textproto string-literal escaping and unescaping.
//!
//! The textproto string grammar is byte-oriented: `\xNN` and `\NNN` octal
//! escapes produce raw bytes, so a string literal may decode to arbitrary
//! non-UTF-8 data. This is intentional — proto `bytes` fields use the same
//! literal syntax. [`unescape`] therefore returns `Vec<u8>`, and the
//! UTF-8-validating wrapper [`unescape_str`] sits on top.
//!
//! Escape sequences (reference: protobuf-go `decode_string.go` and the
//! [C++ tokenizer](https://github.com/protocolbuffers/protobuf/blob/v33.5/src/google/protobuf/io/tokenizer.cc)):
//!
//! | escape      | result                                                  |
//! |-------------|---------------------------------------------------------|
//! | `\n \r \t`  | newline, carriage return, tab                           |
//! | `\" \' \\`  | literal quote, apostrophe, backslash                    |
//! | `\?`        | literal `?` (C legacy)                                  |
//! | `\a \b`     | BEL (0x07), BS (0x08)                                   |
//! | `\f \v`     | FF (0x0C), VT (0x0B)                                    |
//! | `\NNN`      | 1–3 octal digits → one byte (value must be ≤ 255)       |
//! | `\xNN \XNN` | 1–2 hex digits → one byte                               |
//! | `\uNNNN`    | 4 hex digits → UTF-8 encoding of that code point        |
//! | `\UNNNNNNNN`| 8 hex digits → UTF-8 encoding of that code point        |
//!
//! `\u` is BMP-only — surrogates (U+D800..U+DFFF) are rejected, even as a
//! well-formed pair. For non-BMP code points use `\U` (e.g. `\U0001F600`).

use alloc::borrow::Cow;
use alloc::vec::Vec;
use core::fmt::Write;

// Copy only the plain prefix at the start of each literal. Scanning after each
// escape adds overhead to escape-heavy strings.
const BULK_COPY_MIN_RUN: usize = 32;

/// Error returned by [`unescape`] and [`unescape_str`].
///
/// Its `Display` text is the [`BadEscape`](Self::BadEscape) reason and byte
/// offset, or `unescaped bytes are not valid UTF-8`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum UnescapeError {
    /// The unescaped bytes are not valid UTF-8. Only produced by
    /// [`unescape_str`]; [`unescape`] is byte-level and never returns this.
    #[error("unescaped bytes are not valid UTF-8")]
    InvalidUtf8,
    /// A malformed escape sequence or structural problem in the literal.
    ///
    /// `offset` is a byte index into the token `raw` passed to
    /// [`unescape`] / [`unescape_str`], pointing at the
    /// start of the offending escape (the `\`) when applicable, or at the
    /// byte where the structural rule failed otherwise.
    #[error("{reason} (byte {offset})")]
    BadEscape {
        /// Human-readable failure (same strings as before this field existed).
        reason: &'static str,
        /// Byte offset into the literal token `raw`.
        offset: usize,
    },
}

#[inline]
fn bad_escape(raw_len: usize, at: usize, reason: &'static str) -> UnescapeError {
    UnescapeError::BadEscape {
        reason,
        offset: at.min(raw_len),
    }
}

/// Unescape a textproto string token — one or more adjacent quoted literals —
/// into a byte vector.
///
/// Adjacent literals (`"foo" 'bar'`) are concatenated: whitespace and `#`
/// comments between them are consumed, the enclosing quotes are stripped, and
/// escapes are resolved. This matches the textproto grammar's treatment of
/// `"a" "b"` as a single scalar value `"ab"`.
///
/// # Errors
///
/// Returns [`UnescapeError::BadEscape`] when `raw` does not begin with `"` or
/// `'`, when anything other than whitespace and `#` comments follows the last
/// literal, and on the first malformed escape or unterminated literal.
pub fn unescape(raw: &str) -> Result<Vec<u8>, UnescapeError> {
    let mut out = Vec::new();
    let raw_len = raw.len();
    let mut s = raw.as_bytes();
    let at = |s: &[u8]| raw_len - s.len();
    loop {
        // Each iteration consumes one quoted literal. Every iteration after
        // the first starts at a quote (checked at the bottom of the loop), so
        // the two error arms report on the start of `raw`.
        let quote = match s.first() {
            Some(&quote @ (b'"' | b'\'')) => quote,
            Some(_) => {
                return Err(bad_escape(
                    raw_len,
                    at(s),
                    "string literal must start with a quote",
                ));
            }
            None => return Err(bad_escape(raw_len, at(s), "unterminated string")),
        };
        s = &s[1..];
        if s.len() > BULK_COPY_MIN_RUN {
            if let Some(&first) = s.first() {
                if first != quote && first != b'\\' && first != b'\n' && first != 0 {
                    // Long strings without escapes are common. Copy the first
                    // plain run once, then let the parser handle its boundary.
                    let end = s
                        .iter()
                        .position(|&b| b == quote || b == b'\\' || b == b'\n' || b == 0)
                        .unwrap_or(s.len());
                    if end >= BULK_COPY_MIN_RUN {
                        out.extend_from_slice(&s[..end]);
                        s = &s[end..];
                    }
                }
            }
        }
        loop {
            match s.first() {
                None => return Err(bad_escape(raw_len, at(s), "unterminated string")),
                Some(&c) if c == quote => {
                    s = &s[1..];
                    break;
                }
                Some(b'\n') | Some(0) => {
                    return Err(bad_escape(
                        raw_len,
                        at(s),
                        "raw newline/NUL in string literal",
                    ));
                }
                Some(b'\\') => {
                    let escape_at = at(s);
                    s = &s[1..];
                    let Some(&esc) = s.first() else {
                        return Err(bad_escape(raw_len, escape_at, "unterminated escape"));
                    };
                    s = &s[1..];
                    match esc {
                        b'"' | b'\'' | b'\\' | b'?' => out.push(esc),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'a' => out.push(0x07),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0C),
                        b'v' => out.push(0x0B),
                        b'0'..=b'7' => {
                            // 1–3 octal digits, first already consumed.
                            let mut v = (esc - b'0') as u32;
                            let mut n = 0;
                            while n < 2 {
                                match s.first() {
                                    Some(&d @ b'0'..=b'7') => {
                                        v = v * 8 + (d - b'0') as u32;
                                        s = &s[1..];
                                        n += 1;
                                    }
                                    _ => break,
                                }
                            }
                            if v > 0xFF {
                                return Err(bad_escape(
                                    raw_len,
                                    escape_at,
                                    "octal escape out of range",
                                ));
                            }
                            out.push(v as u8);
                        }
                        b'x' | b'X' => {
                            // 1–2 hex digits.
                            let (v, consumed) = take_hex(s, 2);
                            if consumed == 0 {
                                return Err(bad_escape(raw_len, escape_at, "invalid \\x escape"));
                            }
                            s = &s[consumed..];
                            out.push(v as u8);
                        }
                        b'u' => {
                            let (cp, n) = take_hex(s, 4);
                            if n != 4 {
                                return Err(bad_escape(raw_len, escape_at, "invalid \\u escape"));
                            }
                            s = &s[4..];
                            // Textproto's \u is BMP-only — surrogate codepoints are
                            // rejected outright (no UTF-16 pair recombination). For
                            // non-BMP, use \U00010437 etc.
                            if (0xD800..0xE000).contains(&cp) {
                                return Err(bad_escape(
                                    raw_len,
                                    escape_at,
                                    "\\u escape is surrogate; use \\U for non-BMP",
                                ));
                            }
                            push_utf8(&mut out, cp, escape_at)?;
                        }
                        b'U' => {
                            let (cp, n) = take_hex(s, 8);
                            if n != 8 {
                                return Err(bad_escape(raw_len, escape_at, "invalid \\U escape"));
                            }
                            s = &s[8..];
                            push_utf8(&mut out, cp, escape_at)?;
                        }
                        _ => {
                            return Err(bad_escape(
                                raw_len,
                                escape_at,
                                "unrecognised escape sequence",
                            ));
                        }
                    }
                }
                Some(&c) => {
                    out.push(c);
                    s = &s[1..];
                }
            }
        }
        // Skip whitespace and comments. Another quote continues the
        // concatenation; the end of input completes it.
        s = super::token::consume_ws(s);
        match s.first() {
            Some(b'"' | b'\'') => {}
            Some(_) => {
                return Err(bad_escape(
                    raw_len,
                    at(s),
                    "unexpected content after string literal",
                ));
            }
            None => return Ok(out),
        }
    }
}

/// Unescape a textproto string token and validate as UTF-8.
///
/// Borrows the input when the token is a single literal with no escapes and
/// no adjacent concatenation — the common case for identifiers and short
/// strings. Otherwise allocates.
///
/// # Errors
///
/// As [`unescape`], plus [`UnescapeError::InvalidUtf8`] if the unescaped
/// bytes are not a valid UTF-8 sequence.
pub fn unescape_str(raw: &str) -> Result<Cow<'_, str>, UnescapeError> {
    // Fast path: single literal, ASCII quote, no escapes, no adjacent concat.
    // Scan once for anything that would force owned output.
    let bytes = raw.as_bytes();
    if let Some(&quote) = bytes.first() {
        if (quote == b'"' || quote == b'\'') && bytes.len() >= 2 {
            let inner = &bytes[1..];
            let mut i = 0;
            while i < inner.len() {
                let b = inner[i];
                if b == quote {
                    // Found closing quote. If nothing follows, we can borrow.
                    // Trailing whitespace and comments do not change the literal.
                    let tail = &inner[i + 1..];
                    if super::token::consume_ws(tail).is_empty() {
                        // The original `raw` is &str, so this slice is valid
                        // UTF-8 by construction (no escapes present means no
                        // byte-level rewriting happened).
                        return Ok(Cow::Borrowed(&raw[1..1 + i]));
                    }
                    break;
                }
                if b == b'\\' || b == b'\n' || b == 0 {
                    break;
                }
                i += 1;
            }
        }
    }
    // Slow path.
    let owned = unescape(raw)?;
    alloc::string::String::from_utf8(owned)
        .map(Cow::Owned)
        .map_err(|_| UnescapeError::InvalidUtf8)
}

/// Consume up to `max` hex digits from the front of `s`, returning the
/// accumulated value and the count of digits consumed.
#[inline]
fn take_hex(s: &[u8], max: usize) -> (u32, usize) {
    let mut v: u32 = 0;
    let mut n = 0;
    while n < max && n < s.len() {
        let d = match s[n] {
            c @ b'0'..=b'9' => c - b'0',
            c @ b'a'..=b'f' => c - b'a' + 10,
            c @ b'A'..=b'F' => c - b'A' + 10,
            _ => break,
        };
        v = (v << 4) | d as u32;
        n += 1;
    }
    (v, n)
}

/// Push the UTF-8 encoding of `cp` onto `out`.
#[inline]
fn push_utf8(out: &mut Vec<u8>, cp: u32, escape_at: usize) -> Result<(), UnescapeError> {
    let c = char::from_u32(cp).ok_or(UnescapeError::BadEscape {
        reason: "invalid unicode code point",
        offset: escape_at,
    })?;
    let mut buf = [0u8; 4];
    out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
    Ok(())
}

/// Write `bytes` as a double-quoted textproto string literal to `w`.
///
/// Printable ASCII passes through unchanged except for `"` and `\`, which are
/// escaped. All other bytes (control characters, 0x7F, high-bit bytes) are
/// emitted as `\NNN` three-digit octal escapes. This produces pure-ASCII
/// output regardless of the input bytes.
///
/// # Errors
///
/// Propagates [`core::fmt::Error`] from the underlying writer.
pub fn escape_bytes<W: Write + ?Sized>(bytes: &[u8], w: &mut W) -> core::fmt::Result {
    w.write_char('"')?;
    for &b in bytes {
        match b {
            b'"' => w.write_str("\\\"")?,
            b'\\' => w.write_str("\\\\")?,
            b'\n' => w.write_str("\\n")?,
            b'\r' => w.write_str("\\r")?,
            b'\t' => w.write_str("\\t")?,
            0x20..=0x7E => w.write_char(b as char)?,
            _ => {
                // Three-digit octal. Always three digits so the next char
                // can't be misread as continuing the escape.
                w.write_char('\\')?;
                w.write_char((b'0' + (b >> 6)) as char)?;
                w.write_char((b'0' + ((b >> 3) & 7)) as char)?;
                w.write_char((b'0' + (b & 7)) as char)?;
            }
        }
    }
    w.write_char('"')
}

/// Write `s` as a double-quoted textproto string literal to `w`, preserving
/// multi-byte UTF-8 codepoints as-is.
///
/// Control characters (`< 0x20`), `"`, `\`, and DEL (0x7F) are escaped.
/// Everything else — including non-ASCII codepoints — passes through
/// unmodified. Output is therefore UTF-8, not pure ASCII.
///
/// # Errors
///
/// Propagates [`core::fmt::Error`] from the underlying writer.
pub fn escape_str<W: Write + ?Sized>(s: &str, w: &mut W) -> core::fmt::Result {
    w.write_char('"')?;
    // The common case for long text fields needs no escaping. Check bytes
    // first so we can write the whole UTF-8 string through one call.
    let mut remaining = s;
    if remaining.len() >= 16 {
        if let Some(first_escape) = remaining
            .bytes()
            .position(|b| b == b'"' || b == b'\\' || b < 0x20 || b == 0x7F)
        {
            // These escaped bytes are ASCII, so this index is a UTF-8 boundary.
            if first_escape > 0 {
                w.write_str(&remaining[..first_escape])?;
            }
            remaining = &remaining[first_escape..];
        } else {
            w.write_str(remaining)?;
            return w.write_char('"');
        }
    }
    for c in remaining.chars() {
        match c {
            '"' => w.write_str("\\\"")?,
            '\\' => w.write_str("\\\\")?,
            '\n' => w.write_str("\\n")?,
            '\r' => w.write_str("\\r")?,
            '\t' => w.write_str("\\t")?,
            '\x00'..='\x1F' | '\x7F' => {
                // Octal escape for control chars.
                let b = c as u8;
                w.write_char('\\')?;
                w.write_char((b'0' + (b >> 6)) as char)?;
                w.write_char((b'0' + ((b >> 3) & 7)) as char)?;
                w.write_char((b'0' + (b & 7)) as char)?;
            }
            _ => w.write_char(c)?,
        }
    }
    w.write_char('"')
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::String;

    // ── unescape ────────────────────────────────────────────────────────────

    #[cfg(feature = "std")]
    #[test]
    fn unescape_error_is_a_std_error() {
        fn assert_error<E: std::error::Error>() {}
        assert_error::<UnescapeError>();
    }

    #[test]
    fn unescape_error_display() {
        assert_eq!(
            alloc::format!("{}", unescape_str(r#""\xff""#).unwrap_err()),
            "unescaped bytes are not valid UTF-8"
        );
        assert_eq!(
            alloc::format!("{}", unescape(r#""\xzz""#).unwrap_err()),
            r"invalid \x escape (byte 1)"
        );
    }

    #[test]
    fn unescape_bulk_copies_long_plain_runs() {
        let first = "café 😀 ".repeat(256);
        let second = "abc\"xyz".repeat(256);
        let raw = alloc::format!("\"{first}\\n\" '{second}'");
        let expected = alloc::format!("{first}\n{second}");
        assert_eq!(unescape(&raw).unwrap(), expected.as_bytes());
        assert_eq!(unescape_str(&raw).unwrap(), expected);
    }

    #[test]
    fn unescape_bulk_plain_run_keeps_newline_error() {
        for special in ['\n', '\0'] {
            let raw = alloc::format!("\"{}{special}\"", "x".repeat(512));
            assert_eq!(
                unescape(&raw),
                Err(UnescapeError::BadEscape {
                    reason: "raw newline/NUL in string literal",
                    offset: 513,
                })
            );
        }
    }

    #[test]
    fn unescape_bulk_threshold_keeps_adjacent_escapes() {
        for plain_len in [
            BULK_COPY_MIN_RUN - 1,
            BULK_COPY_MIN_RUN,
            BULK_COPY_MIN_RUN + 1,
        ] {
            let first = "x".repeat(plain_len);
            let last = "y".repeat(64);
            let raw = alloc::format!("\"{first}\\n{last}\"");
            let expected = alloc::format!("{first}\n{last}");
            assert_eq!(unescape(&raw).unwrap(), expected.as_bytes());
        }
    }

    #[test]
    fn unescape_table() {
        // Some(bytes) = success, None = error.
        #[rustfmt::skip]
        let cases: &[(&str, Option<&[u8]>)] = &[
            (r#""hello""#,             Some(b"hello")),
            (r#"'hello'"#,             Some(b"hello")),
            (r#""""#,                  Some(b"")),
            (r#""\n""#,                Some(b"\n")),
            (r#""\r\t""#,              Some(b"\r\t")),
            (r#""\"\\\'""#,            Some(b"\"\\'")),
            (r#""\?""#,                Some(b"?")),
            (r#""\a\b\f\v""#,          Some(&[0x07, 0x08, 0x0C, 0x0B])),
            (r#""\0""#,                Some(&[0x00])),
            (r#""\7""#,                Some(&[0x07])),
            (r#""\77""#,               Some(&[0o77])),       // 63
            (r#""\377""#,              Some(&[0xFF])),       // 255
            (r#""\1234""#,             Some(&[0o123, b'4'])),// 3 digits max, then literal
            (r#""\x41""#,              Some(b"A")),
            (r#""\xa""#,               Some(&[0x0A])),       // 1 hex digit ok
            (r#""\xFF""#,              Some(&[0xFF])),
            (r#""\u0041""#,            Some(b"A")),
            (r#""\u00e9""#,            Some("é".as_bytes())),
            (r#""\U0001F600""#,        Some("😀".as_bytes())),
            (r#""foo" "bar""#,         Some(b"foobar")),        // adjacent concat
            (r#""foo"'bar'"baz""#,     Some(b"foobarbaz")),     // no ws required
            (r#""a"  "b""#,            Some(b"ab")),            // ws between is ok
            ("\"a\" # between\n \"b\"", Some(b"ab")),          // comment between is ok
            ("\"a\" # \"x\"\n \"b\"",   Some(b"ab")),          // a quote in a comment is not a literal
            ("\"a\" # trailing",       Some(b"a")),           // comment running to EOF
            (r##""a#" "#b""##,         Some(b"a##b")),          // `#` inside a literal is data
            // errors:
            (r#""unterminated"#,       None),
            (r#""\"#,                  None),  // lone backslash
            (r#""\400""#,              None),  // octal > 255
            (r#""\x""#,                None),  // \x with no digits
            (r#""\u00""#,              None),  // \u needs 4
            (r#""\U0000""#,            None),  // \U needs 8
            (r#""\uD800""#,            None),  // surrogate (BMP-only: use \U)
            (r#""\uDC00""#,            None),  // surrogate
            (r#""\uD83D\uDE00""#,      None),  // even a well-formed pair — no JSON-style recombination
            (r#""\z""#,                None),  // unknown escape
            ("\"line\nbreak\"",        None),  // raw newline
        ];
        for &(input, expected) in cases {
            let got = unescape(input).ok();
            assert_eq!(got.as_deref(), expected, "input: {input:?}");
        }
    }

    #[test]
    fn unescape_rejects_content_outside_quotes() {
        for (input, reason, offset) in [
            ("", "unterminated string", 0),
            ("hello", "string literal must start with a quote", 0),
            (" hello", "string literal must start with a quote", 0),
            (" \"hello\"", "string literal must start with a quote", 0),
            ("\"a\" b", "unexpected content after string literal", 4),
            ("\"\" hello", "unexpected content after string literal", 3),
            (
                "\"a\" # c\n b",
                "unexpected content after string literal",
                9,
            ),
        ] {
            let got = unescape(input).unwrap_err();
            let UnescapeError::BadEscape {
                reason: r,
                offset: off,
            } = got
            else {
                panic!("input: {input:?}");
            };
            assert_eq!(r, reason, "input: {input:?}");
            assert_eq!(off, offset, "input: {input:?}");
            assert_eq!(unescape_str(input).unwrap_err(), got, "input: {input:?}");
        }
    }

    #[test]
    fn unescape_str_borrows_when_trivial() {
        let got = unescape_str(r#""hello""#).unwrap();
        assert!(matches!(got, Cow::Borrowed("hello")));
    }

    #[test]
    fn unescape_str_owns_when_escaped() {
        let got = unescape_str(r#""hel\nlo""#).unwrap();
        assert!(matches!(got, Cow::Owned(_)));
        assert_eq!(got, "hel\nlo");
    }

    #[test]
    fn unescape_str_owns_when_concatenated() {
        let got = unescape_str(r#""foo" "bar""#).unwrap();
        assert!(matches!(got, Cow::Owned(_)));
        assert_eq!(got, "foobar");
    }

    #[test]
    fn unescape_str_borrows_with_trailing_ws() {
        // Tokenizer may hand over a raw span with trailing whitespace.
        let got = unescape_str("\"hello\"  ").unwrap();
        assert!(matches!(got, Cow::Borrowed("hello")));
    }

    #[test]
    fn unescape_str_borrows_with_trailing_comments() {
        for (input, expected) in [
            ("\"hello\"# trailing", "hello"),
            ("'hello' \t# trailing\n \r\x0B\x0C", "hello"),
            ("\"café 😀\" # café 😀\n# another comment\n", "café 😀"),
            ("\"hello\" # \"another literal\" \\z", "hello"),
            ("\"\" # trailing", ""),
            ("\"a#b\" # trailing", "a#b"),
        ] {
            let got = unescape_str(input).unwrap();
            assert_eq!(got, expected, "input: {input:?}");
            assert!(matches!(got, Cow::Borrowed(_)), "input: {input:?}");
        }
    }

    #[test]
    fn unescape_str_owns_when_comments_separate_literals() {
        for input in ["\"foo\" # between\n \"bar\"", "'foo' # between\n 'bar'"] {
            let got = unescape_str(input).unwrap();
            assert_eq!(got, "foobar", "input: {input:?}");
            assert!(matches!(got, Cow::Owned(_)), "input: {input:?}");
        }
    }

    #[test]
    fn unescape_str_owns_when_escaped_with_trailing_comment() {
        let got = unescape_str("\"hel\\nlo\" # trailing").unwrap();
        assert!(matches!(got, Cow::Owned(_)));
        assert_eq!(got, "hel\nlo");
    }

    #[test]
    fn unescape_str_rejects_bad_utf8() {
        // \xFF is a valid textproto byte escape but not a valid UTF-8 byte.
        assert!(unescape(r#""\xFF""#).is_ok());
        assert!(unescape_str(r#""\xFF""#).is_err());
    }

    #[test]
    fn unescape_uppercase_hex_escapes() {
        let cases: &[(&str, &[u8])] = &[
            (r#""\X41""#, b"A"),
            (r#"'\X4'"#, &[0x04]),
            (r#""\Xff\XaB\X0""#, &[0xFF, 0xAB, 0x00]),
            (r#""\X414""#, b"A4"),
            (r#""\X4G""#, &[0x04, b'G']),
            (r#""\x41" '\X42'"#, b"AB"),
            ("\"\\X41\" # between\n '\\X42'", b"AB"),
            (r#""\XC3\xA9""#, "é".as_bytes()),
        ];
        for &(input, expected) in cases {
            assert_eq!(unescape(input).unwrap(), expected, "input: {input:?}");
        }
    }

    #[test]
    fn unescape_str_uppercase_hex_escapes() {
        for (input, expected) in [(r#""\X41""#, "A"), (r#""\XC3\XA9""#, "é")] {
            let decoded = unescape_str(input).unwrap();
            assert!(matches!(decoded, Cow::Owned(_)));
            assert_eq!(decoded, expected, "input: {input:?}");
        }
        assert_eq!(unescape_str(r#""\Xff""#), Err(UnescapeError::InvalidUtf8));
    }

    #[test]
    fn unescape_uppercase_hex_requires_a_digit() {
        for input in [r#""\X""#, r#"'\Xg'"#, r#""\X-1""#] {
            let err = unescape(input).unwrap_err();
            assert_eq!(
                err,
                UnescapeError::BadEscape {
                    reason: "invalid \\x escape",
                    offset: 1,
                },
                "input: {input:?}"
            );
            assert_eq!(unescape_str(input).unwrap_err(), err, "input: {input:?}");
        }
    }

    #[test]
    fn bad_escape_offset_in_second_concatenated_literal() {
        let input = "\"abc\"\n  \"def\\q\"";
        let err = unescape_str(input).unwrap_err();
        assert_eq!(
            err,
            UnescapeError::BadEscape {
                reason: "unrecognised escape sequence",
                offset: input.find('\\').unwrap(),
            }
        );
    }

    // ── escape ──────────────────────────────────────────────────────────────

    #[test]
    fn escape_bytes_table() {
        #[rustfmt::skip]
        let cases: &[(&[u8], &str)] = &[
            (b"hello",        r#""hello""#),
            (b"",             r#""""#),
            (b"\n\r\t",       r#""\n\r\t""#),
            (b"\"\\",         r#""\"\\""#),
            (&[0x00],         r#""\000""#),
            (&[0x01],         r#""\001""#),
            (&[0x7F],         r#""\177""#),
            (&[0xFF],         r#""\377""#),
            (&[0x80, 0x81],   r#""\200\201""#),   // high bytes → octal
            (b"a'b",          r#""a'b""#),        // ' not escaped under "
        ];
        for &(input, want) in cases {
            let mut out = String::new();
            escape_bytes(input, &mut out).unwrap();
            assert_eq!(out, want, "input: {input:?}");
        }
    }

    #[test]
    fn escape_str_preserves_unicode() {
        let mut out = String::new();
        escape_str("café 😀", &mut out).unwrap();
        assert_eq!(out, r#""café 😀""#);
    }

    #[test]
    fn escape_str_escapes_controls() {
        let mut out = String::new();
        escape_str("\x01\x7F", &mut out).unwrap();
        assert_eq!(out, r#""\001\177""#);
    }

    #[test]
    fn escape_str_writes_long_plain_utf8_as_one_chunk() {
        struct CountingWriter {
            text: String,
            writes: usize,
        }

        impl core::fmt::Write for CountingWriter {
            fn write_str(&mut self, s: &str) -> core::fmt::Result {
                self.writes += 1;
                self.text.push_str(s);
                Ok(())
            }
        }

        let input = "A long plain UTF-8 string with café and 😀";
        let mut writer = CountingWriter {
            text: String::new(),
            writes: 0,
        };
        escape_str(input, &mut writer).unwrap();
        assert_eq!(writer.text, alloc::format!("\"{input}\""));
        // One write for each quote, one for all the string contents.
        assert_eq!(writer.writes, 3);
    }

    #[test]
    fn escape_str_long_string_with_escapes_still_roundtrips() {
        let input = format!(
            "{} with an embedded quote \" and newline\n plus a backslash\\",
            "café 😀 ".repeat(4)
        );
        let mut out = String::new();
        escape_str(&input, &mut out).unwrap();
        assert_eq!(unescape_str(&out).unwrap(), input);
        assert!(out.contains("\\n"));
        assert!(out.contains("\\\""));
        assert!(out.contains("\\\\"));
    }

    #[test]
    fn escape_bytes_vs_str_non_ascii() {
        // escape_bytes treats each byte of "é" (0xC3 0xA9) as a raw byte → octal.
        // escape_str treats it as one codepoint → passthrough.
        let mut a = String::new();
        let mut b = String::new();
        escape_bytes("é".as_bytes(), &mut a).unwrap();
        escape_str("é", &mut b).unwrap();
        assert_eq!(a, r#""\303\251""#);
        assert_eq!(b, r#""é""#);
    }

    #[test]
    fn escape_unescape_roundtrip() {
        // escape_bytes output is always valid unescape input.
        #[rustfmt::skip]
        let cases: &[&[u8]] = &[
            b"",
            b"plain",
            b"\x00\x01\x02\xFD\xFE\xFF",
            b"mix\nall\"the\\things\x7F",
            &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13],
        ];
        for &input in cases {
            let mut escaped = String::new();
            escape_bytes(input, &mut escaped).unwrap();
            let back = unescape(&escaped).unwrap();
            assert_eq!(back, input, "escaped form: {escaped}");
        }
    }
}
