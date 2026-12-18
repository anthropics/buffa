//! Parsing of proto `default_value` strings into Rust expression `TokenStream`s.

use crate::generated::descriptor::FieldDescriptorProto;
use proc_macro2::TokenStream;
use quote::quote;

use crate::context::CodeGenContext;
use crate::features::ResolvedFeatures;
use crate::CodeGenError;

/// Parse a proto `default_value` string into a Rust expression `TokenStream`.
///
/// Returns `Ok(None)` if `default_value` is absent, or `Ok(Some(expr))` where
/// `expr` is the Rust literal or constructor for the default.
///
/// # Errors
///
/// Returns an error if the default value cannot be parsed for the field's type,
/// or if the enum variant lookup fails.
pub fn parse_default_value(
    field: &FieldDescriptorProto,
    ctx: &CodeGenContext,
    current_package: &str,
    features: &ResolvedFeatures,
    nesting: usize,
    string_repr: crate::StringRepr,
    bytes_repr: &crate::BytesRepr,
) -> Result<Option<TokenStream>, CodeGenError> {
    use crate::generated::descriptor::field_descriptor_proto::Type;

    let default_str = match field.default_value.as_deref() {
        Some(s) if !s.is_empty() => s,
        _ => return Ok(None),
    };

    // Custom defaults apply to fields with explicit storage semantics:
    // proto2, editions `EXPLICIT`, and editions `LEGACY_REQUIRED` (required
    // fields carry declared defaults exactly like proto2 `required`). Proto3
    // implicit fields and editions implicit presence ignore `default_value`.
    if !matches!(
        features.field_presence,
        crate::features::FieldPresence::Explicit | crate::features::FieldPresence::LegacyRequired
    ) {
        return Ok(None);
    }

    let field_name = field.name.as_deref().unwrap_or("<unknown>");
    let ty = field.r#type.unwrap_or_default();
    let expr = match ty {
        Type::TYPE_BOOL => match default_str {
            "true" => quote! { true },
            "false" => quote! { false },
            _ => {
                return Err(CodeGenError::Other(format!(
                    "field '{field_name}': invalid bool default: '{default_str}'"
                )))
            }
        },
        Type::TYPE_INT32 | Type::TYPE_SINT32 | Type::TYPE_SFIXED32 => {
            let val: i32 = default_str.parse().map_err(|_| {
                CodeGenError::Other(format!(
                    "field '{field_name}': invalid i32 default: '{default_str}'"
                ))
            })?;
            quote! { #val }
        }
        Type::TYPE_UINT32 | Type::TYPE_FIXED32 => {
            let val: u32 = default_str.parse().map_err(|_| {
                CodeGenError::Other(format!(
                    "field '{field_name}': invalid u32 default: '{default_str}'"
                ))
            })?;
            quote! { #val }
        }
        Type::TYPE_INT64 | Type::TYPE_SINT64 | Type::TYPE_SFIXED64 => {
            let val: i64 = default_str.parse().map_err(|_| {
                CodeGenError::Other(format!(
                    "field '{field_name}': invalid i64 default: '{default_str}'"
                ))
            })?;
            quote! { #val }
        }
        Type::TYPE_UINT64 | Type::TYPE_FIXED64 => {
            let val: u64 = default_str.parse().map_err(|_| {
                CodeGenError::Other(format!(
                    "field '{field_name}': invalid u64 default: '{default_str}'"
                ))
            })?;
            quote! { #val }
        }
        Type::TYPE_FLOAT => parse_float_default::<f32>(default_str)?,
        Type::TYPE_DOUBLE => parse_float_default::<f64>(default_str)?,
        Type::TYPE_STRING => {
            // default_value is the raw text, not escaped. When strict_utf8_mapping
            // normalizes this field to bytes, emit the literal as a Vec<u8> —
            // the proto source literal is valid UTF-8 by definition.
            if crate::impl_message::effective_type(ctx, field, features) == Type::TYPE_BYTES {
                quote! { ::buffa::alloc::string::String::from(#default_str).into_bytes() }
            } else if string_repr.is_default() {
                quote! { ::buffa::alloc::string::String::from(#default_str) }
            } else {
                // Non-default string types: convert via From<String>. The
                // surrounding context (Default initializer / clear assignment)
                // pins the target type, so `Into::into` infers it.
                quote! {
                    ::core::convert::Into::into(::buffa::alloc::string::String::from(#default_str))
                }
            }
        }
        Type::TYPE_BYTES => {
            let bytes = unescape_c_escape_string(default_str)?;
            let byte_literals = bytes.iter().map(|b| quote! { #b });
            quote! { ::buffa::alloc::vec![#(#byte_literals),*] }
        }
        Type::TYPE_ENUM => {
            // default_str is the proto value name (e.g. "BAR").
            let type_name = field
                .type_name
                .as_deref()
                .ok_or(CodeGenError::MissingField("field.type_name"))?;
            let path_str = ctx
                .rust_type_relative(type_name, current_package, nesting)
                .ok_or_else(|| {
                    CodeGenError::Other(format!(
                        "enum type '{type_name}' not found in descriptor set"
                    ))
                })?;
            let ty = crate::message::rust_path_to_tokens(&path_str);
            // Must use the same keyword-escaping as enumeration.rs so that
            // e.g. `[default = type]` → `r#type` and `[default = Self]` → `Self_`
            // match the actual variant ident emitted in the enum definition.
            let variant_ident = crate::message::make_field_ident(default_str);
            // Closed enum fields store bare `E`; open representation (native
            // or via an enum-type feature override) stores `EnumValue<E>`.
            if features.enum_type == crate::features::EnumType::Open {
                quote! { ::buffa::EnumValue::Known(#ty::#variant_ident) }
            } else {
                quote! { #ty::#variant_ident }
            }
        }
        _ => return Ok(None),
    };

    if !bytes_repr.is_default()
        && crate::impl_message::effective_type(ctx, field, features) == Type::TYPE_BYTES
    {
        Ok(Some(quote! { ::core::convert::Into::into(#expr) }))
    } else {
        Ok(Some(expr))
    }
}

/// Generated default expression for a bare-stored enum field whose default
/// differs from `EnumValue::<E>::default()` (raw wire zero).
///
/// Fires only for *required* (proto2 `required` / editions `LEGACY_REQUIRED`)
/// open-representation enum fields with either an explicit proto
/// `default_value` or a non-zero first declared enum value. Both can only
/// originate from proto2/closed declarations — the spec pins genuinely-open
/// enums' first value to zero, and implicit-presence fields cannot reference
/// closed enums — so in practice this covers closed enums opened by
/// [`FeatureOverride::EnumType`](crate::FeatureOverride), where the declared
/// default must survive the representation change. Returns `Ok(None)`
/// everywhere else, so ordinary open-enum output is untouched. The required
/// gate lives here (not in callers) so every surface that consults this —
/// owned `Default`, `clear()`, view `Default`, reflection `has()` — agrees by
/// construction.
///
/// Extern (`extern_path`) enums are not in the compilation set, so their
/// first declared value is unknown; an opened extern required enum field
/// falls back to the wire-zero default (consistently across all surfaces)
/// unless it carries an explicit `default_value`.
pub fn open_enum_bare_default_value(
    field: &FieldDescriptorProto,
    ctx: &CodeGenContext,
    current_package: &str,
    features: &ResolvedFeatures,
    nesting: usize,
) -> Result<Option<TokenStream>, CodeGenError> {
    use crate::generated::descriptor::field_descriptor_proto::Type;

    if field.r#type.unwrap_or_default() != Type::TYPE_ENUM
        || features.enum_type != crate::features::EnumType::Open
        || !crate::impl_message::is_required_field(field, features)
    {
        return Ok(None);
    }

    if let Some(expr) = parse_default_value(
        field,
        ctx,
        current_package,
        features,
        nesting,
        crate::StringRepr::String,
        &crate::BytesRepr::Vec,
    )? {
        return Ok(Some(expr));
    }

    let type_name = field
        .type_name
        .as_deref()
        .ok_or(CodeGenError::MissingField("field.type_name"))?;
    if ctx.enum_first_value(type_name).unwrap_or(0) == 0 {
        return Ok(None);
    }

    let first = enum_first_value_expr(ctx, type_name, current_package, nesting)?;
    Ok(Some(quote! { ::buffa::EnumValue::Known(#first) }))
}

/// An expression for an enum's first declared value, as the bare enum type.
///
/// The generated enum's `Default` is its first declared value, so the
/// expression also works for an `extern_path` enum, whose values are not in
/// the compilation set.
pub(crate) fn enum_first_value_expr(
    ctx: &CodeGenContext,
    type_name: &str,
    current_package: &str,
    nesting: usize,
) -> Result<TokenStream, CodeGenError> {
    let path_str = ctx
        .rust_type_relative(type_name, current_package, nesting)
        .ok_or_else(|| {
            CodeGenError::Other(format!(
                "enum type '{type_name}' not found in descriptor set"
            ))
        })?;
    let ty = crate::message::rust_path_to_tokens(&path_str);
    Ok(quote! { <#ty as ::core::default::Default>::default() })
}

/// Parse a float/double default value, handling special values "inf", "-inf", "nan".
fn parse_float_default<F>(s: &str) -> Result<TokenStream, CodeGenError>
where
    F: std::str::FromStr + std::fmt::Display,
{
    let is_f32 = std::mem::size_of::<F>() == 4;
    match s {
        "inf" | "infinity" => {
            if is_f32 {
                Ok(quote! { ::core::primitive::f32::INFINITY })
            } else {
                Ok(quote! { ::core::primitive::f64::INFINITY })
            }
        }
        "-inf" | "-infinity" => {
            if is_f32 {
                Ok(quote! { ::core::primitive::f32::NEG_INFINITY })
            } else {
                Ok(quote! { ::core::primitive::f64::NEG_INFINITY })
            }
        }
        "nan" => {
            if is_f32 {
                Ok(quote! { ::core::primitive::f32::NAN })
            } else {
                Ok(quote! { ::core::primitive::f64::NAN })
            }
        }
        _ => {
            // Rust float parsing also accepts non-canonical spellings of the
            // special values ("+inf", "-nan", "Infinity") and overflows to
            // infinity instead of failing ("1e999", or "3.5e38" for f32).
            // Interpolating a non-finite value into quote! panics, because
            // the literal constructor requires a finite float, so reject
            // anything non-finite that reaches here: the canonical spellings
            // are handled by the arms above, and an overflowing magnitude is
            // out of range for the field type, as protoc reports it.
            if is_f32 {
                let val: f32 = s
                    .parse()
                    .map_err(|_| CodeGenError::Other(format!("invalid f32 default: '{s}'")))?;
                if !val.is_finite() {
                    return Err(CodeGenError::Other(format!(
                        "invalid f32 default: '{s}' is out of range"
                    )));
                }
                Ok(quote! { #val })
            } else {
                let val: f64 = s
                    .parse()
                    .map_err(|_| CodeGenError::Other(format!("invalid f64 default: '{s}'")))?;
                if !val.is_finite() {
                    return Err(CodeGenError::Other(format!(
                        "invalid f64 default: '{s}' is out of range"
                    )));
                }
                Ok(quote! { #val })
            }
        }
    }
}

/// Unescape a C-escaped byte string as used in protobuf `default_value` for
/// bytes fields.
///
/// Based on `google::protobuf::UnescapeCEscapeString`.
///
/// # Errors
///
/// Returns an error for invalid escape sequences instead of panicking.
pub fn unescape_c_escape_string(s: &str) -> Result<Vec<u8>, CodeGenError> {
    let src = s.as_bytes();
    let len = src.len();
    let mut dst = Vec::with_capacity(len);
    let mut p = 0;

    while p < len {
        if src[p] != b'\\' {
            dst.push(src[p]);
            p += 1;
        } else {
            p += 1;
            if p == len {
                return Err(CodeGenError::Other(format!(
                    "invalid c-escaped default binary value ({s}): ends with '\\'"
                )));
            }
            match src[p] {
                b'a' => {
                    dst.push(0x07);
                    p += 1;
                }
                b'b' => {
                    dst.push(0x08);
                    p += 1;
                }
                b'f' => {
                    dst.push(0x0C);
                    p += 1;
                }
                b'n' => {
                    dst.push(0x0A);
                    p += 1;
                }
                b'r' => {
                    dst.push(0x0D);
                    p += 1;
                }
                b't' => {
                    dst.push(0x09);
                    p += 1;
                }
                b'v' => {
                    dst.push(0x0B);
                    p += 1;
                }
                b'\\' => {
                    dst.push(0x5C);
                    p += 1;
                }
                b'?' => {
                    dst.push(0x3F);
                    p += 1;
                }
                b'\'' => {
                    dst.push(0x27);
                    p += 1;
                }
                b'"' => {
                    dst.push(0x22);
                    p += 1;
                }
                b'0'..=b'7' => {
                    let mut octal = 0u32;
                    for _ in 0..3 {
                        if p < len && src[p] >= b'0' && src[p] <= b'7' {
                            octal = octal * 8 + (src[p] - b'0') as u32;
                            p += 1;
                        } else {
                            break;
                        }
                    }
                    if octal > 255 {
                        return Err(CodeGenError::Other(format!(
                            "invalid c-escaped default binary value ({s}): octal escape \\{octal:o} out of range (max \\377)"
                        )));
                    }
                    dst.push(octal as u8);
                }
                b'x' | b'X' => {
                    p += 1;
                    if p == len {
                        return Err(CodeGenError::Other(format!(
                            "invalid c-escaped default binary value ({s}): incomplete hex value"
                        )));
                    }
                    if !src[p].is_ascii_hexdigit() {
                        return Err(CodeGenError::Other(format!(
                            "invalid c-escaped default binary value ({s}): invalid hex value"
                        )));
                    }
                    // C++ consumes an arbitrary run of hex digits and then
                    // range-checks the accumulated value; saturate so absurdly
                    // long runs cannot wrap (they still fail the range check).
                    let mut hex = 0u32;
                    while p < len {
                        let Some(digit) = char::from(src[p]).to_digit(16) else {
                            break;
                        };
                        hex = hex.saturating_mul(16).saturating_add(digit);
                        p += 1;
                    }
                    if hex > 255 {
                        return Err(CodeGenError::Other(format!(
                            "invalid c-escaped default binary value ({s}): hex escape \\x{hex:x} out of range (max \\xff)"
                        )));
                    }
                    dst.push(hex as u8);
                }
                _ => {
                    return Err(CodeGenError::Other(format!(
                        "invalid c-escaped default binary value ({s}): invalid escape"
                    )));
                }
            }
        }
    }
    Ok(dst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unescape_plain_text() {
        assert_eq!(
            unescape_c_escape_string("hello world").unwrap(),
            b"hello world"
        );
    }

    #[test]
    fn unescape_null() {
        assert_eq!(unescape_c_escape_string(r"\0").unwrap(), b"\0");
    }

    #[test]
    fn unescape_octal() {
        assert_eq!(
            unescape_c_escape_string(r"\012\156").unwrap(),
            &[0o012, 0o156]
        );
    }

    #[test]
    fn unescape_hex() {
        assert_eq!(
            unescape_c_escape_string(r"\x01\x02").unwrap(),
            &[0x01, 0x02]
        );
    }

    #[test]
    fn unescape_all_escapes() {
        assert_eq!(
            unescape_c_escape_string(r#"\0\001\a\b\f\n\r\t\v\\\'\"\xfe"#).unwrap(),
            b"\0\x01\x07\x08\x0C\n\r\t\x0B\\\'\"\xFE"
        );
    }

    #[test]
    fn unescape_incomplete_hex() {
        // `\x` with no digits at all is incomplete.
        assert!(unescape_c_escape_string(r"\x").is_err());
    }

    #[test]
    fn unescape_hex_single_digit() {
        // C++ accepts any run of one or more hex digits; a single digit at
        // end of input is a complete escape.
        assert_eq!(unescape_c_escape_string(r"\x1").unwrap(), &[0x01]);
    }

    #[test]
    fn unescape_trailing_backslash() {
        assert!(unescape_c_escape_string(r"\").is_err());
    }

    #[test]
    fn unescape_question_mark() {
        assert_eq!(unescape_c_escape_string(r"\?").unwrap(), &[0x3F]);
    }

    #[test]
    fn unescape_uppercase_hex() {
        assert_eq!(unescape_c_escape_string(r"\XAB").unwrap(), &[0xAB]);
    }

    #[test]
    fn unescape_invalid_escape() {
        assert!(unescape_c_escape_string(r"\z").is_err());
    }

    #[test]
    fn unescape_invalid_hex_digits() {
        assert!(unescape_c_escape_string(r"\xGG").is_err());
    }

    #[test]
    fn unescape_empty_input() {
        assert_eq!(unescape_c_escape_string("").unwrap(), &[] as &[u8]);
    }

    #[test]
    fn unescape_hex_overflow_rejected() {
        // \xff = 255; boundary value, must succeed.
        assert_eq!(unescape_c_escape_string(r"\xff").unwrap(), &[0xFF]);
        // \xfff = 4095; C++ consumes all three digits and rejects the
        // accumulated value as out of range (it does NOT decode \xff and
        // leave a literal 'f').
        assert!(unescape_c_escape_string(r"\xfff").is_err());
    }

    #[test]
    fn unescape_hex_greedy_leading_zeros() {
        // A long run of digits whose accumulated value fits in a byte is
        // accepted: C++ range-checks the value, not the digit count.
        assert_eq!(unescape_c_escape_string(r"\x000000ff").unwrap(), &[0xFF]);
    }

    #[test]
    fn unescape_hex_long_run_no_overflow() {
        // 10 'f's would wrap a u32 (0xffffffffff > u32::MAX); the
        // accumulator must saturate and reject, not wrap or panic.
        assert!(unescape_c_escape_string(r"\xffffffffff").is_err());
    }

    #[test]
    fn unescape_hex_greedy_stops_at_non_hex_digit() {
        // The digit run ends at the first non-hex character.
        assert_eq!(
            unescape_c_escape_string(r"\x41z").unwrap(),
            &[0x41, b'z'] as &[u8]
        );
    }

    #[test]
    fn unescape_octal_overflow_rejected() {
        // \400 = 256, which exceeds the single-byte range; must be an error.
        assert!(unescape_c_escape_string(r"\400").is_err());
        // \777 = 511; also out of range.
        assert!(unescape_c_escape_string(r"\777").is_err());
        // \377 = 255; boundary value, must still succeed.
        assert_eq!(unescape_c_escape_string(r"\377").unwrap(), &[0xFF]);
    }

    #[test]
    fn parse_float_inf() {
        let ts = parse_float_default::<f32>("inf").unwrap();
        assert_eq!(ts.to_string(), ":: core :: primitive :: f32 :: INFINITY");
    }

    #[test]
    fn parse_float_neg_inf() {
        let ts = parse_float_default::<f64>("-inf").unwrap();
        assert_eq!(
            ts.to_string(),
            ":: core :: primitive :: f64 :: NEG_INFINITY"
        );
    }

    #[test]
    fn parse_float_nan() {
        let ts = parse_float_default::<f32>("nan").unwrap();
        assert_eq!(ts.to_string(), ":: core :: primitive :: f32 :: NAN");
    }

    #[test]
    fn parse_float_special_values_use_absolute_primitive_paths() {
        let cases: [(&str, &str, &str); 6] = [
            ("inf", "INFINITY", "f32"),
            ("-inf", "NEG_INFINITY", "f32"),
            ("nan", "NAN", "f32"),
            ("infinity", "INFINITY", "f64"),
            ("-infinity", "NEG_INFINITY", "f64"),
            ("nan", "NAN", "f64"),
        ];
        for (src, constant, prim) in cases {
            let ts = if prim == "f32" {
                parse_float_default::<f32>(src)
            } else {
                parse_float_default::<f64>(src)
            }
            .unwrap();
            assert_eq!(
                ts.to_string(),
                format!(":: core :: primitive :: {prim} :: {constant}"),
                "{prim} default {src:?}"
            );
        }
    }

    #[test]
    fn parse_float_infinity_long_form() {
        let ts = parse_float_default::<f32>("infinity").unwrap();
        assert!(ts.to_string().contains("INFINITY"));
    }

    #[test]
    fn parse_float_neg_infinity_long_form() {
        let ts = parse_float_default::<f64>("-infinity").unwrap();
        assert!(ts.to_string().contains("NEG_INFINITY"));
    }

    #[test]
    fn parse_float_normal() {
        let ts = parse_float_default::<f64>("3.14").unwrap();
        let s = ts.to_string();
        assert!(s.contains("3.14"), "expected 3.14 in '{s}'");
    }

    #[test]
    fn parse_float_invalid() {
        assert!(parse_float_default::<f32>("not_a_number").is_err());
    }

    #[test]
    fn parse_float_non_finite_spellings_are_errors_not_panics() {
        // Rust float parsing accepts these spellings, but only the canonical
        // "inf" / "-inf" / "nan" forms are valid default values. These used
        // to reach the quote! interpolation, where building a literal from a
        // non-finite float panics.
        for src in ["+inf", "-nan", "Infinity", "INF", "NaN"] {
            assert!(
                parse_float_default::<f32>(src).is_err(),
                "f32 default {src:?} should be rejected"
            );
            assert!(
                parse_float_default::<f64>(src).is_err(),
                "f64 default {src:?} should be rejected"
            );
        }
    }

    #[test]
    fn parse_float_overflow_is_an_error_not_a_panic() {
        // An overflowing magnitude parses to infinity in Rust rather than
        // failing, which used to panic in the quote! interpolation. It is
        // out of range for the field type and must be reported as an error.
        assert!(parse_float_default::<f64>("1e999").is_err());
        assert!(parse_float_default::<f64>("-1e999").is_err());
        assert!(parse_float_default::<f32>("3.5e38").is_err());
        assert!(parse_float_default::<f32>("-3.5e38").is_err());
        // The largest finite magnitudes still parse.
        assert!(parse_float_default::<f64>("1.7976931348623157e308").is_ok());
        assert!(parse_float_default::<f32>("3.4028235e38").is_ok());
    }
}
