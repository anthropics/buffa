//! Runtime descriptor pool.
//!
//! [`DescriptorPool`] takes one or more `FileDescriptorProto`s and produces a
//! flat, linked, feature-resolved set of [`MessageDescriptor`]s and
//! [`EnumDescriptor`]s. Cross-references (a field of message type, an enum
//! value type) are resolved to pool-local [`MessageIndex`] / [`EnumIndex`]
//! handles. Edition features (presence, packed, delimited, enum openness) are
//! resolved at build time, so every [`FieldDescriptor`] carries final values
//! and consumers never need to walk a `FeatureSet` chain.
//!
//! Construction is two-pass:
//!
//! 1. **Register**: walk every file, recording the fully-qualified name of
//!    every message and enum (including nested ones) and assigning each a
//!    pool index. This makes forward references and cross-file references
//!    resolvable in the second pass.
//! 2. **Link**: walk every file again, building the linked [`MessageDescriptor`]
//!    for each message: resolving `type_name` strings to indices, classifying
//!    fields as singular / list / map, resolving features down the
//!    file → message → field chain, and validating `u16` field-count limits.
//!
//! The pool retains the original `FileDescriptorProto`s after linking — gRPC
//! server reflection needs the raw bytes, and they're cheap to keep relative
//! to the linked structures.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::OnceCell;

use crate::desc::{
    DefaultValue, EnumDescriptor, EnumIndex, EnumValueDescriptor, ExtensionDescriptor,
    ExtensionIndex, FieldDescriptor, FieldKind, MessageDescriptor, MessageIndex, MethodDescriptor,
    OneofDescriptor, ScalarType, ServiceDescriptor, ServiceIndex, SingularKind,
};
use crate::features::{self, ResolvedFeatures};
use crate::generated::descriptor::field_descriptor_proto::{Label, Type as ProtoType};
use crate::generated::descriptor::{
    feature_set, DescriptorProto, Edition, EnumDescriptorProto, FieldDescriptorProto,
    FileDescriptorProto, FileDescriptorSet, ServiceDescriptorProto,
};
use buffa::editions::{
    EnumType, FieldPresence, JsonFormat, MessageEncoding, RepeatedFieldEncoding,
};
use buffa::MessageField;

/// Name-keyed lookup table of the pool. Lookups by full name are the hot
/// path of reflection and JSON/text decoding, and nothing iterates these
/// tables in key order, so a hash table serves them better than a
/// `BTreeMap`'s string comparisons down the tree.
type NameMap<V> = hashbrown::HashMap<String, V>;

/// Clone a descriptor's raw `*Options` into a boxed `Option`, the form the
/// linked descriptors store. `None` for the common no-options case; one
/// allocation only when options are present. Generic over the source field's
/// pointer (`Inline` for non-recursive fields under the default, `Box` for the
/// recursive `FieldOptions.features` chain).
fn clone_options<T: Clone + Default, P: buffa::ProtoBox<T>>(
    opts: &MessageField<T, P>,
) -> Option<Box<T>> {
    opts.as_option().cloned().map(Box::new)
}

/// The name protoc gives the entry message of map field `field_name`
/// (`MapEntryName` in `compiler/parser.cc`) and requires of it
/// (`ToCamelCase(name, false)` followed by `Entry` in `descriptor.cc`):
/// every `_` is dropped, the first character and each one after a `_` are
/// ASCII upper-cased, the rest are kept as they are, and `Entry` is
/// appended. `foo_bar` gets `FooBarEntry`, and `FOO_BAR` gets `FOOBAREntry`.
fn map_entry_name(field_name: &str) -> String {
    let mut name = String::with_capacity(field_name.len() + "Entry".len());
    let mut upper_next = true;
    for c in field_name.chars() {
        if c == '_' {
            upper_next = true;
        } else if upper_next {
            name.push(c.to_ascii_uppercase());
            upper_next = false;
        } else {
            name.push(c);
        }
    }
    name.push_str("Entry");
    name
}

/// Maximum length of a fully-qualified symbol name, in bytes.
///
/// Field and oneof names are exempt. Two things depend on this limit,
/// neither obvious.
///
/// A name is built by concatenating its parent's, and every descendant
/// stores its own full copy — four of them, across the symbol table, the
/// name index, the descriptor, and the file index. A deep prefix is paid
/// once on the wire and once per descendant, so `K` leaf messages under a
/// `P`-byte prefix cost `4KP` bytes of pool from roughly `P + 7K` bytes of
/// input. The ratio grows with `P`, which the decode-time element budget
/// does not bound: a message's `name` is a singular field and is never
/// charged against it.
///
/// It also bounds nesting. Pool construction walks nested messages
/// recursively in four places with no depth counter of their own, and each
/// level adds at least one byte to the name, so a name limit is a depth
/// limit — reached in pass 1, before the other three walks run.
pub const MAX_SYMBOL_LEN: usize = 512;

/// Reserved number ranges, sorted and coalesced, so a number or a range is
/// checked with one binary search rather than a scan. Stored half-open;
/// `DescriptorProto.ReservedRange` is half-open already and
/// `EnumReservedRange`'s inclusive end is converted on the way in.
/// Descriptor sets are untrusted input, and a message or enum may declare
/// tens of thousands of fields or values and as many reserved ranges within
/// the element budget, so the per-field check must not be linear in the
/// range count.
struct ReservedRanges(Vec<(i64, i64)>);

/// Two reserved ranges of one declaration that overlap, as positions in its
/// `reserved_range` list.
struct OverlappingPair {
    later: usize,
    earlier: usize,
}

impl ReservedRanges {
    /// Index a message's reserved ranges, validating each as protoc does: an
    /// unset bound reads as 0, and the half-open range must satisfy
    /// `0 < start < end`. Ranges must not overlap; adjacent ranges are valid.
    fn for_message(
        message_fqn: &str,
        ranges: &[crate::generated::descriptor::descriptor_proto::ReservedRange],
    ) -> Result<Self, PoolError> {
        let mut checked: Vec<(u32, u32)> = Vec::with_capacity(ranges.len());
        for r in ranges {
            let bounds = match (
                u32::try_from(r.start.unwrap_or(0)),
                u32::try_from(r.end.unwrap_or(0)),
            ) {
                (Ok(start), Ok(end)) if start > 0 && start < end => Some((start, end)),
                _ => None,
            };
            let Some(bounds) = bounds else {
                return Err(PoolError::InvalidMessageReservedRange {
                    message: message_fqn.to_string(),
                    start: r.start,
                    end: r.end,
                });
            };
            checked.push(bounds);
        }
        let half_open = checked
            .iter()
            .map(|&(start, end)| (i64::from(start), i64::from(end)));
        Self::from_disjoint(half_open).map_err(|OverlappingPair { later, earlier }| {
            let ((start, end), (other_start, other_end)) = (checked[later], checked[earlier]);
            PoolError::OverlappingMessageReservedRange {
                message: message_fqn.to_string(),
                start,
                end,
                other_start,
                other_end,
            }
        })
    }

    /// Index an enum's reserved ranges, validating each as protoc does: an
    /// unset bound reads as 0, the range is inclusive, may be negative, and
    /// must satisfy `start <= end`. Ranges must not overlap.
    fn for_enum(
        enum_fqn: &str,
        ranges: &[crate::generated::descriptor::enum_descriptor_proto::EnumReservedRange],
    ) -> Result<Self, PoolError> {
        let mut checked = Vec::with_capacity(ranges.len());
        for r in ranges {
            let (start, end) = (r.start.unwrap_or(0), r.end.unwrap_or(0));
            if start > end {
                return Err(PoolError::InvalidEnumReservedRange {
                    enum_name: enum_fqn.to_string(),
                    start: r.start,
                    end: r.end,
                });
            }
            checked.push((i64::from(start), i64::from(end) + 1));
        }
        Self::from_disjoint(checked.into_iter()).map_err(|OverlappingPair { later, earlier }| {
            PoolError::OverlappingEnumReservedRange {
                enum_name: enum_fqn.to_string(),
                start: ranges[later].start.unwrap_or(0),
                end: ranges[later].end.unwrap_or(0),
                other_start: ranges[earlier].start.unwrap_or(0),
                other_end: ranges[earlier].end.unwrap_or(0),
            }
        })
    }

    /// Index validated half-open ranges, given in declaration order, that
    /// must not overlap. The check runs before coalescing hides an overlap:
    /// once sorted by start, any overlap is visible between neighboring
    /// ranges. The declaration index rides along so the error can tell the
    /// later-declared range of the pair from the earlier one.
    fn from_disjoint(ranges: impl Iterator<Item = (i64, i64)>) -> Result<Self, OverlappingPair> {
        let mut by_start: Vec<(i64, i64, usize)> = ranges
            .enumerate()
            .map(|(i, (start, end))| (start, end, i))
            .collect();
        by_start.sort_unstable();
        for pair in by_start.windows(2) {
            let ((_, prev_end, i), (start, _, j)) = (pair[0], pair[1]);
            if start < prev_end {
                return Err(OverlappingPair {
                    later: i.max(j),
                    earlier: i.min(j),
                });
            }
        }
        let sorted = by_start
            .into_iter()
            .map(|(start, end, _)| (start, end))
            .collect();
        Ok(Self::from_sorted(sorted))
    }

    /// Sort and coalesce validated half-open ranges. Callers validate first;
    /// the `start < end` filter only protects the coalescing invariant.
    fn from_half_open(ranges: impl Iterator<Item = (i64, i64)>) -> Self {
        let mut sorted: Vec<(i64, i64)> = ranges.filter(|&(start, end)| start < end).collect();
        sorted.sort_unstable();
        Self::from_sorted(sorted)
    }

    /// Coalesce half-open ranges that are already sorted by start. Ranges
    /// that touch merge into one. Every caller rejects overlapping ranges
    /// first, so the merge of overlapping ranges is defensive: it keeps the
    /// result sorted and disjoint, which the binary searches in `contains`
    /// and `overlaps` rely on.
    fn from_sorted(sorted: Vec<(i64, i64)>) -> Self {
        let mut merged: Vec<(i64, i64)> = Vec::with_capacity(sorted.len());
        for (start, end) in sorted {
            match merged.last_mut() {
                Some(last) if start <= last.1 => last.1 = last.1.max(end),
                _ => merged.push((start, end)),
            }
        }
        Self(merged)
    }

    fn contains(&self, number: impl Into<i64>) -> bool {
        let number = number.into();
        let idx = self.0.partition_point(|&(start, _)| start <= number);
        idx > 0 && number < self.0[idx - 1].1
    }

    /// Whether the half-open `start..end` overlaps any reserved range.
    fn overlaps(&self, start: u32, end: u32) -> bool {
        let (start, end) = (i64::from(start), i64::from(end));
        let idx = self
            .0
            .partition_point(|&(_, reserved_end)| reserved_end <= start);
        self.0
            .get(idx)
            .is_some_and(|&(reserved_start, _)| reserved_start < end)
    }
}

/// Why a field's JSON name is invalid.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InvalidJsonNameReason {
    /// The JSON name contains a NUL character.
    ContainsNul,
    /// A non-extension field's JSON name looks like an extension key (`[name]`).
    ExtensionKey,
}

