//! A pure-Rust Protocol Buffers runtime with first-class **editions** support,
//! zero-copy views, and `no_std` compatibility.
//!
//! This is the runtime crate. For code generation, see `buffa-build` (for
//! `build.rs` integration) or `protoc-gen-buffa` (for use as a `protoc` plugin).
//!
//! # Quick start
//!
//! Generated message types implement [`Message`]. Encode and decode:
//!
//! ```no_run
//! # use buffa::__doctest_fixtures::Person;
//! use buffa::Message;
//!
//! # fn example(bytes: &[u8]) -> Result<(), buffa::DecodeError> {
//! # let person = Person::default();
//! # let mut existing = Person::default();
//! // Encode to a Vec<u8> or bytes::Bytes
//! let bytes: Vec<u8> = person.encode_to_vec();
//! let bytes: buffa::bytes::Bytes = person.encode_to_bytes();  // re-export of `bytes` crate
//!
//! // Decode from a byte slice
//! let decoded = Person::decode_from_slice(&bytes)?;
//!
//! // Merge into an existing message (proto3 last-wins / proto2 merge semantics)
//! existing.merge_from_slice(&bytes)?;
//! # Ok(())
//! # }
//! ```
//!
//! For untrusted input, use [`DecodeOptions`] to tighten limits:
//!
//! ```no_run
//! # use buffa::__doctest_fixtures::Person;
//! use buffa::DecodeOptions;
//!
//! # fn example(bytes: &[u8]) -> Result<(), buffa::DecodeError> {
//! let msg: Person = DecodeOptions::new()
//!     .with_recursion_limit(50)
//!     .with_max_message_size(1024 * 1024)     // 1 MiB
//!     .with_unknown_field_limit(10_000)        // unknown fields per decode
//!     .decode_from_slice(&bytes)?;
//! # Ok(())
//! # }
//! ```
//!
//! The trait-level convenience methods (`decode_from_slice`, `merge_from_slice`)
//! use a fixed recursion limit of [`RECURSION_LIMIT`] (100), a fixed
//! [`DEFAULT_UNKNOWN_FIELD_LIMIT`] (1,000,000) bounding how many unknown
//! fields the decoder will materialize, and no explicit size cap — a
//! `&[u8]` is already bounded by whatever allocated it. Use `DecodeOptions`
//! to tune these, e.g. to reject oversized inputs at the decode entry point
//! rather than at the allocator.
//!
//! # Where is `#[derive(Message)]`?
//!
//! There isn't one: message types are generated from `.proto` files, so the
//! portable schema stays the source of truth for every language and for
//! tooling such as schema registries and breaking-change checks. To give a
//! generated field an existing Rust type, see the guide's
//! [custom-type support][custom-types].
//!
//! [custom-types]: https://github.com/anthropics/buffa/blob/main/docs/guide.md#custom-type-implementations
//!
//! # Zero-copy views
//!
//! Every owned message type `Foo` has a corresponding `FooView<'a>` that
//! borrows `string` and `bytes` fields directly from the input buffer — no
//! allocation on the read path. See the [`view`] module.
//!
//! ```no_run
//! # use buffa::__doctest_fixtures::PersonView;
//! # use buffa::view::MessageView;
//! # fn example(wire_bytes: &[u8]) -> Result<(), buffa::DecodeError> {
//! let req = PersonView::decode_view(&wire_bytes)?;
//! println!("name: {}", req.name);  // &'a str, zero-copy
//! # Ok(())
//! # }
//! ```
//!
//! # Feature flags
//!
//! | Flag | Default | Enables |
//! |------|:-------:|---------|
//! | `std` | ✓ | `std::io::Read` decoders, `std::collections::HashMap` for map fields, thread-local JSON parse options (the `json` module) |
//! | `json` |  | Proto3 JSON via `serde` (the `json_helpers` and `any_registry` modules) |
//! | `text` |  | Textproto (human-readable) encoding and decoding |
//! | `arbitrary` |  | `arbitrary::Arbitrary` impls for fuzzing |
//!
//! Generated `string` / `bytes` fields can use a custom owned type (any type
//! satisfying [`ProtoString`] / [`ProtoBytes`]) selected at code-generation
//! time through `buffa_build`'s `string_type` / `bytes_type` knobs. The chosen
//! crate is an ordinary dependency of the consuming crate — buffa does not
//! re-export it (see [`ProtoString`]).
//!
//! With `default-features = false` the crate is `#![no_std]` (requires
//! `alloc`). Proto3 JSON serialization still works without `std` via
//! `serde` + `serde_json` with their own `alloc` features.
//!
//! # Key types
//!
//! | Type | Purpose |
//! |------|---------|
//! | [`Message`] | Core trait for encode / decode / merge |
//! | [`MessageName`] | Compile-time `FULL_NAME` const (`"pkg.Msg"`) for generic dispatch |
//! | [`DecodeOptions`] | Configurable recursion and size limits |
//! | [`MessageField<T>`](MessageField) | Optional sub-message with transparent `Deref` to default |
//! | [`EnumValue<E>`](EnumValue) | Open enum wrapper (`Known(E)` / `Unknown(i32)`) |
//! | [`UnknownFields`] | Unknown-field preservation for round-trip fidelity |
//! | [`Extension<C>`](Extension) | Typed extension descriptor (codegen-emitted `pub const`) |
//! | [`ExtensionSet`] | Get/set extensions via unknown-field storage |
//! | [`view::MessageView`] | Zero-copy borrowed view trait |
//! | [`view::OwnedView<V>`](view::OwnedView) | Self-contained `'static` view backed by `Bytes` |
//! | [`view::ViewReborrow`] | Expose real borrow lifetime from `OwnedView` via [`reborrow`](view::OwnedView::reborrow) |
//! | [`view::ViewLifetimeParametric`] | `unsafe` marker required by every `OwnedView` constructor — the view keeps no buffer borrow past itself |
//!
//! # `no_std`
//!
//! ```sh
//! cargo add buffa --no-default-features
//! ```
//!
//! Generated code uses `::buffa::alloc::string::String` etc. rather than
//! relying on the prelude, so it compiles unchanged on bare-metal targets.
//! Map fields use `std::collections::HashMap` (`hashbrown::HashMap` under
//! `no_std`) with the [`foldhash`] hasher on both paths — see [`Map`] for
//! the rationale and the opt-out.

