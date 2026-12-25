//! Linked descriptor types for runtime reflection.
//!
//! These are the processed, feature-resolved form of the raw
//! [`FileDescriptorProto`](crate::generated::descriptor::FileDescriptorProto)
//! tree.  Where the raw protos use string `type_name` references and
//! unresolved `FeatureSet` options, these types use pool indices
//! ([`MessageIndex`], [`EnumIndex`]) and pre-resolved edition features
//! ([`FieldPresence`](buffa::editions::FieldPresence), `packed`, `delimited`).
//!
//! [`FieldKind`] flattens protobuf's orthogonal type × label × map-entry axes
//! into a single discriminant that maps 1:1 to runtime representation — the
//! same approach protobuf-es takes with its `fieldKind` union.
//!
//! These types are constructed only by [`DescriptorPool`](crate::DescriptorPool)
//! from a `FileDescriptorSet` and are immutable thereafter.  Fields are
//! private — read them through accessor methods (`name()`, `kind()`,
//! `full_name()`, etc.) so the pool's internal representation can evolve
//! without breaking consumers.  Mutation through `&mut` is unsupported —
//! the pool hands out shared references only.
//!
//! Downstream crates can't fabricate a `MessageDescriptor` directly. Test
//! fixtures should compile a `.proto` to a `FileDescriptorSet` and load it
//! through `DescriptorPool::decode` — anything subtler skips the
//! feature-resolution and validation passes and would diverge from
//! production behavior.
//!
//! # Limits
//!
//! Field indices within a message are stored as `u16`, capping the number of
//! fields per message at 65 535.  `DescriptorPool` enforces this at
//! construction time.  Field *numbers* remain `u32` per the protobuf spec.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use crate::generated::descriptor::field_descriptor_proto::Type as ProtoType;
use crate::generated::descriptor::{
    EnumOptions, EnumValueOptions, FieldOptions, MessageOptions, MethodOptions, OneofOptions,
    ServiceOptions,
};
use buffa::editions::{EnumType, FieldPresence};

/// Index of a [`MessageDescriptor`] within its owning pool.
///
/// The `Ord` impl is an arbitrary but stable total order over one pool's
/// indices (so they can key ordered collections); it is **not** a documented
/// relationship to declaration or registration order. Comparing indices from
/// different pools is meaningless (the same cross-pool hazard as
/// `PartialEq`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MessageIndex(pub(crate) u32);

impl MessageIndex {
    /// The ordinal of this index within the pool that issued it.
    ///
    /// Dense in `0..pool.messages().len()`, and equal to this descriptor's
    /// position in [`DescriptorPool::messages`](crate::DescriptorPool::messages),
    /// so it can key a side table sized from that slice. An ordinal never
    /// changes: [`add_file_descriptor_set`](crate::DescriptorPool::add_file_descriptor_set)
    /// only appends, so a table sized earlier must grow but its existing
    /// slots stay valid. Meaningless against any other pool, including one
    /// built from the same schema with its files added in a different order:
    /// the same cross-pool hazard that applies to comparing indices.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Index of an [`EnumDescriptor`] within its owning pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EnumIndex(pub(crate) u32);

impl EnumIndex {
    /// The ordinal of this index within the pool that issued it.
    ///
    /// Dense in `0..pool.enums().len()`, and equal to this descriptor's
    /// position in [`DescriptorPool::enums`](crate::DescriptorPool::enums).
    /// Stable as files are added, like [`MessageIndex::index`], and equally
    /// meaningless against any other pool.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Protobuf scalar field types.
///
/// This is [`field_descriptor_proto::Type`](ProtoType) minus
/// `TYPE_MESSAGE`, `TYPE_GROUP`, and `TYPE_ENUM` — those get dedicated
/// [`SingularKind`] variants instead of being lumped in with scalars.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScalarType {
    Double,
    Float,
    Int64,
    Uint64,
    Int32,
    Fixed64,
    Fixed32,
    Bool,
    String,
    Bytes,
    Uint32,
    Sfixed32,
    Sfixed64,
    Sint32,
    Sint64,
}

impl ScalarType {
    /// Convert a raw proto `Type` to a `ScalarType`.
    ///
    /// Returns `None` for `TYPE_MESSAGE`, `TYPE_GROUP`, and `TYPE_ENUM`,
    /// which are not scalar.
    pub fn from_proto(ty: ProtoType) -> Option<Self> {
        Some(match ty {
            ProtoType::TYPE_DOUBLE => Self::Double,
            ProtoType::TYPE_FLOAT => Self::Float,
            ProtoType::TYPE_INT64 => Self::Int64,
            ProtoType::TYPE_UINT64 => Self::Uint64,
            ProtoType::TYPE_INT32 => Self::Int32,
            ProtoType::TYPE_FIXED64 => Self::Fixed64,
            ProtoType::TYPE_FIXED32 => Self::Fixed32,
            ProtoType::TYPE_BOOL => Self::Bool,
            ProtoType::TYPE_STRING => Self::String,
            ProtoType::TYPE_BYTES => Self::Bytes,
            ProtoType::TYPE_UINT32 => Self::Uint32,
            ProtoType::TYPE_SFIXED32 => Self::Sfixed32,
            ProtoType::TYPE_SFIXED64 => Self::Sfixed64,
            ProtoType::TYPE_SINT32 => Self::Sint32,
            ProtoType::TYPE_SINT64 => Self::Sint64,
            ProtoType::TYPE_MESSAGE | ProtoType::TYPE_GROUP | ProtoType::TYPE_ENUM => return None,
        })
    }

