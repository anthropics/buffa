//! Map-backed dynamic protobuf message.
//!
//! [`DynamicMessage`] holds field values keyed by field number,
//! plus a descriptor reference. Encode and decode are
//! driven by the descriptor — there is no per-type generated code. This is
//! the v1 reflection target for runtime-loaded schemas (schema registries,
//! gRPC reflection, transcoding gateways) and the bridge target for
//! generated messages reflected via encode/decode round-trip.
//!
//! Wire round-tripping preserves unknown fields. Field-number ordering is
//! deterministic, so re-encoding produces canonical
//! output for known fields; unknown fields are appended in arrival order.

use alloc::borrow::ToOwned;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::iter::FusedIterator;

use crate::{
    DescriptorPool, EnumIndex, FieldDescriptor, FieldKind, MessageDescriptor, MessageIndex,
    ScalarType, SingularKind,
};
use buffa::bytes::{Buf, Bytes};
use buffa::editions::EnumType;
use buffa::encoding::{
    check_wire_type, decode_unknown_field, decode_varint, encode_varint, skip_field_depth, Tag,
    WireType,
};
use buffa::types::{
    decode_bool, decode_double, decode_fixed32, decode_fixed64, decode_float, decode_int32,
    decode_int64, decode_sfixed32, decode_sfixed64, decode_sint32, decode_sint64, decode_uint32,
    decode_uint64, encode_bool, encode_double, encode_fixed32, encode_fixed64, encode_float,
    encode_int32, encode_int64, encode_sfixed32, encode_sfixed64, encode_sint32, encode_sint64,
    encode_uint32, encode_uint64, int32_encoded_len, int64_encoded_len, sint32_encoded_len,
    sint64_encoded_len, uint32_encoded_len, uint64_encoded_len,
};
use buffa::unknown_fields::UnknownFields;
use buffa::{
    DecodeContext, DecodeError, Message, MessageName, SizeCache, UnknownField, UnknownFieldData,
};

use super::field_map::FieldMap;
use super::message::{ReflectCow, ReflectError, ReflectMessage, ReflectMessageMut};
use super::value::{MapKey, MapValue, Value, ValueRef};

/// A dynamically-typed protobuf message.
///
/// Holds a descriptor reference (an [`Arc<DescriptorPool>`] plus a
/// [`MessageIndex`]) and a map of field values keyed by field number.
/// Encode, decode, get, set, has, and clear are all descriptor-driven.
#[derive(Clone)]
pub struct DynamicMessage {
    pool: Arc<DescriptorPool>,
    msg_idx: MessageIndex,
    fields: FieldMap,
    unknown: UnknownFields,
    /// Whether [`sort_maps`](Self::sort_maps) has work to do.
    unsorted_maps: bool,
    /// Whether `unknown` has a record that [`undecoded_field`] finds a field
    /// for.
    undecoded: bool,
    /// Whether something else didn't decode: a record that a later one
    /// replaced, also in a message, or one with no field, such as an unknown
    /// group that is nested too deep. Nothing resets this.
    other_undecoded: bool,
    /// Whether this message or one in it had an undecoded record when it was
    /// decoded. Only a decode reads this, so nothing resets it.
    had_undecoded: bool,
}

/// The most groups that can be open at once in the bytes of a nested message
/// for [`from_message`](DynamicMessage::from_message) to look into it. It
/// bounds the stack that a snapshot takes to encode or drop: an extension can
/// hold groups that nothing has decoded before.
const MAX_OPEN_GROUPS: usize = 1000;

impl core::fmt::Debug for DynamicMessage {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("DynamicMessage")
            .field("type", &self.message_descriptor().full_name)
            .field("fields", &RedactedFields(self))
            .finish_non_exhaustive()
    }
}

/// `Debug` adapter for [`DynamicMessage`]'s field map: values whose field
/// carries `[debug_redact = true]` print the `[REDACTED]` marker instead of
/// their contents, mirroring the redaction in generated `Debug` impls.
/// Unredacted entries print exactly as those of a `BTreeMap` would.
///
/// The marker literal must stay in sync with `buffa-codegen`'s
/// `DEBUG_REDACT_PLACEHOLDER` so generated and reflective output agree.
struct RedactedFields<'a>(&'a DynamicMessage);

impl RedactedFields<'_> {
    /// True for a `debug_redact` field, the payload of an `Any` and, if the pool
    /// asks for it, strings and bytes.
    fn hides(&self, field: &FieldDescriptor) -> bool {
        if field.options().and_then(|o| o.debug_redact) == Some(true) {
            return true;
        }
        // The payload of an `Any` can hold `debug_redact` fields in encoded form.
        if self.0.message_descriptor().full_name == ANY_FULL_NAME {
            return field.number() != 1;
        }
        let (FieldKind::Singular(value) | FieldKind::List(value) | FieldKind::Map { value, .. }) =
            field.kind;
        self.0.pool.link_options().redacted_strings()
            && matches!(
                value,
                SingularKind::Scalar(ScalarType::String | ScalarType::Bytes)
            )
    }
}

impl core::fmt::Debug for RedactedFields<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let mut map = f.debug_map();
        for (number, value) in self.0.fields.iter() {
            // Numbers with no resolvable descriptor print unredacted; `fields`
            // never holds such entries today (unknown numbers are routed to
            // `unknown` during decode, and `set` is descriptor-keyed), so this
            // default only applies to genuinely-unannotated fields.
            let redact = self
                .0
                .field_or_extension(*number)
                .is_some_and(|field| self.hides(field));
            if redact {
                map.entry(number, &core::format_args!("[REDACTED]"));
            } else {
                map.entry(number, value);
            }
        }
        map.finish()
    }
}

impl PartialEq for DynamicMessage {
    /// Structural equality **between instances from the same pool only.**
    ///
    /// The pool comparison is by `Arc` pointer identity (`Arc::ptr_eq`),
    /// not content — two messages of the same type decoded against
    /// semantically-identical pools built from the same `FileDescriptorSet`
    /// compare unequal. This is the right call for the bridge-mode
    /// round-trip (the typed message and the dynamic snapshot share one
    /// pool) but will surprise consumers comparing `DynamicMessage`s from
    /// independent decode pipelines. For those, compare `field_by_number`
    /// values directly or compare the re-encoded wire bytes.
    ///
    /// Unknown fields are compared by value in arrival order: two messages
    /// carrying the same unknown fields received in a different tag order
    /// compare unequal. protobuf's `MessageDifferencer` sorts unknown
    /// fields by number before comparing; callers that want that
    /// insensitivity can compare [`unknown_fields`](Self::unknown_fields)
    /// after sorting.
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.pool, &other.pool)
            && self.msg_idx == other.msg_idx
            && self.fields == other.fields
            && self.unknown == other.unknown
    }
}

impl DynamicMessage {
    /// Create an empty dynamic message for the given message type.
    #[must_use]
    pub fn new(pool: Arc<DescriptorPool>, msg_idx: MessageIndex) -> Self {
        Self {
            pool,
            msg_idx,
            fields: FieldMap::new(),
            unknown: UnknownFields::new(),
            unsorted_maps: false,
            undecoded: false,
            other_undecoded: false,
            had_undecoded: false,
        }
    }

    /// Create an empty dynamic message by fully-qualified type name.
    ///
    /// Returns `None` if `full_name` is not in the pool.
    #[must_use]
    pub fn new_by_name(pool: Arc<DescriptorPool>, full_name: &str) -> Option<Self> {
        let idx = pool.message_index(full_name)?;
        Some(Self::new(pool, idx))
    }

    /// The descriptor pool this message's descriptor lives in.
    #[must_use]
    pub fn pool(&self) -> &Arc<DescriptorPool> {
        &self.pool
    }

    /// The pool index of this message's descriptor.
    #[must_use]
    pub fn message_index(&self) -> MessageIndex {
        self.msg_idx
    }

    /// Resolve `number` to a declared field of this message, or — when it
    /// isn't one — to a registered extension of this message.
    ///
    /// This is the lookup every codec path uses to interpret a stored or
    /// incoming field number. Extensions resolve to the [`FieldDescriptor`]
    /// inside their [`ExtensionDescriptor`](crate::ExtensionDescriptor), so
    /// the caller treats them identically to declared fields.
    ///
    /// Cost: the declared-field binary search covers the overwhelmingly
    /// common case. The pool's extension index is only consulted when the
    /// extendee declares at least one extension range *and* the number falls
    /// inside it — `in_extension_range` short-circuits on the empty slice
    /// that proto3 messages and most proto2 messages have.
    fn field_or_extension(&self, number: u32) -> Option<&FieldDescriptor> {
        resolve_field_or_extension(&self.pool, self.msg_idx, number)
    }

    fn enum_value_is_known(
        &self,
        eidx: EnumIndex,
        field_enum_type: Option<EnumType>,
        value: i32,
    ) -> bool {
        let ed = self.pool.enumeration(eidx);
        field_enum_type.unwrap_or_else(|| ed.enum_type()) == EnumType::Open
            || ed.value(value).is_some()
    }

    fn record_unknown(
        &mut self,
        number: u32,
        data: UnknownFieldData,
        ctx: DecodeContext<'_>,
    ) -> Result<(), DecodeError> {
        ctx.register_unknown_field()?;
        self.unknown.push(UnknownField { number, data });
        Ok(())
    }

    fn record_unknown_enum(
        &mut self,
        number: u32,
        value: i32,
        ctx: DecodeContext<'_>,
    ) -> Result<(), DecodeError> {
        self.record_unknown(number, UnknownFieldData::Varint(value as u64), ctx)
    }

    /// Whether this is a message of type `msg_idx` in that very `pool`.
    pub(crate) fn is_type(&self, msg_idx: MessageIndex, pool: &DescriptorPool) -> bool {
        core::ptr::eq(&*self.pool, pool) && self.msg_idx == msg_idx
    }

    fn field_descriptor_is_member(&self, field: &FieldDescriptor) -> bool {
        self.field_or_extension(field.number())
            .is_some_and(|f| core::ptr::eq(f, field))
    }

    fn validate_field_descriptor(&self, field: &FieldDescriptor) -> Result<(), ReflectError> {
        if self.field_descriptor_is_member(field) {
            Ok(())
        } else {
            Err(ReflectError::field_not_member(
                self.message_descriptor(),
                field,
            ))
        }
    }

    /// Check `value` against `field`'s descriptor and adopt it into this
    /// message's pool, returning the value to store.
    ///
    /// Scalars and enums carry no pool. A message value already homed here
    /// (pointer identity — the common case) passes through untouched; one of
    /// the same type from a different pool is re-homed by a wire round-trip.
    /// Adoption is keyed on the message's full name, so a genuinely wrong type
    /// is still rejected whatever pool it came from. See
    /// [`ReflectMessageMut::try_set`] for why a foreign pool is the normal
    /// shape of cross-crate reflection rather than caller error.
    fn adopt_field_value(
        &self,
        field: &FieldDescriptor,
        value: Value,
    ) -> Result<Value, ReflectError> {
        adopt_value(field.kind, value, &self.pool).map_err(|err| {
            ReflectError::wrong_value_kind(
                self.message_descriptor(),
                field,
                err.expected,
                err.actual,
            )
        })
    }

    /// Decode wire bytes against the descriptor under the untrusted-input
    /// defaults (see [`DecodeOptions::new`](buffa::DecodeOptions::new)).
    ///
    /// Use [`decode_with_options`](Self::decode_with_options) when the bytes
    /// are your own rather than a peer's — re-decoding something this process
    /// just encoded, for instance — and the defaults would only reject work
    /// already paid for.
    ///
    /// # Errors
    ///
    /// Returns a [`DecodeError`] if the wire data is malformed.
    pub fn decode(
        pool: Arc<DescriptorPool>,
        msg_idx: MessageIndex,
        bytes: &[u8],
    ) -> Result<Self, DecodeError> {
        let mut msg = Self::new(pool, msg_idx);
        msg.merge(bytes)?;
        Ok(msg)
    }

    /// Decode wire bytes against the descriptor under caller-supplied limits.
    ///
    /// [`decode`](Self::decode) applies the untrusted-input defaults, which is
    /// what you want for bytes off a socket. Use this when the bytes are your
    /// own — re-decoding something this process just encoded, for instance —
    /// and the defaults would only reject work already paid for.
    ///
    /// # Errors
    ///
    /// Returns a [`DecodeError`] if the wire data is malformed or exceeds one
    /// of the supplied limits.
    pub fn decode_with_options(
        pool: Arc<DescriptorPool>,
        msg_idx: MessageIndex,
        bytes: &[u8],
        options: &buffa::DecodeOptions,
    ) -> Result<Self, DecodeError> {
        let mut msg = Self::new(pool, msg_idx);
        msg.merge_with_options(bytes, options)?;
        Ok(msg)
    }

    /// Merge additional wire bytes into this message under the
    /// untrusted-input defaults.
    ///
    /// Equivalent to
    /// [`merge_with_options`](Self::merge_with_options) with
    /// [`DecodeOptions::new`](buffa::DecodeOptions::new).
    ///
    /// # Errors
    ///
    /// Returns a [`DecodeError`] if the wire data is malformed.
    pub fn merge(&mut self, bytes: &[u8]) -> Result<(), DecodeError> {
        self.merge_with_options(bytes, &buffa::DecodeOptions::new())
    }

    /// Merge additional wire bytes under caller-supplied limits.
    ///
    /// # Errors
    ///
    /// Returns a [`DecodeError`] if the wire data is malformed or exceeds one
    /// of the supplied limits.
    pub fn merge_with_options(
        &mut self,
        bytes: &[u8],
        options: &buffa::DecodeOptions,
    ) -> Result<(), DecodeError> {
        if bytes.len() > options.max_message_size() {
            return Err(DecodeError::MessageTooLarge);
        }
        let limit = core::cell::Cell::new(options.unknown_field_limit());
        let elem_budget = core::cell::Cell::new(options.element_memory_limit());
        let mut buf = bytes;
        let result = self.merge_buf::<false>(
            &mut buf,
            DecodeContext::new(options.recursion_limit(), &limit).with_element_memory(&elem_budget),
        );
        // On the error path too, or a partially decoded message escapes with
        // maps whose binary-search lookups silently miss.
        self.sort_maps::<false>();
        result
    }

    /// [`decode`](Self::decode) with `depth` levels of nesting budget instead
    /// of a fresh [`RECURSION_LIMIT`]. For payloads that are logically nested
    /// inside an already-decoded message (`google.protobuf.Any.value`), so
    /// the inner decode continues the outer count rather than restarting it.
    ///
    /// Only depth is continued; the unknown-field and element-memory budgets
    /// start fresh per call, as with `decode`. Each live `Any` layer also owns
    /// a copy of its payload bytes (which contain the layers inside it), so a
    /// nested-`Any` chain can hold up to `RECURSION_LIMIT` × its input size in
    /// transient heap while it serializes — bounded, where it was unbounded
    /// before the depth cap, but not the 1× a single decode costs.
    #[cfg(feature = "json")]
    pub(crate) fn decode_at_depth(
        pool: Arc<DescriptorPool>,
        msg_idx: MessageIndex,
        bytes: &[u8],
        depth: u32,
    ) -> Result<Self, DecodeError> {
        let mut msg = Self::new(pool, msg_idx);
        msg.merge_with_options(
            bytes,
            &buffa::DecodeOptions::new().with_recursion_limit(depth),
        )?;
        Ok(msg)
    }

    /// Sort the maps that a decode appended to, in this message and in the
    /// messages of its singular fields. Before that, drop the undecoded records
    /// that a later one replaced.
    ///
    /// A singular message can arrive in any number of pieces, and a sort after
    /// each piece would cost `O(pieces * entries)`. So its maps wait for the end
    /// of the message that holds it: a list element, a map value, or the root.
    fn sort_maps<const LENIENT: bool>(&mut self) {
        if self.undecoded {
            self.drop_replaced_records();
        }
        if !core::mem::take(&mut self.unsorted_maps) {
            return;
        }
        for value in self.fields.values_mut() {
            match value {
                Value::Map(m) if LENIENT => {
                    let before = undecoded_entries(m);
                    m.normalize();
                    self.other_undecoded |= undecoded_entries(m) < before;
                }
                Value::Map(m) => m.normalize(),
                Value::Message(m) => m.sort_maps::<LENIENT>(),
                _ => {}
            }
        }
    }

    fn merge_buf<const LENIENT: bool>(
        &mut self,
        buf: &mut impl Buf,
        ctx: DecodeContext<'_>,
    ) -> Result<(), DecodeError> {
        while buf.has_remaining() {
            let tag = Tag::decode(buf)?;
            self.merge_or_keep_field::<LENIENT>(tag, buf, ctx)?;
        }
        Ok(())
    }

    /// Merge wire bytes that are bracketed by a `StartGroup`/`EndGroup` pair.
    fn merge_group<const LENIENT: bool>(
        &mut self,
        buf: &mut impl Buf,
        group_field_number: u32,
        ctx: DecodeContext<'_>,
    ) -> Result<(), DecodeError> {
        loop {
            let tag = Tag::decode(buf)?;
            if tag.wire_type() == WireType::EndGroup {
                if tag.field_number() != group_field_number {
                    return Err(DecodeError::InvalidEndGroup(tag.field_number()));
                }
                return Ok(());
            }
            self.merge_or_keep_field::<LENIENT>(tag, buf, ctx)?;
        }
    }

    /// Merge one field. With `LENIENT`, one that doesn't decode stays as an
    /// unknown field, so this fails only if the bytes are not well-formed or a
    /// memory limit in `ctx` is reached. The caller has to check the bytes first
    /// and discard the message at a limit, because `self` can have changed.
    fn merge_or_keep_field<const LENIENT: bool>(
        &mut self,
        tag: Tag,
        buf: &mut impl Buf,
        ctx: DecodeContext<'_>,
    ) -> Result<(), DecodeError> {
        if !LENIENT {
            return self.merge_one_field::<LENIENT>(tag, buf, ctx);
        }
        // This can't fail for a group that is a message field, and to skip it
        // first would read the innermost of many such groups once per level.
        if tag.wire_type() == WireType::StartGroup && ctx.depth() > 0 {
            let field = self.field_or_extension(tag.field_number());
            if field.is_some_and(|f| wire_type_compatible(f.kind, tag.wire_type(), f.delimited)) {
                return self.merge_one_field::<LENIENT>(tag, buf, ctx);
            }
        }
        let mut rest = buf.chunk();
        skip_record(tag, &mut rest, usize::MAX)?;
        let field = buf.copy_to_bytes(buf.chunk().len() - rest.len());
        match self.merge_one_field::<LENIENT>(tag, &mut field.clone(), ctx) {
            Err(err) if is_memory_limit(&err) => return Err(err),
            Err(_) => self.keep_record(read_record(tag, &mut &field[..], ctx)?),
            Ok(()) => {}
        }
        Ok(())
    }