#![cfg_attr(not(feature = "std"), no_std)]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![deny(rustdoc::broken_intra_doc_links)]
// Crate-level examples above use the `__doctest_fixtures` stubs (Person,
// PersonView) and compile as `no_run`. Examples in module/item docs that
// reference types specific to a user's schema (Address, Inner, etc.)
// remain `ignore` — the fixture boilerplate would exceed the example.

// Re-exported for use in generated code so that downstream crates only need
// to depend on `buffa`, not on `alloc`, `bytes`, or `serde_json` directly.
#[doc(hidden)]
pub extern crate alloc;
#[doc(hidden)]
pub use ::bytes;
// The JSON converters that codegen emits for an extension take and return a
// `::buffa::serde_json::Value`. Re-export so that path resolves without the
// consumer adding `serde_json` to its own `Cargo.toml`.
//
// `serde` is *not* re-exported: the `#[derive(::serde::Serialize)]` macro
// emits `extern crate serde as _serde;` by default, so the consumer crate
// must depend on `serde` directly. Routing it through a re-export would
// require stamping `#[serde(crate = "::buffa::serde")]` on every generated
// derive (and rewriting every other emitted `::serde::` path) — feasible,
// but not done. Keep `serde` in the documented consumer requirements.
#[cfg(feature = "json")]
#[doc(hidden)]
pub use ::serde_json;

/// Include the generated stitcher for a proto **package** from `OUT_DIR`.
///
/// Codegen emits one `<pkg>.mod.rs` per package which `include!`s the
/// per-proto content files and authors the `__buffa::{view, oneof, ext}`
/// ancillary tree, so a single macro call brings in everything.
///
/// `$pkg` is the **dotted proto package literal** exactly as it appears
/// in the `.proto`'s `package` declaration (e.g. `"google.protobuf"`,
/// not a Rust path or the `.proto` file path). For protos with no
/// `package` declaration, pass `"__buffa"` (the reserved sentinel; no
/// real package can use it).
///
/// ```ignore
/// pub mod my_pkg {
///     buffa::include_proto!("my.pkg");
/// }
/// ```
///
/// For checked-in generated code (no `OUT_DIR`), use
/// [`include_proto_relative!`].
#[macro_export]
macro_rules! include_proto {
    ($pkg:literal) => {
        include!(concat!(env!("OUT_DIR"), "/", $pkg, ".mod.rs"));
    };
}

/// Like [`include_proto!`] but takes a relative directory instead of
/// reading `OUT_DIR` — for crates that check generated code into the
/// source tree (e.g. `buffa-types`, `buffa-descriptor`).
///
/// `$pkg` is the dotted proto package literal exactly as in the
/// `.proto`'s `package` declaration; for the unnamed package pass
/// `"__buffa"`. `$dir` is relative to the calling source file.
///
/// ```ignore
/// pub mod protobuf {
///     buffa::include_proto_relative!("generated", "google.protobuf");
/// }
/// ```
#[macro_export]
macro_rules! include_proto_relative {
    ($dir:literal, $pkg:literal) => {
        include!(concat!($dir, "/", $pkg, ".mod.rs"));
    };
}

/// Test helper: a [`DecodeContext`] at `depth` with a fresh default-size
/// unknown-field allowance. Leaks the limit cell (tests only) so the
/// context can be passed around without scope gymnastics.
#[cfg(test)]
pub(crate) fn test_ctx(depth: u32) -> DecodeContext<'static> {
    let limit = alloc::boxed::Box::leak(alloc::boxed::Box::new(core::cell::Cell::new(
        DEFAULT_UNKNOWN_FIELD_LIMIT,
    )));
    DecodeContext::new(depth, limit)
}

#[cfg(feature = "json")]
pub mod any_registry;
pub mod editions;
pub mod encode_sink;
pub mod encoding;
pub mod enumeration;
pub mod error;
pub mod extension;
#[cfg(feature = "json")]
pub mod extension_registry;
#[cfg(feature = "json")]
pub mod json;
#[cfg(feature = "json")]
pub mod json_helpers;
// Generated-code plumbing: codecs are named via turbofish by `write_to` /
// `merge_field` emission, never by hand-written code. Hidden so the codec
// ZSTs and their sealed traits don't surface as consumer API on docs.rs.
#[doc(hidden)]
pub mod map_codec;
pub mod message;
pub mod message_field;
pub mod message_set;
pub mod oneof;
mod size_cache;
// Runtime for table-driven message codecs, called by generated code; see the
// module docs.
#[doc(hidden)]
pub mod table;
#[cfg(test)]
pub(crate) mod test_doubles;
#[cfg(feature = "text")]
pub mod text;
#[cfg(any(feature = "json", feature = "text"))]
pub mod type_registry;
pub mod types;
pub mod unknown_fields;
pub mod view;

// ── User-facing re-exports ─────────────────────────────────────────────────────
// Types that appear in user code: trait bounds, field types, return types,
// and things users explicitly construct or call methods on.

