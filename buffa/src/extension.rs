//! Typed access to protobuf extensions stored in unknown fields.
//!
//! Custom options — `(buf.validate.field)`, `(google.api.http)`, etc. — are
//! declared with `extend google.protobuf.FieldOptions { ... }` and attached in
//! proto source as `[(my.option) = {...}]`. Editions removed general-purpose
//! message extensions but **custom options remain the sanctioned use of
//! `extend`**: `descriptor.proto` still declares `extensions 1000 to max;` on
//! every `*Options` message.
//!
//! On the wire, extension values are ordinary fields at their declared field
//! numbers. When an extendee is decoded without the extension in its schema,
//! those fields land in [`UnknownFields`] — already preserved. This module
//! provides a typed extraction/injection path on top of that storage.
//!
//! # Usage
//!
//! Codegen emits a `pub const` for each `extend` declaration:
//!
//! ```ignore
//! // Generated from: extend google.protobuf.FieldOptions { optional FieldRules field = 1159; }
//! pub const FIELD: buffa::Extension<buffa::extension::codecs::MessageCodec<FieldRules>>
//!     = buffa::Extension::new(1159, "google.protobuf.FieldOptions");
//! ```
//!
//! The extendee (any message with unknown-field preservation) implements
//! [`ExtensionSet`]:
//!
//! ```ignore
//! use buffa::ExtensionSet;
//! let rules: Option<FieldRules> = field.options.extension(&buf_validate::FIELD);
//! opts.set_extension(&buf_validate::FIELD, my_rules);
//! ```
//!
//! # Panics
//!
//! [`Extension::new`] and [`Extension::with_default`] panic if the extension
//! field number is 0 or greater than `i32::MAX`.
//!
//! [`extension`], [`extension_with_options`], [`extension_or_default`],
//! [`set_extension`], [`try_set_extension`], and [`clear_extension`] panic if
//! the descriptor's
//! [`extendee`](Extension::extendee) does not match the extendee message's
//! [`PROTO_FQN`](ExtensionSet::PROTO_FQN). This catches bugs like
//! `field_options.extension(&MESSAGE_LEVEL_OPTION)` at the first call site
//! (matches protobuf-go, which panics, and protobuf-es, which throws).
//! [`has_extension`] returns `false` gracefully on mismatch — "is this
//! extension set here" when it can't extend here has a legitimate answer.
//!
//! # Defaults
//!
//! Proto2 `[default = ...]` values are surfaced by [`extension_or_default`],
//! which returns the declared default when the extension is absent. A
//! closed-enum extension with no declared default returns the enum's first
//! value, as an unset field of that enum does. Presence
//! is still distinguishable via [`extension`] (returns `None`) or
//! [`has_extension`].
//!
//! # JSON
//!
//! Extension fields serialize as `"[pkg.ext]"` keys in proto3 JSON. This
//! requires a populated `TypeRegistry` — see the `type_registry` module
//! (available under the `json` or `text` feature). Without a registry,
//! extension bytes stay in `__buffa_unknown_fields` and are silently
//! dropped from JSON output.
//!
//! # Presence semantics
//!
//! Extensions **always** have explicit field presence, regardless of proto3 or
//! editions `IMPLICIT` file defaults (see protocolbuffers/protobuf#8234). This
//! falls out naturally from unknown-field storage: `set_extension(&ext, 0)`
//! pushes a record with value 0, so `has_extension` returns true. Singular
//! `Output` is therefore `Option<T>`, not `T` with a sentinel.
//!
//! [`extension`]: ExtensionSet::extension
//! [`extension_with_options`]: ExtensionSet::extension_with_options
//! [`set_extension`]: ExtensionSet::set_extension
//! [`try_set_extension`]: ExtensionSet::try_set_extension
//! [`clear_extension`]: ExtensionSet::clear_extension
//! [`has_extension`]: ExtensionSet::has_extension
//! [`extension_or_default`]: ExtensionSet::extension_or_default

use core::marker::PhantomData;

use crate::error::{DecodeError, EncodeError};
use crate::unknown_fields::UnknownFields;
use crate::DecodeOptions;

/// Typed extension descriptor.
///
/// Emitted by codegen as a `pub const` for each `extend` declaration. The
/// type parameter `C` is an [`ExtensionCodec`] — a zero-sized codec struct
/// that encodes the proto field type. Users don't name `C` directly; it flows
/// through inference from the `const` to the [`ExtensionSet`] method call.
///
/// For proto2 extensions declared with `[default = ...]`, codegen stores a
/// function pointer that lazily produces the default value. See
/// [`Extension::with_default`] and [`ExtensionSet::extension_or_default`].
#[derive(Debug)]
pub struct Extension<C: ExtensionCodec> {
    number: u32,
    /// Fully-qualified proto name of the extendee (e.g.
    /// `"google.protobuf.FieldOptions"`), no leading dot.
    ///
    /// Checked against [`ExtensionSet::PROTO_FQN`] by the accessors that the
    /// module-level `# Panics` section lists — a mismatch panics.
    /// `has_extension()` stays graceful (returns `false`), matching
    /// protobuf-go and protobuf-es precedent.
    extendee: &'static str,
    default: Option<fn() -> C::Value>,
    _codec: PhantomData<fn() -> C>,
}

impl<C: ExtensionCodec> Extension<C> {
    /// Construct an extension descriptor for the given field number and
    /// extendee message.
    ///
    /// `const fn` so that generated `pub const` items can use it.
    ///
    /// `extendee` is the fully-qualified proto type name (no leading dot) of
    /// the message this extension extends — e.g. `"google.protobuf.FieldOptions"`.
    /// Passing an extension with a mismatched extendee to an accessor that
    /// reads, writes or clears it panics; the
    /// [module documentation](crate::extension#panics) lists those accessors.
    ///
    /// # Panics
    ///
    /// Panics if `number` is 0 or greater than `i32::MAX`. In a `const` item
    /// the panic is a compile error.
    ///
    /// The upper bound is `i32::MAX` because an extension of a message with
    /// `option message_set_wire_format = true` can have a number up to that.
    /// For any other extendee the largest valid number is
    /// [`MAX_FIELD_NUMBER`](crate::encoding::MAX_FIELD_NUMBER): with a larger
    /// one, `set_extension()` stores a field that encodes with a tag decoders
    /// reject.
    ///
    /// # Examples
    ///
    /// ```
    /// use buffa::extension::codecs::Int32;
    /// use buffa::Extension;
    ///
    /// const WEIGHT: Extension<Int32> = Extension::new(50001, "my.pkg.Options");
    /// assert_eq!(WEIGHT.number(), 50001);
    /// ```
    ///
    /// A `const` with the number 0 does not compile:
    ///
    /// ```compile_fail,E0080
    /// use buffa::extension::codecs::Int32;
    /// use buffa::Extension;
    ///
    /// const ZERO: Extension<Int32> = Extension::new(0, "my.pkg.Options");
    /// assert_eq!(ZERO.number(), 0);
    /// ```
    #[track_caller]
    pub const fn new(number: u32, extendee: &'static str) -> Self {
        assert_valid_extension_field_number(number);
        Self {
            number,
            extendee,
            default: None,
            _codec: PhantomData,
        }
    }

    /// Construct an extension descriptor with a proto2 `[default = ...]` value.
    ///
    /// The default is returned by [`ExtensionSet::extension_or_default`] when
    /// the extension is absent. [`ExtensionSet::extension`] continues to return
    /// `None` when absent — this is additive, not a semantic change.
    ///
    /// The function pointer is called lazily on each `extension_or_default`
    /// call. For `Copy` scalars codegen emits a `const fn`; for `String` and
    /// `bytes` a regular `fn` (allocates on each call — same cost as a
    /// hand-written `.unwrap_or_else(|| "x".into())`). Codegen also passes a
    /// regular `fn` for a closed-enum extension that declares no default,
    /// returning the enum's first value.
    ///
    /// # Panics
    ///
    /// Panics if `number` is 0 or greater than `i32::MAX`, as
    /// [`new`](Self::new) does.
    #[track_caller]
    pub const fn with_default(
        number: u32,
        extendee: &'static str,
        default: fn() -> C::Value,
    ) -> Self {
        assert_valid_extension_field_number(number);
        Self {
            number,
            extendee,
            default: Some(default),
            _codec: PhantomData,
        }
    }

    /// The extension's field number on the extendee.
    pub const fn number(&self) -> u32 {
        self.number
    }

    /// The fully-qualified proto name of the extendee message.
    pub const fn extendee(&self) -> &'static str {
        self.extendee
    }
}

/// Asserts the range that [`Extension::new`] documents, where the reason for
/// the upper bound is given.
///
/// The implementation-reserved band (19000 to 19999) is not checked. It is a
/// schema rule, which `DescriptorPool` applies when it loads a descriptor
/// set; a number in the band encodes and decodes like any other.
#[track_caller]
const fn assert_valid_extension_field_number(number: u32) {
    assert!(number != 0, "extension field number must not be 0");
    assert!(
        number <= crate::message_set::MAX_TYPE_ID,
        "extension field number must be at most i32::MAX"
    );
}

/// Asserts that `ext` actually extends `Self`. Called from `extension()`,
/// `try_set_extension()`, and `clear_extension()`; the other accessors in the
/// module-level `# Panics` list reach it through those. `has_extension()`
/// does NOT call it — asking "is this extension set here" has a legitimate
/// answer of `false` when it can't extend here, matching protobuf-go and
/// protobuf-es.
///
/// `#[track_caller]` so the panic points at the user's call site, not here.
#[track_caller]
#[inline]
fn assert_extendee<C: ExtensionCodec>(ext: &Extension<C>, expected: &'static str) {
    assert_eq!(
        ext.extendee, expected,
        "extension at field {} extends `{}`, not `{}`",
        ext.number, ext.extendee, expected
    );
}

// Manual impls avoid a `C: Clone` / `C: Copy` bound that `#[derive]` would add.
// `Option<fn() -> T>` is `Copy` for any `T` (fn pointers are always `Copy`),
// so the struct remains `Copy` regardless of the codec's `Value` type.
impl<C: ExtensionCodec> Clone for Extension<C> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<C: ExtensionCodec> Copy for Extension<C> {}

/// One impl per proto field type. `Value` is what users pass to `set`;
/// `Output` is what `get` returns (`Option<Value>` for singular,
/// `Vec<Elem>` for repeated).
pub trait ExtensionCodec {
    /// The value type passed to [`ExtensionSet::set_extension`].
    type Value;
    /// The return type of [`ExtensionSet::extension`].
    type Output;

    /// Decode this extension's value from the extendee's unknown fields.
    fn decode(number: u32, fields: &UnknownFields) -> Self::Output;

    /// Decode as [`decode`](Self::decode) does, but under the recursion,
    /// unknown-field and element-memory limits of `options`, and return an
    /// error if the value exceeds one of them.
    ///
    /// Defaults to `decode` and ignores `options`, which is correct for a
    /// scalar codec. Override it in a codec that decodes messages. One that
    /// wraps [`MessageCodec`](codecs::MessageCodec) forwards to its
    /// `decode_with_options`.
    ///
    /// # Errors
    ///
    /// Returns the [`DecodeError`] for the limit that the value exceeds.
    fn decode_with_options(
        number: u32,
        fields: &UnknownFields,
        _options: &DecodeOptions,
    ) -> Result<Self::Output, DecodeError> {
        Ok(Self::decode(number, fields))
    }

    /// Encode `value` into the extendee's unknown fields.
    ///
    /// The caller is responsible for clearing any prior occurrences (see
    /// [`ExtensionSet::set_extension`]). This is the one required encode
    /// method — the fallible signature is required so that a codec whose
    /// encode can fail (the message/group codecs, on an over-limit value)
    /// cannot accidentally leave the fallible extension path panicking.
    /// Infallible codecs (every scalar) simply end with `Ok(())`.
    ///
    /// Records pushed before an `Err` may remain in `fields`;
    /// [`ExtensionSet::try_set_extension`] stages into a scratch set, so
    /// the extendee itself is never affected by a failed set. Do not
    /// implement this in terms of [`encode`](Self::encode) — that provided
    /// wrapper calls back here.
    ///
    /// # Errors
    ///
    /// Returns [`EncodeError::MessageTooLarge`] if a message-typed value's
    /// encoded size exceeds the 2 GiB protobuf limit
    /// ([`MAX_MESSAGE_BYTES`](crate::MAX_MESSAGE_BYTES)), and
    /// [`EncodeError::InvalidGroup`] if a group-encoded value nests groups too
    /// deeply or has too many fields.
    fn try_encode(
        number: u32,
        value: Self::Value,
        fields: &mut UnknownFields,
    ) -> Result<(), EncodeError>;

    /// Panicking wrapper over [`try_encode`](Self::try_encode).
    ///
    /// # Panics
    ///
    /// Panics if `try_encode` fails.
    #[track_caller]
    fn encode(number: u32, value: Self::Value, fields: &mut UnknownFields) {
        if let Err(err) = Self::try_encode(number, value, fields) {
            panic_on_encode_error(&err);
        }
    }
}

/// The panic of every infallible method that wraps a `try_*` one here.
#[cold]
#[inline(never)]
#[track_caller]
fn panic_on_encode_error(err: &EncodeError) -> ! {
    match err {
        EncodeError::MessageTooLarge => crate::message::encode_size_overflow(),
        err => panic!("{err} (the try_* variant of this method returns this as an error instead)"),
    }
}

/// Implemented by codegen on every message that preserves unknown fields.
///
/// The only required methods are the two `unknown_fields*` accessors; all
/// extension operations are defaulted on top of them. The generated impl is
/// therefore a two-line body.
///
/// Not object-safe (the default methods are generic over `C`). Extension
/// access is always statically dispatched from a `const` descriptor.
pub trait ExtensionSet {
    /// Fully-qualified proto type name of this message (no leading dot),
    /// e.g. `"google.protobuf.FieldOptions"`.
    ///
    /// Checked against [`Extension::extendee`] on every call of an accessor
    /// that reads, writes or clears an extension; the
    /// [module documentation](crate::extension#panics) lists them. A mismatch
    /// panics: passing an extension for the wrong message is a bug in the
    /// caller.
    ///
    /// Equal to [`MessageName::FULL_NAME`](crate::MessageName::FULL_NAME)
    /// for generated messages — both come from the same `proto_fqn` in
    /// codegen. Hand-written impls that implement both traits must keep the
    /// two strings in sync; a mismatch surfaces as a runtime panic on
    /// extension access rather than at compile time.
    ///
    /// If you only need the message's full name (no extension access), prefer
    /// [`MessageName::FULL_NAME`](crate::MessageName::FULL_NAME): it
    /// is a standalone trait that doesn't require the extension machinery or
    /// the `unknown_fields=true` codegen option (which adds an
    /// `__buffa_unknown_fields` storage field to the generated struct).
    const PROTO_FQN: &'static str;

    /// Immutable access to the extendee's unknown-field storage.
    fn unknown_fields(&self) -> &UnknownFields;
    /// Mutable access to the extendee's unknown-field storage.
    fn unknown_fields_mut(&mut self) -> &mut UnknownFields;