    /// Keep a record that didn't decode as an unknown field. Like one that did,
    /// it replaces what the same field, or another member of its oneof, had
    /// before. Only a message stays, because its records add up.
    fn keep_record(&mut self, record: UnknownField) {
        self.had_undecoded = true;
        if let Some(field) = undecoded_field(&self.pool, self.msg_idx, &record) {
            let (kind, oneof_index) = (field.kind, field.oneof_index);
            self.undecoded = true;
            if matches!(kind, FieldKind::Singular(SingularKind::Scalar(_))) {
                self.fields.remove(&record.number);
            }
            if let Some(oi) = oneof_index {
                self.clear_other_oneof_members(oi, record.number);
            }
        } else {
            self.other_undecoded = true;
        }
        self.unknown.push(record);
    }

    /// Drop the undecoded records that a later record replaced.
    ///
    /// [`keep_record`](Self::keep_record) clears the value before, so a value
    /// that is set now came later. To look for the records as each value comes
    /// would take quadratic time.
    fn drop_replaced_records(&mut self) {
        let pool = Arc::clone(&self.pool);
        let md = pool.message(self.msg_idx);
        let fields = core::mem::replace(&mut self.fields, FieldMap::new());
        let before = self.unknown.len();
        self.drop_undecoded(|field| {
            let number = field.number;
            (matches!(field.kind, FieldKind::Singular(SingularKind::Scalar(_)))
                && fields.get(&number).is_some())
                || field
                    .oneof_index
                    .is_some_and(|oi| other_oneof_member(&fields, md, oi, number).is_some())
        });
        self.other_undecoded |= self.unknown.len() < before;
        self.fields = fields;
    }

    /// Drop the undecoded records of each field that `replaced` is true for.
    fn drop_undecoded(&mut self, replaced: impl Fn(&FieldDescriptor) -> bool) {
        let mut undecoded = false;
        self.unknown.retain(|record| {
            let Some(field) = undecoded_field(&self.pool, self.msg_idx, record) else {
                return true;
            };
            let keep = !replaced(field);
            undecoded |= keep;
            keep
        });
        self.undecoded = undecoded;
    }

    fn merge_one_field<const LENIENT: bool>(
        &mut self,
        tag: Tag,
        buf: &mut impl Buf,
        ctx: DecodeContext<'_>,
    ) -> Result<(), DecodeError> {
        let number = tag.field_number();
        // Take the FieldDescriptor by index to avoid borrowing the
        // MessageDescriptor (which lives behind self.pool) across the
        // mutation of self.fields. Extract the small `Copy` parts we need.
        // A number that isn't a declared field may be a registered extension
        // — resolve it through the pool so it decodes typed (and can be
        // re-emitted as JSON). Unregistered extension-range numbers fall
        // through to unknown fields, preserving the binary round-trip.
        let (kind, oneof_index, delimited, enum_type) = match self.field_or_extension(number) {
            Some(fd) => (fd.kind, fd.oneof_index, fd.delimited, fd.enum_type),
            None => {
                self.unknown.push(decode_unknown_field(tag, buf, ctx)?);
                return Ok(());
            }
        };
        // Per the protobuf spec, a field whose wire type does not match the
        // schema is treated as an unknown field, not a decode error. The
        // generated decoder dispatches `match (number, wire_type)` and
        // reaches its `_` arm for a mismatch; the reflective decoder must
        // do the same explicitly. Without this check, `decode_scalar` would
        // read the wrong number of bytes from the buffer (e.g. 4 bytes of a
        // varint payload for a Fixed32 field) and silently corrupt every
        // subsequent field in the stream.
        if !wire_type_compatible(kind, tag.wire_type(), delimited) {
            self.unknown.push(decode_unknown_field(tag, buf, ctx)?);
            return Ok(());
        }
        // Closed enums cannot expose unknown numeric values as ordinary
        // field values. Decode the raw number before applying oneof
        // last-wins semantics so an unknown value leaves an existing oneof
        // member untouched and is retained as an unknown field instead.
        if let FieldKind::Singular(SingularKind::Enum(eidx)) = kind {
            let raw = decode_int32(buf)?;
            if !self.enum_value_is_known(eidx, enum_type, raw) {
                self.record_unknown_enum(number, raw, ctx)?;
                return Ok(());
            }
            if let Some(oi) = oneof_index {
                self.replace_other_oneof_members::<LENIENT>(oi, number);
            }
            self.fields.insert(number, Value::EnumNumber(raw));
            return Ok(());
        }
        match kind {
            FieldKind::Singular(sk) => {
                // Singular message merge semantics: when the same field appears
                // multiple times on the wire, the parser merges the messages
                // (each sub-field merged) rather than replacing wholesale.
                if let SingularKind::Message(_) = sk {
                    if let Some(Value::Message(_)) = self.fields.get(&number) {
                        // This member already holds the oneof, so no sibling is
                        // set and the clear below has nothing to do. Merging in
                        // place keeps a partially merged value on error, which
                        // is what the owned decoder leaves behind.
                        if let Some(oi) = oneof_index {
                            self.clear_other_oneof_members(oi, number);
                        }
                        // Decode the new bytes into the existing message.
                        return self.merge_into_existing_message::<LENIENT>(number, tag, buf, ctx);
                    }
                }
                // Decode before clearing: a replacement that fails to decode
                // must leave the oneof member that is currently set intact.
                let v = self.decode_element::<LENIENT>(sk, tag, buf, ctx)?;
                self.unsorted_maps |=
                    matches!(&v, Value::Message(m) if m.unsorted_maps || m.undecoded);
                self.had_undecoded |= as_message(&v).is_some_and(|m| m.had_undecoded);
                // Oneof semantics: setting any member clears all other members
                // of the same oneof. Synthetic oneofs (proto3 `optional`) have
                // a single member so this is a no-op for them.
                if let Some(oi) = oneof_index {
                    self.replace_other_oneof_members::<LENIENT>(oi, number);
                }
                self.fields.insert(number, v);
            }
            FieldKind::List(sk) => {
                self.merge_list_field::<LENIENT>(number, sk, enum_type, tag, buf, ctx)?;
            }
            FieldKind::Map { key, value } => {
                self.merge_map_field::<LENIENT>(number, key, value, tag, buf, ctx)?;
            }
        }
        Ok(())
    }

    /// [`clear_other_oneof_members`](Self::clear_other_oneof_members) for a
    /// decode. With `LENIENT`, note a member that had an undecoded field.
    fn replace_other_oneof_members<const LENIENT: bool>(&mut self, oi: u16, keep_number: u32) {
        if LENIENT && !self.other_undecoded {
            let md = self.pool.message(self.msg_idx);
            let other = other_oneof_member(&self.fields, md, oi, keep_number);
            self.other_undecoded = other
                .and_then(|n| as_message(self.fields.get(&n)?))
                .is_some_and(|m| m.had_undecoded);
        }
        self.clear_other_oneof_members(oi, keep_number);
    }

    /// Clear every set member of oneof `oi` except `keep_number`.
    pub(crate) fn clear_other_oneof_members(&mut self, oi: u16, keep_number: u32) {
        // Borrow through `pool` so the field map can be mutated separately.
        let md = self.pool.message(self.msg_idx);
        // Usually at most one other member is set.
        while let Some(n) = other_oneof_member(&self.fields, md, oi, keep_number) {
            self.fields.remove(&n);
        }
    }

    /// Merge new wire bytes for a singular message field into the existing
    /// `Value::Message` at `number`, instead of replacing it.
    fn merge_into_existing_message<const LENIENT: bool>(
        &mut self,
        number: u32,
        tag: Tag,
        buf: &mut impl Buf,
        ctx: DecodeContext<'_>,
    ) -> Result<(), DecodeError> {
        let ctx = ctx.descend()?;
        // Take the existing message out of the map so we can borrow `self`
        // immutably for the descriptor lookup while merging into it.
        let Some(Value::Message(mut existing)) = self.fields.remove(&number) else {
            // Caller checked this — defensive.
            return Ok(());
        };
        let result = Self::merge_message_wire::<LENIENT>(&mut existing, tag, buf, ctx);
        // Put the (possibly partially-merged) message back regardless of
        // outcome, so a decode error doesn't silently drop earlier data.
        self.unsorted_maps |= existing.unsorted_maps || existing.undecoded;
        self.had_undecoded |= existing.had_undecoded;
        self.fields.insert(number, Value::Message(existing));
        result
    }

    fn merge_list_field<const LENIENT: bool>(
        &mut self,
        number: u32,
        elem: SingularKind,
        enum_type: Option<EnumType>,
        tag: Tag,
        buf: &mut impl Buf,
        ctx: DecodeContext<'_>,
    ) -> Result<(), DecodeError> {
        if let SingularKind::Enum(eidx) = elem {
            if enum_type.unwrap_or_else(|| self.pool.enumeration(eidx).enum_type())
                == EnumType::Closed
            {
                return self.merge_closed_enum_list::<LENIENT>(number, eidx, tag, buf, ctx);
            }
        }
        if tag.wire_type() == WireType::LengthDelimited && is_packable(elem) {
            // Packed encoding: a length-delimited blob of consecutive elements.
            let len = decode_varint(buf)?;
            let len = usize::try_from(len).map_err(|_| DecodeError::MessageTooLarge)?;
            if buf.remaining() < len {
                return Err(DecodeError::UnexpectedEof);
            }
            let mut packed = buf.copy_to_bytes(len);
            if LENIENT {
                // All of it has to decode before the first element is stored.
                let mut check = packed.clone();
                while check.has_remaining() {
                    decode_packed_element(elem, number, &mut check)?;
                }
            }
            let list = self.list_mut(number);
            // A fixed-width payload holds exactly `len / width` elements, so
            // reserve for them once. Each decoded `Value` is larger than its 4
            // or 8 wire bytes, so the reservation is capped by the remaining
            // element-memory budget, the same bound the loop below enforces.
            if let Some(width) = fixed_width(elem) {
                let elements = len / width;
                let additional = ctx
                    .remaining_element_memory()
                    .map_or(elements, |remaining| {
                        elements.min(remaining / core::mem::size_of::<Value>())
                    });
                list.reserve(additional);
            }
            while packed.has_remaining() {
                // Charged, unlike the generated decoder: that exemption is
                // sized for a `Vec<i32>`, and this store is a `Vec<Value>`.
                // See `DecodeContext::register_element_memory`.
                ctx.register_element_memory(core::mem::size_of::<Value>())?;
                list.push(decode_packed_element(elem, number, &mut packed)?);
            }
            return Ok(());
        }
        // Unpacked: decode one element.
        let mut v = self.decode_element_no_alias::<LENIENT>(elem, tag, buf, ctx)?;
        if let Value::Message(m) = &mut v {
            m.sort_maps::<LENIENT>();
            self.had_undecoded |= m.had_undecoded;
        }
        ctx.register_element_memory(core::mem::size_of::<Value>())?;
        self.list_mut(number).push(v);
        Ok(())
    }

    /// The elements of a repeated field, to add to.
    fn list_mut(&mut self, number: u32) -> &mut Vec<Value> {
        let value = self
            .fields
            .get_or_insert_with(number, || Value::List(Vec::new()));
        // Only `field_mut` can have stored anything else.
        if !matches!(value, Value::List(_)) {
            *value = Value::List(Vec::new());
        }
        let Value::List(list) = value else {
            unreachable!()
        };
        list
    }

    fn merge_closed_enum_list<const LENIENT: bool>(
        &mut self,
        number: u32,
        eidx: EnumIndex,
        tag: Tag,
        buf: &mut impl Buf,
        ctx: DecodeContext<'_>,
    ) -> Result<(), DecodeError> {
        if tag.wire_type() == WireType::LengthDelimited {
            let len = decode_varint(buf)?;
            let len = usize::try_from(len).map_err(|_| DecodeError::MessageTooLarge)?;
            if buf.remaining() < len {
                return Err(DecodeError::UnexpectedEof);
            }
            let mut packed = buf.copy_to_bytes(len);
            if LENIENT {
                // As in `merge_list_field`.
                let mut check = packed.clone();
                while check.has_remaining() {
                    decode_int32(&mut check)?;
                }
            }
            while packed.has_remaining() {
                let raw = decode_int32(&mut packed)?;
                if self.enum_value_is_known(eidx, Some(EnumType::Closed), raw) {
                    // Same charge `merge_list_field` applies; this is a
                    // parallel implementation of the same work.
                    ctx.register_element_memory(core::mem::size_of::<Value>())?;
                    self.list_mut(number).push(Value::EnumNumber(raw));
                } else {
                    self.record_unknown_enum(number, raw, ctx)?;
                }
            }
        } else {
            let raw = decode_int32(buf)?;
            if self.enum_value_is_known(eidx, Some(EnumType::Closed), raw) {
                ctx.register_element_memory(core::mem::size_of::<Value>())?;
                self.list_mut(number).push(Value::EnumNumber(raw));
            } else {
                self.record_unknown_enum(number, raw, ctx)?;
            }
        }
        Ok(())
    }

    fn merge_map_field<const LENIENT: bool>(
        &mut self,
        number: u32,
        key_ty: ScalarType,
        value_kind: SingularKind,
        tag: Tag,
        buf: &mut impl Buf,
        ctx: DecodeContext<'_>,
    ) -> Result<(), DecodeError> {
        // A map entry is a length-delimited message with fields 1 (key) and
        // 2 (value).
        if tag.wire_type() != WireType::LengthDelimited {
            // Unexpected wire type — skip and preserve as unknown.
            self.unknown.push(decode_unknown_field(tag, buf, ctx)?);
            return Ok(());
        }
        if let SingularKind::Enum(eidx) = value_kind {
            let enum_type = self
                .field_or_extension(number)
                .and_then(FieldDescriptor::enum_type);
            if enum_type.unwrap_or_else(|| self.pool.enumeration(eidx).enum_type())
                == EnumType::Closed
            {
                return self.merge_closed_enum_map_field(number, key_ty, eidx, buf, ctx);
            }
        }
        let len = decode_varint(buf)?;
        let len = usize::try_from(len).map_err(|_| DecodeError::MessageTooLarge)?;
        if buf.remaining() < len {
            return Err(DecodeError::UnexpectedEof);
        }
        let mut entry = buf.copy_to_bytes(len);
        let mut key: Option<MapKey> = None;
        let mut value: Option<Value> = None;
        while entry.has_remaining() {
            let entry_tag = Tag::decode(&mut entry)?;
            match entry_tag.field_number() {
                1 => {
                    // Key and value tags must carry the wire type of the
                    // declared type, as in the owned map codec.
                    check_wire_type(entry_tag, map_key_wire_type(key_ty))?;
                    key = Some(decode_map_key(key_ty, entry_tag, &mut entry)?);
                }
                2 => {
                    check_wire_type(entry_tag, singular_wire_type(value_kind, false))?;
                    // No `descend()` for the entry itself. A message-typed
                    // value descends once inside `decode_element_no_alias`,
                    // and that single level is what the owned decoder
                    // (`map_codec`) and the view decoder each spend on a
                    // message-valued map entry. Charging a second one here
                    // would make this decoder reject map nesting the other
                    // two accept, which the infallible
                    // `ReflectMessage::to_dynamic` cannot report.
                    match &mut value {
                        // Proto merge semantics, as in the owned map codec: a
                        // repeated message value within one entry merges into
                        // the message decoded so far rather than replacing it.
                        // (Only reachable for a message-kind value — the kind
                        // is fixed per field.) The `descend` here mirrors the
                        // one inside `decode_element_no_alias`, so every
                        // occurrence decodes at the same depth.
                        Some(Value::Message(existing)) => {
                            Self::merge_message_wire::<LENIENT>(
                                existing,
                                entry_tag,
                                &mut entry,
                                ctx.descend()?,
                            )?;
                        }
                        // First occurrence, or any scalar/enum value (last wins).
                        _ => {
                            value = Some(self.decode_element_no_alias::<LENIENT>(
                                value_kind, entry_tag, &mut entry, ctx,
                            )?);
                        }
                    }
                }
                _ => skip_field_depth(entry_tag, &mut entry, ctx.depth())?,
            }
        }
        let k = key.unwrap_or_else(|| default_map_key(key_ty));
        let mut v = value.unwrap_or_else(|| default_value(value_kind, &self.pool));
        if let Value::Message(m) = &mut v {
            m.sort_maps::<LENIENT>();
            self.had_undecoded |= m.had_undecoded;
        }
        ctx.register_element_memory(
            core::mem::size_of::<MapKey>() + core::mem::size_of::<Value>(),
        )?;
        self.unsorted_maps = true;
        match self
            .fields
            .get_or_insert_with(number, || Value::Map(MapValue::new()))
        {
            Value::Map(m) => {
                m.push_unsorted(k, v);
            }
            other => {
                let mut m = MapValue::new();
                m.push_unsorted(k, v);
                *other = Value::Map(m);
            }
        }
        Ok(())
    }

    fn merge_closed_enum_map_field(
        &mut self,
        number: u32,
        key_ty: ScalarType,
        eidx: EnumIndex,
        buf: &mut impl Buf,
        ctx: DecodeContext<'_>,
    ) -> Result<(), DecodeError> {
        let len = decode_varint(buf)?;
        let len = usize::try_from(len).map_err(|_| DecodeError::MessageTooLarge)?;
        if buf.remaining() < len {
            return Err(DecodeError::UnexpectedEof);
        }
        let entry = buf.copy_to_bytes(len);
        let mut entry_buf = entry.clone();
        let mut key: Option<MapKey> = None;
        let mut value: Option<Value> = None;
        let mut value_unknown = false;
        while entry_buf.has_remaining() {
            let entry_tag = Tag::decode(&mut entry_buf)?;
            match entry_tag.field_number() {
                1 => {
                    check_wire_type(entry_tag, map_key_wire_type(key_ty))?;
                    key = Some(decode_map_key(key_ty, entry_tag, &mut entry_buf)?);
                }
                2 => {
                    check_wire_type(entry_tag, WireType::Varint)?;
                    let raw = decode_int32(&mut entry_buf)?;
                    if self.enum_value_is_known(eidx, Some(EnumType::Closed), raw) {
                        value = Some(Value::EnumNumber(raw));
                        value_unknown = false;
                    } else {
                        value = None;
                        value_unknown = true;
                    }
                }
                _ => skip_field_depth(entry_tag, &mut entry_buf, ctx.depth())?,
            }
        }
        if value_unknown {
            self.record_unknown(
                number,
                UnknownFieldData::LengthDelimited(entry.to_vec()),
                ctx,
            )?;
            return Ok(());
        }
        let k = key.unwrap_or_else(|| default_map_key(key_ty));
        let v = value.unwrap_or_else(|| default_value(SingularKind::Enum(eidx), &self.pool));
        // Same charge the ordinary map path applies; this parallel
        // closed-enum implementation has to make it too, or a
        // `map<K, ClosedEnum>` decodes with no ceiling at all.
        ctx.register_element_memory(
            core::mem::size_of::<MapKey>() + core::mem::size_of::<Value>(),
        )?;
        self.unsorted_maps = true;
        match self
            .fields
            .get_or_insert_with(number, || Value::Map(MapValue::new()))
        {
            Value::Map(m) => {
                m.push_unsorted(k, v);
            }
            other => {
                let mut m = MapValue::new();
                m.push_unsorted(k, v);
                *other = Value::Map(m);
            }
        }
        Ok(())
    }

