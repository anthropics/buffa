// Wrap generated code in the package module so intra-file type references
// (e.g. `basic::Status`, `basic::Address`) resolve correctly.
//
// The clippy allows suppress lints that fire on generated code patterns:
// - derivable_impls: generated enum Default impls are explicit rather than derived
// - match_single_binding: empty messages generate a single-arm wildcard merge match
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod basic {
    buffa::include_proto!("basic");
}

/// `[debug_redact = true]` — generated Debug impls print a placeholder
/// instead of the annotated field's value.
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod debug_redact {
    buffa::include_proto!("debug_redact");
}

/// `[deprecated = true]` — generated fields, oneof variants and enum values
/// carry `#[deprecated]`, and the items that must visit them carry
/// `#[allow(deprecated)]`, so this module compiles without warnings.
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod deprecated {
    buffa::include_proto!("deprecated");
}

/// The same file with `deprecated_markers(false)`: only what `build.rs` marks
/// by hand is `#[deprecated]`.
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod deprecated_unmarked {
    include!(concat!(
        env!("OUT_DIR"),
        "/deprecated_unmarked/deprecated.mod.rs"
    ));
}

/// `[default = DEPRECATED_VALUE]` in proto2: no field is deprecated, yet the
/// generated default, `clear` and extension getter name a deprecated variant.
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod deprecated_proto2 {
    buffa::include_proto!("deprecated_proto2");
}

/// `oneof_struct_field_attribute` — `build.rs` derives `serde::Serialize` and
/// puts a serde attribute on the struct field holding the oneof.
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod oneof_struct_field_attr {
    buffa::include_proto!("oneof_struct_field_attr");
}

/// `skip_debug` — hand-written `Debug` impls for the types `build.rs` names
/// in its rules.
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod skip_debug {
    buffa::include_proto!("skip_debug");

    use core::fmt;

    impl fmt::Debug for Token {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "Token#{}", self.id)
        }
    }

    impl fmt::Debug for token::Holder {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Self::User(name) => write!(f, "user:{name}"),
                Self::Service(id) => write!(f, "service:{id}"),
            }
        }
    }

    // `buffa::Enumeration` requires `Debug`, so the module does not compile
    // without this impl.
    impl fmt::Debug for Level {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(buffa::Enumeration::proto_name(self))
        }
    }
}

/// `box_type` + a crate-local `CustomBox<T>` pointer for singular message
/// fields. `CustomBox<T>` is a thin `Box<T>`-backed `ProtoBox<T>` impl — the
/// point is to exercise the generic codegen path (`MessageField<T,
/// CustomBox<T>>`, decode via `get_or_insert_default`, view→owned via `some`),
/// independent of any external smallbox crate. A real consumer would back this
/// with e.g. `smallbox::SmallBox`.
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod box_type {
    /// A `Box`-backed pointer implementing `buffa::ProtoBox<T>`. No `Send`/`Sync`
    /// or `Default` bound is needed (`ProtoBox` requires neither).
    #[derive(Clone, PartialEq, Debug)]
    pub struct CustomBox<T>(pub ::buffa::alloc::boxed::Box<T>);

    impl<T> ::core::ops::Deref for CustomBox<T> {
        type Target = T;
        fn deref(&self) -> &T {
            &self.0
        }
    }

    impl<T> ::core::ops::DerefMut for CustomBox<T> {
        fn deref_mut(&mut self) -> &mut T {
            &mut self.0
        }
    }

    impl<T> ::buffa::ProtoBox<T> for CustomBox<T> {
        fn new(value: T) -> Self {
            CustomBox(::buffa::alloc::boxed::Box::new(value))
        }
        fn into_inner(self) -> T {
            *self.0
        }
    }

    buffa::include_proto!("box_type");
}

/// `PointerRepr::Inline` default: the built-in inline pointer
/// (`::buffa::Inline<T>`) for every non-recursive singular message field. The
/// `self_ref` field is recursive and stays on `Box`.
///
/// Also the `#![forbid(unsafe_code)]` canary: generated views assert
/// `ViewLifetimeParametric` through `buffa::unsafe_impl_view_lifetime_parametric!`,
/// whose expansion contains an `unsafe impl`. Consumers routinely `include!`
/// generated code into crates that forbid unsafe code, and the macro form is
/// accepted there only because the `unsafe` token originates in buffa and
/// rustc does not report `unsafe_code` inside an external macro's expansion.
/// If a future rustc starts reporting it, or codegen emits a literal
/// `unsafe impl`, this module stops compiling.
#[forbid(unsafe_code)]
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod inline_field {
    buffa::include_proto!("inline_field");
}

/// `string_type` + vtable reflection with a crate-local newtype string used as
/// a `repeated` element. Because the type is local, codegen may emit the
/// `ReflectElement` and `ProtoElemJson` impls for it — the orphan rule forbids
/// those for a foreign type used in a repeated field.
#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types
)]
pub mod vtable_string_repr {
    /// `String`-backed newtype whose `buffa::ProtoString` impl and conversions
    /// come from the remote derive. The `serde` key supplies `Serialize` /
    /// `Deserialize`, because the `repeated`, `optional` and oneof JSON fields
    /// call the string type's own serde impls (a singular field uses the
    /// `proto_string` with-module instead, which needs only `AsRef`/`From`).
    #[derive(Clone, PartialEq, Eq, Default, Debug, ::buffa_remote_derive::ProtoString)]
    #[buffa(remote = ::buffa::alloc::string::String, serde)]
    pub struct LocalStr(pub ::buffa::alloc::string::String);

