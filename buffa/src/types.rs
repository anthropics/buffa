//! Protobuf scalar type encoding strategies.
//!
//! Each protobuf scalar type has a specific wire encoding. This module provides
//! encode/decode functions for every scalar type, grouped by wire type.
//!
//! | Proto type   | Rust type | Wire type        | Encode fn            |
//! |-------------|-----------|------------------|----------------------|
//! | double      | f64       | Fixed64          | `encode_double`      |
//! | float       | f32       | Fixed32          | `encode_float`       |
//! | int32       | i32       | Varint           | `encode_int32`       |
//! | int64       | i64       | Varint           | `encode_int64`       |
//! | uint32      | u32       | Varint           | `encode_uint32`      |
//! | uint64      | u64       | Varint           | `encode_uint64`      |
//! | sint32      | i32       | Varint (zigzag)  | `encode_sint32`      |
//! | sint64      | i64       | Varint (zigzag)  | `encode_sint64`      |
//! | fixed32     | u32       | Fixed32          | `encode_fixed32`     |
//! | fixed64     | u64       | Fixed64          | `encode_fixed64`     |
//! | sfixed32    | i32       | Fixed32          | `encode_sfixed32`    |
//! | sfixed64    | i64       | Fixed64          | `encode_sfixed64`    |
//! | bool        | bool      | Varint           | `encode_bool`        |
//! | string      | String    | LengthDelimited  | `encode_string`      |
//! | bytes       | `Vec<u8>` | LengthDelimited  | `encode_bytes`       |
//!
//! Each `encode_<type>` also has a fused `put_<type>_field` sibling that
//! writes the field tag and the payload in one call (plus
//! [`put_len_delimited_header`] / [`put_group_start`] / [`put_group_end`]
//! for message and group framing). Generated `write_to` bodies use the
//! fused forms; the `encode_*` primitives remain the building blocks for
//! packed payloads and hand-written codecs.
//!
//! On the decode side, the varint-family decoders have force-inlined
//! `_packed` twins ([`decode_int32_packed`] etc.) for per-element use
//! inside packed-repeated loops, where removing the per-element call
//! boundary is a large measured win. They are not general-purpose
//! replacements — see [`decode_int32_packed`] for the trade-off — and
//! fixed-width types have no twins because their decoders have no
//! out-of-line fast path to remove.
//!
//! # Wire format reference
//!
//! Fixed-width types are encoded as little-endian bytes on the wire, per the
//! protobuf encoding specification:
//! <https://protobuf.dev/programming-guides/encoding/#non-varint_numbers>
//!
//! - Wire type 5 (Fixed32): `float`, `fixed32`, `sfixed32` — 4 bytes LE
//! - Wire type 1 (Fixed64): `double`, `fixed64`, `sfixed64` — 8 bytes LE
//!
//! Varint types (wire type 0) are encoded using the variable-length base-128
//! encoding. Signed types without zigzag (`int32`, `int64`) sign-extend to 64
//! bits before encoding; negative `int32` values therefore always occupy 10
//! bytes. Use `sint32`/`sint64` (zigzag) when negative values are common.
//! <https://protobuf.dev/programming-guides/encoding/#signed-ints>

use crate::encode_sink::EncodeSink;
use alloc::string::String;
use alloc::vec::Vec;
mod field_payload;
use bytes::{Buf, Bytes};
pub use field_payload::FieldPayload;

use crate::encoding::{decode_varint, encode_varint, varint_len, Tag, WireType};
use crate::error::DecodeError;
use crate::message::DecodeContext;

/// Validate UTF-8 and return the borrowed `&str`.
///
/// With the `fast-utf8` feature (on by default) this dispatches to
/// [`smoothutf8::from_utf8`], which is faster than [`core::str::from_utf8`]
/// on the short ASCII strings typical of protobuf field values and (when
/// `std` is also enabled) delegates inputs of 128 bytes or more to
/// `simdutf8`. Without the feature, it is exactly `core::str::from_utf8`.
/// Either way the check is the full Unicode §3.9 well-formedness rule, so
/// the `from_utf8_unchecked` calls that consume the result are sound.
// The explicit `return`s are required by the mutually-exclusive `#[cfg]` arms.
#[allow(clippy::needless_return)]
#[inline(always)]
pub(crate) fn validate_str(bytes: &[u8]) -> Result<&str, DecodeError> {
    #[cfg(feature = "fast-utf8")]
    return smoothutf8::from_utf8(bytes).ok_or(DecodeError::InvalidUtf8);
    #[cfg(not(feature = "fast-utf8"))]
    return core::str::from_utf8(bytes).map_err(|_| DecodeError::InvalidUtf8);
}

/// Validate `buf[..len]` as UTF-8, where `buf` is a surrounding wire-buffer
/// slice that may extend past the field.
///
/// When at least [`smoothutf8::SLACK`] readable bytes follow `len`
/// (`buf.len() >= len + SLACK`), this takes [`smoothutf8::verify_with_slack`],
/// which skips the per-string tail copy that dominates on inputs shorter than
/// 16 bytes. The slack check is a runtime branch; in a protobuf decode it is
/// almost always taken — only a string ending within `SLACK` bytes of the
/// buffer's end falls back to the safe path.
///
/// This is the per-field-conditional integration of `verify_with_slack`. The
/// preferred shape — pad the wire buffer once at ingest with `SLACK` zero
/// bytes and call `verify_with_slack` unconditionally — requires the caller
/// (typically connectrpc-rs) to append the padding before `.freeze()`; that
/// is a follow-up. Until then the per-field branch costs one `cmp/jbe` that
/// is taken for every field except one ending in the last `SLACK` bytes of
/// the buffer, so a 1-bit predictor handles it.
///
/// # Safety
///
/// The caller must have established `len <= buf.len()` (the EOF check that
/// precedes every call site does).
// The explicit `return`s are required by the mutually-exclusive `#[cfg]` arms.
#[allow(clippy::needless_return)]
#[inline(always)]
pub(crate) unsafe fn validate_str_in(buf: &[u8], len: usize) -> Result<&str, DecodeError> {
    debug_assert!(len <= buf.len());
    // SAFETY: caller established `len <= buf.len()`; that bound also makes
    // `len + SLACK` non-overflowing (`buf.len() <= isize::MAX`).
    let field = unsafe { buf.get_unchecked(..len) };
    #[cfg(feature = "fast-utf8")]
    {
        // `len + SLACK` cannot overflow: `len <= buf.len() <= isize::MAX`.
        let ok = if buf.len() >= len + smoothutf8::SLACK {
            // SAFETY: `len + SLACK <= buf.len()` was just checked above,
            // satisfying `verify_with_slack`'s precondition that
            // `range.end + SLACK` bytes of `buf` are readable; `0 <= len`
            // satisfies `range.start <= range.end`.
            unsafe { smoothutf8::verify_with_slack(buf, 0..len) }
        } else {
            smoothutf8::verify(field)
        };
        return if ok {
            // SAFETY: `verify`/`verify_with_slack` confirmed `field` is
            // well-formed UTF-8; their correctness is mechanically verified
            // against the same Unicode §3.9 rule as `core::str::from_utf8`.
            Ok(unsafe { core::str::from_utf8_unchecked(field) })
        } else {
            Err(DecodeError::InvalidUtf8)
        };
    }
    #[cfg(not(feature = "fast-utf8"))]
    return core::str::from_utf8(field).map_err(|_| DecodeError::InvalidUtf8);
}

// ---------------------------------------------------------------------------
// ZigZag encoding (for sint32/sint64)
// ---------------------------------------------------------------------------

/// ZigZag encode a signed 32-bit integer.
///
/// Maps signed integers to unsigned integers so that values with small
/// absolute value have small varint encodings:
///   0 → 0, -1 → 1, 1 → 2, -2 → 3, 2 → 4, ...
///
/// Spec: <https://protobuf.dev/programming-guides/encoding/#signed-ints>
#[inline]
pub(crate) fn zigzag_encode_i32(value: i32) -> u32 {
    ((value << 1) ^ (value >> 31)) as u32
}

/// ZigZag decode an unsigned 32-bit integer to signed.
#[inline]
pub(crate) fn zigzag_decode_i32(value: u32) -> i32 {
    ((value >> 1) as i32) ^ (-((value & 1) as i32))
}

/// ZigZag encode a signed 64-bit integer.
#[inline]
pub(crate) fn zigzag_encode_i64(value: i64) -> u64 {
    ((value << 1) ^ (value >> 63)) as u64
}

/// ZigZag decode an unsigned 64-bit integer to signed.
#[inline]
pub(crate) fn zigzag_decode_i64(value: u64) -> i64 {
    ((value >> 1) as i64) ^ (-((value & 1) as i64))
}

// ---------------------------------------------------------------------------
// Varint types (wire type 0)
// ---------------------------------------------------------------------------

/// Encode an `int32` value as a varint (wire type 0).
///
/// Negative values are sign-extended to 64 bits before encoding, always
/// producing a 10-byte varint. Use [`encode_sint32`] when negative values are
/// common.
#[inline]
pub fn encode_int32(value: i32, buf: &mut impl EncodeSink) {
    // Sign-extend to i64 then reinterpret as u64 per the protobuf spec.
    encode_varint(value as i64 as u64, buf);
}

/// Decode an `int32` value from a varint.
///
/// The low 32 bits of the decoded varint are returned; upper bits are
/// truncated (consistent with the protobuf spec for 32-bit integer types).
#[inline]
pub fn decode_int32(buf: &mut impl Buf) -> Result<i32, DecodeError> {
    let v = decode_varint(buf)?;
    Ok(v as i32)
}

/// Encode an `int64` value as a varint (wire type 0).
#[inline]
pub fn encode_int64(value: i64, buf: &mut impl EncodeSink) {
    encode_varint(value as u64, buf);
}

/// Decode an `int64` value from a varint.
#[inline]
pub fn decode_int64(buf: &mut impl Buf) -> Result<i64, DecodeError> {
    let v = decode_varint(buf)?;
    Ok(v as i64)
}

/// Encode a `uint32` value as a varint (wire type 0).
#[inline]
pub fn encode_uint32(value: u32, buf: &mut impl EncodeSink) {
    encode_varint(value as u64, buf);
}

/// Decode a `uint32` value from a varint.
///
/// The low 32 bits of the decoded varint are returned; upper bits are
/// truncated.
#[inline]
pub fn decode_uint32(buf: &mut impl Buf) -> Result<u32, DecodeError> {
    let v = decode_varint(buf)?;
    Ok(v as u32)
}

/// Encode a `uint64` value as a varint (wire type 0).
#[inline]
pub fn encode_uint64(value: u64, buf: &mut impl EncodeSink) {
    encode_varint(value, buf);
}

/// Decode a `uint64` value from a varint.
#[inline]
pub fn decode_uint64(buf: &mut impl Buf) -> Result<u64, DecodeError> {
    decode_varint(buf)
}

/// Encode a `sint32` value as a varint using ZigZag encoding (wire type 0).
///
/// ZigZag maps signed integers to unsigned so that values with small absolute
/// magnitude produce short varints. Prefer this over [`encode_int32`] when the
/// field regularly holds negative values.
#[inline]
pub fn encode_sint32(value: i32, buf: &mut impl EncodeSink) {
    encode_varint(zigzag_encode_i32(value) as u64, buf);
}

/// Decode a `sint32` value from a ZigZag-encoded varint.
#[inline]
pub fn decode_sint32(buf: &mut impl Buf) -> Result<i32, DecodeError> {
    let v = decode_varint(buf)?;
    // Truncate to u32 before ZigZag decode (spec: upper bits are discarded
    // for 32-bit types).
    Ok(zigzag_decode_i32(v as u32))
}

/// Encode a `sint64` value as a varint using ZigZag encoding (wire type 0).
#[inline]
pub fn encode_sint64(value: i64, buf: &mut impl EncodeSink) {
    encode_varint(zigzag_encode_i64(value), buf);
}

/// Decode a `sint64` value from a ZigZag-encoded varint.
#[inline]
pub fn decode_sint64(buf: &mut impl Buf) -> Result<i64, DecodeError> {
    let v = decode_varint(buf)?;
    Ok(zigzag_decode_i64(v))
}

/// Encode a `bool` value as a varint (wire type 0).
///
/// `true` encodes to `0x01`, `false` to `0x00`.
#[inline]
pub fn encode_bool(value: bool, buf: &mut impl EncodeSink) {
    // Both values are < 0x80, so a single byte is a valid varint.
    buf.put_u8(value as u8);
}

/// Decode a `bool` value from a varint.
///
/// Per the protobuf spec, zero decodes as `false`; any non-zero value decodes
/// as `true`.
#[inline]
pub fn decode_bool(buf: &mut impl Buf) -> Result<bool, DecodeError> {
    let v = decode_varint(buf)?;
    Ok(v != 0)
}

// ---------------------------------------------------------------------------
// Packed-loop decode variants — varint types
// ---------------------------------------------------------------------------

/// Force-inlined variant of [`decode_int32`] for packed-repeated element
/// loops; identical semantics, decodes **one element** per call.
///
/// Generated packed-field decode loops call this once per element over the
/// length-delimited sub-buffer; removing the per-element out-of-line call
/// is a measured ~16–28% win on packed-varint-dense shapes (see
/// `encoding::decode_varint_packed` for the measurement anchor). It is
/// **not** a faster general-purpose [`decode_int32`]: each call site
/// expands the full unrolled varint decoder (a few hundred bytes), so
/// using it outside a tight per-element loop bloats the enclosing function
/// and typically loses to the plain version. Prefer [`decode_int32`] for
/// singular fields and anything that is not a packed loop.
///
/// Only varint-family types have `_packed` twins — fixed-width decoders
/// ([`decode_fixed32`] etc.) have no out-of-line fast path to remove.
#[inline(always)]
pub fn decode_int32_packed(buf: &mut impl Buf) -> Result<i32, DecodeError> {
    let v = crate::encoding::decode_varint_packed(buf)?;
    Ok(v as i32)
}

/// Force-inlined variant of [`decode_int64`] for packed-repeated element
/// loops; identical semantics, decodes one element per call. Not a faster
/// general-purpose decoder — see [`decode_int32_packed`] for when to use
/// the `_packed` family and when to prefer the plain version.
#[inline(always)]
pub fn decode_int64_packed(buf: &mut impl Buf) -> Result<i64, DecodeError> {
    let v = crate::encoding::decode_varint_packed(buf)?;
    Ok(v as i64)
}

/// Force-inlined variant of [`decode_uint32`] for packed-repeated element
/// loops; identical semantics, decodes one element per call. Not a faster
/// general-purpose decoder — see [`decode_int32_packed`] for when to use
/// the `_packed` family and when to prefer the plain version.
#[inline(always)]
pub fn decode_uint32_packed(buf: &mut impl Buf) -> Result<u32, DecodeError> {
    let v = crate::encoding::decode_varint_packed(buf)?;
    Ok(v as u32)
}

/// Force-inlined variant of [`decode_uint64`] for packed-repeated element
/// loops; identical semantics, decodes one element per call. Not a faster
/// general-purpose decoder — see [`decode_int32_packed`] for when to use
/// the `_packed` family and when to prefer the plain version.
#[inline(always)]
pub fn decode_uint64_packed(buf: &mut impl Buf) -> Result<u64, DecodeError> {
    crate::encoding::decode_varint_packed(buf)
}

/// Force-inlined variant of [`decode_sint32`] for packed-repeated element
/// loops; identical semantics, decodes one element per call. Not a faster
/// general-purpose decoder — see [`decode_int32_packed`] for when to use
/// the `_packed` family and when to prefer the plain version.
#[inline(always)]
pub fn decode_sint32_packed(buf: &mut impl Buf) -> Result<i32, DecodeError> {
    let v = crate::encoding::decode_varint_packed(buf)?;
    // Truncate to u32 before ZigZag decode (spec: upper bits are discarded
    // for 32-bit types).
    Ok(zigzag_decode_i32(v as u32))
}

/// Force-inlined variant of [`decode_sint64`] for packed-repeated element
/// loops; identical semantics, decodes one element per call. Not a faster
/// general-purpose decoder — see [`decode_int32_packed`] for when to use
/// the `_packed` family and when to prefer the plain version.
#[inline(always)]
pub fn decode_sint64_packed(buf: &mut impl Buf) -> Result<i64, DecodeError> {
    let v = crate::encoding::decode_varint_packed(buf)?;
    Ok(zigzag_decode_i64(v))
}

/// Force-inlined variant of [`decode_bool`] for packed-repeated element
/// loops; identical semantics, decodes one element per call. Not a faster
/// general-purpose decoder — see [`decode_int32_packed`] for when to use
/// the `_packed` family and when to prefer the plain version.
#[inline(always)]
pub fn decode_bool_packed(buf: &mut impl Buf) -> Result<bool, DecodeError> {
    let v = crate::encoding::decode_varint_packed(buf)?;
    Ok(v != 0)
}

// ---------------------------------------------------------------------------
// Bulk packed decode — varint types
// ---------------------------------------------------------------------------