    /// Read an extension value.
    ///
    /// For singular extensions: `Option<T>` — `None` if absent, if the
    /// stored wire data is malformed for this codec, or if the extension's
    /// records together exhaust the decode budget.
    ///
    /// For repeated: `Vec<T>`, in wire order. A record that is malformed for
    /// this codec is skipped.
    ///
    /// One decode budget covers every record of one extension, whatever
    /// `DecodeOptions` decoded the carrier. It is the crate default, except
    /// that the element-memory budget of a message or group extension is 32
    /// bytes for each encoded byte of its records, but at least
    /// [`DEFAULT_ELEMENT_MEMORY_LIMIT`](crate::DEFAULT_ELEMENT_MEMORY_LIMIT) and
    /// at most 256 MiB.
    /// For a repeated one, each element's `size_of` is charged before the
    /// element is built, and the elements of the repeated and map fields
    /// inside it are charged as it decodes. A charge is never
    /// refunded, also for an element that is skipped, so the budget bounds
    /// the element storage that one call builds. The contents of strings
    /// and bytes are outside this budget.
    ///
    /// The getter stops at the first element that exceeds this budget and
    /// returns the elements decoded before it. An element that fails for
    /// another limit, the unknown-field allowance or the recursion limit, is
    /// skipped like a malformed one, so only the element budget ends the
    /// list.
    ///
    /// To get an error for a value that exceeds a limit, or to change the
    /// limits, use
    /// [`extension_with_options`](Self::extension_with_options).
    ///
    /// # Panics
    ///
    /// Panics if `ext.extendee()` does not match `Self::PROTO_FQN`.
    #[track_caller]
    fn extension<C: ExtensionCodec>(&self, ext: &Extension<C>) -> C::Output {
        assert_extendee(ext, Self::PROTO_FQN);
        C::decode(ext.number, self.unknown_fields())
    }

    /// Read an extension value under the recursion, unknown-field and
    /// element-memory limits of `options`.
    ///
    /// This is [`extension`](Self::extension) except that it returns an error,
    /// and not `None` or a shorter list, if the value exceeds one of these
    /// limits. A malformed record still reads as `None` or is skipped. The
    /// maximum message size in `options` does not apply.
    ///
    /// The limits apply as given. `extension` raises its element-memory limit
    /// for large records, so [`DecodeOptions::new`] can reject a value that
    /// `extension` returns whole.
    ///
    /// A codec written outside this crate ignores `options`, and reads the value
    /// as `extension` does, unless it overrides
    /// [`ExtensionCodec::decode_with_options`]. That includes a codec that wraps
    /// [`MessageCodec`](codecs::MessageCodec).
    ///
    /// [`Repeated`](codecs::Repeated) applies `options` also with a
    /// [`SingularCodec`](codecs::SingularCodec) written outside this crate. But
    /// such a codec returns `None` for every element that it cannot decode, so an
    /// element over the recursion or unknown-field limit is skipped, and the
    /// result is `Ok` with a shorter list. The element-memory limit is reported
    /// only if the codec spends the rest of the budget, as
    /// [`decode_one_ctx`](codecs::SingularCodec::decode_one_ctx) describes.
    ///
    /// # Errors
    ///
    /// Returns the [`DecodeError`] for the limit that the value exceeds.
    ///
    /// # Panics
    ///
    /// Panics if `ext.extendee()` does not match `Self::PROTO_FQN`.
    #[track_caller]
    fn extension_with_options<C: ExtensionCodec>(
        &self,
        ext: &Extension<C>,
        options: &DecodeOptions,
    ) -> Result<C::Output, DecodeError> {
        assert_extendee(ext, Self::PROTO_FQN);
        C::decode_with_options(ext.number, self.unknown_fields(), options)
    }

    /// Write an extension value, replacing any prior occurrences.
    ///
    /// # Panics
    ///
    /// Panics if `ext.extendee()` does not match `Self::PROTO_FQN`.
    ///
    /// Also panics if a message-typed value cannot be encoded.
    /// [`try_set_extension`](Self::try_set_extension) returns an error instead.
    #[track_caller]
    fn set_extension<C: ExtensionCodec>(&mut self, ext: &Extension<C>, value: C::Value) {
        if let Err(err) = self.try_set_extension(ext, value) {
            panic_on_encode_error(&err);
        }
    }

    /// Write an extension value, replacing any prior occurrences —
    /// returning an error instead of panicking if the value cannot be
    /// encoded.
    ///
    /// On `Err`, the extendee's unknown fields are unchanged — prior
    /// occurrences are retained.
    ///
    /// # Errors
    ///
    /// Returns [`EncodeError::MessageTooLarge`] if a message-typed value's
    /// encoded size exceeds the 2 GiB protobuf limit
    /// ([`MAX_MESSAGE_BYTES`](crate::MAX_MESSAGE_BYTES)), and
    /// [`EncodeError::InvalidGroup`] if a group-encoded value nests groups too
    /// deeply or has too many fields. Scalar-typed extensions cannot fail.
    ///
    /// # Panics
    ///
    /// Panics if `ext.extendee()` does not match `Self::PROTO_FQN` —
    /// passing an extension for the wrong message is a bug in the caller,
    /// not a runtime condition.
    #[track_caller]
    fn try_set_extension<C: ExtensionCodec>(
        &mut self,
        ext: &Extension<C>,
        value: C::Value,
    ) -> Result<(), EncodeError> {
        assert_extendee(ext, Self::PROTO_FQN);
        // Stage into a scratch set first so `Err` leaves the extendee
        // untouched (not even cleared).
        let mut staged = UnknownFields::default();
        C::try_encode(ext.number, value, &mut staged)?;
        let fields = self.unknown_fields_mut();
        fields.retain(|f| f.number != ext.number);
        for f in staged {
            fields.push(f);
        }
        Ok(())
    }

    /// Returns `true` if any record at the extension's field number is present.
    ///
    /// Does not check wire-type validity — this is a fast presence test, not
    /// a decode. Also does not check extendee identity: asking "is this
    /// extension set here" when it can't extend here has a legitimate answer
    /// (`false`). This matches protobuf-go's `HasExtension` and protobuf-es's
    /// `hasExtension`, both of which return `false` gracefully on mismatch.
    fn has_extension<C: ExtensionCodec>(&self, ext: &Extension<C>) -> bool {
        if ext.extendee != Self::PROTO_FQN {
            return false;
        }
        self.unknown_fields().iter().any(|f| f.number == ext.number)
    }

    /// Remove all records at the extension's field number.
    ///
    /// # Panics
    ///
    /// Panics if `ext.extendee()` does not match `Self::PROTO_FQN`.
    #[track_caller]
    fn clear_extension<C: ExtensionCodec>(&mut self, ext: &Extension<C>) {
        assert_extendee(ext, Self::PROTO_FQN);
        self.unknown_fields_mut().retain(|f| f.number != ext.number);
    }

    /// Read a singular extension value, returning the proto2 `[default = ...]`
    /// value if absent, or the type's `Default` if no proto default was declared.
    ///
    /// Generated code gives a closed-enum extension without a declared default
    /// the enum's first value, which need not be 0, so this returns the same
    /// number an unset field of that enum reads as. An open enum's first value
    /// is always 0.
    ///
    /// Only meaningful for singular codecs (`Output = Option<Value>`). For
    /// repeated codecs use [`extension`](Self::extension) — there is no such
    /// thing as a repeated default.
    ///
    /// Presence is still distinguishable via [`extension`](Self::extension)
    /// (returns `None`) or [`has_extension`](Self::has_extension).
    ///
    /// # Panics
    ///
    /// Panics if `ext.extendee()` does not match `Self::PROTO_FQN`
    /// (transitively, via the inner `extension()` call).
    #[must_use]
    #[track_caller]
    fn extension_or_default<C>(&self, ext: &Extension<C>) -> C::Value
    where
        C: ExtensionCodec<Output = Option<<C as ExtensionCodec>::Value>>,
        C::Value: Default,
    {
        self.extension(ext)
            .or_else(|| ext.default.map(|f| f()))
            .unwrap_or_default()
    }
}

/// Codec types — one per proto field type.
///
/// These live in a submodule so they don't clutter the crate root. Generated
/// consts mention the codec type (`Extension<codecs::MessageCodec<FieldRules>>`)
/// but users never type it out — they just `opts.extension(&FIELD)` and
/// inference handles the rest.
pub mod codecs {
    use core::marker::PhantomData;

    use alloc::borrow::Cow;
    use alloc::string::String;
    use alloc::vec::Vec;
    use bytes::Buf;

    use crate::encoding::{decode_varint, encode_varint};
    use crate::message::Message;
    use crate::types::{
        zigzag_decode_i32, zigzag_decode_i64, zigzag_encode_i32, zigzag_encode_i64,
    };
    use crate::unknown_fields::{UnknownField, UnknownFieldData, UnknownFields};
    use crate::{DecodeContext, DecodeError, DecodeOptions};

    use super::ExtensionCodec;

    /// Codecs that can appear as elements of [`Repeated`] / [`PackedRepeated`].
    ///
    /// Separated from [`ExtensionCodec`] because the singular decode semantics
    /// differ by type: scalars use last-wins, but singular messages merge all
    /// records. This trait provides the per-record primitives; each codec
    /// assembles them into its own [`ExtensionCodec::decode`].
    pub trait SingularCodec {
        type Value;

        /// Decode one value from one unknown-field record's data.
        ///
        /// Returns `None` on wire-type mismatch (and, for string/message,
        /// on malformed payload).
        fn decode_one(data: &UnknownFieldData) -> Option<Self::Value>;

        /// Decode one value under a decode context shared with the other
        /// records of the same field.
        ///
        /// Defaults to [`decode_one`](Self::decode_one), which is correct for
        /// any codec whose per-record cost is fixed — every scalar, string,
        /// and bytes codec. **A codec whose value can materialize an
        /// unbounded subtree must override this**, or each record silently
        /// gets its own full allowance of the crate-default limits.
        ///
        /// Such an override should also charge the value's `size_of` with
        /// [`ctx.register_element_memory`](crate::DecodeContext::register_element_memory)
        /// before it builds the value, as [`MessageCodec`] and [`GroupCodec`]
        /// do. That charge bounds the `Vec` a repeated extension returns.
        ///
        /// For a repeated extension, a `None` returned while
        /// [`ctx.remaining_element_memory()`](crate::DecodeContext::remaining_element_memory)
        /// is `Some(0)` ends the whole list: the records after this one are
        /// not read. With budget left, a `None` skips this record only. The
        /// built-in message and group codecs end the list at the first
        /// element that exceeds the element budget, including when a charge
        /// inside the element's own decode fails. A failed charge leaves the
        /// budget unchanged, so an override gets the same stop by spending
        /// what is left before it returns `None`: it passes the value of
        /// `remaining_element_memory()` to `register_element_memory`.
        fn decode_one_ctx(
            data: &UnknownFieldData,
            _ctx: crate::DecodeContext<'_>,
        ) -> Option<Self::Value> {
            Self::decode_one(data)
        }

        /// [`decode_one_ctx`](Self::decode_one_ctx) that also reports why a value
        /// did not decode. `Ok(None)` means that the reason is not known. The
        /// message and group codecs override this and always give the reason.
        #[doc(hidden)]
        fn try_decode_one_ctx(
            data: &UnknownFieldData,
            ctx: DecodeContext<'_>,
        ) -> Result<Option<Self::Value>, DecodeError> {
            Ok(Self::decode_one_ctx(data, ctx))
        }

        /// Decode all values from a packed `LengthDelimited` payload.
        ///
        /// Non-packable types (string, bytes, message) **must leave `out`
        /// unmodified**: `decode_repeated` falls through to this method when
        /// [`decode_one`](Self::decode_one) returns `None` for a
        /// `LengthDelimited` record, relying on the no-op to skip malformed
        /// elements. A `LengthDelimited` record at their field number IS the
        /// single value — there is no packed form.
        fn decode_packed(bytes: &[u8], out: &mut Vec<Self::Value>);

        /// Encode one value as a single unknown-field record.
        ///
        /// The one required encode method — same fallible-required contract
        /// as [`ExtensionCodec::try_encode`]: infallible codecs (every
        /// scalar) end with `Ok(...)`, and the message/group codecs surface
        /// an over-limit value as an error. Do not implement this in terms
        /// of [`encode_one`](Self::encode_one) — that provided wrapper
        /// calls back here.
        ///
        /// # Errors
        ///
        /// Returns [`EncodeError::MessageTooLarge`](crate::EncodeError::MessageTooLarge)
        /// if a message-typed value's encoded size exceeds the 2 GiB
        /// protobuf limit ([`MAX_MESSAGE_BYTES`](crate::MAX_MESSAGE_BYTES)),
        /// and [`EncodeError::InvalidGroup`](crate::EncodeError::InvalidGroup)
        /// if a group-encoded value nests groups too deeply or has too many
        /// fields.
        fn try_encode_one(value: &Self::Value) -> Result<UnknownFieldData, crate::EncodeError>;

        /// Panicking wrapper over [`try_encode_one`](Self::try_encode_one).
        ///
        /// # Panics
        ///
        /// Panics if `try_encode_one` fails.
        #[track_caller]
        fn encode_one(value: &Self::Value) -> UnknownFieldData {
            match Self::try_encode_one(value) {
                Ok(data) => data,
                Err(err) => super::panic_on_encode_error(&err),
            }
        }
    }

    /// Codecs whose elements can be concatenated into a packed wire form.
    ///
    /// Only varint-family and fixed-width scalars are packable. String, bytes,
    /// and message use `LengthDelimited` for a single value, so there's no
    /// distinct packed encoding.
    pub trait PackableCodec: SingularCodec {
        /// Write one value's wire payload (without tag) into `buf`.
        fn encode_packed(value: &Self::Value, buf: &mut Vec<u8>);
    }

    // ─────────────────────────────────────────────────────────────────────
    // Varint-family scalar codecs
    // ─────────────────────────────────────────────────────────────────────

    macro_rules! varint_codec {
        ($name:ident, $ty:ty, |$d:ident| $decode:expr, |$e:ident| $encode:expr $(,)?) => {
            #[doc = concat!("Codec for the `", stringify!($name), "` proto scalar type.")]
            pub struct $name;

            impl ExtensionCodec for $name {
                type Value = $ty;
                type Output = Option<$ty>;
                fn decode(number: u32, fields: &UnknownFields) -> Option<$ty> {
                    fields
                        .iter()
                        .rev()
                        .filter(|f| f.number == number)
                        .find_map(|f| Self::decode_one(&f.data))
                }
                fn try_encode(
                    number: u32,
                    value: $ty,
                    fields: &mut UnknownFields,
                ) -> Result<(), crate::EncodeError> {
                    fields.push(UnknownField {
                        number,
                        data: Self::try_encode_one(&value)?,
                    });
                    Ok(())
                }
            }

            impl SingularCodec for $name {
                type Value = $ty;
                fn decode_one(data: &UnknownFieldData) -> Option<$ty> {
                    match *data {
                        UnknownFieldData::Varint($d) => Some($decode),
                        _ => None,
                    }
                }
                fn decode_packed(bytes: &[u8], out: &mut Vec<$ty>) {
                    let mut buf = bytes;
                    // Deliberately the plain `decode_varint`, not the
                    // force-inlined packed twin used by generated message
                    // loops: extension decode runs off unknown-field
                    // storage and is not hot enough to justify the
                    // per-call-site code-size cost.
                    while buf.has_remaining() {
                        match decode_varint(&mut buf) {
                            Ok($d) => out.push($decode),
                            Err(_) => return,
                        }
                    }
                }
                fn try_encode_one($e: &$ty) -> Result<UnknownFieldData, crate::EncodeError> {
                    let $e = *$e;
                    Ok(UnknownFieldData::Varint($encode))
                }
            }

            impl PackableCodec for $name {
                fn encode_packed($e: &$ty, buf: &mut Vec<u8>) {
                    let $e = *$e;
                    encode_varint($encode, buf);
                }
            }
        };
    }

