//! Textproto decoder.
//!
//! Wraps a [`Tokenizer`] and adds type-directed value interpretation. A
//! generated `merge_text` implementation calls
//! [`read_field_name`](TextDecoder::read_field_name) in a loop, dispatches on
//! the returned name, and calls the appropriate `read_*` method for that
//! field's type.

use alloc::borrow::Cow;
use alloc::vec::Vec;

/// Set of field numbers already read in one message instance during
/// duplicate-rejection decode, owned by the generated `merge_text`
/// frame. Inline storage covers the common case so strict decode
/// allocates nothing unless a message reads more distinct tracked
/// fields than the inline capacity.
///
/// `#[doc(hidden)]` — codegen support, not public API.
#[doc(hidden)]
pub struct SeenFields {
    inline: [u32; 32],
    len: u32,
    overflow: Vec<u32>,
}

impl SeenFields {
    /// Create an empty set.
    pub fn new() -> Self {
        Self {
            inline: [0; 32],
            len: 0,
            overflow: Vec::new(),
        }
    }

    fn contains(&self, number: u32) -> bool {
        self.inline[..self.len as usize].contains(&number) || self.overflow.contains(&number)
    }

    fn push(&mut self, number: u32) {
        if self.len < 32 {
            self.inline[self.len as usize] = number;
            self.len += 1;
        } else {
            self.overflow.push(number);
        }
    }
}

impl Default for SeenFields {
    fn default() -> Self {
        Self::new()
    }
}

use super::error::{ParseError, ParseErrorKind};
use super::string::{unescape, unescape_str, UnescapeError};
use super::token::{
    consume_ws, lex_number, normalize_bracket_name, number_for_parse, NumKind, ScalarKind, Token,
    TokenKind, Tokenizer,
};

/// Stateful textproto reader.
///
/// Drives a [`Tokenizer`] and interprets scalar tokens as the requested Rust
/// type. Recursion depth is enforced by the tokenizer's fixed-size open-stack
/// (see [`RECURSION_LIMIT`](crate::RECURSION_LIMIT)), and repeated and map
/// elements are charged against an element-memory budget defaulting to
/// [`DEFAULT_ELEMENT_MEMORY_LIMIT`](crate::DEFAULT_ELEMENT_MEMORY_LIMIT)
/// (see [`with_element_memory_limit`](Self::with_element_memory_limit)).
pub struct TextDecoder<'a> {
    tok: Tokenizer<'a>,
    /// Byte position of the last name returned by `read_field_name`, for
    /// [`unknown_field`](Self::unknown_field) error reporting.
    last_name_pos: usize,
    /// Remaining element-memory budget, shared across the whole parse.
    ///
    /// The binary decoder's equivalent rides on `DecodeContext`, which never
    /// reaches this parser, so textproto carries its own. See
    /// [`ParseErrorKind::ElementMemoryLimitExceeded`] for the amplification
    /// it bounds.
    elem_remaining: usize,
    /// Reject a second specification of a non-repeated field or oneof
    /// within one message instance. Set by the decode entry points;
    /// merge parses without it.
    strict: bool,
    /// Nesting depth of the `Any` and extension values being read. Each is
    /// read into a message by value, which takes stack in proportion to the
    /// size of its struct.
    expansion_depth: u32,
}

impl<'a> TextDecoder<'a> {
    /// Create a decoder over `input`.
    pub fn new(input: &'a str) -> Self {
        Self {
            tok: Tokenizer::new(input),
            last_name_pos: 0,
            elem_remaining: crate::DEFAULT_ELEMENT_MEMORY_LIMIT,
            strict: false,
            expansion_depth: 0,
        }
    }

    /// Set the element-memory budget for this parse.
    ///
    /// Bounds what the parse *materializes* rather than what it reads; see
    /// [`ParseErrorKind::ElementMemoryLimitExceeded`]. Defaults to
    /// [`DEFAULT_ELEMENT_MEMORY_LIMIT`](crate::DEFAULT_ELEMENT_MEMORY_LIMIT);
    /// pass `usize::MAX` to disable.
    ///
    /// The budget is shared across the whole parse, not per field, as
    /// [`DecodeOptions::with_element_memory_limit`](crate::DecodeOptions::with_element_memory_limit)
    /// is on the binary side. The two are not charged identically: this
    /// parser also charges repeated scalars, which the binary decoder
    /// exempts because a packed 1-byte varint becoming a 4-byte `i32` is not
    /// an amplification vector. Text has no packed form, so a repeated
    /// scalar costs at least two input bytes per element and cannot reach a
    /// worse ratio than that exemption protects — but a textproto scalar
    /// list above roughly `limit / size_of::<T>()` elements is refused where
    /// the equivalent binary payload is not.
    #[must_use]
    pub fn with_element_memory_limit(mut self, bytes: usize) -> Self {
        self.elem_remaining = bytes;
        self
    }

    /// Reject duplicate specifications of non-repeated fields and oneofs.
    ///
    /// Generated `merge_text` arms call `note_field` for every singular
    /// field and oneof
    /// they read; with this set, a second specification of the same field
    /// (or another member of the same oneof) is a
    /// [`ParseErrorKind::DuplicateField`] error instead of an overwrite.
    /// The decode entry points set it (`decode_from_str` and friends);
    /// `merge_from_str` does not.
    #[must_use]
    pub fn with_duplicate_field_rejection(mut self) -> Self {
        self.strict = true;
        self
    }

    /// Record that the field identified by `number` was just read,
    /// erroring if strict mode already recorded it in this message
    /// instance.
    ///
    /// Generated code passes a per-message [`SeenFields`] set it owns —
    /// one for singular field numbers, one for oneof indices — so the
    /// check costs one branch when strict mode is off.
    ///
    /// `#[doc(hidden)]` — codegen support, not public API.
    ///
    /// # Errors
    ///
    /// [`ParseErrorKind::DuplicateField`] when strict mode is on and
    /// `number` was already recorded for this message instance.
    #[doc(hidden)]
    pub fn note_field(&mut self, seen: &mut SeenFields, number: u32) -> Result<(), ParseError> {
        if self.strict {
            if seen.contains(number) {
                let (line, col) = self.tok.line_col(self.last_name_pos);
                return Err(ParseError::new(line, col, ParseErrorKind::DuplicateField));
            }
            seen.push(number);
        }
        Ok(())
    }

    /// Charge one element of type `T` against the budget.
    ///
    /// Charged before the element is parsed, so an over-budget input costs
    /// the check rather than the work.
    ///
    /// Every repeated element is charged, including scalars — which the
    /// binary decoder deliberately exempts, on the grounds that a packed
    /// 1-byte varint becoming a 4-byte `i32` is not an amplification vector
    /// and bounding it would reject columnar payloads. Text has no packed
    /// form, so a repeated scalar costs at least two input bytes per element
    /// and cannot reach a worse ratio than that exemption protects; charging
    /// it uniformly keeps this one function the whole story rather than
    /// pushing an element-kind distinction through codegen. The practical
    /// effect is that a textproto scalar list above roughly
    /// `DEFAULT_ELEMENT_MEMORY_LIMIT / size_of::<T>()` elements is refused
    /// where the equivalent binary payload is not.
    pub(crate) fn charge_element<T>(&mut self) -> Result<(), ParseError> {
        self.charge_elements::<T>(1)
    }

    /// Charge `count` elements of type `T` against the budget.
    pub(crate) fn charge_elements<T>(&mut self, count: usize) -> Result<(), ParseError> {
        let cost = core::mem::size_of::<T>().saturating_mul(count);
        if cost > self.elem_remaining {
            return Err(self.element_memory_error());
        }
        self.elem_remaining -= cost;
        Ok(())
    }

    /// How many elements of type `T` the budget still has room for.
    pub(crate) fn elements_left<T>(&self) -> usize {
        self.elem_remaining / core::mem::size_of::<T>()
    }

    /// The error for input that needs more than the budget.
    pub(crate) fn element_memory_error(&self) -> ParseError {
        self.tok
            .err_here(ParseErrorKind::ElementMemoryLimitExceeded)
    }