/// Errors that can occur while building a [`DescriptorPool`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum PoolError {
    /// The `FileDescriptorSet` bytes did not decode. Carries the underlying
    /// wire-format error.
    Decode(buffa::DecodeError),
    /// A file declares a syntax other than `proto2`, `proto3`, or `editions`.
    /// An absent or empty syntax defaults to proto2.
    UnrecognizedSyntax { file: String, syntax: String },
    /// A file declares editions syntax without a defined edition.
    MissingEdition { file: String },
    /// An editions file (edition 2023 or later) sets
    /// `features.field_presence = LEGACY_REQUIRED` in its own options.
    /// Required presence is set field by field, so a file cannot make it the
    /// default.
    ///
    /// As in protoc, this rule and the other rules that say "edition 2023 or
    /// later" skip a file with syntax `editions` and an earlier edition.
    LegacyRequiredFileDefault { file: String },
    /// An editions file declares an edition outside the supported 998..=1002 range.
    /// Includes future edition numbers stored as unknown enum values.
    UnsupportedEdition { file: String, edition: i32 },
    /// A file's `public_dependency` names an index outside its `dependency`
    /// list. The indices are positions in that list, so an out-of-range one
    /// names no import at all.
    InvalidPublicDependencyIndex {
        file: String,
        index: i32,
        dependency_count: usize,
    },
    /// A file's `weak_dependency` names an index outside its `dependency`
    /// list.
    InvalidWeakDependencyIndex {
        file: String,
        index: i32,
        dependency_count: usize,
    },
    /// Two files in one `FileDescriptorSet` have the same `name`. protoc
    /// rejects a file listed twice; the pool's filename index would
    /// otherwise keep only the last.
    DuplicateFileName { file: String },
    /// A file lists a `dependency` that is not in the pool or the set being
    /// added. Only reported under
    /// [`LinkOptions::with_required_dependencies`]; by default a missing
    /// import is tolerated and only the types actually referenced must
    /// resolve.
    DependencyNotFound { file: String, dependency: String },
    /// A `type_name`, `extendee`, or method input/output type resolved to a
    /// definition in a file the referring file does not import, either
    /// directly or through a chain of `import public`. protoc rejects the
    /// same reference ("seems to be defined in ..., which is not imported
    /// by ..."). `field` is the fully-qualified referring field, extension
    /// or method. Reported only while
    /// [`LinkOptions::with_import_visibility`] is on (the default).
    TypeNotImported {
        file: String,
        field: String,
        type_name: String,
        defined_in: String,
    },
    /// A field had no `type_name` for a `TYPE_MESSAGE`/`TYPE_GROUP`/`TYPE_ENUM`.
    ///
    /// An extension with no `extendee` reports
    /// [`MissingExtendee`](Self::MissingExtendee), and a method with no
    /// `input_type` or `output_type` reports
    /// [`MissingMethodInputType`](Self::MissingMethodInputType) or
    /// [`MissingMethodOutputType`](Self::MissingMethodOutputType).
    MissingTypeName { field: String },
    /// An extension had no `extendee`.
    MissingExtendee { extension: String },
    /// An RPC method had no `input_type`.
    MissingMethodInputType { method: String },
    /// An RPC method had no `output_type`.
    MissingMethodOutputType { method: String },
    /// A field whose `type` is set to a scalar type also has a non-empty
    /// `type_name`. Only a message, group or enum field, or a field with
    /// `type` unset, may have one.
    UnexpectedTypeName { field: String, type_name: String },
    /// A field's `type_name` did not resolve to any registered message or
    /// enum. Carries the dangling name and the field's fully-qualified name.
    /// A field with `type` unset takes its kind from the type the name
    /// resolves to, so it reports this error as well.
    ///
    /// A `type_name` with a leading dot is fully qualified. One without is
    /// resolved as protoc resolves it, against each scope enclosing the
    /// field, innermost first, and then as written.
    UnresolvedTypeName { type_name: String, field: String },
    /// A field's `type_name` resolved to the wrong kind (e.g. a `TYPE_ENUM`
    /// field referencing a message). Carries the name and the field.
    WrongTypeKind { type_name: String, field: String },
    /// Two declarations share the same fully-qualified symbol name.
    DuplicateName(String),
    /// The fully-qualified name of a message, enum, enum value, service,
    /// method or extension exceeds [`MAX_SYMBOL_LEN`]. Field and oneof names
    /// are not checked.
    NameTooLong { len: usize, limit: usize },
    /// A message has more than 65 535 fields, exceeding the `u16` index
    /// limit of the internal field-number lookup table behind
    /// [`MessageDescriptor::field`].
    TooManyFields { message: String, count: usize },
    /// Two fields in one message declare the same field number.
    DuplicateFieldNumber { message: String, number: u32 },
    /// Two fields in one message claim the same proto or JSON name.
    DuplicateFieldName { message: String, name: String },
    /// A field's JSON name is invalid. `reason` distinguishes NUL characters
    /// from non-extension names shaped like extension keys.
    ///
    /// The bracket rule is off for a message that sets the
    /// `deprecated_legacy_json_field_conflicts` option, as it is in protoc.
    InvalidJsonName {
        field: String,
        name: String,
        reason: InvalidJsonNameReason,
    },
    /// A field refers to a oneof declaration that does not exist in its
    /// containing message.
    InvalidOneofIndex {
        message: String,
        field: String,
        index: i32,
    },
    /// A map's enum value type starts with a nonzero value. Only a closed
    /// enum reaches this rule: an open enum with a nonzero first value fails
    /// earlier with
    /// [`OpenEnumFirstValueNotZero`](Self::OpenEnumFirstValueNotZero),
    /// whether or not a map names it.
    MapEnumFirstValueNotZero {
        field: String,
        enum_name: String,
        number: i32,
    },
    /// A oneof member has required or repeated cardinality instead of optional.
    InvalidOneofCardinality { field: String },
    /// A repeated field declares an explicit default value.
    RepeatedFieldWithDefault { field: String },
    /// A singular message or group field declares an explicit default value. A
    /// repeated one reports
    /// [`RepeatedFieldWithDefault`](Self::RepeatedFieldWithDefault).
    MessageFieldWithDefault { field: String },
    /// A singular scalar or enum field declares an explicit default value in a
    /// proto3 file. A repeated field reports
    /// [`RepeatedFieldWithDefault`](Self::RepeatedFieldWithDefault), and a
    /// message or group field reports
    /// [`MessageFieldWithDefault`](Self::MessageFieldWithDefault), in every
    /// syntax.
    Proto3FieldWithDefault { field: String },
    /// A singular field with implicit presence declares an explicit default
    /// value. Every declared default is rejected, the type's zero value
    /// included. A field has implicit presence in an editions file when
    /// `features.field_presence` resolves to `IMPLICIT`. Such a field is not
    /// encoded when it holds its zero value, so it cannot have another
    /// default.
    ///
    /// An extension always has presence. A proto3 field reports
    /// [`Proto3FieldWithDefault`](Self::Proto3FieldWithDefault) instead.
    ImplicitPresenceFieldWithDefault { field: String },
    /// A singular scalar or enum field declares a default value that does
    /// not parse for the field's type: an integer outside the type's range,
    /// a malformed float literal, a `bool` other than `true` or `false`, a
    /// bytes value with a bad C escape, or an enum value name the enum does
    /// not declare. `reason` says which rule the value broke. protoc
    /// rejects the same descriptors ("Couldn't parse default value"), as
    /// does protobuf-go ("has invalid default").
    InvalidDefaultValue {
        field: String,
        value: String,
        reason: String,
    },
    /// A singular enum field of an editions file has implicit presence but
    /// uses a closed enum. Closed enum fields require presence to
    /// distinguish an unset field from its default value.
    ///
    /// A map with a closed enum value type is rejected through the `value`
    /// field of its entry message, which is the field this error names,
    /// when the entry inherits `features.field_presence = IMPLICIT`.
    ///
    /// A proto3 file reports every field that names a closed enum as
    /// [`Proto3ClosedEnumField`](Self::Proto3ClosedEnumField).
    ImplicitPresenceClosedEnum { field: String },
    /// A field marked `proto3_optional` is not declared in a proto3 file.
    Proto3OptionalOutsideProto3 { field: String },
    /// A field marked `proto3_optional` does not have optional cardinality.
    InvalidProto3OptionalCardinality { field: String },
    /// A field marked `proto3_optional` is not a member of a oneof.
    Proto3OptionalWithoutOneof { field: String },
    /// A field marked `proto3_optional` shares its oneof with another field.
    Proto3OptionalOneofHasMultipleMembers {
        field: String,
        oneof: String,
        member_count: usize,
    },
    /// A real oneof appears after a synthetic oneof in the declaration list.
    RealOneofAfterSyntheticOneof { message: String, oneof: String },
    /// Two oneof declarations in one message have the same name.
    DuplicateOneofName { message: String, name: String },
    /// A oneof declaration has no member fields.
    EmptyOneof { oneof: String },
    /// Members of a oneof are not consecutive in declaration order.
    /// Field numbers need not be consecutive or sorted.
    NonconsecutiveOneofFields { oneof: String },
    /// A field number is outside the valid range
    /// `[1, MAX_FIELD_NUMBER]` (`(1 << 29) - 1`).
    InvalidFieldNumber { field: String, number: i32 },
    /// A field in a proto3 or editions file has a `required` label. An
    /// editions file states required presence with
    /// `features.field_presence = LEGACY_REQUIRED`, and proto3 has no required
    /// fields.
    RequiredLabelOutsideProto2 { field: String },
    /// An extension is required: it has a `required` label in a proto2 file,
    /// or its `field_presence` feature resolves to `LEGACY_REQUIRED`. In a
    /// proto3 or editions file, a `required` label reports
    /// [`RequiredLabelOutsideProto2`](Self::RequiredLabelOutsideProto2)
    /// instead.
    RequiredExtension { field: String },
    /// An extension of a MessageSet is not an optional message field. A
    /// message field with delimited encoding is rejected too, whether it is
    /// declared as a group or resolves `features.message_encoding` to
    /// `DELIMITED` in an editions file.
    InvalidMessageSetExtension { field: String },
    /// A field number, or a finite extension range, overlaps the field-number
    /// interval reserved for the protobuf implementation. The bounds are
    /// [`buffa::encoding::FIRST_RESERVED_FIELD_NUMBER`] through
    /// [`buffa::encoding::LAST_RESERVED_FIELD_NUMBER`].
    ReservedFieldNumber { field: String, number: i32 },
    /// A field sets `packed = true` but is not a repeated numeric, bool, or
    /// enum field. Strings, bytes, messages, and groups cannot be packed.
    InvalidPackedOption { field: String },
    /// A field in an editions file (edition 2023 or later) sets the `packed`
    /// option, to either value. Editions spell `packed = true` as
    /// `features.repeated_field_encoding = PACKED`, the edition default, and
    /// `packed = false` as `EXPANDED`. This rule is checked before
    /// [`InvalidPackedOption`](Self::InvalidPackedOption).
    PackedOptionInEditions { field: String },
    /// A field sets `features.repeated_field_encoding` where it cannot apply:
    /// the field is not repeated, or the value is `PACKED` and the field is
    /// not a repeated numeric, bool, or enum field. The fields of a map entry
    /// are exempt, because protoc copies the map field's features onto them.
    InvalidRepeatedFieldEncoding { field: String },
    /// A field in an editions file (edition 2023 or later) sets
    /// `features.field_presence` where it cannot apply: on a oneof member, a
    /// repeated or map field, or an extension, or to `IMPLICIT` on a message
    /// field. An extension set to `LEGACY_REQUIRED` reports
    /// [`RequiredExtension`](Self::RequiredExtension) instead.
    ///
    /// Only a feature that the field sets itself counts: one inherited from
    /// the file applies to the fields it fits. The fields of a map entry are
    /// exempt, because protoc copies the map field's features onto them.
    InvalidFieldPresence { field: String },
    /// A field in an editions file (edition 2023 or later) sets
    /// `features.utf8_validation` but is neither a string field nor a map
    /// with a string key or value. As for
    /// [`InvalidFieldPresence`](Self::InvalidFieldPresence), only the field's
    /// own setting counts, and the fields of a map entry are exempt.
    InvalidUtf8Validation { field: String },
    /// A field in an editions file (edition 2023 or later) sets
    /// `features.message_encoding` but is a map field or not a message field.
    /// As for [`InvalidFieldPresence`](Self::InvalidFieldPresence), only the
    /// field's own setting counts, and the fields of a map entry are exempt.
    InvalidMessageEncoding { field: String },
    /// A map field's entry message is malformed. The entry must have exactly
    /// two fields, in this order: `key` with number 1, then `value` with
    /// number 2. Each must be optional, and the key type must be an integer
    /// type, `bool`, or `string` (see [`ScalarType::is_valid_map_key`]).
    /// The entry must not contain extensions, extension ranges, nested
    /// messages, or enums. Like protoc, the pool does not check whether the
    /// `key` or `value` field is a oneof member or declares a default, so a
    /// proto2 entry with either is accepted, although protobuf-go rejects
    /// both.
    ///
    /// `message` is the full name of the map field that uses the entry, and
    /// the entry message is the field's type. A field whose type is a map
    /// entry it does not own reports
    /// [`InvalidMapEntryUse`](Self::InvalidMapEntryUse) instead, and an
    /// extension whose type is a map entry reports
    /// [`ExtensionWithMapEntryType`](Self::ExtensionWithMapEntryType).
    MalformedMapEntry { message: String },
    /// A field has a map entry message (`map_entry = true`) as its type, but
    /// is not the map field the entry belongs to. As in protoc, a map entry
    /// can be the type of one field only: a repeated message field of the
    /// message that declares the entry, whose name gives the entry's name.
    /// The entry of field `foo_bar` is `FooBarEntry`: each `_` is dropped,
    /// the first character and each one after a `_` are upper-cased, the
    /// case of the rest is kept, and `Entry` is appended.
    ///
    /// A group whose type is a map entry is rejected whatever its name.
    /// protobuf 33.5 accepts a repeated group named for the entry when it
    /// builds a descriptor, as a field or as an extension; protobuf's `main`
    /// branch rejects it.
    ///
    /// `field` is the full name of the field and `entry` the full name of
    /// the map entry message. `expected_entry` is the full name a map field
    /// named like `field` requires of its entry: the containing message's
    /// name, then the derived entry name. It equals `entry` when the name is
    /// right and something else is wrong: the field is not repeated or is a
    /// group, or the entry is not declared in the field's message (possible
    /// only with a name that contains a `.`, or a package named like the
    /// message).
    InvalidMapEntryUse {
        field: String,
        entry: String,
        expected_entry: String,
    },
    /// An extension has a map entry message (`map_entry = true`) as its
    /// type. A map entry can be the type of its map field only, and an
    /// extension is never a map field.
    ///
    /// Here the pool is stricter than protoc, which accepts one such
    /// extension: a repeated one that extends the message declaring the
    /// entry and is named for the entry, as in
    /// `extend Holder { repeated Holder.EntriesEntry entries = 100; }`.
    ///
    /// `field` is the full name of the extension, and `entry` the full name
    /// of the map entry message.
    ExtensionWithMapEntryType { field: String, entry: String },
    /// Two extensions claim the same field number on the same message.
    /// protoc rejects this within one compilation unit, but it can arise
    /// when merging independently-compiled `FileDescriptorSet`s.
    DuplicateExtensionNumber { extendee: String, number: u32 },
    /// A message using MessageSet wire format declares an ordinary field.
    /// MessageSets may contain extensions only.
    MessageSetWithFields { message: String },
    /// Two methods in one service have the same proto name.
    DuplicateMethodName { service: String, name: String },
    /// Two enum values in the same symbol scope have the same proto name.
    DuplicateEnumValueName { enum_name: String, name: String },
    /// A message field reuses a name reserved by its containing message.
    ReservedMessageFieldName { message: String, name: String },
    /// A message declares the same reserved name more than once.
    DuplicateMessageReservedName { message: String, name: String },
    /// A message field uses a number reserved by its containing message.
    ReservedMessageFieldNumber {
        message: String,
        name: String,
        number: u32,
    },
    /// A message extension range overlaps a range reserved by that message.
    /// `end` is exclusive, as in `DescriptorProto.ReservedRange` and
    /// `ExtensionRange` (`extensions 5 to 7;` is `start: 5, end: 8`).
    ReservedExtensionRange {
        message: String,
        start: u32,
        end: u32,
    },
    /// A message extension range does not satisfy `0 < start < end`. `end`
    /// is exclusive, as in `DescriptorProto.ExtensionRange` (`extensions 5
    /// to 7;` is `start: 5, end: 8`), and an unset bound reads as 0, as protoc
    /// reads it — so a missing `start` or `end` is reported here too. The
    /// bounds are carried as declared.
    InvalidExtensionRange {
        message: String,
        start: Option<i32>,
        end: Option<i32>,
    },
    /// An extension range's exclusive end exceeds
    /// [`buffa::encoding::MAX_FIELD_NUMBER`] + 1. Messages with
    /// `message_set_wire_format` enabled may declare larger ranges because
    /// their extension numbers are encoded as int32 values rather than tags.
    ExtensionRangeEndTooLarge {
        message: String,
        start: u32,
        end: u32,
    },
    /// A message in a proto3 file declares an extension range.
    ExtensionRangeInProto3 { message: String },
    /// A field or extension in a proto3 file has `TYPE_GROUP`. Proto2 uses
    /// legacy groups; editions use `message_encoding = DELIMITED`.
    GroupFieldInProto3 { field: String },
    /// A field or extension in an editions file (edition 2023 or later) has
    /// `TYPE_GROUP`, but its `features.message_encoding` isn't `DELIMITED`.
    ///
    /// Editions declare a message field with that feature instead of a group.
    /// A field that has both links, because some gRPC reflection servers send
    /// the resolved type.
    GroupFieldInEditions { field: String },
    /// An extension declared in a proto3 file extends a message that is not
    /// an options message. A proto3 file declares extensions only to define
    /// custom options, so the extendee must be `FileOptions`,
    /// `MessageOptions`, `FieldOptions`, `OneofOptions`, `EnumOptions`,
    /// `EnumValueOptions`, `ServiceOptions`, `MethodOptions` or
    /// `ExtensionRangeOptions` in package `google.protobuf`. The same nine
    /// names in package `proto2` are accepted too, as protoc accepts them.
    Proto3ExtensionTargetNotOptions { field: String, extendee: String },
    /// A field of a proto3 message, or an extension declared in a proto3
    /// file, names a closed enum: one whose `features.enum_type` resolves to
    /// `CLOSED`, which every enum of a proto2 file does.
    ///
    /// A map with a closed enum value type is rejected through the `value`
    /// field of its entry message, which is the field this error names. A
    /// field whose own options set `features.enum_type = OPEN` is open
    /// whatever its enum declares, and links.
    Proto3ClosedEnumField { field: String, enum_name: String },
    /// Two extension ranges declared by the same message overlap. `end` is
    /// exclusive, as in `DescriptorProto.ExtensionRange`. Carries both ranges
    /// as declared: `start..end` is the later of the two in declaration
    /// order, `other_start..other_end` the earlier one it collides with.
    /// Only one pair is reported. With three or more overlapping ranges it
    /// is the first overlapping adjacent pair once the ranges are sorted by
    /// `start`, then `end`. Contrast [`PoolError::ReservedExtensionRange`],
    /// an overlap with a *reserved* range.
    OverlappingExtensionRange {
        message: String,
        start: u32,
        end: u32,
        other_start: u32,
        other_end: u32,
    },
    /// A message field's number lies inside one of the message's own
    /// extension ranges.
    FieldNumberInExtensionRange {
        message: String,
        name: String,
        number: u32,
    },
    /// A message in a proto3 file sets `message_set_wire_format`, which
    /// proto3 does not support. A message that also declares an extension
    /// range reports [`ExtensionRangeInProto3`](Self::ExtensionRangeInProto3)
    /// instead.
    MessageSetInProto3 { message: String },
    /// An open enum's first declared value has a non-zero number.
    OpenEnumFirstValueNotZero {
        enum_name: String,
        name: String,
        number: i32,
    },
    /// An enum value reuses a name reserved by its enum declaration.
    ReservedEnumValueName { enum_name: String, name: String },
    /// An enum declares the same reserved name more than once.
    DuplicateEnumReservedName { enum_name: String, name: String },
    /// An enum value uses a number reserved by its enum declaration.
    ReservedEnumValueNumber {
        enum_name: String,
        name: String,
        number: i32,
    },
    /// Two enum values in the same enum have the same number without
    /// `allow_alias` enabled.
    DuplicateEnumValueNumber {
        enum_name: String,
        name: String,
        number: i32,
    },
    /// A message reserved range does not satisfy `0 < start < end`. `end` is
    /// exclusive, as in `DescriptorProto.ReservedRange`, and an unset bound
    /// reads as 0, as protoc reads it. The bounds are carried as declared.
    InvalidMessageReservedRange {
        message: String,
        start: Option<i32>,
        end: Option<i32>,
    },
    /// Two reserved ranges declared by the same message overlap. `end` is
    /// exclusive, as in `DescriptorProto.ReservedRange` (`reserved 5 to 7;`
    /// is `start: 5, end: 8`), so ranges that only touch are valid: `1..5`
    /// and `5..7` do not overlap. Carries both ranges: `start..end` is the
    /// later of the two in declaration order, `other_start..other_end` the
    /// earlier one it collides with. Only one pair is reported. With three
    /// or more overlapping ranges it is the first overlapping adjacent pair
    /// once the ranges are sorted by `start`, then `end`.
    OverlappingMessageReservedRange {
        message: String,
        start: u32,
        end: u32,
        other_start: u32,
        other_end: u32,
    },
    /// An enum reserved range has `start > end`. Both bounds are inclusive,
    /// as in `EnumDescriptorProto.EnumReservedRange`, may be negative, and an
    /// unset bound reads as 0. The bounds are carried as declared.
    InvalidEnumReservedRange {
        enum_name: String,
        start: Option<i32>,
        end: Option<i32>,
    },
    /// Two reserved ranges declared by the same enum overlap. Both bounds are
    /// inclusive, as in `EnumDescriptorProto.EnumReservedRange`, and may be
    /// negative: `1 to 5` and `5 to 7` share 5 and overlap, while `1 to 5`
    /// and `6 to 7` are valid. An unset bound is reported as 0, the value it
    /// reads as. Carries both ranges: `start` to `end` is the later of the
    /// two in declaration order, `other_start` to `other_end` the earlier
    /// one it collides with. Only one pair is reported. With three or more
    /// overlapping ranges it is the first overlapping adjacent pair once the
    /// ranges are sorted by `start`, then `end`.
    OverlappingEnumReservedRange {
        enum_name: String,
        start: i32,
        end: i32,
        other_start: i32,
        other_end: i32,
    },
    /// An enum declares no values.
    EmptyEnum { enum_name: String },
}

/// Renders an optional range bound for [`PoolError`] messages: the number,
/// or `unset` when the descriptor left it out.
struct Bound(Option<i32>);

impl core::fmt::Display for Bound {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self.0 {
            Some(n) => write!(f, "{n}"),
            None => f.write_str("unset"),
        }
    }
}

impl core::fmt::Display for PoolError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Decode(e) => write!(f, "FileDescriptorSet decode failed: {e}"),
            Self::UnrecognizedSyntax { file, syntax } => {
                write!(f, "file {file} has unrecognized syntax {syntax:?}")
            }
            Self::MissingEdition { file } => {
                write!(
                    f,
                    "file {file} has syntax \"editions\" but its edition is unset or EDITION_UNKNOWN"
                )
            }
            Self::LegacyRequiredFileDefault { file } => write!(
                f,
                "file {file} sets features.field_presence = LEGACY_REQUIRED, which only a field may set"
            ),
            Self::UnsupportedEdition { file, edition } => {
                write!(
                    f,
                    "file {file} has unsupported edition {edition} (supported: {EDITIONS:?})"
                )
            }
            Self::InvalidPublicDependencyIndex {
                file,
                index,
                dependency_count,
            } => {
                write!(
                    f,
                    "file {file} public_dependency index {index} is out of range \
                     ({dependency_count} dependencies declared)"
                )
            }
            Self::InvalidWeakDependencyIndex {
                file,
                index,
                dependency_count,
            } => {
                write!(
                    f,
                    "file {file} weak_dependency index {index} is out of range \
                     ({dependency_count} dependencies declared)"
                )
            }
            Self::MessageFieldWithDefault { field } => {
                write!(f, "message field {field} declares a default value")
            }
            Self::MissingTypeName { field } => write!(f, "field {field} has no type_name"),
            Self::MissingExtendee { extension } => {
                write!(f, "extension {extension} has no extendee")
            }
            Self::MissingMethodInputType { method } => {
                write!(f, "method {method} has no input_type")
            }
            Self::MissingMethodOutputType { method } => {
                write!(f, "method {method} has no output_type")
            }
            Self::UnexpectedTypeName { field, type_name } => write!(
                f,
                "field {field} with scalar type has type_name {type_name:?}"
            ),
            Self::DuplicateFileName { file } => {
                write!(f, "file {file} appears more than once in the set")
            }
            Self::DependencyNotFound { file, dependency } => {
                write!(
                    f,
                    "file {file} imports {dependency}, which is not in the pool"
                )
            }
            Self::TypeNotImported {
                file,
                field,
                type_name,
                defined_in,
            } => write!(
                f,
                "field {field} references {type_name:?}, which is defined in {defined_in} \
                 and not imported by {file}; add {defined_in} to its dependency list"
            ),
            Self::UnresolvedTypeName { type_name, field } => {
                write!(f, "unresolved type name {type_name:?} on field {field}")
            }
            Self::WrongTypeKind { type_name, field } => {
                write!(
                    f,
                    "type name {type_name:?} on field {field} resolves to the wrong kind"
                )
            }
            Self::DuplicateName(name) => write!(f, "duplicate symbol name {name:?}"),
            Self::NameTooLong { len, limit } => write!(
                f,
                "fully-qualified name is {len} bytes, over the {limit}-byte limit"
            ),
            Self::TooManyFields { message, count } => {
                write!(
                    f,
                    "message {message} has {count} fields, exceeding the u16 limit"
                )
            }
            Self::DuplicateFieldNumber { message, number } => {
                write!(
                    f,
                    "message {message} declares field number {number} more than once"
                )
            }
            Self::DuplicateFieldName { message, name } => {
                write!(
                    f,
                    "message {message} declares field name {name:?} more than once"
                )
            }
            Self::InvalidJsonName { field, name, reason } => {
                let explanation = match reason {
                    InvalidJsonNameReason::ContainsNul => " containing NUL",
                    InvalidJsonNameReason::ExtensionKey => {
                        ", which has the form of an extension key"
                    }
                };
                write!(f, "field {field} has JSON name {name:?}{explanation}")
            }
            Self::RepeatedFieldWithDefault { field } => {
                write!(f, "repeated field {field} declares a default value")
            }
            Self::InvalidOneofIndex {
                message,
                field,
                index,
            } => write!(
                f,
                "field {field} in message {message} has invalid oneof index {index}"
            ),
            Self::MapEnumFirstValueNotZero { field, enum_name, number } => write!(
                f,
                "map field {field} uses enum {enum_name} whose first value is {number}, which must be zero"
            ),
            Self::InvalidOneofCardinality { field } => {
                write!(f, "field {field} is a oneof member but is not optional")
            }
            Self::Proto3FieldWithDefault { field } => {
                write!(f, "field {field} declares a default value in a proto3 file")
            }
            Self::ImplicitPresenceFieldWithDefault { field } => write!(
                f,
                "field {field} has implicit presence and declares a default value"
            ),
            Self::InvalidDefaultValue {
                field,
                value,
                reason,
            } => write!(
                f,
                "field {field} declares default value {value:?}, which does not parse for its type: {reason}"
            ),
            Self::ImplicitPresenceClosedEnum { field } => write!(
                f,
                "field {field} has implicit presence and uses a closed enum"
            ),
            Self::Proto3OptionalOutsideProto3 { field } => write!(
                f,
                "field {field} is marked proto3_optional outside a proto3 file"
            ),
            Self::InvalidProto3OptionalCardinality { field } => write!(
                f,
                "field {field} is marked proto3_optional but is not optional"
            ),
            Self::Proto3OptionalWithoutOneof { field } => write!(
                f,
                "field {field} is marked proto3_optional but has no oneof"
            ),
            Self::Proto3OptionalOneofHasMultipleMembers {
                field,
                oneof,
                member_count,
            } => write!(
                f,
                "field {field} is marked proto3_optional but oneof {oneof} has {member_count} members"
            ),
            Self::RealOneofAfterSyntheticOneof { message, oneof } => write!(
                f,
                "real oneof {oneof} in message {message} appears after a synthetic oneof"
            ),
            Self::DuplicateOneofName { message, name } => {
                write!(
                    f,
                    "message {message} declares oneof name {name:?} more than once"
                )
            }
            Self::EmptyOneof { oneof } => write!(f, "oneof {oneof} has no fields"),
            Self::NonconsecutiveOneofFields { oneof } => {
                write!(f, "oneof {oneof} has member fields that are not declared consecutively")
            }
            Self::InvalidFieldNumber { field, number } => {
                write!(f, "field {field} has invalid field number {number}")
            }
            Self::RequiredLabelOutsideProto2 { field } => write!(
                f,
                "field {field} uses a required label outside a proto2 file"
            ),
            Self::RequiredExtension { field } => {
                write!(f, "extension {field} must not be required")
            }
            Self::InvalidMessageSetExtension { field } => {
                write!(f, "MessageSet extension {field} must be an optional, length-prefixed message")
            }
            Self::ReservedFieldNumber { field, number } => {
                write!(
                    f,
                    "field {field} uses field number {number}, which is reserved for the protobuf implementation"
                )
            }
            Self::InvalidPackedOption { field } => write!(
                f,
                "field {field} sets packed = true but is not a repeated numeric, bool, or enum field"
            ),
            Self::PackedOptionInEditions { field } => {
                write!(f, "field {field} sets the packed option in an editions file")
            }
            Self::InvalidRepeatedFieldEncoding { field } => write!(
                f,
                "field {field} sets features.repeated_field_encoding, but the field is not repeated or \
                 its elements cannot be packed"
            ),
            Self::InvalidFieldPresence { field } => write!(
                f,
                "field {field} sets features.field_presence, but it is a oneof member, repeated, an \
                 extension, or a message field set to IMPLICIT"
            ),
            Self::InvalidUtf8Validation { field } => write!(
                f,
                "field {field} sets features.utf8_validation but is not a string field or a map \
                 with a string key or value"
            ),
            Self::InvalidMessageEncoding { field } => write!(
                f,
                "field {field} sets features.message_encoding but is a map or not a message field"
            ),
            Self::MalformedMapEntry { message } => write!(
                f,
                "map field {message} has a malformed entry message: it needs exactly the optional \
                 fields key = 1 and value = 2, in that order, and a key of an integer type, bool, \
                 or string; extensions, extension ranges, nested messages, and enums are not allowed"
            ),
            // The name is right, so the remedy is the field's shape.
            Self::InvalidMapEntryUse {
                field,
                entry,
                expected_entry,
            } if entry == expected_entry => write!(
                f,
                "field {field} has type {entry}, a map entry message, but is not its map field: \
                 a map field is a repeated message field, not a group, of the message that \
                 declares the entry; make the field one, or clear map_entry on {entry}"
            ),
            Self::InvalidMapEntryUse {
                field,
                entry,
                expected_entry,
            } => write!(
                f,
                "field {field} has type {entry}, a map entry message, but is not its map field: \
                 a map entry can be the type of one field only, the repeated message field it \
                 is named for, and the entry of a map field with this name is {expected_entry}; \
                 give the field an entry of that name, or clear map_entry on {entry} if it is \
                 not a map's entry"
            ),
            Self::ExtensionWithMapEntryType { field, entry } => write!(
                f,
                "extension {field} has type {entry}, a map entry message; a map entry can be \
                 the type of its map field only, and an extension is never a map field (protoc \
                 accepts one such extension, the pool rejects all); give the extension a \
                 message type without map_entry"
            ),
            Self::DuplicateExtensionNumber { extendee, number } => {
                write!(
                    f,
                    "more than one extension claims field number {number} on {extendee}"
                )
            }
            Self::MessageSetWithFields { message } => {
                write!(
                    f,
                    "MessageSet {message} declares a field; a MessageSet can have \
                     extensions only"
                )
            }
            Self::DuplicateMethodName { service, name } => {
                write!(
                    f,
                    "service {service} declares method {name:?} more than once"
                )
            }
            Self::DuplicateEnumValueName { enum_name, name } => {
                write!(f, "enum {enum_name} declares value {name:?} more than once")
            }
            Self::ReservedMessageFieldName { message, name } => {
                write!(f, "message {message} field {name:?} reuses a reserved name")
            }
            Self::DuplicateMessageReservedName { message, name } => {
                write!(
                    f,
                    "message {message} declares reserved name {name:?} more than once"
                )
            }
            Self::ReservedMessageFieldNumber {
                message,
                name,
                number,
            } => write!(
                f,
                "message {message} field {name:?} uses reserved number {number}"
            ),
            Self::ReservedExtensionRange {
                message,
                start,
                end,
            } => write!(
                f,
                "message {message} extension range {start}..{end} overlaps a reserved range"
            ),
            Self::InvalidExtensionRange {
                message,
                start,
                end,
            } => write!(
                f,
                "message {message} extension range {}..{} is invalid; bounds must satisfy 0 < start < end",
                Bound(*start),
                Bound(*end),
            ),
            Self::ExtensionRangeEndTooLarge {
                message,
                start,
                end,
            } => write!(
                f,
                "message {message} extension range {start}..{end} exceeds maximum end {}",
                buffa::encoding::MAX_FIELD_NUMBER + 1,
            ),
            Self::ExtensionRangeInProto3 { message } => {
                write!(f, "message {message} declares an extension range in proto3")
            }
            Self::GroupFieldInProto3 { field } => {
                write!(f, "field {field} uses a group type in proto3")
            }
            Self::GroupFieldInEditions { field } => {
                write!(f, "field {field} uses a group type in an editions file")
            }
            Self::Proto3ExtensionTargetNotOptions { field, extendee } => write!(
                f,
                "extension {field} is declared in a proto3 file and extends {extendee}, which is not an options message"
            ),
            Self::Proto3ClosedEnumField { field, enum_name } => write!(
                f,
                "field {field} is declared in a proto3 file and uses the closed enum {enum_name}"
            ),
            Self::OverlappingExtensionRange {
                message,
                start,
                end,
                other_start,
                other_end,
            } => write!(
                f,
                "message {message} extension range {start}..{end} overlaps extension range \
                 {other_start}..{other_end}"
            ),
            Self::FieldNumberInExtensionRange {
                message,
                name,
                number,
            } => write!(
                f,
                "message {message} field {name:?} uses number {number} inside an extension range"
            ),
            Self::MessageSetInProto3 { message } => {
                write!(f, "message {message} uses MessageSet wire format in proto3")
            }
            Self::OpenEnumFirstValueNotZero {
                enum_name,
                name,
                number,
            } => write!(
                f,
                "open enum {enum_name} first value {name:?} has non-zero number {number}"
            ),
            Self::ReservedEnumValueName { enum_name, name } => {
                write!(f, "enum {enum_name} reuses reserved value name {name:?}")
            }
            Self::DuplicateEnumReservedName { enum_name, name } => {
                write!(
                    f,
                    "enum {enum_name} declares reserved name {name:?} more than once"
                )
            }
            Self::ReservedEnumValueNumber {
                enum_name,
                name,
                number,
            } => write!(
                f,
                "enum {enum_name} value {name:?} uses reserved number {number}"
            ),
            Self::DuplicateEnumValueNumber {
                enum_name,
                name,
                number,
            } => write!(
                f,
                "enum {enum_name} value {name:?} reuses number {number} without allow_alias"
            ),
            Self::InvalidMessageReservedRange {
                message,
                start,
                end,
            } => write!(
                f,
                "message {message} reserved range {}..{} is invalid; bounds must satisfy 0 < start < end",
                Bound(*start),
                Bound(*end),
            ),
            Self::OverlappingMessageReservedRange {
                message,
                start,
                end,
                other_start,
                other_end,
            } => write!(
                f,
                "message {message} reserved range {start}..{end} overlaps reserved range \
                 {other_start}..{other_end}"
            ),
            Self::InvalidEnumReservedRange {
                enum_name,
                start,
                end,
            } => write!(
                f,
                "enum {enum_name} reserved range {} to {} is invalid; start must not exceed end",
                Bound(*start),
                Bound(*end),
            ),
            Self::OverlappingEnumReservedRange {
                enum_name,
                start,
                end,
                other_start,
                other_end,
            } => write!(
                f,
                "enum {enum_name} reserved range {start} to {end} overlaps reserved range \
                 {other_start} to {other_end}"
            ),
            Self::EmptyEnum { enum_name } => {
                write!(f, "enum {enum_name} declares no values")
            }
        }
    }
}