    // `int32` negative values are sign-extended to 64 bits before varint
    // encoding (matching protoc's behavior — a negative int32 is 10 bytes on
    // the wire). `sint32` uses zigzag instead.
    varint_codec!(Int32, i32, |v| v as i32, |v| v as i64 as u64);
    varint_codec!(Int64, i64, |v| v as i64, |v| v as u64);
    varint_codec!(Uint32, u32, |v| v as u32, |v| v as u64);
    varint_codec!(Uint64, u64, |v| v, |v| v);
    varint_codec!(
        Sint32,
        i32,
        |v| zigzag_decode_i32(v as u32),
        |v| zigzag_encode_i32(v) as u64
    );
    varint_codec!(
        Sint64,
        i64,
        |v| zigzag_decode_i64(v),
        |v| zigzag_encode_i64(v)
    );
    varint_codec!(Bool, bool, |v| v != 0, |v| v as u64);
    /// Codec for proto `enum` extension fields.
    ///
    /// `Value = i32`; cast via `EnumValue::from_i32` at the call site.
    /// A type-directed enum codec (emitting `Extension<MyEnum>`) is deferred.
    pub struct EnumI32;
    // EnumI32 is wire-identical to Int32 — delegate rather than re-expand.
    impl ExtensionCodec for EnumI32 {
        type Value = i32;
        type Output = Option<i32>;
        fn decode(number: u32, fields: &UnknownFields) -> Option<i32> {
            Int32::decode(number, fields)
        }
        fn try_encode(
            number: u32,
            value: i32,
            fields: &mut UnknownFields,
        ) -> Result<(), crate::EncodeError> {
            Int32::try_encode(number, value, fields)
        }
    }
    impl SingularCodec for EnumI32 {
        type Value = i32;
        fn decode_one(data: &UnknownFieldData) -> Option<i32> {
            Int32::decode_one(data)
        }
        fn decode_packed(bytes: &[u8], out: &mut Vec<i32>) {
            Int32::decode_packed(bytes, out)
        }
        fn try_encode_one(value: &i32) -> Result<UnknownFieldData, crate::EncodeError> {
            Int32::try_encode_one(value)
        }
    }
    impl PackableCodec for EnumI32 {
        fn encode_packed(value: &i32, buf: &mut Vec<u8>) {
            Int32::encode_packed(value, buf)
        }
    }

    // ─────────────────────────────────────────────────────────────────────
    // Fixed-width scalar codecs
    // ─────────────────────────────────────────────────────────────────────

    macro_rules! fixed32_codec {
        ($name:ident, $ty:ty, |$d:ident| $decode:expr, |$e:ident| $encode:expr $(,)?) => {
            #[doc = concat!("Codec for the `", stringify!($name), "` proto scalar type.")]
            pub struct $name;

            impl ExtensionCodec for $name {
                type Value = $ty;
                type Output = Option<$ty>;
                fn decode(number: u32, fields: &UnknownFields) -> Option<$ty> {
                    fields
                        .iter()
                        .rev()
                        .filter(|f| f.number == number)
                        .find_map(|f| Self::decode_one(&f.data))
                }
                fn try_encode(
                    number: u32,
                    value: $ty,
                    fields: &mut UnknownFields,
                ) -> Result<(), crate::EncodeError> {
                    fields.push(UnknownField {
                        number,
                        data: Self::try_encode_one(&value)?,
                    });
                    Ok(())
                }
            }

            impl SingularCodec for $name {
                type Value = $ty;
                fn decode_one(data: &UnknownFieldData) -> Option<$ty> {
                    match *data {
                        UnknownFieldData::Fixed32($d) => Some($decode),
                        _ => None,
                    }
                }
                fn decode_packed(bytes: &[u8], out: &mut Vec<$ty>) {
                    // Full elements are known from the wire length. Avoid
                    // repeated Vec growth for long packed extension fields.
                    if bytes.len() >= 64 {
                        out.reserve(bytes.len() / 4);
                    }
                    let mut buf = bytes;
                    while buf.remaining() >= 4 {
                        let $d = buf.get_u32_le();
                        out.push($decode);
                    }
                }
                fn try_encode_one($e: &$ty) -> Result<UnknownFieldData, crate::EncodeError> {
                    let $e = *$e;
                    Ok(UnknownFieldData::Fixed32($encode))
                }
            }

            impl PackableCodec for $name {
                fn encode_packed($e: &$ty, buf: &mut Vec<u8>) {
                    use bytes::BufMut;
                    let $e = *$e;
                    buf.put_u32_le($encode);
                }
            }
        };
    }

    macro_rules! fixed64_codec {
        ($name:ident, $ty:ty, |$d:ident| $decode:expr, |$e:ident| $encode:expr $(,)?) => {
            #[doc = concat!("Codec for the `", stringify!($name), "` proto scalar type.")]
            pub struct $name;

            impl ExtensionCodec for $name {
                type Value = $ty;
                type Output = Option<$ty>;
                fn decode(number: u32, fields: &UnknownFields) -> Option<$ty> {
                    fields
                        .iter()
                        .rev()
                        .filter(|f| f.number == number)
                        .find_map(|f| Self::decode_one(&f.data))
                }
                fn try_encode(
                    number: u32,
                    value: $ty,
                    fields: &mut UnknownFields,
                ) -> Result<(), crate::EncodeError> {
                    fields.push(UnknownField {
                        number,
                        data: Self::try_encode_one(&value)?,
                    });
                    Ok(())
                }
            }

            impl SingularCodec for $name {
                type Value = $ty;
                fn decode_one(data: &UnknownFieldData) -> Option<$ty> {
                    match *data {
                        UnknownFieldData::Fixed64($d) => Some($decode),
                        _ => None,
                    }
                }
                fn decode_packed(bytes: &[u8], out: &mut Vec<$ty>) {
                    if bytes.len() >= 128 {
                        out.reserve(bytes.len() / 8);
                    }
                    let mut buf = bytes;
                    while buf.remaining() >= 8 {
                        let $d = buf.get_u64_le();
                        out.push($decode);
                    }
                }
                fn try_encode_one($e: &$ty) -> Result<UnknownFieldData, crate::EncodeError> {
                    let $e = *$e;
                    Ok(UnknownFieldData::Fixed64($encode))
                }
            }

            impl PackableCodec for $name {
                fn encode_packed($e: &$ty, buf: &mut Vec<u8>) {
                    use bytes::BufMut;
                    let $e = *$e;
                    buf.put_u64_le($encode);
                }
            }
        };
    }

    fixed32_codec!(Fixed32, u32, |v| v, |v| v);
    fixed32_codec!(Sfixed32, i32, |v| v as i32, |v| v as u32);
    fixed32_codec!(Float, f32, |v| f32::from_bits(v), |v| v.to_bits());
    fixed64_codec!(Fixed64, u64, |v| v, |v| v);
    fixed64_codec!(Sfixed64, i64, |v| v as i64, |v| v as u64);
    fixed64_codec!(Double, f64, |v| f64::from_bits(v), |v| v.to_bits());

    // ─────────────────────────────────────────────────────────────────────
    // String / bytes / message codecs (hand-written, not packable)
    // ─────────────────────────────────────────────────────────────────────

    /// Codec for the `string` proto type.
    ///
    /// Singular decode reads the last length-delimited record at the field
    /// number and returns `None` when that record is not valid UTF-8, whatever
    /// earlier records hold. Records with other wire types are ignored.
    pub struct StringCodec;

    impl ExtensionCodec for StringCodec {
        type Value = String;
        type Output = Option<String>;
        fn decode(number: u32, fields: &UnknownFields) -> Option<String> {
            fields
                .iter()
                .rev()
                .filter(|f| f.number == number)
                .find(|f| matches!(&f.data, UnknownFieldData::LengthDelimited(_)))
                .and_then(|f| Self::decode_one(&f.data))
        }
        fn try_encode(
            number: u32,
            value: String,
            fields: &mut UnknownFields,
        ) -> Result<(), crate::EncodeError> {
            fields.push(UnknownField {
                number,
                data: UnknownFieldData::LengthDelimited(value.into_bytes()),
            });
            Ok(())
        }
    }

    impl SingularCodec for StringCodec {
        type Value = String;
        fn decode_one(data: &UnknownFieldData) -> Option<String> {
            match data {
                UnknownFieldData::LengthDelimited(bytes) => String::from_utf8(bytes.clone()).ok(),
                _ => None,
            }
        }
        fn decode_packed(_bytes: &[u8], _out: &mut Vec<String>) {}
        fn try_encode_one(value: &String) -> Result<UnknownFieldData, crate::EncodeError> {
            Ok(UnknownFieldData::LengthDelimited(
                value.clone().into_bytes(),
            ))
        }
    }

    /// Codec for the `bytes` proto type.
    pub struct BytesCodec;

    impl ExtensionCodec for BytesCodec {
        type Value = Vec<u8>;
        type Output = Option<Vec<u8>>;
        fn decode(number: u32, fields: &UnknownFields) -> Option<Vec<u8>> {
            fields
                .iter()
                .rev()
                .filter(|f| f.number == number)
                .find_map(|f| Self::decode_one(&f.data))
        }
        fn try_encode(
            number: u32,
            value: Vec<u8>,
            fields: &mut UnknownFields,
        ) -> Result<(), crate::EncodeError> {
            fields.push(UnknownField {
                number,
                data: UnknownFieldData::LengthDelimited(value),
            });
            Ok(())
        }
    }

    impl SingularCodec for BytesCodec {
        type Value = Vec<u8>;
        fn decode_one(data: &UnknownFieldData) -> Option<Vec<u8>> {
            match data {
                UnknownFieldData::LengthDelimited(bytes) => Some(bytes.clone()),
                _ => None,
            }
        }
        fn decode_packed(_bytes: &[u8], _out: &mut Vec<Vec<u8>>) {}
        fn try_encode_one(value: &Vec<u8>) -> Result<UnknownFieldData, crate::EncodeError> {
            Ok(UnknownFieldData::LengthDelimited(value.clone()))
        }
    }

    /// Codec for message-typed extension fields.
    ///
    /// Singular decode **merges all** `LengthDelimited` records at the field
    /// number (proto spec: split messages merge). Any malformed record aborts
    /// the merge and returns `None`.
    pub struct MessageCodec<M>(PhantomData<fn() -> M>);

    /// Both wire representations share the JSON expansion budget. Keep groups
    /// distinct so an unrelated record at the same field number is ignored.
    #[cfg(feature = "json")]
    #[derive(Clone, Copy)]
    pub(crate) enum ExtensionEncoding {
        LengthDelimited,
        Group,
    }

