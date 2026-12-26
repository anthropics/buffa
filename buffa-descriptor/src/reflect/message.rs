//! The [`ReflectMessage`] trait, [`ReflectCow`], and the [`Reflectable`]
//! entry-point trait.
//!
//! `ReflectMessage` is **dyn-safe and storage-agnostic** by design. The
//! v1 implementation is map-backed [`DynamicMessage`](super::DynamicMessage);
//! a future vtable-backed implementation on generated types must slot in as
//! a *second* impl of the same trait, with no call-site changes. That
//! constraint dictates the signature shape:
//!
//! - Accessors take `&FieldDescriptor`, not a generic key — the vtable will
//!   index directly off the descriptor, the map will look up by number.
//! - Accessors return [`ValueRef<'_>`], not an associated type — both impls
//!   produce the same enum.
//! - `for_each_set` takes `&mut dyn FnMut`, not `impl FnMut` — `dyn` traits
//!   can't have generic methods.
//!
//! [`Reflectable`] is the codegen-emitted entry point: every generated message
//! gets an impl whenever any reflection is enabled, and the body varies by
//! [`ReflectMode`](super::ReflectMode). The call site is always
//! `foo.reflect().get(fd)`; bridge mode pays an encode/decode round-trip,
//! vtable mode is zero-cost. Flipping a message between modes requires no
//! diff at the call site.

use alloc::boxed::Box;
use alloc::string::{String, ToString};

use super::value::ValueRef;
use super::{DynamicMessage, EmptyMessage};
use crate::{DescriptorPool, FieldDescriptor, MessageDescriptor, OneofDescriptor};

/// Errors returned by checked reflection mutation APIs.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReflectError {
    /// The supplied field descriptor is not a declared field or registered
    /// extension of the target message.
    ///
    /// Membership is identity-based, not structural: a descriptor that has
    /// the same name and number but came from a different
    /// [`DescriptorPool`] (e.g. two pools built from the same
    /// `FileDescriptorSet`) is still foreign. Always pass descriptors
    /// resolved from the message's own [`pool()`](ReflectMessage::pool).
    FieldNotMember {
        /// The message being mutated.
        message: String,
        /// The foreign descriptor's simple field name.
        field_name: String,
        /// The foreign descriptor's field number.
        number: u32,
    },
    /// The supplied value's runtime shape does not match the target field's
    /// descriptor.
    WrongValueKind {
        /// The message being mutated.
        message: String,
        /// The target field's simple field name.
        field_name: String,
        /// The target field's field number.
        number: u32,
        /// Human-readable descriptor shape expected by the field.
        expected: String,
        /// Human-readable runtime shape supplied by the caller.
        actual: String,
    },
}

impl ReflectError {
    pub(crate) fn field_not_member(message: &MessageDescriptor, field: &FieldDescriptor) -> Self {
        Self::FieldNotMember {
            message: message.full_name().to_string(),
            field_name: field.name().to_string(),
            number: field.number(),
        }
    }

    pub(crate) fn wrong_value_kind(
        message: &MessageDescriptor,
        field: &FieldDescriptor,
        expected: String,
        actual: String,
    ) -> Self {
        Self::WrongValueKind {
            message: message.full_name().to_string(),
            field_name: field.name().to_string(),
            number: field.number(),
            expected,
            actual,
        }
    }
}

impl core::fmt::Display for ReflectError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::FieldNotMember {
                message,
                field_name,
                number,
            } => write!(
                f,
                "field descriptor {field_name:?} (#{number}) is not a member of {message}"
            ),
            Self::WrongValueKind {
                message,
                field_name,
                number,
                expected,
                actual,
            } => write!(
                f,
                "field {field_name:?} (#{number}) on {message} expects {expected}, got {actual}"
            ),
        }
    }
}

#[cfg(feature = "std")]
impl std::error::Error for ReflectError {}

/// Reflection over a protobuf message.
///
/// Implemented by [`DynamicMessage`] (map-backed) and, in vtable mode, by
/// generated message structs. See the module documentation for the dyn-safety
/// contract.
#[rustversion::attr(
    since(1.78),
    diagnostic::on_unimplemented(
        message = "`{Self}` does not implement `ReflectMessage`, which vtable-mode reflection requires on this embedded type",
        note = "if `{Self}` comes from another buffa-generated crate via an extern path (well-known types resolve to `buffa-types` by default), enable that crate's reflection feature, e.g. `buffa-types = {{ version = \"...\", features = [\"reflect\"] }}`",
        note = "view reflection cannot degrade across modes: every view type embedded in a vtable-mode view must itself be vtable-grade (owned messages degrade through `Reflectable::reflect()` instead)",
        note = "if `{Self}` is generated in this crate, its `build.rs` config must use `reflect_mode(ReflectMode::VTable)`"
    )
)]
pub trait ReflectMessage {
    /// The descriptor for this message type.
    fn message_descriptor(&self) -> &MessageDescriptor;

