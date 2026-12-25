//! Error types for buffa encoding and decoding operations.

/// An error that occurred while decoding a protobuf message.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum DecodeError {
    /// The buffer ended before a complete value could be read.
    #[error("unexpected end of buffer")]
    UnexpectedEof,

    /// A varint exceeded the maximum encoded length of 10 bytes.
    #[error("varint exceeded maximum length of 10 bytes")]
    VarintTooLong,

    /// The wire type in a tag was not a recognised protobuf wire type.
    ///
    /// Carries the raw 3-bit value from the tag for diagnostic purposes.
    #[error("invalid wire type: {0}")]
    InvalidWireType(u32),

    /// The field number decoded from a tag was zero, or the tag varint
    /// overflowed a `u32` — both indicate a malformed message.
    #[error("invalid field number")]
    InvalidFieldNumber,

    /// The message or sub-message length exceeded the size limit.
    ///
    /// By default, the limit is the 2 GiB protobuf maximum. Use
    /// [`DecodeOptions::with_max_message_size`](crate::DecodeOptions::with_max_message_size)
    /// to set a lower limit for untrusted input. Fallible re-encode paths
    /// ([`OwnedView::from_owned`](crate::view::OwnedView::from_owned)) also
    /// surface an over-limit *encode* through this variant, mirroring
    /// [`EncodeError::MessageTooLarge`].
    #[error("message length exceeds the size limit (2 GiB protobuf maximum, or a configured DecodeOptions limit)")]
    MessageTooLarge,

    /// The key or value of a map entry did not have the wire type expected for
    /// it. Any other field with an unexpected wire type is an unknown field,
    /// unless the code was generated with `reject_wire_type_mismatch`.
    ///
    /// Carries the field number and the raw wire type values (as `u8` to keep
    /// this type independent of the encoding module).
    #[error("wire type mismatch on field {field_number}: expected {expected}, got {actual}")]
    WireTypeMismatch {
        field_number: u32,
        expected: u8,
        actual: u8,
    },

    /// A `string` field contained bytes that are not valid UTF-8.
    #[error("invalid UTF-8 in string field")]
    InvalidUtf8,

    /// The message nesting depth exceeded the recursion limit.
    #[error("recursion limit exceeded")]
    RecursionLimitExceeded,

    /// An EndGroup tag was encountered with a field number that does not match
    /// the opening StartGroup tag, or an EndGroup was seen outside of a group.
    #[error("invalid end-group tag: field number {0}")]
    InvalidEndGroup(u32),

    /// A MessageSet `Item` group was malformed (missing or out-of-range
    /// `type_id`). Only occurs for messages declared with
    /// `option message_set_wire_format = true`.
    #[error("invalid MessageSet item: {0}")]
    InvalidMessageSet(&'static str),

    /// Decoding encountered more unknown fields than the configured limit.
    ///
    /// Unknown fields can be far smaller on the wire than in memory (a
    /// 2-byte varint field occupies ~40 bytes as an
    /// [`UnknownField`](crate::UnknownField)), so the decoder bounds how
    /// many it will materialize rather than trusting the input size. By
    /// default the limit is
    /// [`DEFAULT_UNKNOWN_FIELD_LIMIT`](crate::DEFAULT_UNKNOWN_FIELD_LIMIT)
    /// (1,000,000 fields per decode); use
    /// [`DecodeOptions::with_unknown_field_limit`](crate::DecodeOptions::with_unknown_field_limit)
    /// to raise it for trusted inputs that legitimately carry very many
    /// unknown fields.
    #[error("unknown field limit exceeded")]
    UnknownFieldLimitExceeded,

    /// A decode would materialize more memory in the elements of
    /// length-delimited containers — repeated message, string and bytes fields,
    /// and map entries — and in singular messages stored behind a pointer than
    /// its budget allows.
    ///
    /// These elements cost far more decoded than encoded: an empty message
    /// element is two bytes on the wire and `size_of::<T>()` in the `Vec` it
    /// lands in, so a payload well inside
    /// [`DecodeOptions::with_max_message_size`](crate::DecodeOptions::with_max_message_size)
    /// can still expand by two orders of magnitude. By default the budget is
    /// [`DEFAULT_ELEMENT_MEMORY_LIMIT`](crate::DEFAULT_ELEMENT_MEMORY_LIMIT)
    /// (32 MiB per decode); use
    /// [`DecodeOptions::with_element_memory_limit`](crate::DecodeOptions::with_element_memory_limit)
    /// to raise it for trusted inputs that legitimately decode into more.
    #[error("element memory limit exceeded")]
    ElementMemoryLimitExceeded,

    /// Preallocating the output vector for a packed varint field failed.
    /// This is independent of the configured element memory budget.
    #[error("could not reserve storage for packed varints")]
    PackedVarintAllocationFailed,

    /// A custom `string`/`bytes` representation rejected the decoded payload in
    /// its [`from_wire`](crate::ProtoString::from_wire) constructor — for
    /// example a length or domain check beyond UTF-8 validation. Carries a
    /// static reason for diagnostics (mirroring [`InvalidMessageSet`]).
    ///
    /// Only produced by user-supplied [`ProtoString`](crate::ProtoString) /
    /// [`ProtoBytes`](crate::ProtoBytes) impls; the built-in representations
    /// never return it.
    ///
    /// [`InvalidMessageSet`]: DecodeError::InvalidMessageSet
    #[error("custom representation rejected the field value: {0}")]
    Custom(&'static str),
}

impl DecodeError {
    /// Whether a resource limit or allocation failure prevented decoding.
    /// The input may still be valid, so callers must not discard it as malformed.
    pub(crate) fn is_limit(&self) -> bool {
        matches!(
            self,
            Self::RecursionLimitExceeded
                | Self::UnknownFieldLimitExceeded
                | Self::ElementMemoryLimitExceeded
                | Self::PackedVarintAllocationFailed
        )
    }
}

/// An error that occurred while encoding a protobuf message.
///
/// Returned by the `try_encode*` family
/// ([`Message::try_encode`](crate::Message::try_encode) and friends) and by
/// [`ExtensionSet::try_set_extension`](crate::ExtensionSet::try_set_extension).
/// The panicking entry points ([`Message::encode`](crate::Message::encode),
/// [`ExtensionSet::set_extension`](crate::ExtensionSet::set_extension) and
/// friends) raise the same conditions as panics instead.
///
/// The enum is `#[non_exhaustive]`: further variants may be added without a
/// breaking change to the type name.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum EncodeError {
    /// The message's encoded size exceeds the 2 GiB protobuf limit
    /// ([`MAX_MESSAGE_BYTES`](crate::MAX_MESSAGE_BYTES)).
    ///
    /// Encoding such a message would produce bytes that no conforming
    /// protobuf decoder — including buffa's own, which returns the mirror
    /// error [`DecodeError::MessageTooLarge`] — will accept. Shrink or
    /// split the message instead.
    #[error("message encoded size exceeds the 2 GiB protobuf limit")]
    MessageTooLarge,

    /// The message's encoded size exceeds the caller-supplied budget passed
    /// to a `try_encode_bounded*` entry point. The message is within the
    /// 2 GiB protobuf limit and could be encoded with a larger budget.
    ///
    /// `len` is the exact encoded size (in bytes); `max_bytes` is the budget
    /// that was exceeded.
    #[error("message encoded size {len} exceeds the caller budget of {max_bytes} bytes")]
    ExceedsBudget {
        /// The exact encoded size of the message in bytes.
        len: u32,
        /// The caller-supplied budget that was exceeded.
        max_bytes: u32,
    },

    /// The value of a group-encoded extension cannot be stored as a group,
    /// because a decoder with the default limits could not read it back. The
    /// extension's own group counts towards both limits: its groups nest
    /// deeper than [`RECURSION_LIMIT`](crate::RECURSION_LIMIT), or it has more
    /// than [`DEFAULT_UNKNOWN_FIELD_LIMIT`](crate::DEFAULT_UNKNOWN_FIELD_LIMIT)
    /// field records.
    #[error("group extension value cannot be stored: {0}")]
    InvalidGroup(#[source] DecodeError),
}

#[cfg(test)]
mod tests {
    use super::DecodeError;

    #[test]
    fn allocation_failure_does_not_imply_malformed_wire_data() {
        assert!(DecodeError::PackedVarintAllocationFailed.is_limit());
        assert!(!DecodeError::VarintTooLong.is_limit());
    }
}