    /// Whether this scalar is valid as a protobuf map key.
    ///
    /// Per the protobuf spec: integral types, bool, and string. Not floats,
    /// not bytes.
    pub fn is_valid_map_key(self) -> bool {
        !matches!(self, Self::Double | Self::Float | Self::Bytes)
    }
}

/// The element kind of a singular field, list element, or map value.
///
/// Separating this from [`FieldKind`] makes `List(List(...))` and
/// `Map { value: Map {..} }` unrepresentable — protobuf does not allow
/// nested repeated or map-of-map.  It also keeps [`FieldKind`] `Copy`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SingularKind {
    /// A scalar value.
    Scalar(ScalarType),
    /// An enum value, referencing an enum in the pool.
    Enum(EnumIndex),
    /// A message value, referencing a message in the pool.
    Message(MessageIndex),
}

/// The kind of a protobuf field, flattening type × cardinality × map-entry.
///
/// This discriminant maps 1:1 to the field's runtime representation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FieldKind {
    /// A singular (non-repeated, non-map) field.
    Singular(SingularKind),
    /// A `repeated` field.
    List(SingularKind),
    /// A `map<K, V>` field.
    ///
    /// A message with `map_entry = true` is reachable through a field only
    /// as this variant: [`Singular`](Self::Singular) and [`List`](Self::List)
    /// never carry one, and an extension's kind is never `Map` (see
    /// [`PoolError::InvalidMapEntryUse`](crate::PoolError::InvalidMapEntryUse)
    /// and
    /// [`PoolError::ExtensionWithMapEntryType`](crate::PoolError::ExtensionWithMapEntryType)).
    Map {
        /// Key type. Always integral, bool, or string per the protobuf spec.
        key: ScalarType,
        /// Value kind.
        value: SingularKind,
    },
}

/// A field's declared default value, parsed from the `default_value` string
/// of its `FieldDescriptorProto` and validated against the field's type when
/// the pool links.
///
/// Only singular scalar and enum fields with explicit presence can declare
/// a default, so the variant set is the scalar arms of
/// [`Value`](crate::reflect::Value) (which needs the `reflect` feature):
/// message, repeated, and map fields have no representation here because a
/// default on one of them is a link error. An enum default is stored as its
/// number, the same representation `Value::EnumNumber` uses.
#[derive(Clone, Debug, PartialEq)]
pub enum DefaultValue {
    /// A `bool` default.
    Bool(bool),
    /// An `int32`, `sint32`, or `sfixed32` default.
    I32(i32),
    /// An `int64`, `sint64`, or `sfixed64` default.
    I64(i64),
    /// A `uint32` or `fixed32` default.
    U32(u32),
    /// A `uint64` or `fixed64` default.
    U64(u64),
    /// A `float` default.
    F32(f32),
    /// A `double` default.
    F64(f64),
    /// A `string` default, stored exactly as written (string defaults are
    /// not escaped in a descriptor).
    String(String),
    /// A `bytes` default, after C-escape decoding.
    Bytes(Vec<u8>),
    /// An enum default, as the number of the named value.
    EnumNumber(i32),
}

/// A linked, feature-resolved field descriptor.
///
/// Constructed only by [`DescriptorPool`](crate::DescriptorPool); not
/// constructible by downstream crates. The fields are accessed through
/// methods so the pool can change its internal representation without
/// breaking consumers.
#[derive(Clone, Debug)]
pub struct FieldDescriptor {
    pub(crate) name: String,
    pub(crate) json_name: String,
    pub(crate) number: u32,
    pub(crate) kind: FieldKind,
    pub(crate) presence: FieldPresence,
    pub(crate) packed: bool,
    pub(crate) delimited: bool,
    pub(crate) oneof_index: Option<u16>,
    pub(crate) enum_type: Option<EnumType>,
    /// Raw `FieldOptions`, boxed (`None` when the field declares none).
    pub(crate) options: Option<Box<FieldOptions>>,
    /// The declared default, parsed at link time (`None` when the field
    /// declares none, which is every field that may not declare one).
    pub(crate) default_value: Option<DefaultValue>,
}

impl FieldDescriptor {
    /// Proto field name (as written in the `.proto` file).
    #[inline]
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// JSON name — lowerCamelCase unless overridden by `[json_name = ...]`.
    #[inline]
    #[must_use]
    pub fn json_name(&self) -> &str {
        &self.json_name
    }

    /// Field number, in `[1, 2^29 - 1]`.
    #[inline]
    #[must_use]
    pub fn number(&self) -> u32 {
        self.number
    }

    /// Resolved kind (scalar/enum/message/list/map).
    #[inline]
    #[must_use]
    pub fn kind(&self) -> FieldKind {
        self.kind
    }

    /// Resolved presence discipline. For `List`/`Map` kinds this is always
    /// [`Implicit`](FieldPresence::Implicit) (repeated fields have no presence).
    #[inline]
    #[must_use]
    pub fn presence(&self) -> FieldPresence {
        self.presence
    }

    /// Whether a `List` of packable scalars uses packed wire encoding.
    /// Meaningless for non-list or non-packable kinds.
    #[inline]
    #[must_use]
    pub fn is_packed(&self) -> bool {
        self.packed
    }