pub use encode_sink::{EncodeSink, Rope, RopeBuf, DEFAULT_MIN_SEGMENT};
pub use enumeration::{EnumValue, Enumeration};
pub use error::{DecodeError, EncodeError};
pub use extension::{Extension, ExtensionCodec, ExtensionSet};
/// Re-exported so downstream code that needs to name the hasher type behind
/// [`Map`] (in an explicit signature, or to `with_capacity_and_hasher` without
/// inference) does so against buffa's `foldhash` version rather than a
/// separately-resolved one. This couples buffa's public-API semver to
/// `foldhash`'s major version. Most callers should not need this — `Map` and
/// `Default::default()` keep the hasher fully inferred.
pub use foldhash;
pub use map_codec::{Map, MapStorage};
pub use message::{
    checked_encode_size, saturate_size, DecodeContext, DecodeOptions, Message, MessageName,
    DEFAULT_ELEMENT_MEMORY_LIMIT, DEFAULT_UNKNOWN_FIELD_LIMIT, MAX_MESSAGE_BYTES, RECURSION_LIMIT,
};
#[doc(hidden)]
pub use message::{debug_assert_two_pass, encode_size_overflow};
pub use message_field::{DefaultInstance, Inline, MessageField, ProtoBox};
pub use oneof::Oneof;
pub use size_cache::{SizeCache, SizeCachePool};
pub use types::{AsSharedBytes, ProtoBytes, ProtoList, ProtoString, WirePayload};
pub use unknown_fields::{UnknownField, UnknownFieldData, UnknownFields};

#[cfg(feature = "text")]
pub use text::TextFormat;
pub use view::{
    DefaultViewInstance, HasMessageView, LazyMessageFieldView, LazyMessageView, LazyRepeatedView,
    MapView, MessageFieldView, MessageView, OwnedView, RepeatedView, UnknownFieldsView, ViewEncode,
    ViewLifetimeParametric, ViewReborrow,
};

/// Private re-exports used exclusively by generated code.
///
/// Not part of the public API. These items may change or disappear in any
/// release. Do not use them directly.
#[doc(hidden)]
pub mod __private {
    /// Whether the active JSON parse options reject a `google.protobuf.Any`
    /// `@type` without a `/`. The `Any` deserializer in `buffa-types` reads
    /// it.
    #[cfg(feature = "json")]
    #[must_use]
    pub fn strict_any_type_urls() -> bool {
        crate::json::strict_any_type_urls()
    }

    /// Charge `bytes` against the active JSON/YAML element-memory budget.
    #[cfg(feature = "json")]
    #[inline]
    pub fn charge_json_element_memory<E: serde::de::Error>(
        local_used: &mut usize,
        bytes: usize,
    ) -> Result<(), E> {
        crate::json::charge_element_memory(local_used, bytes)
    }

    /// Snapshot the remaining shared JSON element-memory budget (if in a scope).
    #[cfg(feature = "json")]
    #[inline]
    #[must_use]
    pub fn json_budget_snapshot() -> Option<usize> {
        crate::json::budget_snapshot()
    }

    /// Refund temporary JSON buffer charges to the active shared budget.
    #[cfg(feature = "json")]
    #[inline]
    pub fn refund_json_element_memory(bytes: usize) {
        crate::json::refund_element_memory(bytes);
    }

    /// Opaque RAII recursion guard returned by [`enter_json_recursion`].
    #[cfg(feature = "json")]
    #[must_use]
    pub struct JsonRecursionGuard(
        #[allow(dead_code)] crate::json::RecursionGuard,
        core::marker::PhantomData<*mut ()>,
    );

    /// Enter one level of JSON/YAML message or container recursion.
    #[cfg(feature = "json")]
    #[inline]
    pub fn enter_json_recursion<E: serde::de::Error>() -> Result<JsonRecursionGuard, E> {
        crate::json::enter_recursion()
            .map(|guard| JsonRecursionGuard(guard, core::marker::PhantomData))
    }

    /// `DeserializeSeed` for an unboxed nested message (e.g. a non-boxed oneof
    /// message variant) that enforces `recursion_limit` only when a non-null
    /// value is present.
    #[cfg(feature = "json")]
    pub struct NestedMessageSeed<T>(core::marker::PhantomData<fn() -> T>);

    #[cfg(feature = "json")]
    impl<T> NestedMessageSeed<T> {
        /// Create a new seed.
        #[inline]
        #[must_use]
        pub fn new() -> Self {
            Self(core::marker::PhantomData)
        }
    }

    #[cfg(feature = "json")]
    impl<T> Default for NestedMessageSeed<T> {
        fn default() -> Self {
            Self::new()
        }
    }

