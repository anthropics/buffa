//! Unknown field preservation for round-trip fidelity.

use crate::encode_sink::EncodeSink;
use alloc::vec::Vec;

/// A collection of unknown fields encountered during decoding.
///
/// When a message is decoded with a schema that doesn't include all fields
/// present on the wire, the unknown fields are stored here so they can be
/// re-encoded without data loss.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct UnknownFields {
    fields: Vec<UnknownField>,
}

impl UnknownFields {
    /// Creates an empty set of unknown fields.
    ///
    /// `const` so an empty set can be a `static` (e.g. the default
    /// [`ReflectMessage::unknown_fields`] return value for implementations
    /// that don't preserve unknown fields).
    ///
    /// [`ReflectMessage::unknown_fields`]: https://docs.rs/buffa-descriptor/latest/buffa_descriptor/reflect/trait.ReflectMessage.html#method.unknown_fields
    pub const fn new() -> Self {
        Self { fields: Vec::new() }
    }

    /// Creates an empty set with room for `capacity` fields.
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self {
            fields: Vec::with_capacity(capacity),
        }
    }

    /// Returns `true` if no unknown fields have been recorded.
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    /// Returns the number of unknown fields recorded.
    pub fn len(&self) -> usize {
        self.fields.len()
    }

    /// Appends an unknown field.
    pub fn push(&mut self, field: UnknownField) {
        self.fields.push(field);
    }

    /// Appends an unknown field, making room for it alone if it is the first.
    ///
    /// `Vec` would make room for four, which costs the most memory in input
    /// made of many groups with one field each.
    #[doc(hidden)]
    pub fn push_compact(&mut self, field: UnknownField) {
        if self.fields.is_empty() {
            self.fields.reserve_exact(1);
        }
        self.fields.push(field);
    }

    /// Returns an iterator over the recorded unknown fields.
    pub fn iter(&self) -> core::slice::Iter<'_, UnknownField> {
        self.fields.iter()
    }

    /// Returns a mutable iterator over the recorded unknown fields.
    pub fn iter_mut(&mut self) -> core::slice::IterMut<'_, UnknownField> {
        self.fields.iter_mut()
    }

    /// Removes all recorded unknown fields.
    pub fn clear(&mut self) {
        self.fields.clear();
    }

    /// Retain only the fields for which the predicate returns `true`.
    ///
    /// Used by [`ExtensionSet::set_extension`](crate::ExtensionSet::set_extension)
    /// and [`clear_extension`](crate::ExtensionSet::clear_extension) to remove
    /// prior occurrences at a given field number.
    pub fn retain(&mut self, f: impl FnMut(&UnknownField) -> bool) {
        self.fields.retain(f);
    }

    /// Compute the encoded size of all unknown fields.
    pub fn encoded_len(&self) -> usize {
        self.fields.iter().map(|f| f.encoded_len()).sum()
    }

    /// Re-encode all unknown fields to `buf` in their original wire format.
    pub fn write_to(&self, buf: &mut impl EncodeSink) {
        for field in &self.fields {
            field.write_to(buf);
        }
    }

    /// Decode a concatenation of wire-format fields into [`UnknownFields`].
    ///
    /// Reads tag/data pairs until `data` is exhausted. Each field is decoded
    /// via [`decode_unknown_field`](crate::encoding::decode_unknown_field)
    /// with the full [`RECURSION_LIMIT`](crate::message::RECURSION_LIMIT)
    /// depth budget and a fresh
    /// [`DEFAULT_UNKNOWN_FIELD_LIMIT`](crate::DEFAULT_UNKNOWN_FIELD_LIMIT)
    /// unknown-field allowance.
    ///
    /// Used by [`GroupCodec`](crate::extension::codecs::GroupCodec) to turn a
    /// message's encoded bytes back into the inner-field representation that
    /// [`UnknownFieldData::Group`] wraps.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError`](crate::DecodeError) if `data` contains a
    /// malformed tag, truncated field, or exceeds the recursion limit or
    /// unknown-field limit.
    pub fn decode_from_slice(data: &[u8]) -> Result<Self, crate::DecodeError> {
        let limit = core::cell::Cell::new(crate::DEFAULT_UNKNOWN_FIELD_LIMIT);
        Self::decode_with_context(
            data,
            crate::DecodeContext::new(crate::RECURSION_LIMIT, &limit),
        )
    }

    /// Like [`decode_from_slice`](Self::decode_from_slice), but as the fields
    /// of a group, which takes a level and a slot of `field_limit` itself.
    ///
    /// What this accepts, a default decode of the message around the group
    /// accepts too, if `field_limit` is the default and the message has no
    /// other unknown fields.
    pub(crate) fn decode_in_group(
        data: &[u8],
        field_limit: &core::cell::Cell<usize>,
    ) -> Result<Self, crate::DecodeError> {
        let ctx = crate::DecodeContext::new(crate::RECURSION_LIMIT, field_limit);
        ctx.register_unknown_field()?;
        Self::decode_with_context(data, ctx.descend()?)
    }

    fn decode_with_context(
        mut data: &[u8],
        ctx: crate::DecodeContext<'_>,
    ) -> Result<Self, crate::DecodeError> {
        use crate::encoding::{decode_unknown_field, Tag};
        let mut out = Self::new();
        while !data.is_empty() {
            let tag = Tag::decode(&mut data)?;
            out.push(decode_unknown_field(tag, &mut data, ctx)?);
        }
        Ok(out)
    }
}