    /// Whether a `Message` kind uses delimited (group-style) wire encoding.
    /// Meaningless for non-message kinds.
    #[inline]
    #[must_use]
    pub fn is_delimited(&self) -> bool {
        self.delimited
    }

    /// Index into the parent message's [`oneofs`](MessageDescriptor::oneofs),
    /// if this field belongs to a oneof (including proto3 synthetic oneofs
    /// for `optional`).
    #[inline]
    #[must_use]
    pub fn oneof_index(&self) -> Option<u16> {
        self.oneof_index
    }

    /// Effective openness for an enum-valued field, list, or map value:
    /// whether unknown numeric values are preserved ([`Open`](EnumType::Open))
    /// or treated as unknown fields ([`Closed`](EnumType::Closed)).
    ///
    /// Unlike [`EnumDescriptor::enum_type`], which reports the enum's own
    /// declared openness, this reflects buffa's field-scoped overrides
    /// (`open_enums_in`), so it is the value the decoders act on. Returns
    /// `None` for fields whose value is not an enum.
    #[inline]
    #[must_use]
    pub fn enum_type(&self) -> Option<EnumType> {
        self.enum_type
    }

    /// The raw `FieldOptions` for this field, if any were declared.
    ///
    /// Standard options (`deprecated`, etc.) read directly off the returned
    /// struct. **Custom options** — `[(my.pkg.opt) = ...]` — are extensions
    /// of `google.protobuf.FieldOptions`; they survive on the returned
    /// struct's unknown fields. To read one generically, register the
    /// option's defining proto (and `descriptor.proto`) in the same pool,
    /// then reflect over the options via
    /// [`DynamicMessage::from_options`](crate::reflect::DynamicMessage::from_options):
    ///
    /// ```no_run
    /// # #[cfg(feature = "reflect")] {
    /// # use std::sync::Arc;
    /// # use buffa_descriptor::{DescriptorPool, reflect::{DynamicMessage, ReflectMessage}};
    /// # fn demo(pool: Arc<DescriptorPool>, field: &buffa_descriptor::FieldDescriptor) -> Option<()> {
    /// let dyn_opts = DynamicMessage::from_options(Arc::clone(&pool), field.options()?)?;
    /// let ext = pool.extension_by_name("my.pkg.opt")?;
    /// let value = dyn_opts.get(ext.field());
    /// # let _ = value; Some(())
    /// # }
    /// # }
    /// ```
    #[inline]
    #[must_use]
    pub fn options(&self) -> Option<&FieldOptions> {
        self.options.as_deref()
    }

    /// The field's declared default value (`[default = ...]`), parsed and
    /// validated against the field's type when the pool linked.
    ///
    /// `Some` only for a singular scalar or enum field with explicit
    /// presence that declares a default; every other field reports `None`.
    /// A default that does not parse for the field's type fails the link
    /// with [`PoolError::InvalidDefaultValue`](crate::PoolError), so a
    /// `Some` here always holds a value of the field's type.
    ///
    /// This reports the declaration only. It does not change what
    /// [`ReflectMessage::get`](crate::reflect::ReflectMessage::get) returns
    /// for an unset field, which remains the type's default value.
    #[inline]
    #[must_use]
    pub fn default_value(&self) -> Option<&DefaultValue> {
        self.default_value.as_ref()
    }
}

/// A linked message descriptor.
///
/// Constructed only by [`DescriptorPool`](crate::DescriptorPool); not
/// constructible by downstream crates.
#[derive(Clone, Debug)]
pub struct MessageDescriptor {
    pub(crate) full_name: String,
    pub(crate) fields: Vec<FieldDescriptor>,
    /// `(field_number, index_into_fields)`, sorted by field number for
    /// binary-search lookup. Internal index; not API.
    pub(crate) field_by_number: Vec<(u32, u16)>,
    /// `(name, index_into_fields)`, sorted by name. Holds both the proto
    /// name and (when distinct) the JSON name; among equal names, a proto
    /// name sorts before a JSON name, then by declaration order. Internal
    /// index; not API.
    pub(crate) field_by_name: Vec<(String, u16)>,
    pub(crate) oneofs: Vec<OneofDescriptor>,
    pub(crate) extension_ranges: Vec<(u32, u32)>,
    /// `extension_ranges`, sorted for binary-search lookup. They don't overlap.
    /// Internal index; not API.
    pub(crate) extension_ranges_by_start: Vec<(u32, u32)>,
    /// Raw `MessageOptions`, boxed (`None` when the message declares none).
    pub(crate) options: Option<Box<MessageOptions>>,
}

impl MessageDescriptor {
    /// Fully-qualified proto name without leading dot, e.g.
    /// `google.protobuf.Timestamp`.
    #[inline]
    #[must_use]
    pub fn full_name(&self) -> &str {
        &self.full_name
    }

    /// The raw `MessageOptions` for this message, if any were declared.
    ///
    /// See [`FieldDescriptor::options`] for how to read custom options.
    #[inline]
    #[must_use]
    pub fn options(&self) -> Option<&MessageOptions> {
        self.options.as_deref()
    }

    /// Fields in source (declaration) order.
    #[inline]
    #[must_use]
    pub fn fields(&self) -> &[FieldDescriptor] {
        &self.fields
    }