    buffa::include_proto!("vtable_string_repr");
}

/// `bytes_type` + vtable reflection with a crate-local newtype used as a
/// `repeated` element. Mirrors `vtable_string_repr` for the bytes side: the
/// codegen-emitted `ReflectElement` and `ProtoElemJson` (base64) impls for
/// `LocalBytes` compile only because the type is local to this crate.
#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types
)]
pub mod vtable_bytes_repr {
    /// `Vec<u8>`-backed newtype satisfying `buffa::ProtoBytes` (`Deref<[u8]>` +
    /// `AsRef<[u8]>` + `From<Vec<u8>>`). It needs no `serde` impl: singular bytes
    /// use the `bytes` JSON with-module and repeated bytes use the emitted
    /// `ProtoElemJson` base64 impl.
    #[derive(Clone, PartialEq, Eq, Default, Debug)]
    pub struct LocalBytes(pub ::buffa::alloc::vec::Vec<u8>);

    impl ::core::ops::Deref for LocalBytes {
        type Target = [u8];
        fn deref(&self) -> &[u8] {
            &self.0
        }
    }
    impl ::core::convert::AsRef<[u8]> for LocalBytes {
        fn as_ref(&self) -> &[u8] {
            &self.0
        }
    }
    impl ::core::convert::From<::buffa::alloc::vec::Vec<u8>> for LocalBytes {
        fn from(v: ::buffa::alloc::vec::Vec<u8>) -> Self {
            LocalBytes(v)
        }
    }
    impl ::buffa::ProtoBytes for LocalBytes {
        fn from_wire(
            payload: ::buffa::WirePayload<'_>,
        ) -> ::core::result::Result<Self, ::buffa::DecodeError> {
            ::core::result::Result::Ok(LocalBytes(payload.as_slice().to_vec()))
        }
    }

    buffa::include_proto!("vtable_bytes_repr");
}

/// `repeated_type` + a crate-local `CustomList<T>` collection used for every
/// `repeated` field. `CustomList<T>` is a thin `Vec<T>`-backed `ProtoList<T>`
/// impl — the point is to exercise the generic codegen path (merge via
/// `ProtoList::push`/`reserve`, encode via the `Deref` slice, clear via
/// `ProtoList::clear`, view→owned via `FromIterator`), independent of any
/// external collection crate. A real consumer would back this with e.g.
/// `smallvec::SmallVec`.
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod repeated_type {
    /// A `Vec`-backed collection implementing `buffa::ProtoList<T>`. `Default`
    /// is hand-written (not derived) so it does not require `T: Default`, which
    /// the supertrait bound would otherwise force on every element type.
    /// `Arbitrary` is derived for the fields whose element type has its own
    /// impl; `labels` and `blobs` are built through `From<Vec<T>>` instead.
    #[derive(Clone, PartialEq, Debug)]
    #[cfg_attr(feature = "arbitrary", derive(::arbitrary::Arbitrary))]
    pub struct CustomList<T>(pub ::buffa::alloc::vec::Vec<T>);

    impl<T> ::core::default::Default for CustomList<T> {
        fn default() -> Self {
            CustomList(::buffa::alloc::vec::Vec::new())
        }
    }

    impl<T> ::core::ops::Deref for CustomList<T> {
        type Target = [T];
        fn deref(&self) -> &[T] {
            &self.0
        }
    }

    impl<T> ::core::iter::FromIterator<T> for CustomList<T> {
        fn from_iter<I: ::core::iter::IntoIterator<Item = T>>(iter: I) -> Self {
            CustomList(::buffa::alloc::vec::Vec::from_iter(iter))
        }
    }

    impl<T> ::core::convert::From<::buffa::alloc::vec::Vec<T>> for CustomList<T> {
        fn from(v: ::buffa::alloc::vec::Vec<T>) -> Self {
            CustomList(v)
        }
    }

    impl<T> ::buffa::ProtoList<T> for CustomList<T>
    where
        T: ::core::clone::Clone
            + ::core::cmp::PartialEq
            + ::core::fmt::Debug
            + ::core::marker::Send
            + ::core::marker::Sync,
    {
        fn push(&mut self, value: T) {
            self.0.push(value);
        }
        fn clear(&mut self) {
            self.0.clear();
        }
        // Left as the advisory no-op (the default would do): exercises the
        // decode path tolerating a collection that ignores the capacity hint,
        // which is the recommended form for a bounded/inline collection.
        fn reserve(&mut self, _additional: usize) {}
    }

    buffa::include_proto!("repeated_type");
}

/// `repeated_enum_json` fixture: repeated open and closed enum fields stored
/// in [`repeated_type::CustomList`], with JSON on.
#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod repeated_enum_json {
    buffa::include_proto!("repeated_enum_json");
}