impl From<buffa::DecodeError> for PoolError {
    fn from(e: buffa::DecodeError) -> Self {
        Self::Decode(e)
    }
}

#[cfg(feature = "std")]
impl std::error::Error for PoolError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Decode(e) => Some(e),
            _ => None,
        }
    }
}

/// The editions that link. The last is edition 2026, which [`Edition`] doesn't
/// define yet. Its runtime features have the same defaults as edition 2023's.
const EDITIONS: core::ops::RangeInclusive<i32> = Edition::EDITION_PROTO2 as i32..=1002;

/// Return the edition number, including unknown enum values from the wire.
///
/// Edition is a closed enum, so future numeric values survive in unknown
/// fields rather than in FileDescriptorProto.edition.
fn edition_number(file: &FileDescriptorProto) -> Option<i32> {
    const EDITION_FIELD_NUMBER: u32 = 14;
    file.edition.map(|edition| edition as i32).or_else(|| {
        file.__buffa_unknown_fields.iter().find_map(|field| {
            if field.number != EDITION_FIELD_NUMBER {
                return None;
            }
            match &field.data {
                buffa::UnknownFieldData::Varint(value) => Some(*value as i32),
                _ => None,
            }
        })
    })
}

/// What a fully-qualified name resolves to within the pool.
#[derive(Clone, Copy, Debug)]
enum Definition {
    Message(MessageIndex),
    Enum(EnumIndex),
}

#[derive(Clone, Copy, Debug)]
enum SymbolKind {
    Message,
    Enum,
    Field,
    Oneof,
    Service,
    Method,
    Extension,
    EnumValue,
}

/// How strictly [`DescriptorPool`] links files against their import lists.
///
/// The defaults match what a `protoc`-produced `FileDescriptorSet` always
/// satisfies: a file may only reference types from itself, the files it
/// lists in `dependency`, and anything those re-export through `import
/// public` ([`import_visibility`](Self::import_visibility), on); a
/// `dependency` that is absent from the pool is tolerated as long as nothing
/// referenced lives in it
/// ([`required_dependencies`](Self::required_dependencies), off), which
/// keeps sets that strip option-only imports such as
/// `google/api/annotations.proto` loadable. Pass a value to
/// [`DescriptorPool::decode_with_link_options`] or
/// [`DescriptorPool::with_link_options`] to change either:
///
/// ```no_run
/// # use buffa_descriptor::{DescriptorPool, LinkOptions};
/// # fn f(bytes: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
/// // Pre-0.10 behaviour: resolve every name across the whole pool.
/// let pool = DescriptorPool::decode_with_link_options(
///     bytes,
///     &buffa::DecodeOptions::new(),
///     LinkOptions::new().with_import_visibility(false),
/// )?;
/// # let _ = pool; Ok(())
/// # }
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkOptions {
    import_visibility: bool,
    redacted_strings: bool,
    required_dependencies: bool,
}

impl Default for LinkOptions {
    fn default() -> Self {
        Self {
            import_visibility: true,
            redacted_strings: false,
            required_dependencies: false,
        }
    }
}

impl LinkOptions {
    /// The defaults: import visibility enforced, absent imports tolerated.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a reference to a type defined in a file the referring file does
    /// not import is rejected ([`PoolError::TypeNotImported`]). Default
    /// `true`; `false` restores the pre-0.10 behaviour of resolving every type
    /// name against the whole pool regardless of imports.
    #[must_use]
    pub fn with_import_visibility(mut self, on: bool) -> Self {
        self.import_visibility = on;
        self
    }

    /// Whether the `Debug` output of this pool's `DynamicMessage`s treats every
    /// field with `string` or `bytes` values as `[debug_redact = true]`.
    /// Default `false`. Use it for a schema that holds secrets but does not
    /// mark them with that option.
    ///
    /// The `type_url` of an `Any` is still printed, and so are the keys of a
    /// map whose values are of another type.
    #[must_use]
    pub fn with_redacted_strings(mut self, on: bool) -> Self {
        self.redacted_strings = on;
        self
    }

    /// Whether a file whose `dependency` list names a file that is neither in
    /// the pool nor in the set being added is rejected
    /// ([`PoolError::DependencyNotFound`]). Default `false`. Weak
    /// dependencies (`weak_dependency`) are exempt, as under `protoc`.
    #[must_use]
    pub fn with_required_dependencies(mut self, on: bool) -> Self {
        self.required_dependencies = on;
        self
    }

    /// See [`with_import_visibility`](Self::with_import_visibility).
    #[must_use]
    pub fn import_visibility(&self) -> bool {
        self.import_visibility
    }

    /// See [`with_redacted_strings`](Self::with_redacted_strings).
    #[must_use]
    pub fn redacted_strings(&self) -> bool {
        self.redacted_strings
    }

    /// See [`with_required_dependencies`](Self::with_required_dependencies).
    #[must_use]
    pub fn required_dependencies(&self) -> bool {
        self.required_dependencies
    }
}

/// The file a link step runs for and the files whose symbols it may name.
#[derive(Clone, Copy)]
struct LinkScope<'a> {
    /// Index of the referring file in `files` / `file_by_name`.
    file: usize,
    /// Whether the referring file declares proto3 syntax.
    proto3: bool,
    /// Whether the referring file's syntax permits legacy `required` labels.
    allows_required_labels: bool,
    /// Whether the referring file is held to the editions rules
    /// ([`is_editions_file`]).
    editions: bool,
    /// Itself, its direct and weak dependencies, and their transitive
    /// `public_dependency` closure; `None` when visibility is not enforced.
    visible: Option<&'a VisibleFiles<'a>>,
}

/// The files whose types one file may reference.
struct VisibleFiles<'a> {
    /// The file itself and the files it imports.
    direct: BTreeSet<usize>,
    /// What each file re-exports through `import public`.
    public_imports: &'a [Vec<usize>],
    /// Whether `direct` re-exports each file, transitively. Computed for the
    /// first reference to a type that is not in `direct`: the walk for every
    /// file would be quadratic in the length of a chain of public imports.
    reexported: OnceCell<Vec<bool>>,
}

impl VisibleFiles<'_> {
    fn contains(&self, file: usize) -> bool {
        self.direct.contains(&file) || self.reexported.get_or_init(|| self.walk_reexports())[file]
    }

    fn walk_reexports(&self) -> Vec<bool> {
        let mut reexported = alloc::vec![false; self.public_imports.len()];
        let mut frontier: Vec<usize> = self.direct.iter().copied().collect();
        while let Some(file) = frontier.pop() {
            for &next in &self.public_imports[file] {
                if !core::mem::replace(&mut reexported[next], true) {
                    frontier.push(next);
                }
            }
        }
        reexported
    }
}

/// What an unresolved `type_name` would have named, so a missing one can
/// report the declaration and attribute that actually lacked it.
#[derive(Clone, Copy)]
enum MessageTypeRole {
    ExtensionExtendee,
    MethodInput,
    MethodOutput,
}

/// Whether `file` declares `syntax = "proto3"`.
fn is_proto3(file: &FileDescriptorProto) -> bool {
    file.syntax.as_deref() == Some("proto3")
}

/// Whether protoc holds `file` to the editions rules: its syntax is
/// `editions` and its edition is 2023 or later. protoc holds an earlier
/// edition to the legacy rules. An edition this crate does not define decodes
/// as unset here and counts as a later one.
fn is_editions_file(file: &FileDescriptorProto) -> bool {
    // MSRV: `Option::is_none_or` requires 1.82.
    file.syntax.as_deref() == Some("editions")
        && file.edition.map_or(true, |edition| {
            edition as i32 >= Edition::EDITION_2023 as i32
        })
}

/// The messages of `descriptor.proto` that carry options. A proto3 file
/// defines custom options by extending them.
const OPTIONS_MESSAGES: [&str; 9] = [
    "FileOptions",
    "MessageOptions",
    "FieldOptions",
    "OneofOptions",
    "EnumOptions",
    "EnumValueOptions",
    "ServiceOptions",
    "MethodOptions",
    "ExtensionRangeOptions",
];

/// Whether a proto3 file may extend the message `full_name`: one of
/// [`OPTIONS_MESSAGES`] in package `google.protobuf` or `proto2`, the two
/// packages protoc accepts.
fn is_proto3_extendee(full_name: &str) -> bool {
    full_name
        .strip_prefix("google.protobuf.")
        .or_else(|| full_name.strip_prefix("proto2."))
        .is_some_and(|name| OPTIONS_MESSAGES.contains(&name))
}

impl<'a> LinkScope<'a> {
    /// The scope for links made from `file`, which the pool stores at `index`.
    fn for_file(
        index: usize,
        file: &FileDescriptorProto,
        visible: Option<&'a VisibleFiles<'a>>,
    ) -> Self {
        let syntax = file.syntax.as_deref();
        Self {
            file: index,
            proto3: is_proto3(file),
            allows_required_labels: !matches!(syntax, Some("proto3" | "editions")),
            editions: is_editions_file(file),
            visible,
        }
    }
}

/// A pool of linked, feature-resolved protobuf descriptors.
///
/// Built from one or more `FileDescriptorProto`s via [`DescriptorPool::new`]
/// or accumulated via [`DescriptorPool::add_file_descriptor_set`]. Once built,
/// the pool is immutable — descriptor handles are pool indices and all data
/// is stored in flat `Vec`s.
// Over-aligned (#434) so that, inside an `Arc<DescriptorPool>`, the pool starts
// a full cache line after the reference counts and the counts no longer share a
// line with the `Vec` headers that `message(idx)` and friends read. Every
// `DynamicMessage` node holds its own clone of the `Arc`, so the counts are
// written on every create, clone, nested decode and drop.
//
// The alignment is per target: 128 on aarch64, where Apple M-series cores have
// 128-byte lines (measured in #434), and 64 elsewhere. On x86_64, `align(64)`
// matched `align(128)` in multi-thread benchmarks on one Alder Lake machine;
// older Intel parts whose spatial prefetcher pulls pairs of lines (the reason
// crossbeam's `CachePadded` uses 128 there) were not measured. See #434.
#[cfg_attr(target_arch = "aarch64", repr(align(128)))]
#[cfg_attr(not(target_arch = "aarch64"), repr(align(64)))]
#[derive(Clone, Debug, Default)]
pub struct DescriptorPool {
    /// Original file descriptors, retained for raw access.
    files: Vec<FileDescriptorProto>,
    /// Linked message descriptors, indexed by [`MessageIndex`].
    messages: Vec<MessageDescriptor>,
    /// Linked enum descriptors, indexed by [`EnumIndex`].
    enums: Vec<EnumDescriptor>,
    /// Linked service descriptors, indexed by [`ServiceIndex`].
    services: Vec<ServiceDescriptor>,
    /// Linked extension descriptors, indexed by [`ExtensionIndex`].
    extensions: Vec<ExtensionDescriptor>,
    /// FQN (no leading dot) → definition lookup.
    by_name: NameMap<Definition>,
    /// Every registered symbol FQN, including methods and enum values.
    symbols: NameMap<SymbolKind>,
    /// Service FQN (no leading dot) → index. Separate from `by_name`
    /// because `Definition` is `MessageIndex`-or-`EnumIndex` and services
    /// are linked in a single pass after types resolve.
    service_by_name: NameMap<ServiceIndex>,
    /// Extension FQN (no leading dot) → index. The JSON-parse lookup for
    /// `"[pkg.ext]"` keys.
    extension_by_name: NameMap<ExtensionIndex>,
    /// `(extendee, field number)` → index. The wire-decode and
    /// JSON-serialize lookup ("this number on this message is which
    /// extension?"), and the backing store for
    /// [`extensions_of`](Self::extensions_of) via a range scan.
    extension_by_extendee: BTreeMap<(MessageIndex, u32), ExtensionIndex>,
    /// Filename → index into `files`.
    file_by_name: NameMap<usize>,
    /// Declared symbol FQN → index into `files`. Covers messages (including
    /// nested), enums (including nested), services, methods, and extensions
    /// — the symbols gRPC server reflection's `FindFileContainingSymbol`
    /// resolves.
    symbol_file: NameMap<usize>,
    /// Defining file (index into `files`) of each message, parallel to
    /// `messages`.
    message_file: Vec<usize>,
    /// Defining file (index into `files`) of each enum, parallel to `enums`.
    enum_file: Vec<usize>,
    /// Link strictness for every `add_file_descriptor_set` on this pool.
    link_options: LinkOptions,
}

impl DescriptorPool {
    /// An empty pool that links with `options` instead of the defaults; fill
    /// it with [`add_file_descriptor_set`](Self::add_file_descriptor_set).
    /// [`new`](Self::new) and [`decode`](Self::decode) use
    /// [`LinkOptions::default`]; for bytes in hand,
    /// [`decode_with_link_options`](Self::decode_with_link_options) is the
    /// one-call form.
    #[must_use]
    pub fn with_link_options(options: LinkOptions) -> Self {
        Self {
            link_options: options,
            ..Self::default()
        }
    }

    /// The [`LinkOptions`] this pool links with.
    #[must_use]
    pub fn link_options(&self) -> LinkOptions {
        self.link_options
    }

    /// Build a pool from a single `FileDescriptorSet`.
    ///
    /// # Errors
    ///
    /// Returns a [`PoolError`] if a type name does not resolve, or names a type
    /// in a file the referring file does not import. Also returns one if a file
    /// breaks a descriptor rule that the pool checks. The rules are protoc's,
    /// apart from the pool's own field-count limit
    /// ([`PoolError::TooManyFields`]) and an extension whose type is a map
    /// entry, one shape of which protoc compiles
    /// ([`PoolError::ExtensionWithMapEntryType`]). Each [`PoolError`] variant
    /// documents one rule.
    pub fn new(set: FileDescriptorSet) -> Result<Self, PoolError> {
        let mut pool = Self::default();
        pool.add_file_descriptor_set(set)?;
        Ok(pool)
    }

    /// Build a pool from raw `FileDescriptorSet` bytes.
    ///
    /// `bytes` is treated as untrusted input — consumers loading a
    /// `FileDescriptorSet` from a schema registry, gRPC server reflection
    /// peer, or on-disk policy bundle should call this rather than decoding
    /// and calling [`DescriptorPool::new`] separately.
    ///
    /// # Errors
    ///
    /// Returns [`PoolError::Decode`] if the bytes are not a well-formed
    /// `FileDescriptorSet`, and any other [`PoolError`] for the reasons
    /// [`DescriptorPool::new`] gives.
    ///
    /// A large descriptor set can exceed the default element-memory bound —
    /// the descriptor types are wide structs, so the element footprint runs
    /// several times the encoded size, and a schema of a few hundred `.proto`
    /// files can pass it. Use [`decode_with_options`](Self::decode_with_options)
    /// when the bytes are trusted and large.
    pub fn decode(bytes: &[u8]) -> Result<Self, PoolError> {
        Self::decode_with_options(bytes, &buffa::DecodeOptions::new())
    }

    /// Build a pool from raw `FileDescriptorSet` bytes under caller-supplied
    /// decode limits.
    ///
    /// Every [`DecodeOptions`](buffa::DecodeOptions) field applies; the
    /// element-memory bound is simply the one a large descriptor set usually
    /// needs raised.
    ///
    /// [`decode`](Self::decode) applies buffa's defaults, which are sized for
    /// untrusted input. Descriptor sets produced by your own build — a
    /// `protoc` invocation you control, or bytes a generator embedded — are
    /// trusted, and a large one will exceed the default element-memory bound.
    /// Raise or remove it for those:
    ///
    /// ```no_run
    /// # use buffa_descriptor::DescriptorPool;
    /// # fn f(bytes: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
    /// let opts = buffa::DecodeOptions::new().with_element_memory_limit(usize::MAX);
    /// let pool = DescriptorPool::decode_with_options(bytes, &opts)?;
    /// # let _ = pool; Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// As [`decode`](Self::decode).
    pub fn decode_with_options(
        bytes: &[u8],
        opts: &buffa::DecodeOptions,
    ) -> Result<Self, PoolError> {
        Self::decode_with_link_options(bytes, opts, LinkOptions::default())
    }