    /// Oneof declarations, including proto3 synthetic oneofs.
    #[inline]
    #[must_use]
    pub fn oneofs(&self) -> &[OneofDescriptor] {
        &self.oneofs
    }

    /// Extension ranges `[start, end)`.
    #[inline]
    #[must_use]
    pub fn extension_ranges(&self) -> &[(u32, u32)] {
        &self.extension_ranges
    }

    /// Look up a field by its proto field number. `O(log n)`.
    #[must_use]
    pub fn field(&self, number: u32) -> Option<&FieldDescriptor> {
        let i = self
            .field_by_number
            .binary_search_by_key(&number, |&(n, _)| n)
            .ok()?;
        let (_, idx) = self.field_by_number[i];
        debug_assert!(
            (idx as usize) < self.fields.len(),
            "field_by_number index {idx} out of bounds for {} fields",
            self.fields.len()
        );
        self.fields.get(idx as usize)
    }

    /// Look up a field by its proto field name or JSON name. `O(log n)`.
    ///
    /// CEL evaluators look fields up by name in a hot loop; this is the
    /// supported path. Both the proto field name and the JSON name resolve.
    ///
    /// Where JSON-name conflicts are allowed (proto2, or
    /// `deprecated_legacy_json_field_conflicts`), a name can match more than
    /// one field. The field with that proto name is returned, as C++'s
    /// `FindFieldByName` returns it, and among fields sharing a JSON name the
    /// first declared. The reflective JSON parser (`DynamicMessage::from_json`)
    /// resolves object keys JSON name first instead, as protobuf-go's
    /// protojson does; a JSON parser that must match protojson in these
    /// cases should check `json_name` across `fields()` first.
    #[must_use]
    pub fn field_by_name(&self, name: &str) -> Option<&FieldDescriptor> {
        let i = self
            .field_by_name
            .partition_point(|(n, _)| n.as_str() < name);
        match self.field_by_name.get(i) {
            Some((n, idx)) if n == name => self.fields.get(*idx as usize),
            _ => None,
        }
    }

    /// Resolve a JSON object key as protobuf-go's protojson does: the first
    /// declared field whose JSON name is `key`, else the field whose proto
    /// name is `key`. Differs from [`field_by_name`](Self::field_by_name)
    /// only where a JSON-name conflict makes `key` match two fields.
    #[cfg(all(feature = "reflect", feature = "json"))]
    pub(crate) fn field_by_json_key(&self, key: &str) -> Option<&FieldDescriptor> {
        let entries = self.entries_named(key);
        if let [(_, idx)] = entries {
            return self.fields.get(*idx as usize);
        }
        // The first entry is the proto name, if a field has it. Those behind it
        // are JSON names in declaration order, so two entries decide.
        let idx = entries
            .iter()
            .take(2)
            .map(|&(_, idx)| idx)
            .filter(|&idx| {
                self.fields
                    .get(idx as usize)
                    .is_some_and(|fd| fd.json_name == key)
            })
            .min()
            .or_else(|| entries.first().map(|&(_, idx)| idx))?;
        self.fields.get(idx as usize)
    }

    /// The `field_by_name` entries for `name`, in index order.
    #[cfg(all(feature = "reflect", feature = "json"))]
    fn entries_named(&self, name: &str) -> &[(String, u16)] {
        let start = self
            .field_by_name
            .partition_point(|(n, _)| n.as_str() < name);
        let rest = &self.field_by_name[start..];
        &rest[..rest.partition_point(|(n, _)| n == name)]
    }

    /// Whether `number` falls within any declared extension range. `O(log n)`.
    #[must_use]
    pub fn in_extension_range(&self, number: u32) -> bool {
        let ranges = &self.extension_ranges_by_start;
        let after = ranges.partition_point(|&(start, _)| start <= number);
        after > 0 && number < ranges[after - 1].1
    }
}

/// A oneof declaration within a message.
///
/// Constructed only by [`DescriptorPool`](crate::DescriptorPool); not
/// constructible by downstream crates.
#[derive(Clone, Debug)]
pub struct OneofDescriptor {
    pub(crate) name: String,
    pub(crate) field_indices: Vec<u16>,
    pub(crate) synthetic: bool,
    /// Raw `OneofOptions`, boxed (`None` when the oneof declares none).
    pub(crate) options: Option<Box<OneofOptions>>,
}

impl OneofDescriptor {
    /// Proto oneof name.
    #[inline]
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The raw `OneofOptions` for this oneof, if any were declared.
    ///
    /// See [`FieldDescriptor::options`] for how to read custom options.
    #[inline]
    #[must_use]
    pub fn options(&self) -> Option<&OneofOptions> {
        self.options.as_deref()
    }

    /// Indices into the parent message's [`fields`](MessageDescriptor::fields)
    /// for members of this oneof.
    #[inline]
    #[must_use]
    pub fn field_indices(&self) -> &[u16] {
        &self.field_indices
    }

    /// Whether this is a synthetic oneof generated for a proto3 `optional`
    /// field (exactly one member, not user-declared).
    #[inline]
    #[must_use]
    pub fn is_synthetic(&self) -> bool {
        self.synthetic
    }
}

/// Use indexed lookups only when an enum is large enough to offset index
/// construction during descriptor linking.
#[cfg(feature = "reflect")]
const ENUM_INDEX_THRESHOLD: usize = 128;