    /// The pool the descriptor lives in. Use this to dereference
    /// [`MessageIndex`](crate::MessageIndex) /
    /// [`EnumIndex`](crate::EnumIndex) from [`FieldKind`](crate::FieldKind),
    /// or `Arc::clone` it to construct sibling [`DynamicMessage`]s while
    /// navigating nested fields.
    fn pool(&self) -> &alloc::sync::Arc<DescriptorPool>;

    /// Get a field's value.
    ///
    /// An absent singular field reads as its type's default value. An absent
    /// enum field reads as the enum's first declared value, which is nonzero
    /// for some proto2 enums. An absent repeated or map field reads as an
    /// empty container.
    ///
    /// # Panics
    ///
    /// May panic if `field` is not a member of this message's descriptor.
    /// Implementations are encouraged to `debug_assert!` rather than check
    /// in release.
    fn get(&self, field: &FieldDescriptor) -> ValueRef<'_>;

    /// Whether a field is present.
    ///
    /// For explicit-presence fields (proto2 `optional`/`required`, proto3
    /// `optional`, message-typed fields), this is "was a value written"
    /// (but see below for `required` on generated owned messages).
    /// For implicit-presence fields, this is "is non-default". A `float` or
    /// `double` is at its default only when it is `+0.0`, so `-0.0` and NaN
    /// are present. For repeated/map fields, this is "non-empty".
    ///
    /// A generated owned message stores a `required` (or editions
    /// `LEGACY_REQUIRED`) scalar, string, bytes or enum field without
    /// presence and always encodes it, so its `has` is always `true`. A
    /// generated view reports whether the field was on the wire, as its
    /// `has_<field>()` accessor does; check a view, or a `DynamicMessage`
    /// decoded from the bytes, to learn whether a required field arrived. A
    /// `required` message field reports whether it is set in every case.
    fn has(&self, field: &FieldDescriptor) -> bool;