    /// Decode one singular element. Borrows `self` immutably so the caller
    /// can hold a mutable borrow on `self.fields`.
    fn decode_element<const LENIENT: bool>(
        &self,
        kind: SingularKind,
        tag: Tag,
        buf: &mut impl Buf,
        ctx: DecodeContext<'_>,
    ) -> Result<Value, DecodeError> {
        self.decode_element_no_alias::<LENIENT>(kind, tag, buf, ctx)
    }

    /// Decode one singular element. Named to distinguish call sites where
    /// the borrow checker can't see that no aliasing occurs.
    fn decode_element_no_alias<const LENIENT: bool>(
        &self,
        kind: SingularKind,
        tag: Tag,
        buf: &mut impl Buf,
        ctx: DecodeContext<'_>,
    ) -> Result<Value, DecodeError> {
        match kind {
            SingularKind::Scalar(s) => decode_scalar(s, tag.wire_type(), buf),
            SingularKind::Enum(_) => {
                // Enums are int32 varints on the wire.
                Ok(Value::EnumNumber(decode_int32(buf)?))
            }
            SingularKind::Message(midx) => {
                let mut nested = DynamicMessage::new(Arc::clone(&self.pool), midx);
                Self::merge_message_wire::<LENIENT>(&mut nested, tag, buf, ctx.descend()?)?;
                Ok(Value::Message(nested))
            }
        }
    }

    /// Merge one length-delimited or group-encoded occurrence of a message
    /// field from `buf` into `nested`. `ctx` is the nested message's own
    /// (already descended) context.
    fn merge_message_wire<const LENIENT: bool>(
        nested: &mut DynamicMessage,
        tag: Tag,
        buf: &mut impl Buf,
        ctx: DecodeContext<'_>,
    ) -> Result<(), DecodeError> {
        match tag.wire_type() {
            WireType::LengthDelimited => {
                let len = decode_varint(buf)?;
                let len = usize::try_from(len).map_err(|_| DecodeError::MessageTooLarge)?;
                if buf.remaining() < len {
                    return Err(DecodeError::UnexpectedEof);
                }
                let mut sub = buf.copy_to_bytes(len);
                if LENIENT {
                    // After this, the merge can't stop halfway.
                    let mut rest = &sub[..];
                    while !rest.is_empty() {
                        let tag = Tag::decode(&mut rest)?;
                        skip_record(tag, &mut rest, MAX_OPEN_GROUPS)?;
                    }
                }
                nested.merge_buf::<LENIENT>(&mut sub, ctx)
            }
            WireType::StartGroup => nested.merge_group::<LENIENT>(buf, tag.field_number(), ctx),
            _ => Err(DecodeError::WireTypeMismatch {
                field_number: tag.field_number(),
                expected: WireType::LengthDelimited as u8,
                actual: tag.wire_type() as u8,
            }),
        }
    }

    // ── Encode ──────────────────────────────────────────────────────────────

    /// Encode this message into `buf`.
    ///
    /// A stored `Value` whose shape does not match its field descriptor —
    /// only reachable by bypassing [`try_set`]'s validation via
    /// [`field_by_number_mut`](Self::field_by_number_mut) /
    /// [`field_mut`](Self::field_mut) — is silently omitted, as the whole
    /// field: one invalid element suppresses its entire repeated/map field.
    /// A nested `Value::Message` counts as invalid unless it lives in this
    /// message's own [`DescriptorPool`] instance (pointer identity, not
    /// full-name equality); `try_set` guarantees that by adopting foreign
    /// messages on the way in, so only the `field_mut` bypass can leave one
    /// here. [`encoded_len`](Self::encoded_len) applies the same rule, so
    /// length and bytes always agree. The JSON serializer represents the same
    /// invalid values as `null` rather than omitting the field.
    ///
    /// # Panics
    ///
    /// Panics if the encoded size exceeds the 2 GiB protobuf limit
    /// ([`buffa::MAX_MESSAGE_BYTES`]): no conforming decoder — including
    /// buffa's own — would accept the output. See
    /// [`try_encode`](Self::try_encode) for the error-returning variant.
    ///
    /// [`try_set`]: crate::reflect::ReflectMessageMut::try_set
    pub fn encode(&self, buf: &mut impl buffa::EncodeSink) {
        self.try_encode(buf)
            .unwrap_or_else(|_| buffa::encode_size_overflow())
    }

    /// Encode, returning an error instead of panicking if the encoded size
    /// exceeds the 2 GiB protobuf limit ([`buffa::MAX_MESSAGE_BYTES`]).
    ///
    /// On `Err`, nothing is written to `buf`.
    ///
    /// # Errors
    ///
    /// Returns [`buffa::EncodeError::MessageTooLarge`] if the encoded size
    /// exceeds the limit.
    pub fn try_encode(&self, buf: &mut impl buffa::EncodeSink) -> Result<(), buffa::EncodeError> {
        let mut cache = SizeCache::new();
        Self::checked_encode_size(self.compute_size(&mut cache))?;
        self.write_to(&mut cache, buf);
        Ok(())
    }

    /// Write this message with the sizes that [`compute_size`](Self::compute_size)
    /// put into `cache`. The caller must have checked the total against the
    /// 2 GiB limit.
    fn write_to(&self, cache: &mut SizeCache, buf: &mut impl buffa::EncodeSink) {
        for (&number, value) in self.fields.iter() {
            // Skip if neither the descriptor nor the extension index
            // recognizes this number anymore (defensive — the fields map
            // should be in sync with the descriptor).
            if let Some(fd) = self.field_or_extension(number) {
                if should_skip_on_encode(fd, value) {
                    continue;
                }
                encode_field(fd, value, &self.pool, cache, buf);
            }
        }
        self.unknown.write_to(buf);
    }

    /// Encode this message to a fresh `Vec<u8>`.
    ///
    /// # Panics
    ///
    /// Panics if the encoded size exceeds the 2 GiB protobuf limit
    /// ([`buffa::MAX_MESSAGE_BYTES`]). See
    /// [`try_encode_to_vec`](Self::try_encode_to_vec) for the
    /// error-returning variant.
    #[must_use]
    pub fn encode_to_vec(&self) -> Vec<u8> {
        self.try_encode_to_vec()
            .unwrap_or_else(|_| buffa::encode_size_overflow())
    }

    /// Encode to a fresh `Vec<u8>`, returning an error instead of panicking
    /// if the encoded size exceeds the 2 GiB protobuf limit
    /// ([`buffa::MAX_MESSAGE_BYTES`]).
    ///
    /// # Errors
    ///
    /// Returns [`buffa::EncodeError::MessageTooLarge`] if the encoded size
    /// exceeds the limit.
    pub fn try_encode_to_vec(&self) -> Result<Vec<u8>, buffa::EncodeError> {
        let mut cache = SizeCache::new();
        let len = Self::checked_encode_size(self.compute_size(&mut cache))?;
        let mut buf = Vec::with_capacity(len);
        self.write_to(&mut cache, &mut buf);
        Ok(buf)
    }

    /// Validate an encoded size against the 2 GiB protobuf limit.
    ///
    /// The descriptor-driven codec computes sizes in `usize`, which is exact on
    /// 64-bit hosts — unlike the generated codec there is no `u32` arithmetic
    /// to saturate. This adapts the `usize`
    /// domain onto the shared [`buffa::checked_encode_size`] guard (via
    /// [`buffa::saturate_size`], so a value past `u32::MAX` still trips the
    /// check) rather than restating the comparison here.
    fn checked_encode_size(len: usize) -> Result<usize, buffa::EncodeError> {
        buffa::checked_encode_size(buffa::saturate_size(len as u64))?;
        Ok(len)
    }

    /// Compute the encoded length.
    ///
    /// Applies the same invalid-value omission rule as
    /// [`encode`](Self::encode), so the result always matches the bytes
    /// `encode` writes.
    ///
    /// Unlike [`Message::encoded_len`](buffa::Message::encoded_len), this
    /// does **not** enforce the 2 GiB limit: the `usize` result is exact
    /// (there is no `u32` saturation that could turn an over-limit size
    /// into a lie), so the check lives only in the encode entry points.
    /// Use [`try_encode_to_vec`](Self::try_encode_to_vec) or compare
    /// against [`buffa::MAX_MESSAGE_BYTES`] if you need the guard before
    /// writing.
    #[must_use]
    pub fn encoded_len(&self) -> usize {
        self.compute_size(&mut SizeCache::new())
    }

    /// Compute the encoded length, and put the length of each nested message
    /// and map entry into `cache` for [`write_to`](Self::write_to), which
    /// consumes them in the same order.
    fn compute_size(&self, cache: &mut SizeCache) -> usize {
        let mut len = self.unknown.encoded_len();
        for (&number, value) in self.fields.iter() {
            if let Some(fd) = self.field_or_extension(number) {
                if should_skip_on_encode(fd, value) {
                    continue;
                }
                len += encoded_field_len(fd, value, &self.pool, cache);
            }
        }
        len
    }

    // ── Bridge ──────────────────────────────────────────────────────────────

    /// Build a dynamic snapshot of a generated message via wire round-trip,
    /// resolving the descriptor from the type's [`MessageName`].
    ///
    /// The descriptor is looked up by [`M::FULL_NAME`](MessageName::FULL_NAME),
    /// so the caller does not resolve a [`MessageIndex`] by hand, and a pool
    /// that lacks the type, or whose descriptor rejects the encoded bytes,
    /// surfaces as an error rather than a panic.
    ///
    /// Only decode failures are detected. Wire-compatible schema drift — a
    /// renamed field, a removed field, `int32` widened to `int64` — decodes
    /// cleanly; a removed field lands in the snapshot's unknown fields rather
    /// than erroring.
    ///
    /// # Errors
    ///
    /// - [`BridgeError::MessageNotFound`] if `pool` carries no message named
    ///   `M::FULL_NAME`.
    /// - [`BridgeError::MessageTooLarge`] if `msg` encodes past the 2 GiB
    ///   protobuf limit ([`buffa::MAX_MESSAGE_BYTES`]).
    /// - [`BridgeError::Decode`] if the encoded bytes fail to decode against
    ///   the pool's descriptor of that name (the pool and the generated
    ///   `Message` impl disagree about the schema). A received message can
    ///   also cause this, with a `string` that isn't UTF-8 under
    ///   `strict_utf8_mapping` or a malformed extension. The decode keeps the
    ///   default recursion limit of
    ///   [`DecodeOptions::new`](buffa::DecodeOptions::new), so a message
    ///   nested deeper than that also fails. Its element-memory and
    ///   unknown-field budgets scale with the encoded length, matching the
    ///   generated [`ReflectMessage::to_dynamic`] path for process-owned
    ///   bytes.
    pub fn try_from_message<M: Message + MessageName>(
        msg: &M,
        pool: Arc<DescriptorPool>,
    ) -> Result<Self, BridgeError> {
        let Some(msg_idx) = pool.message_index(M::FULL_NAME) else {
            return Err(BridgeError::MessageNotFound {
                full_name: M::FULL_NAME.to_owned(),
            });
        };
        let bytes = msg
            .try_encode_to_vec()
            .map_err(|_| BridgeError::MessageTooLarge {
                full_name: M::FULL_NAME.to_owned(),
            })?;
        Self::bridge_decode(pool, msg_idx, &bytes).map_err(|source| BridgeError::Decode {
            full_name: M::FULL_NAME.to_owned(),
            source,
        })
    }

    /// Build a dynamic snapshot of a generated message via wire round-trip
    /// against an explicit descriptor.
    ///
    /// Prefer [`try_from_message`](Self::try_from_message) when `M`
    /// implements [`MessageName`]; this variant serves callers that already
    /// hold the [`MessageIndex`], or that bridge a type into a descriptor
    /// registered under a different name.
    ///
    /// `msg_idx` must have been obtained from `pool`. A [`MessageIndex`] does
    /// not carry pool identity, so this method cannot verify that association:
    /// a foreign index whose ordinal exists in `pool` silently selects that
    /// pool's descriptor at the same ordinal.
    ///
    /// Only decode failures are detected; wire-compatible schema drift
    /// decodes cleanly, as described by
    /// [`try_from_message`](Self::try_from_message).
    ///
    /// # Errors
    ///
    /// Returns a [`DecodeError`] if the encoded bytes fail to decode against
    /// `msg_idx`'s descriptor — a mismatch between the descriptor in the pool
    /// and the generated `Message` impl — or
    /// [`DecodeError::MessageTooLarge`] if `msg` encodes past the 2 GiB
    /// protobuf limit ([`buffa::MAX_MESSAGE_BYTES`]). A received message can
    /// also cause a decode failure, with a `string` that isn't UTF-8 under
    /// `strict_utf8_mapping` or a malformed extension.
    ///
    /// The decode keeps the default recursion limit of
    /// [`DecodeOptions::new`](buffa::DecodeOptions::new), so a message nested
    /// deeper than that fails with [`DecodeError::RecursionLimitExceeded`];
    /// the element-memory and unknown-field budgets scale with the encoded
    /// length, because the bytes are the process's own (see
    /// [`DecodeOptions`](buffa::DecodeOptions) for what those budgets guard
    /// against).
    ///
    /// # Panics
    ///
    /// Panics if `msg_idx`'s ordinal is out of range for `pool`, either while
    /// decoding fields in this call or, when `msg` encodes no fields, on the
    /// first later use that resolves the returned message's descriptor, such
    /// as [`ReflectMessage::message_descriptor`]. This is the cross-pool
    /// hazard documented by [`DescriptorPool::message`]; use
    /// [`try_from_message`](Self::try_from_message) when the generated type
    /// implements [`MessageName`].
    pub fn try_from_message_with_index<M: Message>(
        msg: &M,
        pool: Arc<DescriptorPool>,
        msg_idx: MessageIndex,
    ) -> Result<Self, DecodeError> {
        // An over-limit message cannot become valid wire bytes; surface the
        // mirror decode error instead of panicking inside a fallible API,
        // the same rule `to_message` applies in the other direction.
        let bytes = msg
            .try_encode_to_vec()
            .map_err(|_| DecodeError::MessageTooLarge)?;
        Self::bridge_decode(pool, msg_idx, &bytes)
    }

    /// Build a dynamic snapshot of a generated message via wire round-trip.
    ///
    /// A field that doesn't decode against the descriptor stays as an unknown
    /// field of the message that directly contains it. A received message can
    /// have one: a `string` that isn't UTF-8 under `strict_utf8_mapping`, a
    /// malformed extension, or a message that is nested deeper than the default
    /// recursion limit. Generated reflection bridges use this method; reach for
    /// [`try_from_message`](Self::try_from_message) when the pool is loaded at
    /// runtime and may not match the generated code.
    ///
    /// # Undecoded fields
    ///
    /// Reflection on the snapshot can then show less than `msg` has, or
    /// something else. A check that must see every field should use
    /// [`try_from_message`](Self::try_from_message), or reject a snapshot whose
    /// [`has_undecoded_fields`](Self::has_undecoded_fields) is `true`:
    ///
    /// - A singular field, or a oneof, whose last value doesn't decode is not
    ///   set, whatever came before. A message field keeps the parts that decode.
    /// - A repeated field lacks the elements that don't decode.
    /// - A map lacks the entries that don't decode, so it hides a message whose
    ///   key isn't UTF-8, and can show an earlier entry with the same key.
    /// - The recursion limit of [`RECURSION_LIMIT`](buffa::RECURSION_LIMIT)
    ///   levels is for the whole snapshot. Generated code can read deeper
    ///   messages: it starts anew for each extension, and
    ///   [`DecodeOptions`](buffa::DecodeOptions) can raise the limit.
    ///
    /// Encoding the snapshot writes the undecoded fields after the others. So the
    /// elements of a repeated field can change their order, and so can the parts
    /// of a message field that came in several. JSON leaves undecoded fields out.
    /// To set, clear or take a field drops what was kept of it, but a change
    /// through [`field_mut`](Self::field_mut) doesn't.
    ///
    /// # Panics
    ///
    /// Panics (inside `encode_to_vec`) if `msg`'s encoded size exceeds the 2 GiB
    /// protobuf limit ([`buffa::MAX_MESSAGE_BYTES`]). It is also subject to the
    /// cross-pool hazard described by
    /// [`try_from_message_with_index`](Self::try_from_message_with_index):
    /// `msg_idx` must come from `pool`.
    #[must_use]
    pub fn from_message<M: Message>(
        msg: &M,
        pool: Arc<DescriptorPool>,
        msg_idx: MessageIndex,
    ) -> Self {
        let bytes = msg.encode_to_vec();
        Self::bridge_decode(Arc::clone(&pool), msg_idx, &bytes)
            .unwrap_or_else(|_| Self::bridge_decode_by_field(&pool, msg_idx, &bytes))
    }

    /// Like [`bridge_decode`](Self::bridge_decode), but keeps each field that
    /// doesn't decode as an unknown field. Generated views call it.
    #[doc(hidden)]
    pub fn bridge_decode_by_field(
        pool: &Arc<DescriptorPool>,
        msg_idx: MessageIndex,
        bytes: &[u8],
    ) -> Self {
        let options = buffa::DecodeOptions::new()
            .with_unknown_field_limit(usize::MAX)
            .with_element_memory_limit(usize::MAX);
        Self::decode_by_field(pool, msg_idx, bytes, &options)
            .expect("a message's own encoding is well-formed")
    }

    /// Decode a message's own encoding, and keep each field that doesn't decode
    /// as an unknown field. Fails if the memory limits of `options` are reached.
    fn decode_by_field(
        pool: &Arc<DescriptorPool>,
        msg_idx: MessageIndex,
        bytes: &[u8],
        options: &buffa::DecodeOptions,
    ) -> Result<Self, DecodeError> {
        let limit = core::cell::Cell::new(options.unknown_field_limit());
        let elem_budget = core::cell::Cell::new(options.element_memory_limit());
        let ctx =
            DecodeContext::new(options.recursion_limit(), &limit).with_element_memory(&elem_budget);
        let mut message = Self::new(Arc::clone(pool), msg_idx);
        message.merge_buf::<true>(&mut Bytes::copy_from_slice(bytes), ctx)?;
        message.sort_maps::<true>();
        Ok(message)
    }

    /// Decode bytes the bridge just produced from a generated message.
    ///
    /// The bytes are the process's own, so the fixed untrusted-input memory
    /// budgets of [`DecodeOptions::new`](buffa::DecodeOptions::new) can reject
    /// a valid round-trip: the source and dynamic representations measure the
    /// same message in different units. Scale both bounds with the encoded
    /// length using the policy already established by generated
    /// [`ReflectMessage::to_dynamic`]. This avoids false rejections while
    /// keeping the second representation bounded. The recursion limit stays,
    /// since it bounds the decoder's own stack rather than the input.
    fn bridge_decode(
        pool: Arc<DescriptorPool>,
        msg_idx: MessageIndex,
        bytes: &[u8],
    ) -> Result<Self, DecodeError> {
        let (element_memory_limit, unknown_field_limit) = Self::bridge_memory_limits(bytes.len());
        let options = buffa::DecodeOptions::new()
            .with_element_memory_limit(element_memory_limit)
            .with_unknown_field_limit(unknown_field_limit);
        Self::decode_with_options(pool, msg_idx, bytes, &options)
    }