/// Crate-local `ProtoString` newtypes wrapping foreign small-string types, used
/// by the `string_types` fixture. They mirror `buffa_smolstr::SmolStr`: a thin
/// newtype with an inline, allocation-free `from_wire`. Direct use of the
/// foreign types is no longer possible (the blanket impl is gone), so a
/// downstream crate wraps them like this. None of them needs a native
/// `Arbitrary` impl — codegen's generic `arbitrary_proto_*` builder handles it.
pub mod reprs {
    /// Newtype over `ecow::EcoString`. `ecow` ships no native `Arbitrary`, so
    /// this fixture also exercises the generic arbitrary builder path.
    #[derive(Clone, PartialEq, Eq, Default, Debug)]
    pub struct EcoStr(pub ::ecow::EcoString);

    impl EcoStr {
        pub fn as_str(&self) -> &str {
            self.0.as_str()
        }
    }

    impl ::core::ops::Deref for EcoStr {
        type Target = str;
        fn deref(&self) -> &str {
            &self.0
        }
    }
    impl ::core::convert::AsRef<str> for EcoStr {
        fn as_ref(&self) -> &str {
            &self.0
        }
    }
    impl ::core::convert::From<::buffa::alloc::string::String> for EcoStr {
        fn from(s: ::buffa::alloc::string::String) -> Self {
            EcoStr(::ecow::EcoString::from(s))
        }
    }
    impl ::core::convert::From<&str> for EcoStr {
        fn from(s: &str) -> Self {
            EcoStr(::ecow::EcoString::from(s))
        }
    }
    impl ::buffa::ProtoString for EcoStr {
        fn copy_from_str(value: &str) -> Self {
            Self::from(value)
        }

        fn from_wire(
            payload: ::buffa::WirePayload<'_>,
        ) -> ::core::result::Result<Self, ::buffa::DecodeError> {
            ::core::str::from_utf8(payload.as_slice())
                .map(|s| EcoStr(::ecow::EcoString::from(s)))
                .map_err(|_| ::buffa::DecodeError::InvalidUtf8)
        }
    }

    /// Newtype over `compact_str::CompactString`.
    #[derive(Clone, PartialEq, Eq, Default, Debug)]
    pub struct CompactStr(pub ::compact_str::CompactString);

    impl CompactStr {
        pub fn as_str(&self) -> &str {
            self.0.as_str()
        }
    }

    impl ::core::ops::Deref for CompactStr {
        type Target = str;
        fn deref(&self) -> &str {
            &self.0
        }
    }
    impl ::core::convert::AsRef<str> for CompactStr {
        fn as_ref(&self) -> &str {
            &self.0
        }
    }
    impl ::core::convert::From<::buffa::alloc::string::String> for CompactStr {
        fn from(s: ::buffa::alloc::string::String) -> Self {
            CompactStr(::compact_str::CompactString::from(s))
        }
    }
    impl ::core::convert::From<&str> for CompactStr {
        fn from(s: &str) -> Self {
            CompactStr(::compact_str::CompactString::from(s))
        }
    }
    impl ::buffa::ProtoString for CompactStr {
        fn copy_from_str(value: &str) -> Self {
            Self::from(value)
        }

        fn from_wire(
            payload: ::buffa::WirePayload<'_>,
        ) -> ::core::result::Result<Self, ::buffa::DecodeError> {
            ::core::str::from_utf8(payload.as_slice())
                .map(|s| CompactStr(::compact_str::CompactString::from(s)))
                .map_err(|_| ::buffa::DecodeError::InvalidUtf8)
        }
    }
}

/// `generate_views(false)` + vtable reflection — owned-only vtable, no views.
#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types
)]
pub mod vtable_no_views {
    buffa::include_proto!("vtable_no_views");
}

#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types
)]
pub mod vtable_unvalidated_string {
    buffa::include_proto!("vtable_unvalidated_string");
}

#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types
)]
pub mod proto3sem {
    buffa::include_proto!("test.proto3sem");
}

/// `map_type` fixture: every `map` field uses the buffa-provided `BTreeMap<K, V>`
/// (selected with `.map_type(MapRepr::BTreeMap)`) instead of `HashMap`. No
/// consumer code is needed — `BTreeMap` already satisfies `MapStorage`,
/// `ReflectMap`, serde, and the derive bounds — so this module is just the
/// generated code, exercised by `tests/map_type.rs`.
pub mod map_type {
    buffa::include_proto!("map_type");
}

#[allow(clippy::derivable_impls)]
pub mod map_omit_defaults {
    buffa::include_proto!("map_omit_defaults");
}

#[allow(clippy::derivable_impls)]
pub mod map_omit_defaults_proto2 {
    buffa::include_proto!("map_omit_defaults_proto2");
}

/// `string_map` fixture: a crate-local `MapStr` newtype (a `ProtoString` impl,
/// selected with `.string_type_custom(...)`) is used for every `string` map key
/// and value. `MapStr` is `Hash + Eq + Ord + serde`, so it satisfies the
/// `HashMap` key bound and every JSON dispatch path. The type is crate-local
/// because vtable reflection emits `impl ReflectMapKey` / `impl ReflectElement`
/// for it (a foreign type would be an orphan-rule error — exactly as for a
/// custom `repeated` element). The fields cover every custom-string-key/value
/// JSON dispatch path and every generated `Arbitrary` map builder that converts
/// a string slot; exercised by `tests/string_map.rs` and
/// `src/tests/string_map.rs`.
#[allow(clippy::derivable_impls, non_camel_case_types)]
pub mod string_map {
    /// `String`-backed newtype with the `Hash + Eq + Ord` a map key needs. The
    /// remote derive supplies its `buffa::ProtoString` impl and conversions,
    /// and the `serde` key the `Serialize`/`Deserialize` the JSON paths need.
    ///
    /// It has no `Arbitrary` impl. The fixture is compiled with
    /// `generate_arbitrary`, so under the `arbitrary` feature the crate builds
    /// only if every map field with a `MapStr` slot got a builder that makes
    /// the `MapStr` from a `String`.
    #[derive(
        Clone,
        PartialEq,
        Eq,
        PartialOrd,
        Ord,
        Hash,
        Default,
        Debug,
        ::buffa_remote_derive::ProtoString,
    )]
    #[buffa(remote = ::buffa::alloc::string::String, serde)]
    pub struct MapStr(pub ::buffa::alloc::string::String);

    buffa::include_proto!("string_map");
}