    #[cfg(feature = "json")]
    impl<'de, T: serde::Deserialize<'de>> serde::de::DeserializeSeed<'de> for NestedMessageSeed<T> {
        type Value = T;
        #[inline]
        fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<T, D::Error> {
            let _depth = crate::json::enter_recursion()?;
            T::deserialize(d)
        }
    }

    /// `DeserializeSeed` for a boxed nested message (e.g. a boxed oneof
    /// message variant) that enforces `recursion_limit` and charges
    /// `<P as ProtoBox<T>>::HEAP_FOOTPRINT` before deserializing `T`.
    #[cfg(feature = "json")]
    pub struct NestedBoxedMessageSeed<T, P>(core::marker::PhantomData<fn() -> (T, P)>);

    #[cfg(feature = "json")]
    impl<T, P> NestedBoxedMessageSeed<T, P> {
        /// Create a new seed.
        #[inline]
        #[must_use]
        pub fn new() -> Self {
            Self(core::marker::PhantomData)
        }
    }

    #[cfg(feature = "json")]
    impl<T, P> Default for NestedBoxedMessageSeed<T, P> {
        fn default() -> Self {
            Self::new()
        }
    }

    #[cfg(feature = "json")]
    impl<'de, T, P> serde::de::DeserializeSeed<'de> for NestedBoxedMessageSeed<T, P>
    where
        T: serde::Deserialize<'de>,
        P: crate::ProtoBox<T>,
    {
        type Value = T;
        #[inline]
        fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<T, D::Error> {
            let _depth = crate::json::enter_recursion()?;
            if P::HEAP_FOOTPRINT > 0 {
                let mut local = 0usize;
                crate::json::charge_element_memory(&mut local, P::HEAP_FOOTPRINT)?;
            }
            T::deserialize(d)
        }
    }

    /// Clamp a serde `size_hint` for elements of type `T` to both a fixed cap
    /// and the active JSON element-memory budget.
    #[cfg(feature = "json")]
    #[inline]
    #[must_use]
    pub fn clamp_json_size_hint<T>(hint: Option<usize>, local_used: usize) -> usize {
        crate::json_helpers::clamp_size_hint_for::<T>(hint, local_used)
    }

    /// Run `f` inside a shared JSON/YAML element-memory and recursion scope if
    /// no scope is already active; preserves any caller-active scope.
    #[cfg(all(feature = "json", feature = "std"))]
    #[inline]
    pub fn with_default_json_budget_if_unscoped<T>(f: impl FnOnce() -> T) -> T {
        crate::json::with_default_budget_if_unscoped(f)
    }

    /// Prefix classifier for element-memory limit error messages.
    #[cfg(feature = "json")]
    #[inline]
    #[must_use]
    pub fn is_element_memory_limit_message(msg: &str) -> bool {
        crate::json::is_element_memory_limit_message(msg)
    }

    /// Prefix classifier for recursion limit error messages.
    #[cfg(feature = "json")]
    #[inline]
    #[must_use]
    pub fn is_recursion_limit_message(msg: &str) -> bool {
        crate::json::is_recursion_limit_message(msg)
    }

    /// RAII guard that refunds temporary buffered element-memory charges taken
    /// between `before_snapshot` and the point `from_snapshot` is constructed.
    #[cfg(feature = "json")]
    pub struct JsonBudgetRefundGuard {
        scope_id: u64,
        thread: core::marker::PhantomData<*mut ()>,
        delta: usize,
    }

    #[cfg(feature = "json")]
    impl JsonBudgetRefundGuard {
        /// Compute the temporary delta spent since `before` and refund it on drop.
        #[inline]
        #[must_use]
        pub fn from_snapshot(before: Option<usize>) -> Self {
            let cost = before
                .zip(crate::json::budget_snapshot())
                .map_or(0, |(b, a)| b.saturating_sub(a));
            Self {
                delta: cost,
                scope_id: crate::json::budget_scope_id(),
                thread: core::marker::PhantomData,
            }
        }
    }

    #[cfg(feature = "json")]
    impl Drop for JsonBudgetRefundGuard {
        fn drop(&mut self) {
            if crate::json::budget_scope_id() == self.scope_id {
                crate::json::refund_element_memory(self.delta);
            }
        }
    }

    /// Memory footprint charged for a single retained [`UnknownField`](crate::UnknownField)
    /// decoded from JSON/YAML: its fixed slot size plus any heap bytes owned
    /// by `LengthDelimited` payloads.
    #[cfg(feature = "json")]
    #[inline]
    #[must_use]
    pub fn unknown_field_footprint(field: &crate::UnknownField) -> usize {
        fn cost(field: &crate::UnknownField, remaining: u32) -> Option<usize> {
            let slot = core::mem::size_of::<crate::UnknownField>();
            match &field.data {
                crate::UnknownFieldData::LengthDelimited(bytes) => slot.checked_add(bytes.len()),
                crate::UnknownFieldData::Group(children) => {
                    let next = remaining.checked_sub(1)?;
                    children
                        .iter()
                        .try_fold(slot, |sum, child| sum.checked_add(cost(child, next)?))
                }
                _ => Some(slot),
            }
        }
        // A custom extension can supply records that bypassed wire decoding.
        // Never traverse an unbounded tree, even for a size estimate.
        cost(field, crate::RECURSION_LIMIT).unwrap_or(usize::MAX)
    }

    /// Accumulator for decoded JSON extension records that charges each
    /// retained [`UnknownField`](crate::UnknownField) (including its
    /// `LengthDelimited` payload bytes) against the active element-memory budget.
    #[cfg(feature = "json")]
    pub struct ExtRecordsAcc {
        records: alloc::vec::Vec<crate::UnknownField>,
        local_used: usize,
    }

    #[cfg(feature = "json")]
    impl ExtRecordsAcc {
        /// Create an empty accumulator.
        #[inline]
        #[must_use]
        pub fn new() -> Self {
            Self {
                records: alloc::vec::Vec::new(),
                local_used: 0,
            }
        }

        /// Charge and append `records`.
        pub fn extend_charged<E: serde::de::Error>(
            &mut self,
            records: alloc::vec::Vec<crate::UnknownField>,
        ) -> Result<(), E> {
            for rec in records {
                let cost = unknown_field_footprint(&rec);
                crate::json::charge_element_memory(&mut self.local_used, cost)?;
                self.records.push(rec);
            }
            Ok(())
        }

        /// Move all accumulated records into `target`.
        #[inline]
        pub fn drain_into(self, target: &mut crate::UnknownFields) {
            for rec in self.records {
                target.push(rec);
            }
        }

        /// Convert accumulated records into [`UnknownFields`](crate::UnknownFields).
        #[inline]
        #[must_use]
        pub fn into_unknown_fields(self) -> crate::UnknownFields {
            let mut out = crate::UnknownFields::new();
            self.drain_into(&mut out);
            out
        }
    }

    #[cfg(feature = "json")]
    impl Default for ExtRecordsAcc {
        fn default() -> Self {
            Self::new()
        }
    }

    /// The memory one element of a repeated field occupies in the collection
    /// holding it, for charging against
    /// [`DecodeContext::register_element_memory`](crate::DecodeContext::register_element_memory).
    ///
    /// Takes the element by reference, so that generated code does not have to
    /// name its type. For an element of a view, see [`view_element_footprint`].
    #[inline(always)]
    #[must_use]
    pub fn element_footprint<T>(_element: &T) -> usize {
        core::mem::size_of::<T>()
    }

    /// The memory to charge for one element of a view's repeated field. This is
    /// the size of the view element or of the owned element that it converts
    /// to, whichever is larger.
    ///
    /// [`MessageView::to_owned_message`](crate::MessageView::to_owned_message)
    /// does not charge, so decoding charges for the conversion too. `_owned` is
    /// never called. It only sets the type of the owned element, which depends
    /// on the representations that are configured.
    #[inline(always)]
    #[must_use]
    pub fn view_element_footprint<V, M, L, T>(
        _view: &crate::RepeatedView<'_, V>,
        _owned: impl Fn(&M) -> &L,
    ) -> usize
    where
        L: core::ops::Deref<Target = [T]>,
    {
        core::mem::size_of::<V>().max(core::mem::size_of::<T>())
    }

    /// [`view_element_footprint`] for one entry of a view's map field.
    #[inline(always)]
    #[must_use]
    pub fn view_entry_footprint<K, V, M, C: crate::MapStorage>(
        _view: &crate::MapView<'_, K, V>,
        _owned: impl Fn(&M) -> &C,
    ) -> usize {
        let view = core::mem::size_of::<K>() + core::mem::size_of::<V>();
        let owned = core::mem::size_of::<C::Key>() + core::mem::size_of::<C::Value>();
        view.max(owned)
    }

    /// The memory to charge before decoding into a message field that stores its
    /// message behind a pointer: the size of the message, or 0 if the field is
    /// already set.
    #[inline(always)]
    #[must_use]
    pub fn boxed_message_footprint<T: Default, P: crate::ProtoBox<T>>(
        field: &crate::MessageField<T, P>,
    ) -> usize {
        if field.is_set() {
            0
        } else {
            core::mem::size_of::<T>()
        }
    }

    /// The memory to charge for the view of a message that the owned message
    /// stores behind a pointer. As for [`view_element_footprint`], this is the
    /// larger of the two sizes.
    #[inline(always)]
    #[must_use]
    pub fn boxed_view_footprint<'a, V: crate::MessageView<'a>>() -> usize {
        core::mem::size_of::<V>().max(core::mem::size_of::<V::Owned>())
    }

    /// Re-exported for use in generated `DefaultInstance` implementations.
    ///
    /// Generated code refers to this as `::buffa::__private::OnceBox<T>` so
    /// that downstream crates do not need a direct `once_cell` dependency.
    pub use once_cell::race::OnceBox;

    /// The concrete `map<K, V>` field type generated code uses by default.
    ///
    /// Generated code refers to this as `::buffa::__private::HashMap<K, V>`
    /// so that downstream crates do not need a direct dependency on the
    /// hasher or container crate.
    ///
    /// On `std` builds this is `std::collections::HashMap` parameterized with
    /// [`foldhash::fast::RandomState`] as the hasher; on `no_std` builds it is
    /// `hashbrown::HashMap` (which defaults to the same `foldhash` hasher).
    /// The table implementation is identical either way — `std::collections::HashMap`
    /// is itself a thin wrapper around hashbrown's SwissTable — so the only
    /// load-bearing choice here is the hasher.
    ///
    /// See [`Map`](crate::Map) for the hasher rationale and construction
    /// guidance.
    #[cfg(not(feature = "std"))]
    pub type HashMap<K, V> = hashbrown::HashMap<K, V>;
    #[cfg(feature = "std")]
    pub type HashMap<K, V> = std::collections::HashMap<K, V, foldhash::fast::RandomState>;

    // ── Type-agnostic `Arbitrary` builders for configurable owned types ──────
    //
    // Codegen attaches them to any field whose representation is non-default,
    // selecting by *kind* (string vs bytes, singular vs optional vs repeated)
    // rather than by the concrete type. They build the canonical `String` /
    // `Vec<u8>` first and convert through the `From` bound, so a substituted
    // type needs no native `Arbitrary` impl and codegen carries no knowledge of
    // any specific type. Materializing the canonical type first also keeps
    // byte-consumption order identical to the default-representation impl,
    // which the parity tests assert.

    /// Build a [`ProtoString`](crate::ProtoString) from `Arbitrary` bytes.
    #[cfg(feature = "arbitrary")]
    pub fn arbitrary_proto_string<S: crate::ProtoString>(
        u: &mut ::arbitrary::Unstructured<'_>,
    ) -> ::arbitrary::Result<S> {
        let s: ::alloc::string::String = ::arbitrary::Arbitrary::arbitrary(u)?;
        Ok(S::from(s))
    }

    /// Build an `Option<S>` for an explicit-presence `string` field.
    #[cfg(feature = "arbitrary")]
    pub fn arbitrary_proto_string_opt<S: crate::ProtoString>(
        u: &mut ::arbitrary::Unstructured<'_>,
    ) -> ::arbitrary::Result<::core::option::Option<S>> {
        let opt: ::core::option::Option<::alloc::string::String> =
            ::arbitrary::Arbitrary::arbitrary(u)?;
        Ok(opt.map(S::from))
    }

    /// Build the collection of a repeated `string` field: `Vec<S>`, or a
    /// custom [`ProtoList<S>`](crate::ProtoList). The `Deref` bound names the
    /// element type, so `S` is inferred from the field type.
    #[cfg(feature = "arbitrary")]
    pub fn arbitrary_proto_string_vec<S, L>(
        u: &mut ::arbitrary::Unstructured<'_>,
    ) -> ::arbitrary::Result<L>
    where
        S: crate::ProtoString,
        L: ::core::ops::Deref<Target = [S]> + ::core::convert::From<::alloc::vec::Vec<S>>,
    {
        let vv: ::alloc::vec::Vec<::alloc::string::String> = ::arbitrary::Arbitrary::arbitrary(u)?;
        Ok(L::from(vv.into_iter().map(S::from).collect()))
    }

    /// Build a [`ProtoBytes`](crate::ProtoBytes) from `Arbitrary` bytes.
    #[cfg(feature = "arbitrary")]
    pub fn arbitrary_proto_bytes<B: crate::ProtoBytes>(
        u: &mut ::arbitrary::Unstructured<'_>,
    ) -> ::arbitrary::Result<B> {
        let v: ::alloc::vec::Vec<u8> = ::arbitrary::Arbitrary::arbitrary(u)?;
        Ok(B::from(v))
    }

    /// Build an `Option<B>` for an explicit-presence `bytes` field.
    #[cfg(feature = "arbitrary")]
    pub fn arbitrary_proto_bytes_opt<B: crate::ProtoBytes>(
        u: &mut ::arbitrary::Unstructured<'_>,
    ) -> ::arbitrary::Result<::core::option::Option<B>> {
        let opt: ::core::option::Option<::alloc::vec::Vec<u8>> =
            ::arbitrary::Arbitrary::arbitrary(u)?;
        Ok(opt.map(B::from))
    }

    /// Build the collection of a repeated `bytes` field: `Vec<B>`, or a
    /// custom [`ProtoList<B>`](crate::ProtoList). The `Deref` bound names the
    /// element type, so `B` is inferred from the field type.
    #[cfg(feature = "arbitrary")]
    pub fn arbitrary_proto_bytes_vec<B, L>(
        u: &mut ::arbitrary::Unstructured<'_>,
    ) -> ::arbitrary::Result<L>
    where
        B: crate::ProtoBytes,
        L: ::core::ops::Deref<Target = [B]> + ::core::convert::From<::alloc::vec::Vec<B>>,
    {
        let vv: ::alloc::vec::Vec<::alloc::vec::Vec<u8>> = ::arbitrary::Arbitrary::arbitrary(u)?;
        Ok(L::from(vv.into_iter().map(B::from).collect()))
    }

    // `map` fields: one builder per combination of slots that need converting.
    // A slot converts when its type is a custom `string` type or a non-default
    // `bytes` type; any other slot uses its own `Arbitrary` impl. All of them are
    // generic over the container (any `MapStorage`), so a `HashMap`, `BTreeMap`
    // or custom map field uses the same builder, and a custom container needs
    // no `Arbitrary` impl on these fields.

    /// Build a map from entries of the source types `K` and `V`, converting
    /// each slot through `From`. A slot that needs no conversion passes its
    /// own type (`From<T> for T`). Consumes the same bytes as
    /// `HashMap<K, V>`'s `Arbitrary` impl.
    #[cfg(feature = "arbitrary")]
    fn arbitrary_map_from<'a, C, K, V>(
        u: &mut ::arbitrary::Unstructured<'a>,
    ) -> ::arbitrary::Result<C>
    where
        C: crate::map_codec::MapStorage + Default,
        C::Key: ::core::convert::From<K>,
        C::Value: ::core::convert::From<V>,
        K: ::arbitrary::Arbitrary<'a>,
        V: ::arbitrary::Arbitrary<'a>,
    {
        let mut out = C::default();
        for entry in u.arbitrary_iter::<(K, V)>()? {
            let (key, value) = entry?;
            out.storage_insert(key.into(), value.into());
        }
        Ok(out)
    }

    /// Build a `map<K, bytes>` field whose value is a non-default `bytes` type
    /// (`bytes::Bytes` or a custom one) and whose key is not a custom string.
    #[cfg(feature = "arbitrary")]
    pub fn arbitrary_proto_bytes_map<'a, C>(
        u: &mut ::arbitrary::Unstructured<'a>,
    ) -> ::arbitrary::Result<C>
    where
        C: crate::map_codec::MapStorage + Default,
        C::Key: ::arbitrary::Arbitrary<'a>,
        C::Value: crate::ProtoBytes,
    {
        arbitrary_map_from::<C, C::Key, ::alloc::vec::Vec<u8>>(u)
    }

    /// Build a `map<string, V>` field whose key is a custom string type and
    /// whose value is neither a custom string nor a non-default `bytes` type.
    #[cfg(feature = "arbitrary")]
    pub fn arbitrary_proto_string_map_key<'a, C>(
        u: &mut ::arbitrary::Unstructured<'a>,
    ) -> ::arbitrary::Result<C>
    where
        C: crate::map_codec::MapStorage + Default,
        C::Key: crate::ProtoString,
        C::Value: ::arbitrary::Arbitrary<'a>,
    {
        arbitrary_map_from::<C, ::alloc::string::String, C::Value>(u)
    }

    /// Build a `map<K, string>` field whose value is a custom string type and
    /// whose key is not a `string`.
    #[cfg(feature = "arbitrary")]
    pub fn arbitrary_proto_string_map_value<'a, C>(
        u: &mut ::arbitrary::Unstructured<'a>,
    ) -> ::arbitrary::Result<C>
    where
        C: crate::map_codec::MapStorage + Default,
        C::Key: ::arbitrary::Arbitrary<'a>,
        C::Value: crate::ProtoString,
    {
        arbitrary_map_from::<C, C::Key, ::alloc::string::String>(u)
    }

    /// Build a `map<string, string>` field whose key and value are a custom
    /// string type.
    #[cfg(feature = "arbitrary")]
    pub fn arbitrary_proto_string_map<'a, C>(
        u: &mut ::arbitrary::Unstructured<'a>,
    ) -> ::arbitrary::Result<C>
    where
        C: crate::map_codec::MapStorage + Default,
        C::Key: crate::ProtoString,
        C::Value: crate::ProtoString,
    {
        arbitrary_map_from::<C, ::alloc::string::String, ::alloc::string::String>(u)
    }

    /// Build a `map<string, bytes>` field whose key is a custom string type
    /// and whose value is a non-default `bytes` type.
    #[cfg(feature = "arbitrary")]
    pub fn arbitrary_proto_string_bytes_map<'a, C>(
        u: &mut ::arbitrary::Unstructured<'a>,
    ) -> ::arbitrary::Result<C>
    where
        C: crate::map_codec::MapStorage + Default,
        C::Key: crate::ProtoString,
        C::Value: crate::ProtoBytes,
    {
        arbitrary_map_from::<C, ::alloc::string::String, ::alloc::vec::Vec<u8>>(u)
    }
}