/// Stamp a bulk packed-payload extender over a varint-family element type.
macro_rules! extend_packed_varint_fn {
    ($(#[$doc:meta])* $name:ident, $ty:ty, $decode_one:ident, $conv:expr) => {
        $(#[$doc])*
        ///
        /// Requires the payload's final byte to have its continuation bit
        /// clear (true of every well-formed packed payload); payloads that
        /// violate it fall back to the per-element decoder so truncated
        /// trailing elements keep their exact error and partial-extension
        /// behavior.
        ///
        /// `reserve` is the caller's pre-allocation hint: generated view
        /// code passes the exact count from
        /// [`crate::encoding::count_varints`], generated owned code passes
        /// the payload byte length (an upper bound) — each path keeps the
        /// allocation policy it had with the per-element loop.
        #[inline]
        pub fn $name(payload: &[u8], out: &mut Vec<$ty>, reserve: usize) -> Result<(), DecodeError> {
            out.reserve(reserve);
            match payload.last() {
                None => Ok(()),
                Some(&last) if last < 0x80 => {
                    crate::encoding::for_each_packed_varint(payload, |v| out.push($conv(v)))
                }
                Some(_) => {
                    // Unterminated trailing element: per-element loop for
                    // exact error parity.
                    let mut cur = payload;
                    while !cur.is_empty() {
                        out.push($decode_one(&mut cur)?);
                    }
                    Ok(())
                }
            }
        }
    };
}

extend_packed_varint_fn!(
    /// Decode an entire packed `int32` payload into `out` in one pass.
    extend_packed_int32, i32, decode_int32, |v| v as i32
);
extend_packed_varint_fn!(
    /// Decode an entire packed `int64` payload into `out` in one pass.
    extend_packed_int64, i64, decode_int64, |v| v as i64
);
extend_packed_varint_fn!(
    /// Decode an entire packed `uint32` payload into `out` in one pass.
    extend_packed_uint32, u32, decode_uint32, |v| v as u32
);
extend_packed_varint_fn!(
    /// Decode an entire packed `uint64` payload into `out` in one pass.
    extend_packed_uint64, u64, decode_uint64, |v| v
);
extend_packed_varint_fn!(
    /// Decode an entire packed `sint32` payload into `out` in one pass.
    extend_packed_sint32, i32, decode_sint32, |v| zigzag_decode_i32(v as u32)
);
extend_packed_varint_fn!(
    /// Decode an entire packed `sint64` payload into `out` in one pass.
    extend_packed_sint64, i64, decode_sint64, zigzag_decode_i64
);
extend_packed_varint_fn!(
    /// Decode an entire packed `bool` payload into `out` in one pass.
    extend_packed_bool, bool, decode_bool, |v| v != 0
);

// ---------------------------------------------------------------------------
// Encoded size helpers — varint types
// ---------------------------------------------------------------------------

/// Encoded length of an `int32` value in bytes.
///
/// Negative values sign-extend to 64 bits and always produce a 10-byte varint.
#[inline]
pub fn int32_encoded_len(value: i32) -> usize {
    varint_len(value as i64 as u64)
}

/// Encoded length of an `int64` value in bytes.
#[inline]
pub fn int64_encoded_len(value: i64) -> usize {
    varint_len(value as u64)
}

/// Encoded length of a `uint32` value in bytes.
#[inline]
pub fn uint32_encoded_len(value: u32) -> usize {
    varint_len(value as u64)
}

/// Encoded length of a `uint64` value in bytes.
#[inline]
pub fn uint64_encoded_len(value: u64) -> usize {
    varint_len(value)
}

/// Encoded length of a `sint32` value in bytes.
#[inline]
pub fn sint32_encoded_len(value: i32) -> usize {
    varint_len(zigzag_encode_i32(value) as u64)
}

/// Encoded length of a `sint64` value in bytes.
#[inline]
pub fn sint64_encoded_len(value: i64) -> usize {
    varint_len(zigzag_encode_i64(value))
}

/// Encoded size of a `bool` value: always 1 byte.
pub const BOOL_ENCODED_LEN: usize = 1;

// ---------------------------------------------------------------------------
// Fixed-width 32-bit types (wire type 5)
// ---------------------------------------------------------------------------

/// Encode a `float` value as 4 bytes little-endian (wire type 5).
#[inline]
pub fn encode_float(value: f32, buf: &mut impl EncodeSink) {
    buf.put_f32_le(value);
}

/// Decode a `float` value from 4 bytes little-endian.
#[inline]
pub fn decode_float(buf: &mut impl Buf) -> Result<f32, DecodeError> {
    if buf.remaining() < 4 {
        return Err(DecodeError::UnexpectedEof);
    }
    Ok(buf.get_f32_le())
}

/// Encode a `fixed32` value as 4 bytes little-endian (wire type 5).
#[inline]
pub fn encode_fixed32(value: u32, buf: &mut impl EncodeSink) {
    buf.put_u32_le(value);
}

/// Decode a `fixed32` value from 4 bytes little-endian.
#[inline]
pub fn decode_fixed32(buf: &mut impl Buf) -> Result<u32, DecodeError> {
    if buf.remaining() < 4 {
        return Err(DecodeError::UnexpectedEof);
    }
    Ok(buf.get_u32_le())
}

/// Encode an `sfixed32` value as 4 bytes little-endian (wire type 5).
///
/// `sfixed32` is a signed 32-bit integer stored as its two's complement
/// representation in little-endian order — identical bit pattern to `fixed32`.
#[inline]
pub fn encode_sfixed32(value: i32, buf: &mut impl EncodeSink) {
    buf.put_i32_le(value);
}

/// Decode an `sfixed32` value from 4 bytes little-endian.
#[inline]
pub fn decode_sfixed32(buf: &mut impl Buf) -> Result<i32, DecodeError> {
    if buf.remaining() < 4 {
        return Err(DecodeError::UnexpectedEof);
    }
    Ok(buf.get_i32_le())
}

// ---------------------------------------------------------------------------
// Fixed-width 64-bit types (wire type 1)
// ---------------------------------------------------------------------------

/// Encode a `double` value as 8 bytes little-endian (wire type 1).
#[inline]
pub fn encode_double(value: f64, buf: &mut impl EncodeSink) {
    buf.put_f64_le(value);
}

/// Decode a `double` value from 8 bytes little-endian.
#[inline]
pub fn decode_double(buf: &mut impl Buf) -> Result<f64, DecodeError> {
    if buf.remaining() < 8 {
        return Err(DecodeError::UnexpectedEof);
    }
    Ok(buf.get_f64_le())
}

/// Encode a `fixed64` value as 8 bytes little-endian (wire type 1).
#[inline]
pub fn encode_fixed64(value: u64, buf: &mut impl EncodeSink) {
    buf.put_u64_le(value);
}

/// Decode a `fixed64` value from 8 bytes little-endian.
#[inline]
pub fn decode_fixed64(buf: &mut impl Buf) -> Result<u64, DecodeError> {
    if buf.remaining() < 8 {
        return Err(DecodeError::UnexpectedEof);
    }
    Ok(buf.get_u64_le())
}

/// Encode an `sfixed64` value as 8 bytes little-endian (wire type 1).
///
/// `sfixed64` is a signed 64-bit integer stored as its two's complement
/// representation in little-endian order — identical bit pattern to `fixed64`.
#[inline]
pub fn encode_sfixed64(value: i64, buf: &mut impl EncodeSink) {
    buf.put_i64_le(value);
}

/// Decode an `sfixed64` value from 8 bytes little-endian.
#[inline]
pub fn decode_sfixed64(buf: &mut impl Buf) -> Result<i64, DecodeError> {
    if buf.remaining() < 8 {
        return Err(DecodeError::UnexpectedEof);
    }
    Ok(buf.get_i64_le())
}

// ---------------------------------------------------------------------------
// Bulk packed decode — fixed-width types
// ---------------------------------------------------------------------------

/// Stamp a bulk packed-payload extender over a fixed-width element type.
macro_rules! extend_packed_fixed_fn {
    ($(#[$doc:meta])* $name:ident, $ty:ty, $width:expr) => {
        $(#[$doc])*
        ///
        /// The payload length is validated against the element width up
        /// front, so a malformed payload fails with [`DecodeError::UnexpectedEof`]
        /// — the same error the per-element loop produces at the trailing
        /// partial element — and leaves `out` unmodified rather than
        /// partially extended.
        ///
        /// `from_le_bytes` over [`slice::chunks_exact`] is endian-correct on
        /// every target and compiles to a bulk copy on little-endian ones,
        /// which is where the win over the per-element loop comes from: one
        /// bounds regime for the whole payload instead of a remaining-bytes
        /// check per element.
        #[inline]
        pub fn $name(payload: &[u8], out: &mut Vec<$ty>) -> Result<(), DecodeError> {
            if payload.len() % $width != 0 {
                return Err(DecodeError::UnexpectedEof);
            }
            out.reserve(payload.len() / $width);
            out.extend(payload.chunks_exact($width).map(|chunk| {
                <$ty>::from_le_bytes(chunk.try_into().expect("chunks_exact yields width-sized chunks"))
            }));
            Ok(())
        }
    };
}

extend_packed_fixed_fn!(
    /// Decode an entire packed `float` payload into `out` in one pass.
    extend_packed_float, f32, 4
);
extend_packed_fixed_fn!(
    /// Decode an entire packed `fixed32` payload into `out` in one pass.
    extend_packed_fixed32, u32, 4
);
extend_packed_fixed_fn!(
    /// Decode an entire packed `sfixed32` payload into `out` in one pass.
    extend_packed_sfixed32, i32, 4
);
extend_packed_fixed_fn!(
    /// Decode an entire packed `double` payload into `out` in one pass.
    extend_packed_double, f64, 8
);
extend_packed_fixed_fn!(
    /// Decode an entire packed `fixed64` payload into `out` in one pass.
    extend_packed_fixed64, u64, 8
);
extend_packed_fixed_fn!(
    /// Decode an entire packed `sfixed64` payload into `out` in one pass.
    extend_packed_sfixed64, i64, 8
);

// ---------------------------------------------------------------------------
// Encoded size helpers (fixed-width types are constant-size)
// ---------------------------------------------------------------------------

/// Encoded size of a `float`, `fixed32`, or `sfixed32` value: always 4 bytes.
pub const FIXED32_ENCODED_LEN: usize = 4;

/// Encoded size of a `double`, `fixed64`, or `sfixed64` value: always 8 bytes.
pub const FIXED64_ENCODED_LEN: usize = 8;

// ---------------------------------------------------------------------------
// Fused tag + payload field writers
// ---------------------------------------------------------------------------
//
// Generated `write_to` bodies pair every payload write with a tag write.
// These helpers fuse the two so each field arm is one call; the presence
// check (`if !x.is_empty()`, `if let Some(v)`, …) stays in generated code
// where the per-field semantics are visible. They are `#[inline(always)]`
// shims over the `Tag::encode` + `encode_*` primitives: with the field number a
// literal at every call site, forced inlining lets the optimizer const-fold the
// tag to constant byte store(s) — recovering the codegen the pre-fusion
// two-statement expansion produced. The fold relies on `Tag::encode` /
// `encode_varint` continuing to inline at constant input. Plain `#[inline]` was
// not sufficient: the inliner declined it for the larger string/bytes variants,
// silently reintroducing a per-call runtime tag varint (~6-9% on encode-heavy
// paths). They are shared by owned and view `write_to` impls (duck-typed:
// `&String` / `&str` and `&Vec<u8>` / `&[u8]` both coerce to the borrowed
// parameter).

/// Stamp a fused `put_<type>_field` writer over an existing `encode_<type>`.
macro_rules! put_field_fn {
    ($(#[$doc:meta])* $name:ident, $value:ty, $wire:expr, $encode:ident) => {
        $(#[$doc])*
        ///
        #[doc = concat!(
            "Fused tag+payload sibling of [`", stringify!($encode), "`]; ",
            "exists so generated `write_to` bodies are one call per field."
        )]
        // `#[inline(always)]`, applied uniformly by the macro. It is load-bearing
        // for the larger string/bytes variants — the inliner declined the plain
        // `#[inline]` hint there, leaving `field_number` a runtime arg that
        // re-encodes the tag varint per call — and harmless for the small scalar
        // variants (already inlined). With the field number a literal at the call
        // site, inlining const-folds the tag to constant byte store(s): one byte
        // for field numbers 1-15, a few for larger numbers.
        #[inline(always)]
        pub fn $name(field_number: u32, value: $value, buf: &mut impl EncodeSink) {
            Tag::new(field_number, $wire).encode(buf);
            $encode(value, buf);
        }
    };
}

put_field_fn!(
    /// Write a tagged `int32` field (tag + varint payload).
    put_int32_field, i32, WireType::Varint, encode_int32
);
put_field_fn!(
    /// Write a tagged `int64` field (tag + varint payload).
    put_int64_field, i64, WireType::Varint, encode_int64
);
put_field_fn!(
    /// Write a tagged `uint32` field (tag + varint payload).
    put_uint32_field, u32, WireType::Varint, encode_uint32
);
put_field_fn!(
    /// Write a tagged `uint64` field (tag + varint payload).
    put_uint64_field, u64, WireType::Varint, encode_uint64
);
put_field_fn!(
    /// Write a tagged `sint32` field (tag + zigzag varint payload).
    put_sint32_field, i32, WireType::Varint, encode_sint32
);
put_field_fn!(
    /// Write a tagged `sint64` field (tag + zigzag varint payload).
    put_sint64_field, i64, WireType::Varint, encode_sint64
);
put_field_fn!(
    /// Write a tagged `bool` field (tag + one-byte payload).
    put_bool_field, bool, WireType::Varint, encode_bool
);
put_field_fn!(
    /// Write a tagged `fixed32` field (tag + 4-byte payload).
    put_fixed32_field, u32, WireType::Fixed32, encode_fixed32
);
put_field_fn!(
    /// Write a tagged `fixed64` field (tag + 8-byte payload).
    put_fixed64_field, u64, WireType::Fixed64, encode_fixed64
);
put_field_fn!(
    /// Write a tagged `sfixed32` field (tag + 4-byte payload).
    put_sfixed32_field, i32, WireType::Fixed32, encode_sfixed32
);
put_field_fn!(
    /// Write a tagged `sfixed64` field (tag + 8-byte payload).
    put_sfixed64_field, i64, WireType::Fixed64, encode_sfixed64
);
put_field_fn!(
    /// Write a tagged `float` field (tag + 4-byte payload).
    put_float_field, f32, WireType::Fixed32, encode_float
);
put_field_fn!(
    /// Write a tagged `double` field (tag + 8-byte payload).
    put_double_field, f64, WireType::Fixed64, encode_double
);
put_field_fn!(
    /// Write a tagged `string` field (tag + length-prefixed UTF-8 payload).
    put_string_field, &str, WireType::LengthDelimited, encode_string
);
put_field_fn!(
    /// Write a tagged `bytes` field (tag + length-prefixed payload).
    put_bytes_field, &[u8], WireType::LengthDelimited, encode_bytes
);

/// A value a `bytes` field can encode from: every [`ProtoBytes`]
/// representation, plus the borrowed `&[u8]` that view types carry.
///
/// This exists so [`put_shared_bytes_field`] can serve the duck-typed
/// `write_to` bodies codegen shares between owned messages and views. The
/// borrowed form has no owned handle to share ([`as_shared`](Self::as_shared)
/// is `None`); a [`Rope`](crate::Rope) sink can still capture it zero-copy
/// through its backing-buffer containment check.
pub trait AsSharedBytes {
    /// The value's bytes.
    fn as_bytes_slice(&self) -> &[u8];

    /// A reference-counted handle to exactly the bytes of
    /// [`as_bytes_slice`](Self::as_bytes_slice), when one exists.
    #[inline]
    fn as_shared(&self) -> Option<Bytes> {
        None
    }
}

impl<B: ProtoBytes> AsSharedBytes for B {
    #[inline]
    fn as_bytes_slice(&self) -> &[u8] {
        self.as_ref()
    }

    #[inline]
    fn as_shared(&self) -> Option<Bytes> {
        ProtoBytes::as_shared(self)
    }
}

// View `bytes` fields are `&'a [u8]`. No overlap with the blanket impl:
// `&[u8]` does not implement `ProtoBytes`, and never can — `ProtoBytes`
// requires `From<Vec<u8>>`, and `impl From<Vec<u8>> for &[u8]` is
// orphan-forbidden for every crate (all three types/traits are foreign to
// any crate that would try), so the disjointness is permanent.
impl AsSharedBytes for &[u8] {
    #[inline]
    fn as_bytes_slice(&self) -> &[u8] {
        self
    }
}

/// Write a tagged `bytes` field, splicing the payload into segmented sinks
/// by reference count when the value can produce a [`Bytes`] handle.
///
/// Generated `write_to` bodies use this for every `bytes` field. The
/// zero-copy attempt runs only when the sink declares
/// [`IS_SEGMENTED`](EncodeSink::IS_SEGMENTED) — for contiguous sinks
/// (`Vec<u8>`, `BytesMut`, every other `BufMut`) the constant is `false`,
/// the branch const-folds away, and the payload is copied exactly as
/// [`put_bytes_field`] would, with no refcount traffic. Into a
/// [`Rope`](crate::Rope), `bytes::Bytes` fields (and custom [`ProtoBytes`]
/// representations implementing `as_shared`) become refcount-shared
/// segments; `Vec<u8>` and view `&[u8]` values fall back to
/// [`EncodeSink::put_slice`], where the rope's backing-buffer capture can
/// still apply.
#[inline(always)]
pub fn put_shared_bytes_field<B: AsSharedBytes, S: EncodeSink>(
    field_number: u32,
    value: &B,
    buf: &mut S,
) {
    Tag::new(field_number, WireType::LengthDelimited).encode(buf);
    encode_shared_bytes(value, buf);
}

/// Encode a length-delimited `bytes` value (varint length prefix + payload,
/// no tag), splicing the payload into segmented sinks by reference count
/// when the value can produce a [`Bytes`] handle.
///
/// The tagless sibling of [`put_shared_bytes_field`] and the shared-aware
/// counterpart of [`encode_bytes`]; map value codecs use it directly (the
/// map entry writes the value tag itself).
#[inline(always)]
pub fn encode_shared_bytes<B: AsSharedBytes, S: EncodeSink>(value: &B, buf: &mut S) {
    let slice = value.as_bytes_slice();
    encode_varint(slice.len() as u64, buf);
    if S::IS_SEGMENTED {
        if let Some(shared) = value.as_shared() {
            debug_assert_eq!(
                shared.len(),
                slice.len(),
                "as_shared must view exactly as_bytes_slice's bytes"
            );
            buf.put_shared(shared);
            return;
        }
    }
    buf.put_slice(slice);
}

/// Write a length-delimited field header: tag + payload-length varint.
///
/// Used for sub-message fields (the payload follows via `write_to`, its
/// length coming from the [`SizeCache`](crate::SizeCache)) and for packed
/// repeated fields (the payload loop follows).
///
/// The arguments are `(field_number, len)` — both plain integers, so
/// transposing them can compile (integer literals infer either width) but
/// emits a structurally-valid-but-wrong header.
///
/// `len` is `u64`, like all size arithmetic feeding the encode path;
/// callers holding a `u32` (e.g. from
/// [`SizeCache::consume_next`](crate::SizeCache::consume_next)) widen with
/// `u64::from`.
#[inline(always)]
pub fn put_len_delimited_header(field_number: u32, len: u64, buf: &mut impl EncodeSink) {
    Tag::new(field_number, WireType::LengthDelimited).encode(buf);
    encode_varint(len, buf);
}

/// Write a group field's `StartGroup` tag.
#[inline(always)]
pub fn put_group_start(field_number: u32, buf: &mut impl EncodeSink) {
    Tag::new(field_number, WireType::StartGroup).encode(buf);
}

/// Write a group field's `EndGroup` tag.
#[inline(always)]
pub fn put_group_end(field_number: u32, buf: &mut impl EncodeSink) {
    Tag::new(field_number, WireType::EndGroup).encode(buf);
}

// ---------------------------------------------------------------------------
// Length-delimited types (wire type 2): string and bytes
// ---------------------------------------------------------------------------

/// Encode a `string` value as a varint length prefix followed by UTF-8 bytes
/// (wire type 2).
#[inline]
pub fn encode_string(value: &str, buf: &mut impl EncodeSink) {
    encode_varint(value.len() as u64, buf);
    buf.put_slice(value.as_bytes());
}

/// Append exactly `len` bytes from `buf` to `dst`, chunk by chunk, publishing
/// them (extending `dst.len()`) only once every byte has been written.
///
/// This is `Buf::copy_to_slice` into `dst`'s spare capacity, without the
/// zero-fill a `resize` would cost and without ever letting `dst`'s length
/// cover memory this call did not initialise: `chunk()` / `advance()` are safe,
/// user-implementable methods, so if one of them unwinds part-way through, or
/// `chunk()` runs dry before `len` bytes have been copied (a `Buf` whose
/// `remaining()` over-reports), the bytes already written are simply spare
/// capacity again. The caller must have checked `buf.remaining() >= len`.
///
/// # Panics
///
/// If `buf.chunk()` returns an empty slice before `len` bytes have been copied.
/// The stock `copy_to_slice` spins forever on such a `Buf`; this one names it.
#[inline]
fn copy_into_spare(buf: &mut impl Buf, dst: &mut Vec<u8>, len: usize) {
    dst.reserve(len);
    let start = dst.len();
    let spare = &mut dst.spare_capacity_mut()[..len];
    let mut written = 0;
    while written < len {
        let chunk = buf.chunk();
        let n = chunk.len().min(len - written);
        assert!(
            n > 0,
            "Buf::chunk returned an empty slice with {} bytes still to read",
            len - written
        );
        // SAFETY: `MaybeUninit<u8>` has the same layout as `u8`, and the
        // destination `spare[written..written + n]` lies within the `len`
        // reserved slots (`written + n <= len` by the `min` above), so the
        // write is in bounds. It cannot overlap `chunk`: `dst` is a `&mut
        // Vec` and therefore uniquely borrowed for this call, while `chunk`
        // is borrowed from `buf`.
        unsafe {
            core::ptr::copy_nonoverlapping(
                chunk.as_ptr(),
                spare.as_mut_ptr().add(written).cast::<u8>(),
                n,
            );
        }
        buf.advance(n);
        written += n;
    }
    // SAFETY: the loop exits only with `written == len`, so `dst[start..start
    // + len]` was fully initialised above and `start + len <= dst.capacity()`
    // by the `reserve`. Every early exit (a panic in `chunk`/`advance`, or the
    // assertion) leaves `dst.len() == start`.
    unsafe { dst.set_len(start + len) };
}

/// Decode a `string` value: read a varint length prefix, then that many bytes,
/// and validate that the bytes are valid UTF-8.
///
/// # Errors
///
/// - [`DecodeError::UnexpectedEof`] if the buffer has fewer bytes than the
///   declared length.
/// - [`DecodeError::MessageTooLarge`] if the declared length overflows `usize`.
/// - [`DecodeError::InvalidUtf8`] if the bytes are not valid UTF-8.
///
/// # Panics
///
/// If `buf.chunk()` returns an empty slice before `buf.remaining()` bytes have
/// been read — a `Buf` that violates its own contract.
#[inline]
pub fn decode_string(buf: &mut impl Buf) -> Result<String, DecodeError> {
    let len = decode_varint(buf)?;
    let len = usize::try_from(len).map_err(|_| DecodeError::MessageTooLarge)?;
    if buf.remaining() < len {
        return Err(DecodeError::UnexpectedEof);
    }
    let chunk = buf.chunk();
    if chunk.len() >= len {
        // Field is contiguous in the source: validate against the source
        // chunk, then own. `validate_str_in` itself checks
        // `chunk.len() >= len + SLACK` and takes the slack-buffer fast path
        // when satisfied (the common case — the chunk continues past this
        // field whenever more wire data follows), else the safe path. Advance
        // the cursor regardless of validity, matching the
        // consume-before-validate behaviour below.
        //
        // SAFETY: `chunk.len() >= len` was just checked.
        let r = unsafe { validate_str_in(chunk, len) }.map(alloc::borrow::ToOwned::to_owned);
        buf.advance(len);
        return r;
    }
    // Non-contiguous: own first (the source has no single slice to validate
    // against), then validate the owned bytes via the safe path.
    let mut bytes = Vec::with_capacity(len);
    copy_into_spare(buf, &mut bytes, len);
    validate_str(&bytes)?;
    // SAFETY: `validate_str` just confirmed `bytes` is well-formed UTF-8.
    Ok(unsafe { String::from_utf8_unchecked(bytes) })
}

/// Merge a length-delimited string into an existing `String`, reusing its
/// heap allocation when possible.
///
/// Reads a varint length prefix, then that many bytes from `buf`, validates
/// UTF-8, and replaces the contents of `value` without deallocating its
/// backing buffer (provided the existing capacity is sufficient).
///
/// # Errors
///
/// - [`DecodeError::UnexpectedEof`] if the buffer has fewer bytes than the
///   declared length.
/// - [`DecodeError::MessageTooLarge`] if the declared length overflows `usize`.
/// - [`DecodeError::InvalidUtf8`] if the bytes are not valid UTF-8.
///
/// # Panics
///
/// If `buf.chunk()` returns an empty slice before `buf.remaining()` bytes have
/// been read — a `Buf` that violates its own contract. `value` is left empty.
#[inline]
pub fn merge_string(value: &mut String, buf: &mut impl Buf) -> Result<(), DecodeError> {
    let len = decode_varint(buf)?;
    let len = usize::try_from(len).map_err(|_| DecodeError::MessageTooLarge)?;
    if buf.remaining() < len {
        return Err(DecodeError::UnexpectedEof);
    }
    let chunk = buf.chunk();
    if chunk.len() >= len {
        // Field is contiguous in the source: validate against the source
        // chunk, then copy into `value` reusing its allocation.
        // `validate_str_in` itself checks `chunk.len() >= len + SLACK` and
        // takes the slack-buffer fast path when satisfied, else the safe
        // path. Advance the cursor regardless of validity.
        //
        // SAFETY: `chunk.len() >= len` was just checked.
        let r: Result<(), DecodeError> = match unsafe { validate_str_in(chunk, len) } {
            Ok(s) => {
                value.clear();
                value.push_str(s);
                Ok(())
            }
            Err(e) => {
                value.clear(); // leave in a valid (empty) state on error
                Err(e)
            }
        };
        buf.advance(len);
        return r;
    }
    // Non-contiguous: own first into `value`'s buffer, then validate via the
    // safe path.
    //
    // SAFETY: `as_mut_vec` requires that the vec contains valid UTF-8 when
    // the String is next used as a string. It is cleared (trivially valid)
    // before the copy and stays empty if the copy unwinds; we validate UTF-8
    // below before returning Ok, and clear the vec on validation failure.
    let vec = unsafe { value.as_mut_vec() };
    vec.clear();
    copy_into_spare(buf, vec, len);
    // Validate UTF-8 on the new content.
    if validate_str(vec).is_err() {
        vec.clear(); // leave in a valid state on error
        return Err(DecodeError::InvalidUtf8);
    }
    Ok(())
}

/// The raw, length-delimited payload of a `string` or `bytes` field, handed to
/// [`ProtoString::from_wire`] / [`ProtoBytes::from_wire`] so a representation can
/// construct itself directly from the wire — validating (or skipping validation)
/// and choosing borrow-vs-own on its own terms.
///
/// By default the decoder hands over a borrowed payload when the field's
/// bytes are contiguous in the current input chunk (the common case for slice-
/// and `Bytes`-backed sources) and an owned [`Bytes`] otherwise (e.g. a field
/// straddling a `Chain` boundary). The exception is a [`ProtoBytes`] type that
/// sets [`PREFERS_OWNED_PAYLOAD`](ProtoBytes::PREFERS_OWNED_PAYLOAD):
/// the default [`ProtoBytes::decode_length_delimited`] hands it an owned
/// payload for every `bytes` field. A
/// representation validates-and-borrows with [`to_str`](Self::to_str), reads
/// the raw bytes with [`as_slice`](Self::as_slice) (always zero-copy), or takes
/// ownership with [`into_bytes`](Self::into_bytes) (zero-copy only for an owned
/// payload).
///
/// Opaque so that a borrowed payload can carry the surrounding wire-buffer tail
/// for the slack-aware UTF-8 validator without exposing it to consumers; use the
/// accessors above and the [`borrowed`](Self::borrowed) / [`owned`](Self::owned)
/// constructors.
#[derive(Clone)]
pub struct WirePayload<'a>(WirePayloadRepr<'a>);

impl core::fmt::Debug for WirePayload<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // Print only the field bytes, never the surrounding tail (which for a
        // decoder-constructed payload is subsequent fields' wire bytes).
        f.debug_struct("WirePayload")
            .field("bytes", &self.as_slice())
            .field("owned", &self.is_owned())
            .finish()
    }
}

#[derive(Clone)]
enum WirePayloadRepr<'a> {
    /// `chunk[..len]` is the field; `chunk[len..]` is the surrounding
    /// wire-buffer tail (empty when constructed via `WirePayload::borrowed`).
    /// Invariant: `len <= chunk.len()`.
    Borrowed {
        chunk: &'a [u8],
        len: usize,
    },
    Owned(Bytes),
}