/// `map_type_custom` fixture: a crate-local `CustomMap<K, V>` newtype used for
/// every `map` field (via `.map_type_custom(...)`). `CustomMap` is a thin
/// `BTreeMap`-backed `MapStorage` impl — the point is to exercise the
/// `MapRepr::Custom` codegen path and the consumer-provided trait surface
/// (`MapStorage`, a `ReflectMap` impl delegating to the inner map, and
/// `FromIterator` for the view→owned `.collect()`), independent of buffa's
/// built-in container impls. A real consumer would back this with a foreign map
/// such as `indexmap::IndexMap`; `BTreeMap` is used here so the derives
/// (`Clone` / `PartialEq` / `Debug`) need no extra key bounds.
#[allow(clippy::derivable_impls)]
pub mod map_type_custom {
    use ::buffa::alloc::collections::BTreeMap;
    use ::buffa_descriptor::reflect::{
        MapKey, MapKeyRef, ReflectElement, ReflectMap, ReflectMapKey, ValueRef,
    };

    /// A `BTreeMap`-backed map implementing `buffa::MapStorage`. `Default`
    /// is hand-written (not derived) so it does not require `K: Default` /
    /// `V: Default`.
    #[derive(Clone, PartialEq, Debug)]
    pub struct CustomMap<K, V>(pub BTreeMap<K, V>);

    impl<K, V> ::core::default::Default for CustomMap<K, V> {
        fn default() -> Self {
            CustomMap(BTreeMap::new())
        }
    }

    impl<K: ::core::cmp::Ord, V> ::core::iter::FromIterator<(K, V)> for CustomMap<K, V> {
        fn from_iter<I: ::core::iter::IntoIterator<Item = (K, V)>>(iter: I) -> Self {
            CustomMap(BTreeMap::from_iter(iter))
        }
    }

    impl<K: ::core::cmp::Ord, V> ::buffa::MapStorage for CustomMap<K, V> {
        type Key = K;
        type Value = V;
        fn storage_len(&self) -> usize {
            self.0.len()
        }
        fn storage_insert(&mut self, key: K, value: V) {
            self.0.insert(key, value);
        }
        fn storage_clear(&mut self) {
            self.0.clear();
        }
        fn storage_iter<'a>(&'a self) -> impl ::core::iter::Iterator<Item = (&'a K, &'a V)>
        where
            K: 'a,
            V: 'a,
        {
            self.0.iter()
        }
    }

    // The vtable reflect path needs `ReflectMap`; delegate every method to the
    // inner `BTreeMap`'s impl (the "Vec/BTreeMap/HashMap-backed newtype can
    // delegate" claim in the `MapStorage` docs, verified by compilation).
    impl<K: ReflectMapKey, V: ReflectElement> ReflectMap for CustomMap<K, V> {
        fn len(&self) -> usize {
            ReflectMap::len(&self.0)
        }
        fn get(&self, key: &MapKey) -> ::core::option::Option<ValueRef<'_>> {
            ReflectMap::get(&self.0, key)
        }
        fn get_str(&self, key: &str) -> ::core::option::Option<ValueRef<'_>> {
            ReflectMap::get_str(&self.0, key)
        }
        fn for_each(&self, f: &mut dyn FnMut(MapKeyRef<'_>, ValueRef<'_>)) {
            ReflectMap::for_each(&self.0, f)
        }
    }

    buffa::include_proto!("map_type_custom");
}

/// `remote_derive_reflect` fixture: list and map newtypes that take their
/// `ReflectList` / `ReflectMap` impls from the remote derive's `reflect` key.
/// The crate compiling shows that the impls satisfy generated vtable code;
/// `src/tests/remote_derive_reflect.rs` reads through them.
#[allow(clippy::derivable_impls)]
pub mod remote_derive_reflect {
    use ::buffa::alloc::{collections::BTreeMap, vec::Vec};

    #[derive(Clone, PartialEq, Debug, ::buffa_remote_derive::ProtoList)]
    #[buffa(remote = Vec<T>, reflect)]
    pub struct List<T>(pub Vec<T>);

    impl<T> ::core::default::Default for List<T> {
        fn default() -> Self {
            List(Vec::new())
        }
    }

    #[derive(Clone, PartialEq, Debug, ::buffa_remote_derive::MapStorage)]
    #[buffa(remote = BTreeMap<K, V>, reflect)]
    pub struct Map<K: ::core::cmp::Ord, V>(pub BTreeMap<K, V>);