#[cfg(all(test, feature = "arbitrary"))]
mod arbitrary_tests {
    use super::__private::{
        arbitrary_proto_bytes, arbitrary_proto_bytes_map, arbitrary_proto_bytes_opt,
        arbitrary_proto_bytes_vec, arbitrary_proto_string_bytes_map, arbitrary_proto_string_map,
        arbitrary_proto_string_map_key, arbitrary_proto_string_map_value, HashMap,
    };
    use ::bytes::Bytes;
    use alloc::{string::String, vec::Vec};
    use arbitrary::{Arbitrary, Unstructured};

    /// Non-zero seed so the helper has data to consume — an all-zero buffer
    /// deterministically produces empty vectors regardless of whether the
    /// helper's inner `Arbitrary` call is wired correctly. The exact lengths
    /// that arise depend on the `arbitrary` crate's internal byte-consumption
    /// strategy (and may change between versions), so the tests below assert
    /// equivalence against the underlying `Vec<u8>` impl from an identical
    /// `Unstructured` rather than a hard-coded non-empty length.
    const SEED: [u8; 128] = {
        let mut a = [0u8; 128];
        let mut i = 0;
        while i < 128 {
            a[i] = (i as u8).wrapping_mul(31).wrapping_add(7);
            i += 1;
        }
        a
    };