impl<'a> WirePayload<'a> {
    /// A payload borrowing exactly `field` (no surrounding wire buffer).
    ///
    /// Tests and hand-built payloads use this; the decoder uses an internal
    /// constructor that also carries the surrounding tail so
    /// [`to_str`](Self::to_str) can take the slack-aware fast path.
    #[inline]
    #[must_use]
    pub const fn borrowed(field: &'a [u8]) -> Self {
        Self(WirePayloadRepr::Borrowed {
            chunk: field,
            len: field.len(),
        })
    }

    /// A payload owning `bytes`.
    #[inline]
    #[must_use]
    pub const fn owned(bytes: Bytes) -> Self {
        Self(WirePayloadRepr::Owned(bytes))
    }

    /// `chunk[..len]` is the field; `chunk[len..]` is readable tail. The caller
    /// has established `len <= chunk.len()` (the EOF check before every call).
    #[inline]
    pub(crate) fn borrowed_in(chunk: &'a [u8], len: usize) -> Self {
        debug_assert!(len <= chunk.len());
        Self(WirePayloadRepr::Borrowed { chunk, len })
    }

    /// Borrow the field's bytes (zero-copy in both variants).
    #[inline]
    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        match &self.0 {
            WirePayloadRepr::Borrowed { chunk, len } => &chunk[..*len],
            WirePayloadRepr::Owned(b) => b,
        }
    }

    /// Field length in bytes.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        match &self.0 {
            WirePayloadRepr::Borrowed { len, .. } => *len,
            WirePayloadRepr::Owned(b) => b.len(),
        }
    }

    /// Whether the field is empty.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether this payload owns its bytes (and so [`into_bytes`](Self::into_bytes)
    /// is zero-copy). A `from_wire` impl that wants the [`Bytes`] only when it's
    /// free can branch on this and fall back to [`as_slice`](Self::as_slice)
    /// otherwise.
    #[inline]
    #[must_use]
    pub fn is_owned(&self) -> bool {
        matches!(self.0, WirePayloadRepr::Owned(_))
    }

    /// Borrow the payload as a `&str` if it is valid UTF-8.
    ///
    /// Convenience for [`ProtoString::from_wire`] implementations; uses
    /// buffa's UTF-8 validator (so it picks up the `fast-utf8` feature when
    /// enabled) and returns the same [`DecodeError::InvalidUtf8`] the
    /// built-in `String` representation would. For a borrowed payload that
    /// carries surrounding wire-buffer tail (the decoder's common case) this
    /// reaches the slack-aware fast path; the `borrowed`/`owned` constructors
    /// have no tail, so they take the plain validator.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError::InvalidUtf8`] if the bytes are not valid UTF-8.
    #[inline]
    #[must_use = "the validated `&str` is the only way to use the payload as a string"]
    pub fn to_str(&self) -> Result<&str, DecodeError> {
        match &self.0 {
            // SAFETY: the `Borrowed` invariant is `len <= chunk.len()`,
            // satisfying `validate_str_in`'s precondition. Established at
            // `borrowed_in` (debug-asserted) by the decoder's preceding EOF
            // check, and at `borrowed` by `len = field.len()`.
            WirePayloadRepr::Borrowed { chunk, len } => unsafe { validate_str_in(chunk, *len) },
            WirePayloadRepr::Owned(b) => validate_str(b),
        }
    }

    /// Take ownership of the field's bytes as [`Bytes`].
    ///
    /// Zero-copy for an owned payload; a borrowed payload is copied. A
    /// [`ProtoBytes`] type that keeps this `Bytes` sets
    /// [`PREFERS_OWNED_PAYLOAD`](ProtoBytes::PREFERS_OWNED_PAYLOAD), so that
    /// the decoder hands it an owned payload. With the const at `false`, every
    /// contiguous field is copied here.
    #[inline]
    #[must_use]
    pub fn into_bytes(self) -> Bytes {
        match self.0 {
            WirePayloadRepr::Borrowed { chunk, len } => Bytes::copy_from_slice(&chunk[..len]),
            WirePayloadRepr::Owned(b) => b,
        }
    }
}

/// Decode a length prefix and check it against the bytes left in `buf`.
///
/// # Errors
///
/// - [`DecodeError::UnexpectedEof`] if the buffer is shorter than the declared
///   length.
/// - [`DecodeError::MessageTooLarge`] if the declared length overflows `usize`.
#[inline]
fn read_payload_len(buf: &mut impl Buf) -> Result<usize, DecodeError> {
    let len = decode_varint(buf)?;
    let len = usize::try_from(len).map_err(|_| DecodeError::MessageTooLarge)?;
    if buf.remaining() < len {
        return Err(DecodeError::UnexpectedEof);
    }
    Ok(len)
}