#[cfg(feature = "reflect")]
#[derive(Clone, Debug)]
struct EnumLookupIndex {
    by_number: Vec<usize>,
    by_name: Vec<usize>,
}

/// A linked enum descriptor.
///
/// Constructed only by [`DescriptorPool`](crate::DescriptorPool); not
/// constructible by downstream crates.
#[derive(Clone, Debug)]
pub struct EnumDescriptor {
    pub(crate) full_name: String,
    pub(crate) values: Vec<EnumValueDescriptor>,
    #[cfg(feature = "reflect")]
    lookup: Option<Box<EnumLookupIndex>>,
    pub(crate) enum_type: EnumType,
    /// Raw `EnumOptions`, boxed (`None` when the enum declares none).
    pub(crate) options: Option<Box<EnumOptions>>,
}

impl EnumDescriptor {
    /// Build a linked enum and, with reflection enabled, lookup indices
    /// without changing declaration order. Numeric ordering breaks ties by
    /// original position so aliases stay first-wins.
    #[cfg(feature = "reflect")]
    pub(crate) fn new(
        full_name: String,
        values: Vec<EnumValueDescriptor>,
        enum_type: EnumType,
        options: Option<Box<EnumOptions>>,
    ) -> Self {
        let lookup = if values.len() >= ENUM_INDEX_THRESHOLD {
            let mut numbers: Vec<usize> = (0..values.len()).collect();
            numbers.sort_unstable_by_key(|&i| (values[i].number, i));
            let mut names: Vec<usize> = (0..values.len()).collect();
            names.sort_unstable_by(|&a, &b| values[a].name.cmp(&values[b].name));
            Some(Box::new(EnumLookupIndex {
                by_number: numbers,
                by_name: names,
            }))
        } else {
            None
        };
        Self {
            full_name,
            values,
            #[cfg(feature = "reflect")]
            lookup,
            enum_type,
            options,
        }
    }

    /// Fully-qualified proto name without leading dot.
    #[inline]
    #[must_use]
    pub fn full_name(&self) -> &str {
        &self.full_name
    }

    /// The raw `EnumOptions` for this enum, if any were declared.
    ///
    /// See [`FieldDescriptor::options`] for how to read custom options.
    #[inline]
    #[must_use]
    pub fn options(&self) -> Option<&EnumOptions> {
        self.options.as_deref()
    }

    /// Declared values in source order.
    #[inline]
    #[must_use]
    pub fn values(&self) -> &[EnumValueDescriptor] {
        &self.values
    }

    /// Whether unknown numeric values are preserved
    /// ([`Open`](EnumType::Open)) or treated as unknown fields
    /// ([`Closed`](EnumType::Closed)). Resolved from edition features.
    #[inline]
    #[must_use]
    pub fn enum_type(&self) -> EnumType {
        self.enum_type
    }

    /// Look up a value by its numeric value.
    ///
    /// If the enum has aliases (`allow_alias = true`), returns the first
    /// declared value with that number.
    #[inline]
    #[must_use]
    pub fn value(&self, number: i32) -> Option<&EnumValueDescriptor> {
        #[cfg(feature = "reflect")]
        if let Some(index) = self.lookup.as_deref() {
            let pos = index
                .by_number
                .partition_point(|&i| self.values[i].number < number);
            return index
                .by_number
                .get(pos)
                .and_then(|&i| (self.values[i].number == number).then_some(&self.values[i]));
        }
        self.values.iter().find(|v| v.number == number)
    }

    /// Look up a value by its proto name.
    #[inline]
    #[must_use]
    pub fn value_by_name(&self, name: &str) -> Option<&EnumValueDescriptor> {
        #[cfg(feature = "reflect")]
        if let Some(index) = self.lookup.as_deref() {
            return index
                .by_name
                .binary_search_by(|&i| self.values[i].name.as_str().cmp(name))
                .ok()
                .map(|pos| &self.values[index.by_name[pos]]);
        }
        self.values.iter().find(|v| v.name == name)
    }
}

/// A single value within an enum.
///
/// Constructed only by [`DescriptorPool`](crate::DescriptorPool); not
/// constructible by downstream crates.
#[derive(Clone, Debug)]
pub struct EnumValueDescriptor {
    pub(crate) name: String,
    pub(crate) number: i32,
    /// Raw `EnumValueOptions`, boxed (`None` when the value declares none).
    pub(crate) options: Option<Box<EnumValueOptions>>,
}

impl EnumValueDescriptor {
    /// Proto value name, e.g. `FOO_BAR`.
    #[inline]
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Numeric value.
    #[inline]
    #[must_use]
    pub fn number(&self) -> i32 {
        self.number
    }

    /// The raw `EnumValueOptions` for this value, if any were declared.
    ///
    /// See [`FieldDescriptor::options`] for how to read custom options.
    #[inline]
    #[must_use]
    pub fn options(&self) -> Option<&EnumValueOptions> {
        self.options.as_deref()
    }
}

/// Pool-local index of a registered service.
///
/// Same contract as [`MessageIndex`] / [`EnumIndex`]: stable for the
/// lifetime of the pool, no cross-pool identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ServiceIndex(pub(crate) u32);