    // The generic `arbitrary_proto_bytes*` builders construct the canonical
    // `Vec<u8>` and convert via `From`, so for any `ProtoBytes` type they must
    // mirror the underlying `Vec<u8>` / `Option<Vec<u8>>` / `Vec<Vec<u8>>`
    // impls byte-for-byte. Exercised here against `bytes::Bytes`.
    #[test]
    fn arbitrary_proto_bytes_matches_vec_u8() {
        let b: Bytes = arbitrary_proto_bytes(&mut Unstructured::new(&SEED)).unwrap();
        let v: Vec<u8> = Arbitrary::arbitrary(&mut Unstructured::new(&SEED)).unwrap();
        assert_eq!(b.as_ref(), v.as_slice());
        assert!(b.len() <= SEED.len());
    }

    #[test]
    fn arbitrary_proto_bytes_opt_matches_option_vec_u8() {
        let b: Option<Bytes> = arbitrary_proto_bytes_opt(&mut Unstructured::new(&SEED)).unwrap();
        let v: Option<Vec<u8>> = Arbitrary::arbitrary(&mut Unstructured::new(&SEED)).unwrap();
        assert_eq!(b.is_some(), v.is_some());
        assert_eq!(
            b.as_ref().map(|x| x.to_vec()),
            v,
            "Option<Bytes> builder must mirror Option<Vec<u8>>"
        );
    }