impl<'a> IntoIterator for &'a UnknownFields {
    type Item = &'a UnknownField;
    type IntoIter = core::slice::Iter<'a, UnknownField>;

    fn into_iter(self) -> Self::IntoIter {
        self.fields.iter()
    }
}

impl<'a> IntoIterator for &'a mut UnknownFields {
    type Item = &'a mut UnknownField;
    type IntoIter = core::slice::IterMut<'a, UnknownField>;

    fn into_iter(self) -> Self::IntoIter {
        self.fields.iter_mut()
    }
}

impl IntoIterator for UnknownFields {
    type Item = UnknownField;
    type IntoIter = alloc::vec::IntoIter<UnknownField>;

    fn into_iter(self) -> Self::IntoIter {
        self.fields.into_iter()
    }
}

impl Extend<UnknownField> for UnknownFields {
    /// Appends each field, in iteration order. A field whose number is already
    /// present is kept as a further record, as [`push`](UnknownFields::push)
    /// does.
    fn extend<T: IntoIterator<Item = UnknownField>>(&mut self, iter: T) {
        self.fields.extend(iter);
    }
}

impl FromIterator<UnknownField> for UnknownFields {
    /// Collects unknown fields into an [`UnknownFields`], keeping their order
    /// and any repeated field numbers.
    fn from_iter<T: IntoIterator<Item = UnknownField>>(iter: T) -> Self {
        Self {
            fields: iter.into_iter().collect(),
        }
    }
}

/// A single unknown field (field number + wire data).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct UnknownField {
    pub number: u32,
    pub data: UnknownFieldData,
}

impl UnknownField {
    /// Compute the encoded size of this field (tag + data).
    pub fn encoded_len(&self) -> usize {
        let tag_len =
            crate::encoding::varint_len(((self.number as u64) << 3) | self.data.wire_type_value());
        tag_len + self.data.encoded_len(self.number)
    }

    /// Re-encode this field (tag + data) to `buf` in its original wire format.
    pub fn write_to(&self, buf: &mut impl EncodeSink) {
        use crate::encoding::encode_varint;
        let tag_value = ((self.number as u64) << 3) | self.data.wire_type_value();
        encode_varint(tag_value, buf);
        match &self.data {
            UnknownFieldData::Varint(v) => encode_varint(*v, buf),
            UnknownFieldData::Fixed64(v) => buf.put_u64_le(*v),
            UnknownFieldData::Fixed32(v) => buf.put_u32_le(*v),
            UnknownFieldData::LengthDelimited(data) => {
                encode_varint(data.len() as u64, buf);
                buf.put_slice(data);
            }
            UnknownFieldData::Group(fields) => {
                fields.write_to(buf);
                // End-group tag (wire type 4, same field number).
                encode_varint(((self.number as u64) << 3) | 4, buf);
            }
        }
    }
}

/// The wire data for an unknown field.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum UnknownFieldData {
    Varint(u64),
    Fixed64(u64),
    Fixed32(u32),
    LengthDelimited(Vec<u8>),
    Group(UnknownFields),
}