    /// Build a pool from raw `FileDescriptorSet` bytes under caller-supplied
    /// decode limits and [`LinkOptions`].
    ///
    /// [`decode`](Self::decode) and
    /// [`decode_with_options`](Self::decode_with_options) link with
    /// [`LinkOptions::default`]; this is the entry point for a set that needs
    /// the pre-0.10 flat name resolution
    /// (`LinkOptions::new().with_import_visibility(false)`) or strict import
    /// presence.
    ///
    /// # Errors
    ///
    /// As [`decode`](Self::decode), under the given link options.
    pub fn decode_with_link_options(
        bytes: &[u8],
        opts: &buffa::DecodeOptions,
        link: LinkOptions,
    ) -> Result<Self, PoolError> {
        let set = opts.decode_from_slice::<FileDescriptorSet>(bytes)?;
        let mut pool = Self::with_link_options(link);
        pool.add_file_descriptor_set(set)?;
        Ok(pool)
    }

    /// Add the files in a `FileDescriptorSet` to the pool, registering and
    /// linking new types. Files already in the pool (by filename) are skipped.
    /// If linking fails, the pool is left unchanged.
    ///
    /// Failure atomicity is implemented by staging the add against a clone of
    /// the pool, so each call that introduces new files costs a deep copy of
    /// the existing pool. Callers loading many files should batch them into a
    /// single `FileDescriptorSet` rather than adding files one set at a time.
    ///
    /// A file added here may reference types in files added by an earlier
    /// call, provided it lists them in `dependency` (see [`LinkOptions`]). A
    /// `dependency` not yet in the pool is tolerated by default; a reference
    /// into it fails as [`PoolError::UnresolvedTypeName`], so a client
    /// streaming files one response at a time should add dependencies before
    /// dependents or batch them into one set. Two files with the same name in
    /// one set are rejected ([`PoolError::DuplicateFileName`]).
    ///
    /// A field that leaves `type` unset takes its kind from the message or
    /// enum that its `type_name` resolves to. With `type_name` also unset or
    /// empty, the field links as `double`. A `type_name`, `extendee`,
    /// `input_type` or `output_type` without a leading dot is resolved
    /// relative to the declaration that holds it, as protoc resolves it.
    ///
    /// # Errors
    ///
    /// Returns a [`PoolError`] on resolution or structural validation
    /// failure, including a reference to a type in a file the referring file
    /// does not import ([`PoolError::TypeNotImported`]).
    pub fn add_file_descriptor_set(&mut self, set: FileDescriptorSet) -> Result<(), PoolError> {
        // Pass 0: per-file structural checks that need no name resolution,
        // and the fast path for no-op re-adds. Both run ahead of the staged
        // clone below, so neither a malformed file nor a set whose files are
        // all present already costs a deep copy of the pool.
        //
        // Only new files are checked, as in every later pass: a file already
        // in the pool cleared this when it was added, and a re-add has to
        // stay a no-op.
        let mut new_names = BTreeSet::new();
        let mut has_new_files = false;
        for file in &set.file {
            let is_new = file
                .name
                .as_deref()
                // MSRV: `Option::is_none_or` requires 1.82.
                .map_or(true, |n| !self.file_by_name.contains_key(n));
            if is_new {
                has_new_files = true;
                if let Some(n) = file.name.as_deref() {
                    if !new_names.insert(n) {
                        return Err(PoolError::DuplicateFileName {
                            file: n.to_string(),
                        });
                    }
                }
                match file.syntax.as_deref() {
                    None | Some("" | "proto2" | "proto3") => {}
                    Some("editions") => {
                        let Some(edition) = edition_number(file)
                            .filter(|&number| number != Edition::EDITION_UNKNOWN as i32)
                        else {
                            return Err(PoolError::MissingEdition {
                                file: file.name.clone().unwrap_or_default(),
                            });
                        };
                        if !EDITIONS.contains(&edition) {
                            return Err(PoolError::UnsupportedEdition {
                                file: file.name.clone().unwrap_or_default(),
                                edition,
                            });
                        }
                        // No edition defaults to LEGACY_REQUIRED, so only the
                        // file's own feature can resolve to it.
                        if is_editions_file(file)
                            && features::for_file(file).field_presence
                                == FieldPresence::LegacyRequired
                        {
                            return Err(PoolError::LegacyRequiredFileDefault {
                                file: file.name.clone().unwrap_or_default(),
                            });
                        }
                    }
                    Some(syntax) => {
                        return Err(PoolError::UnrecognizedSyntax {
                            file: file.name.clone().unwrap_or_default(),
                            syntax: syntax.to_string(),
                        });
                    }
                }
                validate_dependency_indices(file)?;
            }
        }
        if !has_new_files {
            return Ok(());
        }

        // Build against a staged clone so fallible later passes cannot leave
        // the live pool partially mutated.
        let mut staged = self.clone();
        staged.add_file_descriptor_set_staged(set)?;
        *self = staged;
        Ok(())
    }

    /// Must only run on the staged clone made by
    /// [`add_file_descriptor_set`](Self::add_file_descriptor_set): it mutates
    /// `file_by_name` and the descriptor tables before validation completes
    /// and relies on the caller discarding the clone on error.
    fn add_file_descriptor_set_staged(&mut self, set: FileDescriptorSet) -> Result<(), PoolError> {
        // Filter out files already present (idempotent re-add).
        let new_files: Vec<FileDescriptorProto> = set
            .file
            .into_iter()
            .filter(|f| {
                f.name
                    .as_deref()
                    // MSRV: `Option::is_none_or` requires 1.82.
                    .map_or(true, |n| !self.file_by_name.contains_key(n))
            })
            .collect();
        if new_files.is_empty() {
            return Ok(());
        }

        // Assign file indices and record filenames up front: dependency
        // lists name files, and a new file may import another new file.
        let base = self.files.len();
        for (i, f) in new_files.iter().enumerate() {
            if let Some(n) = f.name.as_deref() {
                self.file_by_name.insert(n.to_string(), base + i);
            }
        }

        // Under `required_dependencies`, reject a listed import that is
        // nowhere in the pool or the set before anything is registered.
        for f in &new_files {
            self.check_dependencies_present(f)?;
        }

        // Pass 1: register all message/enum FQNs and assign indices.
        // This walk is over the new files only; existing names are already in
        // `by_name`.
        let first_new_message = self.messages.len();
        for (i, file) in new_files.iter().enumerate() {
            let pkg = file.package.as_deref().unwrap_or("");
            for msg in &file.message_type {
                self.register_message(pkg, msg, base + i)?;
            }
            for e in &file.enum_type {
                self.register_enum(pkg, e, base + i)?;
            }
        }

        // Pass 2: link. We need to iterate the new files again to fill in
        // the placeholder `MessageDescriptor`s. Walk in the same order.
        // Each file links under its own visible set (itself, its
        // `dependency` entries, and their transitive `public_dependency`
        // closure). The set is rebuilt per file and per pass rather than
        // tabulated for the whole batch: a chain of public imports makes the
        // table quadratic in the file count, and the input is untrusted.
        let public_imports = self.public_imports(&new_files);
        let mut linked = first_new_message;
        for (i, file) in new_files.iter().enumerate() {
            let pkg = file.package.as_deref().unwrap_or("");
            let file_features = features::for_file(file);
            let visible = self.visible_files(base + i, file, &public_imports);
            let scope = LinkScope::for_file(base + i, file, visible.as_ref());
            for msg in &file.message_type {
                linked = self.link_message(pkg, msg, &file_features, linked, scope)?;
            }
            for e in &file.enum_type {
                self.link_enum(pkg, e, &file_features)?;
            }
        }
        debug_assert_eq!(linked, self.messages.len());

        // Pass 3: link services and extensions. Both reference message types
        // by name (a service's method input/output, an extension's extendee
        // and value type), so they link after the type passes. There's no
        // register/link split because neither has forward references to its
        // own kind.
        let first_new_extension = self.extensions.len();
        for (i, file) in new_files.iter().enumerate() {
            let pkg = file.package.as_deref().unwrap_or("");
            let file_features = features::for_file(file);
            let visible = self.visible_files(base + i, file, &public_imports);
            let scope = LinkScope::for_file(base + i, file, visible.as_ref());
            for svc in &file.service {
                self.link_service(pkg, svc, scope)?;
            }
            // File-level extensions: `extend Foo { ... }` at the top level.
            for ext in &file.extension {
                self.link_extension(pkg, ext, &file_features, scope)?;
            }
            // Message-scoped extensions: `message Scope { extend Foo {...} }`,
            // registered under `pkg.Scope.ext_name`. Recurses into nested
            // messages.
            for msg in &file.message_type {
                self.link_nested_extensions(pkg, msg, &file_features, scope)?;
            }
        }
        self.finalize_field_enum_types(first_new_message, first_new_extension);

        // Record the symbol → file index (for `FindFileContainingSymbol`).
        for (i, f) in new_files.iter().enumerate() {
            self.index_file_symbols(f, base + i);
        }
        debug_assert_eq!(self.message_file.len(), self.messages.len());
        debug_assert_eq!(self.enum_file.len(), self.enums.len());
        self.files.extend(new_files);
        self.resolve_enum_defaults(first_new_message, first_new_extension, base)?;
        self.check_linked_enum_fields(first_new_message)
    }

    /// Under [`LinkOptions::with_required_dependencies`], reject a
    /// `dependency` that is neither in the pool nor in the set being added.
    /// Weak dependencies are exempt, as under `protoc`, which substitutes a
    /// placeholder for a missing weak import.
    fn check_dependencies_present(&self, file: &FileDescriptorProto) -> Result<(), PoolError> {
        if !self.link_options.required_dependencies {
            return Ok(());
        }
        let is_weak = |i: usize| {
            file.weak_dependency
                .iter()
                .any(|&w| usize::try_from(w) == Ok(i))
        };
        for (i, dep) in file.dependency.iter().enumerate() {
            if !self.file_by_name.contains_key(dep.as_str()) && !is_weak(i) {
                return Err(PoolError::DependencyNotFound {
                    file: file.name.clone().unwrap_or_default(),
                    dependency: dep.clone(),
                });
            }
        }
        Ok(())
    }