    #[test]
    fn arbitrary_proto_bytes_vec_matches_vec_vec_u8() {
        let bs: Vec<Bytes> = arbitrary_proto_bytes_vec(&mut Unstructured::new(&SEED)).unwrap();
        let vs: Vec<Vec<u8>> = Arbitrary::arbitrary(&mut Unstructured::new(&SEED)).unwrap();
        assert_eq!(bs.len(), vs.len());
        for (b, v) in bs.iter().zip(&vs) {
            assert_eq!(b.as_ref(), v.as_slice());
        }
    }

    /// A custom repeated collection with no `Arbitrary` impl.
    #[derive(Debug, PartialEq)]
    struct List<T>(Vec<T>);

    impl<T> core::ops::Deref for List<T> {
        type Target = [T];
        fn deref(&self) -> &[T] {
            &self.0
        }
    }

    impl<T> From<Vec<T>> for List<T> {
        fn from(v: Vec<T>) -> Self {
            List(v)
        }
    }

    // The repeated builders return whatever collection the field uses; the
    // element type is inferred from the collection.
    #[test]
    fn arbitrary_proto_vec_builders_fill_a_custom_collection() {
        use super::__private::arbitrary_proto_string_vec;

        let bs: List<Bytes> = arbitrary_proto_bytes_vec(&mut Unstructured::new(&SEED)).unwrap();
        let vs: Vec<Vec<u8>> = Arbitrary::arbitrary(&mut Unstructured::new(&SEED)).unwrap();
        assert!(!vs.is_empty(), "the seed must produce elements");
        assert_eq!(bs.iter().map(|b| b.to_vec()).collect::<Vec<_>>(), vs);

        let ss: List<String> = arbitrary_proto_string_vec(&mut Unstructured::new(&SEED)).unwrap();
        let vs: Vec<String> = Arbitrary::arbitrary(&mut Unstructured::new(&SEED)).unwrap();
        assert!(!vs.is_empty(), "the seed must produce elements");
        assert_eq!(ss, List(vs));
    }

    // The generic `arbitrary_proto_string` builder is the identity for `String`;
    // confirm it consumes bytes identically to the native `String` impl.
    #[test]
    fn arbitrary_proto_string_matches_string() {
        use super::__private::arbitrary_proto_string;

        let s: String = arbitrary_proto_string(&mut Unstructured::new(&SEED)).unwrap();
        let v: String = Arbitrary::arbitrary(&mut Unstructured::new(&SEED)).unwrap();
        assert_eq!(s, v);
    }

    // The map builders consume the same bytes as the native `HashMap<K, V>`
    // impl of the source types. `String` and `Bytes` stand in for the custom
    // types; the `string_map` fixture in `buffa-test` covers a real newtype.
    fn native_map<K, V>() -> HashMap<K, V>
    where
        K: for<'a> Arbitrary<'a> + Eq + core::hash::Hash,
        V: for<'a> Arbitrary<'a>,
    {
        let native: HashMap<K, V> = Arbitrary::arbitrary(&mut Unstructured::new(&SEED)).unwrap();
        assert!(!native.is_empty(), "the seed must produce map entries");
        native
    }

    #[test]
    fn arbitrary_proto_string_map_key_matches_native_map() {
        let mapped: HashMap<String, u32> =
            arbitrary_proto_string_map_key(&mut Unstructured::new(&SEED)).unwrap();
        assert_eq!(mapped, native_map::<String, u32>());
    }