    /// Element-memory budget per encoded byte for the bridge re-decode.
    ///
    /// The dynamic decoder charges `size_of::<Value>()` per scalar and
    /// `size_of::<MapKey>() + size_of::<Value>()` per map entry, and the
    /// smallest wire encoding of either is one byte, so this factor bounds
    /// the dynamic footprint of any message the process encoded itself. The
    /// generated view conversion (`buffa-codegen/src/reflect_view.rs`) uses
    /// the same factor; the assertion below keeps both honest if `Value`
    /// widens.
    const BRIDGE_ELEMENT_BYTES_PER_ENCODED_BYTE: usize = 128;

    fn bridge_memory_limits(encoded_len: usize) -> (usize, usize) {
        const _: () = {
            assert!(
                core::mem::size_of::<Value>()
                    <= DynamicMessage::BRIDGE_ELEMENT_BYTES_PER_ENCODED_BYTE
            );
            assert!(
                core::mem::size_of::<MapKey>() + core::mem::size_of::<Value>()
                    <= 2 * DynamicMessage::BRIDGE_ELEMENT_BYTES_PER_ENCODED_BYTE
            );
        };
        (
            encoded_len
                .saturating_mul(Self::BRIDGE_ELEMENT_BYTES_PER_ENCODED_BYTE)
                .max(buffa::DEFAULT_ELEMENT_MEMORY_LIMIT),
            encoded_len.max(buffa::DEFAULT_UNKNOWN_FIELD_LIMIT),
        )
    }

    /// Reconstitute a generated message from this dynamic snapshot.
    ///
    /// The element-memory limit is 128 bytes for each encoded byte, or
    /// [`DEFAULT_ELEMENT_MEMORY_LIMIT`](buffa::DEFAULT_ELEMENT_MEMORY_LIMIT) if
    /// that is larger. It covers the elements of repeated and map fields. The
    /// singular messages that `M` stores behind a pointer have a limit of their
    /// own, which is the same, but at least 256 MiB.
    ///
    /// So the result can use much more memory than the snapshot: an empty
    /// message in a oneof is about 4 encoded bytes and takes the `size_of` of its
    /// Rust type. To choose the limits, for example for a snapshot of untrusted
    /// input, use [`to_message_with_options`](Self::to_message_with_options).
    ///
    /// # Errors
    ///
    /// Returns a [`DecodeError`] if the encoded bytes cannot be decoded into
    /// `M`: a descriptor mismatch between the pool and the generated type, or
    /// [`DecodeError::ElementMemoryLimitExceeded`] if it is over one of these
    /// limits.
    pub fn to_message<M: Message + Default>(&self) -> Result<M, DecodeError> {
        let bytes = self.encode_for_bridge()?;
        // The bytes are the process's own, so scale the budgets exactly as the
        // inbound bridge does: the fixed untrusted-input limits could reject a
        // snapshot the bridge itself admitted.
        let (element_memory_limit, unknown_field_limit) = Self::bridge_memory_limits(bytes.len());
        let elements = core::cell::Cell::new(element_memory_limit);
        // The element factor is too small for a wide message in a oneof, which
        // can be a few encoded bytes. A fixed floor lets those through without
        // raising what a larger input can reach.
        let boxed_messages = core::cell::Cell::new(element_memory_limit.max(256 << 20));
        let unknown_fields = core::cell::Cell::new(unknown_field_limit);
        let ctx = buffa::DecodeContext::new(buffa::RECURSION_LIMIT, &unknown_fields)
            .with_element_memory(&elements)
            .with_boxed_message_memory(&boxed_messages);
        let mut msg = M::default();
        msg.merge(&mut bytes.as_slice(), ctx)?;
        Ok(msg)
    }

    /// [`to_message`](Self::to_message) with the limits in `options`, which
    /// apply as they do to [`DecodeOptions::decode_from_slice`].
    ///
    /// One element-memory limit covers elements and singular messages behind a
    /// pointer, and it is not raised for a large snapshot. So
    /// `DecodeOptions::new()` can reject a snapshot that `to_message` converts.
    ///
    /// # Errors
    ///
    /// Returns a [`DecodeError`] if the encoded bytes cannot be decoded into
    /// `M` under `options`.
    ///
    /// [`DecodeOptions::decode_from_slice`]: buffa::DecodeOptions::decode_from_slice
    pub fn to_message_with_options<M: Message>(
        &self,
        options: &buffa::DecodeOptions,
    ) -> Result<M, DecodeError> {
        options.decode_from_slice(&self.encode_for_bridge()?)
    }

    /// An over-limit snapshot cannot become valid wire bytes; surface the
    /// mirror decode error instead of panicking inside a fallible API.
    fn encode_for_bridge(&self) -> Result<Vec<u8>, DecodeError> {
        self.try_encode_to_vec()
            .map_err(|_| DecodeError::MessageTooLarge)
    }

    // ── Direct field access ─────────────────────────────────────────────────

    /// Look up a field value by field number, if present.
    #[must_use]
    pub fn field_by_number(&self, number: u32) -> Option<&Value> {
        self.fields.get(&number)
    }

    /// Iterates over this message's set fields, yielding each field's
    /// descriptor and its stored [`Value`].
    ///
    /// Items borrow from `&self`, so a nested `Value::Message` can outlive
    /// the iteration: a non-recursive walk can push it onto a worklist and
    /// read it later. The callback of
    /// [`for_each_set`](ReflectMessage::for_each_set) does not allow that,
    /// because the `ValueRef<'_>` it receives is valid only for the call. To
    /// borrow a single field's value, use
    /// [`field_by_number`](Self::field_by_number).
    ///
    /// Presence follows the same rule as `for_each_set`. Unknown fields are
    /// excluded, even one that has a `FieldDescriptor` but
    /// [didn't decode](Self::has_undecoded_fields); read them through
    /// [`unknown_fields`](ReflectMessage::unknown_fields). Extensions are
    /// yielded alongside declared fields, matching protobuf-go's
    /// `Message.Range`; `message_descriptor().field(fd.number())` returns
    /// `None` for an extension's descriptor. Fields are yielded in ascending
    /// field-number order, which the trait method does not promise.
    ///
    /// ```no_run
    /// # use buffa_descriptor::reflect::{DynamicMessage, Value};
    /// // Counts the messages nested anywhere under `root`, including those in
    /// // repeated and map fields, with a worklist instead of recursion.
    /// fn count_nested(root: &DynamicMessage) -> usize {
    ///     let mut count = 0;
    ///     let mut worklist: Vec<&Value> = root.iter_set_fields().map(|(_, v)| v).collect();
    ///     while let Some(value) = worklist.pop() {
    ///         match value {
    ///             Value::Message(msg) => {
    ///                 count += 1;
    ///                 worklist.extend(msg.iter_set_fields().map(|(_, v)| v));
    ///             }
    ///             Value::List(items) => worklist.extend(items),
    ///             Value::Map(entries) => worklist.extend(entries.iter().map(|(_, v)| v)),
    ///             _ => {}
    ///         }
    ///     }
    ///     count
    /// }
    /// ```
    #[must_use]
    pub fn iter_set_fields(
        &self,
    ) -> impl Clone + DoubleEndedIterator<Item = (&FieldDescriptor, &Value)> + FusedIterator + '_
    {
        self.fields.iter().filter_map(|(&number, value)| {
            // `value` is the one stored under `number`, so presence needs no
            // second lookup through `has`.
            let fd = self.field_or_extension(number)?;
            value_is_present(value, fd).then_some((fd, value))
        })
    }

    /// Mutably borrow a field's value by field number, if present.
    ///
    /// In-place mutation, the counterpart to [`field_by_number`](Self::field_by_number).
    /// Returns `None` if the field is unset — use
    /// [`ReflectMessageMut::set`](crate::reflect::ReflectMessageMut::set) to
    /// assign an absent field.
    ///
    /// This is the primitive for deep mutation (e.g. an interceptor redacting
    /// PII strings at any nesting depth) without the read-clone-set-back
    /// dance: match the returned `&mut Value` and mutate the scalar, recurse
    /// into a `Value::Message`, or walk a `Value::List`/`Value::Map`. The
    /// descriptor-keyed [`field_mut`](Self::field_mut) is the ergonomic
    /// convenience over this.
    ///
    /// A snapshot of a received message can hold fields that this doesn't
    /// reach. Reject it first if
    /// [`has_undecoded_fields`](Self::has_undecoded_fields) is `true`.
    ///
    /// Clone the [`Arc<DescriptorPool>`](Self::pool) before the loop so the
    /// descriptor borrow is independent of the `&mut self` borrow:
    ///
    /// ```no_run
    /// # use std::sync::Arc;
    /// # use buffa_descriptor::reflect::{DynamicMessage, Value};
    /// fn redact(msg: &mut DynamicMessage) {
    ///     let pool = Arc::clone(msg.pool());
    ///     let md = pool.message(msg.message_index());
    ///     for fd in md.fields() {
    ///         match msg.field_by_number_mut(fd.number()) {
    ///             Some(Value::String(s)) => *s = "[REDACTED]".into(),
    ///             Some(Value::Message(inner)) => redact(inner), // recurse
    ///             _ => {}
    ///         }
    ///     }
    /// }
    /// ```
    ///
    /// Replacing the value with one whose shape doesn't match the field's
    /// kind bypasses [`ReflectMessageMut::try_set`]'s validation. The encoder
    /// defensively skips invalid stored values, but callers that replace a
    /// whole value should prefer `try_set`.
    #[must_use]
    pub fn field_by_number_mut(&mut self, number: u32) -> Option<&mut Value> {
        self.fields.get_mut(&number)
    }

    /// Mutably borrow a field's value, if present.
    ///
    /// Descriptor-keyed convenience over [`field_by_number_mut`](Self::field_by_number_mut),
    /// paralleling [`ReflectMessage::get`](crate::reflect::ReflectMessage::get).
    /// `field` may be a declared field or a registered extension of this
    /// message; both resolve by number.
    ///
    /// Replacing the value with one whose shape doesn't match the field's
    /// kind bypasses [`ReflectMessageMut::try_set`]'s validation; the
    /// encoder defensively skips invalid stored values (see
    /// [`encode`](Self::encode)).
    ///
    /// # Panics
    ///
    /// Debug builds assert that `field` is a member of this message's
    /// descriptor (a declared field or a registered extension). A foreign
    /// descriptor with a colliding number would otherwise silently hand back
    /// the wrong field for mutation. Use [`field_by_number_mut`](Self::field_by_number_mut)
    /// for the unchecked, number-keyed path.
    #[must_use]
    pub fn field_mut(&mut self, field: &FieldDescriptor) -> Option<&mut Value> {
        debug_assert!(
            self.field_descriptor_is_member(field),
            "FieldDescriptor passed to field_mut() is not a member of {}",
            self.message_descriptor().full_name,
        );
        self.fields.get_mut(&field.number())
    }

    /// Remove a field and return its value, if the field was set.
    ///
    /// The [`Value`] is moved out of the message, so an owned submessage,
    /// list or map can be transformed or handed on without a clone.
    ///
    /// "Set" follows [`ReflectMessage::has`]. Whatever was stored under the
    /// field is removed either way, but `None` is returned for a value that
    /// does not count as set: an implicit-presence scalar at its default, or
    /// an empty list or map. An explicit-presence field set to its default
    /// returns `Some`.
    ///
    /// `field` may be a declared field or a registered extension of this
    /// message. To discard a field without reading it, use
    /// [`clear`](ReflectMessageMut::clear).
    ///
    /// A descriptor reached through the message, such as one from
    /// [`message_descriptor`](ReflectMessage::message_descriptor), borrows
    /// the message and cannot be passed to a `&mut self` method. Clone the
    /// [`Arc<DescriptorPool>`](Self::pool) first and resolve descriptors
    /// through the clone:
    ///
    /// ```no_run
    /// # use std::sync::Arc;
    /// # use buffa_descriptor::reflect::{DynamicMessage, Value};
    /// // Moves every set submessage out of `msg`.
    /// fn take_submessages(msg: &mut DynamicMessage) -> Vec<DynamicMessage> {
    ///     let pool = Arc::clone(msg.pool());
    ///     let md = pool.message(msg.message_index());
    ///     let mut taken = Vec::new();
    ///     for fd in md.fields() {
    ///         // Check the kind first: `take_field` removes whatever it finds.
    ///         if !matches!(msg.field_by_number(fd.number()), Some(Value::Message(_))) {
    ///             continue;
    ///         }
    ///         if let Some(Value::Message(inner)) = msg.take_field(fd) {
    ///             taken.push(inner);
    ///         }
    ///     }
    ///     taken
    /// }
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if `field` is not a member of this message's descriptor. A
    /// descriptor from another message type with the same number would
    /// otherwise remove the wrong field. Membership is by identity, as
    /// described on [`ReflectError::FieldNotMember`], so the same field
    /// resolved from a different pool instance is not a member either. Use
    /// [`try_take_field`](Self::try_take_field) when membership is not already
    /// proven, or [`take_field_by_number`](Self::take_field_by_number) when
    /// you hold a number, not a descriptor.
    #[must_use = "use `clear` to discard a field without reading it"]
    pub fn take_field(&mut self, field: &FieldDescriptor) -> Option<Value> {
        self.try_take_field(field)
            .unwrap_or_else(|err| panic!("{err}"))
    }

    /// Checked variant of [`take_field`](Self::take_field). `Ok(None)` means
    /// the field was not set, by the same rule.
    ///
    /// # Errors
    ///
    /// Returns [`ReflectError::FieldNotMember`] if `field` is not a declared
    /// field or registered extension of this message. The message is left
    /// unchanged.
    pub fn try_take_field(
        &mut self,
        field: &FieldDescriptor,
    ) -> Result<Option<Value>, ReflectError> {
        self.validate_field_descriptor(field)?;
        Ok(self.take_field_by_number(field.number()))
    }

    /// Remove the field with this number and return its value, if the field
    /// was set.
    ///
    /// The number-keyed form of [`take_field`](Self::take_field), with the
    /// same presence rule, for a caller that holds a number and no
    /// descriptor. A number that names no field or registered extension of
    /// this message returns `None`; bytes kept for it in
    /// [`unknown_fields`](ReflectMessage::unknown_fields) are left alone.
    pub fn take_field_by_number(&mut self, number: u32) -> Option<Value> {
        let value = self.remove_field(number)?;
        let field = self.field_or_extension(number)?;
        value_is_present(&value, field).then_some(value)
    }

    fn remove_field(&mut self, number: u32) -> Option<Value> {
        if self.undecoded {
            self.drop_undecoded(|f| f.number == number);
        }
        self.fields.remove(&number)
    }

    /// Insert a field value by number, bypassing the descriptor-keyed
    /// `ReflectMessageMut::set` API. Used internally by the WKT JSON codecs,
    /// which know the field layout statically and do not need oneof clearing.
    #[cfg_attr(not(feature = "json"), allow(dead_code))]
    pub(crate) fn insert_value(&mut self, number: u32, v: Value) {
        self.fields.insert(number, v);
    }

    /// The unknown fields preserved from decode.
    #[must_use]
    pub fn unknown_fields(&self) -> &UnknownFields {
        &self.unknown
    }

    /// Whether this message, or one in it at any depth, has a field that
    /// [`from_message`](Self::from_message) kept as an unknown field because it
    /// didn't decode.
    ///
    /// Reflection doesn't show such a field, or shows only a part of it, but
    /// the code that receives the message can still read it. So a check that
    /// must see every field should reject a message for which this is `true`:
    ///
    /// ```no_run
    /// # use buffa_descriptor::reflect::{DynamicMessage, ReflectMessage};
    /// fn snapshot_to_check(message: &dyn ReflectMessage) -> Option<DynamicMessage> {
    ///     let snapshot = message.to_dynamic();
    ///     (!snapshot.has_undecoded_fields()).then_some(snapshot)
    /// }
    /// ```
    ///
    /// It is also `true` if a later value replaced the one that didn't decode,
    /// because other code may reject or ignore the whole field in that case.
    /// It stays `true` after such a replacement. Otherwise, setting or clearing
    /// the field drops what was kept of it.
    ///
    /// An unknown group that is nested over 100 deep counts too, because an
    /// extension that holds one can't be read. This is not about any other field
    /// that the descriptor doesn't have, or about the payload of a
    /// `google.protobuf.Any`. The call visits every message in the
    /// snapshot.
    #[must_use]
    pub fn has_undecoded_fields(&self) -> bool {
        let mut pending = alloc::vec![self];
        while let Some(message) = pending.pop() {
            if message.undecoded || message.other_undecoded {
                return true;
            }
            for (_, value) in message.fields.iter() {
                match value {
                    Value::Message(m) => pending.push(m),
                    Value::List(items) => pending.extend(items.iter().filter_map(as_message)),
                    Value::Map(entries) => {
                        pending.extend(entries.iter().filter_map(|(_, v)| as_message(v)));
                    }
                    _ => {}
                }
            }
        }
        false
    }

    // ── google.protobuf.Any ─────────────────────────────────────────────────

    /// Decode the message wrapped in this `google.protobuf.Any`.
    ///
    /// Reads `type_url` (field 1), resolves the type name (the segment after
    /// the last `/`, or the whole string when it has no `/`) against this
    /// message's pool, and decodes `value`
    /// (field 2) into a [`DynamicMessage`] of that type. This is the binary
    /// counterpart of the `Any` JSON `@type` expansion; CEL `dyn` evaluation
    /// unpacks `Any` values this way.
    ///
    /// # Errors
    ///
    /// - [`AnyError::NotAny`] if this message is not a `google.protobuf.Any`.
    /// - [`AnyError::MissingTypeUrl`] if the `Any` has no `type_url`.
    /// - [`AnyError::UnknownType`] if the `type_url` names a type the pool
    ///   doesn't carry.
    /// - [`AnyError::Decode`] if the wrapped bytes are malformed. Note that
    ///   an `Any` whose `value` is absent or empty is **not** an error: it
    ///   decodes to a default-valued message of the resolved type, per the
    ///   protobuf default-value semantics.
    pub fn unpack_any(&self) -> Result<DynamicMessage, AnyError> {
        if self.message_descriptor().full_name != ANY_FULL_NAME {
            return Err(AnyError::NotAny {
                full_name: self.message_descriptor().full_name.clone(),
            });
        }
        let type_url = match self.field_by_number(1) {
            Some(Value::String(u)) if !u.is_empty() => u.as_str(),
            // An absent, empty, or wrong-shape type_url is a distinct
            // failure from "the URL named a type we don't have".
            _ => return Err(AnyError::MissingTypeUrl),
        };
        let value: &[u8] = match self.field_by_number(2) {
            Some(Value::Bytes(b)) => b,
            _ => &[],
        };
        let type_name = type_url.rsplit('/').next().unwrap_or(type_url);
        let idx = self
            .pool
            .message_index(type_name)
            // The pool also takes ".pkg.Type", which a type URL can't hold.
            .filter(|_| !type_name.starts_with('.'))
            .ok_or_else(|| AnyError::UnknownType {
                type_url: type_url.to_owned(),
            })?;
        DynamicMessage::decode(Arc::clone(&self.pool), idx, value).map_err(|source| {
            AnyError::Decode {
                type_url: type_url.to_owned(),
                source,
            }
        })
    }