impl ServiceIndex {
    /// The ordinal of this index within the pool that issued it.
    ///
    /// Dense in `0..pool.services().len()`, and equal to this descriptor's
    /// position in [`DescriptorPool::services`](crate::DescriptorPool::services).
    /// Stable as files are added, like [`MessageIndex::index`], and equally
    /// meaningless against any other pool.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// A linked service descriptor.
///
/// Carries the service's RPC methods. Used by gRPC server reflection,
/// transcoding gateways that route by method, and interceptors that need to
/// know an RPC's input/output types — the connect-rust use cases.
///
/// Constructed only by [`DescriptorPool`](crate::DescriptorPool); not
/// constructible by downstream crates.
#[derive(Clone, Debug)]
pub struct ServiceDescriptor {
    pub(crate) full_name: String,
    pub(crate) methods: Vec<MethodDescriptor>,
    /// Raw `ServiceOptions`, boxed (`None` when the service declares none).
    pub(crate) options: Option<Box<ServiceOptions>>,
}

impl ServiceDescriptor {
    /// Fully-qualified proto name without leading dot, e.g.
    /// `connectrpc.eliza.v1.ElizaService`.
    #[inline]
    #[must_use]
    pub fn full_name(&self) -> &str {
        &self.full_name
    }

    /// The raw `ServiceOptions` for this service, if any were declared.
    ///
    /// See [`FieldDescriptor::options`] for how to read custom options.
    #[inline]
    #[must_use]
    pub fn options(&self) -> Option<&ServiceOptions> {
        self.options.as_deref()
    }

    /// Methods in declaration order.
    #[inline]
    #[must_use]
    pub fn methods(&self) -> &[MethodDescriptor] {
        &self.methods
    }

    /// Look up a method by its proto name. `O(n)` over the methods slice —
    /// services rarely have more than a dozen methods.
    #[must_use]
    pub fn method(&self, name: &str) -> Option<&MethodDescriptor> {
        self.methods.iter().find(|m| m.name == name)
    }
}

/// A linked RPC method descriptor.
///
/// Constructed only by [`DescriptorPool`](crate::DescriptorPool); not
/// constructible by downstream crates.
#[derive(Clone, Debug)]
pub struct MethodDescriptor {
    pub(crate) name: String,
    pub(crate) input: MessageIndex,
    pub(crate) output: MessageIndex,
    pub(crate) client_streaming: bool,
    pub(crate) server_streaming: bool,
    /// Raw `MethodOptions`, boxed (`None` when the method declares none).
    pub(crate) options: Option<Box<MethodOptions>>,
}

impl MethodDescriptor {
    /// Proto method name, e.g. `Say`.
    #[inline]
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Pool index of the request message type.
    #[inline]
    #[must_use]
    pub fn input(&self) -> MessageIndex {
        self.input
    }

    /// Pool index of the response message type.
    #[inline]
    #[must_use]
    pub fn output(&self) -> MessageIndex {
        self.output
    }

    /// Whether the client streams multiple request messages.
    #[inline]
    #[must_use]
    pub fn is_client_streaming(&self) -> bool {
        self.client_streaming
    }

    /// Whether the server streams multiple response messages.
    #[inline]
    #[must_use]
    pub fn is_server_streaming(&self) -> bool {
        self.server_streaming
    }

    /// The raw `MethodOptions` for this method, if any were declared.
    ///
    /// `(google.api.http)` and other transcoding annotations live here as
    /// custom options. See [`FieldDescriptor::options`] for how to read them.
    #[inline]
    #[must_use]
    pub fn options(&self) -> Option<&MethodOptions> {
        self.options.as_deref()
    }
}

/// Pool-local index of a registered extension.
///
/// Same contract as [`MessageIndex`] / [`EnumIndex`]: stable for the
/// lifetime of the pool, no cross-pool identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExtensionIndex(pub(crate) u32);

impl ExtensionIndex {
    /// The ordinal of this index within the pool that issued it.
    ///
    /// Dense in `0..pool.extensions().len()`, and equal to this descriptor's
    /// position in
    /// [`DescriptorPool::extensions`](crate::DescriptorPool::extensions).
    /// Stable as files are added, like [`MessageIndex::index`], and equally
    /// meaningless against any other pool.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// A linked extension descriptor.
///
/// An extension is a field declared *outside* the message it belongs to —
/// `extend Foo { optional int32 bar = 100; }` adds field 100 to `Foo` from
/// anywhere that can see `Foo`. Structurally it is a [`FieldDescriptor`]
/// plus the identity of the message it extends and the fully-qualified name
/// it is registered under.
///
/// The contained [`field()`](Self::field) descriptor is what the
/// [`ReflectMessage`](crate::reflect::ReflectMessage) accessors take —
/// `msg.get(ext.field())` reads an extension exactly like a declared field.
/// This mirrors protobuf-go, where `ExtensionDescriptor` *is* a
/// `FieldDescriptor` and the reflective accessors don't distinguish.
///
/// Constructed only by [`DescriptorPool`](crate::DescriptorPool); not
/// constructible by downstream crates.
#[derive(Clone, Debug)]
pub struct ExtensionDescriptor {
    /// The field this extension adds to the extendee. `name` is the
    /// extension's simple name; `json_name` is derived but unused (the JSON
    /// key for an extension is the bracketed [`full_name`](Self::full_name)).
    pub(crate) field: FieldDescriptor,
    /// Fully-qualified registration name, e.g. `pkg.ext_name` for a
    /// file-level extension or `pkg.Scope.ext_name` for one declared inside
    /// a message. This is what appears in JSON `"[...]"` keys.
    pub(crate) full_name: String,
    /// The bracketed JSON object key, `"[<full_name>]"`. Precomputed at link
    /// time so the JSON serializer doesn't allocate it per message.
    pub(crate) json_key: String,
    /// The message this extension extends.
    pub(crate) extendee: MessageIndex,
}

impl ExtensionDescriptor {
    /// The field this extension adds to the extendee.
    ///
    /// Pass this to [`ReflectMessage`](crate::reflect::ReflectMessage)
    /// accessors: `msg.get(ext.field())`, `msg.has(ext.field())`,
    /// `msg.set(ext.field(), value)`.
    ///
    /// The returned descriptor's
    /// [`json_name()`](FieldDescriptor::json_name) is **not** the JSON key
    /// for this extension — extensions serialize as the bracketed
    /// [`full_name()`](Self::full_name) (`"[pkg.ext_name]"`), not as a
    /// camelCase field name. A reflection-driven serializer must special-case
    /// extension fields.
    #[inline]
    #[must_use]
    pub fn field(&self) -> &FieldDescriptor {
        &self.field
    }