    /// The set of file indices whose types `file` (at index `file_idx`) may
    /// reference: itself, each `dependency` present in the pool or in
    /// `new_files` (weak dependencies are entries in that list like any
    /// other), and, transitively, whatever those re-export through
    /// `public_dependency`. `None` when visibility is not enforced.
    ///
    /// A `dependency` name that is not in the pool contributes nothing; a
    /// reference into it then fails as `UnresolvedTypeName`.
    fn visible_files<'a>(
        &self,
        file_idx: usize,
        file: &FileDescriptorProto,
        public_imports: &'a [Vec<usize>],
    ) -> Option<VisibleFiles<'a>> {
        if !self.link_options.import_visibility {
            return None;
        }
        let mut direct: BTreeSet<usize> = file
            .dependency
            .iter()
            .filter_map(|dep| self.file_by_name.get(dep.as_str()).copied())
            .collect();
        direct.insert(file_idx);
        Some(VisibleFiles {
            direct,
            public_imports,
            reexported: OnceCell::new(),
        })
    }

    /// For each file of the pool and then of `new_files`, the files it
    /// re-exports. An ordinary import is not re-exported to the importer's
    /// importers, which is protoc's rule.
    fn public_imports(&self, new_files: &[FileDescriptorProto]) -> Vec<Vec<usize>> {
        if !self.link_options.import_visibility {
            return Vec::new();
        }
        // Pooled files too, because one can re-export a file that was absent
        // when it was added. An absent file contributes nothing.
        self.files
            .iter()
            .chain(new_files)
            .map(|file| {
                let mut public: Vec<usize> = file
                    .public_dependency
                    .iter()
                    .filter_map(|&i| file.dependency.get(usize::try_from(i).ok()?))
                    .filter_map(|name| self.file_by_name.get(name.as_str()).copied())
                    .collect();
                public.sort_unstable();
                public.dedup();
                public
            })
            .collect()
    }

    /// Name of the file at `idx`, for error messages. Unnamed files render
    /// as the empty string, as elsewhere in [`PoolError`].
    fn file_name_of(&self, idx: usize) -> &str {
        self.file_by_name
            .iter()
            .find_map(|(name, &i)| (i == idx).then_some(name.as_str()))
            .unwrap_or("")
    }

    /// Enforce import visibility for a resolved reference: `def_file` is the
    /// file defining the type that `type_name` resolved to, `referrer` the
    /// fully-qualified field, extension, or method naming it.
    fn check_visible(
        &self,
        scope: LinkScope<'_>,
        def_file: usize,
        type_name: &str,
        referrer: &str,
    ) -> Result<(), PoolError> {
        match scope.visible {
            Some(visible) if !visible.contains(def_file) => Err(PoolError::TypeNotImported {
                file: self.file_name_of(scope.file).to_string(),
                field: referrer.to_string(),
                type_name: type_name.to_string(),
                defined_in: self.file_name_of(def_file).to_string(),
            }),
            _ => Ok(()),
        }
    }

    /// Record every symbol declared in `file` into `symbol_file`. Indexes the
    /// full set of named descriptors gRPC server reflection's
    /// `FindFileContainingSymbol` accepts — messages, fields, oneofs,
    /// enums, enum values, services, methods, and extensions — each at its
    /// fully-qualified name, all mapping to the declaring file.
    fn index_file_symbols(&mut self, file: &FileDescriptorProto, file_idx: usize) {
        let pkg = file.package.as_deref().unwrap_or("");
        let join = |scope: &str, name: &str| {
            if scope.is_empty() {
                name.to_string()
            } else {
                format!("{scope}.{name}")
            }
        };
        for msg in &file.message_type {
            self.index_message_symbols(pkg, msg, file_idx);
        }
        for e in &file.enum_type {
            self.index_enum_symbols(pkg, e, file_idx);
        }
        for svc in &file.service {
            let svc_fqn = join(pkg, svc.name.as_deref().unwrap_or(""));
            for m in &svc.method {
                self.symbol_file.insert(
                    format!("{svc_fqn}.{}", m.name.as_deref().unwrap_or("")),
                    file_idx,
                );
            }
            self.symbol_file.insert(svc_fqn, file_idx);
        }
        for ext in &file.extension {
            self.symbol_file
                .insert(join(pkg, ext.name.as_deref().unwrap_or("")), file_idx);
        }
    }

    /// Recursive helper for [`index_file_symbols`](Self::index_file_symbols):
    /// records `msg` and everything declared inside it (fields, oneofs,
    /// nested messages, nested enums, message-scoped extensions).
    fn index_message_symbols(&mut self, scope: &str, msg: &DescriptorProto, file_idx: usize) {
        let name = msg.name.as_deref().unwrap_or("");
        let fqn = if scope.is_empty() {
            name.to_string()
        } else {
            format!("{scope}.{name}")
        };
        for field in &msg.field {
            self.symbol_file.insert(
                format!("{fqn}.{}", field.name.as_deref().unwrap_or("")),
                file_idx,
            );
        }
        for oneof in &msg.oneof_decl {
            self.symbol_file.insert(
                format!("{fqn}.{}", oneof.name.as_deref().unwrap_or("")),
                file_idx,
            );
        }
        for nested in &msg.nested_type {
            self.index_message_symbols(&fqn, nested, file_idx);
        }
        for e in &msg.enum_type {
            self.index_enum_symbols(&fqn, e, file_idx);
        }
        for ext in &msg.extension {
            self.symbol_file.insert(
                format!("{fqn}.{}", ext.name.as_deref().unwrap_or("")),
                file_idx,
            );
        }
        self.symbol_file.insert(fqn, file_idx);
    }

    /// Record an enum and its values. Enum values live in the enum's
    /// *parent* scope per protobuf naming (`pkg.VALUE`, not
    /// `pkg.Enum.VALUE`), matching how gRPC reflection resolves them.
    fn index_enum_symbols(&mut self, scope: &str, e: &EnumDescriptorProto, file_idx: usize) {
        let fqn = if scope.is_empty() {
            e.name.clone().unwrap_or_default()
        } else {
            format!("{scope}.{}", e.name.as_deref().unwrap_or(""))
        };
        for v in &e.value {
            let name = v.name.as_deref().unwrap_or("");
            let value_fqn = if scope.is_empty() {
                name.to_string()
            } else {
                format!("{scope}.{name}")
            };
            self.symbol_file.insert(value_fqn, file_idx);
        }
        self.symbol_file.insert(fqn, file_idx);
    }

    // ── Public lookup API ──────────────────────────────────────────────────

    /// Look up a message by fully-qualified name (no leading dot).
    #[must_use]
    pub fn message_by_name(&self, full_name: &str) -> Option<&MessageDescriptor> {
        let name = full_name.strip_prefix('.').unwrap_or(full_name);
        match self.by_name.get(name)? {
            Definition::Message(idx) => Some(&self.messages[idx.0 as usize]),
            Definition::Enum(_) => None,
        }
    }

    /// Look up an enum by fully-qualified name (no leading dot).
    #[must_use]
    pub fn enum_by_name(&self, full_name: &str) -> Option<&EnumDescriptor> {
        let name = full_name.strip_prefix('.').unwrap_or(full_name);
        match self.by_name.get(name)? {
            Definition::Enum(idx) => Some(&self.enums[idx.0 as usize]),
            Definition::Message(_) => None,
        }
    }

    /// Look up a message by its [`MessageIndex`].
    ///
    /// Indices are stable for the lifetime of the pool — adding files via
    /// [`add_file_descriptor_set`](Self::add_file_descriptor_set) only appends
    /// new entries.
    ///
    /// # Panics
    ///
    /// Panics if `idx`'s ordinal is at or beyond this pool's message count,
    /// which can only happen with an index issued by a *different* pool.
    /// `MessageIndex` carries no pool identity; passing an index across pools
    /// is a logic error and may also silently return the wrong descriptor
    /// without panicking. Hold one pool per schema and don't mix indices.
    #[must_use]
    pub fn message(&self, idx: MessageIndex) -> &MessageDescriptor {
        &self.messages[idx.0 as usize]
    }

    /// Look up an enum by its [`EnumIndex`].
    ///
    /// # Panics
    ///
    /// Same cross-pool hazard as [`Self::message`].
    #[must_use]
    pub fn enumeration(&self, idx: EnumIndex) -> &EnumDescriptor {
        &self.enums[idx.0 as usize]
    }

    /// The [`MessageIndex`] for a fully-qualified name, if present.
    #[must_use]
    pub fn message_index(&self, full_name: &str) -> Option<MessageIndex> {
        let name = full_name.strip_prefix('.').unwrap_or(full_name);
        match self.by_name.get(name)? {
            Definition::Message(idx) => Some(*idx),
            Definition::Enum(_) => None,
        }
    }

    /// The [`EnumIndex`] for a fully-qualified name, if present.
    #[must_use]
    pub fn enum_index(&self, full_name: &str) -> Option<EnumIndex> {
        let name = full_name.strip_prefix('.').unwrap_or(full_name);
        match self.by_name.get(name)? {
            Definition::Enum(idx) => Some(*idx),
            Definition::Message(_) => None,
        }
    }

    /// All linked messages, in pool index order.
    #[must_use]
    pub fn messages(&self) -> &[MessageDescriptor] {
        &self.messages
    }

    /// All linked enums, in pool index order.
    #[must_use]
    pub fn enums(&self) -> &[EnumDescriptor] {
        &self.enums
    }

    /// All linked services, in pool index order.
    #[must_use]
    pub fn services(&self) -> &[ServiceDescriptor] {
        &self.services
    }

    /// Look up a service by its fully-qualified proto name.
    #[must_use]
    pub fn service_by_name(&self, full_name: &str) -> Option<&ServiceDescriptor> {
        let name = full_name.strip_prefix('.').unwrap_or(full_name);
        let idx = self.service_by_name.get(name)?;
        self.services.get(idx.0 as usize)
    }

    /// Look up a service by its [`ServiceIndex`].
    ///
    /// # Panics
    ///
    /// Same cross-pool hazard as [`Self::message`].
    #[must_use]
    pub fn service(&self, idx: ServiceIndex) -> &ServiceDescriptor {
        &self.services[idx.0 as usize]
    }

    /// The [`ServiceIndex`] for a fully-qualified name, if present.
    #[must_use]
    pub fn service_index(&self, full_name: &str) -> Option<ServiceIndex> {
        let name = full_name.strip_prefix('.').unwrap_or(full_name);
        self.service_by_name.get(name).copied()
    }

    /// All linked extensions, in pool index order.
    #[must_use]
    pub fn extensions(&self) -> &[ExtensionDescriptor] {
        &self.extensions
    }

    /// Look up an extension by its fully-qualified registration name
    /// (`pkg.ext_name` for file-level, `pkg.Scope.ext_name` for one declared
    /// inside a message). This is the JSON `"[...]"` key without the
    /// brackets.
    #[must_use]
    pub fn extension_by_name(&self, full_name: &str) -> Option<&ExtensionDescriptor> {
        let name = full_name.strip_prefix('.').unwrap_or(full_name);
        let idx = self.extension_by_name.get(name)?;
        self.extensions.get(idx.0 as usize)
    }

    /// Look up the extension that occupies field number `number` on
    /// `extendee`, if one is registered.
    ///
    /// This is the wire-decode and JSON-serialize lookup: "this field number
    /// is in `extendee`'s extension range — which extension is it?"
    #[must_use]
    pub fn extension_for(
        &self,
        extendee: MessageIndex,
        number: u32,
    ) -> Option<&ExtensionDescriptor> {
        let idx = self.extension_by_extendee.get(&(extendee, number))?;
        self.extensions.get(idx.0 as usize)
    }

    /// All registered extensions of `extendee`, in field-number order.
    pub fn extensions_of(
        &self,
        extendee: MessageIndex,
    ) -> impl Iterator<Item = &ExtensionDescriptor> {
        self.extension_by_extendee
            .range((extendee, 0)..=(extendee, u32::MAX))
            .filter_map(|(_, idx)| self.extensions.get(idx.0 as usize))
    }

    /// The [`ExtensionIndex`] for a fully-qualified registration name, if
    /// present.
    #[must_use]
    pub fn extension_index(&self, full_name: &str) -> Option<ExtensionIndex> {
        let name = full_name.strip_prefix('.').unwrap_or(full_name);
        self.extension_by_name.get(name).copied()
    }

    /// Look up an extension by its [`ExtensionIndex`].
    ///
    /// # Panics
    ///
    /// Same cross-pool hazard as [`Self::message`].
    #[must_use]
    pub fn extension(&self, idx: ExtensionIndex) -> &ExtensionDescriptor {
        &self.extensions[idx.0 as usize]
    }

    /// The original `FileDescriptorProto`s the pool was built from, each as
    /// it was added.
    ///
    /// Linking does not write back into these protos. A field whose `type`
    /// is unset takes its kind from what its `type_name` resolves to, while
    /// the returned proto still has `type` unset, and a `type_name` written
    /// without its leading dot stays as written. Read a field's resolved kind
    /// and features, such as presence and packing, from [`FieldDescriptor`],
    /// and follow its kind to the [`MessageDescriptor`] or [`EnumDescriptor`]
    /// for the resolved type name. protoc and protobuf-go write the resolved
    /// type back when they turn a linked descriptor into a proto, and their
    /// output always sets `type` and a fully qualified `type_name`. So this
    /// matters only for hand-built descriptors: a gRPC reflection client or
    /// a code generator given these protos receives them as they were added.
    #[must_use]
    pub fn files(&self) -> &[FileDescriptorProto] {
        &self.files
    }

    /// Look up a `FileDescriptorProto` by filename.
    ///
    /// The proto is returned as it was added; see [`files`](Self::files).
    #[must_use]
    pub fn file_by_name(&self, name: &str) -> Option<&FileDescriptorProto> {
        let idx = *self.file_by_name.get(name)?;
        Some(&self.files[idx])
    }

    /// The `FileDescriptorProto` that declares a fully-qualified symbol, the
    /// way gRPC server reflection's `FindFileContainingSymbol` resolves it.
    ///
    /// Resolves messages (including nested), fields, oneofs, enums (including
    /// nested), enum values, services, methods (`pkg.Service.Method`), and
    /// extensions — every symbol kind a reflection client queries. `O(log n)`
    /// over the symbol index.
    ///
    /// The proto is returned as it was added; see [`files`](Self::files).
    #[must_use]
    pub fn file_containing_symbol(&self, full_name: &str) -> Option<&FileDescriptorProto> {
        let name = full_name.strip_prefix('.').unwrap_or(full_name);
        let idx = *self.symbol_file.get(name)?;
        Some(&self.files[idx])
    }

    // ── Pass 1: register names ──────────────────────────────────────────────

    fn register_symbol(&mut self, fqn: &str, kind: SymbolKind) -> Result<(), PoolError> {
        if !matches!(kind, SymbolKind::Field | SymbolKind::Oneof) && fqn.len() > MAX_SYMBOL_LEN {
            return Err(PoolError::NameTooLong {
                len: fqn.len(),
                limit: MAX_SYMBOL_LEN,
            });
        }
        if self.symbols.insert(fqn.to_string(), kind).is_some() {
            return Err(PoolError::DuplicateName(fqn.to_string()));
        }
        Ok(())
    }

    fn register_message(
        &mut self,
        parent_fqn: &str,
        msg: &DescriptorProto,
        file_idx: usize,
    ) -> Result<(), PoolError> {
        let name = msg.name.as_deref().unwrap_or("");
        let fqn = if parent_fqn.is_empty() {
            name.to_string()
        } else {
            format!("{parent_fqn}.{name}")
        };
        self.register_symbol(&fqn, SymbolKind::Message)?;
        let idx = MessageIndex(
            u32::try_from(self.messages.len()).expect("pool message count fits in u32"),
        );
        if self
            .by_name
            .insert(fqn.clone(), Definition::Message(idx))
            .is_some()
        {
            return Err(PoolError::DuplicateName(fqn));
        }
        // Push a placeholder; pass 2 fills it in. The options are set now,
        // because pass 2 can link a field of this type before this message
        // (in an earlier message, or in this message's parent) and
        // `link_field` reads `map_entry` from them.
        self.messages.push(MessageDescriptor {
            full_name: fqn.clone(),
            fields: Vec::new(),
            field_by_number: Vec::new(),
            field_by_name: Vec::new(),
            oneofs: Vec::new(),
            extension_ranges: Vec::new(),
            extension_ranges_by_start: Vec::new(),
            options: clone_options(&msg.options),
        });
        self.message_file.push(file_idx);
        for nested in &msg.nested_type {
            self.register_message(&fqn, nested, file_idx)?;
        }
        for nested_enum in &msg.enum_type {
            self.register_enum(&fqn, nested_enum, file_idx)?;
        }
        Ok(())
    }

    fn register_enum(
        &mut self,
        parent_fqn: &str,
        e: &EnumDescriptorProto,
        file_idx: usize,
    ) -> Result<(), PoolError> {
        let name = e.name.as_deref().unwrap_or("");
        let fqn = if parent_fqn.is_empty() {
            name.to_string()
        } else {
            format!("{parent_fqn}.{name}")
        };
        self.register_symbol(&fqn, SymbolKind::Enum)?;
        let idx = EnumIndex(u32::try_from(self.enums.len()).expect("pool enum count fits in u32"));
        if self
            .by_name
            .insert(fqn.clone(), Definition::Enum(idx))
            .is_some()
        {
            return Err(PoolError::DuplicateName(fqn));
        }
        // Enums don't need a second pass — they have no cross-references —
        // so we can't fully link them here either, because feature resolution
        // walks the message hierarchy. Push a placeholder.
        self.enums
            .push(EnumDescriptor::new(fqn, Vec::new(), EnumType::Open, None));
        self.enum_file.push(file_idx);
        Ok(())
    }

    // ── Pass 2: link ────────────────────────────────────────────────────────

    /// Link a message and its nested messages/enums. Returns the index after
    /// the last message linked (used to walk in registration order).
    fn link_message(
        &mut self,
        parent_fqn: &str,
        msg: &DescriptorProto,
        parent_features: &ResolvedFeatures,
        next_index: usize,
        scope: LinkScope<'_>,
    ) -> Result<usize, PoolError> {
        let name = msg.name.as_deref().unwrap_or("");
        let fqn = if parent_fqn.is_empty() {
            name.to_string()
        } else {
            format!("{parent_fqn}.{name}")
        };
        // protoc reports the extension range before the option, so a proto3
        // message with both gets `ExtensionRangeInProto3` from the check
        // below.
        if scope.proto3
            && msg.extension_range.is_empty()
            && msg
                .options
                .as_option()
                .is_some_and(|options| options.message_set_wire_format == Some(true))
        {
            return Err(PoolError::MessageSetInProto3 { message: fqn });
        }
        if scope.proto3 && !msg.extension_range.is_empty() {
            return Err(PoolError::ExtensionRangeInProto3 { message: fqn });
        }
        if !msg.field.is_empty()
            && msg
                .options
                .as_option()
                .is_some_and(|options| options.message_set_wire_format == Some(true))
        {
            return Err(PoolError::MessageSetWithFields { message: fqn });
        }
        let msg_features =
            features::resolve_child(parent_features, features::message_features(msg));

        // u16 field index cap.
        let field_count = msg.field.len();
        if field_count > u16::MAX as usize {
            return Err(PoolError::TooManyFields {
                message: fqn,
                count: field_count,
            });
        }

        // Build oneof descriptors. Track member field indices as we go.
        let mut oneof_names: BTreeSet<&str> = BTreeSet::new();
        let mut oneofs = Vec::with_capacity(msg.oneof_decl.len());
        for o in &msg.oneof_decl {
            let oneof_name = o.name.as_deref().unwrap_or("");
            if !oneof_names.insert(oneof_name) {
                return Err(PoolError::DuplicateOneofName {
                    message: fqn,
                    name: oneof_name.to_string(),
                });
            }
            self.register_symbol(&format!("{fqn}.{oneof_name}"), SymbolKind::Oneof)?;
            oneofs.push(OneofDescriptor {
                name: oneof_name.to_string(),
                field_indices: Vec::new(),
                synthetic: false,
                options: clone_options(&o.options),
            });
        }

        // Build field descriptors.
        let mut fields = Vec::with_capacity(field_count);
        let mut field_by_number: Vec<(u32, u16)> = Vec::with_capacity(field_count);
        let mut field_by_name: Vec<(String, u16)> = Vec::with_capacity(field_count * 2);
        let mut field_numbers: BTreeMap<u32, usize> = BTreeMap::new();
        let mut reserved_names = BTreeSet::new();
        for name in &msg.reserved_name {
            if !reserved_names.insert(name.as_str()) {
                return Err(PoolError::DuplicateMessageReservedName {
                    message: fqn.clone(),
                    name: name.clone(),
                });
            }
        }
        let reserved_ranges = ReservedRanges::for_message(&fqn, &msg.reserved_range)?;
        let mut field_names: BTreeMap<String, usize> = BTreeMap::new();
        // Two fields resolving to one JSON name make JSON lookup ambiguous, but
        // protobuf permits it where JSON is best-effort: protoc emits such a
        // set for proto2 with only a warning, and honours
        // `deprecated_legacy_json_field_conflicts` to opt a proto3 or editions
        // message back into that leniency. Enforcing here regardless would
        // reject descriptor sets protoc produced, so gate on the same signals
        // it uses — `json_format` already resolves to `LegacyBestEffort` for
        // proto2 and `Allow` for proto3 and editions. protoc rejects every
        // conflict this leaves through, so the check still catches ambiguity in
        // a hand-built or third-party set without ever refusing protoc's own
        // output.
        // The option itself carries `[deprecated = true]` in descriptor.proto,
        // which protoc still honours — reading it is the point, not a mistake.
        #[allow(deprecated)]
        let enforce_json_names = msg_features.json_format == JsonFormat::Allow
            && !msg
                .options
                .deprecated_legacy_json_field_conflicts
                .unwrap_or(false);
        for (i, f) in msg.field.iter().enumerate() {
            if let Some(oneof_index) = f.oneof_index {
                let valid = usize::try_from(oneof_index)
                    .ok()
                    .is_some_and(|index| index < oneofs.len());
                if !valid {
                    return Err(PoolError::InvalidOneofIndex {
                        message: fqn.clone(),
                        field: format!("{fqn}.{}", f.name.as_deref().unwrap_or("")),
                        index: oneof_index,
                    });
                }
            }
            let fd = self.link_field(&fqn, f, &msg_features, Some(msg), scope)?;
            if reserved_names.contains(fd.name.as_str()) {
                return Err(PoolError::ReservedMessageFieldName {
                    message: fqn.clone(),
                    name: fd.name.clone(),
                });
            }
            if reserved_ranges.contains(fd.number) {
                return Err(PoolError::ReservedMessageFieldNumber {
                    message: fqn.clone(),
                    name: fd.name.clone(),
                    number: fd.number,
                });
            }
            if field_numbers.insert(fd.number, i).is_some() {
                return Err(PoolError::DuplicateFieldNumber {
                    message: fqn.clone(),
                    number: fd.number,
                });
            }
            if field_names.insert(fd.name.clone(), i).is_some() {
                return Err(PoolError::DuplicateFieldName {
                    message: fqn.clone(),
                    name: fd.name.clone(),
                });
            }
            self.register_symbol(&format!("{fqn}.{}", fd.name), SymbolKind::Field)?;
            if enforce_json_names
                && fd.json_name != fd.name
                && field_names.insert(fd.json_name.clone(), i).is_some()
            {
                return Err(PoolError::DuplicateFieldName {
                    message: fqn.clone(),
                    name: fd.json_name.clone(),
                });
            }
            let i16 = i as u16;
            // Wire up oneof membership.
            if let Some(oneof_idx) = fd.oneof_index {
                let oi = oneof_idx as usize;
                if let Some(o) = oneofs.get_mut(oi) {
                    o.field_indices.push(i16);
                }
            }
            field_by_number.push((fd.number, i16));
            // Index both the proto name and the JSON name so a single
            // `field_by_name` resolves either — JSON parsers must accept
            // both per the proto3 JSON spec, and CEL evaluators look up by
            // the proto name.
            field_by_name.push((fd.name.clone(), i16));
            if fd.json_name != fd.name {
                field_by_name.push((fd.json_name.clone(), i16));
            }
            fields.push(fd);
        }
        field_by_number.sort_unstable_by_key(|&(n, _)| n);
        // Equal names can occur where JSON-name conflicts are allowed
        // (proto2, or `deprecated_legacy_json_field_conflicts`). Order them so
        // the first entry is the one `field_by_name` returns: a field's own
        // proto name before another field's JSON name, then the earlier
        // declared field. `field_by_json_key` picks among the equal entries
        // itself.
        field_by_name.sort_unstable_by(|(a, ai), (b, bi)| {
            let is_json_name = |name: &String, i: u16| fields[i as usize].name != *name;
            a.cmp(b)
                .then_with(|| is_json_name(a, *ai).cmp(&is_json_name(b, *bi)))
                .then_with(|| ai.cmp(bi))
        });

        for oneof in &oneofs {
            if oneof.field_indices.is_empty() {
                return Err(PoolError::EmptyOneof {
                    oneof: format!("{fqn}.{}", oneof.name),
                });
            }
            if oneof
                .field_indices
                .windows(2)
                .any(|pair| pair[1] - pair[0] != 1)
            {
                return Err(PoolError::NonconsecutiveOneofFields {
                    oneof: format!("{fqn}.{}", oneof.name),
                });
            }
        }

        // Validate and mark synthetic oneofs (proto3 optional). Per protobuf
        // semantics, a proto3 optional field must be the only member of its
        // oneof.
        for o in &mut oneofs {
            let Some(&field_idx) = o
                .field_indices
                .iter()
                .find(|&&field_idx| msg.field[field_idx as usize].proto3_optional == Some(true))
            else {
                continue;
            };
            if o.field_indices.len() != 1 {
                return Err(PoolError::Proto3OptionalOneofHasMultipleMembers {
                    field: format!(
                        "{fqn}.{}",
                        msg.field[field_idx as usize].name.as_deref().unwrap_or("")
                    ),
                    oneof: format!("{fqn}.{}", o.name),
                    member_count: o.field_indices.len(),
                });
            }
            o.synthetic = true;
        }
        // Synthetic oneofs are descriptor-only compatibility entries and
        // must follow every real oneof in declaration order.
        let mut saw_synthetic_oneof = false;
        for oneof in &oneofs {
            if oneof.synthetic {
                saw_synthetic_oneof = true;
            } else if saw_synthetic_oneof {
                return Err(PoolError::RealOneofAfterSyntheticOneof {
                    message: fqn.clone(),
                    oneof: format!("{fqn}.{}", oneof.name),
                });
            }
        }

        // protoc reads an unset bound as 0 and then requires `0 < start < end`,
        // so a negative, zero, missing, empty or reversed range is one error.
        let mut extension_ranges: Vec<(u32, u32)> = Vec::with_capacity(msg.extension_range.len());
        for r in &msg.extension_range {
            let bounds = match (
                u32::try_from(r.start.unwrap_or(0)),
                u32::try_from(r.end.unwrap_or(0)),
            ) {
                (Ok(start), Ok(end)) if start > 0 && start < end => Some((start, end)),
                _ => None,
            };
            let Some((start, end)) = bounds else {
                return Err(PoolError::InvalidExtensionRange {
                    message: fqn.clone(),
                    start: r.start,
                    end: r.end,
                });
            };
            if end > buffa::encoding::MAX_FIELD_NUMBER + 1
                && !msg.options.message_set_wire_format.unwrap_or(false)
            {
                return Err(PoolError::ExtensionRangeEndTooLarge {
                    message: fqn.clone(),
                    start,
                    end,
                });
            }
            if reserved_ranges.overlaps(start, end) {
                return Err(PoolError::ReservedExtensionRange {
                    message: fqn.clone(),
                    start,
                    end,
                });
            }
            // Ranges that span the implementation-reserved band are kept as
            // declared, as protoc and protobuf-go do (`descriptor.proto`'s own
            // `extensions 1000 to max;` spans it). An extension *numbered* in
            // the band is rejected in `link_field` before any range check.
            extension_ranges.push((start, end));
        }

        // Overlap is independent of declaration order, so check a copy sorted
        // by start: after sorting, any overlap shows up between a range and
        // the furthest-reaching range before it. The declaration index rides
        // along so the error names the later-declared range first, as protoc
        // does. (`extension_ranges` itself stays in declaration order.)
        let mut by_start: Vec<(u32, u32, usize)> = extension_ranges
            .iter()
            .enumerate()
            .map(|(i, &(start, end))| (start, end, i))
            .collect();
        by_start.sort_unstable();
        let mut reach: Option<(u32, u32, usize)> = None;
        for &(start, end, i) in &by_start {
            if let Some((prev_start, prev_end, j)) = reach {
                if start < prev_end {
                    let (later, earlier) = if i > j {
                        ((start, end), (prev_start, prev_end))
                    } else {
                        ((prev_start, prev_end), (start, end))
                    };
                    return Err(PoolError::OverlappingExtensionRange {
                        message: fqn,
                        start: later.0,
                        end: later.1,
                        other_start: earlier.0,
                        other_end: earlier.1,
                    });
                }
            }
            if reach.map_or(true, |(_, prev_end, _)| end > prev_end) {
                reach = Some((start, end, i));
            }
        }

        // A declared field may not sit inside one of the message's own
        // extension ranges (protoc: "Extension range $0 to $1 includes field
        // $2"). Index the ranges once so the check is a binary search per
        // field rather than a scan of every range.
        let extension_lookup = ReservedRanges::from_half_open(
            extension_ranges
                .iter()
                .map(|&(start, end)| (i64::from(start), i64::from(end))),
        );
        if let Some(fd) = fields
            .iter()
            .find(|fd| extension_lookup.contains(fd.number))
        {
            return Err(PoolError::FieldNumberInExtensionRange {
                message: fqn,
                name: fd.name.clone(),
                number: fd.number,
            });
        }

        // Replace the placeholder. Pass 1 registered messages depth-first
        // (this message before its nested messages), and pass 2 walks in the
        // same order, so `next_index` is exactly this message's slot.
        //
        // This invariant is load-bearing for cross-reference correctness —
        // a desync would silently write a `MessageDescriptor` into the wrong
        // slot, corrupting every cross-reference in the pool. Assert it in
        // release builds: a panic on bad input is preferable to a pool that
        // returns wrong descriptors at runtime.
        assert_eq!(
            self.messages[next_index].full_name, fqn,
            "pass-1/pass-2 walk order desync (this is a bug in DescriptorPool)"
        );
        // Pass 1 cloned the options into the placeholder already.
        let options = self.messages[next_index].options.take();
        self.messages[next_index] = MessageDescriptor {
            full_name: fqn.clone(),
            fields,
            field_by_number,
            field_by_name,
            oneofs,
            extension_ranges,
            extension_ranges_by_start: by_start
                .into_iter()
                .map(|(start, end, _)| (start, end))
                .collect(),
            options,
        };
        let mut after = next_index + 1;

        // Recurse into nested messages. The nested message indices follow
        // this one in registration order.
        for nested in &msg.nested_type {
            after = self.link_message(&fqn, nested, &msg_features, after, scope)?;
        }
        // Link nested enums.
        for nested_enum in &msg.enum_type {
            self.link_enum(&fqn, nested_enum, &msg_features)?;
        }
        Ok(after)
    }

    fn link_enum(
        &mut self,
        parent_fqn: &str,
        e: &EnumDescriptorProto,
        parent_features: &ResolvedFeatures,
    ) -> Result<(), PoolError> {
        let name = e.name.as_deref().unwrap_or("");
        let fqn = if parent_fqn.is_empty() {
            name.to_string()
        } else {
            format!("{parent_fqn}.{name}")
        };
        let enum_features = features::resolve_child(parent_features, features::enum_features(e));
        if e.value.is_empty() {
            return Err(PoolError::EmptyEnum { enum_name: fqn });
        }
        if enum_features.enum_type == EnumType::Open {
            if let Some(first) = e.value.first() {
                let number = first.number.unwrap_or(0);
                if number != 0 {
                    return Err(PoolError::OpenEnumFirstValueNotZero {
                        enum_name: fqn.clone(),
                        name: first.name.clone().unwrap_or_default(),
                        number,
                    });
                }
            }
        }
        let idx = self.enum_index(&fqn).expect("enum registered in pass 1");
        let mut reserved_names = BTreeSet::new();
        for name in &e.reserved_name {
            if !reserved_names.insert(name.as_str()) {
                return Err(PoolError::DuplicateEnumReservedName {
                    enum_name: fqn.clone(),
                    name: name.clone(),
                });
            }
        }
        let reserved_ranges = ReservedRanges::for_enum(&fqn, &e.reserved_range)?;
        let allow_alias = e
            .options
            .as_option()
            .and_then(|options| options.allow_alias)
            .unwrap_or(false);
        let mut value_names = BTreeSet::new();
        let mut value_numbers = BTreeSet::new();
        let mut values = Vec::with_capacity(e.value.len());
        for v in &e.value {
            let value_name = v.name.clone().unwrap_or_default();
            if !value_names.insert(value_name.clone()) {
                return Err(PoolError::DuplicateEnumValueName {
                    enum_name: fqn.clone(),
                    name: value_name,
                });
            }
            if reserved_names.contains(value_name.as_str()) {
                return Err(PoolError::ReservedEnumValueName {
                    enum_name: fqn.clone(),
                    name: value_name,
                });
            }
            let number = v.number.unwrap_or(0);
            if reserved_ranges.contains(number) {
                return Err(PoolError::ReservedEnumValueNumber {
                    enum_name: fqn.clone(),
                    name: value_name,
                    number,
                });
            }
            // With allow_alias the set is never populated: protoc allows any
            // number to repeat then, and lookup keeps the first declaration.
            if !allow_alias && !value_numbers.insert(number) {
                return Err(PoolError::DuplicateEnumValueNumber {
                    enum_name: fqn.clone(),
                    name: value_name,
                    number,
                });
            }
            let value_fqn = if parent_fqn.is_empty() {
                value_name.clone()
            } else {
                format!("{parent_fqn}.{value_name}")
            };
            if matches!(self.symbols.get(&value_fqn), Some(SymbolKind::EnumValue)) {
                return Err(PoolError::DuplicateEnumValueName {
                    enum_name: fqn.clone(),
                    name: value_name,
                });
            }
            self.register_symbol(&value_fqn, SymbolKind::EnumValue)?;
            values.push(EnumValueDescriptor {
                name: value_name,
                number,
                options: clone_options(&v.options),
            });
        }
        self.enums[idx.0 as usize] = EnumDescriptor::new(
            fqn,
            values,
            enum_features.enum_type,
            clone_options(&e.options),
        );
        Ok(())
    }

    fn link_service(
        &mut self,
        parent_fqn: &str,
        svc: &ServiceDescriptorProto,
        scope: LinkScope<'_>,
    ) -> Result<(), PoolError> {
        let name = svc.name.as_deref().unwrap_or("");
        let fqn = if parent_fqn.is_empty() {
            name.to_string()
        } else {
            format!("{parent_fqn}.{name}")
        };
        let mut method_names = BTreeSet::new();
        let mut methods = Vec::with_capacity(svc.method.len());
        for m in &svc.method {
            let mname = m.name.as_deref().unwrap_or("").to_string();
            if !method_names.insert(mname.clone()) {
                return Err(PoolError::DuplicateMethodName {
                    service: fqn.clone(),
                    name: mname,
                });
            }
            let method_fqn = format!("{fqn}.{}", m.name.as_deref().unwrap_or(""));
            self.register_symbol(&method_fqn, SymbolKind::Method)?;
            let input = self.resolve_message_type_name(
                m.input_type.as_deref(),
                &method_fqn,
                MessageTypeRole::MethodInput,
                scope,
            )?;
            let output = self.resolve_message_type_name(
                m.output_type.as_deref(),
                &method_fqn,
                MessageTypeRole::MethodOutput,
                scope,
            )?;
            methods.push(MethodDescriptor {
                name: mname,
                input,
                output,
                client_streaming: m.client_streaming.unwrap_or(false),
                server_streaming: m.server_streaming.unwrap_or(false),
                options: clone_options(&m.options),
            });
        }
        self.register_symbol(&fqn, SymbolKind::Service)?;
        let idx = ServiceIndex(
            u32::try_from(self.services.len()).expect("pool service count fits in u32"),
        );
        self.service_by_name.insert(fqn.clone(), idx);
        self.services.push(ServiceDescriptor {
            full_name: fqn,
            methods,
            options: clone_options(&svc.options),
        });
        Ok(())
    }

    /// Link one extension declaration scoped under `scope_fqn` (the package
    /// for file-level extensions, the declaring message's FQN for nested
    /// ones).
    fn link_extension(
        &mut self,
        scope_fqn: &str,
        ext: &FieldDescriptorProto,
        parent_features: &ResolvedFeatures,
        scope: LinkScope<'_>,
    ) -> Result<(), PoolError> {
        let name = ext.name.as_deref().unwrap_or("");
        let fqn = if scope_fqn.is_empty() {
            name.to_string()
        } else {
            format!("{scope_fqn}.{name}")
        };
        self.register_symbol(&fqn, SymbolKind::Extension)?;
        let extendee = self.resolve_message_type_name(
            ext.extendee.as_deref(),
            &fqn,
            MessageTypeRole::ExtensionExtendee,
            scope,
        )?;
        // A proto3 file declares extensions only to define custom options.
        let extendee_name = &self.messages[extendee.0 as usize].full_name;
        if scope.proto3 && !is_proto3_extendee(extendee_name) {
            return Err(PoolError::Proto3ExtensionTargetNotOptions {
                field: fqn,
                extendee: extendee_name.clone(),
            });
        }
        // The field links exactly like a declared field. `containing_msg` is
        // `None` because an extension never links as a map field.
        let mut field = self.link_field(scope_fqn, ext, parent_features, None, scope)?;
        // An extension whose type is a map entry does not link. protoc accepts
        // one shape, a repeated extension of the entry's containing message
        // that is named for the entry, and treats it as a map field. The pool
        // has no map extension, and linking it as a list of entries would
        // leave the entry's own rules unchecked.
        if let FieldKind::Singular(SingularKind::Message(midx))
        | FieldKind::List(SingularKind::Message(midx)) = field.kind
        {
            let entry = self.message(midx);
            if entry
                .options()
                .is_some_and(|options| options.map_entry == Some(true))
            {
                return Err(PoolError::ExtensionWithMapEntryType {
                    field: fqn,
                    entry: entry.full_name().to_string(),
                });
            }
        }
        if scope.proto3 {
            self.check_proto3_closed_enum(&field, || fqn.clone())?;
        }
        // Extensions cannot be oneof members. A malformed FieldDescriptorProto
        // carrying `oneof_index` would otherwise make `set()` clear the
        // *extendee's* declared oneof members (the index would be interpreted
        // against the extendee's oneof table). Scrub rather than reject —
        // there is exactly one valid interpretation of an extension's oneof
        // membership, and it is "none".
        field.oneof_index = None;
        let extendee_message = &self.messages[extendee.0 as usize];
        if extendee_message
            .options()
            .is_some_and(|options| options.message_set_wire_format == Some(true))
            && (field.delimited
                || !matches!(field.kind, FieldKind::Singular(SingularKind::Message(_))))
        {
            return Err(PoolError::InvalidMessageSetExtension { field: fqn });
        }
        // Validate the number falls inside one of the extendee's declared
        // extension ranges.
        if !extendee_message.in_extension_range(field.number) {
            return Err(PoolError::InvalidFieldNumber {
                field: fqn,
                // `link_field` bounds the number to `MAX_FIELD_NUMBER`
                // (2^29 - 1), which fits `i32`; saturate defensively anyway.
                number: i32::try_from(field.number).unwrap_or(i32::MAX),
            });
        }
        // Two extensions claiming the same field number on the same message
        // is a conflict protoc rejects within one compilation unit but which
        // can arise when merging independently-compiled FileDescriptorSets.
        // Registering both would make one a phantom: resolvable by name but
        // never used by the wire or JSON codecs.
        if self
            .extension_by_extendee
            .contains_key(&(extendee, field.number))
        {
            return Err(PoolError::DuplicateExtensionNumber {
                extendee: self.messages[extendee.0 as usize].full_name.clone(),
                number: field.number,
            });
        }
        let json_key = format!("[{fqn}]");
        let idx = ExtensionIndex(
            u32::try_from(self.extensions.len()).expect("pool extension count fits in u32"),
        );
        self.extension_by_name.insert(fqn.clone(), idx);
        self.extension_by_extendee
            .insert((extendee, field.number), idx);
        self.extensions.push(ExtensionDescriptor {
            field,
            full_name: fqn,
            json_key,
            extendee,
        });
        Ok(())
    }

    /// Recursively link extensions declared inside `msg` and its nested
    /// messages. A nested extension's registration name is scoped under the
    /// declaring message: `pkg.Scope.ext_name`.
    fn link_nested_extensions(
        &mut self,
        parent_fqn: &str,
        msg: &DescriptorProto,
        parent_features: &ResolvedFeatures,
        scope: LinkScope<'_>,
    ) -> Result<(), PoolError> {
        let name = msg.name.as_deref().unwrap_or("");
        let fqn = if parent_fqn.is_empty() {
            name.to_string()
        } else {
            format!("{parent_fqn}.{name}")
        };
        let msg_features =
            features::resolve_child(parent_features, features::message_features(msg));
        for ext in &msg.extension {
            self.link_extension(&fqn, ext, &msg_features, scope)?;
        }
        for nested in &msg.nested_type {
            self.link_nested_extensions(&fqn, nested, &msg_features, scope)?;
        }
        Ok(())
    }

    /// Look `type_name` up as protoc does. A leading dot marks a
    /// fully-qualified name. Any other name is relative to `referrer`, the
    /// full name of the field, extension or method that holds it: each
    /// enclosing scope is tried, innermost first, then the name on its own.
    /// A compound name `A.B` stops at the innermost scope that has a type `A`.
    /// A definition in a file `scope` cannot see is passed over for a visible
    /// one further out, and is returned only when none matches, so that the
    /// caller reports it as not imported.
    ///
    /// protoc also stops a compound name at a package or service `A`. Here the
    /// search goes on, so a name that protoc rejects there can still link.
    ///
    /// Without import visibility, every name is fully qualified.
    fn lookup_type_name(
        &self,
        type_name: &str,
        referrer: &str,
        scope: LinkScope<'_>,
    ) -> Option<Definition> {
        let full_name = type_name.strip_prefix('.').unwrap_or(type_name);
        if type_name.starts_with('.') || scope.visible.is_none() {
            return self.by_name.get(full_name).copied();
        }
        let first = type_name.split('.').next().unwrap_or(type_name);
        let mut hidden = None;
        let mut enclosing = referrer;
        let mut name = String::new();
        while let Some((outer, _)) = enclosing.rsplit_once('.') {
            enclosing = outer;
            // No type has a longer name. The referrer's can be longer, because a
            // field's name has no limit.
            if outer.len() + first.len() >= MAX_SYMBOL_LEN {
                continue;
            }
            name.clear();
            name.extend([outer, ".", type_name]);
            if let Some(&def) = self.by_name.get(&name) {
                if self.is_visible(scope, def) {
                    return Some(def);
                }
                hidden.get_or_insert(def);
            } else if first.len() < type_name.len() {
                name.truncate(outer.len() + 1 + first.len());
                if matches!(self.by_name.get(&name), Some(&def) if self.is_visible(scope, def)) {
                    return hidden;
                }
            }
        }
        match self.by_name.get(type_name).copied() {
            Some(def) if self.is_visible(scope, def) => Some(def),
            found => hidden.or(found),
        }
    }

    /// Whether `scope` may reference `def`.
    fn is_visible(&self, scope: LinkScope<'_>, def: Definition) -> bool {
        let def_file = match def {
            Definition::Message(midx) => self.message_file[midx.0 as usize],
            Definition::Enum(eidx) => self.enum_file[eidx.0 as usize],
        };
        match scope.visible {
            Some(visible) => visible.contains(def_file),
            None => true,
        }
    }

    /// Resolve a method's `input_type`/`output_type`, or an extension's
    /// `extendee`, to a [`MessageIndex`].
    fn resolve_message_type_name(
        &self,
        type_name: Option<&str>,
        owner_fqn: &str,
        role: MessageTypeRole,
        scope: LinkScope<'_>,
    ) -> Result<MessageIndex, PoolError> {
        let tn = type_name.ok_or_else(|| match role {
            MessageTypeRole::ExtensionExtendee => PoolError::MissingExtendee {
                extension: owner_fqn.to_string(),
            },
            MessageTypeRole::MethodInput => PoolError::MissingMethodInputType {
                method: owner_fqn.to_string(),
            },
            MessageTypeRole::MethodOutput => PoolError::MissingMethodOutputType {
                method: owner_fqn.to_string(),
            },
        })?;
        match self.lookup_type_name(tn, owner_fqn, scope) {
            Some(Definition::Message(midx)) => {
                self.check_visible(scope, self.message_file[midx.0 as usize], tn, owner_fqn)?;
                Ok(midx)
            }
            Some(Definition::Enum(_)) => Err(PoolError::WrongTypeKind {
                type_name: tn.to_string(),
                field: owner_fqn.to_string(),
            }),
            None => Err(PoolError::UnresolvedTypeName {
                type_name: tn.to_string(),
                field: owner_fqn.to_string(),
            }),
        }
    }

    fn link_field(
        &self,
        msg_fqn: &str,
        f: &FieldDescriptorProto,
        parent_features: &ResolvedFeatures,
        containing_msg: Option<&DescriptorProto>,
        scope: LinkScope<'_>,
    ) -> Result<FieldDescriptor, PoolError> {
        let name = f.name.clone().unwrap_or_default();
        let field_fqn = if msg_fqn.is_empty() {
            name.clone()
        } else {
            format!("{msg_fqn}.{name}")
        };
        let resolved = features::resolve_child(parent_features, features::field_features(f));

        let label = f.label.unwrap_or_default();
        if f.proto3_optional == Some(true) {
            if !scope.proto3 {
                return Err(PoolError::Proto3OptionalOutsideProto3 { field: field_fqn });
            }
            if label != Label::LABEL_OPTIONAL {
                return Err(PoolError::InvalidProto3OptionalCardinality { field: field_fqn });
            }
            // protoc emits proto3_optional on proto3 option extensions too,
            // even though extensions cannot belong to a oneof.
            if containing_msg.is_some() && f.oneof_index.is_none() {
                return Err(PoolError::Proto3OptionalWithoutOneof { field: field_fqn });
            }
        }
        if containing_msg.is_some() && f.oneof_index.is_some() && label != Label::LABEL_OPTIONAL {
            return Err(PoolError::InvalidOneofCardinality { field: field_fqn });
        }
        let is_repeated = label == Label::LABEL_REPEATED;
        if label == Label::LABEL_REQUIRED && !scope.allows_required_labels {
            return Err(PoolError::RequiredLabelOutsideProto2 { field: field_fqn });
        }
        let is_extension = containing_msg.is_none();
        if is_extension
            && (label == Label::LABEL_REQUIRED
                || resolved.field_presence == FieldPresence::LegacyRequired)
        {
            return Err(PoolError::RequiredExtension { field: field_fqn });
        }
        if is_repeated && f.default_value.is_some() {
            return Err(PoolError::RepeatedFieldWithDefault { field: field_fqn });
        }

        // Resolve the singular kind (element type).
        let element = self.resolve_singular(f.r#type, f.type_name.as_deref(), &field_fqn, scope)?;
        if matches!(element, SingularKind::Message(_)) && f.default_value.is_some() {
            return Err(PoolError::MessageFieldWithDefault { field: field_fqn });
        }
        // After the two rules above, so that a repeated or message field
        // reports the rule that holds in every syntax.
        if scope.proto3 && f.default_value.is_some() {
            return Err(PoolError::Proto3FieldWithDefault { field: field_fqn });
        }
        if scope.proto3 && f.r#type == Some(ProtoType::TYPE_GROUP) {
            return Err(PoolError::GroupFieldInProto3 { field: field_fqn });
        }
        if scope.editions
            && f.r#type == Some(ProtoType::TYPE_GROUP)
            && resolved.message_encoding != MessageEncoding::Delimited
        {
            return Err(PoolError::GroupFieldInEditions { field: field_fqn });
        }

        // Detect map fields: repeated + message type + the message is a
        // map_entry nested in this message and named for this field.
        // `containing_msg` is `None` for extensions, which never link as map
        // fields — the lookup is skipped entirely.
        let map_entry = match element {
            SingularKind::Message(midx) => {
                let entry = containing_msg.and_then(|m| self.find_map_entry(msg_fqn, m, f, midx));
                // As in protoc, a map entry can be the type of its own map
                // field only, which is the field `find_map_entry` accepts.
                // `link_extension` rejects an extension whose type is one.
                let message = self.message(midx);
                if entry.is_none()
                    && containing_msg.is_some()
                    && message
                        .options()
                        .is_some_and(|options| options.map_entry == Some(true))
                {
                    return Err(PoolError::InvalidMapEntryUse {
                        field: field_fqn,
                        entry: message.full_name().to_string(),
                        expected_entry: format!("{msg_fqn}.{}", map_entry_name(&name)),
                    });
                }
                entry
            }
            _ => None,
        };
        let (kind, enum_type) = if is_repeated {
            if let SingularKind::Message(_) = element {
                if let Some(entry) = map_entry {
                    let (key_ty, value_kind) = self.resolve_map_entry(entry, &field_fqn, scope)?;
                    let enum_type = entry
                        .field
                        .iter()
                        .find(|field| field.number == Some(2))
                        .and_then(|field| self.resolve_field_enum_type(field, value_kind));
                    // Map entry messages are synthetic — they're not real
                    // pool members for reflection purposes, but we leave
                    // them registered (consumers can ignore them).
                    (
                        FieldKind::Map {
                            key: key_ty,
                            value: value_kind,
                        },
                        enum_type,
                    )
                } else {
                    (FieldKind::List(element), None)
                }
            } else {
                (
                    FieldKind::List(element),
                    self.resolve_field_enum_type(f, element),
                )
            }
        } else {
            (
                FieldKind::Singular(element),
                self.resolve_field_enum_type(f, element),
            )
        };

        // Resolve presence.
        let presence = if is_repeated {
            // Repeated/map fields have no presence.
            FieldPresence::Implicit
        } else if label == Label::LABEL_REQUIRED
            || resolved.field_presence == FieldPresence::LegacyRequired
        {
            // A proto2 `required` label or an editions `LEGACY_REQUIRED`
            // feature makes any singular field required, message fields
            // included, so this arm runs before the message arm below.
            FieldPresence::LegacyRequired
        } else if is_extension {
            // A singular extension has presence whatever the file's
            // features resolve to (protoc `FieldDescriptor::has_presence`),
            // so a proto3 or implicit-presence editions file does not make
            // its extensions implicit.
            FieldPresence::Explicit
        } else if f.proto3_optional == Some(true) || f.oneof_index.is_some() {
            // proto3 `optional` and any oneof member always have explicit
            // presence regardless of edition features. A oneof field set
            // to its type's default value is still "present" — the oneof
            // discriminant carries that information on the wire.
            FieldPresence::Explicit
        } else if matches!(element, SingularKind::Message(_))
            && !matches!(kind, FieldKind::Map { .. })
        {
            // Singular message fields always have explicit presence (you can
            // distinguish absent from default).
            FieldPresence::Explicit
        } else {
            resolved.field_presence
        };
        if !is_repeated && presence == FieldPresence::Implicit && f.default_value.is_some() {
            return Err(PoolError::ImplicitPresenceFieldWithDefault { field: field_fqn });
        }

        // Parse the declared default against the resolved kind, now that
        // every rule about whether a default may appear on this field has
        // passed (not repeated, not a message field, not proto3, not
        // implicit presence). protoc and protobuf-go both reject a default
        // that does not parse for the field's type; before this the string
        // was never read beyond `is_some` checks. An enum default is only
        // the value's name here; resolving it waits for
        // `resolve_enum_defaults`, once every enum in the set has linked.
        let default_value = match (&f.default_value, element) {
            (Some(raw), SingularKind::Scalar(ty)) => {
                Some(parse_scalar_default(&field_fqn, ty, raw)?)
            }
            _ => None,
        };

        // Resolve packed encoding.
        // Per the spec, only repeated scalar/enum fields are packable.
        let packable = matches!(
            kind,
            FieldKind::List(SingularKind::Scalar(s)) if !matches!(s, ScalarType::String | ScalarType::Bytes)
        ) || matches!(kind, FieldKind::List(SingularKind::Enum(_)));
        let packed_option = f.options.as_option().and_then(|o| o.packed);
        if scope.editions && packed_option.is_some() {
            return Err(PoolError::PackedOptionInEditions { field: field_fqn });
        }
        if packed_option == Some(true) && !packable {
            return Err(PoolError::InvalidPackedOption { field: field_fqn });
        }
        let in_map_entry = containing_msg
            .and_then(|m| m.options.as_option())
            .and_then(|o| o.map_entry)
            == Some(true);
        // The feature is the editions spelling of the option. Only the
        // field's own setting counts: an inherited one applies to the fields
        // it fits.
        if let Some(encoding) =
            features::field_features(f).and_then(|fs| fs.repeated_field_encoding)
        {
            let applies =
                is_repeated && (packable || encoding != feature_set::RepeatedFieldEncoding::PACKED);
            if !applies && !in_map_entry {
                return Err(PoolError::InvalidRepeatedFieldEncoding { field: field_fqn });
            }
        }
        // protoc holds an editions field's own settings of the other
        // features to the same rule, with the same map entry exemption.
        if let Some(own) = features::field_features(f).filter(|_| scope.editions && !in_map_entry) {
            let is_message = matches!(element, SingularKind::Message(_));
            let is_map = matches!(kind, FieldKind::Map { .. });
            // A required extension was rejected above.
            if own.field_presence.is_some_and(|presence| {
                f.oneof_index.is_some()
                    || is_repeated
                    || is_extension
                    || (is_message && presence == feature_set::FieldPresence::IMPLICIT)
            }) {
                return Err(PoolError::InvalidFieldPresence { field: field_fqn });
            }
            let string_map = matches!(
                kind,
                FieldKind::Map {
                    key: ScalarType::String,
                    ..
                } | FieldKind::Map {
                    value: SingularKind::Scalar(ScalarType::String),
                    ..
                }
            );
            if own.utf8_validation.is_some()
                && f.r#type != Some(ProtoType::TYPE_STRING)
                && !string_map
            {
                return Err(PoolError::InvalidUtf8Validation { field: field_fqn });
            }
            if own.message_encoding.is_some() && (!is_message || is_map) {
                return Err(PoolError::InvalidMessageEncoding { field: field_fqn });
            }
        }
        let packed = if packable {
            // An explicit [packed = ...] option wins over feature resolution.
            match packed_option {
                Some(p) => p,
                None => resolved.repeated_field_encoding == RepeatedFieldEncoding::Packed,
            }
        } else {
            false
        };

        // Resolve delimited (group) encoding.
        // proto2: TYPE_GROUP is delimited; TYPE_MESSAGE is length-prefixed.
        // editions: message_encoding feature controls it.
        let delimited = if f.r#type == Some(ProtoType::TYPE_GROUP) {
            true
        } else if matches!(element, SingularKind::Message(_)) {
            resolved.message_encoding == MessageEncoding::Delimited
        } else {
            false
        };

        let oneof_index = f.oneof_index.and_then(|i| u16::try_from(i).ok());

        let json_name = f
            .json_name
            .clone()
            .unwrap_or_else(|| derive_json_name(&name));
        // protoc applies the bracket rule with its JSON name conflict checks,
        // which the message option turns off. The option is deprecated and
        // protoc still honours it.
        #[allow(deprecated)]
        let checks_json_name_form = containing_msg.is_some_and(|m| {
            !m.options
                .deprecated_legacy_json_field_conflicts
                .unwrap_or(false)
        });
        let looks_like_extension_key =
            checks_json_name_form && json_name.starts_with('[') && json_name.ends_with(']');
        let invalid_reason = if json_name.contains('\0') {
            Some(InvalidJsonNameReason::ContainsNul)
        } else if looks_like_extension_key {
            Some(InvalidJsonNameReason::ExtensionKey)
        } else {
            None
        };
        if let Some(reason) = invalid_reason {
            return Err(PoolError::InvalidJsonName {
                field: field_fqn,
                name: json_name,
                reason,
            });
        }

        // Validate the field number. The wire format reserves 0, and the
        // upper bound is `(1 << 29) - 1`. Spec-compliant `protoc` never emits
        // an invalid number, but the input is no longer trusted to come from
        // `protoc` once consumers feed network-loaded descriptors.
        let raw_number = f.number.unwrap_or(0);
        let number = u32::try_from(raw_number)
            .ok()
            .filter(|&n| (1..=buffa::encoding::MAX_FIELD_NUMBER).contains(&n))
            .ok_or_else(|| PoolError::InvalidFieldNumber {
                field: field_fqn.clone(),
                number: raw_number,
            })?;
        if (buffa::encoding::FIRST_RESERVED_FIELD_NUMBER
            ..=buffa::encoding::LAST_RESERVED_FIELD_NUMBER)
            .contains(&number)
        {
            return Err(PoolError::ReservedFieldNumber {
                field: field_fqn,
                number: raw_number,
            });
        }

        Ok(FieldDescriptor {
            name,
            json_name,
            number,
            kind,
            presence,
            packed,
            delimited,
            oneof_index,
            enum_type,
            options: clone_options(&f.options),
            default_value,
        })
    }

    fn resolve_field_enum_type(
        &self,
        field: &FieldDescriptorProto,
        kind: SingularKind,
    ) -> Option<EnumType> {
        let SingularKind::Enum(_) = kind else {
            return None;
        };
        let field_opens_enum = features::field_features(field).and_then(|fs| fs.enum_type)
            == Some(feature_set::EnumType::OPEN);
        field_opens_enum.then_some(EnumType::Open)
    }

    fn finalize_field_enum_types(&mut self, first_new_message: usize, first_new_extension: usize) {
        let enums = &self.enums;
        let resolve = |field: &mut FieldDescriptor| {
            if field.enum_type.is_some() {
                return;
            }
            let eidx = match field.kind {
                FieldKind::Singular(SingularKind::Enum(eidx))
                | FieldKind::List(SingularKind::Enum(eidx))
                | FieldKind::Map {
                    value: SingularKind::Enum(eidx),
                    ..
                } => eidx,
                _ => return,
            };
            field.enum_type = Some(enums[eidx.0 as usize].enum_type());
        };
        for message in &mut self.messages[first_new_message..] {
            for field in &mut message.fields {
                resolve(field);
            }
        }
        for extension in &mut self.extensions[first_new_extension..] {
            resolve(&mut extension.field);
        }
    }

    /// Checks the rules that relate a message field to the enum it names.
    ///
    /// The walk runs once every enum in the set is linked, because a field's
    /// enum may be declared later in its file or in a later file of the set,
    /// and once the new files are in `self.files`, because the proto3 rule
    /// reads the syntax of the file that declares the message.
    /// It visits the new messages in link order and each message's fields in
    /// declaration order, and returns the first violation.
    /// Resolves declared defaults on enum-typed fields, the one default
    /// kind `link_field` cannot finish: an enum's values are populated
    /// only when the enum itself links, which can be after the fields that
    /// name it (a file links its messages before its enums, and the enum
    /// can be declared in a later file of the set). Runs at the same point
    /// as [`check_linked_enum_fields`](Self::check_linked_enum_fields),
    /// with the batch's files in `self.files` so the declared names can be
    /// read back from the protos.
    fn resolve_enum_defaults(
        &mut self,
        first_new_message: usize,
        first_new_extension: usize,
        first_new_file: usize,
    ) -> Result<(), PoolError> {
        let mut declared = BTreeMap::new();
        collect_declared_defaults(&self.files[first_new_file..], &mut declared);
        if declared.is_empty() {
            return Ok(());
        }
        let enums = &self.enums;
        let resolve = |field: &mut FieldDescriptor, field_fqn: String| -> Result<(), PoolError> {
            let FieldKind::Singular(SingularKind::Enum(eidx)) = field.kind else {
                return Ok(());
            };
            let Some(proto) = declared.get(&field_fqn) else {
                return Ok(());
            };
            let raw = proto.default_value.as_deref().unwrap_or_default();
            let enumeration = &enums[eidx.0 as usize];
            match enumeration.value_by_name(raw) {
                Some(value) => {
                    field.default_value = Some(DefaultValue::EnumNumber(value.number));
                    Ok(())
                }
                None => Err(PoolError::InvalidDefaultValue {
                    field: field_fqn,
                    value: raw.to_string(),
                    reason: format!("enum {} has no value named {raw:?}", &enumeration.full_name),
                }),
            }
        };
        for message in &mut self.messages[first_new_message..] {
            let msg_fqn = message.full_name.clone();
            for field in &mut message.fields {
                let field_fqn = format!("{msg_fqn}.{}", field.name);
                resolve(field, field_fqn)?;
            }
        }
        for extension in &mut self.extensions[first_new_extension..] {
            let field_fqn = extension.full_name.clone();
            resolve(&mut extension.field, field_fqn)?;
        }
        Ok(())
    }

    fn check_linked_enum_fields(&self, first_new_message: usize) -> Result<(), PoolError> {
        let messages = &self.messages[first_new_message..];
        let files = &self.message_file[first_new_message..];
        for (message, &file) in messages.iter().zip(files) {
            let proto3 = is_proto3(&self.files[file]);
            for field in &message.fields {
                self.check_map_enum_first_value(message, field)?;
                if proto3 {
                    let full_name = || format!("{}.{}", message.full_name, field.name);
                    self.check_proto3_closed_enum(field, full_name)?;
                } else {
                    Self::check_implicit_presence_enum(message, field)?;
                }
            }
        }
        Ok(())
    }

    /// A map's enum value type must declare zero as its first value, in
    /// every syntax.
    fn check_map_enum_first_value(
        &self,
        message: &MessageDescriptor,
        field: &FieldDescriptor,
    ) -> Result<(), PoolError> {
        let FieldKind::Map {
            value: SingularKind::Enum(eidx),
            ..
        } = field.kind
        else {
            return Ok(());
        };
        let enumeration = &self.enums[eidx.0 as usize];
        if let Some(first) = enumeration.values.first().filter(|value| value.number != 0) {
            return Err(PoolError::MapEnumFirstValueNotZero {
                field: format!("{}.{}", message.full_name, field.name),
                enum_name: enumeration.full_name.clone(),
                number: first.number,
            });
        }
        Ok(())
    }

    /// A singular enum field with implicit presence must name an open enum.
    /// A map entry's `value` field is such a field when its presence is
    /// implicit, so the rule covers map values too. Repeated fields and
    /// oneof members do not have implicit presence and pass. The walk applies
    /// this rule to proto2 and editions files; a proto3 file is held to
    /// `check_proto3_closed_enum`, which rejects every field this rule
    /// would.
    fn check_implicit_presence_enum(
        message: &MessageDescriptor,
        field: &FieldDescriptor,
    ) -> Result<(), PoolError> {
        if matches!(field.kind, FieldKind::Singular(SingularKind::Enum(_)))
            && field.presence == FieldPresence::Implicit
            && field.enum_type == Some(EnumType::Closed)
        {
            return Err(PoolError::ImplicitPresenceClosedEnum {
                field: format!("{}.{}", message.full_name, field.name),
            });
        }
        Ok(())
    }

    /// A field of a proto3 message, or an extension declared in a proto3
    /// file, must name an open enum. `full_name` gives the name to report.
    ///
    /// A map field passes: the walk also visits its entry message, whose
    /// `value` field names the enum. `link_extension` calls this before
    /// `finalize_field_enum_types` has run, when `field.enum_type` holds
    /// only a field-level override, so an unset value falls back to the
    /// enum's own type.
    fn check_proto3_closed_enum(
        &self,
        field: &FieldDescriptor,
        full_name: impl FnOnce() -> String,
    ) -> Result<(), PoolError> {
        let (FieldKind::Singular(SingularKind::Enum(eidx))
        | FieldKind::List(SingularKind::Enum(eidx))) = field.kind
        else {
            return Ok(());
        };
        let enumeration = &self.enums[eidx.0 as usize];
        let enum_type = field.enum_type.unwrap_or_else(|| enumeration.enum_type());
        if enum_type == EnumType::Closed {
            return Err(PoolError::Proto3ClosedEnumField {
                field: full_name(),
                enum_name: enumeration.full_name.clone(),
            });
        }
        Ok(())
    }

    fn resolve_singular(
        &self,
        ty: Option<ProtoType>,
        type_name: Option<&str>,
        field_fqn: &str,
        scope: LinkScope<'_>,
    ) -> Result<SingularKind, PoolError> {
        // Beside a scalar or unset `type`, an empty `type_name` counts as
        // absent.
        let named = type_name.filter(|tn| !tn.is_empty());
        if let Some(scalar) = ScalarType::from_proto(ty.unwrap_or_default()) {
            match (ty, named) {
                // An explicit scalar `type` cannot also name a type.
                (Some(_), Some(type_name)) => {
                    return Err(PoolError::UnexpectedTypeName {
                        field: field_fqn.to_string(),
                        type_name: type_name.to_string(),
                    });
                }
                // No `type`: the symbol that `type_name` resolves to decides
                // between message and enum below, as it does in protoc and
                // protobuf-go.
                (None, Some(_)) => {}
                (_, None) => return Ok(SingularKind::Scalar(scalar)),
            }
        }
        // ENUM, MESSAGE, GROUP, or a kind to infer — resolve type_name.
        let tn = type_name.ok_or_else(|| PoolError::MissingTypeName {
            field: field_fqn.to_string(),
        })?;
        match self.lookup_type_name(tn, field_fqn, scope) {
            Some(Definition::Message(midx))
                if matches!(
                    ty,
                    None | Some(ProtoType::TYPE_MESSAGE | ProtoType::TYPE_GROUP)
                ) =>
            {
                self.check_visible(scope, self.message_file[midx.0 as usize], tn, field_fqn)?;
                Ok(SingularKind::Message(midx))
            }
            Some(Definition::Enum(eidx)) if matches!(ty, None | Some(ProtoType::TYPE_ENUM)) => {
                self.check_visible(scope, self.enum_file[eidx.0 as usize], tn, field_fqn)?;
                Ok(SingularKind::Enum(eidx))
            }
            Some(_) => Err(PoolError::WrongTypeKind {
                type_name: tn.to_string(),
                field: field_fqn.to_string(),
            }),
            None => Err(PoolError::UnresolvedTypeName {
                type_name: tn.to_string(),
                field: field_fqn.to_string(),
            }),
        }
    }

    /// Find the nested map-entry message for a repeated message field.
    fn find_map_entry<'a>(
        &self,
        msg_fqn: &str,
        containing: &'a DescriptorProto,
        f: &FieldDescriptorProto,
        element: MessageIndex,
    ) -> Option<&'a DescriptorProto> {
        if f.label.unwrap_or_default() != Label::LABEL_REPEATED {
            return None;
        }
        // The caller has resolved the element to a message, so an unset `type`
        // was inferred as one. A group is never a map.
        if f.r#type.is_some_and(|ty| ty != ProtoType::TYPE_MESSAGE) {
            return None;
        }
        // Map entry messages are nested inside the containing message and
        // have name `<FieldName>Entry`. Match the resolved full name so an
        // unrelated message with the same short name remains a list element.
        let entry_name = self
            .message(element)
            .full_name()
            .strip_prefix(msg_fqn)?
            .strip_prefix('.')?;
        if entry_name != map_entry_name(f.name.as_deref().unwrap_or_default()) {
            return None;
        }
        let entry = containing
            .nested_type
            .iter()
            .find(|n| n.name.as_deref() == Some(entry_name))?;
        if entry.options.as_option().and_then(|o| o.map_entry) == Some(true) {
            Some(entry)
        } else {
            None
        }
    }

    fn resolve_map_entry(
        &self,
        entry: &DescriptorProto,
        field_fqn: &str,
        scope: LinkScope<'_>,
    ) -> Result<(ScalarType, SingularKind), PoolError> {
        if !entry.extension.is_empty()
            || !entry.extension_range.is_empty()
            || !entry.nested_type.is_empty()
            || !entry.enum_type.is_empty()
        {
            return Err(PoolError::MalformedMapEntry {
                message: field_fqn.to_string(),
            });
        }
        // The key is the first field and the value the second, as protoc
        // writes them and as it reads them back.
        let [kf, vf] = entry.field.as_slice() else {
            return Err(PoolError::MalformedMapEntry {
                message: field_fqn.to_string(),
            });
        };
        if [("key", 1, kf), ("value", 2, vf)]
            .into_iter()
            .any(|(name, number, field)| {
                field.name.as_deref() != Some(name)
                    || field.number != Some(number)
                    || field.label.unwrap_or_default() != Label::LABEL_OPTIONAL
            })
        {
            return Err(PoolError::MalformedMapEntry {
                message: field_fqn.to_string(),
            });
        }
        let key_ty = ScalarType::from_proto(kf.r#type.unwrap_or_default()).ok_or_else(|| {
            PoolError::MalformedMapEntry {
                message: field_fqn.to_string(),
            }
        })?;
        if !key_ty.is_valid_map_key() {
            return Err(PoolError::MalformedMapEntry {
                message: field_fqn.to_string(),
            });
        }
        let value_kind =
            self.resolve_singular(vf.r#type, vf.type_name.as_deref(), field_fqn, scope)?;
        Ok((key_ty, value_kind))
    }
}