    /// Visit every set field.
    ///
    /// "Set" follows the same semantics as [`Self::has`]. **Unknown fields
    /// are excluded**, also a known field that didn't decode. Visit them
    /// separately via [`unknown_fields()`](Self::unknown_fields).
    ///
    /// [`DynamicMessage::iter_set_fields`] yields the same fields as an
    /// iterator whose items borrow from the message.
    fn for_each_set(&self, f: &mut dyn FnMut(&FieldDescriptor, ValueRef<'_>));

    /// The fields preserved from decode that the message's descriptor does
    /// not recognize.
    ///
    /// In a `DynamicMessage` made from a generated message, they also include
    /// known fields that didn't decode: see
    /// [`DynamicMessage::has_undecoded_fields`].
    ///
    /// An unknown field carries only its field number and wire-level value
    /// (varint / fixed32 / fixed64 / length-delimited / group) — there is no
    /// descriptor, so no name and no proto type. A length-delimited payload
    /// is indistinguishably a string, a bytes field, a nested message, or a
    /// packed repeated scalar.
    ///
    /// This is on the trait (mirroring protobuf-go's `Message.GetUnknown`)
    /// so a recursive walk over `&dyn ReflectMessage` — an interceptor
    /// scanning every string in a request, a generic redactor — can reach
    /// the unknown fields of *nested* messages, not just the root. A walk
    /// that only visits [`for_each_set`](Self::for_each_set) silently skips
    /// any field added by a schema revision newer than this pool's.
    ///
    /// The default implementation returns an empty set, for implementations
    /// that do not preserve unknown fields.
    fn unknown_fields(&self) -> &buffa::UnknownFields {
        static EMPTY: buffa::UnknownFields = buffa::UnknownFields::new();
        &EMPTY
    }

    /// Which member of `oneof` is set, if any.
    ///
    /// The default implementation checks each member field's
    /// [`has()`](Self::has). Implementations that track oneof discriminants
    /// directly may override for `O(1)` dispatch.
    ///
    /// Synthetic oneofs (proto3 `optional`) have exactly one member; this
    /// returns it iff the field is present.
    ///
    /// `oneof` must come from `self`'s [`message_descriptor()`](Self::message_descriptor) —
    /// passing a `OneofDescriptor` from a different message returns `None`
    /// or an unrelated member, the same cross-descriptor hazard
    /// [`get()`](Self::get) documents.
    fn which_oneof(&self, oneof: &OneofDescriptor) -> Option<&FieldDescriptor> {
        let md = self.message_descriptor();
        for &i in oneof.field_indices() {
            if let Some(fd) = md.fields().get(i as usize) {
                if self.has(fd) {
                    return Some(fd);
                }
            }
        }
        None
    }

    /// Snapshot this message as an owned [`DynamicMessage`].
    ///
    /// For an already-dynamic message this is a clone; for a generated message
    /// (bridge or vtable mode) this is an encode/decode round-trip. Required
    /// rather than defaulted so that a `dyn ReflectMessage` can always be
    /// converted, which [`ReflectCow::to_dynamic`] relies on — and so a
    /// borrowed vtable handle can be promoted to an owned snapshot that
    /// outlives `self`.
    ///
    /// The round-trip scales the element-memory and unknown-field bounds to
    /// the encoded length, floored at their defaults. It reads bytes this
    /// library just encoded from a message the caller already holds, so the
    /// fixed defaults could reject a valid conversion, while unbounded limits
    /// would leave the second representation without a ceiling.
    ///
    /// A received message can have a field that the descriptor-driven decoder
    /// can't read. The snapshot keeps it as an unknown field, and
    /// [`DynamicMessage::has_undecoded_fields`] is then `true`.
    /// [`DynamicMessage::from_message`] describes how such a snapshot differs
    /// from the message.
    ///
    /// # Panics
    ///
    /// Panics if the encoded size exceeds the 2 GiB protobuf limit
    /// ([`buffa::MAX_MESSAGE_BYTES`]).
    fn to_dynamic(&self) -> DynamicMessage;
}

/// Mutable reflection over a protobuf message.
///
/// Separated from [`ReflectMessage`] because read-only reflection is the
/// common case (interceptors inspecting a request) and shouldn't require
/// `&mut`.
pub trait ReflectMessageMut: ReflectMessage {
    /// Checked variant of [`set`](Self::set).
    ///
    /// The default implementation performs **no validation** — it forwards
    /// to `set` and returns `Ok(())`, so on an implementation that has not
    /// overridden it this can panic exactly where `set` would.
    /// Implementations that can validate field-descriptor membership or
    /// runtime value shape should override it and return
    /// [`ReflectError::FieldNotMember`] or
    /// [`ReflectError::WrongValueKind`] rather than mutating invalid state
    /// ([`DynamicMessage`] does both).
    ///
    /// A `Value::Message` of the field's own type but from a *different*
    /// [`DescriptorPool`](crate::DescriptorPool) is not an error:
    /// [`DynamicMessage`] adopts it into its own pool. Cross-crate reflection
    /// produces such values by construction — a generated type reflects
    /// against its defining crate's pool — so the vtable rebuild walk
    /// (`for_each_set` + `set(fd, vr.to_owned())`) depends on the adoption.
    /// Callers that want to reject values not built from their own pool must
    /// compare [`ReflectMessage::pool`] themselves; adoption is keyed on the
    /// message's full name, so a value of a *different* type is still
    /// [`ReflectError::WrongValueKind`] whatever pool it came from.
    ///
    /// # Performance
    ///
    /// Adopting a foreign message costs one wire round-trip, O(size of the
    /// subtree). Values already homed in the target pool — everything the
    /// decoder and the JSON parser produce — pass through untouched, so a
    /// rebuild pays only for the fields that actually cross a pool boundary.
    /// On the vtable path that is two round-trips for such a field rather than
    /// one, because `to_owned` has already materialized the subtree in its
    /// defining pool before this call re-homes it.
    fn try_set(
        &mut self,
        field: &FieldDescriptor,
        value: super::Value,
    ) -> Result<(), ReflectError> {
        self.set(field, value);
        Ok(())
    }

    /// Set a field's value.
    ///
    /// Setting a singular field replaces it. Setting a `List` or `Map`
    /// value replaces the whole container.
    ///
    /// # Panics
    ///
    /// May panic if `field` is not a member of this message's descriptor or
    /// `value` does not match the field kind. Use [`try_set`](Self::try_set)
    /// when membership or value shape is not already proven.
    fn set(&mut self, field: &FieldDescriptor, value: super::Value);

    /// Checked variant of [`clear`](Self::clear).
    ///
    /// The default implementation performs **no validation** — it forwards
    /// to `clear` and returns `Ok(())`, so on an implementation that has not
    /// overridden it this can panic exactly where `clear` would.
    /// Implementations that can validate field-descriptor membership should
    /// override it and return [`ReflectError::FieldNotMember`] rather than
    /// clearing a colliding field number by accident ([`DynamicMessage`]
    /// does).
    fn try_clear(&mut self, field: &FieldDescriptor) -> Result<(), ReflectError> {
        self.clear(field);
        Ok(())
    }

    /// Clear a field, returning it to its default/absent state.
    ///
    /// # Panics
    ///
    /// May panic if `field` is not a member of this message's descriptor.
    /// Use [`try_clear`](Self::try_clear) when membership is not already proven.
    fn clear(&mut self, field: &FieldDescriptor);
}

/// A clone-on-write reflective handle.
///
/// `Borrowed` is the vtable path — a fat pointer to a generated struct that
/// directly implements [`ReflectMessage`]. `Owned` is the bridge path — a
/// boxed [`DynamicMessage`] produced by encode/decode round-trip. `Empty` is
/// what [`DynamicMessage`] returns for an unset singular message field: an
/// [`EmptyMessage`] that borrows the pool and allocates nothing.
///
/// Most code should not match on the variants. Every variant implements
/// [`ReflectMessage`] and `ReflectCow` dereferences to `dyn ReflectMessage`,
/// so `cow.get(fd)` and `&*cow` read the message whichever variant it is, and
/// [`to_dynamic`](Self::to_dynamic) copies it into an owned [`DynamicMessage`].
///
/// The enum is `#[non_exhaustive]`, so a `match` in another crate needs a
/// wildcard arm and a variant added later does not break it. The wildcard arm should read through
/// the same `dyn ReflectMessage` rather than panic, because `Empty` is the
/// common result for an unset field:
///
/// ```
/// use buffa_descriptor::reflect::{DynamicMessage, ReflectCow};
///
/// fn into_dynamic(cow: ReflectCow<'_>) -> DynamicMessage {
///     match cow {
///         // Moves the box's contents out without copying the message.
///         ReflectCow::Owned(boxed) => *boxed,
///         other => other.to_dynamic(),
///     }
/// }
/// ```
///
/// A `match` that names every current variant and has no wildcard arm does not
/// compile:
///
/// ```compile_fail,E0004
/// use buffa_descriptor::reflect::ReflectCow;
///
/// fn kind(cow: &ReflectCow<'_>) -> &'static str {
///     match cow {
///         ReflectCow::Borrowed(_) => "borrowed",
///         ReflectCow::Owned(_) => "owned",
///         ReflectCow::Empty(_) => "empty",
///     }
/// }
/// ```
///
/// Boxing the `Owned` variant is load-bearing for [`ValueRef`](super::ValueRef)'s
/// size budget. The dominant variant is `Borrowed(&dyn ReflectMessage)`, a
/// 16-byte fat pointer; with the 1-byte discriminant aligned to 8 bytes,
/// `ReflectCow` is 24 bytes. `Owned(Box<DynamicMessage>)` is a thin 8-byte
/// pointer, so it doesn't increase the footprint, and neither does
/// `Empty(EmptyMessage)`, a pool reference plus a `u32` index. If `DynamicMessage`
/// (~56 bytes: an `Arc`, a `MessageIndex`, a field map, and an
/// `UnknownFields`) were inlined instead of boxed, `ReflectCow` would jump
/// to ~64 bytes — and since `ValueRef::Message(ReflectCow)` sets the floor
/// for `ValueRef`'s size, that would triple `ValueRef` from 32 to ~72 bytes,
/// pushing every `get()` (including hot-path scalar reads) across two cache
/// lines. The one extra heap allocation per `Owned` fires only at entry
/// points and mixed-mode boundaries, where a full encode/decode is already
/// happening — noise against that backdrop.
///
/// The `const _:` assertion in `value.rs` locks the budget in.
#[non_exhaustive]
pub enum ReflectCow<'a> {
    /// Borrowed reflective view over the source — the vtable path.
    Borrowed(&'a dyn ReflectMessage),
    /// Owned dynamic snapshot — the bridge path.
    Owned(Box<DynamicMessage>),
    /// Default instance of a message type — an unset singular message field
    /// of a [`DynamicMessage`].
    Empty(EmptyMessage<'a>),
}

impl core::fmt::Debug for ReflectCow<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Borrowed(_) => write!(f, "ReflectCow::Borrowed(..)"),
            Self::Owned(d) => f.debug_tuple("ReflectCow::Owned").field(d).finish(),
            Self::Empty(e) => f.debug_tuple("ReflectCow::Empty").field(e).finish(),
        }
    }
}