    impl<K: ::core::cmp::Ord, V> ::core::default::Default for Map<K, V> {
        fn default() -> Self {
            Map(BTreeMap::new())
        }
    }

    impl<K: ::core::cmp::Ord, V> ::core::iter::FromIterator<(K, V)> for Map<K, V> {
        fn from_iter<I: ::core::iter::IntoIterator<Item = (K, V)>>(iter: I) -> Self {
            Map(BTreeMap::from_iter(iter))
        }
    }

    buffa::include_proto!("remote_derive_reflect");
}

#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod keywords {
    buffa::include_proto!("test.keywords");
}

#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod keyword_collisions {
    buffa::include_proto!("test.keyword_collisions");
}

#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod nested {
    buffa::include_proto!("test.nested");
}

#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod wkt {
    buffa::include_proto!("test.wkt");
}

/// googleapis WKTs (#382): Api/Type/Enum/SourceContext auto-mapped to
/// buffa-types. Compiling this module is the assertion.
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod wkt_api {
    buffa::include_proto!("test.wktapi");
}

/// `lazy_views(true)` — the additive `FooLazyView` decode-on-access family.
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod lazyviews {
    buffa::include_proto!("test.lazyviews");
}

/// `lazy_views(true)` + `preserve_unknown_fields(false)` — the lazy decode
/// loop without unknown-field capture, and an all-scalar lazy struct whose
/// lifetime is anchored by `PhantomData`.
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod lazyviewslean {
    buffa::include_proto!("test.lazyviewslean");
}

/// `preserve_unknown_fields(false)` + `preserve_unknown_fields_in(&[".test.scopedunknown.Keep"])`
/// with views, lazy views, JSON, text and vtable reflection all on: a mixed
/// build where `Keep` preserves unknown fields and `Drop` does not.
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod scopedunknown {
    buffa::include_proto!("test.scopedunknown");
}

// unbox_oneof: `Envelope.body.small` is stored inline (opted out of Box),
// `large` stays boxed. Compiling this module exercises every boxing site for
// both shapes; runtime round-trips live in `tests/unbox_oneof.rs`.
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod unbox_oneof {
    buffa::include_proto!("unboxoneof");
}

#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod cross {
    buffa::include_proto!("test.cross");
}

#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod cross_syntax {
    buffa::include_proto!("test.cross_syntax");
}

#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod cross_pertype {
    buffa::include_proto!("test.cross_pertype");
}

#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod collisions {
    buffa::include_proto!("test.collisions");
}

pub mod reflectcollide {
    buffa::include_proto!("reflectcollide");
}

#[allow(clippy::derivable_impls, clippy::match_single_binding, dead_code)]
pub mod prelude_shadow {
    buffa::include_proto!("test.prelude_shadow");
}

#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    dead_code,
    non_camel_case_types
)]
pub mod type_name_escapes {
    buffa::include_proto!("test.type_name_escapes");
}

#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    dead_code,
    non_camel_case_types
)]
pub mod nested_module_names {
    buffa::include_proto!("test.nested_module_names");
}

#[allow(clippy::derivable_impls, clippy::match_single_binding, dead_code)]
pub mod float_default_shadow {
    buffa::include_proto!("f32");
}

// Nested-package pair, wrapped exactly the way `buffa-build`'s
// `_include.rs` would. The chain of `use super::*;` glob imports makes the
// outer package's `__buffa` reachable from `inner`'s scope, which is the
// only consumer layout where a bare `pub use __buffa::…;` import path is
// E0659-ambiguous against the locally-`include!`d `__buffa`. The natural
// re-exports must use `self::__buffa::…` / `super::__buffa::…` to compile
// here — see gh#80. Compilation is the assertion (`tests/nestpkg.rs` adds a
// type-resolution sanity check).
#[allow(clippy::derivable_impls, clippy::match_single_binding, dead_code)]
pub mod nestpkg {
    #[allow(unused_imports)]
    use super::*;
    buffa::include_proto!("test.nestpkg");
    pub mod inner {
        #[allow(unused_imports)]
        use super::*;
        buffa::include_proto!("test.nestpkg.inner");
    }
}

// Issue #135: message-nesting module vs sub-package module collision. The
// sub-package `modcollide.oof` is nested under `modcollide` as `pub mod oof`;
// `message Oof`'s nested-types module is deconflicted to `oof_`, so the two no
// longer redefine `mod oof`. Compiling this module is the regression guard.
#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod modcollide {
    buffa::include_proto!("modcollide");
    pub mod oof {
        buffa::include_proto!("modcollide.oof");
    }
}

// Issue #135, multi-message race: `Oof`/`Oof_` nested modules deconflict to
// `oof__`/`oof___` while sub-packages `oof`/`oof_` keep their names. Compiling
// this nested layout proves the four modules coexist.
#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod modrace {
    buffa::include_proto!("modrace");
    pub mod oof {
        buffa::include_proto!("modrace.oof");
    }
    pub mod oof_ {
        buffa::include_proto!("modrace.oof_");
    }
}

#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types
)]
pub mod proto2 {
    buffa::include_proto!("test.proto2");
}

/// `open_enums_in` fixture: selected proto2 closed enum fields use
/// `EnumValue<E>` while the control field keeps closed-enum semantics.
#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types
)]
pub mod open_enums {
    buffa::include_proto!("test.openenums");
}