    #[test]
    fn arbitrary_proto_string_map_value_matches_native_map() {
        let mapped: HashMap<u32, String> =
            arbitrary_proto_string_map_value(&mut Unstructured::new(&SEED)).unwrap();
        assert_eq!(mapped, native_map::<u32, String>());
    }

    #[test]
    fn arbitrary_proto_string_map_matches_native_map() {
        let mapped: HashMap<String, String> =
            arbitrary_proto_string_map(&mut Unstructured::new(&SEED)).unwrap();
        assert_eq!(mapped, native_map::<String, String>());
    }

    #[test]
    fn arbitrary_proto_string_map_key_fills_a_btree_map() {
        use alloc::collections::BTreeMap;

        let mapped: BTreeMap<String, u32> =
            arbitrary_proto_string_map_key(&mut Unstructured::new(&SEED)).unwrap();
        let native = native_map::<String, u32>();
        assert_eq!(mapped, native.into_iter().collect());
    }

    /// A custom map container with no `Arbitrary` impl.
    #[derive(Default)]
    struct PairList(Vec<(String, u32)>);

    impl crate::map_codec::MapStorage for PairList {
        type Key = String;
        type Value = u32;
        fn storage_len(&self) -> usize {
            self.0.len()
        }
        fn storage_insert(&mut self, key: String, value: u32) {
            self.0.retain(|(k, _)| *k != key);
            self.0.push((key, value));
        }
        fn storage_clear(&mut self) {
            self.0.clear();
        }
        fn storage_iter<'a>(&'a self) -> impl Iterator<Item = (&'a String, &'a u32)>
        where
            String: 'a,
            u32: 'a,
        {
            self.0.iter().map(|(k, v)| (k, v))
        }
    }

    #[test]
    fn arbitrary_proto_string_map_key_fills_a_container_without_arbitrary() {
        let mapped: PairList =
            arbitrary_proto_string_map_key(&mut Unstructured::new(&SEED)).unwrap();
        let mapped: HashMap<String, u32> = mapped.0.into_iter().collect();
        assert_eq!(mapped, native_map::<String, u32>());
    }

    fn to_vec_values<K: Eq + core::hash::Hash>(map: HashMap<K, Bytes>) -> HashMap<K, Vec<u8>> {
        map.into_iter().map(|(k, v)| (k, v.to_vec())).collect()
    }

    #[test]
    fn arbitrary_proto_bytes_map_matches_native_map() {
        let mapped: HashMap<u32, Bytes> =
            arbitrary_proto_bytes_map(&mut Unstructured::new(&SEED)).unwrap();
        assert_eq!(to_vec_values(mapped), native_map::<u32, Vec<u8>>());
    }

    #[test]
    fn arbitrary_proto_string_bytes_map_matches_native_map() {
        let mapped: HashMap<String, Bytes> =
            arbitrary_proto_string_bytes_map(&mut Unstructured::new(&SEED)).unwrap();
        assert_eq!(to_vec_values(mapped), native_map::<String, Vec<u8>>());
    }
}

/// Minimal fixture types for compile-checking doc examples.
///
/// These stand in for generated message types (`Person`, `PersonView`, etc.)
/// so that crate-level `//!` examples can be `no_run` instead of `ignore`.
/// The module is `#[doc(hidden)]` — it appears in neither rendered docs
/// nor IDE autocomplete — and its contents are stripped by LTO in release
/// builds if unused. Not part of the public API; may change at any time.
///
/// README.md examples remain `ignore` because GitHub/crates.io Markdown
/// rendering would show hidden `#` lines.
#[doc(hidden)]
pub mod __doctest_fixtures {
    use crate::*;

    #[derive(Clone, Default, PartialEq)]
    pub struct Person {
        pub name: alloc::string::String,
        pub id: i32,
    }

    impl DefaultInstance for Person {
        fn default_instance() -> &'static Self {
            static INST: __private::OnceBox<Person> = __private::OnceBox::new();
            INST.get_or_init(|| alloc::boxed::Box::new(Self::default()))
        }
    }

    impl Message for Person {
        fn compute_size(&self, _cache: &mut SizeCache) -> u32 {
            0
        }
        fn write_to(&self, _cache: &mut SizeCache, _buf: &mut impl crate::EncodeSink) {}
        fn merge_field(
            &mut self,
            tag: crate::encoding::Tag,
            buf: &mut impl bytes::Buf,
            _ctx: DecodeContext<'_>,
        ) -> Result<(), DecodeError> {
            crate::encoding::skip_field(tag, buf)
        }
        fn clear(&mut self) {
            *self = Self::default();
        }
    }

    #[derive(Clone, Debug, Default)]
    pub struct PersonView<'a> {
        pub name: &'a str,
        pub id: i32,
    }

    impl<'a> view::MessageView<'a> for PersonView<'a> {
        type Owned = Person;
        fn decode_view(_buf: &'a [u8]) -> Result<Self, DecodeError> {
            // Stub: examples are `no_run`, so this never executes.
            Ok(PersonView::default())
        }
        fn merge_view_field(
            &mut self,
            _tag: encoding::Tag,
            cur: &'a [u8],
            _before_tag: &'a [u8],
            _ctx: DecodeContext<'_>,
        ) -> Result<&'a [u8], DecodeError> {
            // Stub for the doc-example view; never executes.
            Ok(cur)
        }
        fn to_owned_message(&self) -> Result<Person, DecodeError> {
            Ok(Person {
                name: self.name.into(),
                id: self.id,
            })
        }
    }

    impl view::ViewReborrow for PersonView<'static> {
        type Reborrowed<'b> = PersonView<'b>;
        fn reborrow<'b>(this: &'b Self) -> &'b Self::Reborrowed<'b> {
            this
        }
    }

    // SAFETY: `PersonView<'a>` is generic over `'a`; every impl on it other
    // than the canonical `ViewReborrow` shape above is parametric in `'a`, so
    // none can retain a buffer borrow past `Self`.
    unsafe impl view::ViewLifetimeParametric for PersonView<'static> {}
}