/// Pass the whole field bounded by `payload` to `f`, consuming it on success.
///
/// When `prefer_owned` is false, the payload is `Borrowed` if the whole field
/// is contiguous in the current chunk (zero-copy), and `Owned` otherwise. When
/// it is true, the payload is always `Owned`. An `Owned` payload comes from
/// [`Buf::copy_to_bytes`], which shares the allocation of a `Bytes` input. `f`
/// returns an owned value, so its borrow of `payload` ends with the call.
///
/// Consumption goes through the window even when conversion fails. A hook
/// catching that error must never inherit a stale limit over the next field.
#[inline]
fn read_bounded_payload<B: Buf, R>(
    payload: &mut FieldPayload<B>,
    prefer_owned: bool,
    f: impl FnOnce(WirePayload<'_>) -> Result<R, DecodeError>,
) -> Result<R, DecodeError> {
    let len = payload.remaining();
    let chunk = payload.inner.get_ref().chunk();
    if chunk.len() >= len && !prefer_owned {
        // Whole field is contiguous: hand over a borrowed payload carrying the
        // full remaining chunk (so `to_str` can take the slack-aware path).
        let r = f(WirePayload::borrowed_in(chunk, len))?;
        // On a borrowed conversion error the field remains unread. Advance
        // through the window only after success, preserving that behavior.
        payload.advance(len);
        Ok(r)
    } else {
        // The field spans chunks, or the caller prefers an owned payload. An
        // empty field gets a fresh `Bytes`: splitting zero bytes off the end
        // of a `Bytes` input returns a handle that keeps the input allocated.
        let bytes = if len == 0 {
            Bytes::new()
        } else {
            // Update the window before calling fallible representation code.
            // Reading the underlying buffer directly would leave a stale
            // limit exposing the next field if conversion returned an error.
            payload.copy_to_bytes(len)
        };
        f(WirePayload::owned(bytes))
    }
}

/// Read a field's length prefix, then hand exactly that many bytes to
/// `decode`. Bytes `decode` leaves unread are skipped, so `buf` always ends
/// after the field on success.
///
/// The field must end before the last `message_end` bytes of `buf`, which
/// belong to whatever follows the enclosing message; this is checked before
/// `decode` runs, so `decode` never sees them.
#[inline]
fn decode_length_delimited_with<T, B: Buf>(
    buf: &mut B,
    message_end: usize,
    decode: impl FnOnce(&mut FieldPayload<&mut B>) -> Result<T, DecodeError>,
) -> Result<T, DecodeError> {
    let len = read_payload_len(buf)?;
    // As `DecodeContext::check_len`.
    let available = buf
        .remaining()
        .checked_sub(message_end)
        .ok_or(DecodeError::UnexpectedEof)?;
    if len > available {
        return Err(DecodeError::UnexpectedEof);
    }
    let mut payload = FieldPayload::new(buf, len);
    let value = decode(&mut payload)?;
    let unread = payload.remaining();
    payload.advance(unread);
    Ok(value)
}

/// Compute the encoded byte count of a `string` value (varint length prefix +
/// UTF-8 byte count), excluding the field tag.
#[inline]
pub fn string_encoded_len(value: &str) -> usize {
    let len = value.len();
    varint_len(len as u64) + len
}

/// The bound generated code places on the Rust type used for a proto `string`
/// field.
///
/// buffa implements it for the default [`String`]. Select another representation
/// with `buffa_build`'s `string_type` / `string_type_custom`. There is
/// intentionally **no blanket impl**, and a foreign type cannot implement this
/// trait (orphan rule) — wrap it in a local newtype that implements the trait;
/// see `examples/custom-types` in the buffa repository for the canonical
/// template (and `buffa-smolstr` in the same repository for a self-contained
/// `smol_str` newtype).
///
/// The bounds are exactly what generated code requires of a string field:
///
/// - `from_wire` (the required method, below) — the binary decode constructor.
/// - `Clone + PartialEq + Default + Debug` — for the `#[derive(...)]` and the
///   hand-written `Debug` impl on message structs, and for `clear()` (which
///   resets the field to [`Default`] rather than relying on a `String`-specific
///   `clear`, since a substituted type may be immutable).
/// - `Send + Sync` — so a message owning such a field stays `Send + Sync`;
///   without this bound an exotic string type could silently make every
///   containing message thread-unsafe.
/// - `Deref<Target = str>` and [`AsRef<str>`] — generated code borrows the field
///   as `&str` by plain reference coercion (`&self.field` where
///   [`encode_string`] / [`string_encoded_len`] expect `&str`), so the
///   representation must `Deref` to `str`; `AsRef<str>` is also required for the
///   call sites that ask for it explicitly.
/// - `From<String>` — constructs fields from owned JSON strings, text-format
///   parsing, and proto2 defaults.
/// - [`copy_from_str`](ProtoString::copy_from_str) — copies borrowed JSON
///   strings in non-optional singular fields, and the text of string view
///   fields of custom representations, into owned storage. Binary decoding uses
///   [`decode_length_delimited`](ProtoString::decode_length_delimited), whose
///   default calls [`from_wire`](ProtoString::from_wire).
///
/// For the default `String` representation every conversion is the identity, so
/// the generic path costs nothing relative to the specialized one.
///
/// # Contract
///
/// The bounds are structural and cannot capture these invariants; an
/// implementation must uphold them:
///
/// - `Default` is the empty string — generated `clear()` resets to
///   `Default::default()` and implicit-presence encoding skips empty values, so
///   a non-empty `Default` silently drops or corrupts cleared fields.
/// - `Deref`, `AsRef`, and the constructors observe the same content — encoding
///   borrows via `Deref` / `AsRef` and the view / reflect paths read the same
///   way; if they disagree, a value encodes differently than it reads back.
/// - `from_wire` and any `decode_length_delimited` override are
///   value-equivalent to `From<String>` / `copy_from_str` — binary decode uses
///   them while JSON / text / view→owned use the other
///   constructors, so a representation must not transform the text (e.g.
///   case-fold) in one path but not the other.
/// - `copy_from_str(s)` is value-equivalent to `From::from(s.to_owned())` — an
///   override exists only to skip the intermediate `String`, so it must not
///   change the resulting value.
///
/// # Limitations
///
/// The requirements below depend on where the custom string appears. See the user
/// guide's "String and bytes field representations" section for the full table.
///
/// - **Under vtable reflection, must be crate-local.** A custom type in a
///   `repeated` element or `map` slot needs codegen-emitted `ReflectElement` /
///   `ReflectMapKey` impls for vtable reflection, which the orphan rule permits
///   only when the type is local to the generating crate. A *foreign* custom
///   type in those positions fails to compile in that mode; wrap it in a
///   crate-local newtype. Without vtable reflection (bridge reflection
///   included) codegen emits neither impl, so a foreign type works in those
///   positions too.
/// - **JSON needs native `serde` outside non-optional singular fields.** A custom
///   string in an optional, repeated, map, or oneof field uses its own `serde`,
///   so it must implement
///   `Serialize` / `Deserialize` (and, for an external type, enable its `serde`
///   feature). Non-optional singular custom strings use the `proto_string`
///   with-module and need no `serde` impl, and a type with a JSON policy
///   (`json_policy_type`) uses its `ProtoStringJson` impl in every generated
///   JSON position.
/// - **A `map` key needs `Hash + Eq`** (default / `HashMap` container) or `Ord`
///   (`map_type(BTreeMap)`); the bound is enforced at the generated field type.
/// - **No `Arbitrary` impl required.** Under `generate_arbitrary`, codegen
///   attaches a generic builder to a custom string field, and to a `map` field
///   with a custom string key or value.
#[rustversion::attr(
    since(1.78),
    diagnostic::on_unimplemented(
        message = "`{Self}` cannot be used as a buffa custom string type",
        note = "Implement `ProtoString` and its supertraits on your type. \
                If the type is defined in another crate, wrap it in a crate-local newtype first. \
                See `examples/custom-types` in the buffa repository for a template."
    )
)]
pub trait ProtoString:
    Clone
    + PartialEq
    + Default
    + core::fmt::Debug
    + Send
    + Sync
    + core::ops::Deref<Target = str>
    + AsRef<str>
    + From<String>
{
    /// Copy text into storage that does not borrow from `value`.
    ///
    /// The default constructs a [`String`] and passes it to `From<String>`.
    /// Unlike `From<&str>`, this method does not tie the result's lifetime to
    /// the input, so a type can retain a separate borrowing `From<&str>`
    /// implementation.
    ///
    /// Override it if the type stores short strings inline or shares them. The
    /// default cannot call `From<&str>`, so a type with a cheaper
    /// borrowed-text constructor that does not override this method pays the
    /// intermediate `String` allocation wherever generated code copies borrowed
    /// text: view-to-owned conversion of singular, optional, repeated, map and
    /// oneof string fields, and JSON deserialization of non-optional singular
    /// fields. The values are unchanged; only the cost differs.
    /// `#[derive(buffa_remote_derive::ProtoString)]` forwards this method to
    /// the remote type's `From<&str>`, so derived types are already covered.
    #[inline]
    fn copy_from_str(value: &str) -> Self {
        Self::from(String::from(value))
    }

    /// Construct the representation from a decoded `string` field's wire payload.
    ///
    /// This is the decode constructor: it owns the validation/ownership choice,
    /// so a representation can borrow-and-inline a short string (no transient
    /// heap allocation) or validate UTF-8 only when it must. Validate-and-borrow
    /// with [`WirePayload::to_str`] (which uses buffa's UTF-8 validator and so
    /// picks up the `fast-utf8` feature), or read raw bytes with
    /// [`WirePayload::as_slice`]. There is
    /// intentionally no blanket impl — every representation provides its own
    /// optimal `from_wire`; `From<String>` and [`Self::copy_from_str`] remain
    /// for the JSON, text, and view→owned paths. Binary decode calls `from_wire`
    /// through the default
    /// [`decode_length_delimited`](Self::decode_length_delimited); a type that
    /// overrides that method still provides `from_wire` for direct callers.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError::InvalidUtf8`] if the payload is not valid UTF-8. A
    /// representation that enforces additional invariants can reject the value
    /// with [`DecodeError::Custom`] (carrying a static reason), or return any
    /// other [`DecodeError`] variant.
    fn from_wire(payload: WirePayload<'_>) -> Result<Self, DecodeError>;

    /// Decode one field payload, given exactly the bytes of that field.
    ///
    /// Generated code ([`decode_string_to_ctx`]) and [`decode_string_to`] call
    /// this after reading the field's length prefix and checking it, so
    /// `payload` holds exactly that field and `payload.remaining()` is its
    /// validated length. Under generated code the length is checked against
    /// the end of the message that holds the field, so the payload never
    /// reaches the following field or message. The
    /// default passes a [`WirePayload`] to [`Self::from_wire`].
    /// Override it when the representation must also control temporary
    /// allocations, for example to copy a fragmented field straight into
    /// storage that is wiped on drop rather than through an intermediate
    /// [`Bytes`].
    ///
    /// An override must accept and reject exactly the payloads that
    /// `from_wire` does, including rejecting invalid UTF-8, and produce an equal value. Bytes it leaves
    /// unread are skipped. The opaque [`FieldPayload`] exposes only bounded
    /// [`Buf`] operations; its limit and underlying buffer cannot be accessed.
    ///
    /// # Errors
    ///
    /// Returns the representation's error for a rejected payload. On error
    /// the input position within the payload is unspecified, but its window
    /// remains bounded to the same field. Propagating the error aborts the
    /// enclosing decode.
    fn decode_length_delimited(payload: &mut FieldPayload<impl Buf>) -> Result<Self, DecodeError> {
        read_bounded_payload(payload, false, Self::from_wire)
    }
}

impl ProtoString for String {
    #[inline]
    fn from_wire(payload: WirePayload<'_>) -> Result<Self, DecodeError> {
        payload.to_str().map(alloc::borrow::ToOwned::to_owned)
    }
}

// The default representation must always satisfy the bound; freeze that
// invariant against future changes to the trait's supertraits.
const _: fn() = || {
    fn assert_proto_string<S: ProtoString>() {}
    assert_proto_string::<String>();
};

/// Decode a length-delimited `string` into a configurable [`ProtoString`] type
/// by dispatching to [`ProtoString::decode_length_delimited`].
///
/// The default hook hands a wire payload to `from_wire`, which decides
/// validation and borrow-vs-own, so an
/// inline-capable type avoids the transient `String` allocation that a
/// `From<String>` path would force.
///
/// The declared length is checked only against the bytes left in `buf`. To
/// decode a field of a message being merged, use [`decode_string_to_ctx`],
/// which also checks it against the end of that message.
///
/// # Errors
///
/// - [`DecodeError::UnexpectedEof`] if the buffer is shorter than the declared
///   length.
/// - [`DecodeError::MessageTooLarge`] if the declared length overflows `usize`.
/// - [`DecodeError::InvalidUtf8`] (or another error) as returned by the
///   representation's [`from_wire`](ProtoString::from_wire).
#[inline]
pub fn decode_string_to<S: ProtoString>(buf: &mut impl Buf) -> Result<S, DecodeError> {
    decode_length_delimited_with(buf, 0, |payload| S::decode_length_delimited(payload))
}

/// [`decode_string_to`] for a field of the message that `ctx` is decoding.
///
/// `ctx` must be the context `buf` was passed with, as in
/// [`Message::merge_field`](crate::Message::merge_field); see
/// [`DecodeContext`] for decoding another buffer. The declared length
/// is checked against the end of the enclosing message recorded in `ctx`
/// before [`ProtoString::decode_length_delimited`] runs, so the
/// representation never sees bytes that belong to the following field or to
/// whatever follows the message in `buf`. Generated code uses the in-place
/// [`merge_string`] for default `String` fields (allocation reuse) and this
/// helper for every other [`ProtoString`] type.
///
/// # Errors
///
/// - [`DecodeError::UnexpectedEof`] if the declared length runs past the end
///   of the buffer or of the enclosing message.
/// - [`DecodeError::MessageTooLarge`] if the declared length overflows `usize`.
/// - [`DecodeError::InvalidUtf8`] (or another error) as returned by the
///   representation's [`from_wire`](ProtoString::from_wire).
#[inline]
pub fn decode_string_to_ctx<S: ProtoString>(
    buf: &mut impl Buf,
    ctx: DecodeContext<'_>,
) -> Result<S, DecodeError> {
    decode_length_delimited_with(buf, ctx.message_end(), |payload| {
        S::decode_length_delimited(payload)
    })
}

/// Encode a `bytes` value as a varint length prefix followed by raw bytes
/// (wire type 2).
#[inline]
pub fn encode_bytes(value: &[u8], buf: &mut impl EncodeSink) {
    encode_varint(value.len() as u64, buf);
    buf.put_slice(value);
}

/// Decode a `bytes` value: read a varint length prefix, then that many bytes.
///
/// See also [`decode_bytes_to_bytes`] for a [`Bytes`]-returning variant that
/// is zero-copy when `buf` is itself `Bytes`-backed.
///
/// # Errors
///
/// - [`DecodeError::UnexpectedEof`] if the buffer has fewer bytes than the
///   declared length.
/// - [`DecodeError::MessageTooLarge`] if the declared length overflows `usize`.
///
/// # Panics
///
/// If `buf.chunk()` returns an empty slice before `buf.remaining()` bytes have
/// been read — a `Buf` that violates its own contract.
#[inline]
pub fn decode_bytes(buf: &mut impl Buf) -> Result<Vec<u8>, DecodeError> {
    let len = decode_varint(buf)?;
    let len = usize::try_from(len).map_err(|_| DecodeError::MessageTooLarge)?;
    if buf.remaining() < len {
        return Err(DecodeError::UnexpectedEof);
    }
    let mut bytes = Vec::with_capacity(len);
    copy_into_spare(buf, &mut bytes, len);
    Ok(bytes)
}

/// Decode a `bytes` value into a [`Bytes`]: read a varint length prefix,
/// then take that many bytes via [`Buf::copy_to_bytes`].
///
/// When `buf` is itself backed by [`Bytes`], `copy_to_bytes` is a zero-copy
/// refcount bump (via `split_to`); for `&[u8]` and other inputs it falls
/// back to an allocation + copy, equivalent to wrapping [`decode_bytes`] in
/// `Bytes::from`.
///
/// # Memory retention
///
/// In the zero-copy case the returned `Bytes` aliases the source allocation,
/// so the entire source buffer is retained until every aliased `Bytes`
/// drops. To detach a field from a large source buffer, deep-copy it with
/// `Bytes::copy_from_slice(&field)`.
///
/// # Errors
///
/// - [`DecodeError::UnexpectedEof`] if the buffer has fewer bytes than the
///   declared length.
/// - [`DecodeError::MessageTooLarge`] if the declared length overflows `usize`.
#[inline]
pub fn decode_bytes_to_bytes(buf: &mut impl Buf) -> Result<Bytes, DecodeError> {
    let len = decode_varint(buf)?;
    let len = usize::try_from(len).map_err(|_| DecodeError::MessageTooLarge)?;
    if buf.remaining() < len {
        return Err(DecodeError::UnexpectedEof);
    }
    if len == 0 {
        // Splitting zero bytes off the end of a `Bytes` input returns a handle
        // that keeps the input allocated.
        return Ok(Bytes::new());
    }
    Ok(buf.copy_to_bytes(len))
}

/// The bound generated code places on the Rust type used for a proto `bytes`
/// field.
///
/// buffa implements it for the default [`Vec<u8>`] and for
/// [`bytes::Bytes`](crate::bytes::Bytes) (which decodes zero-copy from a
/// `Bytes`-backed buffer). Select another representation with `buffa_build`'s
/// `bytes_type` / `bytes_type_custom`. There is intentionally **no blanket
/// impl**, and a foreign type cannot implement this trait (orphan rule) — wrap
/// it in a local newtype that implements the trait; see
/// `examples/custom-types` in the buffa repository for the canonical template.
///
/// This is the `bytes`-side twin of [`ProtoString`]; the bounds are exactly what
/// generated code requires of a `bytes` field:
///
/// - `from_wire` (the required method, below) — the binary decode constructor.
/// - `Clone + PartialEq + Default + Debug` — for the `#[derive(...)]` and the
///   hand-written `Debug` impl on message structs, and for `clear()` when the
///   field has no declared default (a substituted type may be immutable).
/// - `Send + Sync` — so a message owning such a field stays `Send + Sync`.
/// - `Deref<Target = [u8]>` and [`AsRef<[u8]>`](AsRef) — generated code
///   reads the field's bytes through these bounds: the size pass borrows
///   `&[u8]` where [`bytes_encoded_len`] expects it, and the write pass goes
///   through [`put_shared_bytes_field`] / [`AsSharedBytes`], whose blanket
///   impl reads via `AsRef<[u8]>`.
/// - `From<Vec<u8>>` — used by the JSON and view→owned paths, and by `Default`
///   and `clear()` to construct declared field defaults. Binary decode uses
///   [`decode_length_delimited`](ProtoBytes::decode_length_delimited) instead,
///   whose default calls [`from_wire`](ProtoBytes::from_wire). Note that `From<&[u8]>` is
///   deliberately *not* required: `bytes::Bytes` implements it only for
///   `&'static [u8]`, so requiring it would exclude `Bytes` itself.
///
/// For the default `Vec<u8>` representation every conversion is the identity, so
/// the generic path costs nothing relative to the specialized one.
///
/// # Contract
///
/// The bounds are structural and cannot capture these invariants; an
/// implementation must uphold them:
///
/// - `Default` is the empty value — generated `clear()` resets to
///   `Default::default()` and implicit-presence encoding skips empty values, so
///   a non-empty `Default` silently drops or corrupts cleared fields.
/// - `Deref`, `AsRef`, and the constructors observe the same content — encoding
///   borrows via `Deref` / `AsRef` and the view / reflect paths read the same
///   way; if they disagree, a value encodes differently than it reads back.
/// - `from_wire` and any `decode_length_delimited` override are
///   value-equivalent to `From<Vec<u8>>` — binary decode uses them while JSON / view→owned use `From`, so a representation must not
///   transform the bytes in one path but not the other.
///
/// # Limitations
///
/// - **With vtable reflection or JSON without a policy, `repeated` elements and
///   `map<K, bytes>` values must be crate-local.** A custom type used as the
///   element of a `repeated` field, or as a `map<K, bytes>` value, needs a
///   codegen-emitted base64 `ProtoElemJson` impl when codegen generates JSON
///   (`generate_json`) without a `json_policy_type` policy and a `ReflectElement` impl under vtable reflection,
///   which the orphan rule permits only when the type is local to the
///   generating crate. A *foreign* custom type in that position fails to
///   compile in such a build; wrap it in a crate-local newtype. A build with
///   neither (bridge reflection included) emits no such impl and accepts a
///   foreign type in those positions, and singular, optional, and oneof uses
///   work with a foreign type directly in any build. (A custom `bytes` map
///   value is honored just like the built-in `bytes::Bytes`; only the
///   `map<bytes, bytes>` carve-out keeps `Vec<u8>` values.)
/// - **No `Arbitrary` impl required.** Under the `arbitrary` feature codegen
///   attaches a generic builder, so a custom type needs no native
///   `arbitrary::Arbitrary` impl.
#[rustversion::attr(
    since(1.78),
    diagnostic::on_unimplemented(
        message = "`{Self}` cannot be used as a buffa custom bytes type",
        note = "buffa owns `ProtoBytes`, so a foreign type can't implement it directly (orphan rule). \
                Wrap it in a crate-local newtype and implement `ProtoBytes` on the newtype. \
                See the `custom-types` example in the buffa repository for a template."
    )
)]
pub trait ProtoBytes:
    Clone
    + PartialEq
    + Default
    + core::fmt::Debug
    + Send
    + Sync
    + core::ops::Deref<Target = [u8]>
    + AsRef<[u8]>
    + From<Vec<u8>>
{
    /// Whether the default
    /// [`decode_length_delimited`](Self::decode_length_delimited) implementation hands
    /// [`from_wire`](Self::from_wire) an owned [`WirePayload`] for every field,
    /// including a field that is
    /// contiguous in the input.
    ///
    /// Set it to `true` for a type that keeps the [`Bytes`] from
    /// [`WirePayload::into_bytes`], such as a wrapper around `Bytes`. The
    /// decoder then takes each payload with [`Buf::copy_to_bytes`]: a `Bytes`
    /// input shares its allocation with the payload, while a `&[u8]` input,
    /// and a field that spans two chunks of a `Chain`, are copied.
    ///
    /// Leave it `false` for a type that copies the bytes from
    /// [`WirePayload::as_slice`], such as one that stores short values inline.
    /// With `true`, such a type copies twice from an input that cannot share:
    /// once into a temporary `Bytes` and once into the value.
    ///
    /// This const controls only the default decode implementation. `from_wire`
    /// still has to accept a borrowed payload, which any caller can build with
    /// [`WirePayload::borrowed`].
    ///
    /// # Memory retention
    ///
    /// A value that shares the input keeps the whole input buffer allocated
    /// until every `Bytes` that shares it, including each clone of the value,
    /// is dropped. To detach a value from a large input, replace it with a
    /// copy, for example `B::from(value.to_vec())`. Users of the type meet this
    /// cost, so repeat it in the type's own documentation.
    ///
    /// # Example
    ///
    /// A wrapper around `Bytes` that shares the input on decode, and that a
    /// segmented sink splices by reference count on encode:
    ///
    /// ```
    /// use buffa::bytes::Bytes;
    /// use buffa::types::{decode_bytes_to, encode_bytes, ProtoBytes, WirePayload};
    /// use buffa::DecodeError;
    ///
    /// #[derive(Clone, Debug, Default, PartialEq)]
    /// struct Shared(Bytes);
    ///
    /// impl core::ops::Deref for Shared {
    ///     type Target = [u8];
    ///     fn deref(&self) -> &[u8] {
    ///         &self.0
    ///     }
    /// }
    /// impl AsRef<[u8]> for Shared {
    ///     fn as_ref(&self) -> &[u8] {
    ///         &self.0
    ///     }
    /// }
    /// impl From<Vec<u8>> for Shared {
    ///     fn from(bytes: Vec<u8>) -> Self {
    ///         Self(Bytes::from(bytes))
    ///     }
    /// }
    /// impl ProtoBytes for Shared {
    ///     const PREFERS_OWNED_PAYLOAD: bool = true;
    ///
    ///     fn from_wire(payload: WirePayload<'_>) -> Result<Self, DecodeError> {
    ///         Ok(Self(payload.into_bytes()))
    ///     }
    ///
    ///     fn as_shared(&self) -> Option<Bytes> {
    ///         Some(self.0.clone())
    ///     }
    /// }
    ///
    /// let mut wire = Vec::new();
    /// encode_bytes(b"payload", &mut wire);
    /// let mut input = Bytes::from(wire);
    /// let payload_start = input.as_ptr() as usize + 1; // after the length prefix
    ///
    /// let value: Shared = decode_bytes_to(&mut input)?;
    /// assert_eq!(&value[..], b"payload");
    /// // The value points into the input: decoding copied no bytes.
    /// assert_eq!(value.0.as_ptr() as usize, payload_start);
    /// # Ok::<(), DecodeError>(())
    /// ```
    const PREFERS_OWNED_PAYLOAD: bool = false;

    /// Construct the representation from a decoded `bytes` field's wire payload.
    ///
    /// The decode constructor: it chooses between borrowing the payload
    /// ([`WirePayload::as_slice`]) and taking ownership
    /// ([`WirePayload::into_bytes`]). A contiguous field arrives borrowed
    /// unless the type sets
    /// [`PREFERS_OWNED_PAYLOAD`](Self::PREFERS_OWNED_PAYLOAD).
    ///
    /// Binary decode calls `from_wire` through the default
    /// [`decode_length_delimited`](Self::decode_length_delimited). A type that
    /// overrides that method still provides `from_wire` for direct callers.
    /// JSON, text format, view→owned conversion, declared field defaults and
    /// `arbitrary` build the value through `From<Vec<u8>>`.
    ///
    /// # Errors
    ///
    /// The built-in representations are infallible. A representation that
    /// enforces additional invariants (e.g. a fixed length) can reject the
    /// value with [`DecodeError::Custom`] (carrying a static reason), or return
    /// any other [`DecodeError`] variant.
    fn from_wire(payload: WirePayload<'_>) -> Result<Self, DecodeError>;

    /// Decode one field payload, given exactly the bytes of that field.
    ///
    /// Generated code ([`decode_bytes_to_ctx`]) and [`decode_bytes_to`] call
    /// this after reading the field's length prefix and checking it, so
    /// `payload` holds exactly that field and `payload.remaining()` is its
    /// validated length. Under generated code the length is checked against
    /// the end of the message that holds the field, so the payload never
    /// reaches the following field or message. The
    /// default passes a [`WirePayload`] to [`Self::from_wire`], honoring
    /// [`Self::PREFERS_OWNED_PAYLOAD`].
    /// Override it when the representation must also control temporary
    /// allocations, for example to copy a fragmented field straight into
    /// storage that is wiped on drop rather than through an intermediate
    /// [`Bytes`].
    ///
    /// An override must accept and reject exactly the payloads that
    /// `from_wire` does, and produce an equal value. Bytes it leaves
    /// unread are skipped. The opaque [`FieldPayload`] exposes only bounded
    /// [`Buf`] operations; its limit and underlying buffer cannot be accessed.
    ///
    /// # Errors
    ///
    /// Returns the representation's error for a rejected payload. On error
    /// the input position within the payload is unspecified, but its window
    /// remains bounded to the same field. Propagating the error aborts the
    /// enclosing decode.
    ///
    /// # Example
    ///
    /// A representation that copies the field into one allocation of the
    /// field's exact size, also when the field spans input chunks:
    ///
    /// ```
    /// use buffa::bytes::Buf;
    /// use buffa::FieldPayload;
    /// use buffa::types::{decode_bytes_to, encode_bytes, ProtoBytes, WirePayload};
    /// use buffa::DecodeError;
    ///
    /// #[derive(Clone, Debug, Default, PartialEq)]
    /// struct Exact(Vec<u8>);
    ///
    /// impl core::ops::Deref for Exact {
    ///     type Target = [u8];
    ///     fn deref(&self) -> &[u8] {
    ///         &self.0
    ///     }
    /// }
    /// impl AsRef<[u8]> for Exact {
    ///     fn as_ref(&self) -> &[u8] {
    ///         &self.0
    ///     }
    /// }
    /// impl From<Vec<u8>> for Exact {
    ///     fn from(bytes: Vec<u8>) -> Self {
    ///         Self(bytes)
    ///     }
    /// }
    /// impl ProtoBytes for Exact {
    ///     fn from_wire(payload: WirePayload<'_>) -> Result<Self, DecodeError> {
    ///         Ok(Self(payload.as_slice().to_vec()))
    ///     }
    ///
    ///     fn decode_length_delimited(payload: &mut FieldPayload<impl Buf>) -> Result<Self, DecodeError> {
    ///         // The length is already checked against the input (and, under
    ///         // generated code, the enclosing message), so this reservation
    ///         // never exceeds the bytes actually present.
    ///         let mut out = Vec::with_capacity(payload.remaining());
    ///         while payload.has_remaining() {
    ///             let chunk = payload.chunk();
    ///             if chunk.is_empty() {
    ///                 return Err(DecodeError::UnexpectedEof);
    ///             }
    ///             out.extend_from_slice(chunk);
    ///             let read = chunk.len();
    ///             payload.advance(read);
    ///         }
    ///         Ok(Self(out))
    ///     }
    /// }
    ///
    /// let mut wire = Vec::new();
    /// encode_bytes(b"payload", &mut wire);
    /// let (head, tail) = wire.split_at(3);
    /// let mut input = head.chain(tail);
    /// let value: Exact = decode_bytes_to(&mut input)?;
    /// assert_eq!(&value[..], b"payload");
    /// assert_eq!(value.0.capacity(), b"payload".len());
    /// # Ok::<(), DecodeError>(())
    /// ```
    fn decode_length_delimited(payload: &mut FieldPayload<impl Buf>) -> Result<Self, DecodeError> {
        read_bounded_payload(payload, Self::PREFERS_OWNED_PAYLOAD, Self::from_wire)
    }

    /// The representation's bytes as a reference-counted [`Bytes`] handle,
    /// when one exists.
    ///
    /// This is the encode-side hook for segmented sinks: a representation
    /// that stores its bytes as (or can cheaply produce) a `Bytes` returns
    /// `Some`, letting [`put_shared_bytes_field`] splice the field into a
    /// [`Rope`](crate::Rope) by reference count.
    ///
    /// The default returns `None`, which means "copy me" — always correct.
    ///
    /// # Correctness
    ///
    /// The returned handle must view **exactly** the bytes of
    /// `self.as_ref()`. A violation (stale handle, different slicing, a
    /// reused scratch buffer) produces a corrupt encoding — and only when
    /// the sink is segmented: contiguous sinks never call the handle, so
    /// the bug is invisible in ordinary tests. Implementations overriding
    /// this method should test their encode path against a
    /// [`Rope`](crate::Rope) explicitly (a `debug_assert` in
    /// [`put_shared_bytes_field`] catches length mismatches, not aliasing).
    #[inline]
    fn as_shared(&self) -> Option<Bytes> {
        None
    }
}

impl ProtoBytes for Vec<u8> {
    #[inline]
    fn from_wire(payload: WirePayload<'_>) -> Result<Self, DecodeError> {
        Ok(payload.as_slice().to_vec())
    }
}

impl ProtoBytes for Bytes {
    const PREFERS_OWNED_PAYLOAD: bool = true;

    #[inline]
    fn from_wire(payload: WirePayload<'_>) -> Result<Self, DecodeError> {
        Ok(payload.into_bytes())
    }

    #[inline]
    fn as_shared(&self) -> Option<Bytes> {
        Some(self.clone())
    }
}

// The two built-in representations must always satisfy the bound; freeze that
// invariant against future changes to the trait's supertraits.
const _: fn() = || {
    fn assert_proto_bytes<B: ProtoBytes>() {}
    assert_proto_bytes::<Vec<u8>>();
    assert_proto_bytes::<Bytes>();
};

/// Decode a length-delimited `bytes` value into a configurable [`ProtoBytes`]
/// type.
///
/// This is the generic counterpart to [`decode_bytes`], dispatching to
/// [`ProtoBytes::decode_length_delimited`]. Its default hook hands the field's wire payload to
/// [`ProtoBytes::from_wire`]. Under that default, a contiguous payload is borrowed
/// unless `B` sets [`ProtoBytes::PREFERS_OWNED_PAYLOAD`], as `Bytes` does. With
/// the const set, the payload is an owned [`Bytes`] that shares a `Bytes`
/// input, and the value keeps that input allocated; see the const.
///
/// The declared length is checked only against the bytes left in `buf`. To
/// decode a field of a message being merged, use [`decode_bytes_to_ctx`],
/// which also checks it against the end of that message.
///
/// # Errors
///
/// - [`DecodeError::UnexpectedEof`] if the buffer is shorter than the declared
///   length.
/// - [`DecodeError::MessageTooLarge`] if the declared length overflows `usize`.
/// - Any error returned by the representation's
///   [`from_wire`](ProtoBytes::from_wire).
#[inline]
pub fn decode_bytes_to<B: ProtoBytes>(buf: &mut impl Buf) -> Result<B, DecodeError> {
    decode_length_delimited_with(buf, 0, |payload| B::decode_length_delimited(payload))
}

/// [`decode_bytes_to`] for a field of the message that `ctx` is decoding.
///
/// `ctx` must be the context `buf` was passed with, as in
/// [`Message::merge_field`](crate::Message::merge_field); see
/// [`DecodeContext`] for decoding another buffer. The declared length
/// is checked against the end of the enclosing message recorded in `ctx`
/// before [`ProtoBytes::decode_length_delimited`] runs, so the
/// representation never sees bytes that belong to the following field or to
/// whatever follows the message in `buf`.
///
/// Generated code calls this function for custom [`ProtoBytes`] fields and map
/// values. `Vec<u8>` fields use [`merge_bytes`] (singular and optional fields,
/// which reuse the allocation) or [`decode_bytes`], and `bytes::Bytes` fields
/// use [`decode_bytes_to_bytes`].
///
/// # Errors
///
/// - [`DecodeError::UnexpectedEof`] if the declared length runs past the end
///   of the buffer or of the enclosing message.
/// - [`DecodeError::MessageTooLarge`] if the declared length overflows `usize`.
/// - Any error returned by the representation's
///   [`from_wire`](ProtoBytes::from_wire).
#[inline]
pub fn decode_bytes_to_ctx<B: ProtoBytes>(
    buf: &mut impl Buf,
    ctx: DecodeContext<'_>,
) -> Result<B, DecodeError> {
    decode_length_delimited_with(buf, ctx.message_end(), |payload| {
        B::decode_length_delimited(payload)
    })
}

// ---------------------------------------------------------------------------
// Pluggable repeated-field collections (ProtoList)
// ---------------------------------------------------------------------------

/// The owned collection type backing a proto `repeated` field.
///
/// The default is [`Vec<T>`]; `buffa_build`'s `repeated_type_custom` knob
/// substitutes any type that implements `ProtoList<T>` — for example a
/// `SmallVec`-backed inline collection that avoids a heap allocation for short
/// repeated fields. The wire format is identical regardless of the collection;
/// only the in-memory owned type changes, and view types keep borrowing
/// `&[T]`.
///
/// There is intentionally no blanket impl — the built-in `Vec<T>` impl below is
/// the only one buffa provides. Because `ProtoList` is a buffa-owned trait, a
/// *foreign* collection (e.g. `smallvec::SmallVec`) cannot implement it
/// directly (orphan rule). Always wrap a foreign collection in a **crate-local
/// newtype** and implement `ProtoList` on the newtype, exactly like the
/// `ProtoString` newtype pattern (see `examples/custom-types` in the buffa
/// repository). This holds
/// even for binary-only builds — the generated decode/clear paths require
/// `Field: ProtoList`.
///
/// # Contract
///
/// - The collection must be **growable**: [`push`](Self::push) is infallible
///   (no `try_push`), so the decoder appends one element per wire element with
///   no way to reject an oversized field. A truly capacity-bounded collection
///   (e.g. a fixed-capacity `ArrayVec`) will **panic** on input larger than its
///   capacity rather than return a decode error — do not use one as a
///   `ProtoList`. `SmallVec` is fine because it spills to the heap.
/// - The supertraits and methods must agree on contents: `push` appends one
///   element in order, [`Deref<Target = [T]>`](core::ops::Deref) exposes the
///   elements as a slice in that same order (the encode and `compute_size`
///   paths iterate it), [`FromIterator`] rebuilds the collection for the
///   view→owned conversion, [`From<Vec<T>>`](From) is the ergonomic constructor
///   for building a field by hand (`vec![..].into()`, mirroring `ProtoBytes`'s
///   `From<Vec<u8>>`), and [`Default`] produces the empty collection (the
///   field's cleared state).
/// - A **generic** newtype's [`Default`] must be hand-written (not
///   `#[derive]`d), or the derive forces a spurious `T: Default` bound; expect a
///   `clippy::derivable_impls` lint there and `#[allow]` it (see the example).
///
/// # Limitations (for a *custom* collection)
///
/// - **Reflection / vtable:** a collection used under the reflection or vtable
///   path must implement `buffa_descriptor`'s `ReflectList`. It is not
///   derivable, but a `Vec`-backed newtype can delegate all three methods to
///   the inner `Vec<T>: ReflectList` impl (which requires `T: ReflectElement`).
/// - **JSON / connectrpc:** a collection used in a JSON-enabled build must
///   implement `serde::Serialize` / `Deserialize` (its own impls, or the
///   newtype's). Note that frameworks built on buffa may require the message's
///   serde derive unconditionally — for example `connectrpc` bounds its handler
///   and client message types on `Serialize` / `DeserializeOwned` even when JSON
///   is never used at runtime — so a custom collection used through such a
///   framework must be serde-capable regardless. A `buffa-remote-derive`
///   newtype gets these impls from `#[buffa(remote = ..., serde)]`, which
///   forwards to the remote collection's own impls.
/// - **`arbitrary`:** under the `arbitrary` feature a collection must implement
///   `arbitrary::Arbitrary` (trivially derivable on a newtype). Not needed on
///   a field whose element is a custom string type or a non-default bytes
///   type: generated code builds that field through `From<Vec<T>>`. A
///   `buffa-remote-derive` newtype gets the impl from
///   `#[buffa(remote = ..., arbitrary)]`, which needs no `Arbitrary` impl on
///   the remote collection.
///
/// # Examples
///
/// A minimal crate-local newtype wrapping `smallvec::SmallVec` for binary use:
///
/// ```rust,ignore
/// #[derive(Clone, PartialEq, Debug)]
/// pub struct SmallList<T>(pub smallvec::SmallVec<[T; 4]>);
///
/// // Hand-written so it does not require `T: Default`.
/// #[allow(clippy::derivable_impls)]
/// impl<T> Default for SmallList<T> {
///     fn default() -> Self { SmallList(smallvec::SmallVec::new()) }
/// }
/// impl<T> core::ops::Deref for SmallList<T> {
///     type Target = [T];
///     fn deref(&self) -> &[T] { &self.0 }
/// }
/// impl<T> FromIterator<T> for SmallList<T> {
///     fn from_iter<I: IntoIterator<Item = T>>(it: I) -> Self {
///         SmallList(smallvec::SmallVec::from_iter(it))
///     }
/// }
/// impl<T> From<Vec<T>> for SmallList<T> {        // enables `vec![..].into()`
///     fn from(v: Vec<T>) -> Self { SmallList(smallvec::SmallVec::from_vec(v)) }
/// }
/// impl<T: Clone + PartialEq + core::fmt::Debug + Send + Sync> buffa::ProtoList<T>
///     for SmallList<T>
/// {
///     fn push(&mut self, v: T) { self.0.push(v); }
///     fn clear(&mut self) { self.0.clear(); }
///     // reserve left as the advisory no-op default, so a byte-count hint
///     // never spills the inline storage.
/// }
/// ```
///
/// Then point a field at it: `repeated_type_custom("::my_crate::SmallList<*>")`.
#[rustversion::attr(
    since(1.78),
    diagnostic::on_unimplemented(
        message = "`{Self}` cannot be used as a buffa custom list type",
        note = "buffa owns `ProtoList`, so a foreign type can't implement it directly (orphan rule). \
                Wrap it in a crate-local newtype and implement `ProtoList` on the newtype. \
                See the `custom-types` example in the buffa repository for a template."
    )
)]
pub trait ProtoList<T>:
    Default
    + Clone
    + PartialEq
    + core::fmt::Debug
    + Send
    + Sync
    + FromIterator<T>
    + From<Vec<T>>
    + core::ops::Deref<Target = [T]>
{
    /// Append one decoded element to the end of the collection. Infallible —
    /// the collection must be growable (see the trait's `# Contract`).
    fn push(&mut self, value: T);

    /// Remove all elements (the field's cleared / default state), retaining
    /// capacity where the underlying type allows.
    fn clear(&mut self);

    /// Best-effort capacity hint from the packed-scalar decoder, sized in
    /// elements.
    ///
    /// This is **advisory**: the default implementation does nothing, so a
    /// bounded inline collection is never forced to pre-allocate (or spill its
    /// inline storage) from an attacker-influenced length prefix. The built-in
    /// `Vec<T>` impl overrides it to call [`Vec::reserve`]. The decoder invokes
    /// it through the trait (so an inherent `reserve` on the collection does not
    /// shadow this advisory contract); decoders may pass a loose upper bound, so
    /// never rely on the requested capacity being honored.
    #[inline]
    fn reserve(&mut self, additional: usize) {
        let _ = additional;
    }
}