/// `open_enums_in` fixture using an enum-*type* rule: the enum's descriptor
/// itself carries `features.enum_type = OPEN`, so the embedded reflection
/// pool agrees with the generated open representation.
#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types
)]
pub mod open_enums_enum_rule {
    buffa::include_proto!("test.openenums_enumrule");
}

/// `open_enums_in` fixture with unknown-field preservation disabled.
#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types
)]
pub mod open_enums_no_unknowns {
    buffa::include_proto!("test.openenums_nounknowns");
}

/// `buffa.ext` options fixture: every option set once. See
/// tests/ext_options.rs.
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod ext_options {
    buffa::include_proto!("test.extoptions");
}

// Mixed-mode reflection fixtures: bridge-mode dependency, vtable-mode parent
// referencing it via extern_path. See tests/reflect_mixed_mode.rs.
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod mixed_reflect_dep {
    buffa::include_proto!("mixedref.dep");
}
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod mixed_reflect_parent {
    buffa::include_proto!("mixedref.parent");
}

// Shared descriptor pool (`shared_descriptor_pool(true)`, `$OUT_DIR` mode):
// the include file hosts the one `__buffa_fds` root at this module's top
// level, with both packages (`sharedpool::a`, `sharedpool::b`) delegating to
// it. See `src/tests/shared_pool.rs`.
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod shared_pool {
    include!(concat!(env!("OUT_DIR"), "/sharedpool_include.rs"));
}

#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod json_types {
    buffa::include_proto!("test.json");
}

#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod view_json {
    buffa::include_proto!("test.viewjson");
}

// Verbatim camelCase names with idiomatic_field_names OFF: generated code
// keeps the non-snake idents under detection-scoped
// #[allow(non_snake_case)] attrs. NOTE: deliberately no `non_snake_case`
// (and no `non_camel_case_types`) in this module's allow list — compiling
// warning-free IS the test.
#[allow(clippy::derivable_impls, clippy::match_single_binding, dead_code)]
pub mod verbatim_camel {
    buffa::include_proto!("test.verbatimcamel");
}

// Idiomatic field names (#256): camelCase proto names → snake_case Rust
// identifiers. Compilation proves every emission surface (owned struct,
// codecs, views, JSON impls) agrees on the renamed idents; the runtime
// checks live in `tests/idiomatic_fields.rs`.
#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod idiomatic_fields {
    buffa::include_proto!("test.idiofields");
}

#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod view_json_p2 {
    buffa::include_proto!("test.viewjson.p2");
}

#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod null_json {
    buffa::include_proto!("test.nulljson");
}

#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod null_json_ed {
    buffa::include_proto!("test.nulljson.ed");
}

#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod null_json_p2 {
    buffa::include_proto!("test.nulljson.p2");
}

#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types
)]
pub mod p2json {
    buffa::include_proto!("test.p2json");
}

#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types
)]
pub mod utf8test {
    buffa::include_proto!("utf8test");
}

#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    clippy::wildcard_in_or_patterns,
    non_camel_case_types,
    dead_code
)]
pub mod edenumjson {
    buffa::include_proto!("test.edenumjson");
}

#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod edge {
    buffa::include_proto!("test.edge");
}

#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod custopts {
    buffa::include_proto!("buffa.test.options");
}

/// Strict JSON unknown-field rejection — `deny_unknown_json_fields_in` over
/// the derive path, the hand-written-visitor path and the extension path, with
/// lenient siblings in the same module as the control.
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod strictjson {
    buffa::include_proto!("buffa.test.strictjson");
}

/// Strict JSON unknown-field rejection, proto3 field shapes — the mixed-shape
/// message that checks nothing drops out of the accepted-key list.
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod strictjson3 {
    buffa::include_proto!("buffa.test.strictjson3");
}

#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod extjson {
    buffa::include_proto!("buffa.test.extjson");
}

/// Lists of messages with a oneof, for tests of the element-memory limit.
#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod stored_bytes {
    buffa::include_proto!("test.storedbytes");
}

#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod groupext {
    buffa::include_proto!("buffa.test.groupext");
}

#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod grouplike {
    buffa::include_proto!("buffa.test.grouplike");
}

// The same package compiled with `text_accept_delimited_type_names(true)`.
#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod grouplike_type_names {
    include!(concat!(
        env!("OUT_DIR"),
        "/text_type_names_variant/buffa.test.grouplike.mod.rs"
    ));
}

#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod msgset {
    buffa::include_proto!("buffa.test.messageset");
}

#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types
)]
pub mod with_setters {
    buffa::include_proto!("test.setters");
}

#[cfg(has_edition_2024)]
#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod ed2024 {
    buffa::include_proto!("test.ed2024");
}

// Idiomatic imports (file_per_package): package-root references emitted as
// `use`-backed short names. Compiling this module IS the primary test — the
// `use` directives must resolve, every import must be referenced, and no
// short name may shadow what sibling emissions reference bare. The index
// file reproduces the test::idiomatic / test::idiomatic_other sibling
// nesting the generated `super::` chains assume.
#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod idiomatic {
    include!(concat!(env!("OUT_DIR"), "/idiomatic_variant/_include.rs"));
}