    /// Wrap this message in a `google.protobuf.Any`.
    ///
    /// Produces an `Any` with `type_url` = `type.googleapis.com/<full_name>`
    /// (the Google convention; the prefix is informational and only the last
    /// path segment is load-bearing on unpack) and `value` = this message's
    /// encoded bytes, using the `google.protobuf.Any` descriptor from this
    /// message's pool. Unknown fields on `self` are preserved in the encoded
    /// `value`.
    ///
    /// `&self` is borrowed, not consumed — `self` remains usable.
    ///
    /// # Errors
    ///
    /// [`AnyError::AnyNotRegistered`] if the pool does not contain
    /// `google.protobuf.Any` (e.g. a `FileDescriptorSet` built without the
    /// well-known types). [`AnyError::MessageTooLarge`] if this message's
    /// encoded size exceeds the 2 GiB protobuf limit
    /// ([`buffa::MAX_MESSAGE_BYTES`]).
    pub fn pack_any(&self) -> Result<DynamicMessage, AnyError> {
        let any_idx = self
            .pool
            .message_index(ANY_FULL_NAME)
            .ok_or(AnyError::AnyNotRegistered)?;
        let type_url = alloc::format!(
            "type.googleapis.com/{}",
            self.message_descriptor().full_name
        );
        let mut any = DynamicMessage::new(Arc::clone(&self.pool), any_idx);
        let bytes = self
            .try_encode_to_vec()
            .map_err(|_| AnyError::MessageTooLarge)?;
        any.insert_value(1, Value::String(type_url));
        any.insert_value(2, Value::Bytes(bytes));
        Ok(any)
    }

    /// Decode a generated `*Options` message into a `DynamicMessage` of the
    /// corresponding `google.protobuf.*Options` type, so its **custom
    /// options** (extensions of the options type) can be read reflectively
    /// by name.
    ///
    /// This is the convenience behind the custom-option flow documented on
    /// [`FieldDescriptor::options`](crate::FieldDescriptor::options): it
    /// resolves the options type by `O::FULL_NAME`, re-encodes `options`
    /// (custom options survive on its unknown fields), and decodes against
    /// the pool's descriptor for that type.
    ///
    /// ```no_run
    /// # #[cfg(feature = "json")] {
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
    ///
    /// Returns `None` if the options type (e.g. `google.protobuf.FieldOptions`)
    /// is not registered in `pool` — register `descriptor.proto` alongside the
    /// option-defining proto — or if the re-encoded options fail to decode.
    #[must_use]
    pub fn from_options<O>(pool: Arc<DescriptorPool>, options: &O) -> Option<Self>
    where
        O: Message + buffa::MessageName,
    {
        let idx = pool.message_index(O::FULL_NAME)?;
        let bytes = options.try_encode_to_vec().ok()?;
        Self::decode(pool, idx, &bytes).ok()
    }
}

/// The fully-qualified name of `google.protobuf.Any`.
const ANY_FULL_NAME: &str = "google.protobuf.Any";

/// An error from [`DynamicMessage::unpack_any`] or
/// [`DynamicMessage::pack_any`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum AnyError {
    /// [`unpack_any`](DynamicMessage::unpack_any) was called on a message
    /// that is not a `google.protobuf.Any`.
    NotAny {
        /// The actual message type.
        full_name: String,
    },
    /// The pool does not contain `google.protobuf.Any`, so an `Any` cannot
    /// be constructed.
    AnyNotRegistered,
    /// The `Any` has no `type_url` (field 1 absent, empty, or not a string).
    MissingTypeUrl,
    /// The `Any`'s `type_url` names a type the pool does not carry.
    UnknownType {
        /// The unresolvable type URL.
        type_url: String,
    },
    /// The message being packed encodes past the 2 GiB protobuf limit
    /// ([`buffa::MAX_MESSAGE_BYTES`]), so it cannot become a valid
    /// `Any.value` payload.
    MessageTooLarge,
    /// The wrapped `value` bytes failed to decode against the resolved type.
    Decode {
        /// The `type_url` that resolved before the decode failed.
        type_url: String,
        /// The underlying wire-format error.
        source: DecodeError,
    },
}

impl core::fmt::Display for AnyError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::NotAny { full_name } => {
                write!(f, "not a google.protobuf.Any: {full_name}")
            }
            Self::AnyNotRegistered => {
                write!(f, "google.protobuf.Any is not registered in the pool")
            }
            Self::MissingTypeUrl => write!(f, "Any has no type_url"),
            Self::MessageTooLarge => {
                write!(f, "packed message exceeds the 2 GiB protobuf limit")
            }
            Self::UnknownType { type_url } => {
                write!(f, "Any type_url {type_url:?} not registered in the pool")
            }
            Self::Decode { type_url, source } => {
                write!(f, "Any value for {type_url:?} failed to decode: {source}")
            }
        }
    }
}

#[cfg(feature = "std")]
impl std::error::Error for AnyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Decode { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// An error from [`DynamicMessage::try_from_message`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum BridgeError {
    /// The pool carries no message with the generated type's
    /// [`FULL_NAME`](MessageName::FULL_NAME), usually because the
    /// `FileDescriptorSet` the pool was built from does not include the file
    /// that declares the type.
    MessageNotFound {
        /// The fully-qualified name that was looked up.
        full_name: String,
    },
    /// The generated message encodes past the 2 GiB protobuf limit, so
    /// there are no wire bytes to bridge through.
    MessageTooLarge {
        /// The fully-qualified name of the message that would not encode.
        full_name: String,
    },
    /// The generated message's wire bytes failed to decode against the
    /// pool's descriptor of the same name: the pool and the generated code
    /// disagree about the schema in a way the decoder rejects, the message
    /// nests deeper than the default recursion limit, or a received message has
    /// a `string` that isn't UTF-8 under `strict_utf8_mapping` or a malformed
    /// extension.
    Decode {
        /// The fully-qualified name that resolved before the decode failed.
        full_name: String,
        /// The underlying wire-format error.
        source: DecodeError,
    },
}

impl core::fmt::Display for BridgeError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::MessageNotFound { full_name } => {
                write!(f, "message {full_name:?} not registered in the pool")
            }
            Self::MessageTooLarge { full_name } => {
                write!(f, "{full_name:?} exceeds the 2 GiB protobuf encoding limit")
            }
            Self::Decode { full_name, source } => write!(
                f,
                "{full_name:?} failed to round-trip through the pool's descriptor: {source}"
            ),
        }
    }
}

#[cfg(feature = "std")]
impl std::error::Error for BridgeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Decode { source, .. } => Some(source),
            Self::MessageNotFound { .. } | Self::MessageTooLarge { .. } => None,
        }
    }
}

impl ReflectMessage for DynamicMessage {
    fn message_descriptor(&self) -> &MessageDescriptor {
        self.pool.message(self.msg_idx)
    }

    fn pool(&self) -> &Arc<DescriptorPool> {
        &self.pool
    }

    fn get(&self, field: &FieldDescriptor) -> ValueRef<'_> {
        // The descriptor must belong to this message (a declared field or a
        // registered extension of it) — looking up by `field.number` against
        // a foreign descriptor with a colliding number would silently return
        // the wrong value, which is worse than a panic. The check is
        // debug-only because `get` is the hot path.
        debug_assert!(
            self.field_descriptor_is_member(field),
            "FieldDescriptor passed to get() is not a member of {}",
            self.message_descriptor().full_name,
        );
        match self.fields.get(&field.number()) {
            Some(v) => v.as_ref(),
            None => default_field_ref(&self.pool, self.msg_idx, field),
        }
    }

    fn has(&self, field: &FieldDescriptor) -> bool {
        debug_assert!(
            self.field_descriptor_is_member(field),
            "FieldDescriptor passed to has() is not a member of {}",
            self.message_descriptor().full_name,
        );
        match self.fields.get(&field.number()) {
            None => false,
            Some(v) => value_is_present(v, field),
        }
    }

    fn for_each_set(&self, f: &mut dyn FnMut(&FieldDescriptor, ValueRef<'_>)) {
        // Delegates to `iter_set_fields` so the two cannot disagree.
        for (fd, value) in self.iter_set_fields() {
            f(fd, value.as_ref());
        }
    }

    fn unknown_fields(&self) -> &buffa::UnknownFields {
        &self.unknown
    }

    fn to_dynamic(&self) -> DynamicMessage {
        self.clone()
    }
}

/// The default instance of a message type, borrowing its descriptor pool.
///
/// [`DynamicMessage`]'s [`get`](ReflectMessage::get) returns one, as
/// [`ReflectCow::Empty`], for a singular message field that is not set. It
/// reads as a message with no fields set and no unknown fields. Reading it
/// allocates nothing and does not touch the pool's reference count, and a
/// nested `get` returns another `EmptyMessage`. For an owned message to
/// modify, use [`to_dynamic`](ReflectMessage::to_dynamic).
#[derive(Clone, Copy)]
pub struct EmptyMessage<'a> {
    pool: &'a Arc<DescriptorPool>,
    msg_idx: MessageIndex,
}

impl EmptyMessage<'_> {
    fn is_member(&self, field: &FieldDescriptor) -> bool {
        resolve_field_or_extension(self.pool, self.msg_idx, field.number())
            .is_some_and(|f| core::ptr::eq(f, field))
    }
}

impl core::fmt::Debug for EmptyMessage<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("EmptyMessage")
            .field("type", &self.message_descriptor().full_name)
            .finish_non_exhaustive()
    }
}

impl ReflectMessage for EmptyMessage<'_> {
    fn message_descriptor(&self) -> &MessageDescriptor {
        self.pool.message(self.msg_idx)
    }

    fn pool(&self) -> &Arc<DescriptorPool> {
        self.pool
    }

    fn get(&self, field: &FieldDescriptor) -> ValueRef<'_> {
        debug_assert!(
            self.is_member(field),
            "FieldDescriptor passed to get() is not a member of {}",
            self.message_descriptor().full_name,
        );
        default_field_ref(self.pool, self.msg_idx, field)
    }

    fn has(&self, field: &FieldDescriptor) -> bool {
        debug_assert!(
            self.is_member(field),
            "FieldDescriptor passed to has() is not a member of {}",
            self.message_descriptor().full_name,
        );
        false
    }

    fn for_each_set(&self, _f: &mut dyn FnMut(&FieldDescriptor, ValueRef<'_>)) {}

    fn to_dynamic(&self) -> DynamicMessage {
        DynamicMessage::new(Arc::clone(self.pool), self.msg_idx)
    }
}

/// [`DynamicMessage::field_or_extension`] for the message type `msg_idx` of
/// `pool`.
fn resolve_field_or_extension(
    pool: &DescriptorPool,
    msg_idx: MessageIndex,
    number: u32,
) -> Option<&FieldDescriptor> {
    let md = pool.message(msg_idx);
    if let Some(fd) = md.field(number) {
        return Some(fd);
    }
    if md.in_extension_range(number) {
        return pool
            .extension_for(msg_idx, number)
            .map(crate::ExtensionDescriptor::field);
    }
    None
}

impl ReflectMessageMut for DynamicMessage {
    fn try_set(&mut self, field: &FieldDescriptor, value: Value) -> Result<(), ReflectError> {
        self.validate_field_descriptor(field)?;
        let value = self.adopt_field_value(field, value)?;
        // Setting a oneof member must clear its siblings, otherwise a
        // subsequent encode writes multiple oneof members onto the wire,
        // which violates the proto spec. The wire decoder and the JSON
        // deserializer enforce this too — `set` is the third write path,
        // and a `ReflectMessageMut`-driven mutation (a CEL evaluator, a
        // fuzzer, generic field-mask application) must not be the one that
        // breaks the invariant.
        let (number, oneof_index) = (field.number(), field.oneof_index());
        if let Some(oi) = oneof_index {
            self.clear_other_oneof_members(oi, number);
        }
        if self.undecoded {
            // `encode` writes these after `value`, so they would replace it.
            self.drop_undecoded(|f| {
                f.number == number || (oneof_index.is_some() && f.oneof_index == oneof_index)
            });
        }
        self.fields.insert(number, value);
        Ok(())
    }

    fn set(&mut self, field: &FieldDescriptor, value: Value) {
        self.try_set(field, value)
            .unwrap_or_else(|err| panic!("{err}"));
    }

    fn try_clear(&mut self, field: &FieldDescriptor) -> Result<(), ReflectError> {
        self.validate_field_descriptor(field)?;
        self.remove_field(field.number());
        Ok(())
    }

    fn clear(&mut self, field: &FieldDescriptor) {
        self.try_clear(field).unwrap_or_else(|err| panic!("{err}"));
    }
}

// ── Free helper functions ───────────────────────────────────────────────────

fn as_message(value: &Value) -> Option<&DynamicMessage> {
    match value {
        Value::Message(m) => Some(m),
        _ => None,
    }
}

/// The number of messages in `map` that had an undecoded field.
fn undecoded_entries(map: &MapValue) -> usize {
    let messages = map.iter().filter_map(|(_, value)| as_message(value));
    messages.filter(|m| m.had_undecoded).count()
}

/// The field that `record`, an unknown field, has a value for, if it is there
/// because it didn't decode.
///
/// A varint always decodes, so one with the right wire type is the unknown
/// number of a closed enum. Such a number in a map counts as undecoded here, so
/// only call this for a message that has an undecoded record.
fn undecoded_field<'a>(
    pool: &'a DescriptorPool,
    msg_idx: MessageIndex,
    record: &UnknownField,
) -> Option<&'a FieldDescriptor> {
    let wire_type = match record.data {
        UnknownFieldData::LengthDelimited(_) => WireType::LengthDelimited,
        UnknownFieldData::Group(_) => WireType::StartGroup,
        UnknownFieldData::Varint(_)
        | UnknownFieldData::Fixed64(_)
        | UnknownFieldData::Fixed32(_) => return None,
    };
    resolve_field_or_extension(pool, msg_idx, record.number)
        .filter(|f| wire_type_compatible(f.kind, wire_type, f.delimited))
}

/// A member of oneof `oi` that is set, other than `number`.
fn other_oneof_member(
    fields: &FieldMap,
    md: &MessageDescriptor,
    oi: u16,
    number: u32,
) -> Option<u32> {
    let members = &md.oneofs.get(oi as usize)?.field_indices;
    // Walk the shorter of the set fields and the members: a decode comes here
    // for each record of a member.
    if fields.len() < members.len() {
        let is_other =
            |&n: &u32| n != number && md.field(n).is_some_and(|f| f.oneof_index == Some(oi));
        return fields.iter().map(|(&n, _)| n).find(is_other);
    }
    members
        .iter()
        .filter_map(|&i| md.fields.get(i as usize))
        .map(|f| f.number)
        .find(|n| *n != number && fields.get(n).is_some())
}

/// Skip the rest of the field that starts with `tag`, without recursion. Fails
/// if more than `max_open` groups are open at once.
fn skip_record(tag: Tag, buf: &mut &[u8], max_open: usize) -> Result<(), DecodeError> {
    let mut tag = tag;
    let mut open = Vec::new();
    loop {
        match tag.wire_type() {
            WireType::StartGroup if open.len() == max_open => {
                return Err(DecodeError::RecursionLimitExceeded);
            }
            WireType::StartGroup => open.push(tag.field_number()),
            WireType::EndGroup => {
                if open.pop() != Some(tag.field_number()) {
                    return Err(DecodeError::InvalidEndGroup(tag.field_number()));
                }
            }
            _ => skip_field_depth(tag, buf, 0)?,
        }
        if open.is_empty() {
            return Ok(());
        }
        tag = Tag::decode(buf)?;
    }
}

/// Whether a decode failed because it would take too much memory.
fn is_memory_limit(err: &DecodeError) -> bool {
    matches!(
        err,
        DecodeError::ElementMemoryLimitExceeded | DecodeError::UnknownFieldLimitExceeded
    )
}

/// [`decode_unknown_field`] without recursion and without a depth limit, for a
/// field that [`skip_record`] accepted.
fn read_record(
    tag: Tag,
    buf: &mut &[u8],
    ctx: DecodeContext<'_>,
) -> Result<UnknownField, DecodeError> {
    let mut tag = tag;
    let mut open: Vec<(u32, UnknownFields)> = Vec::new();
    loop {
        let record = match tag.wire_type() {
            WireType::StartGroup => {
                ctx.register_unknown_field()?;
                open.push((tag.field_number(), UnknownFields::new()));
                None
            }
            WireType::EndGroup => match open.pop() {
                Some((number, fields)) if number == tag.field_number() => Some(UnknownField {
                    number,
                    data: UnknownFieldData::Group(fields),
                }),
                _ => return Err(DecodeError::InvalidEndGroup(tag.field_number())),
            },
            _ => Some(decode_unknown_field(tag, buf, ctx)?),
        };
        if let Some(record) = record {
            match open.last_mut() {
                Some((_, fields)) => fields.push_compact(record),
                None => return Ok(record),
            }
        }
        tag = Tag::decode(buf)?;
    }
}

/// Whether a stored field value should be skipped when encoding.
///
/// Implicit-presence singular scalars and enums are not serialized when
/// they hold the type's default value — that's the proto3 implicit-presence
/// semantics. Explicit-presence and `LegacyRequired` fields always serialize
/// when present; repeated/map fields serialize when non-empty (which is
/// already implied by the `Value::List`/`Value::Map` shape: an empty
/// container produces zero bytes from `encode_field`).
///
/// IEEE -0.0 is considered non-default for float/double — the proto3 spec
/// treats only +0.0 as the default, and the conformance suite checks that
/// -0.0 round-trips through implicit-presence fields.
fn should_skip_on_encode(fd: &FieldDescriptor, value: &Value) -> bool {
    if fd.presence != buffa::editions::FieldPresence::Implicit {
        return false;
    }
    match (&fd.kind, value) {
        (FieldKind::Singular(SingularKind::Scalar(_) | SingularKind::Enum(_)), v) => {
            is_default_scalar(v)
        }
        // Singular message fields always serialize when present — they
        // never have implicit presence in practice, but be defensive.
        // List/Map skipping for empty containers happens in `encode_field`.
        _ => false,
    }
}

#[derive(Debug)]
struct ValueShapeMismatch {
    expected: String,
    actual: String,
}