impl<T> ProtoList<T> for Vec<T>
where
    T: Clone + PartialEq + core::fmt::Debug + Send + Sync,
{
    #[inline]
    fn push(&mut self, value: T) {
        Vec::push(self, value);
    }

    #[inline]
    fn clear(&mut self) {
        Vec::clear(self);
    }

    #[inline]
    fn reserve(&mut self, additional: usize) {
        Vec::reserve(self, additional);
    }
}

// The default representation must always satisfy the bound; freeze that
// invariant against future changes to the trait's supertraits.
const _: fn() = || {
    fn assert_proto_list<C: ProtoList<T>, T>() {}
    assert_proto_list::<Vec<u32>, u32>();
};

/// Merge length-delimited bytes into an existing `Vec<u8>`, reusing its
/// heap allocation when possible.
///
/// Reads a varint length prefix, then that many bytes from `buf`, and
/// replaces the contents of `value` without deallocating its backing buffer
/// (provided the existing capacity is sufficient).
///
/// # Errors
///
/// - [`DecodeError::UnexpectedEof`] if the buffer has fewer bytes than the
///   declared length.
/// - [`DecodeError::MessageTooLarge`] if the declared length overflows `usize`.
///
/// # Panics
///
/// If `buf.chunk()` returns an empty slice before `buf.remaining()` bytes have
/// been read — a `Buf` that violates its own contract. `value` is left empty.
#[inline]
pub fn merge_bytes(value: &mut Vec<u8>, buf: &mut impl Buf) -> Result<(), DecodeError> {
    let len = decode_varint(buf)?;
    let len = usize::try_from(len).map_err(|_| DecodeError::MessageTooLarge)?;
    if buf.remaining() < len {
        return Err(DecodeError::UnexpectedEof);
    }
    value.clear();
    copy_into_spare(buf, value, len);
    Ok(())
}

/// Compute the encoded byte count of a `bytes` value (varint length prefix +
/// byte count), excluding the field tag.
#[inline]
pub fn bytes_encoded_len(value: &[u8]) -> usize {
    let len = value.len();
    varint_len(len as u64) + len
}

/// Borrow a `string` value directly from the input buffer (zero-copy).
///
/// Reads a varint length prefix, then borrows that many bytes from `buf` as a
/// `&'a str`. The returned slice shares the lifetime `'a` of the input buffer,
/// so no allocation is required.
///
/// # Errors
///
/// - [`DecodeError::UnexpectedEof`] if the buffer has fewer bytes than the
///   declared length.
/// - [`DecodeError::MessageTooLarge`] if the declared length overflows `usize`.
/// - [`DecodeError::InvalidUtf8`] if the bytes are not valid UTF-8.
#[inline]
pub fn borrow_str<'a>(buf: &mut &'a [u8]) -> Result<&'a str, DecodeError> {
    let len = decode_varint(buf)?;
    let len = usize::try_from(len).map_err(|_| DecodeError::MessageTooLarge)?;
    if buf.len() < len {
        return Err(DecodeError::UnexpectedEof);
    }
    // Validate against the surrounding slice (so the slack-buffer fast path
    // can read past `len` when the wire buffer continues), then advance the
    // cursor unconditionally — matching `decode_string` (which consumes the
    // bytes before validating them) and protobuf error-recovery
    // semantics: the field payload has been consumed regardless of whether
    // its contents were valid.
    //
    // SAFETY: `buf.len() >= len` was established by the EOF check above.
    let s = unsafe { validate_str_in(buf, len) };
    *buf = &buf[len..];
    s
}

/// Borrow a `bytes` value directly from the input buffer (zero-copy).
///
/// Reads a varint length prefix, then borrows that many bytes from `buf` as a
/// `&'a [u8]`. The returned slice shares the lifetime `'a` of the input
/// buffer, so no allocation is required.
///
/// # Errors
///
/// - [`DecodeError::UnexpectedEof`] if the buffer has fewer bytes than the
///   declared length.
/// - [`DecodeError::MessageTooLarge`] if the declared length overflows `usize`.
#[inline]
pub fn borrow_bytes<'a>(buf: &mut &'a [u8]) -> Result<&'a [u8], DecodeError> {
    let len = decode_varint(buf)?;
    let len = usize::try_from(len).map_err(|_| DecodeError::MessageTooLarge)?;
    if buf.len() < len {
        return Err(DecodeError::UnexpectedEof);
    }
    let bytes = &buf[..len];
    *buf = &buf[len..];
    Ok(bytes)
}