impl<'a> ReflectCow<'a> {
    /// Snapshot the underlying message as a [`DynamicMessage`].
    #[must_use]
    pub fn to_dynamic(&self) -> DynamicMessage {
        match self {
            Self::Borrowed(m) => m.to_dynamic(),
            Self::Owned(d) => (**d).clone(),
            Self::Empty(e) => e.to_dynamic(),
        }
    }
}

impl<'a> core::ops::Deref for ReflectCow<'a> {
    type Target = dyn ReflectMessage + 'a;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Borrowed(m) => *m,
            Self::Owned(d) => &**d,
            Self::Empty(e) => e,
        }
    }
}

/// Codegen entry point for reflection.
///
/// Codegen emits an impl for every generated message type whenever any
/// reflection mode is enabled. The body varies by mode: bridge mode boxes a
/// [`DynamicMessage`], vtable mode borrows the struct directly. The call site
/// is always `foo.reflect()` — flipping modes requires no diff.
#[rustversion::attr(
    since(1.78),
    diagnostic::on_unimplemented(
        message = "`{Self}` does not implement `Reflectable` — no reflection is enabled for this message type",
        note = "if `{Self}` comes from another buffa-generated crate via an extern path (well-known types resolve to `buffa-types` by default), enable that crate's reflection feature, e.g. `buffa-types = {{ version = \"...\", features = [\"reflect\"] }}`",
        note = "if `{Self}` is generated in this crate, enable reflection in its `build.rs` config: `generate_reflection(true)` (vtable) or `reflect_mode(ReflectMode::Bridge)` for the smaller bridge impl — either emits `Reflectable`"
    )
)]
pub trait Reflectable {
    /// A read-only reflective handle over `self`.
    ///
    /// # Performance
    ///
    /// Which body codegen emits depends on the reflection mode:
    ///
    /// - **Bridge mode** — `reflect()` is one full encode + decode round-trip
    ///   plus a heap allocation per call, returning an owned `DynamicMessage`
    ///   snapshot. The first call also pays a one-time pool build cost (linking
    ///   the embedded `FileDescriptorSet`). A field that doesn't decode is an
    ///   unknown field in the snapshot: see
    ///   [`DynamicMessage::has_undecoded_fields`].
    /// - **Vtable mode** — `reflect()` borrows `self` directly
    ///   (`ReflectCow::Borrowed`), with no round-trip and no allocation; the
    ///   reflective accessors read the message's fields in place.
    ///
    /// Either way the returned handle borrows `self` (the signature ties it to
    /// `&self`), so the call site is identical between modes. Hold onto the
    /// handle for repeated reads rather than calling `reflect()` per field; for
    /// an owned snapshot that outlives `self`, use
    /// [`ReflectCow::to_dynamic`](super::ReflectCow::to_dynamic).
    ///
    /// # Panics
    ///
    /// The bridge-mode body panics if the embedded `FileDescriptorSet` is
    /// malformed or `Self::FULL_NAME` is not registered in the package pool —
    /// both indicate a codegen bug, not consumer misuse. (Vtable mode resolves
    /// the descriptor lazily on first access with the same invariant.) The
    /// bridge-mode body also panics if the encoded size of `self` exceeds the
    /// 2 GiB protobuf limit.
    ///
    /// # Setup
    ///
    /// The `Reflectable` impl is generated by enabling
    /// `buffa_build::Config::generate_reflection(true)` (bridge) or
    /// `generate_reflection_vtable(true)` (vtable) in `build.rs`. The consuming
    /// crate must also depend on `buffa-descriptor` with its `reflect` feature
    /// and on `std`.
    #[must_use = "reflect() returns a reflective handle borrowing self; bind it before reading fields"]
    fn reflect(&self) -> ReflectCow<'_>;

    // `reflect_mut(&mut self) -> ReflectCowMut<'_>` is part of the design but
    // deferred to the MergeSink work sketched in
    // docs/investigations/reflection.md.
}