/// Adopt a value into `pool`: validate its shape and re-home any message it
/// carries that belongs to a different pool. See
/// [`DynamicMessage::adopt_field_value`] for why re-homing rather than
/// rejecting is the right rule.
///
/// A value that is already well-shaped and wholly homed in `pool` — every
/// value the decoder and the JSON parser produce — is returned untouched, so
/// the common path allocates nothing, not even for repeated and map fields.
/// Only a genuinely foreign message pays the rebuild and the round-trip.
fn adopt_value(
    kind: FieldKind,
    value: Value,
    pool: &Arc<DescriptorPool>,
) -> Result<Value, ValueShapeMismatch> {
    // The strict check *is* the "already homed, already well-shaped" predicate:
    // it is what the encoder applies to stored values.
    if validate_value_shape(kind, &value, pool).is_ok() {
        return Ok(value);
    }
    match kind {
        FieldKind::Singular(sk) => adopt_singular(sk, value, pool),
        FieldKind::List(sk) => {
            let Value::List(items) = value else {
                return Err(field_shape_mismatch(kind, pool, value_shape(&value)));
            };
            items
                .into_iter()
                .map(|item| adopt_singular(sk, item, pool))
                .collect::<Result<Vec<_>, _>>()
                .map(Value::List)
                .map_err(|err| {
                    field_shape_mismatch(kind, pool, format!("list element {}", err.actual))
                })
        }
        FieldKind::Map { key, value: vk } => {
            let Value::Map(entries) = value else {
                return Err(field_shape_mismatch(kind, pool, value_shape(&value)));
            };
            entries
                .into_entries()
                .into_iter()
                .map(|(map_key, map_value)| {
                    if !map_key_matches_scalar(key, &map_key) {
                        return Err(field_shape_mismatch(
                            kind,
                            pool,
                            format!("map key {}", map_key_shape(&map_key)),
                        ));
                    }
                    let adopted = adopt_singular(vk, map_value, pool).map_err(|err| {
                        field_shape_mismatch(kind, pool, format!("map value {}", err.actual))
                    })?;
                    Ok((map_key, adopted))
                })
                .collect::<Result<Vec<_>, _>>()
                .map(|entries| Value::Map(MapValue::from_entries(entries)))
        }
    }
}

fn adopt_singular(
    kind: SingularKind,
    value: Value,
    pool: &Arc<DescriptorPool>,
) -> Result<Value, ValueShapeMismatch> {
    let SingularKind::Message(midx) = kind else {
        // Scalars and enums are pool-free: shape is the whole contract.
        return if validate_singular_shape(kind, &value, pool).is_ok() {
            Ok(value)
        } else {
            Err(ValueShapeMismatch {
                expected: singular_kind_name(kind, pool),
                actual: value_shape(&value),
            })
        };
    };
    let Value::Message(msg) = value else {
        return Err(ValueShapeMismatch {
            expected: singular_kind_name(kind, pool),
            actual: value_shape(&value),
        });
    };
    if Arc::ptr_eq(&msg.pool, pool) && msg.msg_idx == midx {
        return Ok(Value::Message(msg));
    }
    rehome_message(msg, midx, pool).map(Value::Message)
}

/// Re-home a message from a foreign pool into `pool` as `midx`.
///
/// Same full name is the adoption test — the criterion protobuf itself uses to
/// identify a type across compilations (it is what `Any`'s type URL carries).
/// The wire round-trip re-homes the whole subtree in one decode, so nested
/// messages need no separate walk.
///
/// Equal full names are taken to mean equal schemas, as everywhere else that
/// protobuf resolves a type by name. Two pools that disagree on the fields of
/// a same-named type reinterpret the bytes against the target's schema:
/// whatever it does not recognize, or can't decode, lands in unknown fields and
/// is re-emitted intact on the next encode.
fn rehome_message(
    msg: DynamicMessage,
    midx: MessageIndex,
    pool: &Arc<DescriptorPool>,
) -> Result<DynamicMessage, ValueShapeMismatch> {
    let expected = pool.message(midx);
    let mismatch = |actual: &str| ValueShapeMismatch {
        expected: format!("message {}", expected.full_name()),
        actual: actual.to_owned(),
    };
    let full_name = msg.message_descriptor().full_name().to_owned();
    if full_name != expected.full_name() {
        return Err(mismatch(&format!("message {full_name}")));
    }
    let undecoded = msg.has_undecoded_fields();
    // Fallible, not `encode_to_vec`: a message over the 2 GiB protobuf limit
    // would panic there, and an oversized value handed to `set` gets the same
    // rejection as any other value this pool cannot hold. Depth is not checked
    // here — encoding recurses, so a message nested past the stack's tolerance
    // overflows, as it would on any other encode of that value.
    let bytes = msg.try_encode_to_vec().map_err(|_| {
        mismatch(&format!(
            "message {full_name} exceeding the {} byte encode limit",
            buffa::MAX_MESSAGE_BYTES
        ))
    })?;
    // A received message can hold bytes that don't decode, also for an extension
    // that only this pool has. They stay as unknown fields here too. The memory
    // limits of `decode` still hold.
    let mut adopted = DynamicMessage::decode(Arc::clone(pool), midx, &bytes)
        .or_else(|err| {
            if is_memory_limit(&err) {
                return Err(err);
            }
            DynamicMessage::decode_by_field(pool, midx, &bytes, &buffa::DecodeOptions::new())
        })
        .map_err(|err| {
            mismatch(&format!(
                "message {full_name} this pool cannot decode ({err})"
            ))
        })?;
    // The bytes don't show a record that a later one replaced.
    adopted.other_undecoded |= undecoded;
    Ok(adopted)
}

fn validate_value_shape(
    kind: FieldKind,
    value: &Value,
    pool: &Arc<DescriptorPool>,
) -> Result<(), ValueShapeMismatch> {
    match kind {
        FieldKind::Singular(sk) => validate_singular_shape(sk, value, pool),
        FieldKind::List(sk) => {
            let Value::List(items) = value else {
                return Err(field_shape_mismatch(kind, pool, value_shape(value)));
            };
            for item in items {
                validate_singular_shape(sk, item, pool).map_err(|err| {
                    field_shape_mismatch(kind, pool, format!("list element {}", err.actual))
                })?;
            }
            Ok(())
        }
        FieldKind::Map { key, value: vk } => {
            let Value::Map(entries) = value else {
                return Err(field_shape_mismatch(kind, pool, value_shape(value)));
            };
            for (map_key, map_value) in entries {
                if !map_key_matches_scalar(key, map_key) {
                    return Err(field_shape_mismatch(
                        kind,
                        pool,
                        format!("map key {}", map_key_shape(map_key)),
                    ));
                }
                validate_singular_shape(vk, map_value, pool).map_err(|err| {
                    field_shape_mismatch(kind, pool, format!("map value {}", err.actual))
                })?;
            }
            Ok(())
        }
    }
}

fn validate_singular_shape(
    kind: SingularKind,
    value: &Value,
    pool: &Arc<DescriptorPool>,
) -> Result<(), ValueShapeMismatch> {
    let matches = match kind {
        SingularKind::Scalar(s) => value_matches_scalar(s, value),
        // Enums are validated by variant only — no enum-descriptor identity
        // or known-value check, deliberately asymmetric with the message arm
        // below: enums are plain i32 on the wire (proto3 keeps unknown
        // numbers), and JSON serialization looks the number up against the
        // *field's* enum descriptor, so a foreign or unknown number cannot
        // corrupt output.
        SingularKind::Enum(_) => matches!(value, Value::EnumNumber(_)),
        // Pointer identity, not full-name equality. This is the encode-time
        // check, and by then every value that entered through `try_set` has
        // been adopted into this pool, so a foreign message here means the
        // `field_mut` bypass put it there — omit it rather than encode a
        // value whose descriptors we cannot trust.
        SingularKind::Message(midx) => match value {
            Value::Message(msg) => msg.is_type(midx, pool),
            _ => false,
        },
    };
    if matches {
        Ok(())
    } else {
        Err(ValueShapeMismatch {
            expected: singular_kind_name(kind, pool),
            actual: value_shape(value),
        })
    }
}

fn field_shape_mismatch(
    kind: FieldKind,
    pool: &DescriptorPool,
    actual: String,
) -> ValueShapeMismatch {
    ValueShapeMismatch {
        expected: field_kind_name(kind, pool),
        actual,
    }
}

fn field_kind_name(kind: FieldKind, pool: &DescriptorPool) -> String {
    match kind {
        FieldKind::Singular(sk) => singular_kind_name(sk, pool),
        FieldKind::List(sk) => format!("list<{}>", singular_kind_name(sk, pool)),
        FieldKind::Map { key, value } => {
            format!(
                "map<{}, {}>",
                scalar_type_name(key),
                singular_kind_name(value, pool)
            )
        }
    }
}

fn value_matches_field_shape(kind: FieldKind, value: &Value, pool: &Arc<DescriptorPool>) -> bool {
    validate_value_shape(kind, value, pool).is_ok()
}

fn value_matches_scalar(s: ScalarType, value: &Value) -> bool {
    matches!(
        (s, value),
        (ScalarType::Double, Value::F64(_))
            | (ScalarType::Float, Value::F32(_))
            | (
                ScalarType::Int64 | ScalarType::Sfixed64 | ScalarType::Sint64,
                Value::I64(_)
            )
            | (ScalarType::Uint64 | ScalarType::Fixed64, Value::U64(_))
            | (
                ScalarType::Int32 | ScalarType::Sfixed32 | ScalarType::Sint32,
                Value::I32(_)
            )
            | (ScalarType::Uint32 | ScalarType::Fixed32, Value::U32(_))
            | (ScalarType::Bool, Value::Bool(_))
            | (ScalarType::String, Value::String(_))
            | (ScalarType::Bytes, Value::Bytes(_))
    )
}

fn map_key_matches_scalar(s: ScalarType, key: &MapKey) -> bool {
    matches!(
        (s, key),
        (ScalarType::Bool, MapKey::Bool(_))
            | (
                ScalarType::Int32 | ScalarType::Sint32 | ScalarType::Sfixed32,
                MapKey::I32(_)
            )
            | (
                ScalarType::Int64 | ScalarType::Sint64 | ScalarType::Sfixed64,
                MapKey::I64(_)
            )
            | (ScalarType::Uint32 | ScalarType::Fixed32, MapKey::U32(_))
            | (ScalarType::Uint64 | ScalarType::Fixed64, MapKey::U64(_))
            | (ScalarType::String, MapKey::String(_))
    )
}

fn singular_kind_name(kind: SingularKind, pool: &DescriptorPool) -> String {
    match kind {
        SingularKind::Scalar(s) => scalar_type_name(s).into(),
        SingularKind::Enum(eidx) => format!("enum {}", pool.enumeration(eidx).full_name()),
        SingularKind::Message(midx) => format!("message {}", pool.message(midx).full_name()),
    }
}

fn scalar_type_name(s: ScalarType) -> &'static str {
    match s {
        ScalarType::Double => "double",
        ScalarType::Float => "float",
        ScalarType::Int64 => "int64",
        ScalarType::Uint64 => "uint64",
        ScalarType::Int32 => "int32",
        ScalarType::Fixed64 => "fixed64",
        ScalarType::Fixed32 => "fixed32",
        ScalarType::Bool => "bool",
        ScalarType::String => "string",
        ScalarType::Bytes => "bytes",
        ScalarType::Uint32 => "uint32",
        ScalarType::Sfixed32 => "sfixed32",
        ScalarType::Sfixed64 => "sfixed64",
        ScalarType::Sint32 => "sint32",
        ScalarType::Sint64 => "sint64",
    }
}

fn value_shape(value: &Value) -> String {
    match value {
        Value::Bool(_) => "bool".into(),
        Value::I32(_) => "i32".into(),
        Value::I64(_) => "i64".into(),
        Value::U32(_) => "u32".into(),
        Value::U64(_) => "u64".into(),
        Value::F32(_) => "f32".into(),
        Value::F64(_) => "f64".into(),
        Value::String(_) => "string".into(),
        Value::Bytes(_) => "bytes".into(),
        Value::EnumNumber(_) => "enum number".into(),
        Value::Message(msg) => format!("message {}", msg.message_descriptor().full_name()),
        Value::List(_) => "list".into(),
        Value::Map(_) => "map".into(),
    }
}

fn map_key_shape(key: &MapKey) -> &'static str {
    match key {
        MapKey::Bool(_) => "bool",
        MapKey::I32(_) => "i32",
        MapKey::I64(_) => "i64",
        MapKey::U32(_) => "u32",
        MapKey::U64(_) => "u64",
        MapKey::String(_) => "string",
    }
}

/// Whether a stored `Value` counts as present for `field`.
///
/// Repeated and map fields are present when non-empty. Implicit-presence
/// singular fields are present only when non-default, which is what makes
/// `set(fd, default)` round-trip to "absent" through both binary and JSON
/// encode. Explicit-presence and `LegacyRequired` fields are present whenever
/// they appear in the field map.
///
/// `value` must be the one stored under `field.number()`. `has` looks it up;
/// `iter_set_fields` already holds it.
fn value_is_present(value: &Value, field: &FieldDescriptor) -> bool {
    match value {
        Value::List(l) => !l.is_empty(),
        Value::Map(m) => !m.is_empty(),
        v if field.presence == buffa::editions::FieldPresence::Implicit => !is_default_scalar(v),
        _ => true,
    }
}

/// Whether a `Value` is its proto type's default. Used for implicit-presence
/// encode skipping. Floats use `to_bits()` so -0.0 is treated as non-default.
fn is_default_scalar(v: &Value) -> bool {
    match v {
        Value::Bool(b) => !b,
        Value::I32(n) => *n == 0,
        Value::I64(n) => *n == 0,
        Value::U32(n) => *n == 0,
        Value::U64(n) => *n == 0,
        Value::F32(f) => f.to_bits() == 0,
        Value::F64(f) => f.to_bits() == 0,
        Value::String(s) => s.is_empty(),
        Value::Bytes(b) => b.is_empty(),
        Value::EnumNumber(n) => *n == 0,
        Value::Message(_) | Value::List(_) | Value::Map(_) => false,
    }
}

fn is_packable(kind: SingularKind) -> bool {
    match kind {
        SingularKind::Scalar(s) => !matches!(s, ScalarType::String | ScalarType::Bytes),
        SingularKind::Enum(_) => true,
        SingularKind::Message(_) => false,
    }
}

/// Wire size in bytes of one element of a fixed-width scalar kind, or `None`
/// for kinds whose elements vary in size.
fn fixed_width(kind: SingularKind) -> Option<usize> {
    match kind {
        SingularKind::Scalar(ScalarType::Double | ScalarType::Fixed64 | ScalarType::Sfixed64) => {
            Some(8)
        }
        SingularKind::Scalar(ScalarType::Float | ScalarType::Fixed32 | ScalarType::Sfixed32) => {
            Some(4)
        }
        SingularKind::Scalar(
            ScalarType::Int64
            | ScalarType::Uint64
            | ScalarType::Int32
            | ScalarType::Bool
            | ScalarType::String
            | ScalarType::Bytes
            | ScalarType::Uint32
            | ScalarType::Sint32
            | ScalarType::Sint64,
        )
        | SingularKind::Enum(_)
        | SingularKind::Message(_) => None,
    }
}

fn decode_scalar(s: ScalarType, wt: WireType, buf: &mut impl Buf) -> Result<Value, DecodeError> {
    let _ = wt; // wire type is implied by scalar type for length-prefixed scalars
    Ok(match s {
        ScalarType::Double => Value::F64(decode_double(buf)?),
        ScalarType::Float => Value::F32(decode_float(buf)?),
        ScalarType::Int64 => Value::I64(decode_int64(buf)?),
        ScalarType::Uint64 => Value::U64(decode_uint64(buf)?),
        ScalarType::Int32 => Value::I32(decode_int32(buf)?),
        ScalarType::Fixed64 => Value::U64(decode_fixed64(buf)?),
        ScalarType::Fixed32 => Value::U32(decode_fixed32(buf)?),
        ScalarType::Bool => Value::Bool(decode_bool(buf)?),
        ScalarType::String => Value::String(buffa::types::decode_string(buf)?),
        ScalarType::Bytes => Value::Bytes(buffa::types::decode_bytes(buf)?),
        ScalarType::Uint32 => Value::U32(decode_uint32(buf)?),
        ScalarType::Sfixed32 => Value::I32(decode_sfixed32(buf)?),
        ScalarType::Sfixed64 => Value::I64(decode_sfixed64(buf)?),
        ScalarType::Sint32 => Value::I32(decode_sint32(buf)?),
        ScalarType::Sint64 => Value::I64(decode_sint64(buf)?),
    })
}

fn decode_packed_element(
    kind: SingularKind,
    field_number: u32,
    buf: &mut impl Buf,
) -> Result<Value, DecodeError> {
    match kind {
        SingularKind::Scalar(s) => decode_scalar(s, WireType::Varint, buf),
        SingularKind::Enum(_) => Ok(Value::EnumNumber(decode_int32(buf)?)),
        // Message-typed elements are never packed — a descriptor that says
        // otherwise is structurally inconsistent. The expected wire type for
        // the packed payload is Varint (the element-by-element loop), the
        // actual is LengthDelimited (the message framing).
        SingularKind::Message(_) => Err(DecodeError::WireTypeMismatch {
            field_number,
            expected: WireType::Varint as u8,
            actual: WireType::LengthDelimited as u8,
        }),
    }
}

fn decode_map_key(s: ScalarType, tag: Tag, buf: &mut impl Buf) -> Result<MapKey, DecodeError> {
    Ok(match s {
        ScalarType::Bool => MapKey::Bool(decode_bool(buf)?),
        ScalarType::Int32 => MapKey::I32(decode_int32(buf)?),
        ScalarType::Sint32 => MapKey::I32(decode_sint32(buf)?),
        ScalarType::Sfixed32 => MapKey::I32(decode_sfixed32(buf)?),
        ScalarType::Int64 => MapKey::I64(decode_int64(buf)?),
        ScalarType::Sint64 => MapKey::I64(decode_sint64(buf)?),
        ScalarType::Sfixed64 => MapKey::I64(decode_sfixed64(buf)?),
        ScalarType::Uint32 => MapKey::U32(decode_uint32(buf)?),
        ScalarType::Fixed32 => MapKey::U32(decode_fixed32(buf)?),
        ScalarType::Uint64 => MapKey::U64(decode_uint64(buf)?),
        ScalarType::Fixed64 => MapKey::U64(decode_fixed64(buf)?),
        ScalarType::String => MapKey::String(buffa::types::decode_string(buf)?),
        // Floats and bytes are not valid map key types; the pool linker
        // rejects these, so this is unreachable for a well-formed pool. The
        // error names the map-entry tag so corrupt input still produces a
        // useful diagnostic.
        ScalarType::Double | ScalarType::Float | ScalarType::Bytes => {
            return Err(DecodeError::WireTypeMismatch {
                field_number: tag.field_number(),
                expected: WireType::Varint as u8,
                actual: tag.wire_type() as u8,
            });
        }
    })
}