    /// Fully-qualified registration name (the JSON `"[...]"` key without
    /// the brackets).
    #[inline]
    #[must_use]
    pub fn full_name(&self) -> &str {
        &self.full_name
    }

    /// The JSON object key for this extension: the bracketed
    /// [`full_name()`](Self::full_name), e.g. `"[pkg.ext_name]"`.
    #[inline]
    #[must_use]
    pub fn json_key(&self) -> &str {
        &self.json_key
    }

    /// The message this extension extends.
    #[inline]
    #[must_use]
    pub fn extendee(&self) -> MessageIndex {
        self.extendee
    }
}

impl AsRef<FieldDescriptor> for ExtensionDescriptor {
    /// Equivalent to [`field()`](Self::field), for generic code that accepts
    /// "anything that is a field descriptor".
    fn as_ref(&self) -> &FieldDescriptor {
        &self.field
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalar_type_from_proto_scalars() {
        assert_eq!(
            ScalarType::from_proto(ProtoType::TYPE_INT32),
            Some(ScalarType::Int32)
        );
        assert_eq!(
            ScalarType::from_proto(ProtoType::TYPE_STRING),
            Some(ScalarType::String)
        );
        assert_eq!(
            ScalarType::from_proto(ProtoType::TYPE_SINT64),
            Some(ScalarType::Sint64)
        );
    }

    #[test]
    fn scalar_type_from_proto_rejects_composites() {
        assert_eq!(ScalarType::from_proto(ProtoType::TYPE_MESSAGE), None);
        assert_eq!(ScalarType::from_proto(ProtoType::TYPE_GROUP), None);
        assert_eq!(ScalarType::from_proto(ProtoType::TYPE_ENUM), None);
    }

    #[test]
    fn scalar_type_map_key_validity() {
        assert!(ScalarType::Int32.is_valid_map_key());
        assert!(ScalarType::String.is_valid_map_key());
        assert!(ScalarType::Bool.is_valid_map_key());
        assert!(ScalarType::Sfixed64.is_valid_map_key());
        assert!(!ScalarType::Double.is_valid_map_key());
        assert!(!ScalarType::Float.is_valid_map_key());
        assert!(!ScalarType::Bytes.is_valid_map_key());
    }

    fn scalar_field(name: &str, number: u32, ty: ScalarType) -> FieldDescriptor {
        FieldDescriptor {
            name: name.into(),
            json_name: name.into(),
            number,
            kind: FieldKind::Singular(SingularKind::Scalar(ty)),
            presence: FieldPresence::Implicit,
            packed: false,
            delimited: false,
            oneof_index: None,
            enum_type: None,
            options: None,
            default_value: None,
        }
    }

    fn sample_message() -> MessageDescriptor {
        MessageDescriptor {
            full_name: "test.Foo".into(),
            fields: alloc::vec![
                scalar_field("a", 1, ScalarType::Int32),
                scalar_field("b", 5, ScalarType::String),
            ],
            field_by_number: alloc::vec![(1, 0), (5, 1)],
            field_by_name: alloc::vec![("a".into(), 0), ("b".into(), 1)],
            oneofs: Vec::new(),
            extension_ranges: alloc::vec![(100, 200), (1000, 2000)],
            extension_ranges_by_start: alloc::vec![(100, 200), (1000, 2000)],
            options: None,
        }
    }

    #[test]
    fn message_field_lookup_by_number() {
        let m = sample_message();
        assert_eq!(m.field(1).unwrap().name, "a");
        assert_eq!(m.field(5).unwrap().name, "b");
        assert!(m.field(2).is_none());
        assert!(m.field(99).is_none());
    }

    #[test]
    fn message_field_lookup_by_name() {
        let m = sample_message();
        assert_eq!(m.field_by_name("a").unwrap().number, 1);
        assert_eq!(m.field_by_name("b").unwrap().number, 5);
        assert!(m.field_by_name("c").is_none());
        assert!(m.field_by_name("").is_none());
    }

    #[test]
    fn empty_message_field_lookup() {
        let m = MessageDescriptor {
            full_name: "test.Empty".into(),
            fields: Vec::new(),
            field_by_number: Vec::new(),
            field_by_name: Vec::new(),
            oneofs: Vec::new(),
            extension_ranges: Vec::new(),
            extension_ranges_by_start: Vec::new(),
            options: None,
        };
        assert!(m.field(1).is_none());
        assert!(m.field_by_name("anything").is_none());
        assert!(!m.in_extension_range(1));
    }

    #[test]
    fn message_extension_range_check() {
        let m = sample_message();
        assert!(m.in_extension_range(100));
        assert!(m.in_extension_range(150));
        assert!(m.in_extension_range(199));
        assert!(!m.in_extension_range(200)); // end is exclusive
        assert!(m.in_extension_range(1500));
        assert!(!m.in_extension_range(50));
        assert!(!m.in_extension_range(500));
    }

    #[test]
    fn enum_value_lookup() {
        let full_name = "test.Color".into();
        let values = alloc::vec![
            EnumValueDescriptor {
                name: "RED".into(),
                number: 0,
                options: None,
            },
            EnumValueDescriptor {
                name: "GREEN".into(),
                number: 1,
                options: None,
            },
            EnumValueDescriptor {
                name: "ALIAS_RED".into(),
                number: 0,
                options: None,
            },
        ];
        #[cfg(feature = "reflect")]
        let e = EnumDescriptor::new(full_name, values, EnumType::Open, None);
        #[cfg(not(feature = "reflect"))]
        let e = EnumDescriptor {
            full_name,
            values,
            enum_type: EnumType::Open,
            options: None,
        };
        assert_eq!(e.value(1).unwrap().name, "GREEN");
        assert_eq!(e.value(0).unwrap().name, "RED"); // first wins on alias
        assert!(e.value(99).is_none());
        assert_eq!(e.value_by_name("GREEN").unwrap().number, 1);
        assert!(e.value_by_name("BLUE").is_none());
    }

    #[test]
    #[cfg(feature = "reflect")]
    fn indexed_enum_lookup_preserves_order_and_aliases() {
        for len in [
            0,
            1,
            ENUM_INDEX_THRESHOLD - 1,
            ENUM_INDEX_THRESHOLD,
            ENUM_INDEX_THRESHOLD + 1,
        ] {
            // Reverse numeric order deliberately, and create an alias at the
            // end to ensure the first declaration wins after sorting.
            let mut values: Vec<_> = (0..len)
                .map(|i| EnumValueDescriptor {
                    name: alloc::format!("VALUE_{i:03}"),
                    number: (len - i) as i32,
                    options: None,
                })
                .collect();
            if len > 1 {
                values[0].number = i32::MAX;
                values[len - 1].number = values[0].number;
            }
            if len > 2 {
                values[1].number = i32::MIN;
            }
            let has_options = len == 1 || len == ENUM_INDEX_THRESHOLD;
            let options = has_options.then(|| Box::new(EnumOptions::default()));
            let e = EnumDescriptor::new("test.Large".into(), values, EnumType::Open, options);
            assert_eq!(e.values().len(), len);
            assert_eq!(e.options().is_some(), has_options);
            assert_eq!(e.lookup.is_some(), len >= ENUM_INDEX_THRESHOLD);
            for value in e.values() {
                let expected = e
                    .values()
                    .iter()
                    .find(|v| v.number == value.number)
                    .unwrap();
                assert_eq!(e.value(value.number).unwrap().name(), expected.name());
                assert_eq!(
                    e.value_by_name(value.name()).unwrap().number(),
                    value.number()
                );
            }
            assert!(e.value(-1).is_none());
            assert!(e.value_by_name("MISSING").is_none());
            if len > 1 {
                assert_eq!(e.value(i32::MAX).unwrap().name(), "VALUE_000");
            }
            if len > 2 {
                assert_eq!(e.value(i32::MIN).unwrap().name(), "VALUE_001");
            }
        }
    }

    #[test]
    fn field_kind_is_copy() {
        let list = FieldKind::List(SingularKind::Message(MessageIndex(3)));
        let copied = list;
        assert_eq!(list, copied);

        let map = FieldKind::Map {
            key: ScalarType::String,
            value: SingularKind::Enum(EnumIndex(1)),
        };
        match map {
            FieldKind::Map { key, value } => {
                assert_eq!(key, ScalarType::String);
                assert_eq!(value, SingularKind::Enum(EnumIndex(1)));
            }
            _ => panic!(),
        }
    }

    #[test]
    fn scalar_type_from_proto_exhaustive() {
        use ProtoType::*;
        let all = [
            (TYPE_DOUBLE, ScalarType::Double),
            (TYPE_FLOAT, ScalarType::Float),
            (TYPE_INT64, ScalarType::Int64),
            (TYPE_UINT64, ScalarType::Uint64),
            (TYPE_INT32, ScalarType::Int32),
            (TYPE_FIXED64, ScalarType::Fixed64),
            (TYPE_FIXED32, ScalarType::Fixed32),
            (TYPE_BOOL, ScalarType::Bool),
            (TYPE_STRING, ScalarType::String),
            (TYPE_BYTES, ScalarType::Bytes),
            (TYPE_UINT32, ScalarType::Uint32),
            (TYPE_SFIXED32, ScalarType::Sfixed32),
            (TYPE_SFIXED64, ScalarType::Sfixed64),
            (TYPE_SINT32, ScalarType::Sint32),
            (TYPE_SINT64, ScalarType::Sint64),
        ];
        for (proto, scalar) in all {
            assert_eq!(ScalarType::from_proto(proto), Some(scalar));
        }
    }
}