/// Parses a declared `default_value` string for a scalar field, the
/// validation protoc applies when building a descriptor ("Couldn't parse
/// default value") and protobuf-go applies in `desc_resolve` ("has
/// invalid default"). Enum defaults are value names, not literals, and
/// resolve separately once the enum has linked
/// (`DescriptorPool::resolve_enum_defaults`).
fn parse_scalar_default(
    field_fqn: &str,
    ty: ScalarType,
    raw: &str,
) -> Result<DefaultValue, PoolError> {
    let invalid = |reason: String| PoolError::InvalidDefaultValue {
        field: field_fqn.to_string(),
        value: raw.to_string(),
        reason,
    };
    match ty {
        ScalarType::Bool => match raw {
            "true" => Ok(DefaultValue::Bool(true)),
            "false" => Ok(DefaultValue::Bool(false)),
            _ => Err(invalid("expected \"true\" or \"false\"".into())),
        },
        ScalarType::Int32 | ScalarType::Sint32 | ScalarType::Sfixed32 => raw
            .parse::<i32>()
            .map(DefaultValue::I32)
            .map_err(|e| invalid(e.to_string())),
        ScalarType::Int64 | ScalarType::Sint64 | ScalarType::Sfixed64 => raw
            .parse::<i64>()
            .map(DefaultValue::I64)
            .map_err(|e| invalid(e.to_string())),
        ScalarType::Uint32 | ScalarType::Fixed32 => raw
            .parse::<u32>()
            .map(DefaultValue::U32)
            .map_err(|e| invalid(e.to_string())),
        ScalarType::Uint64 | ScalarType::Fixed64 => raw
            .parse::<u64>()
            .map(DefaultValue::U64)
            .map_err(|e| invalid(e.to_string())),
        ScalarType::Float => parse_float_default(raw)
            .map(DefaultValue::F32)
            .map_err(invalid),
        ScalarType::Double => parse_double_default(raw)
            .map(DefaultValue::F64)
            .map_err(invalid),
        ScalarType::String => Ok(DefaultValue::String(raw.to_string())),
        ScalarType::Bytes => unescape_c_escape(raw)
            .map(DefaultValue::Bytes)
            .map_err(invalid),
    }
}