fn default_map_key(s: ScalarType) -> MapKey {
    match s {
        ScalarType::Bool => MapKey::Bool(false),
        ScalarType::Int32 | ScalarType::Sint32 | ScalarType::Sfixed32 => MapKey::I32(0),
        ScalarType::Int64 | ScalarType::Sint64 | ScalarType::Sfixed64 => MapKey::I64(0),
        ScalarType::Uint32 | ScalarType::Fixed32 => MapKey::U32(0),
        ScalarType::Uint64 | ScalarType::Fixed64 => MapKey::U64(0),
        ScalarType::String => MapKey::String(String::new()),
        ScalarType::Double | ScalarType::Float | ScalarType::Bytes => MapKey::Bool(false),
    }
}

fn default_value(kind: SingularKind, pool: &Arc<DescriptorPool>) -> Value {
    match kind {
        SingularKind::Scalar(s) => default_scalar_value(s),
        SingularKind::Enum(_) => Value::EnumNumber(0),
        SingularKind::Message(midx) => Value::Message(DynamicMessage::new(Arc::clone(pool), midx)),
    }
}

pub(super) fn default_scalar_value(s: ScalarType) -> Value {
    match s {
        ScalarType::Double => Value::F64(0.0),
        ScalarType::Float => Value::F32(0.0),
        ScalarType::Int64 | ScalarType::Sfixed64 | ScalarType::Sint64 => Value::I64(0),
        ScalarType::Uint64 | ScalarType::Fixed64 => Value::U64(0),
        ScalarType::Int32 | ScalarType::Sfixed32 | ScalarType::Sint32 => Value::I32(0),
        ScalarType::Uint32 | ScalarType::Fixed32 => Value::U32(0),
        ScalarType::Bool => Value::Bool(false),
        ScalarType::String => Value::String(String::new()),
        ScalarType::Bytes => Value::Bytes(Vec::new()),
    }
}

/// What an unset `field` of the message type `msg_idx` reads as.
///
/// The enum or message type comes from `pool`'s own descriptor of the field:
/// only a debug build rejects a descriptor from another pool, and its type is
/// an index into that pool.
fn default_field_ref<'a>(
    pool: &'a Arc<DescriptorPool>,
    msg_idx: MessageIndex,
    field: &FieldDescriptor,
) -> ValueRef<'a> {
    let kind = match field.kind {
        FieldKind::Singular(SingularKind::Enum(_) | SingularKind::Message(_)) => {
            resolve_field_or_extension(pool, msg_idx, field.number())
                .map_or(field.kind, |own| own.kind)
        }
        kind => kind,
    };
    default_value_ref(kind, pool)
}

/// Build a default `ValueRef` for an absent field. Containers borrow
/// statically-allocated empties; scalars are inline. Message-typed singulars
/// are an [`EmptyMessage`] borrowing `pool`, so no absent-field read
/// allocates or changes the pool's reference count.
fn default_value_ref(kind: FieldKind, pool: &Arc<DescriptorPool>) -> ValueRef<'_> {
    // `Vec::new()` and `MapValue::new()` are both `const fn`, so both
    // empties are real `static`s — no leak pattern, no `OnceLock`, no
    // unsafe. The `&dyn ReflectList`/`&dyn ReflectMap` coercions are
    // unsizing casts on shared statics.
    static EMPTY_LIST: Vec<Value> = Vec::new();
    static EMPTY_MAP: MapValue = MapValue::new();
    match kind {
        FieldKind::Singular(SingularKind::Scalar(s)) => default_scalar_ref(s),
        FieldKind::Singular(SingularKind::Enum(eidx)) => {
            // Linked enums are nonempty; their first declared value is the default.
            ValueRef::EnumNumber(pool.enumeration(eidx).values()[0].number())
        }
        FieldKind::Singular(SingularKind::Message(msg_idx)) => {
            ValueRef::Message(ReflectCow::Empty(EmptyMessage { pool, msg_idx }))
        }
        FieldKind::List(_) => ValueRef::List(&EMPTY_LIST),
        FieldKind::Map { .. } => ValueRef::Map(&EMPTY_MAP),
    }
}

fn default_scalar_ref(s: ScalarType) -> ValueRef<'static> {
    match s {
        ScalarType::Double => ValueRef::F64(0.0),
        ScalarType::Float => ValueRef::F32(0.0),
        ScalarType::Int64 | ScalarType::Sfixed64 | ScalarType::Sint64 => ValueRef::I64(0),
        ScalarType::Uint64 | ScalarType::Fixed64 => ValueRef::U64(0),
        ScalarType::Int32 | ScalarType::Sfixed32 | ScalarType::Sint32 => ValueRef::I32(0),
        ScalarType::Uint32 | ScalarType::Fixed32 => ValueRef::U32(0),
        ScalarType::Bool => ValueRef::Bool(false),
        ScalarType::String => ValueRef::String(""),
        ScalarType::Bytes => ValueRef::Bytes(&[]),
    }
}

// ── Encode helpers ──────────────────────────────────────────────────────────

fn encode_field(
    fd: &FieldDescriptor,
    value: &Value,
    pool: &Arc<DescriptorPool>,
    cache: &mut SizeCache,
    buf: &mut impl buffa::EncodeSink,
) {
    if !value_matches_field_shape(fd.kind, value, pool) {
        return;
    }
    match (&fd.kind, value) {
        (FieldKind::Singular(sk), v) => {
            encode_singular_with_tag(fd.number, *sk, fd.delimited, v, cache, buf);
        }
        (FieldKind::List(sk), Value::List(items)) => {
            if items.is_empty() {
                return;
            }
            if fd.packed && is_packable(*sk) {
                // Packed: one tag + length + concatenated payload.
                Tag::new(fd.number, WireType::LengthDelimited).encode(buf);
                let payload_len: usize = items
                    .iter()
                    .map(|i| packed_element_len(*sk, i, cache))
                    .sum();
                encode_varint(payload_len as u64, buf);
                for item in items {
                    encode_packed_element(*sk, item, cache, buf);
                }
            } else {
                for item in items {
                    encode_singular_with_tag(fd.number, *sk, fd.delimited, item, cache, buf);
                }
            }
        }
        (FieldKind::Map { key, value: vk }, Value::Map(m)) => {
            for (k, v) in m {
                Tag::new(fd.number, WireType::LengthDelimited).encode(buf);
                encode_varint(u64::from(cache.consume_next()), buf);
                Tag::new(1, map_key_wire_type(*key)).encode(buf);
                encode_map_key(*key, k, buf);
                Tag::new(2, singular_wire_type(*vk, false)).encode(buf);
                encode_packed_element(*vk, v, cache, buf); // map values are never groups
            }
        }
        _ => {
            // `value_matches_field_shape` checked this above.
        }
    }
}

fn encoded_field_len(
    fd: &FieldDescriptor,
    value: &Value,
    pool: &Arc<DescriptorPool>,
    cache: &mut SizeCache,
) -> usize {
    if !value_matches_field_shape(fd.kind, value, pool) {
        return 0;
    }
    match (&fd.kind, value) {
        (FieldKind::Singular(sk), v) => {
            singular_len_with_tag(fd.number, *sk, fd.delimited, v, cache)
        }
        (FieldKind::List(sk), Value::List(items)) => {
            if items.is_empty() {
                return 0;
            }
            if fd.packed && is_packable(*sk) {
                let payload: usize = items
                    .iter()
                    .map(|i| packed_element_len(*sk, i, cache))
                    .sum();
                tag_len(fd.number, WireType::LengthDelimited)
                    + uint64_encoded_len(payload as u64)
                    + payload
            } else {
                items
                    .iter()
                    .map(|i| singular_len_with_tag(fd.number, *sk, fd.delimited, i, cache))
                    .sum()
            }
        }
        (FieldKind::Map { key, value: vk }, Value::Map(m)) => m
            .iter()
            .map(|(k, v)| {
                tag_len(fd.number, WireType::LengthDelimited)
                    + length_delimited_len(cache, |cache| {
                        // The key and value tags are 1 byte each.
                        2 + map_key_len(*key, k) + packed_element_len(*vk, v, cache)
                    })
            })
            .sum(),
        _ => 0,
    }
}

fn singular_wire_type(kind: SingularKind, delimited: bool) -> WireType {
    match kind {
        SingularKind::Scalar(s) => match s {
            ScalarType::Double | ScalarType::Fixed64 | ScalarType::Sfixed64 => WireType::Fixed64,
            ScalarType::Float | ScalarType::Fixed32 | ScalarType::Sfixed32 => WireType::Fixed32,
            ScalarType::String | ScalarType::Bytes => WireType::LengthDelimited,
            _ => WireType::Varint,
        },
        SingularKind::Enum(_) => WireType::Varint,
        SingularKind::Message(_) => {
            if delimited {
                WireType::StartGroup
            } else {
                WireType::LengthDelimited
            }
        }
    }
}

/// Whether `actual` is an acceptable wire type for a field of the given
/// `kind`. Mismatched fields are treated as unknown per the protobuf spec.
///
/// A packable repeated field is read packed or unpacked, whichever way it is
/// declared.
fn wire_type_compatible(kind: FieldKind, actual: WireType, delimited: bool) -> bool {
    match kind {
        FieldKind::Singular(sk) => actual == singular_wire_type(sk, delimited),
        FieldKind::List(sk) => {
            actual == singular_wire_type(sk, delimited)
                || (is_packable(sk) && actual == WireType::LengthDelimited)
        }
        // Maps: each entry is a `LengthDelimited` synthetic message.
        FieldKind::Map { .. } => actual == WireType::LengthDelimited,
    }
}

fn encode_singular_with_tag(
    number: u32,
    kind: SingularKind,
    delimited: bool,
    value: &Value,
    cache: &mut SizeCache,
    buf: &mut impl buffa::EncodeSink,
) {
    match (kind, value) {
        (SingularKind::Scalar(s), v) if value_matches_scalar(s, v) => {
            Tag::new(number, singular_wire_type(kind, delimited)).encode(buf);
            encode_scalar(s, v, buf);
        }
        (SingularKind::Enum(_), Value::EnumNumber(n)) => {
            Tag::new(number, singular_wire_type(kind, delimited)).encode(buf);
            encode_int32(*n, buf);
        }
        (SingularKind::Message(_), Value::Message(m)) => {
            Tag::new(number, singular_wire_type(kind, delimited)).encode(buf);
            if delimited {
                m.write_to(cache, buf);
                Tag::new(number, WireType::EndGroup).encode(buf);
            } else {
                encode_varint(u64::from(cache.consume_next()), buf);
                m.write_to(cache, buf);
            }
        }
        _ => {}
    }
}

/// The length of a nested message or map entry with its length prefix. `len`
/// computes the length alone, which goes into `cache`.
fn length_delimited_len(cache: &mut SizeCache, len: impl FnOnce(&mut SizeCache) -> usize) -> usize {
    let slot = cache.reserve();
    let len = len(cache);
    // An encode whose total passes the 2 GiB limit fails before it reads this.
    cache.set(slot, buffa::saturate_size(len as u64));
    uint64_encoded_len(len as u64) + len
}

fn singular_len_with_tag(
    number: u32,
    kind: SingularKind,
    delimited: bool,
    value: &Value,
    cache: &mut SizeCache,
) -> usize {
    let tag_bytes = tag_len(number, singular_wire_type(kind, delimited));
    let payload = match (kind, value) {
        (SingularKind::Scalar(s), v) if value_matches_scalar(s, v) => scalar_len(s, v),
        (SingularKind::Enum(_), Value::EnumNumber(n)) => int32_encoded_len(*n),
        (SingularKind::Message(_), Value::Message(m)) => {
            if delimited {
                // payload + end-group tag
                m.compute_size(cache) + tag_len(number, WireType::EndGroup)
            } else {
                length_delimited_len(cache, |cache| m.compute_size(cache))
            }
        }
        _ => return 0,
    };
    tag_bytes + payload
}

fn encode_scalar(s: ScalarType, v: &Value, buf: &mut impl buffa::EncodeSink) {
    match (s, v) {
        (ScalarType::Double, Value::F64(x)) => encode_double(*x, buf),
        (ScalarType::Float, Value::F32(x)) => encode_float(*x, buf),
        (ScalarType::Int64, Value::I64(x)) => encode_int64(*x, buf),
        (ScalarType::Uint64, Value::U64(x)) => encode_uint64(*x, buf),
        (ScalarType::Int32, Value::I32(x)) => encode_int32(*x, buf),
        (ScalarType::Fixed64, Value::U64(x)) => encode_fixed64(*x, buf),
        (ScalarType::Fixed32, Value::U32(x)) => encode_fixed32(*x, buf),
        (ScalarType::Bool, Value::Bool(x)) => encode_bool(*x, buf),
        (ScalarType::String, Value::String(x)) => buffa::types::encode_string(x, buf),
        (ScalarType::Bytes, Value::Bytes(x)) => buffa::types::encode_bytes(x, buf),
        (ScalarType::Uint32, Value::U32(x)) => encode_uint32(*x, buf),
        (ScalarType::Sfixed32, Value::I32(x)) => encode_sfixed32(*x, buf),
        (ScalarType::Sfixed64, Value::I64(x)) => encode_sfixed64(*x, buf),
        (ScalarType::Sint32, Value::I32(x)) => encode_sint32(*x, buf),
        (ScalarType::Sint64, Value::I64(x)) => encode_sint64(*x, buf),
        _ => {}
    }
}

fn scalar_len(s: ScalarType, v: &Value) -> usize {
    match (s, v) {
        (ScalarType::Double, Value::F64(_)) => 8,
        (ScalarType::Fixed64, Value::U64(_)) | (ScalarType::Sfixed64, Value::I64(_)) => 8,
        (ScalarType::Float, Value::F32(_)) => 4,
        (ScalarType::Fixed32, Value::U32(_)) | (ScalarType::Sfixed32, Value::I32(_)) => 4,
        (ScalarType::Bool, Value::Bool(_)) => buffa::types::BOOL_ENCODED_LEN,
        (ScalarType::Int64, Value::I64(x)) => int64_encoded_len(*x),
        (ScalarType::Uint64, Value::U64(x)) => uint64_encoded_len(*x),
        (ScalarType::Int32, Value::I32(x)) => int32_encoded_len(*x),
        (ScalarType::Uint32, Value::U32(x)) => uint32_encoded_len(*x),
        (ScalarType::Sint32, Value::I32(x)) => sint32_encoded_len(*x),
        (ScalarType::Sint64, Value::I64(x)) => sint64_encoded_len(*x),
        (ScalarType::String, Value::String(x)) => uint64_encoded_len(x.len() as u64) + x.len(),
        (ScalarType::Bytes, Value::Bytes(x)) => uint64_encoded_len(x.len() as u64) + x.len(),
        _ => 0,
    }
}

fn encode_packed_element(
    kind: SingularKind,
    v: &Value,
    cache: &mut SizeCache,
    buf: &mut impl buffa::EncodeSink,
) {
    match (kind, v) {
        (SingularKind::Scalar(s), v) => encode_scalar(s, v, buf),
        (SingularKind::Enum(_), Value::EnumNumber(n)) => encode_int32(*n, buf),
        (SingularKind::Message(_), Value::Message(m)) => {
            // Map values are length-prefixed messages.
            encode_varint(u64::from(cache.consume_next()), buf);
            m.write_to(cache, buf);
        }
        _ => {}
    }
}

fn packed_element_len(kind: SingularKind, v: &Value, cache: &mut SizeCache) -> usize {
    match (kind, v) {
        (SingularKind::Scalar(s), v) => scalar_len(s, v),
        (SingularKind::Enum(_), Value::EnumNumber(n)) => int32_encoded_len(*n),
        (SingularKind::Message(_), Value::Message(m)) => {
            length_delimited_len(cache, |cache| m.compute_size(cache))
        }
        _ => 0,
    }
}

fn map_key_wire_type(s: ScalarType) -> WireType {
    match s {
        ScalarType::Fixed32 | ScalarType::Sfixed32 => WireType::Fixed32,
        ScalarType::Fixed64 | ScalarType::Sfixed64 => WireType::Fixed64,
        ScalarType::String => WireType::LengthDelimited,
        _ => WireType::Varint,
    }
}

fn encode_map_key(s: ScalarType, k: &MapKey, buf: &mut impl buffa::EncodeSink) {
    match (s, k) {
        (ScalarType::Bool, MapKey::Bool(x)) => encode_bool(*x, buf),
        (ScalarType::Int32, MapKey::I32(x)) => encode_int32(*x, buf),
        (ScalarType::Sint32, MapKey::I32(x)) => encode_sint32(*x, buf),
        (ScalarType::Sfixed32, MapKey::I32(x)) => encode_sfixed32(*x, buf),
        (ScalarType::Int64, MapKey::I64(x)) => encode_int64(*x, buf),
        (ScalarType::Sint64, MapKey::I64(x)) => encode_sint64(*x, buf),
        (ScalarType::Sfixed64, MapKey::I64(x)) => encode_sfixed64(*x, buf),
        (ScalarType::Uint32, MapKey::U32(x)) => encode_uint32(*x, buf),
        (ScalarType::Fixed32, MapKey::U32(x)) => encode_fixed32(*x, buf),
        (ScalarType::Uint64, MapKey::U64(x)) => encode_uint64(*x, buf),
        (ScalarType::Fixed64, MapKey::U64(x)) => encode_fixed64(*x, buf),
        (ScalarType::String, MapKey::String(x)) => buffa::types::encode_string(x, buf),
        _ => {}
    }
}

fn map_key_len(s: ScalarType, k: &MapKey) -> usize {
    match (s, k) {
        (ScalarType::Fixed32, MapKey::U32(_)) | (ScalarType::Sfixed32, MapKey::I32(_)) => 4,
        (ScalarType::Fixed64, MapKey::U64(_)) | (ScalarType::Sfixed64, MapKey::I64(_)) => 8,
        (ScalarType::Bool, MapKey::Bool(_)) => buffa::types::BOOL_ENCODED_LEN,
        (ScalarType::Int32, MapKey::I32(x)) => int32_encoded_len(*x),
        (ScalarType::Sint32, MapKey::I32(x)) => sint32_encoded_len(*x),
        (ScalarType::Int64, MapKey::I64(x)) => int64_encoded_len(*x),
        (ScalarType::Sint64, MapKey::I64(x)) => sint64_encoded_len(*x),
        (ScalarType::Uint32, MapKey::U32(x)) => uint32_encoded_len(*x),
        (ScalarType::Uint64, MapKey::U64(x)) => uint64_encoded_len(*x),
        (ScalarType::String, MapKey::String(x)) => uint64_encoded_len(x.len() as u64) + x.len(),
        _ => 0,
    }
}

// EnumIndex unused in this module's public surface — silence an unused-import
// warning while keeping the import for symmetry.
#[allow(dead_code)]
const _: fn(EnumIndex) = |_| {};

/// Compute the encoded length of a tag without writing it.
fn tag_len(field_number: u32, wt: WireType) -> usize {
    uint64_encoded_len(((field_number as u64) << 3) | (wt as u64))
}