    #[cfg(feature = "json")]
    impl ExtensionEncoding {
        fn payload(self, data: &UnknownFieldData) -> Option<alloc::borrow::Cow<'_, [u8]>> {
            match (self, data) {
                (Self::LengthDelimited, UnknownFieldData::LengthDelimited(bytes)) => {
                    Some(alloc::borrow::Cow::Borrowed(bytes))
                }
                (Self::Group, UnknownFieldData::Group(inner)) => {
                    let mut buf = Vec::new();
                    inner.write_to(&mut buf);
                    Some(alloc::borrow::Cow::Owned(buf))
                }
                _ => None,
            }
        }
    }

    impl<M: Message + Default> MessageCodec<M> {
        /// Decode a singular message extension with an explicit recursion
        /// limit, returning `(message, max_submessage_depth_used)` or
        /// `Err(DecodeError::RecursionLimitExceeded)` if the limit was hit.
        /// Malformed non-depth errors return `Ok(None)` matching `decode`.
        #[cfg(feature = "json")]
        pub(crate) fn decode_with_depth_limit(
            number: u32,
            fields: &UnknownFields,
            options: &DecodeOptions,
            recursion_limit: u32,
            encoding: ExtensionEncoding,
        ) -> Result<Option<(M, u32)>, crate::DecodeError> {
            let mut msg: Option<M> = None;
            let limit = core::cell::Cell::new(options.unknown_field_limit());
            let elem = core::cell::Cell::new(options.element_memory_limit());
            let min_depth = core::cell::Cell::new(recursion_limit);
            let ctx = crate::DecodeContext::new(recursion_limit, &limit)
                .with_element_memory(&elem)
                .with_min_depth_seen(&min_depth);
            for f in fields.iter().filter(|f| f.number == number) {
                if let Some(bytes) = encoding.payload(&f.data) {
                    let m = msg.get_or_insert_with(M::default);
                    if let Err(err) = m.merge(&mut &bytes[..], ctx) {
                        if matches!(
                            err,
                            crate::DecodeError::RecursionLimitExceeded
                                | crate::DecodeError::ElementMemoryLimitExceeded
                        ) {
                            return Err(err);
                        }
                        return Ok(None);
                    }
                }
            }
            let used = recursion_limit.saturating_sub(min_depth.get());
            Ok(msg.map(|m| (m, used)))
        }

        /// Decode each element of a repeated message extension with an
        /// explicit recursion limit, returning `(element, max_submessage_depth_used)`
        /// per element. Surfaces `RecursionLimitExceeded` rather than silently
        /// skipping over-deep elements.
        #[cfg(feature = "json")]
        pub(crate) fn decode_repeated_with_depth_limit(
            number: u32,
            fields: &UnknownFields,
            options: &DecodeOptions,
            recursion_limit: u32,
            encoding: ExtensionEncoding,
        ) -> Result<Vec<(M, u32)>, crate::DecodeError> {
            let limit = core::cell::Cell::new(options.unknown_field_limit());
            let elem = core::cell::Cell::new(options.element_memory_limit());
            let mut out = Vec::new();
            for f in fields.iter().filter(|f| f.number == number) {
                let Some(bytes) = encoding.payload(&f.data) else {
                    continue;
                };

                let min_depth = core::cell::Cell::new(recursion_limit);
                let ctx = crate::DecodeContext::new(recursion_limit, &limit)
                    .with_element_memory(&elem)
                    .with_min_depth_seen(&min_depth);
                let res = ctx
                    .register_element_memory(core::mem::size_of::<(M, u32)>())
                    .and_then(|()| {
                        let mut m = M::default();
                        m.merge(&mut &bytes[..], ctx)?;
                        Ok(m)
                    });
                match res {
                    Ok(m) => {
                        let used = recursion_limit.saturating_sub(min_depth.get());
                        out.push((m, used));
                    }
                    Err(crate::DecodeError::RecursionLimitExceeded) => {
                        return Err(crate::DecodeError::RecursionLimitExceeded);
                    }
                    Err(crate::DecodeError::ElementMemoryLimitExceeded) => {
                        return Err(crate::DecodeError::ElementMemoryLimitExceeded);
                    }
                    Err(_) => {}
                }
            }
            Ok(out)
        }
    }

    impl<M: Message + Default> ExtensionCodec for MessageCodec<M> {
        type Value = M;
        type Output = Option<M>;
        fn decode(number: u32, fields: &UnknownFields) -> Option<M> {
            Self::decode_with_options(number, fields, &stored_options(number, fields, true))
                .unwrap_or_default()
        }
        fn decode_with_options(
            number: u32,
            fields: &UnknownFields,
            options: &DecodeOptions,
        ) -> Result<Option<M>, DecodeError> {
            merge_records(number, fields, options, |data| match data {
                UnknownFieldData::LengthDelimited(bytes) => Some(Cow::Borrowed(&bytes[..])),
                _ => None,
            })
        }
        fn try_encode(
            number: u32,
            value: M,
            fields: &mut UnknownFields,
        ) -> Result<(), crate::EncodeError> {
            fields.push(UnknownField {
                number,
                data: UnknownFieldData::LengthDelimited(value.try_encode_to_vec()?),
            });
            Ok(())
        }
    }

    impl<M: Message + Default> SingularCodec for MessageCodec<M> {
        type Value = M;
        fn decode_one(data: &UnknownFieldData) -> Option<M> {
            match data {
                UnknownFieldData::LengthDelimited(bytes) => {
                    let mut m = M::default();
                    m.merge_from_slice(bytes).ok()?;
                    Some(m)
                }
                _ => None,
            }
        }
        fn decode_one_ctx(data: &UnknownFieldData, ctx: DecodeContext<'_>) -> Option<M> {
            Self::try_decode_one_ctx(data, ctx).unwrap_or_default()
        }
        fn try_decode_one_ctx(
            data: &UnknownFieldData,
            ctx: DecodeContext<'_>,
        ) -> Result<Option<M>, DecodeError> {
            match data {
                UnknownFieldData::LengthDelimited(bytes) => {
                    decode_charged(ctx, |m: &mut M| m.merge(&mut &bytes[..], ctx)).map(Some)
                }
                _ => Err(DecodeError::InvalidWireType(data.wire_type_value() as u32)),
            }
        }
        fn decode_packed(_bytes: &[u8], _out: &mut Vec<M>) {}
        fn try_encode_one(value: &M) -> Result<UnknownFieldData, crate::EncodeError> {
            Ok(UnknownFieldData::LengthDelimited(
                value.try_encode_to_vec()?,
            ))
        }
    }

    /// Codec for group-encoded message extension fields (proto2 `group` syntax
    /// or editions `features.message_encoding = DELIMITED`).
    ///
    /// The wire data is [`UnknownFieldData::Group`] — the inner fields are
    /// already parsed into an [`UnknownFields`] sub-tree by the group decoder.
    /// Decode re-serializes the inner fields to a temporary buffer then merges
    /// into `M`; encode does the reverse via [`UnknownFields::decode_from_slice`].
    ///
    /// The round-trip through bytes is correct but not optimal. The alternative
    /// (a `Message::write_to_unknown_fields()` trait method) would be invasive
    /// for a rare-in-practice path: group-encoded extensions don't appear in
    /// real custom options.
    ///
    /// Singular decode **merges all** `Group` records at the field number
    /// (same as [`MessageCodec`]). Any malformed record aborts and returns
    /// `None`.
    pub struct GroupCodec<M>(PhantomData<fn() -> M>);

    impl<M: Message + Default> ExtensionCodec for GroupCodec<M> {
        type Value = M;
        type Output = Option<M>;
        fn decode(number: u32, fields: &UnknownFields) -> Option<M> {
            Self::decode_with_options(number, fields, &stored_options(number, fields, true))
                .unwrap_or_default()
        }
        fn decode_with_options(
            number: u32,
            fields: &UnknownFields,
            options: &DecodeOptions,
        ) -> Result<Option<M>, DecodeError> {
            merge_records(number, fields, options, |data| match data {
                UnknownFieldData::Group(inner) => {
                    let mut buf = Vec::with_capacity(inner.encoded_len());
                    inner.write_to(&mut buf);
                    Some(Cow::Owned(buf))
                }
                _ => None,
            })
        }
        fn try_encode(
            number: u32,
            value: M,
            fields: &mut UnknownFields,
        ) -> Result<(), crate::EncodeError> {
            fields.push(UnknownField {
                number,
                data: Self::try_encode_one(&value)?,
            });
            Ok(())
        }
    }

    impl<M: Message + Default> SingularCodec for GroupCodec<M> {
        type Value = M;
        fn decode_one(data: &UnknownFieldData) -> Option<M> {
            match data {
                UnknownFieldData::Group(inner) => {
                    let mut buf = Vec::with_capacity(inner.encoded_len());
                    inner.write_to(&mut buf);
                    let mut m = M::default();
                    m.merge_from_slice(&buf).ok()?;
                    Some(m)
                }
                _ => None,
            }
        }
        fn decode_one_ctx(data: &UnknownFieldData, ctx: DecodeContext<'_>) -> Option<M> {
            Self::try_decode_one_ctx(data, ctx).unwrap_or_default()
        }
        fn try_decode_one_ctx(
            data: &UnknownFieldData,
            ctx: DecodeContext<'_>,
        ) -> Result<Option<M>, DecodeError> {
            match data {
                UnknownFieldData::Group(inner) => decode_charged(ctx, |m: &mut M| {
                    let mut buf = Vec::with_capacity(inner.encoded_len());
                    inner.write_to(&mut buf);
                    m.merge(&mut &buf[..], ctx)
                })
                .map(Some),
                _ => Err(DecodeError::InvalidWireType(data.wire_type_value() as u32)),
            }
        }
        // Groups are never packed — leave `out` unmodified (see
        // `SingularCodec::decode_packed` contract).
        fn decode_packed(_bytes: &[u8], _out: &mut Vec<M>) {}
        fn try_encode_one(value: &M) -> Result<UnknownFieldData, crate::EncodeError> {
            let bytes = value.try_encode_to_vec()?;
            let limit = core::cell::Cell::new(crate::DEFAULT_UNKNOWN_FIELD_LIMIT);
            UnknownFields::decode_in_group(&bytes, &limit)
                .map(UnknownFieldData::Group)
                .map_err(crate::EncodeError::InvalidGroup)
        }
    }

    // ─────────────────────────────────────────────────────────────────────
    // Repeated wrappers
    // ─────────────────────────────────────────────────────────────────────

    /// Codec for `repeated T` extension fields, unpacked wire encoding.
    ///
    /// Decode accepts both packed and unpacked wire forms (proto spec
    /// requires this). Encode emits one record per element — this is the
    /// proto2 default for extensions and what `*Options` extendees expect.
    pub struct Repeated<C>(PhantomData<fn() -> C>);

    impl<C: SingularCodec> ExtensionCodec for Repeated<C> {
        type Value = Vec<C::Value>;
        type Output = Vec<C::Value>;
        fn decode(number: u32, fields: &UnknownFields) -> Vec<C::Value> {
            decode_repeated::<C>(number, fields)
        }
        fn decode_with_options(
            number: u32,
            fields: &UnknownFields,
            options: &DecodeOptions,
        ) -> Result<Vec<C::Value>, DecodeError> {
            let mut out = Vec::new();
            options.with_context(|ctx| extend_repeated::<C>(number, fields, ctx, &mut out))?;
            Ok(out)
        }
        fn try_encode(
            number: u32,
            value: Vec<C::Value>,
            fields: &mut UnknownFields,
        ) -> Result<(), crate::EncodeError> {
            // Records already pushed stay in `fields` if a later element
            // errs — `try_set_extension`'s scratch staging is what keeps
            // the extendee itself untouched.
            for v in &value {
                fields.push(UnknownField {
                    number,
                    data: C::try_encode_one(v)?,
                });
            }
            Ok(())
        }
    }

    /// Codec for `repeated T` extension fields, packed wire encoding.
    ///
    /// Decode accepts both packed and unpacked wire forms (identical to
    /// [`Repeated`]). Encode emits a single `LengthDelimited` record
    /// containing concatenated wire values. Only valid for packable scalar
    /// element types (varint / fixed families).
    ///
    /// Codegen picks this over [`Repeated`] when `field.options.packed ==
    /// Some(true)` or the resolved edition feature `repeated_field_encoding
    /// == PACKED`.
    pub struct PackedRepeated<C>(PhantomData<fn() -> C>);

    impl<C: PackableCodec> ExtensionCodec for PackedRepeated<C> {
        type Value = Vec<C::Value>;
        type Output = Vec<C::Value>;
        fn decode(number: u32, fields: &UnknownFields) -> Vec<C::Value> {
            decode_repeated::<C>(number, fields)
        }
        fn try_encode(
            number: u32,
            value: Vec<C::Value>,
            fields: &mut UnknownFields,
        ) -> Result<(), crate::EncodeError> {
            if value.is_empty() {
                return Ok(());
            }
            // Each packed scalar needs at least one wire byte. Keep a minimum
            // capacity of eight bytes for tiny vectors, then use that lower
            // bound for larger vectors.
            let mut buf = Vec::with_capacity(value.len().max(8));
            for v in &value {
                C::encode_packed(v, &mut buf);
            }
            fields.push(UnknownField {
                number,
                data: UnknownFieldData::LengthDelimited(buf),
            });
            Ok(())
        }
    }

    /// Limits for a decode whose caller cannot pass any. A `DecodeOptions` used
    /// to decode the carrier does not reach here.
    pub(crate) fn stored_options(
        number: u32,
        fields: &UnknownFields,
        outermost: bool,
    ) -> DecodeOptions {
        let records = fields.iter().filter(|f| f.number == number);
        let len = records.map(UnknownField::encoded_len).sum();
        DecodeOptions::for_stored_bytes(len, outermost)
    }

    /// Decodes a singular extension for JSON or text output. Returns an error
    /// only for the element-memory limit: a value over another limit reads as
    /// absent, as a malformed one does.
    #[cfg(any(feature = "json", feature = "text"))]
    pub(crate) fn decode_for_output<M, C: ExtensionCodec<Output = Option<M>>>(
        number: u32,
        fields: &UnknownFields,
        options: &DecodeOptions,
    ) -> Result<Option<M>, DecodeError> {
        match C::decode_with_options(number, fields, options) {
            Err(e) if e != DecodeError::ElementMemoryLimitExceeded => Ok(None),
            decoded => decoded,
        }
    }

    /// As [`decode_for_output`], for a repeated extension: an element over
    /// another limit is skipped.
    #[cfg(any(feature = "json", feature = "text"))]
    pub(crate) fn decode_repeated_for_output<C: SingularCodec>(
        number: u32,
        fields: &UnknownFields,
        options: &DecodeOptions,
    ) -> Result<Vec<C::Value>, DecodeError> {
        let mut out = Vec::new();
        match options.with_context(|ctx| extend_repeated::<C>(number, fields, ctx, &mut out)) {
            Err(e @ DecodeError::ElementMemoryLimitExceeded) => Err(e),
            Err(_) | Ok(()) => Ok(out),
        }
    }

    /// Merges the records of a singular message or group extension into one
    /// message. `payload` returns the encoded message in a record, or `None` for
    /// a record of another wire type.
    ///
    /// `Message::merge_from_slice` mints fresh budget cells on each call, so
    /// merging N records one at a time gives each its own full allowance and
    /// turns the documented per-decode absolutes into per-record ones. An
    /// extension can carry arbitrarily many records, so that multiplies.
    /// Reusing one (`Copy`) context keeps the bound absolute.
    fn merge_records<M: Message + Default>(
        number: u32,
        fields: &UnknownFields,
        options: &DecodeOptions,
        payload: impl Fn(&UnknownFieldData) -> Option<Cow<'_, [u8]>>,
    ) -> Result<Option<M>, DecodeError> {
        options.with_context(|ctx| {
            let mut msg: Option<M> = None;
            let records = fields.iter().filter(|f| f.number == number);
            for bytes in records.filter_map(|f| payload(&f.data)) {
                let m = msg.get_or_insert_with(M::default);
                match m.merge(&mut &bytes[..], ctx) {
                    Ok(()) => {}
                    Err(e) if e.is_limit() => return Err(e),
                    Err(_) => return Ok(None),
                }
            }
            Ok(msg)
        })
    }

    /// Decodes one element of a repeated message or group extension: charges
    /// `size_of::<M>()` to the element-memory budget, then runs `merge` on a
    /// default `M`.
    ///
    /// The charges of an element that fails stay spent, as its unknown-field
    /// allowance does, so the budget bounds the element storage that one
    /// `extension()` call builds in total and not only what is live at once.
    /// When the failure is the element-memory budget itself, the rest of the
    /// budget is spent too. That does not add to the bound; it is how
    /// `extend_repeated` learns that it must stop, so the list
    /// ends at the first element that does not fit.
    fn decode_charged<M: Default>(
        ctx: DecodeContext<'_>,
        merge: impl FnOnce(&mut M) -> Result<(), DecodeError>,
    ) -> Result<M, DecodeError> {
        let decoded = ctx
            .register_element_memory(core::mem::size_of::<M>())
            .and_then(|()| {
                let mut m = M::default();
                merge(&mut m)?;
                Ok(m)
            });
        if matches!(decoded, Err(DecodeError::ElementMemoryLimitExceeded)) {
            ctx.exhaust_element_memory();
        }
        decoded
    }

    /// Decodes a repeated extension for a caller that cannot pass limits.
    fn decode_repeated<C: SingularCodec>(number: u32, fields: &UnknownFields) -> Vec<C::Value> {
        // Every element stays live in the returned `Vec`, so one budget
        // covers all of them.
        stored_options(number, fields, true)
            .with_context(|ctx| decode_repeated_with_context::<C>(number, fields, ctx))
    }

    /// [`extend_repeated`] for a caller that cannot report an error: returns the
    /// elements that fit.
    pub(super) fn decode_repeated_with_context<C: SingularCodec>(
        number: u32,
        fields: &UnknownFields,
        ctx: DecodeContext<'_>,
    ) -> Vec<C::Value> {
        let mut out = Vec::new();
        let _ = extend_repeated::<C>(number, fields, ctx, &mut out);
        out
    }

    /// Shared repeated-decode logic: accepts both unpacked (one record per
    /// value) and packed (`LengthDelimited` of concatenated values).
    ///
    /// A record that `decode_one_ctx` rejects is skipped, and the loop goes on
    /// to the next record. The exception is an element-memory budget that is
    /// spent: the loop stops there and returns that error. An error for another
    /// limit is the first one, returned after the last record. In each case
    /// `out` holds the elements that decoded.
    /// [`MessageCodec`] and [`GroupCodec`] spend the whole budget when an
    /// element exceeds it, so a smaller element after it cannot be returned
    /// in its place.
    fn extend_repeated<C: SingularCodec>(
        number: u32,
        fields: &UnknownFields,
        ctx: DecodeContext<'_>,
        out: &mut Vec<C::Value>,
    ) -> Result<(), DecodeError> {
        // A scalar does not charge, so a budget of 0 from the start is not spent.
        let has_budget = ctx.remaining_element_memory() != Some(0);
        let mut result = Ok(());
        for f in fields.iter().filter(|f| f.number == number) {
            match C::try_decode_one_ctx(&f.data, ctx) {
                Ok(Some(v)) => out.push(v),
                Err(e @ DecodeError::ElementMemoryLimitExceeded) => return Err(e),
                Err(e) if e.is_limit() => result = result.and(Err(e)),
                Err(_) => {}
                Ok(None) if has_budget && ctx.remaining_element_memory() == Some(0) => {
                    return Err(DecodeError::ElementMemoryLimitExceeded);
                }
                Ok(None) => {
                    if let UnknownFieldData::LengthDelimited(bytes) = &f.data {
                        C::decode_packed(bytes, out);
                    }
                }
            }
        }
        result
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::codecs::*;
    use super::*;
    use crate::unknown_fields::{UnknownField, UnknownFieldData};
    use alloc::string::{String, ToString};
    use alloc::{vec, vec::Vec};

    // Fake extendee — manually implements ExtensionSet over an UnknownFields.
    // All test `Extension<_>` consts use `CARRIER` as their extendee so the
    // identity check passes.
    const CARRIER: &str = "test.Carrier";

    #[derive(Default)]
    struct Carrier {
        unknown: UnknownFields,
    }
    impl ExtensionSet for Carrier {
        const PROTO_FQN: &'static str = CARRIER;
        fn unknown_fields(&self) -> &UnknownFields {
            &self.unknown
        }
        fn unknown_fields_mut(&mut self) -> &mut UnknownFields {
            &mut self.unknown
        }
    }

    fn varint(number: u32, v: u64) -> UnknownField {
        UnknownField {
            number,
            data: UnknownFieldData::Varint(v),
        }
    }
    fn fixed32(number: u32, v: u32) -> UnknownField {
        UnknownField {
            number,
            data: UnknownFieldData::Fixed32(v),
        }
    }
    fn fixed64(number: u32, v: u64) -> UnknownField {
        UnknownField {
            number,
            data: UnknownFieldData::Fixed64(v),
        }
    }
    fn ld(number: u32, data: Vec<u8>) -> UnknownField {
        UnknownField {
            number,
            data: UnknownFieldData::LengthDelimited(data),
        }
    }
    fn group(number: u32, inner: UnknownFields) -> UnknownField {
        UnknownField {
            number,
            data: UnknownFieldData::Group(inner),
        }
    }

    // ── Extension<C> basics ─────────────────────────────────────────────────

    #[test]
    fn extension_const_fn() {
        const EXT: Extension<Int32> = Extension::new(50001, CARRIER);
        assert_eq!(EXT.number(), 50001);
        assert_eq!(EXT.extendee(), CARRIER);
        let copy = EXT; // Copy
        assert_eq!(copy.number(), 50001);
    }

    #[test]
    fn extension_with_default_const_fn() {
        // Naming a non-const fn in a const context is fine; only *calling*
        // it would not be. `with_default` just stores the pointer.
        const fn seven() -> i32 {
            7
        }
        const E: Extension<Int32> = Extension::with_default(1, CARRIER, seven);
        assert_eq!(E.number(), 1);
        assert_eq!(E.extendee(), CARRIER);
        let copy = E; // still Copy with the fn-pointer field
        assert_eq!(copy.number(), 1);
    }

    #[test]
    fn extension_constructors_validate_field_numbers() {
        let valid_numbers = [
            1,
            crate::encoding::FIRST_RESERVED_FIELD_NUMBER,
            crate::encoding::LAST_RESERVED_FIELD_NUMBER,
            crate::encoding::MAX_FIELD_NUMBER,
            crate::encoding::MAX_FIELD_NUMBER + 1,
            i32::MAX as u32,
        ];
        for number in valid_numbers {
            assert_eq!(Extension::<Int32>::new(number, CARRIER).number(), number);
            assert_eq!(
                Extension::<Int32>::with_default(number, CARRIER, || 0).number(),
                number
            );
        }

        let invalid_numbers = [0, i32::MAX as u32 + 1, u32::MAX];
        for number in invalid_numbers {
            assert!(
                std::panic::catch_unwind(|| Extension::<Int32>::new(number, CARRIER)).is_err(),
                "new accepted field number {number}"
            );
            assert!(
                std::panic::catch_unwind(|| {
                    Extension::<Int32>::with_default(number, CARRIER, || 0)
                })
                .is_err(),
                "with_default accepted field number {number}"
            );
        }
    }

    #[test]
    #[should_panic(expected = "extension field number must not be 0")]
    fn extension_number_zero_panic_names_the_rule() {
        let _ = Extension::<Int32>::new(0, CARRIER);
    }

    #[test]
    #[should_panic(expected = "extension field number must be at most i32::MAX")]
    fn extension_number_above_i32_max_panic_names_the_rule() {
        let _ = Extension::<Int32>::with_default(i32::MAX as u32 + 1, CARRIER, || 0);
    }

    /// A MessageSet item is stored as a length-delimited unknown field whose
    /// number is the item's type ID, and a type ID can pass
    /// `MAX_FIELD_NUMBER`. A `const` extension with such a number compiles
    /// and reads the item.
    #[test]
    fn extension_number_above_max_field_number_reads_message_set_item() {
        const TYPE_ID: u32 = i32::MAX as u32;
        const E: Extension<BytesCodec> = Extension::new(TYPE_ID, CARRIER);
        const fn empty() -> Vec<u8> {
            Vec::new()
        }
        const D: Extension<BytesCodec> = Extension::with_default(TYPE_ID, CARRIER, empty);
        let mut c = Carrier::default();
        c.unknown.push(ld(TYPE_ID, vec![1, 2]));
        assert_eq!(c.extension(&E), Some(vec![1, 2]));
        assert_eq!(c.extension_or_default(&D), vec![1, 2]);
    }

    // ── Extendee identity check ─────────────────────────────────────────────

    // An extension declared for a different message. Using it on `Carrier`
    // is a bug in the caller — get/set/clear panic, has returns false.
    const WRONG: Extension<Int32> = Extension::new(1, "other.Message");

    #[test]
    #[should_panic(expected = "extends `other.Message`, not `test.Carrier`")]
    fn extension_panics_on_extendee_mismatch() {
        let c = Carrier::default();
        let _ = c.extension(&WRONG);
    }

    #[test]
    #[should_panic(expected = "extends `other.Message`, not `test.Carrier`")]
    fn set_extension_panics_on_extendee_mismatch() {
        let mut c = Carrier::default();
        c.set_extension(&WRONG, 42);
    }

    #[test]
    #[should_panic(expected = "extends `other.Message`, not `test.Carrier`")]
    fn clear_extension_panics_on_extendee_mismatch() {
        let mut c = Carrier::default();
        c.clear_extension(&WRONG);
    }

    #[test]
    #[should_panic(expected = "extends `other.Message`, not `test.Carrier`")]
    fn extension_or_default_panics_on_extendee_mismatch() {
        // Transitively via the inner extension() call.
        let c = Carrier::default();
        let _ = c.extension_or_default(&WRONG);
    }

    #[test]
    fn has_extension_returns_false_on_extendee_mismatch() {
        // has_extension is graceful: matches protobuf-go's HasExtension
        // (extension.go:24-26) and protobuf-es's hasExtension
        // (extensions.ts:134), both of which return false rather than
        // panic/throw on mismatch.
        let mut c = Carrier::default();
        // Even with a record at the same field number.
        c.unknown.push(varint(1, 42));
        assert!(!c.has_extension(&WRONG));
        // Same number, matching extendee → true.
        const RIGHT: Extension<Int32> = Extension::new(1, CARRIER);
        assert!(c.has_extension(&RIGHT));
    }

    // ── extension_or_default ────────────────────────────────────────────────

    #[test]
    fn extension_or_default_returns_declared_default_when_absent() {
        const fn seven() -> i32 {
            7
        }
        const E: Extension<Int32> = Extension::with_default(1, CARRIER, seven);
        let c = Carrier::default();
        // extension() still returns None — presence is distinguishable.
        assert_eq!(c.extension(&E), None);
        assert!(!c.has_extension(&E));
        // extension_or_default() returns the declared default.
        assert_eq!(c.extension_or_default(&E), 7);
    }

    #[test]
    fn extension_or_default_set_value_wins() {
        const fn seven() -> i32 {
            7
        }
        const E: Extension<Int32> = Extension::with_default(1, CARRIER, seven);
        let mut c = Carrier::default();
        c.set_extension(&E, 99);
        // Set value wins over the declared default.
        assert_eq!(c.extension_or_default(&E), 99);
        assert_eq!(c.extension(&E), Some(99));
    }

    #[test]
    fn extension_or_default_falls_back_to_type_default() {
        // No [default] declared → type default (0 for i32).
        const E: Extension<Int32> = Extension::new(1, CARRIER);
        let c = Carrier::default();
        assert_eq!(c.extension_or_default(&E), 0);
        assert_eq!(c.extension(&E), None);
    }

    #[test]
    fn extension_or_default_string_allocates_per_call() {
        // String default: non-const fn (allocates each call).
        fn hello() -> String {
            String::from("hello")
        }
        const E: Extension<StringCodec> = Extension::with_default(1, CARRIER, hello);
        let c = Carrier::default();
        assert_eq!(c.extension_or_default(&E), "hello");
        // Each call is a fresh allocation — the two strings are distinct.
        let a = c.extension_or_default(&E);
        let b = c.extension_or_default(&E);
        assert_eq!(a, b);
        assert_ne!(a.as_ptr(), b.as_ptr());
    }

    #[test]
    fn extension_or_default_bytes() {
        fn blob() -> Vec<u8> {
            alloc::vec![0xDE, 0xAD]
        }
        const E: Extension<BytesCodec> = Extension::with_default(1, CARRIER, blob);
        let c = Carrier::default();
        assert_eq!(c.extension_or_default(&E), alloc::vec![0xDE, 0xAD]);
    }

    #[test]
    fn extension_or_default_zero_is_present_not_default() {
        // Explicit presence: an explicitly-set 0 is returned, not the default.
        const fn seven() -> i32 {
            7
        }
        const E: Extension<Int32> = Extension::with_default(1, CARRIER, seven);
        let mut c = Carrier::default();
        c.set_extension(&E, 0);
        assert_eq!(c.extension_or_default(&E), 0);
    }

    // ── Singular scalar: roundtrip, last-wins, wire-type mismatch ──────────

    #[test]
    fn singular_scalar_roundtrip() {
        // One representative per wire family plus the zigzag cases.
        // Int32 sign-extend: -7 → `as i64 as u64` = 0xFFFF_FFFF_FFFF_FFF9.
        #[rustfmt::skip]
        let int32_cases: &[(i32, u64)] = &[
            (0,   0),
            (42,  42),
            (-7,  (-7_i64) as u64),
        ];
        for &(v, wire) in int32_cases {
            let mut c = Carrier::default();
            const E: Extension<Int32> = Extension::new(1, CARRIER);
            c.set_extension(&E, v);
            assert_eq!(
                c.unknown.iter().next().unwrap().data,
                UnknownFieldData::Varint(wire),
                "int32 {v}"
            );
            assert_eq!(c.extension(&E), Some(v), "int32 {v}");
        }

        // Sint32 zigzag: -1 → 1, 1 → 2, -2 → 3.
        #[rustfmt::skip]
        let sint32_cases: &[(i32, u64)] = &[
            (0,  0),
            (-1, 1),
            (1,  2),
            (-2, 3),
        ];
        for &(v, wire) in sint32_cases {
            let mut c = Carrier::default();
            const E: Extension<Sint32> = Extension::new(1, CARRIER);
            c.set_extension(&E, v);
            assert_eq!(
                c.unknown.iter().next().unwrap().data,
                UnknownFieldData::Varint(wire),
                "sint32 {v}"
            );
            assert_eq!(c.extension(&E), Some(v), "sint32 {v}");
        }

        // Sfixed32: bit-cast.
        let mut c = Carrier::default();
        const SF32: Extension<Sfixed32> = Extension::new(1, CARRIER);
        c.set_extension(&SF32, -1);
        assert_eq!(
            c.unknown.iter().next().unwrap().data,
            UnknownFieldData::Fixed32(u32::MAX)
        );
        assert_eq!(c.extension(&SF32), Some(-1));

        // Bool: any nonzero varint decodes as true.
        const B: Extension<Bool> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.unknown.push(varint(1, 7));
        assert_eq!(c.extension(&B), Some(true));
        let mut c = Carrier::default();
        c.set_extension(&B, true);
        assert_eq!(
            c.unknown.iter().next().unwrap().data,
            UnknownFieldData::Varint(1)
        );

        // Float/Double: bit roundtrip.
        const F: Extension<Float> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.set_extension(&F, 1.5_f32);
        assert_eq!(c.extension(&F), Some(1.5_f32));
        const D: Extension<Double> = Extension::new(2, CARRIER);
        c.set_extension(&D, -0.25_f64);
        assert_eq!(c.extension(&D), Some(-0.25_f64));

        // Uint32: truncates high bits of oversized varint on decode.
        const U: Extension<Uint32> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.unknown.push(varint(1, 0x1_0000_002A)); // top bit truncated
        assert_eq!(c.extension(&U), Some(0x0000_002A));
    }

    #[test]
    fn singular_scalar_last_wins() {
        const E: Extension<Int32> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.unknown.push(varint(1, 5));
        c.unknown.push(varint(1, 7));
        assert_eq!(c.extension(&E), Some(7));
    }

    #[test]
    fn singular_scalar_wrong_wire_type_skipped() {
        const E: Extension<Int32> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.unknown.push(varint(1, 5));
        c.unknown.push(ld(1, vec![0x00])); // wrong wire type, skipped
        assert_eq!(c.extension(&E), Some(5));

        // Only wrong-type records → None.
        let mut c = Carrier::default();
        c.unknown.push(ld(1, vec![0x00]));
        assert_eq!(c.extension(&E), None);
    }

    #[test]
    fn singular_absent_returns_none() {
        const E: Extension<Int32> = Extension::new(1, CARRIER);
        let c = Carrier::default();
        assert_eq!(c.extension(&E), None);
        // Other field numbers don't count.
        let mut c = Carrier::default();
        c.unknown.push(varint(2, 5));
        assert_eq!(c.extension(&E), None);
    }

    // ── Explicit presence (#8234 invariant) ─────────────────────────────────

    #[test]
    fn explicit_presence_with_zero_value() {
        // Extensions always have explicit presence: setting 0 makes it present.
        const E: Extension<Int32> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        assert!(!c.has_extension(&E));
        c.set_extension(&E, 0);
        assert!(c.has_extension(&E));
        assert_eq!(c.extension(&E), Some(0));
    }

    // ── set/clear/has ───────────────────────────────────────────────────────

    #[test]
    fn set_clears_prior_occurrences() {
        const E: Extension<Int32> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.set_extension(&E, 5);
        c.set_extension(&E, 7);
        // Exactly one record after second set.
        assert_eq!(c.unknown.iter().filter(|f| f.number == 1).count(), 1);
        assert_eq!(c.extension(&E), Some(7));
    }

    #[test]
    fn set_preserves_other_fields() {
        const E: Extension<Int32> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.unknown.push(varint(2, 99));
        c.set_extension(&E, 5);
        assert_eq!(c.unknown.len(), 2);
        // Field 2 survived.
        assert!(c.unknown.iter().any(|f| f.number == 2));
    }

    #[test]
    fn clear_extension() {
        const E: Extension<Int32> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.set_extension(&E, 5);
        c.unknown.push(varint(2, 99));
        c.clear_extension(&E);
        assert!(!c.has_extension(&E));
        assert_eq!(c.unknown.len(), 1); // field 2 survived
    }

    // ── String / Bytes ──────────────────────────────────────────────────────

    #[test]
    fn string_roundtrip() {
        const E: Extension<StringCodec> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.set_extension(&E, "hello".to_string());
        assert_eq!(c.extension(&E), Some("hello".to_string()));
    }

    #[test]
    fn string_invalid_utf8_is_none() {
        const E: Extension<StringCodec> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.unknown.push(ld(1, vec![0xFF, 0xFE]));
        assert_eq!(c.extension(&E), None);
    }

    #[test]
    fn string_invalid_last_record_is_none() {
        const E: Extension<StringCodec> = Extension::new(1, CARRIER);
        let invalid = [
            vec![0xFF],
            vec![0x80],
            vec![0xC0, 0xAF],
            vec![0xC2],
            vec![0xE2, 0x82],
            vec![0xED, 0xA0, 0x80],
            vec![0xF4, 0x90, 0x80, 0x80],
            vec![b'a', 0xFF],
        ];
        for bytes in invalid {
            let mut c = Carrier::default();
            c.unknown.push(ld(1, b"earlier".to_vec()));
            c.unknown.push(ld(1, bytes));
            assert_eq!(c.extension(&E), None, "{:?}", c.unknown);
        }
    }

    #[test]
    fn string_last_record_wins_over_valid_or_invalid_prior_values() {
        const E: Extension<StringCodec> = Extension::new(1, CARRIER);
        for prior in [b"earlier".to_vec(), vec![0xFF]] {
            for latest in ["latest", "", "\0", "caf\u{e9} \u{1F600}"] {
                let mut c = Carrier::default();
                c.unknown.push(ld(1, prior.clone()));
                c.unknown.push(ld(1, latest.as_bytes().to_vec()));
                assert_eq!(c.extension(&E).as_deref(), Some(latest));
            }
        }
    }

    #[test]
    fn string_last_record_ignores_other_numbers_and_wire_types() {
        const E: Extension<StringCodec> = Extension::new(1, CARRIER);
        for (latest, expected) in [
            (b"latest".to_vec(), Some("latest")),
            (Vec::new(), Some("")),
            (vec![0xFF], None),
        ] {
            let mut c = Carrier::default();
            c.unknown.push(ld(1, b"earlier".to_vec()));
            c.unknown.push(ld(1, latest));
            c.unknown.push(ld(2, b"other".to_vec()));
            c.unknown.push(varint(1, 42));
            c.unknown.push(fixed32(1, 42));
            c.unknown.push(fixed64(1, 42));
            c.unknown.push(group(1, UnknownFields::new()));
            assert_eq!(c.extension(&E).as_deref(), expected);
        }
    }

    #[test]
    fn string_invalid_last_record_uses_declared_default() {
        const E: Extension<StringCodec> =
            Extension::with_default(1, CARRIER, || "fallback".to_string());
        let mut c = Carrier::default();
        c.unknown.push(ld(1, b"earlier".to_vec()));
        c.unknown.push(ld(1, vec![0xFF]));
        assert_eq!(c.extension_or_default(&E), "fallback");
    }

    #[test]
    fn string_absent_or_wrong_wire_type_only_is_none() {
        const E: Extension<StringCodec> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        assert_eq!(c.extension(&E), None);
        c.unknown.push(ld(2, b"other".to_vec()));
        c.unknown.push(varint(1, 42));
        c.unknown.push(fixed32(1, 42));
        c.unknown.push(fixed64(1, 42));
        assert_eq!(c.extension(&E), None);
    }

    #[test]
    fn bytes_roundtrip() {
        const E: Extension<BytesCodec> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.set_extension(&E, vec![0xDE, 0xAD, 0xBE, 0xEF]);
        assert_eq!(c.extension(&E), Some(vec![0xDE, 0xAD, 0xBE, 0xEF]));
    }

    // ── Repeated scalar ─────────────────────────────────────────────────────

    #[test]
    fn repeated_scalar_unpacked() {
        const E: Extension<Repeated<Int32>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.unknown.push(varint(1, 1));
        c.unknown.push(varint(1, 2));
        c.unknown.push(varint(1, 3));
        assert_eq!(c.extension(&E), vec![1, 2, 3]);
    }

    #[test]
    fn repeated_scalar_packed() {
        // Packed varint payload for [1, 2, 300]: 0x01 0x02 0xAC 0x02
        const E: Extension<Repeated<Int32>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.unknown.push(ld(1, vec![0x01, 0x02, 0xAC, 0x02]));
        assert_eq!(c.extension(&E), vec![1, 2, 300]);
    }

    #[test]
    fn repeated_scalar_mixed_packed_unpacked() {
        const E: Extension<Repeated<Int32>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.unknown.push(varint(1, 1));
        c.unknown.push(ld(1, vec![0x02, 0x03])); // packed [2, 3]
        c.unknown.push(varint(1, 4));
        assert_eq!(c.extension(&E), vec![1, 2, 3, 4]);
    }

    #[test]
    fn repeated_scalar_fixed32_packed() {
        // Packed fixed32 payload for [1, 2]: 01 00 00 00 02 00 00 00
        const E: Extension<Repeated<Fixed32>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.unknown.push(ld(1, vec![1, 0, 0, 0, 2, 0, 0, 0]));
        assert_eq!(c.extension(&E), vec![1_u32, 2_u32]);
    }

    #[test]
    fn repeated_fixed64_packed_preserves_mixed_records_and_partial_tails() {
        const E: Extension<Repeated<Fixed64>> = Extension::new(1, CARRIER);
        for tail_len in 0..8 {
            let mut c = Carrier::default();
            c.unknown.push(UnknownField {
                number: 1,
                data: UnknownFieldData::Fixed64(u64::MAX),
            });
            let mut bytes = Vec::new();
            bytes.extend_from_slice(&0x0102_0304_0506_0708_u64.to_le_bytes());
            bytes.extend_from_slice(&0_u64.to_le_bytes());
            bytes.extend_from_slice(&[0xAB; 7][..tail_len]);
            c.unknown.push(ld(1, bytes));
            c.unknown.push(UnknownField {
                number: 1,
                data: UnknownFieldData::Fixed64(7),
            });
            assert_eq!(c.extension(&E), vec![u64::MAX, 0x0102_0304_0506_0708, 0, 7]);
        }
    }

    #[test]
    fn repeated_scalar_wrong_wire_type_skipped() {
        const E: Extension<Repeated<Int32>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.unknown.push(varint(1, 1));
        c.unknown.push(fixed32(1, 0xDEAD)); // wrong, skipped
        c.unknown.push(varint(1, 2));
        assert_eq!(c.extension(&E), vec![1, 2]);
    }

    #[test]
    fn repeated_scalar_set_roundtrip() {
        const E: Extension<Repeated<Sint32>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.set_extension(&E, vec![-1, 0, 1, -100]);
        assert_eq!(c.extension(&E), vec![-1, 0, 1, -100]);
        // One record per element.
        assert_eq!(c.unknown.len(), 4);
    }

    #[test]
    fn repeated_string() {
        const E: Extension<Repeated<StringCodec>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.set_extension(&E, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(c.extension(&E), vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn repeated_string_malformed_element_skipped() {
        const E: Extension<Repeated<StringCodec>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.unknown.push(ld(1, b"ok".to_vec()));
        c.unknown.push(ld(1, vec![0xFF])); // invalid UTF-8, skipped
        c.unknown.push(ld(1, b"also ok".to_vec()));
        // StringCodec::decode_packed is a no-op, so the malformed element
        // contributes nothing.
        assert_eq!(
            c.extension(&E),
            vec!["ok".to_string(), "also ok".to_string()]
        );
    }

    #[test]
    fn repeated_empty_set_not_present() {
        const E: Extension<Repeated<Int32>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.set_extension(&E, vec![]);
        assert!(!c.has_extension(&E));
        assert_eq!(c.extension(&E), Vec::<i32>::new());
    }

    #[test]
    fn packed_repeated_set_twice_one_record() {
        const E: Extension<PackedRepeated<Int32>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.set_extension(&E, vec![1, 2]);
        c.set_extension(&E, vec![3, 4, 5]);
        assert_eq!(c.unknown.len(), 1);
        assert_eq!(c.extension(&E), vec![3, 4, 5]);
    }

    // ── PackedRepeated ──────────────────────────────────────────────────────

    #[test]
    fn packed_repeated_encode_one_record() {
        const E: Extension<PackedRepeated<Int32>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.set_extension(&E, vec![1, 2, 300]);
        // Exactly one record.
        assert_eq!(c.unknown.len(), 1);
        assert_eq!(
            c.unknown.iter().next().unwrap().data,
            UnknownFieldData::LengthDelimited(vec![0x01, 0x02, 0xAC, 0x02])
        );
        // And it roundtrips.
        assert_eq!(c.extension(&E), vec![1, 2, 300]);
    }

    #[test]
    fn packed_repeated_decode_accepts_unpacked() {
        // PackedRepeated decode is identical to Repeated decode — accepts both.
        const E: Extension<PackedRepeated<Int32>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.unknown.push(varint(1, 1));
        c.unknown.push(varint(1, 2));
        assert_eq!(c.extension(&E), vec![1, 2]);
    }

    #[test]
    fn packed_repeated_empty_not_present() {
        const E: Extension<PackedRepeated<Int32>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.set_extension(&E, vec![]);
        assert!(!c.has_extension(&E));
    }

    #[test]
    fn packed_repeated_fixed64_roundtrip() {
        const E: Extension<PackedRepeated<Sfixed64>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.set_extension(&E, vec![-1_i64, 0, i64::MAX]);
        assert_eq!(c.unknown.len(), 1);
        assert_eq!(c.extension(&E), vec![-1_i64, 0, i64::MAX]);
    }

    #[test]
    fn packed_fixed_width_extenders_append_only_complete_elements() {
        for count in [0usize, 1, 15, 16, 17, 1024] {
            let words32: Vec<u32> = (0..count).map(|i| 0xbf80_0000u32 + i as u32).collect();
            let mut bytes32 = Vec::with_capacity(count * 4 + 3);
            for &word in &words32 {
                bytes32.extend_from_slice(&word.to_le_bytes());
            }
            bytes32.extend_from_slice(&[0xaa, 0xbb, 0xcc]);

            let mut fixed32 = vec![7u32];
            Fixed32::decode_packed(&bytes32, &mut fixed32);
            assert_eq!(fixed32[0], 7);
            assert_eq!(&fixed32[1..], words32.as_slice());

            let mut sfixed32 = Vec::new();
            Sfixed32::decode_packed(&bytes32, &mut sfixed32);
            assert_eq!(sfixed32.len(), count);
            for (actual, &expected) in sfixed32.iter().zip(&words32) {
                assert_eq!(*actual as u32, expected);
            }

            let mut floats = Vec::new();
            Float::decode_packed(&bytes32, &mut floats);
            assert_eq!(floats.len(), count);
            for (actual, &expected) in floats.iter().zip(&words32) {
                assert_eq!(actual.to_bits(), expected);
            }

            let words64: Vec<u64> = (0..count)
                .map(|i| 0xbff0_0000_0000_0000u64 + i as u64)
                .collect();
            let mut bytes64 = Vec::with_capacity(count * 8 + 7);
            for &word in &words64 {
                bytes64.extend_from_slice(&word.to_le_bytes());
            }
            bytes64.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7]);

            let mut fixed64 = vec![9u64];
            Fixed64::decode_packed(&bytes64, &mut fixed64);
            assert_eq!(fixed64[0], 9);
            assert_eq!(&fixed64[1..], words64.as_slice());

            let mut sfixed64 = Vec::new();
            Sfixed64::decode_packed(&bytes64, &mut sfixed64);
            assert_eq!(sfixed64.len(), count);
            for (actual, &expected) in sfixed64.iter().zip(&words64) {
                assert_eq!(*actual as u64, expected);
            }

            let mut doubles = Vec::new();
            Double::decode_packed(&bytes64, &mut doubles);
            assert_eq!(doubles.len(), count);
            for (actual, &expected) in doubles.iter().zip(&words64) {
                assert_eq!(actual.to_bits(), expected);
            }
        }
    }

    #[test]
    fn packed_fixed_width_extension_accepts_mixed_records() {
        const E: Extension<PackedRepeated<Fixed32>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.unknown.push(fixed32(1, 9));
        c.unknown.push(ld(1, vec![10, 0, 0, 0, 11, 0, 0, 0, 0xee]));
        c.unknown.push(varint(1, 99)); // wrong wire type
        c.unknown.push(fixed32(1, 12));
        assert_eq!(c.extension(&E), vec![9, 10, 11, 12]);
    }

    #[test]
    fn packed_extension_encodes_large_scalar_vectors() {
        const FIXED: Extension<PackedRepeated<Fixed32>> = Extension::new(1, CARRIER);
        const VARINT: Extension<PackedRepeated<Int32>> = Extension::new(2, CARRIER);
        let mut c = Carrier::default();
        let fixed: Vec<u32> = (0..1024).collect();
        let varint: Vec<i32> = (0..1024).collect();

        c.set_extension(&FIXED, fixed.clone());
        c.set_extension(&VARINT, varint.clone());
        assert_eq!(c.extension(&FIXED), fixed);
        assert_eq!(c.extension(&VARINT), varint);
        assert_eq!(c.unknown.len(), 2);
    }

    // ── MessageCodec ────────────────────────────────────────────────────────

    // Minimal test message: two i32 fields (numbers 1 and 2). Unknown fields
    // are skipped, not preserved — see `BudgetMsg` below for a double that
    // preserves them and charges the decode budget for doing so.
    // Hand-written to avoid a codegen dependency in the runtime crate's tests.
    #[derive(Clone, Default, PartialEq, Debug)]
    struct TestMsg {
        a: i32,
        b: i32,
        unknown: UnknownFields,
    }

    impl crate::DefaultInstance for TestMsg {
        fn default_instance() -> &'static Self {
            static INST: crate::__private::OnceBox<TestMsg> = crate::__private::OnceBox::new();
            INST.get_or_init(|| alloc::boxed::Box::new(TestMsg::default()))
        }
    }

    impl crate::Message for TestMsg {
        fn compute_size(&self, _cache: &mut crate::SizeCache) -> u32 {
            let mut n = 0;
            if self.a != 0 {
                n += 1 + crate::encoding::varint_len(self.a as i64 as u64);
            }
            if self.b != 0 {
                n += 1 + crate::encoding::varint_len(self.b as i64 as u64);
            }
            n += self.unknown.encoded_len();
            n as u32
        }
        fn write_to(&self, _cache: &mut crate::SizeCache, buf: &mut impl crate::EncodeSink) {
            use crate::encoding::encode_varint;
            if self.a != 0 {
                encode_varint(1 << 3, buf);
                encode_varint(self.a as i64 as u64, buf);
            }
            if self.b != 0 {
                encode_varint(2 << 3, buf);
                encode_varint(self.b as i64 as u64, buf);
            }
            self.unknown.write_to(buf);
        }
        fn merge_field(
            &mut self,
            tag: crate::encoding::Tag,
            buf: &mut impl bytes::Buf,
            _ctx: crate::DecodeContext<'_>,
        ) -> Result<(), crate::DecodeError> {
            match tag.field_number() {
                1 => self.a = crate::types::decode_int32(buf)?,
                2 => self.b = crate::types::decode_int32(buf)?,
                _ => crate::encoding::skip_field(tag, buf)?,
            }
            Ok(())
        }
        fn clear(&mut self) {
            *self = Self::default();
        }
    }

    #[test]
    fn message_single_record() {
        const E: Extension<MessageCodec<TestMsg>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        // Wire for TestMsg{a:5, b:0}: tag(1,varint)=0x08, value=0x05.
        c.unknown.push(ld(1, vec![0x08, 0x05]));
        let got = c.extension(&E).expect("decoded");
        assert_eq!(got.a, 5);
        assert_eq!(got.b, 0);
    }

    #[test]
    fn message_split_records_merge() {
        // Proto spec: multiple records at the same field number merge.
        // Record 1 sets a=5, record 2 sets b=7 — result has both.
        const E: Extension<MessageCodec<TestMsg>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.unknown.push(ld(1, vec![0x08, 0x05])); // a=5
        c.unknown.push(ld(1, vec![0x10, 0x07])); // b=7
        let got = c.extension(&E).expect("decoded");
        assert_eq!(got.a, 5);
        assert_eq!(got.b, 7);
    }

    #[test]
    fn message_absent_is_none() {
        const E: Extension<MessageCodec<TestMsg>> = Extension::new(1, CARRIER);
        let c = Carrier::default();
        assert!(c.extension(&E).is_none());
    }

    #[test]
    fn message_malformed_is_none() {
        const E: Extension<MessageCodec<TestMsg>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        // Truncated varint: high bit set, no continuation.
        c.unknown.push(ld(1, vec![0x08, 0x80]));
        assert!(c.extension(&E).is_none());
    }

    #[test]
    fn message_set_get_roundtrip() {
        const E: Extension<MessageCodec<TestMsg>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.set_extension(
            &E,
            TestMsg {
                a: 3,
                b: -1,
                unknown: UnknownFields::new(),
            },
        );
        let got = c.extension(&E).expect("decoded");
        assert_eq!(got.a, 3);
        assert_eq!(got.b, -1);
    }

    // ── Budgets are shared across an extension's records ────────────────

    /// A message that preserves unknown fields *through the decode context*,
    /// the way generated code does — so a budget can actually be exhausted.
    /// (`TestMsg` above skips them, so it never spends anything.)
    #[derive(Debug, Default, Clone, PartialEq)]
    struct BudgetMsg {
        unknown: UnknownFields,
    }

    impl crate::DefaultInstance for BudgetMsg {
        fn default_instance() -> &'static Self {
            static INST: crate::__private::OnceBox<BudgetMsg> = crate::__private::OnceBox::new();
            INST.get_or_init(|| alloc::boxed::Box::new(BudgetMsg::default()))
        }
    }

    impl crate::Message for BudgetMsg {
        fn compute_size(&self, _cache: &mut crate::SizeCache) -> u32 {
            self.unknown.encoded_len() as u32
        }
        fn write_to(&self, _cache: &mut crate::SizeCache, buf: &mut impl crate::EncodeSink) {
            self.unknown.write_to(buf);
        }
        fn merge_field(
            &mut self,
            tag: crate::encoding::Tag,
            buf: &mut impl bytes::Buf,
            ctx: crate::DecodeContext<'_>,
        ) -> Result<(), crate::DecodeError> {
            self.unknown
                .push(crate::encoding::decode_unknown_field(tag, buf, ctx)?);
            Ok(())
        }
        fn clear(&mut self) {
            *self = Self::default();
        }
    }

    #[cfg(feature = "json")]
    #[test]
    fn group_extensions_use_the_remaining_json_depth() {
        // Extension 1 contains one nested empty group (field 2).
        let fields = UnknownFields::decode_from_slice(&[0x0b, 0x13, 0x14, 0x0c]).unwrap();
        type Codec = MessageCodec<BudgetMsg>;
        let group = ExtensionEncoding::Group;
        assert_eq!(
            Codec::decode_with_depth_limit(1, &fields, &crate::DecodeOptions::new(), 1, group)
                .unwrap()
                .unwrap()
                .1,
            1
        );
        assert_eq!(
            Codec::decode_repeated_with_depth_limit(
                1,
                &fields,
                &crate::DecodeOptions::new(),
                1,
                group
            )
            .unwrap()[0]
                .1,
            1
        );
        assert!(matches!(
            Codec::decode_with_depth_limit(1, &fields, &crate::DecodeOptions::new(), 0, group),
            Err(crate::DecodeError::RecursionLimitExceeded)
        ));
        assert!(matches!(
            Codec::decode_repeated_with_depth_limit(
                1,
                &fields,
                &crate::DecodeOptions::new(),
                0,
                group
            ),
            Err(crate::DecodeError::RecursionLimitExceeded)
        ));
    }

    /// Wire bytes for a message carrying `n` unknown varint fields at field
    /// 9 (two bytes each: tag, value).
    fn unknowns_payload(n: usize) -> Vec<u8> {
        let mut v = Vec::with_capacity(n * 2);
        for _ in 0..n {
            v.push(9 << 3); // field 9, varint
            v.push(0x00);
        }
        v
    }

    /// An extension's records share one decode budget rather than each
    /// getting a full one.
    ///
    /// The carrier's own decode sees only opaque records and charges one
    /// slot each, so an unshared budget here is invisible from outside.
    #[test]
    fn message_extension_records_share_one_budget() {
        const E: Extension<MessageCodec<BudgetMsg>> = Extension::new(1, CARRIER);

        // Two records, each comfortably inside the per-record allowance but
        // together past it.
        let per_record = 2 * crate::DEFAULT_UNKNOWN_FIELD_LIMIT / 3;
        let mut c = Carrier::default();
        c.unknown.push(ld(1, unknowns_payload(per_record)));
        c.unknown.push(ld(1, unknowns_payload(per_record)));

        assert!(
            c.extension(&E).is_none(),
            "two records totalling {} unknown fields must exhaust the shared \
             {} allowance",
            2 * per_record,
            crate::DEFAULT_UNKNOWN_FIELD_LIMIT
        );

        // One record of the same size is still fine — a ceiling, not a wall.
        let mut ok = Carrier::default();
        ok.unknown.push(ld(1, unknowns_payload(per_record)));
        assert!(ok.extension(&E).is_some());
    }

    /// The repeated form retains every element simultaneously, so it shares
    /// a budget for the same reason.
    #[test]
    fn repeated_message_extension_elements_share_one_budget() {
        const E: Extension<Repeated<MessageCodec<BudgetMsg>>> = Extension::new(1, CARRIER);

        let per_record = 2 * crate::DEFAULT_UNKNOWN_FIELD_LIMIT / 3;
        let mut c = Carrier::default();
        c.unknown.push(ld(1, unknowns_payload(per_record)));
        c.unknown.push(ld(1, unknowns_payload(per_record)));

        // `decode_one_ctx` returns `None` for the over-budget record, and
        // the repeated path drops it rather than aborting, so the observable
        // effect is a short list rather than an error.
        assert_eq!(
            c.extension(&E).len(),
            1,
            "the second element must not get a fresh allowance"
        );
    }

    #[test]
    fn repeated_message_extension_charges_each_output_message() {
        let mut fields = UnknownFields::new();
        for _ in 0..3 {
            fields.push(ld(1, Vec::new()));
        }
        let unknown_limit = core::cell::Cell::new(crate::DEFAULT_UNKNOWN_FIELD_LIMIT);
        let element_limit = core::cell::Cell::new(2 * core::mem::size_of::<TestMsg>());
        let ctx = crate::DecodeContext::new(crate::RECURSION_LIMIT, &unknown_limit)
            .with_element_memory(&element_limit);

        let decoded = decode_repeated_with_context::<MessageCodec<TestMsg>>(1, &fields, ctx);

        assert_eq!(decoded.len(), 2);
        assert_eq!(element_limit.get(), 0);
    }

    #[test]
    fn repeated_group_extension_charges_each_output_message() {
        let mut fields = UnknownFields::new();
        for _ in 0..3 {
            fields.push(group(1, UnknownFields::new()));
        }
        let unknown_limit = core::cell::Cell::new(crate::DEFAULT_UNKNOWN_FIELD_LIMIT);
        let element_limit = core::cell::Cell::new(2 * core::mem::size_of::<TestMsg>());
        let ctx = crate::DecodeContext::new(crate::RECURSION_LIMIT, &unknown_limit)
            .with_element_memory(&element_limit);

        let decoded = decode_repeated_with_context::<GroupCodec<TestMsg>>(1, &fields, ctx);

        assert_eq!(decoded.len(), 2);
        assert_eq!(element_limit.get(), 0);
    }

    /// A malformed element is skipped and its `size_of` charge stays spent.
    #[test]
    fn repeated_message_extension_keeps_the_charge_of_a_malformed_element() {
        let mut fields = UnknownFields::new();
        fields.push(ld(1, vec![0x08, 0x80])); // truncated varint
        fields.push(ld(1, vec![0x08, 0x03])); // valid message
        let unknown_limit = core::cell::Cell::new(crate::DEFAULT_UNKNOWN_FIELD_LIMIT);
        let element_limit = core::cell::Cell::new(2 * core::mem::size_of::<TestMsg>());
        let ctx = crate::DecodeContext::new(crate::RECURSION_LIMIT, &unknown_limit)
            .with_element_memory(&element_limit);

        let decoded = decode_repeated_with_context::<MessageCodec<TestMsg>>(1, &fields, ctx);

        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].a, 3);
        assert_eq!(element_limit.get(), 0);
    }

    #[test]
    fn repeated_group_extension_keeps_the_charge_of_a_malformed_element() {
        let mut malformed = UnknownFields::new();
        malformed.push(varint(0, 1)); // field number zero is invalid
        let mut fields = UnknownFields::new();
        fields.push(group(1, malformed));
        fields.push(group(1, inner_a(3)));
        let unknown_limit = core::cell::Cell::new(crate::DEFAULT_UNKNOWN_FIELD_LIMIT);
        let element_limit = core::cell::Cell::new(2 * core::mem::size_of::<TestMsg>());
        let ctx = crate::DecodeContext::new(crate::RECURSION_LIMIT, &unknown_limit)
            .with_element_memory(&element_limit);

        let decoded = decode_repeated_with_context::<GroupCodec<TestMsg>>(1, &fields, ctx);

        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].a, 3);
        assert_eq!(element_limit.get(), 0);
    }

    /// A message that charges the element-memory budget from inside its own
    /// decode, as a generated message with a repeated field does: each
    /// varint at field 1 costs `ITEM_CHARGE`.
    #[derive(Debug, Default, Clone, PartialEq)]
    struct ListMsg {
        items: Vec<u64>,
    }

    impl ListMsg {
        const ITEM_CHARGE: usize = 64;
    }

    impl crate::DefaultInstance for ListMsg {
        fn default_instance() -> &'static Self {
            static INST: crate::__private::OnceBox<ListMsg> = crate::__private::OnceBox::new();
            INST.get_or_init(|| alloc::boxed::Box::new(ListMsg::default()))
        }
    }

    impl crate::Message for ListMsg {
        fn compute_size(&self, _cache: &mut crate::SizeCache) -> u32 {
            0
        }
        fn write_to(&self, _cache: &mut crate::SizeCache, _buf: &mut impl crate::EncodeSink) {}
        fn merge_field(
            &mut self,
            tag: crate::encoding::Tag,
            buf: &mut impl bytes::Buf,
            ctx: crate::DecodeContext<'_>,
        ) -> Result<(), crate::DecodeError> {
            if tag.field_number() == 1 {
                ctx.register_element_memory(Self::ITEM_CHARGE)?;
                self.items.push(crate::encoding::decode_varint(buf)?);
                Ok(())
            } else {
                crate::encoding::skip_field(tag, buf)
            }
        }
        fn clear(&mut self) {
            self.items.clear();
        }
    }

    /// The loop stops at an element that exhausts the element-memory budget
    /// from inside its own decode. The budget that element could not use
    /// would hold the smaller element after it, which is not returned: the
    /// result is the elements before the stop.
    #[test]
    fn repeated_message_extension_stops_at_an_element_that_exhausts_the_budget() {
        let element = core::mem::size_of::<ListMsg>();
        // What is left for the second element's item is less than the item
        // costs, and enough for the third element.
        assert!(element + ListMsg::ITEM_CHARGE / 2 < ListMsg::ITEM_CHARGE);
        let mut fields = UnknownFields::new();
        fields.push(ld(1, Vec::new()));
        fields.push(ld(1, vec![0x08, 0x01])); // one item, which does not fit
        fields.push(ld(1, Vec::new()));
        let unknown_limit = core::cell::Cell::new(crate::DEFAULT_UNKNOWN_FIELD_LIMIT);
        let element_limit = core::cell::Cell::new(3 * element + ListMsg::ITEM_CHARGE / 2);
        let ctx = crate::DecodeContext::new(crate::RECURSION_LIMIT, &unknown_limit)
            .with_element_memory(&element_limit);

        let decoded = decode_repeated_with_context::<MessageCodec<ListMsg>>(1, &fields, ctx);

        assert_eq!(decoded, [ListMsg::default()]);
        assert_eq!(element_limit.get(), 0);
    }

    /// A zero-sized message whose decode charges the element-memory budget:
    /// each varint at field 1 costs `ITEM_CHARGE`. Its `size_of` charge is 0,
    /// so it always fits a spent budget.
    #[derive(Debug, Default, Clone, PartialEq)]
    struct ZeroSizedMsg;

    impl ZeroSizedMsg {
        const ITEM_CHARGE: usize = 64;
    }

    impl crate::DefaultInstance for ZeroSizedMsg {
        fn default_instance() -> &'static Self {
            &Self
        }
    }

    impl crate::Message for ZeroSizedMsg {
        fn compute_size(&self, _cache: &mut crate::SizeCache) -> u32 {
            0
        }
        fn write_to(&self, _cache: &mut crate::SizeCache, _buf: &mut impl crate::EncodeSink) {}
        fn merge_field(
            &mut self,
            tag: crate::encoding::Tag,
            buf: &mut impl bytes::Buf,
            ctx: crate::DecodeContext<'_>,
        ) -> Result<(), crate::DecodeError> {
            if tag.field_number() == 1 {
                ctx.register_element_memory(Self::ITEM_CHARGE)?;
            }
            crate::encoding::skip_field(tag, buf)
        }
        fn clear(&mut self) {}
    }

    /// The loop itself stops once the budget is spent. An element of a
    /// zero-sized type would still fit a budget of 0, so it is the stop, not
    /// a failed charge, that keeps the record after the over-budget one out
    /// of the result.
    #[test]
    fn repeated_message_extension_reads_no_record_after_the_budget_is_spent() {
        let mut fields = UnknownFields::new();
        fields.push(ld(1, vec![0x08, 0x01])); // one item, which does not fit
        fields.push(ld(1, Vec::new()));
        let unknown_limit = core::cell::Cell::new(crate::DEFAULT_UNKNOWN_FIELD_LIMIT);
        let element_limit = core::cell::Cell::new(ZeroSizedMsg::ITEM_CHARGE / 2);
        let ctx = crate::DecodeContext::new(crate::RECURSION_LIMIT, &unknown_limit)
            .with_element_memory(&element_limit);

        let decoded = decode_repeated_with_context::<MessageCodec<ZeroSizedMsg>>(1, &fields, ctx);

        assert_eq!(decoded, []);
        assert_eq!(element_limit.get(), 0);
    }

    /// The way `decode_one_ctx` tells an override outside this crate to end
    /// the list: charging exactly what remains leaves the budget at 0.
    #[test]
    fn charging_the_remaining_element_memory_spends_the_budget() {
        let unknown_limit = core::cell::Cell::new(crate::DEFAULT_UNKNOWN_FIELD_LIMIT);
        let element_limit = core::cell::Cell::new(40);
        let ctx = crate::DecodeContext::new(crate::RECURSION_LIMIT, &unknown_limit)
            .with_element_memory(&element_limit);

        let rest = ctx.remaining_element_memory().unwrap();
        ctx.register_element_memory(rest).unwrap();

        assert_eq!(ctx.remaining_element_memory(), Some(0));
    }

    /// A malformed element does not stop the loop while the budget has room:
    /// it is skipped and the next record is read.
    #[test]
    fn repeated_message_extension_skips_malformed_elements_before_the_budget_is_spent() {
        let mut fields = UnknownFields::new();
        fields.push(ld(1, vec![0x08, 0x80])); // truncated varint
        fields.push(varint(1, 7)); // wrong wire type
        fields.push(ld(1, vec![0x08, 0x03]));
        let unknown_limit = core::cell::Cell::new(crate::DEFAULT_UNKNOWN_FIELD_LIMIT);
        let element_limit = core::cell::Cell::new(4 * core::mem::size_of::<TestMsg>());
        let ctx = crate::DecodeContext::new(crate::RECURSION_LIMIT, &unknown_limit)
            .with_element_memory(&element_limit);

        let decoded = decode_repeated_with_context::<MessageCodec<TestMsg>>(1, &fields, ctx);

        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].a, 3);
    }

    /// A message with a large inline footprint, so that a few hundred
    /// elements reach the default element-memory budget.
    #[derive(Clone, PartialEq)]
    struct WideMsg {
        pad: [u8; 64 * 1024],
    }

    impl Default for WideMsg {
        fn default() -> Self {
            Self {
                pad: [0; 64 * 1024],
            }
        }
    }

    impl crate::DefaultInstance for WideMsg {
        fn default_instance() -> &'static Self {
            static INST: crate::__private::OnceBox<WideMsg> = crate::__private::OnceBox::new();
            INST.get_or_init(|| alloc::boxed::Box::new(WideMsg::default()))
        }
    }

    impl crate::Message for WideMsg {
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
            self.pad.fill(0);
        }
    }

    /// `extension()` has no error channel, so a repeated message or group
    /// extension that outgrows the default budget comes back holding the
    /// elements that fit.
    #[test]
    fn extension_getter_stops_repeated_messages_at_default_budget() {
        const MESSAGES: Extension<Repeated<MessageCodec<WideMsg>>> = Extension::new(1, CARRIER);
        const GROUPS: Extension<Repeated<GroupCodec<WideMsg>>> = Extension::new(2, CARRIER);
        let fit = crate::DEFAULT_ELEMENT_MEMORY_LIMIT / core::mem::size_of::<WideMsg>();
        let mut c = Carrier::default();
        for _ in 0..fit + 3 {
            c.unknown.push(ld(1, Vec::new()));
            c.unknown.push(group(2, UnknownFields::new()));
        }

        assert_eq!(c.extension(&MESSAGES).len(), fit);
        assert_eq!(c.extension(&GROUPS).len(), fit);
    }

    /// Group-valued extensions share a budget for the same reason, in both
    /// the singular and repeated forms.
    ///
    /// Codegen emits `Repeated<GroupCodec<M>>` for a proto2 `repeated group`
    /// extension, so this is a real shape, not a hypothetical one — and it
    /// takes its own `decode_one_ctx` override to reach, because the
    /// defaulted one forwards to the budget-minting `decode_one`.
    #[test]
    fn group_extension_records_share_one_budget() {
        const SINGULAR: Extension<GroupCodec<BudgetMsg>> = Extension::new(1, CARRIER);
        const REPEATED: Extension<Repeated<GroupCodec<BudgetMsg>>> = Extension::new(1, CARRIER);

        // A group record holds its payload as nested unknown fields rather
        // than raw bytes, so build it from `UnknownFields` directly.
        let per_record = 2 * crate::DEFAULT_UNKNOWN_FIELD_LIMIT / 3;
        let record = || {
            let mut inner = UnknownFields::new();
            for _ in 0..per_record {
                inner.push(varint(9, 0));
            }
            group(1, inner)
        };

        let mut c = Carrier::default();
        c.unknown.push(record());
        c.unknown.push(record());

        assert!(
            c.extension(&SINGULAR).is_none(),
            "two group records must share one allowance"
        );
        assert_eq!(
            c.extension(&REPEATED).len(),
            1,
            "the repeated group form must share it too"
        );
    }

    // ── Over-limit message values (2 GiB encode guard) ──────────────────

    use crate::test_doubles::SizedMsg;

    fn huge_msg() -> SizedMsg {
        SizedMsg {
            reported_size: crate::MAX_MESSAGE_BYTES + 1,
        }
    }

    #[test]
    fn try_set_extension_over_limit_errs_and_leaves_priors() {
        const E: Extension<MessageCodec<SizedMsg>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.unknown.push(ld(1, vec![0x08, 0x05])); // prior record at the number
        c.unknown.push(varint(7, 9)); // unrelated record
        assert_eq!(
            c.try_set_extension(&E, huge_msg()),
            Err(EncodeError::MessageTooLarge)
        );
        // On Err the extendee is untouched: the prior record at the
        // extension's number is retained, not cleared.
        assert_eq!(c.unknown.iter().count(), 2);
        assert!(c.unknown.iter().any(|f| f.number == 1));
    }

    #[test]
    fn try_set_extension_scalar_replaces_priors() {
        const E: Extension<Int32> = Extension::new(3, CARRIER);
        let mut c = Carrier::default();
        c.unknown.push(varint(3, 1));
        c.unknown.push(varint(3, 2));
        c.try_set_extension(&E, 42).expect("scalars cannot fail");
        assert_eq!(c.extension(&E), Some(42));
        assert_eq!(c.unknown.iter().filter(|f| f.number == 3).count(), 1);
    }

    #[test]
    #[should_panic(expected = "2 GiB protobuf limit")]
    fn set_extension_over_limit_panics() {
        const E: Extension<MessageCodec<SizedMsg>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.set_extension(&E, huge_msg());
    }

    #[test]
    fn try_set_extension_repeated_message_over_limit_errs() {
        const E: Extension<Repeated<MessageCodec<SizedMsg>>> = Extension::new(2, CARRIER);
        let mut c = Carrier::default();
        assert_eq!(
            c.try_set_extension(&E, vec![huge_msg()]),
            Err(EncodeError::MessageTooLarge)
        );
        assert_eq!(c.unknown.iter().count(), 0);
    }

    #[test]
    fn message_unknown_fields_survive_roundtrip() {
        // The extension message's *own* unknown fields survive get→set→get.
        const E: Extension<MessageCodec<TestMsg>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        // Wire for TestMsg with a=5 AND an unknown field 99 (tag=99<<3|0=0x318, varint 42).
        // 0x318 = 792 → varint: 0x98 0x06. Value 42 → 0x2A.
        c.unknown.push(ld(1, vec![0x08, 0x05, 0x98, 0x06, 0x2A]));
        let got = c.extension(&E).expect("decoded");
        assert_eq!(got.a, 5);
        // The unknown field was preserved inside TestMsg — actually wait,
        // our TestMsg::merge_field skips unknowns rather than storing them.
        // Redo this test with set→get instead.
        let mut inner_unk = UnknownFields::new();
        inner_unk.push(varint(99, 42));
        let msg = TestMsg {
            a: 5,
            b: 0,
            unknown: inner_unk,
        };
        let mut c = Carrier::default();
        c.set_extension(&E, msg);
        // Re-encode to bytes and decode — the unknown bytes are in the payload.
        use crate::Message;
        let mut roundtrip = TestMsg::default();
        if let UnknownFieldData::LengthDelimited(bytes) = &c.unknown.iter().next().unwrap().data {
            // Our TestMsg doesn't actually preserve unknowns on decode, so
            // verify the *wire* contains them instead.
            assert!(bytes.len() > 2, "payload includes unknown-field bytes");
            // Find the tag for field 99 in the encoded bytes.
            assert!(bytes.windows(3).any(|w| w == [0x98, 0x06, 0x2A]));
            // And decode of field 1 still works.
            roundtrip.merge_from_slice(bytes).unwrap();
            assert_eq!(roundtrip.a, 5);
        } else {
            panic!("expected LengthDelimited");
        }
    }

    #[test]
    fn repeated_message() {
        const E: Extension<Repeated<MessageCodec<TestMsg>>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.unknown.push(ld(1, vec![0x08, 0x01])); // a=1
        c.unknown.push(ld(1, vec![0x08, 0x02])); // a=2
        let got = c.extension(&E);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].a, 1);
        assert_eq!(got[1].a, 2);
    }

    #[test]
    fn repeated_message_malformed_element_skipped() {
        const E: Extension<Repeated<MessageCodec<TestMsg>>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.unknown.push(ld(1, vec![0x08, 0x01])); // a=1, ok
        c.unknown.push(ld(1, vec![0x08, 0x80])); // truncated, skipped
        c.unknown.push(ld(1, vec![0x08, 0x03])); // a=3, ok
        let got = c.extension(&E);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].a, 1);
        assert_eq!(got[1].a, 3);
    }

    // ── GroupCodec ──────────────────────────────────────────────────────────

    // Group-encoded message extensions (proto2 `group` syntax, editions
    // DELIMITED). Wire data is UnknownFieldData::Group(inner) instead of
    // LengthDelimited(bytes); inner is an already-parsed UnknownFields tree.

    /// Build an `UnknownFields` containing field-1-varint-v — matches
    /// `TestMsg{a: v as i32}` when re-serialized and merged.
    fn inner_a(v: u64) -> UnknownFields {
        let mut inner = UnknownFields::new();
        inner.push(varint(1, v));
        inner
    }

    #[test]
    fn group_single_record() {
        const E: Extension<GroupCodec<TestMsg>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.unknown.push(group(1, inner_a(5)));
        let got = c.extension(&E).expect("decoded");
        assert_eq!(got.a, 5);
        assert_eq!(got.b, 0);
    }

    #[test]
    fn group_split_records_merge() {
        // Proto spec: multiple records at the same field number merge.
        // Record 1 sets a=5, record 2 sets b=7 — result has both.
        const E: Extension<GroupCodec<TestMsg>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.unknown.push(group(1, inner_a(5)));
        let mut inner_b = UnknownFields::new();
        inner_b.push(varint(2, 7));
        c.unknown.push(group(1, inner_b));
        let got = c.extension(&E).expect("decoded");
        assert_eq!(got.a, 5);
        assert_eq!(got.b, 7);
    }

    #[test]
    fn group_absent_is_none() {
        const E: Extension<GroupCodec<TestMsg>> = Extension::new(1, CARRIER);
        let c = Carrier::default();
        assert!(c.extension(&E).is_none());
    }

    #[test]
    fn group_wrong_wire_type_is_none() {
        // A LengthDelimited record at the same number does NOT match GroupCodec
        // — decode skips it (would merge if MessageCodec were used).
        const E: Extension<GroupCodec<TestMsg>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.unknown.push(ld(1, vec![0x08, 0x05]));
        assert!(c.extension(&E).is_none());
    }

    #[test]
    fn group_set_get_roundtrip() {
        const E: Extension<GroupCodec<TestMsg>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.set_extension(
            &E,
            TestMsg {
                a: 3,
                b: -1,
                unknown: UnknownFields::new(),
            },
        );
        // Verify the encoded data is a Group variant.
        match &c.unknown.iter().next().unwrap().data {
            UnknownFieldData::Group(_) => {}
            other => panic!("expected Group, got {other:?}"),
        }
        let got = c.extension(&E).expect("decoded");
        assert_eq!(got.a, 3);
        assert_eq!(got.b, -1);
    }

    /// A message whose unknown fields are `depth` groups inside one another.
    fn nested_groups(depth: u32) -> TestMsg {
        let mut unknown = UnknownFields::new();
        for _ in 0..depth {
            let mut outer = UnknownFields::new();
            outer.push(group(99, unknown));
            unknown = outer;
        }
        TestMsg {
            unknown,
            ..Default::default()
        }
    }

    /// Whether a decoder with the default limits reads back what `carrier` has.
    fn decodes_again(carrier: &Carrier) -> bool {
        let mut wire = Vec::new();
        carrier.unknown.write_to(&mut wire);
        UnknownFields::decode_from_slice(&wire).as_ref() == Ok(&carrier.unknown)
    }

    #[test]
    fn group_set_returns_an_error_for_too_many_fields() {
        const E: Extension<GroupCodec<TestMsg>> = Extension::new(1, CARRIER);
        // One slot is for the extension's own group.
        let most = crate::DEFAULT_UNKNOWN_FIELD_LIMIT - 1;
        let mut msg = TestMsg::default();
        msg.unknown.extend((0..most).map(|_| varint(99, 1)));
        let mut c = Carrier::default();
        c.try_set_extension(&E, msg.clone()).expect("at the limit");
        assert!(decodes_again(&c));

        msg.unknown.push(varint(99, 1));
        assert_eq!(
            c.try_set_extension(&E, msg),
            Err(EncodeError::InvalidGroup(
                crate::DecodeError::UnknownFieldLimitExceeded
            ))
        );
    }

    #[test]
    fn group_set_returns_an_error_for_groups_nested_too_deeply() {
        const E: Extension<GroupCodec<TestMsg>> = Extension::new(1, CARRIER);
        const R: Extension<Repeated<GroupCodec<TestMsg>>> = Extension::new(1, CARRIER);
        // One level is for the extension's own group.
        let deepest = nested_groups(crate::RECURSION_LIMIT - 1);
        let mut c = Carrier::default();
        c.try_set_extension(&E, deepest).expect("at the limit");
        assert!(decodes_again(&c));
        let before = c.unknown.clone();

        let too_deep = nested_groups(crate::RECURSION_LIMIT);
        let expected = Err(EncodeError::InvalidGroup(
            crate::DecodeError::RecursionLimitExceeded,
        ));
        assert_eq!(c.try_set_extension(&E, too_deep.clone()), expected);
        assert_eq!(c.try_set_extension(&R, vec![too_deep]), expected);
        assert_eq!(c.unknown, before, "an error leaves the message unchanged");
    }

    #[test]
    #[should_panic(expected = "group extension value cannot be stored: recursion limit exceeded")]
    fn group_set_extension_panics_with_the_reason() {
        const E: Extension<GroupCodec<TestMsg>> = Extension::new(1, CARRIER);
        Carrier::default().set_extension(&E, nested_groups(crate::RECURSION_LIMIT));
    }

    #[test]
    fn group_set_empty_message() {
        // An empty message encodes to zero bytes → empty Group inner.
        // Still counts as present (explicit-presence semantics).
        const E: Extension<GroupCodec<TestMsg>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.set_extension(&E, TestMsg::default());
        assert!(c.has_extension(&E));
        let got = c.extension(&E).expect("decoded");
        assert_eq!(got, TestMsg::default());
    }

    #[test]
    fn repeated_group() {
        const E: Extension<Repeated<GroupCodec<TestMsg>>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.unknown.push(group(1, inner_a(1)));
        c.unknown.push(group(1, inner_a(2)));
        let got = c.extension(&E);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].a, 1);
        assert_eq!(got[1].a, 2);
    }

    #[test]
    fn repeated_group_set_get_roundtrip() {
        const E: Extension<Repeated<GroupCodec<TestMsg>>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        let msgs = vec![
            TestMsg {
                a: 10,
                b: 0,
                unknown: UnknownFields::new(),
            },
            TestMsg {
                a: 0,
                b: 20,
                unknown: UnknownFields::new(),
            },
        ];
        c.set_extension(&E, msgs.clone());
        // Two separate Group records.
        assert_eq!(c.unknown.len(), 2);
        for f in c.unknown.iter() {
            assert!(matches!(f.data, UnknownFieldData::Group(_)));
        }
        assert_eq!(c.extension(&E), msgs);
    }

    // ── All remaining scalar types get a spot-check roundtrip ───────────────

    #[test]
    fn scalar_roundtrip_table() {
        macro_rules! rt {
            ($codec:ty, $v:expr) => {{
                const E: Extension<$codec> = Extension::new(1, CARRIER);
                let mut c = Carrier::default();
                c.set_extension(&E, $v);
                assert_eq!(c.extension(&E), Some($v), stringify!($codec));
            }};
        }
        rt!(Int64, -1_i64);
        rt!(Uint64, u64::MAX);
        rt!(Sint64, i64::MIN);
        rt!(Fixed32, u32::MAX);
        rt!(Fixed64, u64::MAX);
        rt!(Sfixed64, -1_i64);
        rt!(EnumI32, 42);
    }

    #[test]
    fn fixed64_packed_decode_partial_tail_ignored() {
        // 8 bytes = one value; 3 trailing bytes are ignored (not enough for a second).
        const E: Extension<Repeated<Fixed64>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        let mut payload = 42_u64.to_le_bytes().to_vec();
        payload.extend_from_slice(&[0x01, 0x02, 0x03]);
        c.unknown.push(ld(1, payload));
        assert_eq!(c.extension(&E), vec![42_u64]);
    }

    #[test]
    fn varint_packed_decode_malformed_tail_stops() {
        // Good varint 1, then truncated varint (high bit, no continuation).
        const E: Extension<Repeated<Int32>> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.unknown.push(ld(1, vec![0x01, 0x80]));
        assert_eq!(c.extension(&E), vec![1]);
    }

    // Verify unused helper silenced by one use here.
    #[test]
    fn fixed64_wrong_wire_type() {
        const E: Extension<Fixed64> = Extension::new(1, CARRIER);
        let mut c = Carrier::default();
        c.unknown.push(fixed64(1, 0xDEADBEEF));
        assert_eq!(c.extension(&E), Some(0xDEADBEEF_u64));
        let mut c = Carrier::default();
        c.unknown.push(fixed32(1, 0)); // wrong wire type
        assert_eq!(c.extension(&E), None);
    }
}