// Regression: use_bytes_type() previously produced uncompilable decode code.
// Compiling this module IS the test — if merge_bytes/decode_bytes mismatch
// the bytes::Bytes field type, the build fails.
#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod basic_bytes {
    include!(concat!(env!("OUT_DIR"), "/bytes_variant/basic.mod.rs"));
}

// type_name_prefix (#46): basic.proto compiled with `.type_name_prefix("Rpc")`
// — every generated type is `Rpc*` (RpcPerson, RpcStatus, RpcPersonView, ...)
// while module names and the wire format stay unchanged. Compilation plus the
// runtime checks in `tests/type_prefix.rs` are the assertion.
// `clippy::manual_map`: the lazy-view oneof `to_owned` conversion always
// emits the match form (unlike the eager view, which uses `.map()` for
// scalar-only groups); basic.proto's bytes/string `choice` oneof is the
// first lazy-compiled proto to hit it. Generator follow-up tracked
// separately.
#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    clippy::manual_map,
    dead_code
)]
pub mod basic_prefixed {
    include!(concat!(env!("OUT_DIR"), "/prefix_variant/basic.mod.rs"));
}

// type_name_prefix + nested messages: nested_deep.proto compiled with
// `.type_name_prefix("Rpc")` and lazy views — the nested view / owned-view /
// lazy-view re-exports must reference the prefixed type names. Compile-only;
// no runtime tests.
#[allow(clippy::derivable_impls, clippy::match_single_binding, dead_code)]
pub mod nested_prefixed {
    include!(concat!(
        env!("OUT_DIR"),
        "/prefix_nested_variant/test.nested.mod.rs"
    ));
}

// Carve-out (#76): utf8_validation.proto with a NONE-keyed `map<string, bytes>`,
// compiled with strict_utf8_mapping() + use_bytes_type(). The effective
// `map<bytes, bytes>` keeps `Vec<u8>` values; runtime checks live in
// `tests/bytes_type.rs`.
#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod utf8_bytes {
    include!(concat!(
        env!("OUT_DIR"),
        "/utf8_bytes_variant/utf8test.mod.rs"
    ));
}

// Regression #88: bytes_fields + generate_arbitrary(true). Compilation is the
// primary assertion — all four bytes field shapes (singular, optional,
// repeated, oneof variant) must compile with the arbitrary shims in place.
#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod basic_arbitrary_bytes {
    include!(concat!(env!("OUT_DIR"), "/arbitrary_bytes/basic.mod.rs"));
}

// Configurable string_type: SmolStr default + CompactString/EcoString
// overrides, generate_json + arbitrary. Compiling this module exercises every
// string code path against the real crates; runtime checks live in
// `tests/string_type.rs`.
#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod string_types {
    include!(concat!(
        env!("OUT_DIR"),
        "/string_variant/stringtypes.mod.rs"
    ));
}

// proto2 `[default = "..."]` + string_type. Compiling this verifies the
// generated Default impl and clear() build the literal via the configured
// repr's From<String>.
#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod string_proto2 {
    include!(concat!(
        env!("OUT_DIR"),
        "/string_proto2_variant/stringproto2.mod.rs"
    ));
}

#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod bytes_proto2 {
    include!(concat!(
        env!("OUT_DIR"),
        "/bytes_proto2_variant/test.proto2.mod.rs"
    ));
}

#[allow(clippy::derivable_impls, clippy::match_single_binding)]
pub mod custom_bytes_proto2 {
    include!(concat!(
        env!("OUT_DIR"),
        "/custom_bytes_proto2_variant/test.proto2.mod.rs"
    ));
}

// Views + preserve_unknown_fields=false: covers the else-branches in view
// codegen that omit the unknown-fields view field. Also has
// reject_wire_type_mismatch, which tests/view.rs checks.
#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod basic_no_uf {
    include!(concat!(env!("OUT_DIR"), "/no_unknown_views/basic.mod.rs"));
}

// Self-recursive messages with preserve_unknown_fields=false: #449. The eager
// views need the generated lifetime anchor to compile at all, and the lazy ones
// must keep compiling without it, so both families are built here and compiling
// this module is the coverage for the generated code. Which structs carry the
// marker is asserted in both directions in
// `buffa-codegen/src/tests/lifetime_anchor.rs`.
#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod self_recursive_views {
    include!(concat!(
        env!("OUT_DIR"),
        "/self_recursive_views/test.selfrecursive.mod.rs"
    ));
}

#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types,
    dead_code
)]
pub mod self_recursive_lazy {
    include!(concat!(
        env!("OUT_DIR"),
        "/self_recursive_lazy/test.selfrecursive.mod.rs"
    ));
}

// These tests intentionally use the field-assignment style
// (`let mut m = T::default(); m.f = v;`) because it mirrors how protobuf
// messages are constructed in other languages and is what the docs show.
// `3.14` is a test value, not an attempt at PI.
#[allow(
    clippy::field_reassign_with_default,
    clippy::approx_constant,
    clippy::unnecessary_to_owned,
    clippy::assertions_on_constants
)]
#[cfg(test)]
mod tests;

pub mod string_copy;
pub mod string_copy_counted;