impl UnknownFieldData {
    pub(crate) fn wire_type_value(&self) -> u64 {
        match self {
            Self::Varint(_) => 0,
            Self::Fixed64(_) => 1,
            Self::LengthDelimited(_) => 2,
            Self::Group(_) => 3,
            Self::Fixed32(_) => 5,
        }
    }

    fn encoded_len(&self, field_number: u32) -> usize {
        match self {
            Self::Varint(v) => crate::encoding::varint_len(*v),
            Self::Fixed64(_) => 8,
            Self::Fixed32(_) => 4,
            Self::LengthDelimited(data) => {
                crate::encoding::varint_len(data.len() as u64) + data.len()
            }
            Self::Group(fields) => {
                // Group content + end-group tag (wire type 4, same field number).
                let end_tag_len = crate::encoding::varint_len((field_number as u64) << 3 | 4);
                fields.encoded_len() + end_tag_len
            }
        }
    }
}

#[cfg(feature = "arbitrary")]
impl<'a> arbitrary::Arbitrary<'a> for UnknownFields {
    fn arbitrary(_u: &mut arbitrary::Unstructured<'a>) -> arbitrary::Result<Self> {
        Ok(UnknownFields::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::MAX_FIELD_NUMBER;

    #[test]
    fn decoded_group_with_one_field_has_no_spare_capacity() {
        // Field 1 is a group that holds field 2, a varint.
        let fields = UnknownFields::decode_from_slice(&[0x0b, 0x10, 0x01, 0x0c]).unwrap();
        let UnknownFieldData::Group(group) = &fields.fields[0].data else {
            panic!("expected a group");
        };
        assert_eq!(group.fields.len(), 1);
        assert_eq!(group.fields.capacity(), 1);
    }

    /// A message that preserves unknown fields holds an `UnknownFields`, so it
    /// can be a `HashSet` or `HashMap` key only if this type is `Eq + Hash`.
    #[test]
    fn unknown_fields_are_usable_in_a_hashed_key() {
        let mut fields = UnknownFields::default();
        fields.push(UnknownField {
            number: 1,
            data: UnknownFieldData::Group(UnknownFields::default()),
        });
        let mut set = std::collections::HashSet::new();
        assert!(set.insert(fields.clone()));
        assert!(!set.insert(fields));
        assert!(set.insert(UnknownFields::default()));
    }

    fn varint_field(number: u32, value: u64) -> UnknownField {
        UnknownField {
            number,
            data: UnknownFieldData::Varint(value),
        }
    }

    fn fixed32_field(number: u32, value: u32) -> UnknownField {
        UnknownField {
            number,
            data: UnknownFieldData::Fixed32(value),
        }
    }

    fn fixed64_field(number: u32, value: u64) -> UnknownField {
        UnknownField {
            number,
            data: UnknownFieldData::Fixed64(value),
        }
    }

    fn ld_field(number: u32, data: Vec<u8>) -> UnknownField {
        UnknownField {
            number,
            data: UnknownFieldData::LengthDelimited(data),
        }
    }

    fn group_field(number: u32, fields: UnknownFields) -> UnknownField {
        UnknownField {
            number,
            data: UnknownFieldData::Group(fields),
        }
    }

    #[test]
    fn test_empty_encoded_len() {
        assert_eq!(UnknownFields::new().encoded_len(), 0);
    }

    #[test]
    fn test_varint_encoded_len() {
        // field 1, value 0: tag=(1<<3)|0=8 (1 byte) + varint(0) (1 byte) = 2
        assert_eq!(varint_field(1, 0).encoded_len(), 2);
        // field 1, value 128: tag (1 byte) + varint(128) (2 bytes) = 3
        assert_eq!(varint_field(1, 128).encoded_len(), 3);
    }

    #[test]
    fn test_fixed32_encoded_len() {
        // field 1: tag=(1<<3)|5=13 (1 byte) + 4 bytes = 5
        assert_eq!(fixed32_field(1, 0xDEAD_BEEF).encoded_len(), 5);
    }

    #[test]
    fn test_fixed64_encoded_len() {
        // field 1: tag=(1<<3)|1=9 (1 byte) + 8 bytes = 9
        assert_eq!(fixed64_field(1, 0xDEAD_BEEF_CAFE_BABE).encoded_len(), 9);
    }

    #[test]
    fn test_length_delimited_encoded_len() {
        // field 1, 3-byte data: tag (1) + len_varint(3)=1 + 3 = 5
        assert_eq!(ld_field(1, vec![0xAA, 0xBB, 0xCC]).encoded_len(), 5);
        // field 1, empty: tag (1) + len_varint(0)=1 + 0 = 2
        assert_eq!(ld_field(1, vec![]).encoded_len(), 2);
        // field 1, 128-byte data: tag (1) + len_varint(128)=2 + 128 = 131
        assert_eq!(ld_field(1, vec![0u8; 128]).encoded_len(), 131);
    }

    #[test]
    fn test_group_encoded_len() {
        // field 1, empty group: start_tag (1) + end_tag (1) = 2
        assert_eq!(group_field(1, UnknownFields::new()).encoded_len(), 2);
        // field 1, group containing one varint(0) field (2 bytes):
        //   start_tag (1) + inner (2) + end_tag (1) = 4
        let mut inner = UnknownFields::new();
        inner.push(varint_field(1, 0));
        assert_eq!(group_field(1, inner).encoded_len(), 4);
    }

    #[test]
    fn test_large_field_number_two_byte_tag() {
        // field 16: tag=(16<<3)|0=128, varint_len(128)=2; varint(0)=1 → total 3
        assert_eq!(varint_field(16, 0).encoded_len(), 3);
    }

    #[test]
    fn test_multiple_fields_sum() {
        let mut fields = UnknownFields::new();
        fields.push(varint_field(1, 0)); // tag(1) + varint(0)(1) = 2
        fields.push(fixed32_field(2, 0)); // tag=(2<<3)|5=21(1) + 4 = 5
        assert_eq!(fields.encoded_len(), 7);
    }

    #[test]
    fn test_into_iter_by_ref() {
        let mut fields = UnknownFields::new();
        fields.push(varint_field(1, 0));
        fields.push(varint_field(2, 0));
        let numbers: Vec<u32> = (&fields).into_iter().map(|f| f.number).collect();
        assert_eq!(numbers, vec![1, 2]);
        // `for f in &fields` syntax works:
        let mut count = 0;
        for _ in &fields {
            count += 1;
        }
        assert_eq!(count, 2);
    }

    #[test]
    fn test_iter_mut_preserves_order_and_duplicates() {
        let mut fields: UnknownFields = [
            varint_field(1, 10),
            ld_field(2, vec![1, 2]),
            varint_field(1, 20),
        ]
        .into_iter()
        .collect();

        for field in fields.iter_mut() {
            field.number += 10;
        }
        assert_eq!(
            fields.into_iter().collect::<Vec<_>>(),
            vec![
                varint_field(11, 10),
                ld_field(12, vec![1, 2]),
                varint_field(11, 20),
            ]
        );
    }

    #[test]
    fn test_into_iter_by_mut_ref() {
        let mut fields: UnknownFields = [varint_field(1, 3), varint_field(2, 4)]
            .into_iter()
            .collect();
        for field in &mut fields {
            if let UnknownFieldData::Varint(value) = &mut field.data {
                *value += 1;
            }
        }
        assert_eq!(
            fields.into_iter().collect::<Vec<_>>(),
            vec![varint_field(1, 4), varint_field(2, 5)]
        );
    }

    #[test]
    fn test_from_iterator_preserves_order_and_duplicates() {
        let expected = vec![
            varint_field(1, 0),
            fixed64_field(2, u64::MAX),
            fixed32_field(3, u32::MAX),
            ld_field(4, vec![1, 2]),
            group_field(5, UnknownFields::new()),
            varint_field(1, 42),
        ];

        let fields: UnknownFields = expected.clone().into_iter().collect();
        assert_eq!(fields.into_iter().collect::<Vec<_>>(), expected);

        let empty: UnknownFields = core::iter::empty().collect();
        assert!(empty.is_empty());
    }

    #[test]
    fn test_extend_appends_fields() {
        let mut fields = UnknownFields::new();
        fields.push(varint_field(7, 1));
        fields.extend([fixed32_field(2, 3), ld_field(2, vec![]), varint_field(7, 4)]);

        assert_eq!(
            fields.into_iter().collect::<Vec<_>>(),
            vec![
                varint_field(7, 1),
                fixed32_field(2, 3),
                ld_field(2, vec![]),
                varint_field(7, 4),
            ]
        );
    }

    // ── encoded_len vs write_to consistency ──────────────────────────────
    //
    // Size/write divergence corrupts downstream encoding (compute_size
    // feeds the length prefix of length-delimited messages). These tests
    // build fields spanning the full variant matrix + boundary field
    // numbers, and assert write_to produces exactly encoded_len bytes.

    fn assert_len_matches_write(f: UnknownField) {
        let mut fields = UnknownFields::new();
        let claimed = f.encoded_len();
        fields.push(f);
        let mut buf = alloc::vec::Vec::new();
        fields.write_to(&mut buf);
        assert_eq!(
            buf.len(),
            claimed,
            "encoded_len={claimed} but wrote {} bytes for {fields:?}",
            buf.len()
        );
    }

    #[test]
    fn test_encoded_len_matches_write_varint() {
        for &num in &[1, 15, 16, 2047, 2048, MAX_FIELD_NUMBER] {
            for &val in &[0, 1, 127, 128, u32::MAX as u64, u64::MAX] {
                assert_len_matches_write(varint_field(num, val));
            }
        }
    }

    #[test]
    fn test_encoded_len_matches_write_fixed() {
        for &num in &[1, 16, MAX_FIELD_NUMBER] {
            assert_len_matches_write(fixed32_field(num, 0));
            assert_len_matches_write(fixed32_field(num, u32::MAX));
            assert_len_matches_write(fixed64_field(num, 0));
            assert_len_matches_write(fixed64_field(num, u64::MAX));
        }
    }

    #[test]
    fn test_encoded_len_matches_write_length_delimited() {
        for &num in &[1, 16, MAX_FIELD_NUMBER] {
            assert_len_matches_write(ld_field(num, alloc::vec![]));
            assert_len_matches_write(ld_field(num, alloc::vec![0xAB]));
            assert_len_matches_write(ld_field(num, alloc::vec![0; 127]));
            assert_len_matches_write(ld_field(num, alloc::vec![0; 128]));
        }
    }

    #[test]
    fn test_encoded_len_matches_write_group() {
        for &num in &[1, 16, MAX_FIELD_NUMBER] {
            // Empty group.
            assert_len_matches_write(group_field(num, UnknownFields::new()));
            // Group with mixed children.
            let mut inner = UnknownFields::new();
            inner.push(varint_field(2, 42));
            inner.push(ld_field(3, alloc::vec![1, 2, 3]));
            assert_len_matches_write(group_field(num, inner.clone()));
            // Nested group.
            let mut inner2 = UnknownFields::new();
            inner2.push(group_field(4, inner));
            assert_len_matches_write(group_field(num, inner2));
        }
    }

    #[test]
    fn test_encoded_len_matches_write_multi_field() {
        // All variants in one UnknownFields.
        let mut fields = UnknownFields::new();
        fields.push(varint_field(1, 42));
        fields.push(fixed32_field(2, 0xDEADBEEF));
        fields.push(fixed64_field(3, u64::MAX));
        fields.push(ld_field(4, alloc::vec![1, 2, 3, 4, 5]));
        let mut nested = UnknownFields::new();
        nested.push(varint_field(10, 7));
        fields.push(group_field(5, nested));
        let claimed = fields.encoded_len();
        let mut buf = alloc::vec::Vec::new();
        fields.write_to(&mut buf);
        assert_eq!(buf.len(), claimed);
    }

    // ── decode_from_slice ────────────────────────────────────────────────

    #[test]
    fn test_decode_from_slice_empty() {
        let out = UnknownFields::decode_from_slice(&[]).unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn test_decode_from_slice_roundtrip() {
        // Build a multi-variant field set, write, decode back, compare.
        let mut orig = UnknownFields::new();
        orig.push(varint_field(1, 42));
        orig.push(fixed32_field(2, 0xDEAD_BEEF));
        orig.push(fixed64_field(3, u64::MAX));
        orig.push(ld_field(4, vec![1, 2, 3]));
        let mut nested = UnknownFields::new();
        nested.push(varint_field(10, 7));
        orig.push(group_field(5, nested));

        let mut buf = Vec::new();
        orig.write_to(&mut buf);
        let decoded = UnknownFields::decode_from_slice(&buf).unwrap();
        assert_eq!(decoded, orig);
    }

    #[test]
    fn test_decode_from_slice_truncated() {
        // Tag 0x08 (field 1, varint) with no value — truncated.
        assert!(UnknownFields::decode_from_slice(&[0x08]).is_err());
    }
}