#[cfg(test)]
mod tests {
    use super::DynamicMessage;

    // The encode entry points funnel through `checked_encode_size`;
    // exercising the over-limit path end-to-end would require materializing
    // >2 GiB of field data, so the usize adapter over the shared guard is
    // tested directly (the e2e encode paths are covered in
    // `tests/dynamic_e2e.rs`, and the shared guard's own boundary in
    // `buffa::message`).

    #[test]
    fn checked_encode_size_boundary() {
        let max = buffa::MAX_MESSAGE_BYTES as usize;
        assert_eq!(DynamicMessage::checked_encode_size(max), Ok(max));
        assert_eq!(
            DynamicMessage::checked_encode_size(max + 1),
            Err(buffa::EncodeError::MessageTooLarge)
        );
        // Past u32::MAX the adapter saturates rather than wrapping.
        #[cfg(target_pointer_width = "64")]
        assert_eq!(
            DynamicMessage::checked_encode_size(u32::MAX as usize + 1),
            Err(buffa::EncodeError::MessageTooLarge)
        );
    }

    /// Through the helper, because `get` rejects the descriptor in debug builds.
    #[test]
    fn unset_field_of_another_pools_descriptor_has_this_pools_type() {
        use crate::reflect::ValueRef;
        use crate::DescriptorPool;
        use alloc::sync::Arc;
        use buffa::Message;

        let fds = include_bytes!("../../tests/protos/reflect_test.fds");
        let other = DescriptorPool::decode(fds).unwrap();
        let field = other.message_by_name("reflect.test.Containers").unwrap();
        let field = field.field_by_name("nested").unwrap();

        // The same types at other indices.
        let first = include_bytes!("../../tests/protos/json_struct_test.fds");
        let mut pool = DescriptorPool::decode(first).unwrap();
        pool.add_file_descriptor_set(Message::decode_from_slice(fds).unwrap())
            .unwrap();
        let idx = pool.message_index("reflect.test.Containers").unwrap();
        let pool = Arc::new(pool);
        let ValueRef::Message(nested) = super::default_field_ref(&pool, idx, field) else {
            panic!("not a message");
        };
        assert_eq!(
            nested.message_descriptor().full_name(),
            "reflect.test.Inner"
        );
    }

    /// `decode_at_depth` must run on the *given* depth. The JSON serializer
    /// reports the decoder's recursion error with the same text as its own,
    /// so no integration test can tell a continued budget from a fresh one —
    /// this pins it directly.
    #[cfg(feature = "json")]
    #[test]
    fn decode_at_depth_uses_the_supplied_depth() {
        use crate::DescriptorPool;
        use alloc::sync::Arc;
        use buffa::DecodeError;

        let fds = include_bytes!("../../tests/protos/reflect_test_options.fds");
        let pool = Arc::new(DescriptorPool::decode(fds).unwrap());
        let idx = pool
            .message_index("google.protobuf.DescriptorProto")
            .unwrap();
        let decode = |bytes: &[u8], depth| {
            DynamicMessage::decode_at_depth(Arc::clone(&pool), idx, bytes, depth)
        };

        // `DescriptorProto { nested_type: [ {} ] }` — one nested level.
        let one_level = [0x1A, 0x00];
        assert!(matches!(
            decode(&one_level, 0),
            Err(DecodeError::RecursionLimitExceeded)
        ));
        assert!(decode(&one_level, 1).is_ok());
        // Depth 0 still admits a flat message: `{ name: "n" }`.
        assert!(decode(&[0x0A, 0x01, b'n'], 0).is_ok());
    }

    #[test]
    fn clearing_oneof_siblings_preserves_selected_and_unrelated_fields() {
        use crate::reflect::Value;
        use crate::DescriptorPool;
        use alloc::sync::Arc;

        let fds = include_bytes!("../../tests/protos/reflect_test.fds");
        let pool = Arc::new(DescriptorPool::decode(fds).unwrap());
        let oneof_idx = pool.message_index("reflect.test.OneOf").unwrap();
        let inner_idx = pool.message_index("reflect.test.Inner").unwrap();
        let mut msg = DynamicMessage::new(Arc::clone(&pool), oneof_idx);

        // Start from a conflicting field map to check that both siblings go.
        msg.insert_value(1, Value::I32(7));
        msg.insert_value(2, Value::String("stale".into()));
        msg.insert_value(3, Value::Message(DynamicMessage::new(pool, inner_idx)));
        msg.insert_value(99, Value::I32(99));

        msg.clear_other_oneof_members(0, 3);
        assert!(msg.field_by_number(1).is_none());
        assert!(msg.field_by_number(2).is_none());
        assert!(matches!(msg.field_by_number(3), Some(Value::Message(_))));
        assert_eq!(msg.field_by_number(99), Some(&Value::I32(99)));

        // Two set fields are fewer than the oneof's three members, so this
        // walks the set fields.
        msg.clear_other_oneof_members(0, 1);
        assert!(msg.field_by_number(3).is_none());
        assert_eq!(msg.field_by_number(99), Some(&Value::I32(99)));
    }

    #[test]
    fn iter_set_fields_skips_a_number_with_no_descriptor() {
        use alloc::sync::Arc;

        use crate::reflect::Value;
        use crate::DescriptorPool;

        let fds = include_bytes!("../../tests/protos/reflect_test.fds");
        let pool = Arc::new(DescriptorPool::decode(fds).unwrap());
        let idx = pool.message_index("reflect.test.Inner").unwrap();
        let mut msg = DynamicMessage::new(pool, idx);
        msg.insert_value(999, Value::I32(1));

        assert!(msg.field_by_number(999).is_some());
        assert_eq!(msg.iter_set_fields().count(), 0);
    }

    mod empty_message {
        use alloc::format;
        use alloc::sync::Arc;

        use crate::reflect::{EmptyMessage, ReflectCow, ReflectMessage};
        use crate::DescriptorPool;

        fn pool() -> Arc<DescriptorPool> {
            let fds = include_bytes!("../../tests/protos/reflect_test.fds");
            Arc::new(DescriptorPool::decode(fds).unwrap())
        }

        fn empty<'a>(pool: &'a Arc<DescriptorPool>, full_name: &str) -> EmptyMessage<'a> {
            let msg_idx = pool.message_index(full_name).unwrap();
            EmptyMessage { pool, msg_idx }
        }

        #[test]
        fn debug_names_the_message_type() {
            let pool = pool();
            let cow = ReflectCow::Empty(empty(&pool, "reflect.test.Inner"));
            assert_eq!(
                format!("{cow:?}"),
                r#"ReflectCow::Empty(EmptyMessage { type: "reflect.test.Inner", .. })"#
            );
        }

        #[test]
        fn reports_no_field_or_oneof_member_set() {
            let pool = pool();
            let msg = empty(&pool, "reflect.test.OneOf");
            let md = msg.message_descriptor();
            assert!(md.fields().iter().all(|fd| !msg.has(fd)));
            assert!(msg.which_oneof(&md.oneofs()[0]).is_none());
            let mut visited = 0;
            msg.for_each_set(&mut |_, _| visited += 1);
            assert_eq!(visited, 0);
        }

        #[cfg(debug_assertions)]
        #[test]
        #[should_panic(expected = "is not a member of reflect.test.Inner")]
        fn get_rejects_a_field_of_another_message() {
            let pool = pool();
            let msg = empty(&pool, "reflect.test.Inner");
            let scalars = pool.message_by_name("reflect.test.Scalars").unwrap();
            let _ = msg.get(scalars.field(3).unwrap());
        }
    }

    mod bridge {
        use alloc::{borrow::ToOwned, format, string::ToString as _, sync::Arc, vec};
        use buffa::{DecodeError, Message, MessageName};

        use crate::generated::descriptor::compiler::Version;
        use crate::generated::descriptor::field_descriptor_proto::{Label, Type as ProtoType};
        use crate::generated::descriptor::{
            DescriptorProto, FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet,
        };
        use crate::reflect::{BridgeError, DynamicMessage, ReflectMessage, Value};
        use crate::DescriptorPool;

        /// A pool that carries `google.protobuf.DescriptorProto` (through the
        /// `descriptor.proto` import) but not
        /// `google.protobuf.compiler.Version`.
        fn pool() -> Arc<DescriptorPool> {
            let fds = include_bytes!("../../tests/protos/reflect_test_options.fds");
            Arc::new(DescriptorPool::decode(fds).unwrap())
        }

        fn sample() -> DescriptorProto {
            DescriptorProto {
                name: Some("Sample".into()),
                field: vec![FieldDescriptorProto {
                    name: Some("id".into()),
                    number: Some(1),
                    r#type: Some(ProtoType::TYPE_INT32),
                    ..Default::default()
                }],
                ..Default::default()
            }
        }

        fn single_message_pool(
            package: &str,
            message_name: &str,
            field_type: ProtoType,
        ) -> Arc<DescriptorPool> {
            Arc::new(
                DescriptorPool::new(FileDescriptorSet {
                    file: vec![FileDescriptorProto {
                        name: Some(format!("{package}.proto")),
                        package: Some(package.into()),
                        syntax: Some("proto3".into()),
                        message_type: vec![DescriptorProto {
                            name: Some(message_name.into()),
                            field: vec![FieldDescriptorProto {
                                name: Some("value".into()),
                                number: Some(1),
                                label: Some(Label::LABEL_OPTIONAL),
                                r#type: Some(field_type),
                                ..Default::default()
                            }],
                            ..Default::default()
                        }],
                        ..Default::default()
                    }],
                    ..Default::default()
                })
                .unwrap(),
            )
        }

        #[test]
        fn try_from_message_resolves_the_descriptor_by_name() {
            let pool = pool();
            let msg = sample();

            let dm = DynamicMessage::try_from_message(&msg, Arc::clone(&pool)).unwrap();

            let idx = pool.message_index(DescriptorProto::FULL_NAME).unwrap();
            assert_eq!(dm.message_index(), idx);
            assert_eq!(dm.to_message::<DescriptorProto>().unwrap(), msg);
            // Same snapshot as the index-taking entry points produce.
            let via_index = DynamicMessage::from_message(&msg, Arc::clone(&pool), idx);
            assert_eq!(dm.encode_to_vec(), via_index.encode_to_vec());
        }

        #[test]
        fn try_from_message_reports_a_type_the_pool_lacks() {
            let err = DynamicMessage::try_from_message(&Version::default(), pool()).unwrap_err();

            assert_eq!(
                err,
                BridgeError::MessageNotFound {
                    full_name: Version::FULL_NAME.to_owned(),
                }
            );
            assert_eq!(
                err.to_string(),
                "message \"google.protobuf.compiler.Version\" not registered in the pool"
            );
        }

        #[test]
        fn try_from_message_surfaces_a_schema_mismatch_as_an_error() {
            // A pool whose `google.protobuf.compiler.Version` declares field 4
            // (`suffix`) as a nested message while the generated type encodes
            // it as a string: the shape of a pool built from a different
            // `.proto` revision. A string payload that is not a valid message
            // surfaces as a decode error rather than a panic.
            let stale = FileDescriptorSet {
                file: vec![FileDescriptorProto {
                    name: Some("plugin_stale.proto".into()),
                    package: Some("google.protobuf.compiler".into()),
                    message_type: vec![DescriptorProto {
                        name: Some("Version".into()),
                        field: vec![FieldDescriptorProto {
                            name: Some("suffix".into()),
                            number: Some(4),
                            label: Some(Label::LABEL_OPTIONAL),
                            r#type: Some(ProtoType::TYPE_MESSAGE),
                            type_name: Some(".google.protobuf.compiler.Version".into()),
                            ..Default::default()
                        }],
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            };
            let pool = Arc::new(DescriptorPool::new(stale).unwrap());
            // `0x08` is a field-1 varint tag with no value behind it.
            let msg = Version {
                suffix: Some("\u{8}".into()),
                ..Default::default()
            };

            let err = DynamicMessage::try_from_message(&msg, Arc::clone(&pool)).unwrap_err();

            assert!(matches!(
                &err,
                BridgeError::Decode {
                    full_name,
                    source: DecodeError::UnexpectedEof,
                } if full_name == Version::FULL_NAME
            ));
            assert_eq!(
                err.to_string(),
                "\"google.protobuf.compiler.Version\" failed to round-trip through the \
                 pool's descriptor: unexpected end of buffer"
            );
            // The index-taking form returns the bare decode error.
            let idx = pool.message_index(Version::FULL_NAME).unwrap();
            assert!(matches!(
                DynamicMessage::try_from_message_with_index(&msg, pool, idx),
                Err(DecodeError::UnexpectedEof)
            ));
        }

        #[test]
        #[should_panic(expected = "index out of bounds")]
        fn try_from_message_with_index_panics_on_out_of_range_foreign_index() {
            let foreign_pool = pool();
            let foreign_idx = foreign_pool
                .message_index(FileDescriptorProto::FULL_NAME)
                .unwrap();
            let target_pool = single_message_pool("target", "Only", ProtoType::TYPE_INT32);
            assert!(foreign_idx.0 as usize >= target_pool.messages().len());
            let msg = Version {
                major: Some(7),
                ..Default::default()
            };

            let _ = DynamicMessage::try_from_message_with_index(&msg, target_pool, foreign_idx);
        }

        #[cfg(feature = "std")]
        #[test]
        fn try_from_message_with_index_defers_foreign_index_panic_for_empty_encoding() {
            let foreign_pool = pool();
            let foreign_idx = foreign_pool
                .message_index(FileDescriptorProto::FULL_NAME)
                .unwrap();
            let target_pool = single_message_pool("target", "Only", ProtoType::TYPE_INT32);
            assert!(foreign_idx.0 as usize >= target_pool.messages().len());

            let bridged = DynamicMessage::try_from_message_with_index(
                &Version::default(),
                target_pool,
                foreign_idx,
            )
            .expect("an empty encoding does not resolve the descriptor during construction");

            assert!(std::panic::catch_unwind(|| bridged.message_descriptor()).is_err());
        }

        #[test]
        fn try_from_message_with_index_can_silently_use_a_foreign_ordinal() {
            let source_pool = single_message_pool("source", "Source", ProtoType::TYPE_INT32);
            let target_pool = single_message_pool("target", "Target", ProtoType::TYPE_INT64);
            let source_idx = source_pool.message_index("source.Source").unwrap();
            let target_idx = target_pool.message_index("target.Target").unwrap();
            assert_eq!(source_idx, target_idx);
            let msg = Version {
                major: Some(7),
                ..Default::default()
            };

            let bridged = DynamicMessage::try_from_message_with_index(
                &msg,
                Arc::clone(&target_pool),
                source_idx,
            )
            .unwrap();

            assert_eq!(bridged.message_descriptor().full_name(), "target.Target");
            assert_eq!(bridged.field_by_number(1), Some(&Value::I64(7)));
            assert!(matches!(
                DynamicMessage::try_from_message(&msg, target_pool),
                Err(BridgeError::MessageNotFound { .. })
            ));
        }

        #[test]
        fn from_message_keeps_undecodable_field() {
            let pool = pool();
            // `DescriptorProto.field` (field 4) is a repeated message;
            // `Version.suffix` (field 4) is a string whose payload here is not
            // a valid message.
            let idx = pool.message_index(DescriptorProto::FULL_NAME).unwrap();
            // `0x08` is a field-1 varint tag with no value behind it.
            let msg = Version {
                suffix: Some("\u{8}".into()),
                ..Default::default()
            };
            let dm = DynamicMessage::from_message(&msg, pool, idx);
            assert_eq!(dm.encode_to_vec(), msg.encode_to_vec());
        }

        #[test]
        fn from_message_keeps_groups_beyond_the_default_recursion_limit() {
            let pool = pool();
            let idx = pool.message_index(DescriptorProto::FULL_NAME).unwrap();
            let depth = 2 * buffa::RECURSION_LIMIT as usize;
            // The tags that start and end a group with field number 15.
            let wire = [[0x7B].repeat(depth), [0x7C].repeat(depth)].concat();
            let msg: Version = buffa::DecodeOptions::new()
                .with_recursion_limit(u32::MAX)
                .decode_from_slice(&wire)
                .unwrap();
            let dm = DynamicMessage::from_message(&msg, pool, idx);
            assert_eq!(dm.encode_to_vec(), wire);
        }

        #[test]
        fn bridge_scales_the_untrusted_input_element_budget() {
            let pool = pool();
            // Enough repeated elements that the dynamic representation blows
            // through the untrusted-input element-memory budget: the plain
            // decoder rejects the bytes, while the bridge's finite,
            // input-scaled budget admits the process's own encoding.
            let elements = buffa::DEFAULT_ELEMENT_MEMORY_LIMIT / core::mem::size_of::<Value>() + 1;
            let msg = FileDescriptorProto {
                name: Some("big.proto".into()),
                public_dependency: vec![0; elements],
                ..Default::default()
            };
            let idx = pool.message_index(FileDescriptorProto::FULL_NAME).unwrap();
            let bytes = msg.encode_to_vec();
            assert_eq!(
                DynamicMessage::decode(Arc::clone(&pool), idx, &bytes).unwrap_err(),
                DecodeError::ElementMemoryLimitExceeded
            );

            let dm = DynamicMessage::try_from_message(&msg, Arc::clone(&pool)).unwrap();
            assert_eq!(dm.to_message::<FileDescriptorProto>().unwrap(), msg);
            let via_index = DynamicMessage::from_message(&msg, pool, idx);
            assert_eq!(via_index.encode_to_vec(), bytes);
        }

        #[test]
        fn bridge_memory_budgets_are_scaled_floored_and_finite() {
            assert_eq!(
                DynamicMessage::bridge_memory_limits(0),
                (
                    buffa::DEFAULT_ELEMENT_MEMORY_LIMIT,
                    buffa::DEFAULT_UNKNOWN_FIELD_LIMIT,
                )
            );

            let encoded_len = buffa::DEFAULT_UNKNOWN_FIELD_LIMIT + 1;
            let (element_memory_limit, unknown_field_limit) =
                DynamicMessage::bridge_memory_limits(encoded_len);
            assert_eq!(element_memory_limit, encoded_len.saturating_mul(128));
            assert_eq!(unknown_field_limit, encoded_len);
            assert_ne!(element_memory_limit, usize::MAX);
            assert_ne!(unknown_field_limit, usize::MAX);
        }

        #[cfg(feature = "std")]
        #[test]
        fn bridge_error_exposes_the_decode_source() {
            use std::error::Error as _;

            let err = BridgeError::Decode {
                full_name: "t.M".into(),
                source: DecodeError::UnexpectedEof,
            };
            assert!(err.source().is_some());
            let err = BridgeError::MessageNotFound {
                full_name: "t.M".into(),
            };
            assert!(err.source().is_none());
            let err = BridgeError::MessageTooLarge {
                full_name: "t.M".into(),
            };
            assert!(err.source().is_none());
            assert_eq!(
                err.to_string(),
                "\"t.M\" exceeds the 2 GiB protobuf encoding limit"
            );
        }
    }
}