/// Collects every field proto in `files` that declares a `default_value`,
/// keyed by the field's fully-qualified name (the name a link error for
/// the field would report). `DescriptorPool::resolve_enum_defaults`
/// resolves enum defaults against this map once the enums have linked;
/// scalar defaults are parsed during `link_field` and never look here.
fn collect_declared_defaults<'a>(
    files: &'a [FileDescriptorProto],
    map: &mut BTreeMap<String, &'a FieldDescriptorProto>,
) {
    for file in files {
        let pkg = file.package.as_deref().unwrap_or("");
        for ext in &file.extension {
            if ext.default_value.is_some() {
                let name = ext.name.as_deref().unwrap_or_default();
                let fqn = if pkg.is_empty() {
                    name.to_string()
                } else {
                    format!("{pkg}.{name}")
                };
                map.insert(fqn, ext);
            }
        }
        for msg in &file.message_type {
            collect_declared_defaults_in_message(pkg, msg, map);
        }
    }
}

fn collect_declared_defaults_in_message<'a>(
    parent_fqn: &str,
    msg: &'a DescriptorProto,
    map: &mut BTreeMap<String, &'a FieldDescriptorProto>,
) {
    let name = msg.name.as_deref().unwrap_or_default();
    let fqn = if parent_fqn.is_empty() {
        name.to_string()
    } else {
        format!("{parent_fqn}.{name}")
    };
    for field in msg.field.iter().chain(&msg.extension) {
        if field.default_value.is_some() {
            map.insert(
                format!("{fqn}.{}", field.name.as_deref().unwrap_or_default()),
                field,
            );
        }
    }
    for nested in &msg.nested_type {
        collect_declared_defaults_in_message(&fqn, nested, map);
    }
}

/// Parses a `float` default the way protoc does: the `inf`, `infinity`,
/// and `nan` spellings (with a sign on the infinities), else a decimal
/// literal in range for `f32`.
fn parse_float_default(raw: &str) -> Result<f32, String> {
    match raw {
        "inf" | "infinity" => Ok(f32::INFINITY),
        "-inf" | "-infinity" => Ok(f32::NEG_INFINITY),
        "nan" => Ok(f32::NAN),
        _ => raw.parse::<f32>().map_err(|e| e.to_string()),
    }
}

/// Parses a `double` default; see [`parse_float_default`].
fn parse_double_default(raw: &str) -> Result<f64, String> {
    match raw {
        "inf" | "infinity" => Ok(f64::INFINITY),
        "-inf" | "-infinity" => Ok(f64::NEG_INFINITY),
        "nan" => Ok(f64::NAN),
        _ => raw.parse::<f64>().map_err(|e| e.to_string()),
    }
}