    /// Construct a parse error at a token's position.
    #[inline]
    fn err_at(&self, tok: &Token<'_>, kind: ParseErrorKind) -> ParseError {
        let (line, col) = self.tok.line_col(tok.pos);
        ParseError::new(line, col, kind)
    }

    /// Like [`err_at`](Self::err_at), but shifts the position by `offset`
    /// bytes into `tok.raw` (for errors reported by the unescaper).
    #[inline]
    fn err_at_in_token(&self, tok: &Token<'_>, offset: usize, kind: ParseErrorKind) -> ParseError {
        let (line, col) = self.tok.line_col(tok.pos + offset);
        ParseError::new(line, col, kind)
    }

    /// Read the next field name, or return `None` at end-of-message / EOF.
    ///
    /// The returned slice is borrowed directly from the input. For bracketed
    /// type names (`[pkg.ext]`) it includes the brackets — generated code
    /// matches against `"[pkg.ext]"` literally.
    ///
    /// The `:` after the name is optional before a message value or a list
    /// of message values. This method returns the name either way; for a
    /// scalar value, or a scalar list element, that follows a name without
    /// one, the call that reads the value returns the error. An empty list
    /// `[]` has no element to read, so it parses with or without the colon,
    /// unless the caller reads it with
    /// [`read_repeated_scalar_into`](Self::read_repeated_scalar_into), which
    /// requires the colon.
    ///
    /// # Errors
    ///
    /// Any tokenizer error — malformed name, delimiter mismatch, etc.
    pub fn read_field_name(&mut self) -> Result<Option<&'a str>, ParseError> {
        let tok = self.tok.peek()?;
        match tok.kind {
            TokenKind::Eof | TokenKind::MessageClose => Ok(None),
            TokenKind::Name => {
                self.tok.read()?;
                self.last_name_pos = tok.pos;
                Ok(Some(tok.raw))
            }
            _ => Err(self.err_at(
                &tok,
                ParseErrorKind::UnexpectedToken {
                    expected: "field name",
                },
            )),
        }
    }

    /// Construct an unknown-field error pointing at the last name returned
    /// by [`read_field_name`](Self::read_field_name).
    ///
    /// Generated `merge_text` wildcard arms return this for any name that is
    /// neither a declared field nor a declared reserved name; reserved names
    /// are consumed with [`skip_value`](Self::skip_value) instead.
    pub fn unknown_field(&self) -> ParseError {
        let (line, col) = self.tok.line_col(self.last_name_pos);
        ParseError::new(line, col, ParseErrorKind::UnknownField)
    }

    /// Read a scalar token, checking it has the right kind.
    fn read_scalar(&mut self, want: ScalarKind) -> Result<Token<'a>, ParseError> {
        let tok = self.tok.read()?;
        if tok.kind != TokenKind::Scalar || tok.scalar_kind != want {
            return Err(self.err_at(
                &tok,
                ParseErrorKind::UnexpectedToken {
                    expected: match want {
                        ScalarKind::Number => "number",
                        ScalarKind::String => "string literal",
                        ScalarKind::Literal => "identifier",
                    },
                },
            ));
        }
        Ok(tok)
    }

    /// Parse a number token's text as an integer. Shared by all integer readers.
    ///
    /// Strips hex/oct prefixes and dispatches to the appropriate radix parser.
    /// Rejects floats and (for unsigned) negatives.
    fn parse_int<T>(
        &self,
        tok: &Token<'_>,
        signed: bool,
        from_dec: fn(&str) -> Option<T>,
        from_radix: fn(&str, u32) -> Option<T>,
    ) -> Result<T, ParseError> {
        let num = lex_number(tok.raw.as_bytes())
            .ok_or_else(|| self.err_at(tok, ParseErrorKind::InvalidNumber))?;
        if num.kind == NumKind::Float {
            return Err(self.err_at(tok, ParseErrorKind::InvalidNumber));
        }
        if !signed && num.neg {
            return Err(self.err_at(tok, ParseErrorKind::InvalidNumber));
        }
        let cow = number_for_parse(tok.raw, &num);
        let s: &str = &cow;
        let parsed = match num.kind {
            NumKind::Dec => from_dec(s),
            NumKind::Hex | NumKind::Oct => {
                // Strip `-` (if any), strip the base prefix, then parse with
                // the radix. For signed negative hex/oct, re-prepend `-` —
                // `i32::from_str_radix("-1F", 16)` works.
                let (neg, rest) = match s.strip_prefix('-') {
                    Some(r) => (true, r),
                    None => (false, s),
                };
                let (radix, digits) = if num.kind == NumKind::Hex {
                    let d = rest
                        .strip_prefix("0x")
                        .or_else(|| rest.strip_prefix("0X"))
                        .ok_or_else(|| self.err_at(tok, ParseErrorKind::InvalidNumber))?;
                    (16, d)
                } else {
                    // Oct: lex only flags Oct when there IS a leading 0 and
                    // at least one more digit.
                    (8, rest.strip_prefix('0').unwrap_or(rest))
                };
                if !neg {
                    from_radix(digits, radix)
                } else {
                    // Stitch `-` + digits for signed radix parse.
                    let mut tmp = alloc::string::String::with_capacity(1 + digits.len());
                    tmp.push('-');
                    tmp.push_str(digits);
                    from_radix(&tmp, radix)
                }
            }
            NumKind::Float => unreachable!("rejected above"),
        };
        parsed.ok_or_else(|| self.err_at(tok, ParseErrorKind::InvalidNumber))
    }

    /// Read an `i32` value.
    ///
    /// Accepts decimal, `0x` hex, `0` octal. Rejects floats and out-of-range.
    ///
    /// # Errors
    ///
    /// [`ParseErrorKind::InvalidNumber`] if not a valid in-range integer, or
    /// [`ParseErrorKind::UnexpectedToken`] if the value is not a number at all.
    pub fn read_i32(&mut self) -> Result<i32, ParseError> {
        let tok = self.read_scalar(ScalarKind::Number)?;
        self.parse_int(
            &tok,
            true,
            |s| s.parse().ok(),
            |s, r| i32::from_str_radix(s, r).ok(),
        )
    }

    /// Read an `i64` value.
    ///
    /// # Errors
    ///
    /// As [`read_i32`](Self::read_i32).
    pub fn read_i64(&mut self) -> Result<i64, ParseError> {
        let tok = self.read_scalar(ScalarKind::Number)?;
        self.parse_int(
            &tok,
            true,
            |s| s.parse().ok(),
            |s, r| i64::from_str_radix(s, r).ok(),
        )
    }

    /// Read a `u32` value. Rejects negatives.
    ///
    /// # Errors
    ///
    /// As [`read_i32`](Self::read_i32).
    pub fn read_u32(&mut self) -> Result<u32, ParseError> {
        let tok = self.read_scalar(ScalarKind::Number)?;
        self.parse_int(
            &tok,
            false,
            |s| s.parse().ok(),
            |s, r| u32::from_str_radix(s, r).ok(),
        )
    }

    /// Read a `u64` value. Rejects negatives.
    ///
    /// # Errors
    ///
    /// As [`read_i32`](Self::read_i32).
    pub fn read_u64(&mut self) -> Result<u64, ParseError> {
        let tok = self.read_scalar(ScalarKind::Number)?;
        self.parse_int(
            &tok,
            false,
            |s| s.parse().ok(),
            |s, r| u64::from_str_radix(s, r).ok(),
        )
    }

    /// Read an `f32` value.
    ///
    /// Accepts a decimal number, optionally with an `f` suffix, or one of the
    /// case-insensitive literals `nan`, `inf` and `infinity`. Either can
    /// follow a `-`, and whitespace or comments can separate the sign from
    /// what it negates.
    ///
    /// A number rounds once, to the nearest value of the type, ties to even.
    /// Overflow gives ±∞ and underflow gives ±0.
    ///
    /// # Errors
    ///
    /// [`ParseErrorKind::InvalidNumber`] if the token is a hex or octal
    /// number, or an identifier other than `nan`, `inf` or `infinity`.
    /// [`ParseErrorKind::UnexpectedToken`] if the token is a string or is not
    /// a scalar.
    pub fn read_f32(&mut self) -> Result<f32, ParseError> {
        self.read_float(f32::NAN, f32::INFINITY)
    }

    /// Read an `f64` value. See [`read_f32`](Self::read_f32).
    ///
    /// # Errors
    ///
    /// As [`read_f32`](Self::read_f32).
    pub fn read_f64(&mut self) -> Result<f64, ParseError> {
        self.read_float(f64::NAN, f64::INFINITY)
    }

    fn read_float<T>(&mut self, nan: T, infinity: T) -> Result<T, ParseError>
    where
        T: core::str::FromStr + core::ops::Neg<Output = T> + Copy,
    {
        let tok = self.tok.read()?;
        if tok.kind != TokenKind::Scalar {
            return Err(self.err_at(&tok, ParseErrorKind::UnexpectedToken { expected: "number" }));
        }
        match tok.scalar_kind {
            ScalarKind::Literal => {
                // nan, inf, infinity, -inf, -infinity (case-insensitive).
                // The tokenizer accepts whitespace/comments between `-` and
                // the literal, so reuse its trivia handling for the raw span.
                let (neg, lit) = match tok.raw.strip_prefix('-') {
                    Some(r) => {
                        // `consume_ws` only stops after an ASCII whitespace
                        // byte or a comment's `\n`, neither of which can sit
                        // inside a multi-byte sequence, so the offset is a
                        // char boundary even when a comment holds non-ASCII.
                        let trivia_len = r.len() - consume_ws(r.as_bytes()).len();
                        debug_assert!(r.is_char_boundary(trivia_len));
                        (true, &r[trivia_len..])
                    }
                    None => (false, tok.raw),
                };
                let value = if lit.eq_ignore_ascii_case("nan") {
                    nan
                } else if lit.eq_ignore_ascii_case("inf") || lit.eq_ignore_ascii_case("infinity") {
                    infinity
                } else {
                    return Err(self.err_at(&tok, ParseErrorKind::InvalidNumber));
                };
                Ok(if neg { -value } else { value })
            }
            ScalarKind::Number => {
                let num = lex_number(tok.raw.as_bytes())
                    .ok_or_else(|| self.err_at(&tok, ParseErrorKind::InvalidNumber))?;
                match num.kind {
                    NumKind::Dec | NumKind::Float => {
                        // Rust's float parse saturates to ±∞ on overflow and
                        // to ±0.0 on underflow (since 1.55), both of which are
                        // the behaviours the textproto spec requires. The sign
                        // is preserved: `"-0"` and `"-1e-400"` parse to -0.0.
                        //
                        // The parse goes straight to `T` so that it rounds
                        // once. Reading an `f32` as an `f64` and narrowing
                        // rounds twice, and for a decimal just off the
                        // midpoint of two `f32` values the result is one ulp
                        // from the nearest `f32`.
                        number_for_parse(tok.raw, &num)
                            .parse::<T>()
                            .map_err(|_| self.err_at(&tok, ParseErrorKind::InvalidNumber))
                    }
                    NumKind::Hex | NumKind::Oct => {
                        // The textproto spec's FLOAT production is base-10
                        // only; `0x1` and `01` are not float literals. The
                        // conformance suite explicitly tests rejection.
                        Err(self.err_at(&tok, ParseErrorKind::InvalidNumber))
                    }
                }
            }
            ScalarKind::String => {
                Err(self.err_at(&tok, ParseErrorKind::UnexpectedToken { expected: "number" }))
            }
        }
    }

    /// Read a `bool` value.
    ///
    /// Accepts `true`, `True`, `t`, `false`, `False`, `f`, and `0`/`1`
    /// (in any integer base). These are the exact literals the C++ text
    /// parser accepts.
    ///
    /// # Errors
    ///
    /// [`ParseErrorKind::UnexpectedToken`] if the token is not a recognised
    /// boolean form.
    pub fn read_bool(&mut self) -> Result<bool, ParseError> {
        let tok = self.tok.read()?;
        if tok.kind != TokenKind::Scalar {
            return Err(self.err_at(
                &tok,
                ParseErrorKind::UnexpectedToken {
                    expected: "boolean",
                },
            ));
        }
        match tok.scalar_kind {
            ScalarKind::Literal => match tok.raw {
                "true" | "True" | "t" => Ok(true),
                "false" | "False" | "f" => Ok(false),
                _ => Err(self.err_at(
                    &tok,
                    ParseErrorKind::UnexpectedToken {
                        expected: "boolean",
                    },
                )),
            },
            ScalarKind::Number => {
                // 0/1 in any base (00, 0x1, 01 all accepted by C++).
                let n: u64 = self.parse_int(
                    &tok,
                    false,
                    |s| s.parse().ok(),
                    |s, r| u64::from_str_radix(s, r).ok(),
                )?;
                match n {
                    0 => Ok(false),
                    1 => Ok(true),
                    _ => Err(self.err_at(
                        &tok,
                        ParseErrorKind::UnexpectedToken {
                            expected: "boolean",
                        },
                    )),
                }
            }
            ScalarKind::String => Err(self.err_at(
                &tok,
                ParseErrorKind::UnexpectedToken {
                    expected: "boolean",
                },
            )),
        }
    }

    /// Read a `string` value. Unescapes and UTF-8-validates.
    ///
    /// Borrows the input when the token is a single literal with no escapes.
    ///
    /// # Errors
    ///
    /// [`ParseErrorKind::InvalidString`] for malformed escapes,
    /// [`ParseErrorKind::InvalidUtf8`] if the unescaped bytes are not valid
    /// UTF-8.
    pub fn read_string(&mut self) -> Result<Cow<'a, str>, ParseError> {
        let tok = self.read_scalar(ScalarKind::String)?;
        unescape_str(tok.raw).map_err(|e| match e {
            UnescapeError::InvalidUtf8 => self.err_at(&tok, ParseErrorKind::InvalidUtf8),
            UnescapeError::BadEscape { reason, offset } => {
                self.err_at_in_token(&tok, offset, ParseErrorKind::InvalidString(reason))
            }
        })
    }

    /// Read a `bytes` value. Unescapes but does not UTF-8-validate.
    ///
    /// # Errors
    ///
    /// [`ParseErrorKind::InvalidString`] for malformed escapes.
    pub fn read_bytes(&mut self) -> Result<Vec<u8>, ParseError> {
        let tok = self.read_scalar(ScalarKind::String)?;
        unescape(tok.raw).map_err(|e| {
            // unescape (byte-level) never returns InvalidUtf8.
            let UnescapeError::BadEscape { reason, offset } = e else {
                unreachable!("unescape is byte-level")
            };
            self.err_at_in_token(&tok, offset, ParseErrorKind::InvalidString(reason))
        })
    }

    /// Read an enum token into `(i32_value, had_known_name, token)`.
    ///
    /// Shared by the open and closed enum read methods. For a named variant,
    /// looks up via [`Enumeration::from_proto_name`](crate::Enumeration::from_proto_name)
    /// and `had_known_name` is true. For a numeric form, parses the i32 and
    /// `had_known_name` is false. The caller decides whether unknown numbers
    /// are acceptable.
    fn read_enum_inner<E: crate::Enumeration>(
        &mut self,
    ) -> Result<(i32, bool, Token<'a>), ParseError> {
        let tok = self.tok.read()?;
        if tok.kind != TokenKind::Scalar {
            return Err(self.err_at(
                &tok,
                ParseErrorKind::UnexpectedToken {
                    expected: "enum value",
                },
            ));
        }
        match tok.scalar_kind {
            ScalarKind::Literal if !tok.raw.starts_with('-') => E::from_proto_name(tok.raw)
                .map(|e| (e.to_i32(), true, tok))
                .ok_or_else(|| self.err_at(&tok, ParseErrorKind::UnknownEnumValue)),
            ScalarKind::Number => {
                let n = self.parse_int(
                    &tok,
                    true,
                    |s| s.parse().ok(),
                    |s, r| i32::from_str_radix(s, r).ok(),
                )?;
                Ok((n, false, tok))
            }
            _ => Err(self.err_at(
                &tok,
                ParseErrorKind::UnexpectedToken {
                    expected: "enum value",
                },
            )),
        }
    }

    /// Read an enum value by variant name or by number (open-enum semantics).
    ///
    /// Returns the `i32` wire value. Any in-range integer is accepted — the
    /// proto3 open-enum model preserves unknown numeric values.
    ///
    /// # Errors
    ///
    /// [`ParseErrorKind::UnknownEnumValue`] if the name is not a known
    /// variant; [`ParseErrorKind::InvalidNumber`] if a numeric form is out
    /// of i32 range.
    pub fn read_enum_by_name<E: crate::Enumeration>(&mut self) -> Result<i32, ParseError> {
        self.read_enum_inner::<E>().map(|(n, _, _)| n)
    }

    /// Read a closed-enum value by variant name or by number.
    ///
    /// Returns the enum variant directly. Unknown numeric values are
    /// **rejected** — the proto2 closed-enum model does not accept values
    /// outside the defined set in text format. (Binary decode routes them to
    /// unknown fields; text format has no analogous mechanism, so it errors.)
    ///
    /// # Errors
    ///
    /// [`ParseErrorKind::UnknownEnumValue`] if the name is not a known
    /// variant, **or** if a numeric form does not map to a defined variant.
    pub fn read_closed_enum_by_name<E: crate::Enumeration>(&mut self) -> Result<E, ParseError> {
        let (n, by_name, tok) = self.read_enum_inner::<E>()?;
        if by_name {
            // from_proto_name already succeeded; from_i32 on its to_i32()
            // is infallible. Avoid a second name lookup.
            return Ok(E::from_i32(n).expect("from_proto_name returned a valid variant"));
        }
        E::from_i32(n).ok_or_else(|| self.err_at(&tok, ParseErrorKind::UnknownEnumValue))
    }

    /// Enter a `{` or `<`, merge into `msg`, then consume the matching close.
    ///
    /// # Errors
    ///
    /// Any tokenizer or `merge_text` error, including
    /// [`ParseErrorKind::RecursionLimitExceeded`] if nesting exceeds
    /// [`RECURSION_LIMIT`](crate::RECURSION_LIMIT).
    pub fn merge_message<M: super::TextFormat>(&mut self, msg: &mut M) -> Result<(), ParseError> {
        self.merge_map_entry(|dec| msg.merge_text(dec))
    }

    /// Consume `{` or `<`, run `f` over the body, then consume the close.
    ///
    /// Closure-taking counterpart to [`merge_message`](Self::merge_message) —
    /// same rationale as [`TextEncoder::write_map_entry`]. Generated
    /// `map<K, V>` decode captures `&mut Option<K>` / `&mut Option<V>` and
    /// dispatches on `"key"` / `"value"` inside the closure without naming a
    /// concrete entry type.
    ///
    /// `#[doc(hidden)]` — codegen support, not public API.
    ///
    /// # Errors
    ///
    /// Any tokenizer or `f` error.
    #[doc(hidden)]
    pub fn merge_map_entry(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<(), ParseError>,
    ) -> Result<(), ParseError> {
        let open = self.tok.read()?;
        if open.kind != TokenKind::MessageOpen {
            return Err(self.err_at(
                &open,
                ParseErrorKind::UnexpectedToken {
                    expected: "'{' or '<'",
                },
            ));
        }
        f(self)?;
        let close = self.tok.read()?;
        if close.kind != TokenKind::MessageClose {
            return Err(self.err_at(
                &close,
                ParseErrorKind::UnexpectedToken {
                    expected: "'}' or '>'",
                },
            ));
        }
        Ok(())
    }

    /// Read one or more values of a repeated field into `out`.
    ///
    /// Handles both forms of a repeated value: the list `f: [1, 2, 3]`
    /// (consumes `[` and `]`) and the single value `f: 1` (reads exactly one
    /// element). Generated code calls this once per `f` occurrence; the
    /// `f: 1 f: 2` form is handled by the outer `read_field_name` loop seeing
    /// `f` twice.
    ///
    /// An empty list `[]` is accepted with or without a `:` after the field
    /// name, which is the rule for a list of messages. For a field whose
    /// elements are scalars, use
    /// [`read_repeated_scalar_into`](Self::read_repeated_scalar_into), which
    /// requires the colon.
    ///
    /// # Errors
    ///
    /// Any error from `read_one` or the tokenizer.
    pub fn read_repeated_into<T>(
        &mut self,
        out: &mut Vec<T>,
        read_one: impl FnMut(&mut Self) -> Result<T, ParseError>,
    ) -> Result<(), ParseError> {
        self.read_repeated_inner(out, read_one, false)
    }

    /// Read one or more values of a repeated scalar field into `out`,
    /// requiring the `:` after the field name even before an empty list.
    ///
    /// Reads the same two forms as
    /// [`read_repeated_into`](Self::read_repeated_into). Use it when the
    /// field's elements are numbers, bools, enums, strings or bytes, as
    /// generated code does. The tokenizer cannot infer the field type from
    /// `[]`, so this method applies the check for the empty list. For a
    /// list with elements, or a single value, the tokenizer finds the
    /// missing colon when this method reads the element.
    ///
    /// # Errors
    ///
    /// - [`ParseErrorKind::UnexpectedToken`] with `expected` set to
    ///   `"':' before scalar value"` when the field name has no `:` after
    ///   it. The error is positioned at the `[` of an empty list, and at the
    ///   element for a list with elements or a single value.
    /// - Any other error from `read_one` or the tokenizer.
    pub fn read_repeated_scalar_into<T>(
        &mut self,
        out: &mut Vec<T>,
        read_one: impl FnMut(&mut Self) -> Result<T, ParseError>,
    ) -> Result<(), ParseError> {
        self.read_repeated_inner(out, read_one, true)
    }

    fn read_repeated_inner<T>(
        &mut self,
        out: &mut Vec<T>,
        mut read_one: impl FnMut(&mut Self) -> Result<T, ParseError>,
        empty_list_requires_separator: bool,
    ) -> Result<(), ParseError> {
        if self.tok.peek()?.kind == TokenKind::ListOpen {
            let open = self.tok.read()?;
            if self.tok.peek()?.kind == TokenKind::ListClose {
                if empty_list_requires_separator && self.tok.in_list_without_separator() {
                    return Err(self.err_at(
                        &open,
                        ParseErrorKind::UnexpectedToken {
                            expected: super::token::COLON_BEFORE_SCALAR,
                        },
                    ));
                }
                self.tok.read()?; // empty: `[]`
                return Ok(());
            }
            loop {
                self.charge_element::<T>()?;
                out.push(read_one(self)?);
                // The tokenizer consumes the comma between elements. When
                // there are no more elements, `ListClose` is next.
                if self.tok.peek()?.kind == TokenKind::ListClose {
                    self.tok.read()?;
                    return Ok(());
                }
            }
        }
        // Single-value form.
        self.charge_element::<T>()?;
        out.push(read_one(self)?);
        Ok(())
    }

    /// Parse an `Any`-expansion body: the `[type_url] { fields }` form.
    ///
    /// `name` is the bracketed name as returned by
    /// [`read_field_name`](Self::read_field_name), e.g.
    /// `"[type.googleapis.com/pkg.Foo]"`. The brackets, and any whitespace or
    /// `#` comments between them, are stripped here and the result is looked
    /// up in the global text-format `Any` map (installed via
    /// [`set_type_registry`]); the registered `text_merge` then consumes the
    /// `{ ... }` body and re-encodes to wire bytes suitable for `Any.value`.
    ///
    /// Returns `(type_url, value_bytes)`, where `type_url` is the URL between
    /// the brackets with whitespace and comments removed. It is the value for
    /// `Any.type_url`, and is borrowed from `name` unless whitespace or
    /// comments were removed. Its prefix can differ from the registered
    /// URL's, because the map matches an unregistered URL by the message full
    /// name after its last `/`.
    ///
    /// # Errors
    ///
    /// [`ParseErrorKind::UnknownField`] if neither the URL nor its message
    /// full name is registered — this matches `AnyFieldWithInvalidType` in
    /// the conformance suite, which expects parse failure on an unknown URL.
    ///
    /// [`set_type_registry`]: crate::type_registry::set_type_registry
    pub fn read_any_expansion(
        &mut self,
        name: &'a str,
    ) -> Result<(Cow<'a, str>, Vec<u8>), ParseError> {
        // read_field_name only returns bracketed names for NameKind::TypeName;
        // a missing bracket here means the caller dispatched wrong.
        let url = normalize_bracket_name(name).ok_or_else(|| self.unknown_field())?;
        let entry =
            crate::type_registry::global_text_any(&url).ok_or_else(|| self.unknown_field())?;
        let bytes = self.read_expansion(entry.text_merge)?;
        Ok((url, bytes))
    }

    /// Run `read`, which reads the value of an `Any` or an extension.
    fn read_expansion<T>(
        &mut self,
        read: impl FnOnce(&mut Self) -> Result<T, ParseError>,
    ) -> Result<T, ParseError> {
        if self.expansion_depth >= crate::type_registry::MAX_OWN_EXPANSION_DEPTH {
            return Err(self.tok.err_here(ParseErrorKind::RecursionLimitExceeded));
        }
        self.expansion_depth += 1;
        let result = read(self);
        self.expansion_depth -= 1;
        result
    }

    /// Parse an extension bracket body: the `[pkg.ext] { ... }` form.
    ///
    /// `name` is the bracketed name as returned by
    /// [`read_field_name`](Self::read_field_name). The brackets, and any
    /// whitespace or `#` comments between them, are stripped and the result
    /// is looked up by `full_name` in the global text-format
    /// extension map (installed via [`set_type_registry`]); the registered
    /// `text_merge` consumes the value and produces unknown-field records at
    /// the extension's field number.
    ///
    /// Repeated message and group entries accept a message list or a single
    /// message value and produce one record per element.
    ///
    /// # Errors
    ///
    /// [`ParseErrorKind::UnknownField`] if the name is not registered or the
    /// registered entry extends a different message. Strict by default —
    /// protobuf-go's `prototext` behaviour, and what the
    /// `GroupFieldExtensionGroupName` conformance test expects.
    ///
    /// [`set_type_registry`]: crate::type_registry::set_type_registry
    pub fn read_extension(
        &mut self,
        name: &str,
        extendee: &str,
    ) -> Result<Vec<crate::UnknownField>, ParseError> {
        let full = normalize_bracket_name(name).ok_or_else(|| self.unknown_field())?;
        let Some(entry) = crate::type_registry::global_text_ext_by_name(full.as_ref()) else {
            return Err(self.unknown_field());
        };
        if entry.extendee != extendee {
            return Err(self.unknown_field());
        }
        self.read_expansion(|dec| (entry.text_merge)(dec, entry.number))
    }

    /// Consume a field's value without interpreting it.
    ///
    /// Generated `merge_text` impls call this for declared reserved field
    /// names; hand-written impls can call it for any name they want to accept
    /// and discard rather than fail on. Handles scalars, messages (`{}` and
    /// `<>`), and lists (recursively).
    ///
    /// # Errors
    ///
    /// Any tokenizer error in the skipped span.
    pub fn skip_value(&mut self) -> Result<(), ParseError> {
        let tok = self.tok.peek()?;
        match tok.kind {
            TokenKind::Scalar => {
                self.tok.read()?;
                Ok(())
            }
            TokenKind::MessageOpen => {
                self.tok.read()?;
                // read_field_name returns None at MessageClose — loop until then.
                while self.read_field_name()?.is_some() {
                    self.skip_value()?;
                }
                // Consume the MessageClose.
                let close = self.tok.read()?;
                debug_assert_eq!(close.kind, TokenKind::MessageClose);
                Ok(())
            }
            TokenKind::ListOpen => {
                self.tok.read()?;
                loop {
                    if self.tok.peek()?.kind == TokenKind::ListClose {
                        self.tok.read()?;
                        return Ok(());
                    }
                    self.skip_value()?;
                }
            }
            _ => Err(self.err_at(&tok, ParseErrorKind::UnexpectedToken { expected: "value" })),
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::super::encoder::TextEncoder;
    use super::super::{decode_from_str, encode_to_string, encode_to_string_pretty, TextFormat};
    use super::*;
    use alloc::boxed::Box;
    use alloc::string::String;
    use alloc::vec;

    // ── test enum ───────────────────────────────────────────────────────────

    #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
    enum Color {
        Red,
        Green,
        Blue,
    }

    impl crate::Enumeration for Color {
        fn from_i32(v: i32) -> Option<Self> {
            match v {
                0 => Some(Color::Red),
                1 => Some(Color::Green),
                2 => Some(Color::Blue),
                _ => None,
            }
        }
        fn to_i32(&self) -> i32 {
            match self {
                Color::Red => 0,
                Color::Green => 1,
                Color::Blue => 2,
            }
        }
        fn proto_name(&self) -> &'static str {
            match self {
                Color::Red => "RED",
                Color::Green => "GREEN",
                Color::Blue => "BLUE",
            }
        }
        fn from_proto_name(name: &str) -> Option<Self> {
            match name {
                "RED" => Some(Color::Red),
                "GREEN" => Some(Color::Green),
                "BLUE" => Some(Color::Blue),
                _ => None,
            }
        }
    }

    // ── test message ────────────────────────────────────────────────────────
    //
    // Hand-implemented to avoid depending on codegen in the runtime crate's
    // own tests. Mirrors the pattern in `extension.rs` tests.

    #[derive(Default, Clone, PartialEq, Debug)]
    struct TestMsg {
        i: i32,
        s: String,
        items: Vec<i64>,
        child: Option<Box<TestMsg>>,
    }

    impl crate::DefaultInstance for TestMsg {
        fn default_instance() -> &'static Self {
            static INST: crate::__private::OnceBox<TestMsg> = crate::__private::OnceBox::new();
            INST.get_or_init(|| Box::new(TestMsg::default()))
        }
    }

    impl crate::Message for TestMsg {
        fn compute_size(&self, _cache: &mut crate::SizeCache) -> u32 {
            0
        }
        fn write_to(&self, _cache: &mut crate::SizeCache, _buf: &mut impl crate::EncodeSink) {}
        fn merge_field(
            &mut self,
            tag: crate::encoding::Tag,
            buf: &mut impl bytes::Buf,
            _ctx: crate::DecodeContext<'_>,
        ) -> Result<(), crate::DecodeError> {
            crate::encoding::skip_field(tag, buf)
        }
        fn clear(&mut self) {
            *self = Self::default();
        }
    }

    impl TextFormat for TestMsg {
        fn encode_text(&self, enc: &mut TextEncoder<'_>) -> core::fmt::Result {
            if self.i != 0 {
                enc.write_field_name("i")?;
                enc.write_i32(self.i)?;
            }
            if !self.s.is_empty() {
                enc.write_field_name("s")?;
                enc.write_string(&self.s)?;
            }
            for &item in &self.items {
                enc.write_field_name("items")?;
                enc.write_i64(item)?;
            }
            if let Some(child) = &self.child {
                enc.write_field_name("child")?;
                enc.write_message(child.as_ref())?;
            }
            Ok(())
        }

        fn merge_text(&mut self, dec: &mut TextDecoder<'_>) -> Result<(), ParseError> {
            while let Some(name) = dec.read_field_name()? {
                match name {
                    "i" => self.i = dec.read_i32()?,
                    "s" => self.s = dec.read_string()?.into_owned(),
                    "items" => dec.read_repeated_scalar_into(&mut self.items, |d| d.read_i64())?,
                    "child" => {
                        let child = self.child.get_or_insert_with(Default::default);
                        dec.merge_message(child.as_mut())?;
                    }
                    _ => dec.skip_value()?,
                }
            }
            Ok(())
        }
    }

    // ── scalar read tables ──────────────────────────────────────────────────

    #[test]
    fn read_i32_table() {
        #[rustfmt::skip]
        let cases: &[(&str, Option<i32>)] = &[
            ("42",          Some(42)),
            ("-7",          Some(-7)),
            ("0",           Some(0)),
            ("0x1F",        Some(31)),
            ("0X1f",        Some(31)),
            ("-0x10",       Some(-16)),
            ("0777",        Some(511)),
            ("-010",        Some(-8)),
            ("2147483647",  Some(i32::MAX)),
            ("-2147483648", Some(i32::MIN)),
            // errors:
            ("2147483648",  None),  // overflow
            ("1.5",         None),  // float
            ("1f",          None),  // float suffix
        ];
        for &(input, want) in cases {
            // Wrap in a field so the tokenizer is in value-expecting state.
            let full = alloc::format!("f: {input}");
            let mut d = TextDecoder::new(&full);
            d.read_field_name().unwrap();
            assert_eq!(d.read_i32().ok(), want, "input: {input}");
        }
    }

    #[test]
    fn read_u32_rejects_negative() {
        let mut d = TextDecoder::new("f: -1");
        d.read_field_name().unwrap();
        assert_eq!(d.read_u32().ok(), None);
    }

    #[test]
    fn read_u64_table() {
        #[rustfmt::skip]
        let cases: &[(&str, Option<u64>)] = &[
            ("f: 0",                       Some(0)),
            ("f: 18446744073709551615",    Some(u64::MAX)),
            ("f: 0xFFFFFFFFFFFFFFFF",      Some(u64::MAX)),
            ("f: 18446744073709551616",    None),  // overflow
            ("f: -1",                      None),  // negative
        ];
        for &(input, want) in cases {
            let mut d = TextDecoder::new(input);
            d.read_field_name().unwrap();
            assert_eq!(d.read_u64().ok(), want, "input: {input}");
        }
    }

    #[test]
    fn read_f64_table() {
        // Floats can't use Option<f64> + == (NaN), so check classes.
        #[rustfmt::skip]
        let cases: &[(&str, &str)] = &[
            ("f: 1.5",        "1.5"),
            ("f: -2.5",       "-2.5"),
            ("f: .5",         "0.5"),
            ("f: 1e3",        "1000"),
            ("f: 1.5f",       "1.5"),     // f suffix stripped
            ("f: 42",         "42"),      // int → float
            ("f: 0",          "0"),       // plain zero (Dec, not Oct)
            ("f: 0.0",        "0"),
            ("f: 0e0",        "0"),
            ("f: inf",        "inf"),
            ("f: -inf",       "-inf"),
            ("f: - inf",      "-inf"),    // whitespace after sign
            ("f: -\tinf",     "-inf"),
            ("f: - # c\ninf", "-inf"),  // comment after sign
            ("f: -#c\n nan", "nan"),
            ("f: infinity",   "inf"),
            ("f: Infinity",   "inf"),
            ("f: -INFINITY",  "-inf"),
            ("f: nan",        "nan"),
            ("f: NaN",        "nan"),
        ];
        for &(input, want) in cases {
            let mut d = TextDecoder::new(input);
            d.read_field_name().unwrap();
            let v = d
                .read_f64()
                .unwrap_or_else(|e| panic!("input {input}: {e}"));
            let got = if v.is_nan() {
                String::from("nan")
            } else if v.is_infinite() {
                String::from(if v > 0.0 { "inf" } else { "-inf" })
            } else {
                alloc::format!("{v}")
            };
            assert_eq!(got, want, "input: {input}");
        }
    }

    #[test]
    fn read_f64_negative_zero() {
        // -0.0 must be preserved through the parse path. `f64::from_str`
        // handles this correctly for `"-0"`, `"-0.0"`, and underflow like
        // `"-1e-400"` — the sign bit survives. This test guards against
        // any future integer-parse-then-cast shortcut that would lose it.
        //
        // `-0.0 == 0.0` is true in IEEE float comparison, so assertions
        // must check the bit pattern (or sign) explicitly.
        #[rustfmt::skip]
        let cases: &[&str] = &[
            "-0",        // NumKind::Dec
            "-0.0",      // NumKind::Float
            "-0f",       // NumKind::Float, f suffix
            "-0F",       // NumKind::Float, F suffix
            "-0.0f",
            "-0e0",      // NumKind::Float, exponent form
            "-1e-400",   // underflow → -0.0
            "- 0",       // whitespace between sign and digits
        ];
        for &input in cases {
            let full = alloc::format!("f: {input}");
            let mut d = TextDecoder::new(&full);
            d.read_field_name().unwrap();
            let v = d.read_f64().unwrap_or_else(|e| panic!("{input}: {e}"));
            assert!(
                v == 0.0 && v.is_sign_negative(),
                "{input}: want -0.0, got {v:?} (bits {:#018x})",
                v.to_bits()
            );
        }
    }

    #[test]
    fn read_f32_negative_zero() {
        let mut d = TextDecoder::new("f: -0");
        d.read_field_name().unwrap();
        let v = d.read_f32().unwrap();
        assert!(v == 0.0 && v.is_sign_negative());
        assert_eq!(v.to_bits(), (-0.0f32).to_bits());
    }

    #[test]
    fn read_f32_rounds_once() {
        // Each input rounds to a different `f32` when it is read as an `f64`
        // and narrowed: the `f64` lands on the midpoint of two `f32` values,
        // and the tie then goes the other way.
        let cases = [
            // Just past the midpoint of 1.0 and its neighbour.
            ("1.0000000596046447753906250000000000000001", 0x3f80_0001u32),
            (
                "-1.0000000596046447753906250000000000000001",
                0xbf80_0001u32,
            ),
            // The shortest decimal that identifies this `f32`.
            ("7.038531e-26", 0x15ae_43fd),
            // One below 2^128 - 2^103, the midpoint of `f32::MAX` and 2^128:
            // narrowed, it overflows to infinity.
            ("340282356779733661637539395458142568447", 0x7f7f_ffff),
            // Just above 2^-150, the midpoint of zero and the smallest
            // subnormal: narrowed, it underflows to zero.
            (
                "7.006492321624085354618647916449580656401309709382578858785341419448955413429303\
                 00743319094181060791015625000000001e-46",
                0x0000_0001,
            ),
        ];
        for (input, expected) in cases {
            let narrowed = input.parse::<f64>().unwrap() as f32;
            assert_ne!(narrowed.to_bits(), expected, "input: {input}");

            let full = alloc::format!("f: {input}");
            let mut d = TextDecoder::new(&full);
            d.read_field_name().unwrap();
            let got = d.read_f32().unwrap();
            assert_eq!(got.to_bits(), expected, "input: {input}");
        }
    }

    #[test]
    fn read_f32_ties_overflow_underflow_and_suffix() {
        let cases = [
            // The exact midpoint of 1.0 and its neighbour ties to even.
            ("1.000000059604644775390625", 1.0f32),
            ("1e39", f32::INFINITY),
            ("-1e39", f32::NEG_INFINITY),
            ("1e-46", 0.0),
            ("-1e-46", -0.0),
            ("1.5f", 1.5),
            ("3.4028235e38", f32::MAX),
        ];
        for (input, expected) in cases {
            let full = alloc::format!("f: {input}");
            let mut d = TextDecoder::new(&full);
            d.read_field_name().unwrap();
            let got = d.read_f32().unwrap();
            assert_eq!(got.to_bits(), expected.to_bits(), "input: {input}");
        }
    }

    #[test]
    fn read_f64_rejects_hex_and_octal() {
        // The textproto FLOAT grammar is base-10 only. Conformance tests
        // `FloatFieldNoHex`, `FloatFieldNoOctal` (and their negative forms)
        // require rejection.
        #[rustfmt::skip]
        let cases: &[&str] = &[
            "0x1",   "-0x1",   "0xFF",
            "01",    "-01",    "0777",
        ];
        for &input in cases {
            let full = alloc::format!("f: {input}");
            let mut d = TextDecoder::new(&full);
            d.read_field_name().unwrap();
            let err = d
                .read_f64()
                .expect_err(&alloc::format!("{input}: should reject hex/oct for float"));
            assert_eq!(err.kind, ParseErrorKind::InvalidNumber, "input: {input}");
        }
        // Sanity: these zero forms start with `0` but are valid floats
        // (Dec or Float, never Oct — lex_number only flags Oct when a
        // second octal digit follows).
        for &input in &["0", "0.0", "0e0", "0.", "0f"] {
            let full = alloc::format!("f: {input}");
            let mut d = TextDecoder::new(&full);
            d.read_field_name().unwrap();
            assert!(d.read_f64().is_ok(), "{input}: should be accepted");
        }
    }

    #[test]
    fn read_f64_rejects_non_float_literal() {
        let mut d = TextDecoder::new("f: hello");
        d.read_field_name().unwrap();
        assert!(d.read_f64().is_err());
    }

    #[test]
    fn read_bool_table() {
        #[rustfmt::skip]
        let cases: &[(&str, Option<bool>)] = &[
            ("f: true",   Some(true)),
            ("f: True",   Some(true)),
            ("f: t",      Some(true)),
            ("f: false",  Some(false)),
            ("f: False",  Some(false)),
            ("f: f",      Some(false)),
            ("f: 1",      Some(true)),
            ("f: 0",      Some(false)),
            ("f: 0x1",    Some(true)),
            ("f: 01",     Some(true)),   // octal 1
            // errors:
            ("f: 2",      None),
            ("f: yes",    None),
            ("f: TRUE",   None),  // not in C++'s accepted set
        ];
        for &(input, want) in cases {
            let mut d = TextDecoder::new(input);
            d.read_field_name().unwrap();
            assert_eq!(d.read_bool().ok(), want, "input: {input}");
        }
    }

    #[test]
    fn read_string_table() {
        #[rustfmt::skip]
        let cases: &[(&str, Option<&str>)] = &[
            (r#"f: "hello""#,         Some("hello")),
            (r#"f: 'world'"#,         Some("world")),
            (r#"f: "say \"hi\"""#,    Some("say \"hi\"")),
            (r#"f: "foo" "bar""#,     Some("foobar")),
            ("f: \"foo\" # c\n \"bar\"", Some("foobar")),
            (r#"f: """#,              Some("")),
            (r#"f: 42"#,              None),  // not a string
            (r#"f: "\xFF""#,          None),  // invalid UTF-8
        ];
        for &(input, want) in cases {
            let mut d = TextDecoder::new(input);
            d.read_field_name().unwrap();
            let got = d.read_string().ok();
            assert_eq!(got.as_deref(), want, "input: {input}");
        }
    }

    #[test]
    fn read_bytes_accepts_non_utf8() {
        let mut d = TextDecoder::new(r#"f: "\xFF\x00\x01""#);
        d.read_field_name().unwrap();
        assert_eq!(d.read_bytes().unwrap(), vec![0xFF, 0x00, 0x01]);
    }

    #[test]
    fn read_enum_table() {
        #[rustfmt::skip]
        let cases: &[(&str, Option<i32>)] = &[
            ("f: RED",    Some(0)),
            ("f: GREEN",  Some(1)),
            ("f: BLUE",   Some(2)),
            ("f: 0",      Some(0)),     // numeric form
            ("f: 99",     Some(99)),    // unknown number still OK (open enum)
            ("f: PURPLE", None),        // unknown name → error
            ("f: -RED",   None),        // negative-prefixed name not an enum
        ];
        for &(input, want) in cases {
            let mut d = TextDecoder::new(input);
            d.read_field_name().unwrap();
            assert_eq!(d.read_enum_by_name::<Color>().ok(), want, "input: {input}");
        }
    }

    #[test]
    fn read_enum_unknown_name_error_kind() {
        let mut d = TextDecoder::new("f: PURPLE");
        d.read_field_name().unwrap();
        let err = d.read_enum_by_name::<Color>().unwrap_err();
        assert_eq!(err.kind, ParseErrorKind::UnknownEnumValue);
    }

    #[test]
    fn read_closed_enum_table() {
        // Closed enums (proto2 semantics) reject unknown NUMERIC values in
        // text format. Open enums accept them; see `read_enum_table` above
        // where `99` → `Some(99)`.
        #[rustfmt::skip]
        let cases: &[(&str, Option<Color>)] = &[
            ("f: RED",    Some(Color::Red)),
            ("f: GREEN",  Some(Color::Green)),
            ("f: 0",      Some(Color::Red)),     // numeric → known variant
            ("f: 2",      Some(Color::Blue)),
            ("f: 99",     None),                 // unknown number → error
            ("f: -1",     None),                 // negative → error
            ("f: PURPLE", None),                 // unknown name → error (same as open)
        ];
        for &(input, want) in cases {
            let mut d = TextDecoder::new(input);
            d.read_field_name().unwrap();
            let got = d.read_closed_enum_by_name::<Color>().ok();
            assert_eq!(got, want, "input: {input}");
        }
    }

    #[test]
    fn read_closed_enum_unknown_number_error_kind() {
        let mut d = TextDecoder::new("f: 99");
        d.read_field_name().unwrap();
        let err = d.read_closed_enum_by_name::<Color>().unwrap_err();
        assert_eq!(err.kind, ParseErrorKind::UnknownEnumValue);
    }

    // ── repeated ────────────────────────────────────────────────────────────

    #[test]
    fn repeated_both_forms() {
        // `items: 1 items: 2 items: [3, 4] items: 5` → [1,2,3,4,5]
        let mut m = TestMsg::default();
        let mut d = TextDecoder::new("items: 1 items: 2 items: [3, 4] items: 5");
        m.merge_text(&mut d).unwrap();
        assert_eq!(m.items, vec![1, 2, 3, 4, 5]);
    }

    #[test]
    fn repeated_empty_list() {
        let mut m = TestMsg::default();
        let mut d = TextDecoder::new("items: []");
        m.merge_text(&mut d).unwrap();
        assert_eq!(m.items, Vec::<i64>::new());
    }

    #[test]
    fn repeated_empty_scalar_list_requires_colon() {
        for input in ["items []", "i: 1 items []", "child { items [] }"] {
            let mut m = TestMsg::default();
            let err = m.merge_text(&mut TextDecoder::new(input)).unwrap_err();
            assert_eq!(
                err.kind,
                ParseErrorKind::UnexpectedToken {
                    expected: "':' before scalar value",
                },
                "input: {input:?}"
            );
            assert_eq!(err.col as usize, input.find('[').unwrap() + 1);
        }

        // With an element present the same error is positioned at the
        // element.
        for input in ["items [1]", "items 1"] {
            let mut m = TestMsg::default();
            let err = m.merge_text(&mut TextDecoder::new(input)).unwrap_err();
            assert_eq!(
                err.kind,
                ParseErrorKind::UnexpectedToken {
                    expected: "':' before scalar value",
                },
                "input: {input:?}"
            );
            assert_eq!(err.col as usize, input.find('1').unwrap() + 1);
        }

        // The colon that counts is the list field's own. One on the
        // enclosing field does not stand in for it, and its absence on the
        // enclosing field does not matter.
        let mut m = TestMsg::default();
        let err = m
            .merge_text(&mut TextDecoder::new("child: { items [] }"))
            .unwrap_err();
        assert_eq!(
            err.kind,
            ParseErrorKind::UnexpectedToken {
                expected: "':' before scalar value",
            }
        );
        for input in ["child { items: [] }", "child: { items: [] } items: []"] {
            let mut m = TestMsg::default();
            m.merge_text(&mut TextDecoder::new(input)).unwrap();
            assert_eq!(m.items, Vec::<i64>::new(), "input: {input:?}");
        }

        // An empty scalar list with its colon, inside a message list that
        // was opened without one.
        let mut d = TextDecoder::new("f [{ items: [] }, { items [] }]");
        d.read_field_name().unwrap();
        let mut out: Vec<TestMsg> = Vec::new();
        let err = d
            .read_repeated_into(&mut out, |d| {
                let mut m = TestMsg::default();
                d.merge_message(&mut m)?;
                Ok(m)
            })
            .unwrap_err();
        assert_eq!(out.len(), 1, "the first element parses");
        assert_eq!(
            err.kind,
            ParseErrorKind::UnexpectedToken {
                expected: "':' before scalar value",
            }
        );
    }

    #[test]
    fn repeated_message_list() {
        // `[{...}, {...}]` — exercises ListOpen → MessageOpen in the tokenizer.
        // TestMsg uses `child: Option<_>` not `Vec<_>`, so use a Vec<TestMsg>
        // directly through read_repeated_into.
        let mut d = TextDecoder::new("f: [{i: 1}, {i: 2}, <i: 3>]");
        d.read_field_name().unwrap();
        let mut out: Vec<TestMsg> = Vec::new();
        d.read_repeated_into(&mut out, |d| {
            let mut m = TestMsg::default();
            d.merge_message(&mut m)?;
            Ok(m)
        })
        .unwrap();
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].i, 1);
        assert_eq!(out[1].i, 2);
        assert_eq!(out[2].i, 3);
    }

    #[test]
    fn merge_from_str_appends() {
        use super::super::merge_from_str;
        let mut m = TestMsg {
            i: 1,
            items: vec![10],
            ..Default::default()
        };
        merge_from_str(&mut m, "i: 2 items: 20").unwrap();
        assert_eq!(m.i, 2); // scalar overwritten
        assert_eq!(m.items, vec![10, 20]); // repeated appended
    }

    // ── roundtrip ───────────────────────────────────────────────────────────

    #[test]
    fn roundtrip_simple() {
        let orig = TestMsg {
            i: 42,
            s: String::from("hello"),
            items: vec![1, 2, 3],
            child: None,
        };
        let text = encode_to_string(&orig);
        assert_eq!(text, r#"i: 42 s: "hello" items: 1 items: 2 items: 3"#);
        let back: TestMsg = decode_from_str(&text).unwrap();
        assert_eq!(back, orig);
    }

    #[test]
    fn roundtrip_nested() {
        let orig = TestMsg {
            i: 1,
            s: String::new(),
            items: vec![],
            child: Some(Box::new(TestMsg {
                i: 2,
                s: String::from("inner"),
                items: vec![10, 20],
                child: None,
            })),
        };
        let text = encode_to_string(&orig);
        let back: TestMsg = decode_from_str(&text).unwrap();
        assert_eq!(back, orig);
    }

    #[test]
    fn roundtrip_pretty() {
        let orig = TestMsg {
            i: 1,
            s: String::new(),
            items: vec![],
            child: Some(Box::new(TestMsg {
                i: 2,
                s: String::new(),
                items: vec![],
                child: None,
            })),
        };
        let text = encode_to_string_pretty(&orig);
        assert_eq!(text, "i: 1\nchild {\n  i: 2\n}\n");
        let back: TestMsg = decode_from_str(&text).unwrap();
        assert_eq!(back, orig);
    }

    #[test]
    fn parse_angle_delimiters() {
        // `<` `>` in place of `{` `}`.
        let m: TestMsg = decode_from_str("i: 1 child < i: 2 >").unwrap();
        assert_eq!(m.i, 1);
        assert_eq!(m.child.unwrap().i, 2);
    }

    #[test]
    fn parse_canonical_cpp_output() {
        // What protoc --encode would produce for this message shape.
        let input = "i: 42\ns: \"hello\"\nitems: 1\nitems: 2\nchild {\n  i: 7\n}\n";
        let m: TestMsg = decode_from_str(input).unwrap();
        assert_eq!(m.i, 42);
        assert_eq!(m.s, "hello");
        assert_eq!(m.items, vec![1, 2]);
        assert_eq!(m.child.unwrap().i, 7);
    }

    #[test]
    fn parse_with_comments_and_separators() {
        let input = "# header\ni: 1, # inline\ns: \"x\"; # trailing\n";
        let m: TestMsg = decode_from_str(input).unwrap();
        assert_eq!(m.i, 1);
        assert_eq!(m.s, "x");
    }

    // ── skip_value ──────────────────────────────────────────────────────────

    #[test]
    fn skip_unknown_scalar() {
        let m: TestMsg = decode_from_str("unknown: 999 i: 42").unwrap();
        assert_eq!(m.i, 42);
    }

    #[test]
    fn skip_unknown_message() {
        let m: TestMsg = decode_from_str("unknown { x: 1 y: 2 } i: 42").unwrap();
        assert_eq!(m.i, 42);
    }

    #[test]
    fn skip_unknown_nested_message() {
        let m: TestMsg = decode_from_str("unknown { inner { deep: 1 } } i: 42").unwrap();
        assert_eq!(m.i, 42);
    }

    #[test]
    fn skip_unknown_list() {
        let m: TestMsg = decode_from_str("unknown: [1, 2, 3] i: 42").unwrap();
        assert_eq!(m.i, 42);
    }

    #[test]
    fn skip_unknown_message_list() {
        let m: TestMsg = decode_from_str("unknown: [{a: 1}, {a: 2}] i: 42").unwrap();
        assert_eq!(m.i, 42);
    }

    #[test]
    fn skip_unknown_list_without_colon() {
        let m: TestMsg = decode_from_str("unknown [{a: 1}, {a: 2}] i: 42").unwrap();
        assert_eq!(m.i, 42);
        let err = decode_from_str::<TestMsg>("unknown [1, 2] i: 42").unwrap_err();
        assert_eq!(
            err.kind,
            ParseErrorKind::UnexpectedToken {
                expected: "':' before scalar value",
            }
        );
    }

    // ── errors ──────────────────────────────────────────────────────────────

    #[test]
    fn unknown_field_error() {
        // A merge_text impl that doesn't skip unknowns.
        #[derive(Default, Clone, PartialEq, Debug)]
        struct Strict {
            i: i32,
        }
        impl crate::DefaultInstance for Strict {
            fn default_instance() -> &'static Self {
                static I: crate::__private::OnceBox<Strict> = crate::__private::OnceBox::new();
                I.get_or_init(|| Box::new(Strict::default()))
            }
        }
        impl crate::Message for Strict {
            fn compute_size(&self, _: &mut crate::SizeCache) -> u32 {
                0
            }
            fn write_to(&self, _: &mut crate::SizeCache, _: &mut impl crate::EncodeSink) {}
            fn merge_field(
                &mut self,
                t: crate::encoding::Tag,
                b: &mut impl bytes::Buf,
                _: crate::DecodeContext<'_>,
            ) -> Result<(), crate::DecodeError> {
                crate::encoding::skip_field(t, b)
            }
            fn clear(&mut self) {}
        }
        impl TextFormat for Strict {
            fn encode_text(&self, _: &mut TextEncoder<'_>) -> core::fmt::Result {
                Ok(())
            }
            fn merge_text(&mut self, d: &mut TextDecoder<'_>) -> Result<(), ParseError> {
                while let Some(name) = d.read_field_name()? {
                    match name {
                        "i" => self.i = d.read_i32()?,
                        _ => return Err(d.unknown_field()),
                    }
                }
                Ok(())
            }
        }

        let err = decode_from_str::<Strict>("i: 1\nbad: 2").unwrap_err();
        assert_eq!(err.kind, ParseErrorKind::UnknownField);
        assert_eq!(err.line, 2);
        assert_eq!(err.col, 1);
    }

    #[test]
    fn depth_limit_exceeded() {
        // Build a chain of `child { child { ... } }` past the limit.
        let depth = crate::message::RECURSION_LIMIT as usize + 1;
        let mut s = String::new();
        for _ in 0..depth {
            s.push_str("child { ");
        }
        for _ in 0..depth {
            s.push('}');
        }
        let err = decode_from_str::<TestMsg>(&s).unwrap_err();
        assert_eq!(err.kind, ParseErrorKind::RecursionLimitExceeded);
    }

    #[test]
    fn error_position_in_value() {
        // Error on line 2, in the value.
        let err = decode_from_str::<TestMsg>("i: 1\ni: notanumber").unwrap_err();
        assert_eq!(err.line, 2);
        assert!(matches!(err.kind, ParseErrorKind::UnexpectedToken { .. }));
    }

    #[test]
    fn invalid_escape_in_second_concatenated_literal() {
        let err = decode_from_str::<TestMsg>(
            r#"s: "abc"
  "def\q""#,
        )
        .unwrap_err();
        assert!(matches!(err.kind, ParseErrorKind::InvalidString(_)));
        assert_eq!(err.line, 2);
        // `"def\q"` — column of `\` (1-based scalar count).
        assert_eq!(err.col, 7);
    }
}