// The table codec is tested by compiling a schema twice under renamed packages
// and comparing the results (see `tests::table_codec`). `tcu`, `tc2u`, `tc3u`,
// `tc4u`, `tc5u`, `tc6u` and `wideu` use the default unrolled codec; `tct`,
// `tc2t`, `tc3t`, `tc4t`, `tc5t`, `tc6t` and `widet` are the same schemas with
// `codec_strategy = Table` (`tc5` and `tc6` are built with options, the same
// for both codecs), and
// `tcx` and `tc4x` are `tct` and `tc4t` again with options that change the
// names and fields a table refers to. They exist
// only on Rust 1.77 or later (see build.rs). The table modules forbid unsafe
// code, which checks that the `unsafe` a table needs stays inside `buffa`'s
// macros.
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod tcu {
    buffa::include_proto!("tcu");
}
#[forbid(unsafe_code)]
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod tct {
    buffa::include_proto!("tct");
}
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod tc2u {
    buffa::include_proto!("tc2u");
}
#[forbid(unsafe_code)]
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod tc2t {
    buffa::include_proto!("tc2t");
}
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod tc3u {
    buffa::include_proto!("tc3u");
}
#[forbid(unsafe_code)]
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod tc3t {
    buffa::include_proto!("tc3t");
}
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod tc4u {
    buffa::include_proto!("tc4u");
}
#[forbid(unsafe_code)]
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod tc4t {
    buffa::include_proto!("tc4t");
}
#[forbid(unsafe_code)]
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod tc4x {
    buffa::include_proto!("tc4x");
}
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod tc5u {
    buffa::include_proto!("tc5u");
}
#[forbid(unsafe_code)]
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod tc5t {
    buffa::include_proto!("tc5t");
}
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod tc6u {
    buffa::include_proto!("tc6u");
}
#[forbid(unsafe_code)]
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod tc6t {
    buffa::include_proto!("tc6t");
}
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod wideu {
    buffa::include_proto!("wideu");
}
#[forbid(unsafe_code)]
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod widet {
    buffa::include_proto!("widet");
}
#[forbid(unsafe_code)]
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod tcx {
    buffa::include_proto!("tcx");
}
// The proto2 schema with unknown fields dropped: `tclu`, `tclt`.
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod tclu {
    buffa::include_proto!("tclu");
}
#[forbid(unsafe_code)]
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod tclt {
    buffa::include_proto!("tclt");
}
// Maps; see protos/table_codec_maps.proto.
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod tcmu {
    buffa::include_proto!("tcmu");
}
#[forbid(unsafe_code)]
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod tcmt {
    buffa::include_proto!("tcmt");
}
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod tcbu {
    buffa::include_proto!("tcbu");
}
#[forbid(unsafe_code)]
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod tcbt {
    buffa::include_proto!("tcbt");
}
// Maps of two collection types, and of strings and bytes without UTF-8
// validation; see the two protos.
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod tcru {
    buffa::include_proto!("tcru");
}
#[forbid(unsafe_code)]
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod tcrt {
    buffa::include_proto!("tcrt");
}
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod tcu8u {
    buffa::include_proto!("tcu8u");
}
#[forbid(unsafe_code)]
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod tcu8t {
    buffa::include_proto!("tcu8t");
}

// `bru` is `table_bridge.proto` unrolled, and `brt` has the table codec except
// for `Hot`, so table and unrolled messages hold each other. `xe` is a package
// of table messages that `xfu` (unrolled) and `xft` (table) hold through an
// `extern_path`.
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod bru {
    buffa::include_proto!("bru");
}
#[forbid(unsafe_code)]
#[allow(clippy::derivable_impls, clippy::match_single_binding)]
#[cfg(has_table_codec)]
pub mod brt {
    buffa::include_proto!("brt");
}
#[forbid(unsafe_code)]
#[cfg(has_table_codec)]
pub mod xe {
    buffa::include_proto!("xe");
}
#[cfg(has_table_codec)]
pub mod xfu {
    buffa::include_proto!("xfu");
}
#[forbid(unsafe_code)]
#[cfg(has_table_codec)]
pub mod xft {
    buffa::include_proto!("xft");
}

// `tbz` has the table codec and `bytes` fields stored as `bytes::Bytes`. The
// messages that have or hold such a field stay unrolled.
#[cfg(has_table_codec)]
pub mod tbz {
    buffa::include_proto!("tbz");
}

// Two packages, the second holding messages of the first: `xau`/`xbu` unrolled,
// `xat`/`xbt` with the table codec, and `xti` with the table codec and
// `file_per_package` with `idiomatic_imports`, which holds `xati` and `xbti`.
// `xa*` holds an enum, whose generated `Default` impl clippy wants derived.
#[allow(clippy::derivable_impls)]
#[cfg(has_table_codec)]
pub mod xau {
    buffa::include_proto!("xau");
}
#[cfg(has_table_codec)]
pub mod xbu {
    buffa::include_proto!("xbu");
}
#[forbid(unsafe_code)]
#[allow(clippy::derivable_impls)]
#[cfg(has_table_codec)]
pub mod xat {
    buffa::include_proto!("xat");
}
#[forbid(unsafe_code)]
#[cfg(has_table_codec)]
pub mod xbt {
    buffa::include_proto!("xbt");
}
#[forbid(unsafe_code)]
#[allow(clippy::derivable_impls)]
#[cfg(has_table_codec)]
pub mod xti {
    include!(concat!(
        env!("OUT_DIR"),
        "/cross_package_idiomatic/_include.rs"
    ));
}