/// Borrows the raw bytes of a group body from `buf`.
///
/// The opening StartGroup tag has already been consumed by the caller.
/// This function scans forward, skipping nested fields, until the matching
/// EndGroup tag with `field_number` is found. Returns the sub-slice
/// containing the group body (excluding the EndGroup tag) and advances
/// `buf` past the EndGroup tag.
///
/// `depth` is the remaining nesting budget for fields *inside* the group
/// body (i.e. the same value passed to the inner view decoder). Nested
/// `StartGroup` fields encountered while scanning for the EndGroup tag
/// consume from this budget.
///
/// # Errors
///
/// - [`DecodeError::UnexpectedEof`] if the buffer ends before the EndGroup tag.
/// - [`DecodeError::InvalidEndGroup`] if an EndGroup with a mismatched field
///   number is encountered.
/// - [`DecodeError::RecursionLimitExceeded`] if a nested `StartGroup` inside
///   the body exceeds the `depth` budget.
pub fn borrow_group<'a>(
    buf: &mut &'a [u8],
    field_number: u32,
    depth: u32,
) -> Result<&'a [u8], DecodeError> {
    let start = *buf;
    // Scan forward to find the EndGroup tag, tracking how many bytes we consume.
    let mut scan: &[u8] = start;
    loop {
        if scan.is_empty() {
            return Err(DecodeError::UnexpectedEof);
        }
        // Remember position before decoding the tag so we can compute the
        // body length without recomputing the tag's encoded size.
        let before_tag = scan.len();
        let tag = crate::encoding::Tag::decode(&mut scan)?;
        if tag.wire_type() == crate::encoding::WireType::EndGroup {
            if tag.field_number() != field_number {
                return Err(DecodeError::InvalidEndGroup(tag.field_number()));
            }
            // The group body is everything from start up to (but not
            // including) the EndGroup tag we just decoded.
            let body_len = start.len() - before_tag;
            let body = &start[..body_len];
            *buf = scan;
            return Ok(body);
        }
        crate::encoding::skip_field_depth(tag, &mut scan, depth)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Default, PartialEq, Debug)]
    struct PayloadOwnership {
        bytes: Vec<u8>,
        was_owned: bool,
    }

    impl core::ops::Deref for PayloadOwnership {
        type Target = [u8];

        fn deref(&self) -> &[u8] {
            &self.bytes
        }
    }

    impl AsRef<[u8]> for PayloadOwnership {
        fn as_ref(&self) -> &[u8] {
            &self.bytes
        }
    }

    impl From<Vec<u8>> for PayloadOwnership {
        fn from(bytes: Vec<u8>) -> Self {
            Self {
                bytes,
                was_owned: false,
            }
        }
    }

    impl ProtoBytes for PayloadOwnership {
        fn from_wire(payload: WirePayload<'_>) -> Result<Self, DecodeError> {
            Ok(Self {
                bytes: payload.as_slice().to_vec(),
                was_owned: payload.is_owned(),
            })
        }
    }

    #[derive(Clone, Default, PartialEq, Debug)]
    struct SharedBytes(Bytes);

    impl core::ops::Deref for SharedBytes {
        type Target = [u8];

        fn deref(&self) -> &[u8] {
            &self.0
        }
    }

    impl AsRef<[u8]> for SharedBytes {
        fn as_ref(&self) -> &[u8] {
            &self.0
        }
    }

    impl From<Vec<u8>> for SharedBytes {
        fn from(bytes: Vec<u8>) -> Self {
            Self(Bytes::from(bytes))
        }
    }

    impl ProtoBytes for SharedBytes {
        const PREFERS_OWNED_PAYLOAD: bool = true;

        fn from_wire(payload: WirePayload<'_>) -> Result<Self, DecodeError> {
            Ok(Self(payload.into_bytes()))
        }
    }

    // ── UTF-8 validation shims ────────────────────────────────────────────

    #[test]
    fn validate_str_accepts_valid_rejects_invalid() {
        assert_eq!(validate_str(b"hello").unwrap(), "hello");
        assert_eq!(validate_str("héllo 🌍".as_bytes()).unwrap(), "héllo 🌍");
        assert_eq!(validate_str(b""), Ok(""));
        assert!(matches!(
            validate_str(&[0xC0, 0x80]), // overlong NUL
            Err(DecodeError::InvalidUtf8)
        ));
    }

    #[test]
    fn validate_str_in_slack_and_tail_paths_agree() {
        // SAFETY: every call below has `len <= buf.len()`.
        unsafe {
            // 8-byte slack after the field → takes the slack-buffer fast path.
            let with_slack = b"hello\x00\x00\x00\x00\x00\x00\x00\x00";
            assert_eq!(validate_str_in(with_slack, 5).unwrap(), "hello");
            // No slack (field fills the buffer) → safe fallback.
            assert_eq!(validate_str_in(b"hello", 5).unwrap(), "hello");
            // Invalid input rejected on both paths.
            let bad_with_slack = b"\xC0\x80padpadpa";
            assert!(matches!(
                validate_str_in(bad_with_slack, 2),
                Err(DecodeError::InvalidUtf8)
            ));
            assert!(matches!(
                validate_str_in(&[0xC0, 0x80], 2),
                Err(DecodeError::InvalidUtf8)
            ));
            // Slack region is *not* validated: trailing junk past `len` is ignored.
            let junk_slack = b"ok\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF";
            assert_eq!(validate_str_in(junk_slack, 2).unwrap(), "ok");
        }
    }

    #[test]
    fn borrow_str_uses_surrounding_buffer_for_slack() {
        // Two length-delimited string fields back-to-back: the first has the
        // second's bytes as slack, the second falls back to the safe path.
        let mut wire = alloc::vec::Vec::new();
        for s in ["hi", "tail-no-slack"] {
            wire.push(s.len() as u8);
            wire.extend_from_slice(s.as_bytes());
        }
        let mut cur: &[u8] = &wire;
        assert_eq!(borrow_str(&mut cur).unwrap(), "hi");
        assert_eq!(borrow_str(&mut cur).unwrap(), "tail-no-slack");
        assert!(cur.is_empty());
    }

    #[test]
    fn wire_payload_to_str() {
        assert_eq!(WirePayload::borrowed(b"abc").to_str().unwrap(), "abc");
        assert!(matches!(
            WirePayload::borrowed(&[0xFF]).to_str(),
            Err(DecodeError::InvalidUtf8)
        ));
        // Decoder-constructed payload with surrounding tail: `to_str` reaches
        // `validate_str_in` and the tail is excluded from the result.
        let wire = b"abc\x00\x00\x00\x00\x00\x00\x00\x00trailing";
        assert_eq!(WirePayload::borrowed_in(wire, 3).to_str().unwrap(), "abc");
        assert_eq!(WirePayload::borrowed_in(wire, 3).as_slice(), b"abc");
        assert_eq!(WirePayload::borrowed_in(wire, 3).len(), 3);
        // Tail bytes after an invalid field don't rescue it.
        assert!(matches!(
            WirePayload::borrowed_in(b"\xFFtailtailtail", 1).to_str(),
            Err(DecodeError::InvalidUtf8)
        ));
        // Owned path is unchanged.
        let p = WirePayload::owned(Bytes::from_static(b"hi"));
        assert_eq!(p.to_str().unwrap(), "hi");
        assert!(p.is_owned());
        assert!(!WirePayload::borrowed(b"hi").is_owned());
        assert!(WirePayload::borrowed(b"").is_empty());
        // Debug never prints the surrounding tail.
        let dbg = alloc::format!("{:?}", WirePayload::borrowed_in(wire, 3));
        assert!(dbg.contains("[97, 98, 99]"), "{dbg}");
        assert!(!dbg.contains("trailing"), "{dbg}");
    }

    /// A custom string representation that enforces an extra invariant in
    /// `from_wire`, to prove a representation can surface `DecodeError::Custom`
    /// through `decode_string_to`.
    #[derive(Clone, PartialEq, Default, Debug)]
    struct Tiny(alloc::string::String);
    impl core::ops::Deref for Tiny {
        type Target = str;
        fn deref(&self) -> &str {
            &self.0
        }
    }
    impl AsRef<str> for Tiny {
        fn as_ref(&self) -> &str {
            &self.0
        }
    }
    impl From<alloc::string::String> for Tiny {
        fn from(s: alloc::string::String) -> Self {
            Tiny(s)
        }
    }
    impl From<&str> for Tiny {
        fn from(s: &str) -> Self {
            Tiny(s.into())
        }
    }
    impl ProtoString for Tiny {
        fn from_wire(p: WirePayload<'_>) -> Result<Self, DecodeError> {
            let s = core::str::from_utf8(p.as_slice()).map_err(|_| DecodeError::InvalidUtf8)?;
            if s.len() > 3 {
                return Err(DecodeError::Custom("string too long"));
            }
            Ok(Tiny(s.into()))
        }
    }

    #[test]
    fn from_wire_can_surface_custom_decode_error() {
        // Length-delimited "hello" (len 5) — rejected by Tiny's from_wire.
        let mut buf: &[u8] = b"\x05hello";
        assert_eq!(
            decode_string_to::<Tiny>(&mut buf).unwrap_err(),
            DecodeError::Custom("string too long"),
        );
        // A value within the limit decodes normally.
        let mut ok: &[u8] = b"\x02hi";
        assert_eq!(
            decode_string_to::<Tiny>(&mut ok).unwrap(),
            Tiny("hi".into())
        );
    }

    /// Each fused writer must emit exactly tag-then-payload.
    #[test]
    fn put_field_fns_match_tag_plus_encode() {
        macro_rules! check {
            ($put:ident, $encode:ident, $wire:expr, $value:expr) => {{
                let mut fused = Vec::new();
                $put(7, $value, &mut fused);
                let mut split = Vec::new();
                Tag::new(7, $wire).encode(&mut split);
                $encode($value, &mut split);
                assert_eq!(fused, split, stringify!($put));
            }};
        }
        check!(put_int32_field, encode_int32, WireType::Varint, -5i32);
        check!(put_int64_field, encode_int64, WireType::Varint, -5i64);
        check!(put_uint32_field, encode_uint32, WireType::Varint, 300u32);
        check!(put_uint64_field, encode_uint64, WireType::Varint, 300u64);
        check!(put_sint32_field, encode_sint32, WireType::Varint, -5i32);
        check!(put_sint64_field, encode_sint64, WireType::Varint, -5i64);
        check!(put_bool_field, encode_bool, WireType::Varint, true);
        check!(put_fixed32_field, encode_fixed32, WireType::Fixed32, 9u32);
        check!(put_fixed64_field, encode_fixed64, WireType::Fixed64, 9u64);
        check!(
            put_sfixed32_field,
            encode_sfixed32,
            WireType::Fixed32,
            -9i32
        );
        check!(
            put_sfixed64_field,
            encode_sfixed64,
            WireType::Fixed64,
            -9i64
        );
        check!(put_float_field, encode_float, WireType::Fixed32, 1.5f32);
        check!(put_double_field, encode_double, WireType::Fixed64, 1.5f64);
        check!(
            put_string_field,
            encode_string,
            WireType::LengthDelimited,
            "hi"
        );
        check!(
            put_bytes_field,
            encode_bytes,
            WireType::LengthDelimited,
            &[1u8, 2][..]
        );
    }

    #[test]
    fn put_len_delimited_header_and_group_tags() {
        let mut fused = Vec::new();
        put_len_delimited_header(3, 5, &mut fused);
        let mut split = Vec::new();
        Tag::new(3, WireType::LengthDelimited).encode(&mut split);
        encode_varint(5, &mut split);
        assert_eq!(fused, split);

        let mut fused = Vec::new();
        put_group_start(4, &mut fused);
        put_group_end(4, &mut fused);
        let mut split = Vec::new();
        Tag::new(4, WireType::StartGroup).encode(&mut split);
        Tag::new(4, WireType::EndGroup).encode(&mut split);
        assert_eq!(fused, split);
    }

    // -----------------------------------------------------------------------
    // ZigZag tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_zigzag_i32() {
        // Table from the spec:
        // https://protobuf.dev/programming-guides/encoding/#signed-ints
        assert_eq!(zigzag_encode_i32(0), 0);
        assert_eq!(zigzag_encode_i32(-1), 1);
        assert_eq!(zigzag_encode_i32(1), 2);
        assert_eq!(zigzag_encode_i32(-2), 3);
        assert_eq!(zigzag_encode_i32(2147483647), 4294967294);
        assert_eq!(zigzag_encode_i32(-2147483648), 4294967295);

        for v in [0, -1, 1, -2, 2, i32::MAX, i32::MIN] {
            assert_eq!(zigzag_decode_i32(zigzag_encode_i32(v)), v);
        }
    }

    #[test]
    fn test_zigzag_i64() {
        assert_eq!(zigzag_encode_i64(0), 0);
        assert_eq!(zigzag_encode_i64(-1), 1);
        assert_eq!(zigzag_encode_i64(1), 2);
        assert_eq!(zigzag_encode_i64(-2), 3);

        for v in [0, -1, 1, -2, 2, i64::MAX, i64::MIN] {
            assert_eq!(zigzag_decode_i64(zigzag_encode_i64(v)), v);
        }
    }

    // -----------------------------------------------------------------------
    // Float (32-bit IEEE 754) tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_float_roundtrip() {
        let values: &[f32] = &[
            0.0,
            -0.0,
            1.0,
            -1.0,
            f32::MIN,
            f32::MAX,
            f32::MIN_POSITIVE,
            f32::EPSILON,
            f32::INFINITY,
            f32::NEG_INFINITY,
            core::f32::consts::PI,
            1.0e-38, // near subnormal boundary
            1.0e38,  // large value
        ];
        for &v in values {
            let mut buf = Vec::new();
            encode_float(v, &mut buf);
            assert_eq!(buf.len(), 4, "float should encode to exactly 4 bytes");
            let decoded = decode_float(&mut buf.as_slice()).unwrap();
            assert_eq!(
                v.to_bits(),
                decoded.to_bits(),
                "bit-exact roundtrip for {v}"
            );
        }
    }

    #[test]
    fn test_float_nan_roundtrip() {
        // NaN must round-trip with the same bit pattern.
        let nan = f32::NAN;
        let mut buf = Vec::new();
        encode_float(nan, &mut buf);
        let decoded = decode_float(&mut buf.as_slice()).unwrap();
        assert!(decoded.is_nan());
        assert_eq!(nan.to_bits(), decoded.to_bits());
    }

    #[test]
    fn test_float_little_endian() {
        // 1.0f32 = 0x3F800000 in IEEE 754.
        // Little-endian: [0x00, 0x00, 0x80, 0x3F]
        let mut buf = Vec::new();
        encode_float(1.0, &mut buf);
        assert_eq!(buf, &[0x00, 0x00, 0x80, 0x3F]);
    }

    #[test]
    fn test_float_decode_truncated() {
        let buf: &[u8] = &[0x00, 0x00, 0x80]; // only 3 bytes
        let result = decode_float(&mut &buf[..]);
        assert!(result.is_err());
    }

    // -----------------------------------------------------------------------
    // Double (64-bit IEEE 754) tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_double_roundtrip() {
        let values: &[f64] = &[
            0.0,
            -0.0,
            1.0,
            -1.0,
            f64::MIN,
            f64::MAX,
            f64::MIN_POSITIVE,
            f64::EPSILON,
            f64::INFINITY,
            f64::NEG_INFINITY,
            core::f64::consts::PI,
            1.0e-307, // near subnormal boundary
            1.0e308,  // large value
        ];
        for &v in values {
            let mut buf = Vec::new();
            encode_double(v, &mut buf);
            assert_eq!(buf.len(), 8, "double should encode to exactly 8 bytes");
            let decoded = decode_double(&mut buf.as_slice()).unwrap();
            assert_eq!(
                v.to_bits(),
                decoded.to_bits(),
                "bit-exact roundtrip for {v}"
            );
        }
    }

    #[test]
    fn test_double_nan_roundtrip() {
        let nan = f64::NAN;
        let mut buf = Vec::new();
        encode_double(nan, &mut buf);
        let decoded = decode_double(&mut buf.as_slice()).unwrap();
        assert!(decoded.is_nan());
        assert_eq!(nan.to_bits(), decoded.to_bits());
    }

    #[test]
    fn test_double_little_endian() {
        // 1.0f64 = 0x3FF0000000000000 in IEEE 754.
        // Little-endian: [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xF0, 0x3F]
        let mut buf = Vec::new();
        encode_double(1.0, &mut buf);
        assert_eq!(buf, &[0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xF0, 0x3F]);
    }

    #[test]
    fn test_double_decode_truncated() {
        let buf: &[u8] = &[0x00; 7]; // only 7 bytes
        let result = decode_double(&mut &buf[..]);
        assert!(result.is_err());
    }

    // -----------------------------------------------------------------------
    // fixed32 / sfixed32 tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_fixed32_roundtrip() {
        let values: &[u32] = &[0, 1, 255, 256, 65535, u32::MAX, 0xDEAD_BEEF];
        for &v in values {
            let mut buf = Vec::new();
            encode_fixed32(v, &mut buf);
            assert_eq!(buf.len(), 4);
            let decoded = decode_fixed32(&mut buf.as_slice()).unwrap();
            assert_eq!(v, decoded);
        }
    }

    #[test]
    fn test_fixed32_little_endian() {
        let mut buf = Vec::new();
        encode_fixed32(0x01020304, &mut buf);
        assert_eq!(buf, &[0x04, 0x03, 0x02, 0x01]);
    }

    #[test]
    fn test_sfixed32_roundtrip() {
        let values: &[i32] = &[0, 1, -1, 127, -128, i32::MAX, i32::MIN, 0x7FFF_FFFF];
        for &v in values {
            let mut buf = Vec::new();
            encode_sfixed32(v, &mut buf);
            assert_eq!(buf.len(), 4);
            let decoded = decode_sfixed32(&mut buf.as_slice()).unwrap();
            assert_eq!(v, decoded);
        }
    }

    #[test]
    fn test_sfixed32_negative_encoding() {
        // -1i32 is 0xFFFFFFFF in two's complement.
        // Little-endian: [0xFF, 0xFF, 0xFF, 0xFF]
        let mut buf = Vec::new();
        encode_sfixed32(-1, &mut buf);
        assert_eq!(buf, &[0xFF, 0xFF, 0xFF, 0xFF]);
    }

    #[test]
    fn test_fixed32_decode_truncated() {
        let result = decode_fixed32(&mut &[0x01, 0x02, 0x03][..]);
        assert!(result.is_err());
    }

    // -----------------------------------------------------------------------
    // fixed64 / sfixed64 tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_fixed64_roundtrip() {
        let values: &[u64] = &[
            0,
            1,
            255,
            65535,
            u32::MAX as u64,
            u64::MAX,
            0xDEAD_BEEF_CAFE_BABE,
        ];
        for &v in values {
            let mut buf = Vec::new();
            encode_fixed64(v, &mut buf);
            assert_eq!(buf.len(), 8);
            let decoded = decode_fixed64(&mut buf.as_slice()).unwrap();
            assert_eq!(v, decoded);
        }
    }

    #[test]
    fn test_fixed64_little_endian() {
        let mut buf = Vec::new();
        encode_fixed64(0x0102030405060708, &mut buf);
        assert_eq!(buf, &[0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01]);
    }

    #[test]
    fn test_sfixed64_roundtrip() {
        let values: &[i64] = &[0, 1, -1, 127, -128, i64::MAX, i64::MIN];
        for &v in values {
            let mut buf = Vec::new();
            encode_sfixed64(v, &mut buf);
            assert_eq!(buf.len(), 8);
            let decoded = decode_sfixed64(&mut buf.as_slice()).unwrap();
            assert_eq!(v, decoded);
        }
    }

    #[test]
    fn test_sfixed64_negative_encoding() {
        let mut buf = Vec::new();
        encode_sfixed64(-1, &mut buf);
        assert_eq!(buf, &[0xFF; 8]);
    }

    #[test]
    fn test_fixed64_decode_truncated() {
        let result = decode_fixed64(&mut &[0x01; 7][..]);
        assert!(result.is_err());
    }

    // -----------------------------------------------------------------------
    // Decode from empty buffer
    // -----------------------------------------------------------------------

    #[test]
    fn test_decode_empty_buffer() {
        let empty: &[u8] = &[];
        // Fixed-width types
        assert!(decode_float(&mut &empty[..]).is_err());
        assert!(decode_double(&mut &empty[..]).is_err());
        assert!(decode_fixed32(&mut &empty[..]).is_err());
        assert!(decode_fixed64(&mut &empty[..]).is_err());
        assert!(decode_sfixed32(&mut &empty[..]).is_err());
        assert!(decode_sfixed64(&mut &empty[..]).is_err());
        // Varint types
        assert!(decode_int32(&mut &empty[..]).is_err());
        assert!(decode_int64(&mut &empty[..]).is_err());
        assert!(decode_uint32(&mut &empty[..]).is_err());
        assert!(decode_uint64(&mut &empty[..]).is_err());
        assert!(decode_sint32(&mut &empty[..]).is_err());
        assert!(decode_sint64(&mut &empty[..]).is_err());
        assert!(decode_bool(&mut &empty[..]).is_err());
    }

    // -----------------------------------------------------------------------
    // Encoded size constants
    // -----------------------------------------------------------------------

    #[test]
    fn test_encoded_size_constants() {
        assert_eq!(FIXED32_ENCODED_LEN, 4);
        assert_eq!(FIXED64_ENCODED_LEN, 8);
        assert_eq!(BOOL_ENCODED_LEN, 1);
    }

    // -----------------------------------------------------------------------
    // int32 tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_int32_roundtrip() {
        let values: &[i32] = &[0, 1, -1, 127, -128, i32::MAX, i32::MIN, 300, -300];
        for &v in values {
            let mut buf = Vec::new();
            encode_int32(v, &mut buf);
            let decoded = decode_int32(&mut buf.as_slice()).unwrap();
            assert_eq!(v, decoded, "int32 roundtrip failed for {v}");
        }
    }

    #[test]
    fn test_int32_negative_is_ten_bytes() {
        // Negative int32 values sign-extend to 64 bits → 10-byte varint.
        let mut buf = Vec::new();
        encode_int32(-1, &mut buf);
        assert_eq!(buf.len(), 10, "negative int32 should encode to 10 bytes");
        assert_eq!(int32_encoded_len(-1), 10);
    }

    #[test]
    fn test_int32_positive_size() {
        assert_eq!(int32_encoded_len(0), 1);
        assert_eq!(int32_encoded_len(127), 1);
        assert_eq!(int32_encoded_len(128), 2);
        assert_eq!(int32_encoded_len(i32::MAX), 5);
    }

    // -----------------------------------------------------------------------
    // int64 tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_int64_roundtrip() {
        let values: &[i64] = &[0, 1, -1, 127, -128, i64::MAX, i64::MIN, 300, -300];
        for &v in values {
            let mut buf = Vec::new();
            encode_int64(v, &mut buf);
            let decoded = decode_int64(&mut buf.as_slice()).unwrap();
            assert_eq!(v, decoded, "int64 roundtrip failed for {v}");
        }
    }

    #[test]
    fn test_int64_negative_is_ten_bytes() {
        let mut buf = Vec::new();
        encode_int64(-1, &mut buf);
        assert_eq!(buf.len(), 10);
        assert_eq!(int64_encoded_len(-1), 10);
    }

    // -----------------------------------------------------------------------
    // uint32 tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_uint32_roundtrip() {
        let values: &[u32] = &[0, 1, 127, 128, 255, 300, u32::MAX];
        for &v in values {
            let mut buf = Vec::new();
            encode_uint32(v, &mut buf);
            let decoded = decode_uint32(&mut buf.as_slice()).unwrap();
            assert_eq!(v, decoded, "uint32 roundtrip failed for {v}");
        }
    }

    #[test]
    fn test_uint32_encoded_len() {
        assert_eq!(uint32_encoded_len(0), 1);
        assert_eq!(uint32_encoded_len(127), 1);
        assert_eq!(uint32_encoded_len(128), 2);
        assert_eq!(uint32_encoded_len(u32::MAX), 5);
    }

    // -----------------------------------------------------------------------
    // uint64 tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_uint64_roundtrip() {
        let values: &[u64] = &[0, 1, 127, 128, u32::MAX as u64, u64::MAX];
        for &v in values {
            let mut buf = Vec::new();
            encode_uint64(v, &mut buf);
            let decoded = decode_uint64(&mut buf.as_slice()).unwrap();
            assert_eq!(v, decoded, "uint64 roundtrip failed for {v}");
        }
    }

    #[test]
    fn test_uint64_encoded_len() {
        assert_eq!(uint64_encoded_len(0), 1);
        assert_eq!(uint64_encoded_len(u64::MAX), 10);
    }

    // -----------------------------------------------------------------------
    // sint32 tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_sint32_roundtrip() {
        let values: &[i32] = &[0, -1, 1, -2, 2, i32::MAX, i32::MIN, -300, 300];
        for &v in values {
            let mut buf = Vec::new();
            encode_sint32(v, &mut buf);
            let decoded = decode_sint32(&mut buf.as_slice()).unwrap();
            assert_eq!(v, decoded, "sint32 roundtrip failed for {v}");
        }
    }

    #[test]
    fn test_sint32_negative_is_compact() {
        // -1 zigzag-encodes to 1: should fit in 1 byte, unlike int32.
        let mut buf = Vec::new();
        encode_sint32(-1, &mut buf);
        assert_eq!(buf.len(), 1);
        assert_eq!(sint32_encoded_len(-1), 1);

        // i32::MIN zigzag-encodes to u32::MAX (5 bytes).
        assert_eq!(sint32_encoded_len(i32::MIN), 5);
    }

    // -----------------------------------------------------------------------
    // sint64 tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_sint64_roundtrip() {
        let values: &[i64] = &[0, -1, 1, -2, 2, i64::MAX, i64::MIN, -300, 300];
        for &v in values {
            let mut buf = Vec::new();
            encode_sint64(v, &mut buf);
            let decoded = decode_sint64(&mut buf.as_slice()).unwrap();
            assert_eq!(v, decoded, "sint64 roundtrip failed for {v}");
        }
    }

    #[test]
    fn test_sint64_negative_is_compact() {
        let mut buf = Vec::new();
        encode_sint64(-1, &mut buf);
        assert_eq!(buf.len(), 1);
        assert_eq!(sint64_encoded_len(-1), 1);
    }

    // -----------------------------------------------------------------------
    // bool tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_bool_roundtrip() {
        for v in [true, false] {
            let mut buf = Vec::new();
            encode_bool(v, &mut buf);
            assert_eq!(buf.len(), 1, "bool should encode to exactly 1 byte");
            let decoded = decode_bool(&mut buf.as_slice()).unwrap();
            assert_eq!(v, decoded, "bool roundtrip failed for {v}");
        }
    }

    #[test]
    fn test_bool_wire_values() {
        let mut buf = Vec::new();
        encode_bool(true, &mut buf);
        assert_eq!(buf, &[0x01]);

        buf.clear();
        encode_bool(false, &mut buf);
        assert_eq!(buf, &[0x00]);
    }

    #[test]
    fn test_bool_nonzero_decodes_as_true() {
        // Spec: any non-zero varint decodes as true.
        for byte in [0x02u8, 0x7F, 0xFF] {
            // Encode a raw varint whose low byte is `byte` (with continuation
            // bit clear so it's a 1-byte varint).
            let raw = byte & 0x7F;
            let decoded = decode_bool(&mut &[raw][..]).unwrap();
            assert!(decoded, "0x{raw:02X} should decode as true");
        }
    }

    #[test]
    fn test_bool_multibyte_varint_decodes_as_true() {
        // [0x80, 0x01] is a two-byte varint encoding of 128, which is non-zero
        // and must decode as true. Conforming encoders always write 0x00/0x01,
        // but the decoder must accept any non-zero varint per the spec.
        let decoded = decode_bool(&mut &[0x80u8, 0x01][..]).unwrap();
        assert!(decoded);
    }

    #[test]
    fn test_packed_scalar_decoders_match_plain() {
        // Every `decode_*_packed` must agree with its plain counterpart on
        // the same wire bytes — same value, same truncation/zigzag/bool
        // conversion, same buffer advance.
        let raw_values: &[u64] = &[
            0,
            1,
            127,
            128,
            300,
            u64::from(u32::MAX),
            u64::from(u32::MAX) + 1,
            u64::MAX,
        ];
        for &raw in raw_values {
            let mut buf = Vec::new();
            encode_varint(raw, &mut buf);
            assert_eq!(
                decode_int32(&mut buf.as_slice()),
                decode_int32_packed(&mut buf.as_slice()),
                "int32 parity failed for raw {raw}"
            );
            assert_eq!(
                decode_int64(&mut buf.as_slice()),
                decode_int64_packed(&mut buf.as_slice()),
                "int64 parity failed for raw {raw}"
            );
            assert_eq!(
                decode_uint32(&mut buf.as_slice()),
                decode_uint32_packed(&mut buf.as_slice()),
                "uint32 parity failed for raw {raw}"
            );
            assert_eq!(
                decode_uint64(&mut buf.as_slice()),
                decode_uint64_packed(&mut buf.as_slice()),
                "uint64 parity failed for raw {raw}"
            );
            assert_eq!(
                decode_sint32(&mut buf.as_slice()),
                decode_sint32_packed(&mut buf.as_slice()),
                "sint32 parity failed for raw {raw}"
            );
            assert_eq!(
                decode_sint64(&mut buf.as_slice()),
                decode_sint64_packed(&mut buf.as_slice()),
                "sint64 parity failed for raw {raw}"
            );
            assert_eq!(
                decode_bool(&mut buf.as_slice()),
                decode_bool_packed(&mut buf.as_slice()),
                "bool parity failed for raw {raw}"
            );
        }
    }

    // -----------------------------------------------------------------------
    // Varint-type encoded length helpers
    // -----------------------------------------------------------------------

    #[test]
    fn test_varint_encoded_len_consistency() {
        // For each encode function, the encoded byte count must match the
        // corresponding *_encoded_len helper.
        let i32_cases: &[i32] = &[0, 1, -1, 127, 128, i32::MAX, i32::MIN];
        for &v in i32_cases {
            let mut buf = Vec::new();
            encode_int32(v, &mut buf);
            assert_eq!(
                buf.len(),
                int32_encoded_len(v),
                "int32_encoded_len mismatch for {v}"
            );
        }

        let i64_cases: &[i64] = &[0, 1, -1, i64::MAX, i64::MIN];
        for &v in i64_cases {
            let mut buf = Vec::new();
            encode_int64(v, &mut buf);
            assert_eq!(
                buf.len(),
                int64_encoded_len(v),
                "int64_encoded_len mismatch for {v}"
            );
        }

        let u32_cases: &[u32] = &[0, 1, 127, 128, u32::MAX];
        for &v in u32_cases {
            let mut buf = Vec::new();
            encode_uint32(v, &mut buf);
            assert_eq!(
                buf.len(),
                uint32_encoded_len(v),
                "uint32_encoded_len mismatch for {v}"
            );
        }

        let u64_cases: &[u64] = &[0, 1, 127, 128, u64::MAX];
        for &v in u64_cases {
            let mut buf = Vec::new();
            encode_uint64(v, &mut buf);
            assert_eq!(
                buf.len(),
                uint64_encoded_len(v),
                "uint64_encoded_len mismatch for {v}"
            );
        }

        let sint32_cases: &[i32] = &[0, -1, 1, i32::MAX, i32::MIN];
        for &v in sint32_cases {
            let mut buf = Vec::new();
            encode_sint32(v, &mut buf);
            assert_eq!(
                buf.len(),
                sint32_encoded_len(v),
                "sint32_encoded_len mismatch for {v}"
            );
        }

        let sint64_cases: &[i64] = &[0, -1, 1, i64::MAX, i64::MIN];
        for &v in sint64_cases {
            let mut buf = Vec::new();
            encode_sint64(v, &mut buf);
            assert_eq!(
                buf.len(),
                sint64_encoded_len(v),
                "sint64_encoded_len mismatch for {v}"
            );
        }
    }

    // -----------------------------------------------------------------------
    // string tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_string_roundtrip() {
        for s in ["", "hello", "héllo", "世界", "a".repeat(128).as_str()] {
            let mut buf = Vec::new();
            encode_string(s, &mut buf);
            assert_eq!(
                buf.len(),
                string_encoded_len(s),
                "string_encoded_len mismatch"
            );
            let decoded = decode_string(&mut buf.as_slice()).unwrap();
            assert_eq!(s, decoded);
        }
    }

    #[test]
    fn test_string_empty() {
        let mut buf = Vec::new();
        encode_string("", &mut buf);
        // Empty string: varint 0 (1 byte), no payload.
        assert_eq!(buf, &[0x00]);
        assert_eq!(string_encoded_len(""), 1);
        let decoded = decode_string(&mut buf.as_slice()).unwrap();
        assert_eq!(decoded, "");
    }

    #[test]
    fn test_decode_string_to_roundtrip() {
        // `decode_string_to::<S>` must decode identically to `decode_string`
        // for any `ProtoString` type; `String` exercises the identity path.
        for s in ["", "hello", "héllo", "世界", "a".repeat(128).as_str()] {
            let mut buf = Vec::new();
            encode_string(s, &mut buf);
            let decoded: String = decode_string_to(&mut buf.as_slice()).unwrap();
            assert_eq!(s, decoded);
        }
    }

    #[test]
    fn test_decode_string_to_propagates_errors() {
        // Invalid UTF-8 surfaces before the `From<String>` conversion.
        let bad: &[u8] = &[0x02, 0xFF, 0xFE];
        assert_eq!(
            decode_string_to::<String>(&mut &bad[..]),
            Err(DecodeError::InvalidUtf8)
        );
        // Truncated payload is reported as EOF.
        let short: &[u8] = &[0x04, 0x61, 0x62];
        assert_eq!(
            decode_string_to::<String>(&mut &short[..]),
            Err(DecodeError::UnexpectedEof)
        );
    }

    #[test]
    fn test_string_invalid_utf8() {
        // Length prefix = 2, payload = two invalid UTF-8 bytes.
        let buf: &[u8] = &[0x02, 0xFF, 0xFE];
        assert_eq!(decode_string(&mut &buf[..]), Err(DecodeError::InvalidUtf8));
    }

    #[test]
    fn test_string_truncated() {
        // Length prefix says 4 bytes but buffer only has 2.
        let buf: &[u8] = &[0x04, 0x61, 0x62];
        assert_eq!(
            decode_string(&mut &buf[..]),
            Err(DecodeError::UnexpectedEof)
        );
    }

    // -----------------------------------------------------------------------
    // bytes tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_bytes_roundtrip() {
        for b in [&[][..], &[0x00, 0xFF, 0x80], &[0u8; 128]] {
            let mut buf = Vec::new();
            encode_bytes(b, &mut buf);
            assert_eq!(
                buf.len(),
                bytes_encoded_len(b),
                "bytes_encoded_len mismatch"
            );
            let decoded = decode_bytes(&mut buf.as_slice()).unwrap();
            assert_eq!(b, decoded.as_slice());
        }
    }

    #[test]
    fn test_bytes_empty() {
        let mut buf = Vec::new();
        encode_bytes(&[], &mut buf);
        assert_eq!(buf, &[0x00]);
        assert_eq!(bytes_encoded_len(&[]), 1);
        let decoded = decode_bytes(&mut buf.as_slice()).unwrap();
        assert!(decoded.is_empty());
    }

    #[test]
    fn test_bytes_truncated() {
        // Length prefix says 5 bytes but buffer only has 2.
        let buf: &[u8] = &[0x05, 0xAA, 0xBB];
        assert_eq!(decode_bytes(&mut &buf[..]), Err(DecodeError::UnexpectedEof));
    }

    #[test]
    fn decode_bytes_to_keeps_borrowed_payload_by_default() {
        let mut wire = Vec::new();
        encode_bytes(b"borrowed", &mut wire);
        let mut input = Bytes::from(wire);

        let decoded = decode_bytes_to::<PayloadOwnership>(&mut input).unwrap();

        assert_eq!(decoded.bytes, b"borrowed");
        assert!(!decoded.was_owned);
        assert!(input.is_empty());
    }

    #[test]
    fn decode_bytes_to_can_share_owned_payload_for_custom_type() {
        let mut wire = Vec::new();
        encode_bytes(b"shared", &mut wire);
        encode_bytes(b"tail", &mut wire);
        let expected_remaining = wire[1 + b"shared".len()..].to_vec();
        let mut input = Bytes::from(wire);
        let payload_ptr = input.as_ptr() as usize + 1;

        let decoded = decode_bytes_to::<SharedBytes>(&mut input).unwrap();

        assert_eq!(&decoded.0[..], b"shared");
        assert_eq!(decoded.0.as_ptr() as usize, payload_ptr);
        assert_eq!(input.as_ref(), expected_remaining.as_slice());

        // An input without Bytes-backed storage still decodes correctly; it
        // just cannot share the source allocation.
        let mut slice_wire = Vec::new();
        encode_bytes(b"copied", &mut slice_wire);
        let mut slice = slice_wire.as_slice();
        let copied = decode_bytes_to::<SharedBytes>(&mut slice).unwrap();
        assert_eq!(&copied.0[..], b"copied");
        assert!(slice.is_empty());
    }

    #[test]
    fn decode_bytes_to_uses_owned_preference_for_bytes() {
        let mut wire = Vec::new();
        encode_bytes(b"shared", &mut wire);
        let mut input = Bytes::from(wire);
        let payload_ptr = input.as_ptr() as usize + 1;

        let decoded = decode_bytes_to::<Bytes>(&mut input).unwrap();

        assert_eq!(&decoded[..], b"shared");
        assert_eq!(decoded.as_ptr() as usize, payload_ptr);
        assert!(input.is_empty());

        let mut empty = Bytes::from_static(&[0]);
        let decoded = decode_bytes_to::<Bytes>(&mut empty).unwrap();
        assert!(decoded.is_empty());
        assert!(empty.is_empty());
    }

    #[test]
    fn decode_bytes_to_owned_preference_rejects_truncated_payload() {
        let mut input: &[u8] = &[0x04, 0xAA, 0xBB];
        assert!(matches!(
            decode_bytes_to::<SharedBytes>(&mut input),
            Err(DecodeError::UnexpectedEof)
        ));
    }

    #[test]
    fn decode_bytes_to_owned_preference_reads_chained_input() {
        let mut wire = Vec::new();
        encode_bytes(b"first", &mut wire);
        encode_bytes(b"straddles", &mut wire);
        let split = 1 + b"first".len() + 4;
        let head = Bytes::copy_from_slice(&wire[..split]);
        let tail = Bytes::copy_from_slice(&wire[split..]);
        let first_ptr = head.as_ptr() as usize + 1;
        let mut input = head.chain(tail);

        // A field inside one chunk shares that chunk.
        let first = decode_bytes_to::<SharedBytes>(&mut input).unwrap();
        assert_eq!(&first.0[..], b"first");
        assert_eq!(first.0.as_ptr() as usize, first_ptr);

        // A field that spans two chunks is copied into one `Bytes`.
        let second = decode_bytes_to::<SharedBytes>(&mut input).unwrap();
        assert_eq!(&second.0[..], b"straddles");
        assert!(!input.has_remaining());
    }

    #[test]
    fn custom_bytes_map_value_shares_the_input() {
        use crate::map_codec::{merge_entry, Int32, ProtoBytesMap};

        // One length-prefixed map entry: key 1, value "value".
        let entry = [&[0x08, 0x01, 0x12, 0x05][..], b"value"].concat();
        let mut wire = Vec::new();
        encode_bytes(&entry, &mut wire);
        let mut input = Bytes::from(wire);
        let input_range = input.as_ptr() as usize..input.as_ptr() as usize + input.len();
        let limit = core::cell::Cell::new(crate::DEFAULT_UNKNOWN_FIELD_LIMIT);
        let ctx = crate::DecodeContext::new(crate::RECURSION_LIMIT, &limit);

        let mut map = std::collections::HashMap::<i32, SharedBytes>::new();
        merge_entry::<Int32, ProtoBytesMap<SharedBytes>, _>(&mut map, &mut input, ctx).unwrap();

        let value = &map[&1];
        assert_eq!(&value.0[..], b"value");
        assert!(input_range.contains(&(value.0.as_ptr() as usize)));
    }

    #[test]
    fn empty_bytes_field_at_the_end_of_the_input_does_not_retain_it() {
        // One field of length zero, which is also the end of the input.
        let whole = Bytes::from(vec![0u8]);

        let mut input = whole.clone();
        let custom = decode_bytes_to::<SharedBytes>(&mut input).unwrap();
        drop(input);
        assert!(custom.0.is_empty());
        assert!(whole.is_unique(), "the empty value holds the input");

        let mut input = whole.clone();
        let builtin = decode_bytes_to_bytes(&mut input).unwrap();
        drop(input);
        assert!(builtin.is_empty());
        assert!(whole.is_unique(), "the empty value holds the input");
    }

    #[test]
    fn test_decode_bytes_to_bytes_zero_copy_from_bytes() {
        let mut enc = Vec::new();
        encode_bytes(b"\xDE\xAD\xBE\xEF", &mut enc);
        let mut buf = Bytes::from(enc);
        let payload_ptr = buf.as_ptr() as usize + 1;
        let out = decode_bytes_to_bytes(&mut buf).unwrap();
        assert_eq!(&out[..], b"\xDE\xAD\xBE\xEF");
        // copy_to_bytes on a Bytes input is split_to: the result aliases the
        // source buffer rather than allocating a copy.
        assert_eq!(out.as_ptr() as usize, payload_ptr);
        assert!(buf.is_empty());
    }

    #[test]
    fn test_decode_bytes_to_bytes_from_slice() {
        let mut enc = Vec::new();
        encode_bytes(b"hello", &mut enc);
        let out = decode_bytes_to_bytes(&mut enc.as_slice()).unwrap();
        assert_eq!(&out[..], b"hello");
    }

    #[test]
    fn test_decode_bytes_to_bytes_empty() {
        let mut buf = Bytes::from_static(&[0x00]);
        let out = decode_bytes_to_bytes(&mut buf).unwrap();
        assert!(out.is_empty());
        assert!(buf.is_empty());
    }

    #[test]
    fn test_decode_bytes_to_bytes_truncated() {
        let buf: &[u8] = &[0x05, 0xAA, 0xBB];
        assert_eq!(
            decode_bytes_to_bytes(&mut &buf[..]),
            Err(DecodeError::UnexpectedEof)
        );
    }

    // -----------------------------------------------------------------------
    // merge_string tests
    // -----------------------------------------------------------------------

    #[test]
    fn merge_string_reuses_allocation() {
        // Pre-allocate a string with known capacity.
        let mut value = String::with_capacity(64);
        value.push_str("old content");
        let ptr_before = value.as_ptr();

        let mut buf = Vec::new();
        encode_string("hello", &mut buf);
        merge_string(&mut value, &mut buf.as_slice()).unwrap();

        assert_eq!(value, "hello");
        // The allocation should be reused (same base pointer) since
        // "hello" (5 bytes) fits within the 64-byte capacity.
        assert_eq!(value.as_ptr(), ptr_before);
    }

    #[test]
    fn merge_string_empty() {
        let mut value = String::from("existing");
        let mut buf = Vec::new();
        encode_string("", &mut buf);
        merge_string(&mut value, &mut buf.as_slice()).unwrap();
        assert_eq!(value, "");
    }

    #[test]
    fn merge_string_invalid_utf8() {
        let mut value = String::from("valid");
        let buf: &[u8] = &[0x02, 0xFF, 0xFE];
        let result = merge_string(&mut value, &mut &buf[..]);
        assert_eq!(result, Err(DecodeError::InvalidUtf8));
        // Value should be left in a valid (empty) state.
        assert!(value.is_empty());
    }

    #[test]
    fn merge_string_truncated() {
        let mut value = String::from("existing");
        let buf: &[u8] = &[0x04, 0x61, 0x62];
        let result = merge_string(&mut value, &mut &buf[..]);
        assert_eq!(result, Err(DecodeError::UnexpectedEof));
        // Value should be preserved on UnexpectedEof (error returned before
        // any mutation).
        assert_eq!(value, "existing");
    }

    #[test]
    fn merge_string_roundtrip() {
        for s in ["", "hello", "héllo", "世界", &"a".repeat(128)] {
            let mut buf = Vec::new();
            encode_string(s, &mut buf);
            let mut value = String::new();
            merge_string(&mut value, &mut buf.as_slice()).unwrap();
            assert_eq!(s, value);
        }
    }

    // -----------------------------------------------------------------------
    // merge_bytes tests
    // -----------------------------------------------------------------------

    #[test]
    fn merge_bytes_reuses_allocation() {
        let mut value = Vec::with_capacity(64);
        value.extend_from_slice(b"old content");
        let ptr_before = value.as_ptr();

        let mut buf = Vec::new();
        encode_bytes(&[0xDE, 0xAD], &mut buf);
        merge_bytes(&mut value, &mut buf.as_slice()).unwrap();

        assert_eq!(value, &[0xDE, 0xAD]);
        assert_eq!(value.as_ptr(), ptr_before);
    }

    #[test]
    fn merge_bytes_empty() {
        let mut value = vec![1, 2, 3];
        let mut buf = Vec::new();
        encode_bytes(&[], &mut buf);
        merge_bytes(&mut value, &mut buf.as_slice()).unwrap();
        assert!(value.is_empty());
    }

    #[test]
    fn merge_bytes_truncated() {
        let mut value = vec![0xAA];
        let buf: &[u8] = &[0x05, 0xAA, 0xBB];
        let result = merge_bytes(&mut value, &mut &buf[..]);
        assert_eq!(result, Err(DecodeError::UnexpectedEof));
        // Value should be preserved on UnexpectedEof.
        assert_eq!(value, &[0xAA]);
    }

    #[test]
    fn merge_bytes_roundtrip() {
        for b in [&[][..], &[0x00, 0xFF, 0x80], &[0u8; 128]] {
            let mut buf = Vec::new();
            encode_bytes(b, &mut buf);
            let mut value = Vec::new();
            merge_bytes(&mut value, &mut buf.as_slice()).unwrap();
            assert_eq!(b, value.as_slice());
        }
    }

    // -----------------------------------------------------------------------
    // copy_into_spare: chunked, panicking, and over-reporting sources
    // -----------------------------------------------------------------------

    // A nested module so CI's Miri job can select these by name alongside the
    // size_cache tests (`-- size_cache copy_into_spare`).
    mod copy_into_spare {
        use super::*;

        /// A `Buf` over fixed chunks that can misbehave on demand: `chunk()`
        /// panics once `panic_after` bytes have been consumed, `advance()`
        /// panics once it would push the consumed count past
        /// `panic_in_advance_after`, and `remaining()` reports `over_report`
        /// bytes more than the chunks actually hold.
        struct ChunkedBuf {
            chunks: Vec<Vec<u8>>,
            pos: usize,
            consumed: usize,
            panic_after: usize,
            panic_in_advance_after: usize,
            over_report: usize,
        }

        impl ChunkedBuf {
            fn new(chunks: &[&[u8]]) -> Self {
                Self {
                    chunks: chunks.iter().map(|c| c.to_vec()).collect(),
                    pos: 0,
                    consumed: 0,
                    panic_after: usize::MAX,
                    panic_in_advance_after: usize::MAX,
                    over_report: 0,
                }
            }
        }

        impl Buf for ChunkedBuf {
            fn remaining(&self) -> usize {
                self.chunks.iter().map(Vec::len).sum::<usize>() - self.pos + self.over_report
            }

            fn chunk(&self) -> &[u8] {
                assert!(
                    self.consumed < self.panic_after,
                    "chunk() called after {} bytes",
                    self.consumed
                );
                self.chunks.first().map_or(&[], |c| &c[self.pos..])
            }

            fn advance(&mut self, cnt: usize) {
                assert!(
                    self.consumed + cnt <= self.panic_in_advance_after,
                    "advance({cnt}) called after {} bytes",
                    self.consumed
                );
                self.pos += cnt;
                self.consumed += cnt;
                while self.chunks.first().is_some_and(|c| c.len() <= self.pos) {
                    self.pos -= self.chunks.remove(0).len();
                }
            }
        }

        /// `wire` split into a one-byte length prefix and two payload chunks.
        fn split(wire: &[u8]) -> ChunkedBuf {
            ChunkedBuf::new(&[&wire[..1], &wire[1..4], &wire[4..]])
        }

        #[cfg(feature = "std")]
        fn unwinds<R>(f: impl FnOnce() -> R) -> bool {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err()
        }

        #[test]
        fn appends_across_chunks() {
            let mut buf = ChunkedBuf::new(&[b"ab", b"cde", b"f"]);
            let mut dst = vec![0x10, 0x11];
            copy_into_spare(&mut buf, &mut dst, 5);
            assert_eq!(dst, [0x10, 0x11, b'a', b'b', b'c', b'd', b'e']);
            assert_eq!(buf.chunk(), b"f");
            assert_eq!(buf.remaining(), 1);
        }

        #[test]
        fn chunked_source_decodes_and_merges() {
            let payload = b"h\xC3\xA9llo!";
            let mut wire = Vec::new();
            encode_bytes(payload, &mut wire);

            assert_eq!(decode_bytes(&mut split(&wire)).unwrap(), payload);
            assert_eq!(decode_string(&mut split(&wire)).unwrap(), "héllo!");
            let mut bytes = vec![0xAA; 3];
            merge_bytes(&mut bytes, &mut split(&wire)).unwrap();
            assert_eq!(bytes, payload);
            let mut string = String::from("previous");
            merge_string(&mut string, &mut split(&wire)).unwrap();
            assert_eq!(string, "héllo!");
        }

        #[test]
        fn chunked_source_invalid_utf8_is_rejected_after_copy() {
            // Non-contiguous, so validation runs on the owned copy rather
            // than against the source chunk.
            let mut wire = Vec::new();
            encode_bytes(b"ab\xFF\xFEcd", &mut wire);

            assert_eq!(
                decode_string(&mut split(&wire)),
                Err(DecodeError::InvalidUtf8)
            );
            let mut string = String::from("previous");
            assert_eq!(
                merge_string(&mut string, &mut split(&wire)),
                Err(DecodeError::InvalidUtf8)
            );
            assert!(string.is_empty());
        }

        #[cfg(feature = "std")]
        #[test]
        fn merge_bytes_unwind_mid_copy_leaves_value_empty() {
            let mut buf = ChunkedBuf::new(&[b"\x06ab", b"cd", b"ef"]);
            buf.panic_after = 5; // after the length prefix + "abcd"
            let mut value = Vec::with_capacity(16);
            value.extend_from_slice(b"previous content");
            assert!(unwinds(|| merge_bytes(&mut value, &mut buf)));
            assert!(value.is_empty());
            assert!(value.capacity() >= 16);
        }

        #[cfg(feature = "std")]
        #[test]
        fn merge_string_unwind_mid_copy_leaves_value_empty() {
            let mut buf = ChunkedBuf::new(&[b"\x06ab", b"cd", b"ef"]);
            buf.panic_after = 5;
            let mut value = String::from("previous content");
            assert!(unwinds(|| merge_string(&mut value, &mut buf)));
            assert!(value.is_empty());
        }

        #[cfg(feature = "std")]
        #[test]
        fn unwind_in_advance_leaves_value_empty() {
            // `advance()` unwinds after "abcd" have already been copied into
            // spare capacity but before that progress is recorded — the
            // widest window of written-but-unpublished bytes.
            let mut buf = ChunkedBuf::new(&[b"\x06ab", b"cd", b"ef"]);
            buf.panic_in_advance_after = 4;
            let mut value = vec![0xAA; 8];
            assert!(unwinds(|| merge_bytes(&mut value, &mut buf)));
            assert!(value.is_empty());
        }

        #[cfg(feature = "std")]
        #[test]
        fn decode_unwind_mid_copy_drops_partial_vec() {
            // The destination is a local `Vec` whose spare capacity is
            // partially written when the unwind drops it; under Miri this
            // checks that the drop touches nothing uninitialised.
            let mut buf = ChunkedBuf::new(&[b"\x06ab", b"cd", b"ef"]);
            buf.panic_after = 5;
            assert!(unwinds(|| decode_bytes(&mut buf)));
            let mut buf = ChunkedBuf::new(&[b"\x06ab", b"cd", b"ef"]);
            buf.panic_after = 5;
            assert!(unwinds(|| decode_string(&mut buf)));
        }

        #[cfg(feature = "std")]
        #[test]
        fn over_reporting_buf_panics_without_publishing_length() {
            // `remaining()` promises 6 bytes but the chunks hold only 4 after
            // the length prefix, so `chunk()` runs dry mid-copy.
            let mut buf = ChunkedBuf::new(&[b"\x06ab", b"cd"]);
            buf.over_report = 2;
            let mut value = vec![0xAA; 8];
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                merge_bytes(&mut value, &mut buf)
            }));
            let msg = r.unwrap_err();
            let msg = msg.downcast_ref::<String>().map_or("", String::as_str);
            assert!(msg.contains("2 bytes still to read"), "{msg}");
            assert!(value.is_empty());
        }
    }

    // -----------------------------------------------------------------------
    // borrow_str / borrow_bytes tests
    // -----------------------------------------------------------------------

    #[test]
    fn borrow_str_valid_borrows_from_source() {
        // Encode "hello" and verify the borrowed slice points into the same bytes.
        let mut encoded = Vec::new();
        encode_string("hello", &mut encoded);
        let source: &[u8] = &encoded;
        let mut cur: &[u8] = source;
        let s = borrow_str(&mut cur).unwrap();
        assert_eq!(s, "hello");
        // Verify zero-copy: the returned &str must be a sub-slice of the input buffer.
        assert!(core::ptr::eq(s.as_bytes().as_ptr(), source[1..].as_ptr()));
        // Cursor should be advanced past the string payload.
        assert!(cur.is_empty());
    }

    #[test]
    fn borrow_str_empty_string() {
        let mut encoded = Vec::new();
        encode_string("", &mut encoded);
        let mut cur: &[u8] = &encoded;
        let s = borrow_str(&mut cur).unwrap();
        assert_eq!(s, "");
        assert!(cur.is_empty());
    }

    #[test]
    fn borrow_str_advances_cursor() {
        // Two strings back-to-back; each borrow_str call should advance past its own payload.
        let mut encoded = Vec::new();
        encode_string("ab", &mut encoded);
        encode_string("cd", &mut encoded);
        let mut cur: &[u8] = &encoded;
        assert_eq!(borrow_str(&mut cur).unwrap(), "ab");
        assert_eq!(borrow_str(&mut cur).unwrap(), "cd");
        assert!(cur.is_empty());
    }

    #[test]
    fn borrow_str_invalid_utf8_returns_error() {
        // Length prefix 2, then two invalid UTF-8 bytes.
        let buf: &[u8] = &[0x02, 0xFF, 0xFE];
        let mut cur: &[u8] = buf;
        assert_eq!(borrow_str(&mut cur), Err(DecodeError::InvalidUtf8));
        // Cursor is advanced past the bytes even on error.
        assert!(cur.is_empty());
    }

    #[test]
    fn borrow_str_truncated_returns_eof() {
        let buf: &[u8] = &[0x04, 0x61, 0x62]; // length 4, only 2 bytes
        let mut cur: &[u8] = buf;
        assert_eq!(borrow_str(&mut cur), Err(DecodeError::UnexpectedEof));
    }

    #[test]
    fn borrow_bytes_valid_borrows_from_source() {
        let mut encoded = Vec::new();
        encode_bytes(&[0xDE, 0xAD, 0xBE, 0xEF], &mut encoded);
        let source: &[u8] = &encoded;
        let mut cur: &[u8] = source;
        let b = borrow_bytes(&mut cur).unwrap();
        assert_eq!(b, &[0xDE, 0xAD, 0xBE, 0xEF]);
        // Verify zero-copy: the returned &[u8] must be a sub-slice of the input buffer.
        assert!(core::ptr::eq(b.as_ptr(), source[1..].as_ptr()));
        assert!(cur.is_empty());
    }

    #[test]
    fn borrow_bytes_empty() {
        let mut encoded = Vec::new();
        encode_bytes(&[], &mut encoded);
        let mut cur: &[u8] = &encoded;
        let b = borrow_bytes(&mut cur).unwrap();
        assert!(b.is_empty());
        assert!(cur.is_empty());
    }

    #[test]
    fn borrow_bytes_advances_cursor() {
        let mut encoded = Vec::new();
        encode_bytes(&[1, 2], &mut encoded);
        encode_bytes(&[3, 4, 5], &mut encoded);
        let mut cur: &[u8] = &encoded;
        assert_eq!(borrow_bytes(&mut cur).unwrap(), &[1, 2]);
        assert_eq!(borrow_bytes(&mut cur).unwrap(), &[3, 4, 5]);
        assert!(cur.is_empty());
    }

    #[test]
    fn borrow_bytes_truncated_returns_eof() {
        let buf: &[u8] = &[0x05, 0xAA, 0xBB]; // length 5, only 2 bytes
        let mut cur: &[u8] = buf;
        assert_eq!(borrow_bytes(&mut cur), Err(DecodeError::UnexpectedEof));
    }

    // -----------------------------------------------------------------------
    // borrow_group tests
    // -----------------------------------------------------------------------

    /// Helper: build a byte buffer with the given tag+value pairs followed
    /// by an EndGroup tag for `group_field_number`.
    fn build_group_bytes(
        fields: &[(u32, crate::encoding::WireType, &[u8])],
        group_field_number: u32,
    ) -> Vec<u8> {
        use crate::encoding::Tag;
        let mut buf = Vec::new();
        for &(fnum, wt, data) in fields {
            Tag::new(fnum, wt).encode(&mut buf);
            buf.extend_from_slice(data);
        }
        Tag::new(group_field_number, crate::encoding::WireType::EndGroup).encode(&mut buf);
        buf
    }

    #[test]
    fn borrow_group_empty() {
        // Group with no fields: just EndGroup(1).
        let data = build_group_bytes(&[], 1);
        let mut cur: &[u8] = &data;
        let body = borrow_group(&mut cur, 1, crate::RECURSION_LIMIT).unwrap();
        assert!(body.is_empty());
        assert!(cur.is_empty());
    }

    #[test]
    fn borrow_group_one_varint_field() {
        // Group with one varint field (field 2 = 150).
        let mut varint_buf = Vec::new();
        crate::encoding::encode_varint(150, &mut varint_buf);
        let data = build_group_bytes(&[(2, crate::encoding::WireType::Varint, &varint_buf)], 1);
        let mut cur: &[u8] = &data;
        let body = borrow_group(&mut cur, 1, crate::RECURSION_LIMIT).unwrap();

        // Body should contain the tag for field 2 + the varint 150.
        let expected_body_len = data.len() - crate::encoding::varint_len(((1u64) << 3) | 4);
        assert_eq!(body.len(), expected_body_len);
        assert!(cur.is_empty());

        // Verify the body can be decoded as field 2 = 150.
        let mut body_cur = body;
        let tag = crate::encoding::Tag::decode(&mut body_cur).unwrap();
        assert_eq!(tag.field_number(), 2);
        assert_eq!(crate::encoding::decode_varint(&mut body_cur).unwrap(), 150);
        assert!(body_cur.is_empty());
    }

    #[test]
    fn borrow_group_nested_group() {
        // Outer group (field 1) containing an inner group (field 3) with a
        // varint field (field 4 = 42), then EndGroup(3), then EndGroup(1).
        use crate::encoding::{Tag, WireType};
        let mut data = Vec::new();
        // Inner group: StartGroup(3), varint field 4 = 42, EndGroup(3)
        Tag::new(3, WireType::StartGroup).encode(&mut data);
        Tag::new(4, WireType::Varint).encode(&mut data);
        crate::encoding::encode_varint(42, &mut data);
        Tag::new(3, WireType::EndGroup).encode(&mut data);
        // Outer EndGroup(1)
        Tag::new(1, WireType::EndGroup).encode(&mut data);

        let mut cur: &[u8] = &data;
        let body = borrow_group(&mut cur, 1, crate::RECURSION_LIMIT).unwrap();
        assert!(cur.is_empty());

        // Body should contain the entire inner group (StartGroup through
        // EndGroup for field 3).
        assert!(!body.is_empty());

        // Verify inner group can be parsed from the body.
        let mut body_cur = body;
        let inner_tag = crate::encoding::Tag::decode(&mut body_cur).unwrap();
        assert_eq!(inner_tag.field_number(), 3);
        assert_eq!(inner_tag.wire_type(), WireType::StartGroup);
        let inner_body = borrow_group(&mut body_cur, 3, crate::RECURSION_LIMIT).unwrap();
        assert!(body_cur.is_empty());

        // Inner body: field 4 = 42
        let mut inner_cur = inner_body;
        let f4_tag = crate::encoding::Tag::decode(&mut inner_cur).unwrap();
        assert_eq!(f4_tag.field_number(), 4);
        assert_eq!(crate::encoding::decode_varint(&mut inner_cur).unwrap(), 42);
        assert!(inner_cur.is_empty());
    }

    #[test]
    fn borrow_group_mismatched_end() {
        // EndGroup with wrong field number.
        use crate::encoding::{Tag, WireType};
        let mut data = Vec::new();
        Tag::new(99, WireType::EndGroup).encode(&mut data);

        let mut cur: &[u8] = &data;
        assert_eq!(
            borrow_group(&mut cur, 1, crate::RECURSION_LIMIT),
            Err(DecodeError::InvalidEndGroup(99))
        );
    }

    #[test]
    fn borrow_group_truncated() {
        // Buffer ends without EndGroup.
        use crate::encoding::{Tag, WireType};
        let mut data = Vec::new();
        Tag::new(2, WireType::Varint).encode(&mut data);
        crate::encoding::encode_varint(42, &mut data);
        // No EndGroup tag.

        let mut cur: &[u8] = &data;
        assert_eq!(
            borrow_group(&mut cur, 1, crate::RECURSION_LIMIT),
            Err(DecodeError::UnexpectedEof)
        );
    }

    #[test]
    fn borrow_group_empty_buffer() {
        let mut cur: &[u8] = &[];
        assert_eq!(
            borrow_group(&mut cur, 1, crate::RECURSION_LIMIT),
            Err(DecodeError::UnexpectedEof)
        );
    }

    #[test]
    fn borrow_group_trailing_data_preserved() {
        // Group followed by extra data that should remain in the buffer.
        use crate::encoding::{Tag, WireType};
        let mut data = Vec::new();
        Tag::new(1, WireType::EndGroup).encode(&mut data);
        data.extend_from_slice(&[0xDE, 0xAD]); // trailing bytes

        let mut cur: &[u8] = &data;
        let body = borrow_group(&mut cur, 1, crate::RECURSION_LIMIT).unwrap();
        assert!(body.is_empty());
        assert_eq!(cur, &[0xDE, 0xAD]);
    }

    #[test]
    fn borrow_group_nested_start_group_respects_depth_limit() {
        // Group body contains a nested StartGroup(2)..EndGroup(2). With
        // depth=0, scanning past the nested group must fail with
        // RecursionLimitExceeded (it requires one level of depth budget).
        use crate::encoding::{Tag, WireType};
        let mut data = Vec::new();
        Tag::new(2, WireType::StartGroup).encode(&mut data);
        Tag::new(2, WireType::EndGroup).encode(&mut data);
        Tag::new(1, WireType::EndGroup).encode(&mut data);

        let mut cur: &[u8] = &data;
        assert_eq!(
            borrow_group(&mut cur, 1, 0),
            Err(DecodeError::RecursionLimitExceeded)
        );

        // With depth=1, the nested group (one level deep) is skippable.
        let mut cur: &[u8] = &data;
        let body = borrow_group(&mut cur, 1, 1).unwrap();
        assert!(!body.is_empty());
        assert!(cur.is_empty());
    }

    // --- 32-bit specific tests ---
    // These exercise the `MessageTooLarge` error path in decode functions where
    // a varint length prefix exceeds `usize::MAX`. On 64-bit targets, `usize`
    // is as wide as `u64` so `usize::try_from(u64)` never fails; the error is
    // only reachable on 32-bit (or narrower) targets.

    /// Varint encoding of 0x1_0000_0000 (u32::MAX + 1) — exceeds 32-bit usize.
    #[cfg(target_pointer_width = "32")]
    const OVERSIZED_VARINT: &[u8] = &[0x80, 0x80, 0x80, 0x80, 0x10];

    #[test]
    #[cfg(target_pointer_width = "32")]
    fn decode_string_rejects_oversized_length_on_32bit() {
        let mut buf = OVERSIZED_VARINT;
        assert_eq!(decode_string(&mut buf), Err(DecodeError::MessageTooLarge));
    }

    #[test]
    #[cfg(target_pointer_width = "32")]
    fn decode_bytes_rejects_oversized_length_on_32bit() {
        let mut buf = OVERSIZED_VARINT;
        assert_eq!(decode_bytes(&mut buf), Err(DecodeError::MessageTooLarge));
    }

    #[test]
    #[cfg(target_pointer_width = "32")]
    fn merge_string_rejects_oversized_length_on_32bit() {
        let mut value = String::new();
        let mut buf = OVERSIZED_VARINT;
        assert_eq!(
            merge_string(&mut value, &mut buf),
            Err(DecodeError::MessageTooLarge)
        );
    }

    #[test]
    #[cfg(target_pointer_width = "32")]
    fn merge_bytes_rejects_oversized_length_on_32bit() {
        let mut value = Vec::new();
        let mut buf = OVERSIZED_VARINT;
        assert_eq!(
            merge_bytes(&mut value, &mut buf),
            Err(DecodeError::MessageTooLarge)
        );
    }

    #[test]
    #[cfg(target_pointer_width = "32")]
    fn borrow_str_rejects_oversized_length_on_32bit() {
        let mut buf: &[u8] = OVERSIZED_VARINT;
        assert_eq!(borrow_str(&mut buf), Err(DecodeError::MessageTooLarge));
    }

    #[test]
    #[cfg(target_pointer_width = "32")]
    fn borrow_bytes_rejects_oversized_length_on_32bit() {
        let mut buf: &[u8] = OVERSIZED_VARINT;
        assert_eq!(borrow_bytes(&mut buf), Err(DecodeError::MessageTooLarge));
    }

    // -----------------------------------------------------------------------
    // bulk packed fixed-width extender tests
    // -----------------------------------------------------------------------

    /// Differential harness: the bulk extender must agree with the
    /// per-element decoder on every payload, valid or not.
    fn check_bulk_double(payload: &[u8]) {
        let mut bulk = Vec::new();
        let bulk_res = extend_packed_double(payload, &mut bulk);
        let mut elems = Vec::new();
        let mut cur = payload;
        let elem_res = loop {
            if cur.is_empty() {
                break Ok(());
            }
            match decode_double(&mut cur) {
                Ok(v) => elems.push(v),
                Err(e) => break Err(e),
            }
        };
        let bulk_ok = bulk_res.is_ok();
        assert_eq!(
            bulk_res.err(),
            elem_res.err(),
            "accept/reject and error-variant parity"
        );
        if bulk_ok {
            assert_eq!(bulk.len(), elems.len());
            for (a, b) in bulk.iter().zip(&elems) {
                assert_eq!(a.to_bits(), b.to_bits(), "bit-exact element parity");
            }
        }
    }

    #[test]
    fn test_extend_packed_double_matches_per_element() {
        let mut payload = Vec::new();
        for v in [
            0.0f64,
            -0.0,
            1.0,
            -1.5,
            f64::NAN,
            f64::INFINITY,
            f64::MIN_POSITIVE,
            1.0e308,
        ] {
            encode_double(v, &mut payload);
        }
        check_bulk_double(&payload);
        check_bulk_double(&[]);
        // Misaligned payloads: every truncation of a valid payload.
        for cut in 1..payload.len() {
            check_bulk_double(&payload[..cut]);
        }
    }

    #[test]
    fn test_extend_packed_double_error_leaves_out_unmodified() {
        let mut out = vec![42.0f64];
        let misaligned = [0u8; 9];
        assert!(extend_packed_double(&misaligned, &mut out).is_err());
        assert_eq!(out, vec![42.0], "failed decode must not partially extend");
    }

    #[test]
    fn test_extend_packed_double_appends() {
        let mut payload = Vec::new();
        encode_double(2.5, &mut payload);
        let mut out = vec![1.0f64];
        extend_packed_double(&payload, &mut out).unwrap();
        assert_eq!(
            out,
            vec![1.0, 2.5],
            "extender appends after existing elements"
        );
    }

    #[test]
    fn test_extend_packed_fixed32_family_roundtrip() {
        let mut p32 = Vec::new();
        for v in [0u32, 1, 0xDEAD_BEEF, u32::MAX] {
            encode_fixed32(v, &mut p32);
        }
        let mut out_u32 = Vec::new();
        extend_packed_fixed32(&p32, &mut out_u32).unwrap();
        assert_eq!(out_u32, vec![0, 1, 0xDEAD_BEEF, u32::MAX]);

        let mut out_i32 = Vec::new();
        extend_packed_sfixed32(&p32, &mut out_i32).unwrap();
        assert_eq!(out_i32, vec![0, 1, 0xDEAD_BEEFu32 as i32, -1]);

        let mut out_f32 = Vec::new();
        extend_packed_float(&p32, &mut out_f32).unwrap();
        assert_eq!(out_f32.len(), 4);
        assert!(extend_packed_float(&p32[..5], &mut Vec::new()).is_err());
    }

    #[test]
    fn test_extend_packed_fixed64_family_roundtrip() {
        let mut p64 = Vec::new();
        for v in [0u64, 1, u64::MAX] {
            encode_fixed64(v, &mut p64);
        }
        let mut out_u64 = Vec::new();
        extend_packed_fixed64(&p64, &mut out_u64).unwrap();
        assert_eq!(out_u64, vec![0, 1, u64::MAX]);

        let mut out_i64 = Vec::new();
        extend_packed_sfixed64(&p64, &mut out_i64).unwrap();
        assert_eq!(out_i64, vec![0, 1, -1]);
        assert!(extend_packed_sfixed64(&p64[..23], &mut Vec::new()).is_err());
    }

    // -----------------------------------------------------------------------
    // bulk packed varint extender tests
    // -----------------------------------------------------------------------

    fn per_element_u32(payload: &[u8]) -> Result<Vec<u32>, DecodeError> {
        let mut out = Vec::new();
        let mut cur = payload;
        while !cur.is_empty() {
            out.push(decode_uint32(&mut cur)?);
        }
        Ok(out)
    }

    fn check_bulk_u32(payload: &[u8]) {
        let mut bulk = Vec::new();
        let bulk_res =
            extend_packed_uint32(payload, &mut bulk, crate::encoding::count_varints(payload));
        let elem_res = per_element_u32(payload);
        assert_eq!(
            bulk_res.err(),
            elem_res.as_ref().err().cloned(),
            "accept/reject and error-variant parity for {payload:?}"
        );
        if let Ok(elems) = elem_res {
            assert_eq!(bulk, elems, "element parity for {payload:?}");
        }
    }

    #[test]
    fn test_extend_packed_uint32_matches_per_element() {
        let mut payload = Vec::new();
        for v in [0u32, 1, 127, 128, 16383, 16384, 65535, u32::MAX] {
            encode_uint32(v, &mut payload);
        }
        check_bulk_u32(&payload);
        check_bulk_u32(&[]);
        for cut in 1..payload.len() {
            check_bulk_u32(&payload[..cut]);
        }
        // Overlong but terminated encodings parity (e.g. 0 as [0x80, 0x00]).
        check_bulk_u32(&[0x80, 0x00, 0x81, 0x00]);
        // 10-byte and 11-byte elements (VarintTooLong parity).
        check_bulk_u32(&[0xFF; 9].iter().copied().chain([0x01]).collect::<Vec<_>>());
        check_bulk_u32(&[0xFF; 10].iter().copied().chain([0x01]).collect::<Vec<_>>());
        // All-continuation payload (unterminated tail -> per-element fallback).
        check_bulk_u32(&[0xFF; 4]);
    }

    #[test]
    fn test_extend_packed_varint_family_conversions() {
        // int64 sign-extension: -1 encodes as 10 bytes.
        let mut p = Vec::new();
        encode_int64(-1, &mut p);
        encode_int64(5, &mut p);
        let mut out_i64 = Vec::new();
        extend_packed_int64(&p, &mut out_i64, p.len()).unwrap();
        assert_eq!(out_i64, vec![-1, 5]);

        // int32 truncation through the same wire bytes.
        let mut out_i32 = Vec::new();
        extend_packed_int32(&p, &mut out_i32, p.len()).unwrap();
        assert_eq!(out_i32, vec![-1, 5]);

        // sint32/sint64 zigzag.
        let mut pz = Vec::new();
        encode_sint32(-2, &mut pz);
        encode_sint64(i64::MIN, &mut pz);
        let mut out_s32 = Vec::new();
        extend_packed_sint32(&pz, &mut out_s32, pz.len()).unwrap();
        let mut cur: &[u8] = &pz;
        let want_s32 = vec![
            decode_sint32(&mut cur).unwrap(),
            decode_sint32(&mut cur).unwrap(),
        ];
        assert_eq!(out_s32, want_s32);
        let mut out_s64 = Vec::new();
        extend_packed_sint64(&pz, &mut out_s64, pz.len()).unwrap();
        assert_eq!(out_s64[1], i64::MIN);

        // bool: nonzero (incl. overlong) is true.
        let mut out_b = Vec::new();
        extend_packed_bool(&[0x00, 0x01, 0x80, 0x01], &mut out_b, 4).unwrap();
        assert_eq!(out_b, vec![false, true, true]);

        // uint64 max round-trip.
        let mut pm = Vec::new();
        encode_uint64(u64::MAX, &mut pm);
        let mut out_u64 = Vec::new();
        extend_packed_uint64(&pm, &mut out_u64, pm.len()).unwrap();
        assert_eq!(out_u64, vec![u64::MAX]);
    }
}

#[cfg(test)]
mod decode_hook_tests;