/// Decodes a C-escaped bytes default, the escaping protoc applies to
/// `default_value` for bytes fields. Mirrors
/// `google::protobuf::UnescapeCEscapeString`: the simple escapes (`\a`,
/// `\b`, `\f`, `\n`, `\r`, `\t`, `\v`, `\\`, `\'`, `\"`, `\?`), up to three
/// octal digits whose value must fit in a byte, and `\x` followed by a run
/// of hex digits whose value must fit in a byte. Anything else is an error,
/// where protobuf's text-format parser would also fail.
fn unescape_c_escape(s: &str) -> Result<Vec<u8>, String> {
    let src = s.as_bytes();
    let mut dst = Vec::with_capacity(src.len());
    let mut p = 0;
    while p < src.len() {
        if src[p] != b'\\' {
            dst.push(src[p]);
            p += 1;
            continue;
        }
        p += 1;
        if p == src.len() {
            return Err("ends with a lone '\\'".into());
        }
        match src[p] {
            b'a' => dst.push(0x07),
            b'b' => dst.push(0x08),
            b'f' => dst.push(0x0C),
            b'n' => dst.push(0x0A),
            b'r' => dst.push(0x0D),
            b't' => dst.push(0x09),
            b'v' => dst.push(0x0B),
            b'\\' => dst.push(0x5C),
            b'?' => dst.push(0x3F),
            b'\'' => dst.push(0x27),
            b'"' => dst.push(0x22),
            b'0'..=b'7' => {
                let mut octal = 0u32;
                for _ in 0..3 {
                    if p < src.len() && matches!(src[p], b'0'..=b'7') {
                        octal = octal * 8 + u32::from(src[p] - b'0');
                        p += 1;
                    } else {
                        break;
                    }
                }
                if octal > 255 {
                    return Err(format!(
                        "octal escape \\{octal:o} is out of range (max \\377)"
                    ));
                }
                dst.push(octal as u8);
                continue;
            }
            b'x' | b'X' => {
                p += 1;
                if p == src.len() || !src[p].is_ascii_hexdigit() {
                    return Err("incomplete hex escape".into());
                }
                // protobuf consumes the whole run of hex digits and then
                // range-checks the value; saturate so a long run cannot
                // wrap before the check.
                let mut hex = 0u32;
                while p < src.len() {
                    let Some(digit) = char::from(src[p]).to_digit(16) else {
                        break;
                    };
                    hex = hex.saturating_mul(16).saturating_add(digit);
                    p += 1;
                }
                if hex > 255 {
                    return Err(format!("hex escape \\x{hex:x} is out of range (max \\xff)"));
                }
                dst.push(hex as u8);
                continue;
            }
            _ => return Err("invalid escape sequence".into()),
        }
        p += 1;
    }
    Ok(dst)
}

/// Derive the default JSON name for a proto field name (lowerCamelCase).
fn derive_json_name(proto_name: &str) -> String {
    let mut out = String::with_capacity(proto_name.len());
    let mut capitalize = false;
    for c in proto_name.chars() {
        if c == '_' {
            capitalize = true;
        } else if capitalize {
            out.extend(c.to_uppercase());
            capitalize = false;
        } else {
            out.push(c);
        }
    }
    out
}

/// Check that a file's `public_dependency` and `weak_dependency` entries name
/// positions in its own `dependency` list.
///
/// Both fields are `repeated int32` indices into `dependency`, so an index
/// that is negative or past the end names no import at all. protoc rejects
/// such a file with "Invalid public dependency index."; without this check a
/// hand-built or truncated `FileDescriptorSet` carrying one links silently.
fn validate_dependency_indices(file: &FileDescriptorProto) -> Result<(), PoolError> {
    let dependency_count = file.dependency.len();
    let out_of_range = |index: i32| match usize::try_from(index) {
        Ok(i) => i >= dependency_count,
        Err(_) => true,
    };
    for &index in &file.public_dependency {
        if out_of_range(index) {
            return Err(PoolError::InvalidPublicDependencyIndex {
                file: file.name.clone().unwrap_or_default(),
                index,
                dependency_count,
            });
        }
    }
    for &index in &file.weak_dependency {
        if out_of_range(index) {
            return Err(PoolError::InvalidWeakDependencyIndex {
                file: file.name.clone().unwrap_or_default(),
                index,
                dependency_count,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod dependency_index_tests {
    use super::{validate_dependency_indices, PoolError};
    use crate::generated::descriptor::FileDescriptorProto;

    fn file(public: &[i32], weak: &[i32], deps: &[&str]) -> FileDescriptorProto {
        FileDescriptorProto {
            name: Some("a.proto".into()),
            dependency: deps.iter().map(|d| (*d).to_string()).collect(),
            public_dependency: public.to_vec(),
            weak_dependency: weak.to_vec(),
            ..Default::default()
        }
    }

    #[test]
    fn accepts_indices_inside_the_dependency_list() {
        let f = file(&[0, 1], &[1], &["b.proto", "c.proto"]);
        assert!(validate_dependency_indices(&f).is_ok());
    }

    #[test]
    fn accepts_a_file_with_no_dependencies_and_no_indices() {
        assert!(validate_dependency_indices(&file(&[], &[], &[])).is_ok());
    }

    #[test]
    fn rejects_a_public_index_past_the_end() {
        let f = file(&[1], &[], &["b.proto"]);
        assert!(matches!(
            validate_dependency_indices(&f),
            Err(PoolError::InvalidPublicDependencyIndex {
                index: 1,
                dependency_count: 1,
                ..
            })
        ));
    }

    #[test]
    fn rejects_a_negative_public_index() {
        let f = file(&[-1], &[], &["b.proto"]);
        assert!(matches!(
            validate_dependency_indices(&f),
            Err(PoolError::InvalidPublicDependencyIndex { index: -1, .. })
        ));
    }

    #[test]
    fn rejects_a_weak_index_past_the_end() {
        let f = file(&[], &[3], &["b.proto"]);
        let err = validate_dependency_indices(&f).unwrap_err();
        assert!(matches!(
            err,
            PoolError::InvalidWeakDependencyIndex {
                index: 3,
                dependency_count: 1,
                ..
            }
        ));
        // The two Display arms differ only in the field name they print.
        assert_eq!(
            err.to_string(),
            "file a.proto weak_dependency index 3 is out of range (1 dependencies declared)"
        );
    }

    #[test]
    fn rejects_any_index_when_the_file_declares_no_dependencies() {
        let f = file(&[0], &[], &[]);
        assert!(matches!(
            validate_dependency_indices(&f),
            Err(PoolError::InvalidPublicDependencyIndex {
                index: 0,
                dependency_count: 0,
                ..
            })
        ));
    }
}

#[cfg(test)]
mod layout_tests {
    use alloc::sync::Arc;
    use core::mem::{align_of, size_of};
    use core::sync::atomic::AtomicUsize;

    use super::DescriptorPool;

    /// Same shape as std's private `ArcInner<T>`: `repr(C)`, strong and weak
    /// counts first, then the value. That layout is a std implementation
    /// detail, so this mirrors it rather than relying on it directly.
    #[repr(C)]
    struct ArcInnerShape {
        _strong: AtomicUsize,
        _weak: AtomicUsize,
        _data: DescriptorPool,
    }

    /// The alignment `DescriptorPool` is expected to carry on this target.
    /// Keep in step with the `cfg_attr`s on the struct.
    const EXPECTED_ALIGN: usize = if cfg!(target_arch = "aarch64") {
        128
    } else {
        64
    };

    /// The pool must start a full cache line after the `Arc` reference counts,
    /// so a count write never lands in a cache line the pool's readers use
    /// (#434). Fails if the `repr(align(..))` on `DescriptorPool` is dropped or
    /// weakened.
    #[test]
    fn pool_starts_a_cache_line_after_the_arc_counts() {
        assert!(align_of::<DescriptorPool>() >= EXPECTED_ALIGN);
        assert_eq!(
            size_of::<ArcInnerShape>(),
            EXPECTED_ALIGN + size_of::<DescriptorPool>()
        );
        let pool = Arc::new(DescriptorPool::default());
        assert_eq!(Arc::as_ptr(&pool) as usize % EXPECTED_ALIGN, 0);
    }
}

#[cfg(test)]
mod reserved_ranges_tests {
    use super::ReservedRanges;
    use crate::generated::descriptor::descriptor_proto::ReservedRange;

    fn ranges(spec: &[(Option<i32>, Option<i32>)]) -> ReservedRanges {
        let raw: Vec<ReservedRange> = spec
            .iter()
            .map(|&(start, end)| ReservedRange {
                start,
                end,
                ..Default::default()
            })
            .collect();
        ReservedRanges::for_message("t.M", &raw).expect("valid message reserved ranges")
    }

    #[test]
    fn coalesces_overlapping_and_adjacent_ranges_in_any_order() {
        // 9..12 and 12..15 are adjacent, 20..30 and 25..27 nest, 5..6 stands alone.
        let r = ReservedRanges::from_half_open(
            [(20, 30), (12, 15), (5, 6), (25, 27), (9, 12)].into_iter(),
        );
        assert_eq!(r.0, vec![(5, 6), (9, 15), (20, 30)]);
    }

    #[test]
    fn message_ranges_declared_out_of_order_are_indexed_sorted() {
        // Disjoint; 9..12 and 12..15 touch and coalesce.
        let r = ranges(&[
            (Some(20), Some(30)),
            (Some(12), Some(15)),
            (Some(5), Some(6)),
            (Some(9), Some(12)),
        ]);
        assert_eq!(r.0, vec![(5, 6), (9, 15), (20, 30)]);
        for reserved in [5, 9, 12, 14, 20, 29] {
            assert!(r.contains(reserved), "{reserved}");
        }
        for free in [4, 6, 8, 15, 19, 30] {
            assert!(!r.contains(free), "{free}");
        }
        assert!(r.overlaps(1, 6));
        assert!(r.overlaps(14, 20));
        assert!(!r.overlaps(6, 9));
        assert!(!r.overlaps(15, 20));
    }

    #[test]
    fn enum_ranges_declared_out_of_order_are_indexed_sorted() {
        use crate::generated::descriptor::enum_descriptor_proto::EnumReservedRange;
        // Disjoint and inclusive; `9 to 11` and `12 to 14` touch and coalesce.
        let raw: Vec<EnumReservedRange> = [(20, 29), (12, 14), (-5, -3), (9, 11)]
            .into_iter()
            .map(|(start, end)| EnumReservedRange {
                start: Some(start),
                end: Some(end),
                ..Default::default()
            })
            .collect();
        let r = ReservedRanges::for_enum("t.E", &raw).expect("valid enum reserved ranges");
        assert_eq!(r.0, vec![(-5, -2), (9, 15), (20, 30)]);
        for reserved in [-5, -3, 9, 11, 12, 14, 20, 29] {
            assert!(r.contains(reserved), "{reserved}");
        }
        for free in [-6, -2, 8, 15, 19, 30] {
            assert!(!r.contains(free), "{free}");
        }
    }

    #[test]
    fn message_ranges_follow_protoc_bounds_rules() {
        use super::PoolError;
        // protoc reads an unset bound as 0 and requires `0 < start < end`.
        for (start, end) in [
            (Some(1), None),
            (None, Some(4)),
            (None, None),
            (Some(7), Some(7)),
            (Some(8), Some(3)),
            (Some(0), Some(3)),
            (Some(-2), Some(3)),
        ] {
            let raw = [ReservedRange {
                start,
                end,
                ..Default::default()
            }];
            assert!(
                matches!(
                    ReservedRanges::for_message("t.M", &raw),
                    Err(PoolError::InvalidMessageReservedRange { start: s, end: e, .. }) if (s, e) == (start, end)
                ),
                "{start:?}..{end:?} should be rejected"
            );
        }
    }

    #[test]
    fn enum_ranges_read_unset_bounds_as_zero() {
        use super::PoolError;
        use crate::generated::descriptor::enum_descriptor_proto::EnumReservedRange;
        let range = |start, end| EnumReservedRange {
            start,
            end,
            ..Default::default()
        };
        // `reserved 0 to 8`, `reserved -3 to 0`, and `reserved 0` respectively.
        for (start, end, expected) in [
            (None, Some(8), (0, 9)),
            (Some(-3), None, (-3, 1)),
            (None, None, (0, 1)),
        ] {
            let r = ReservedRanges::for_enum("t.E", &[range(start, end)])
                .expect("unset enum bounds read as 0 and are valid");
            assert_eq!(r.0, vec![expected]);
        }
        assert!(matches!(
            ReservedRanges::for_enum("t.E", &[range(Some(5), Some(4))]),
            Err(PoolError::InvalidEnumReservedRange { .. })
        ));
    }

    #[test]
    fn enum_ranges_are_inclusive_and_may_be_negative() {
        use crate::generated::descriptor::enum_descriptor_proto::EnumReservedRange;
        let raw: Vec<EnumReservedRange> = [(-5, -3), (7, 9), (12, 12), (i32::MAX, i32::MAX)]
            .into_iter()
            .map(|(start, end)| EnumReservedRange {
                start: Some(start),
                end: Some(end),
                ..Default::default()
            })
            .collect();
        let r = ReservedRanges::for_enum("t.E", &raw).expect("valid enum reserved ranges");
        assert_eq!(
            r.0,
            vec![
                (-5, -2),
                (7, 10),
                (12, 13),
                (i64::from(i32::MAX), i64::from(i32::MAX) + 1)
            ]
        );
        assert!(r.contains(-5));
        assert!(r.contains(-3));
        assert!(!r.contains(-2));
        assert!(r.contains(9));
        assert!(!r.contains(10));
        assert!(r.contains(12));
        assert!(!r.contains(13));
        assert!(r.contains(i32::MAX));
    }

    #[test]
    fn contains_is_half_open() {
        let r = ranges(&[(Some(9), Some(12)), (Some(20), Some(30))]);
        assert!(!r.contains(8));
        assert!(r.contains(9));
        assert!(r.contains(11));
        assert!(!r.contains(12));
        assert!(!r.contains(19));
        assert!(r.contains(29));
        assert!(!r.contains(30));
    }

    #[test]
    fn overlaps_is_half_open_on_both_sides() {
        let r = ranges(&[(Some(9), Some(12)), (Some(20), Some(30))]);
        // Adjacent on either side: no overlap.
        assert!(!r.overlaps(5, 9));
        assert!(!r.overlaps(12, 20));
        assert!(!r.overlaps(30, 40));
        // One number in: overlap.
        assert!(r.overlaps(5, 10));
        assert!(r.overlaps(11, 20));
        assert!(r.overlaps(29, 40));
        // Enclosing and enclosed.
        assert!(r.overlaps(0, 100));
        assert!(r.overlaps(22, 23));
    }
}

#[cfg(test)]
mod name_lookup_tests {
    use super::{DescriptorPool, PoolError};
    use crate::generated::descriptor::descriptor_proto::ExtensionRange;
    use crate::generated::descriptor::field_descriptor_proto::{Label, Type};
    use crate::generated::descriptor::{
        DescriptorProto, EnumDescriptorProto, EnumValueDescriptorProto, FieldDescriptorProto,
        FileDescriptorProto, FileDescriptorSet, MethodDescriptorProto, ServiceDescriptorProto,
    };

    fn field(name: &str, number: i32, ty: Type, type_name: Option<&str>) -> FieldDescriptorProto {
        FieldDescriptorProto {
            name: Some(name.into()),
            number: Some(number),
            label: Some(Label::LABEL_OPTIONAL),
            r#type: Some(ty),
            type_name: type_name.map(Into::into),
            ..Default::default()
        }
    }

    fn message(name: &str, field: Vec<FieldDescriptorProto>) -> DescriptorProto {
        DescriptorProto {
            name: Some(name.into()),
            field,
            ..Default::default()
        }
    }

    fn enumeration(name: &str, values: &[&str]) -> EnumDescriptorProto {
        EnumDescriptorProto {
            name: Some(name.into()),
            value: (0..)
                .zip(values)
                .map(|(number, value)| EnumValueDescriptorProto {
                    name: Some((*value).into()),
                    number: Some(number),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    /// `a.proto` (package `lk`) holds one of each kind of named definition.
    /// `b.proto` (package `lk.sub`) reuses the short names under a package
    /// that extends `lk`, so a name that is a prefix of another is also a
    /// candidate key.
    fn files() -> Vec<FileDescriptorProto> {
        let mut outer = message("Outer", vec![field("id", 1, Type::TYPE_INT32, None)]);
        outer.nested_type.push(message("Inner", Vec::new()));
        outer
            .enum_type
            .push(enumeration("Kind", &["KIND_UNSPECIFIED"]));
        let mut ext_holder = message("Holder", Vec::new());
        ext_holder.extension_range.push(ExtensionRange {
            start: Some(100),
            end: Some(200),
            ..Default::default()
        });
        let a = FileDescriptorProto {
            name: Some("a.proto".into()),
            package: Some("lk".into()),
            syntax: Some("proto2".into()),
            message_type: vec![outer, ext_holder],
            enum_type: vec![enumeration("Color", &["RED", "GREEN"])],
            service: vec![ServiceDescriptorProto {
                name: Some("Svc".into()),
                method: vec![MethodDescriptorProto {
                    name: Some("Call".into()),
                    input_type: Some(".lk.Outer".into()),
                    output_type: Some(".lk.Outer".into()),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            extension: vec![FieldDescriptorProto {
                extendee: Some(".lk.Holder".into()),
                ..field("tag", 100, Type::TYPE_INT32, None)
            }],
            ..Default::default()
        };
        let b = FileDescriptorProto {
            name: Some("b.proto".into()),
            package: Some("lk.sub".into()),
            syntax: Some("proto3".into()),
            dependency: vec!["a.proto".into()],
            message_type: vec![message(
                "Outer",
                vec![field("parent", 1, Type::TYPE_MESSAGE, Some(".lk.Outer"))],
            )],
            ..Default::default()
        };
        vec![a, b]
    }

    fn pool() -> DescriptorPool {
        DescriptorPool::new(FileDescriptorSet {
            file: files(),
            ..Default::default()
        })
        .expect("the fixture links")
    }

    #[test]
    fn every_declared_name_resolves_to_its_own_definition() {
        let pool = pool();
        for (lookup, expected) in [
            ("lk.Outer", "lk.Outer"),
            (".lk.Outer", "lk.Outer"),
            ("lk.Outer.Inner", "lk.Outer.Inner"),
            ("lk.Holder", "lk.Holder"),
            ("lk.sub.Outer", "lk.sub.Outer"),
        ] {
            let msg = pool.message_by_name(lookup).expect(lookup);
            assert_eq!(msg.full_name, expected);
            let idx = pool.message_index(lookup).expect(lookup);
            assert_eq!(pool.message(idx).full_name, expected);
        }
        for (lookup, expected) in [("lk.Color", "lk.Color"), ("lk.Outer.Kind", "lk.Outer.Kind")] {
            assert_eq!(pool.enum_by_name(lookup).expect(lookup).full_name, expected);
            let idx = pool.enum_index(lookup).expect(lookup);
            assert_eq!(pool.enumeration(idx).full_name, expected);
        }
        assert_eq!(pool.service_by_name("lk.Svc").unwrap().full_name, "lk.Svc");
        assert_eq!(
            pool.extension_by_name("lk.tag").unwrap().full_name,
            "lk.tag"
        );
        assert!(pool.extension_index("lk.tag").is_some());
        for (name, file) in [("a.proto", "a.proto"), ("b.proto", "b.proto")] {
            assert_eq!(pool.file_by_name(name).unwrap().name.as_deref(), Some(file));
        }
        for (symbol, file) in [
            ("lk.Outer", "a.proto"),
            ("lk.Outer.Inner", "a.proto"),
            ("lk.Outer.Kind", "a.proto"),
            ("lk.Svc", "a.proto"),
            ("lk.Svc.Call", "a.proto"),
            ("lk.tag", "a.proto"),
            ("lk.sub.Outer", "b.proto"),
        ] {
            let found = pool.file_containing_symbol(symbol).expect(symbol);
            assert_eq!(found.name.as_deref(), Some(file), "{symbol}");
        }
    }

    #[test]
    fn near_misses_and_wrong_kinds_resolve_to_nothing() {
        let pool = pool();
        for name in [
            "",
            "lk",
            "lk.Out",
            "lk.Outer.",
            "lk.outer",
            "Outer",
            "lk.sub",
            "lk.Outer.Inner.id",
            "..lk.Outer",
        ] {
            assert!(pool.message_by_name(name).is_none(), "message {name:?}");
            assert!(pool.enum_by_name(name).is_none(), "enum {name:?}");
            assert!(pool.service_by_name(name).is_none(), "service {name:?}");
            assert!(pool.extension_by_name(name).is_none(), "extension {name:?}");
            assert!(
                pool.file_containing_symbol(name).is_none(),
                "symbol {name:?}"
            );
        }
        // A name that exists, asked for as the wrong kind.
        assert!(pool.message_by_name("lk.Color").is_none());
        assert!(pool.enum_by_name("lk.Outer").is_none());
        assert!(pool.service_by_name("lk.Outer").is_none());
        assert!(pool.extension_by_name("lk.Outer").is_none());
        assert!(pool.file_by_name("a").is_none());
        assert!(pool.file_by_name("lk.Outer").is_none());
    }

    #[test]
    fn an_import_error_names_both_files() {
        // `c.proto` uses `lk.sub.Outer` without importing `b.proto`. The
        // error names the files by looking their indices up in the
        // filename table, which must find the one entry for each index.
        let c = FileDescriptorProto {
            name: Some("c.proto".into()),
            package: Some("lk.other".into()),
            syntax: Some("proto3".into()),
            message_type: vec![message(
                "User",
                vec![field("outer", 1, Type::TYPE_MESSAGE, Some(".lk.sub.Outer"))],
            )],
            ..Default::default()
        };
        let mut file = files();
        file.push(c);
        let err = DescriptorPool::new(FileDescriptorSet {
            file,
            ..Default::default()
        })
        .unwrap_err();
        match err {
            PoolError::TypeNotImported {
                file, defined_in, ..
            } => {
                assert_eq!(file, "c.proto");
                assert_eq!(defined_in, "b.proto");
            }
            other => panic!("expected TypeNotImported, got {other:?}"),
        }
    }
}
