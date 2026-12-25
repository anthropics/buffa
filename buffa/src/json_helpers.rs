//! Proto3 JSON encoding helpers for use with serde.
//!
//! The protobuf JSON mapping (proto3 JSON) has several types whose wire
//! representation differs from their JSON representation:
//!
//! | Proto type          | JSON representation                          |
//! |---------------------|----------------------------------------------|
//! | `int64` / `sint64`  | Decimal string (e.g. `"9007199254740993"`)   |
//! | `uint64` / `fixed64`| Decimal string (e.g. `"18446744073709551615"`)|
//! | `float`             | Number, or `"NaN"` / `"Infinity"` / `"-Infinity"` |
//! | `double`            | Number, or `"NaN"` / `"Infinity"` / `"-Infinity"` |
//! | `bytes`             | Base64-encoded string (RFC 4648 standard)    |
//!
//! Most submodules provide `serialize` / `deserialize` functions compatible
//! with serde's `#[serde(with = "...")]` attribute.
//!
//! A [`skip_if`] submodule provides `skip_serializing_if` predicates for
//! omitting default-valued fields from JSON output.
//!
//! The [`wkt`] submodule provides the shared formatting and parsing
//! primitives for the well-known types' JSON forms (`Timestamp` RFC 3339,
//! `Duration` decimal seconds, `FieldMask` camelCase). Both `buffa-types`'s
//! typed serde impls and `buffa-descriptor`'s reflective JSON codec call
//! into it, so the two paths can't drift on edge cases the conformance
//! suite exercises. It's `#[doc(hidden)]` because the supported entry
//! points are the typed serde impls and `DynamicMessage`'s JSON codec —
//! these helpers operate on raw scalars and have no semver contract.
//!
//! The [`buffered`] submodule deserializes a `serde_json::Value` with every
//! object key read as data. Use it wherever a `Deserialize` impl, hand-written
//! or derived, keeps untrusted JSON as a `serde_json::Value`. It provides
//! types, and functions for `#[serde(deserialize_with = "...")]`.

pub mod buffered;
#[doc(hidden)]
pub mod number;
#[doc(hidden)]
pub mod wkt;

use buffered::BufferedEnum;

// ── Lenient base64 engines ──────────────────────────────────────────────────
//
// The pre-built `general_purpose` engines reject non-zero trailing bits.
// The protobuf JSON spec requires accepting any valid standard or URL-safe
// base64, so we configure lenient engines that tolerate trailing bits and
// optional padding.

use base64::alphabet;
use base64::engine::{
    general_purpose::STANDARD, DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig,
};

const LENIENT_CFG: GeneralPurposeConfig = GeneralPurposeConfig::new()
    .with_decode_allow_trailing_bits(true)
    .with_decode_padding_mode(DecodePaddingMode::Indifferent);

const STANDARD_LENIENT: GeneralPurpose = GeneralPurpose::new(&alphabet::STANDARD, LENIENT_CFG);
const URL_SAFE_LENIENT: GeneralPurpose = GeneralPurpose::new(&alphabet::URL_SAFE, LENIENT_CFG);

/// Maximum elements to pre-allocate from a deserializer's `size_hint`.
///
/// `size_hint` comes from untrusted input in the general case (any
/// `Deserializer<'de>`, not just `serde_json`). A hostile implementation
/// could return `Some(usize::MAX)`, causing `Vec::with_capacity` to abort.
/// Capping the hint bounds worst-case preallocation while still avoiding
/// reallocs for small-to-medium collections.
const MAX_PREALLOC_HINT: usize = 4096;

/// Clamp a deserializer size hint to [`MAX_PREALLOC_HINT`] and to the active
/// JSON element-memory budget for elements of type `T`.
#[inline]
pub(crate) fn clamp_size_hint_for<T>(hint: Option<usize>, local_used: usize) -> usize {
    let capped = hint.unwrap_or(0).min(MAX_PREALLOC_HINT);
    let elem_size = core::mem::size_of::<T>();
    if elem_size == 0 {
        return capped;
    }
    let rem = crate::json::remaining_element_memory(local_used);
    if rem == usize::MAX {
        capped
    } else {
        capped.min(rem / elem_size)
    }
}

// ── ProtoElemJson: per-element proto3-JSON dispatch trait ───────────────────
//
// Proto3 JSON has per-type encoding rules (int64 → quoted string, float NaN
// → "NaN", bytes → base64). For singular/optional fields these are handled
// by the int64/float/bytes/etc. modules below. For CONTAINERS (repeated, map
// values) we need to apply the same per-element encoding, but serde's `with =`
// attribute doesn't compose. This trait provides the dispatch point.
//
// proto_seq, proto_map, proto_str_key_map and bytes_key_map are the container
// modules — they are generic over T: ProtoElemJson. Codegen emits ProtoElemJson
// impls for each generated message and enum type.
//
// Named `Json` (not `Serde`) because these are JSON-specific encoding rules.
// A future YAML encoder would have different per-element rules (YAML has native
// int64, no quoting needed) and would get its own trait.

/// Per-element proto3-JSON encoding.
///
/// Implemented in this crate for primitives (i64 → quoted, f64 → NaN/Inf
/// strings, `Vec<u8>` → base64, etc.). Codegen generates impls for message
/// and enum types. Used by [`proto_seq`] (repeated fields), [`proto_map`],
/// [`proto_str_key_map`] and [`bytes_key_map`] (map values) to apply proto-JSON
/// encoding to each element.
pub trait ProtoElemJson: Sized {
    /// Serialize this value with proto3 JSON semantics.
    fn serialize_proto_json<S: serde::Serializer>(v: &Self, s: S) -> Result<S::Ok, S::Error>;
    /// Deserialize a value with proto3 JSON semantics.
    fn deserialize_proto_json<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error>;
    /// Deserialize a JSON `null` when it is a valid representation of this
    /// protobuf type inside a container. Most protobuf element types reject
    /// `null`; `google.protobuf.Value` overrides this for its null variant.
    fn deserialize_proto_json_null<E: serde::de::Error>() -> Result<Self, E> {
        Err(E::custom(
            "null is not a valid repeated-field element or map value",
        ))
    }
}

/// Wraps `&T: ProtoElemJson` as `serde::Serialize`.
///
/// Generated code uses this (and the sibling `*Json` adapters below) where
/// a value needs proto3-JSON encoding inside a hand-rolled `Serialize` impl
/// — oneof variant entries, view map/sequence elements — instead of
/// emitting a local newtype + impl at every site.
///
/// The adapters are generated-code plumbing, not a stable consumer-facing
/// surface (the `#[serde(with = ...)]` modules in this file are the
/// supported API); they are hidden from rustdoc accordingly.
#[doc(hidden)]
pub struct ProtoJson<'a, T>(pub &'a T);
impl<T: ProtoElemJson> serde::Serialize for ProtoJson<'_, T> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        T::serialize_proto_json(self.0, s)
    }
}

/// Serialize a borrowed `bytes` payload as base64 (the proto3 JSON
/// encoding), for view types whose bytes fields are `&[u8]` (no
/// [`ProtoElemJson`] impl exists for the unsized slice).
#[doc(hidden)]
pub struct BytesJson<'a>(pub &'a [u8]);
impl serde::Serialize for BytesJson<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        bytes::serialize(self.0, s)
    }
}

/// Serialize a closed enum as its proto name string.
#[doc(hidden)]
pub struct ClosedEnumJson<'a, E>(pub &'a E);
impl<E: crate::Enumeration> serde::Serialize for ClosedEnumJson<'_, E> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        closed_enum::serialize(self.0, s)
    }
}

/// Serialize a proto map key by stringification (proto3 JSON maps always
/// use string keys), mirroring [`proto_map`]'s internal `DisplayKey`.
#[doc(hidden)]
pub struct MapKeyJson<'a, T: ?Sized>(pub &'a T);
impl<T: ?Sized + core::fmt::Display> serde::Serialize for MapKeyJson<'_, T> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self.0)
    }
}

/// Serialize a slice of proto-JSON-encoded elements (see [`proto_seq`]).
#[doc(hidden)]
pub struct RepeatedJson<'a, T>(pub &'a [T]);
impl<T: ProtoElemJson> serde::Serialize for RepeatedJson<'_, T> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        proto_seq::serialize(self.0, s)
    }
}

/// Serialize a slice of borrowed `bytes` payloads, each base64-encoded.
#[doc(hidden)]
pub struct BytesSeqJson<'a>(pub &'a [&'a [u8]]);
impl serde::Serialize for BytesSeqJson<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut seq = s.serialize_seq(Some(self.0.len()))?;
        for v in self.0 {
            seq.serialize_element(&BytesJson(v))?;
        }
        seq.end()
    }
}

/// Serialize a slice of open-enum values (see [`repeated_enum`]).
#[doc(hidden)]
pub struct EnumSeqJson<'a, E: crate::Enumeration>(pub &'a [crate::EnumValue<E>]);
impl<E: crate::Enumeration> serde::Serialize for EnumSeqJson<'_, E> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        repeated_enum::serialize(self.0, s)
    }
}

/// Serialize a slice of `google.protobuf.NullValue` values, each as `null`
/// (see [`repeated_null_value`]).
#[doc(hidden)]
pub struct NullValueSeqJson<'a, E: crate::Enumeration>(pub &'a [crate::EnumValue<E>]);
impl<E: crate::Enumeration> serde::Serialize for NullValueSeqJson<'_, E> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        repeated_null_value::serialize(self.0, s)
    }
}

/// Serialize a slice of closed-enum values as proto name strings.
#[doc(hidden)]
pub struct ClosedEnumSeqJson<'a, E>(pub &'a [E]);
impl<E: crate::Enumeration> serde::Serialize for ClosedEnumSeqJson<'_, E> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        repeated_closed_enum::serialize(self.0, s)
    }
}

/// Bridge seed: deserializes a single T via `ProtoElemJson::deserialize_proto_json`,
/// but routes `null` to [`ProtoElemJson::deserialize_proto_json_null`], which
/// REJECTS it by default. Per proto3 JSON spec, `null` as an element of a
/// repeated field or as a map value is invalid (only the container itself may be
/// `null`, meaning empty); `google.protobuf.Value` is the one type that
/// overrides the hook, because `null` is one of its variants. The singular
/// helper modules accept null → default, which is correct for singular fields
/// but wrong for container elements.
struct ProtoElemSeed<T>(core::marker::PhantomData<T>);
impl<'de, T: ProtoElemJson> serde::de::DeserializeSeed<'de> for ProtoElemSeed<T> {
    type Value = T;
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<T, D::Error> {
        // Peek-via-Option: serde_json calls visit_none for null. If the element
        // is null, that's an error; otherwise deserialize normally.
        struct NoNull<T>(core::marker::PhantomData<T>);
        impl<'de, T: ProtoElemJson> serde::de::Visitor<'de> for NoNull<T> {
            type Value = T;
            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("a non-null value")
            }
            fn visit_none<E: serde::de::Error>(self) -> Result<T, E> {
                T::deserialize_proto_json_null()
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<T, E> {
                T::deserialize_proto_json_null()
            }
            fn visit_some<D2: serde::Deserializer<'de>>(self, d: D2) -> Result<T, D2::Error> {
                T::deserialize_proto_json(d)
            }
        }
        d.deserialize_option(NoNull::<T>(core::marker::PhantomData))
    }
}

// ── Primitive impls ──────────────────────────────────────────────────────────

/// Delegate-to-existing-module macro: for types where a singular `with`
/// module already exists (int64, float, bytes, etc.), the ProtoElemJson
/// impl just forwards to that module's serialize/deserialize.
macro_rules! proto_elem_json_delegate {
    ($ty:ty, $mod:ident) => {
        impl ProtoElemJson for $ty {
            fn serialize_proto_json<S: serde::Serializer>(
                v: &Self,
                s: S,
            ) -> Result<S::Ok, S::Error> {
                $mod::serialize(v, s)
            }
            fn deserialize_proto_json<'de, D: serde::Deserializer<'de>>(
                d: D,
            ) -> Result<Self, D::Error> {
                $mod::deserialize(d)
            }
        }
    };
}

// ── proto_seq: generic repeated-field module ─────────────────────────────────

/// Serde with-module for `repeated T` fields where `T: ProtoElemJson`.
///
/// Each element is serialized/deserialized via [`ProtoElemJson`], applying
/// proto3 JSON semantics (quoted int64, NaN/Inf strings, base64 bytes, etc.).
/// JSON `null` deserializes to an empty vec.
///
/// Use with `#[serde(with = "::buffa::json_helpers::proto_seq")]`.
pub mod proto_seq {
    use super::{ProtoElemJson, ProtoElemSeed, ProtoJson};
    use alloc::vec::Vec;
    use serde::{Deserializer, Serializer};

    pub fn serialize<T: ProtoElemJson, S: Serializer>(v: &[T], s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut seq = s.serialize_seq(Some(v.len()))?;
        for elem in v {
            seq.serialize_element(&ProtoJson(elem))?;
        }
        seq.end()
    }

    pub fn deserialize<'de, T, C, D>(d: D) -> Result<C, D::Error>
    where
        T: ProtoElemJson,
        C: From<Vec<T>>,
        D: Deserializer<'de>,
    {
        struct V<T>(core::marker::PhantomData<T>);
        impl<'de, T: ProtoElemJson> serde::de::Visitor<'de> for V<T> {
            type Value = Vec<T>;
            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("an array or null")
            }
            fn visit_unit<E>(self) -> Result<Vec<T>, E> {
                Ok(Vec::new())
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Vec<T>, A::Error> {
                let _depth = crate::json::enter_recursion()?;
                let mut local_used = 0usize;
                let elem_size = core::mem::size_of::<T>().max(1);
                let mut out =
                    Vec::with_capacity(super::clamp_size_hint_for::<T>(seq.size_hint(), 0));
                while let Some(elem) =
                    seq.next_element_seed(ProtoElemSeed::<T>(core::marker::PhantomData))?
                {
                    crate::json::charge_element_memory(&mut local_used, elem_size)?;
                    out.push(elem);
                }
                Ok(out)
            }
        }
        d.deserialize_any(V::<T>(core::marker::PhantomData))
            .map(C::from)
    }
}

// ── proto_map: generic map module ────────────────────────────────────────────

/// Serde with-module for `map<K, V>` fields where `V: ProtoElemJson`.
///
/// Keys are stringified (via `Display`) on serialize and parsed (via `FromStr`)
/// on deserialize — proto3 JSON uses string keys for all maps. Values use
/// [`ProtoElemJson`] for proto-JSON encoding. JSON `null` deserializes to
/// an empty map.
///
/// Use with `#[serde(with = "::buffa::json_helpers::proto_map")]`.
pub mod proto_map {
    use super::{ProtoElemJson, ProtoElemSeed, ProtoJson};
    use crate::map_codec::MapStorage;
    use alloc::string::String;
    use core::fmt::Display;
    use core::str::FromStr;
    use serde::{Deserializer, Serializer};

    /// Wraps a `Display`-able key as a serde string without allocating.
    ///
    /// `collect_str` lets serde_json write the Display output directly to
    /// its internal buffer. For `K = String`, this is still one copy (into
    /// serde_json's buffer) but avoids the intermediate `String` allocation
    /// that `.to_string()` would create.
    struct DisplayKey<'a, K: ?Sized>(&'a K);
    impl<K: Display + ?Sized> serde::Serialize for DisplayKey<'_, K> {
        #[inline]
        fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            s.collect_str(self.0)
        }
    }

    pub fn serialize<C, S>(m: &C, s: S) -> Result<S::Ok, S::Error>
    where
        C: MapStorage,
        C::Key: Display,
        C::Value: ProtoElemJson,
        S: Serializer,
    {
        use serde::ser::SerializeMap;
        let mut map = s.serialize_map(Some(m.storage_len()))?;
        for (k, v) in m.storage_iter() {
            map.serialize_entry(&DisplayKey(k), &ProtoJson(v))?;
        }
        map.end()
    }

    pub fn deserialize<'de, C, D>(d: D) -> Result<C, D::Error>
    where
        C: MapStorage + Default,
        C::Key: FromStr,
        <C::Key as FromStr>::Err: Display,
        C::Value: ProtoElemJson,
        D: Deserializer<'de>,
    {
        struct Vis<C>(core::marker::PhantomData<C>);
        impl<'de, C> serde::de::Visitor<'de> for Vis<C>
        where
            C: MapStorage + Default,
            C::Key: FromStr,
            <C::Key as FromStr>::Err: Display,
            C::Value: ProtoElemJson,
        {
            type Value = C;
            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("a JSON object with string keys, or null")
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(C::default())
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let _depth = crate::json::enter_recursion()?;
                let mut local_used = 0usize;
                let entry_size = core::mem::size_of::<(C::Key, C::Value)>().max(1);
                let mut out = C::default();
                while let Some(key) = map.next_key::<String>()? {
                    let k = <C::Key as FromStr>::from_str(&key).map_err(|e| {
                        serde::de::Error::custom(alloc::format!("invalid map key '{key}': {e}"))
                    })?;
                    let v =
                        map.next_value_seed(ProtoElemSeed::<C::Value>(core::marker::PhantomData))?;
                    crate::json::charge_element_memory(&mut local_used, entry_size)?;
                    out.storage_insert(k, v);
                }
                Ok(out)
            }
        }
        super::number::deserialize_any(d, Vis::<C>(core::marker::PhantomData))
    }
}

/// Serde with-module for `map<string, V>` fields whose **value** needs
/// proto3-JSON encoding ([`ProtoElemJson`]: int64→quoted, float→NaN token,
/// bytes→base64) and whose **key** is a custom
/// [`ProtoString`](crate::types::ProtoString) type.
///
/// This is the string-key twin of [`proto_map`]. [`proto_map`] stringifies its
/// key via `Display` / `FromStr`, which a `ProtoString` newtype need not
/// implement; here the key is already a JSON string, so it is serialized and
/// deserialized through its own `serde` impls (a custom string type used in a
/// map is required to derive `Serialize` / `Deserialize`). The value path is
/// identical to [`proto_map`], and JSON `null` likewise deserializes to an empty
/// map.
pub mod proto_str_key_map {
    use super::{ProtoElemJson, ProtoElemSeed, ProtoJson};
    use crate::map_codec::MapStorage;
    use serde::{Deserializer, Serializer};

    pub fn serialize<C, S>(m: &C, s: S) -> Result<S::Ok, S::Error>
    where
        C: MapStorage,
        C::Key: serde::Serialize,
        C::Value: ProtoElemJson,
        S: Serializer,
    {
        use serde::ser::SerializeMap;
        let mut map = s.serialize_map(Some(m.storage_len()))?;
        for (k, v) in m.storage_iter() {
            map.serialize_entry(k, &ProtoJson(v))?;
        }
        map.end()
    }

    pub fn deserialize<'de, C, D>(d: D) -> Result<C, D::Error>
    where
        C: MapStorage + Default,
        C::Key: serde::Deserialize<'de>,
        C::Value: ProtoElemJson,
        D: Deserializer<'de>,
    {
        struct Vis<C>(core::marker::PhantomData<C>);
        impl<'de, C> serde::de::Visitor<'de> for Vis<C>
        where
            C: MapStorage + Default,
            C::Key: serde::Deserialize<'de>,
            C::Value: ProtoElemJson,
        {
            type Value = C;
            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("a JSON object with string keys, or null")
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(C::default())
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let _depth = crate::json::enter_recursion()?;
                let mut local_used = 0usize;
                let entry_size = core::mem::size_of::<(C::Key, C::Value)>().max(1);
                let mut out = C::default();
                while let Some(k) = map.next_key::<C::Key>()? {
                    let v =
                        map.next_value_seed(ProtoElemSeed::<C::Value>(core::marker::PhantomData))?;
                    crate::json::charge_element_memory(&mut local_used, entry_size)?;
                    out.storage_insert(k, v);
                }
                Ok(out)
            }
        }
        super::number::deserialize_any(d, Vis::<C>(core::marker::PhantomData))
    }
}

// ── bool ─────────────────────────────────────────────────────────────────────

/// Serde with-module for `bool` fields that accepts JSON `null` as `false`.
///
/// Use with `#[serde(with = "::buffa::json_helpers::proto_bool")]`.
pub mod proto_bool {
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &bool, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bool(*value)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = bool;
            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("a boolean or null")
            }
            fn visit_unit<E>(self) -> Result<bool, E> {
                Ok(false)
            }
            fn visit_bool<E>(self, v: bool) -> Result<bool, E> {
                Ok(v)
            }
        }
        d.deserialize_any(V)
    }
}

// ── string ───────────────────────────────────────────────────────────────────

/// Serde with-module for `string` fields that accepts JSON `null` as `""`.
///
/// Use with `#[serde(with = "::buffa::json_helpers::proto_string")]`.
pub mod proto_string {
    use serde::{Deserializer, Serializer};

    /// Serialize a `string` field.
    ///
    /// Generic over `T: AsRef<str>` so configurable string types
    /// (`smol_str::SmolStr`, `ecow::EcoString`, ...) serialize without relying
    /// on `Deref<Target = str>` coercion at the `#[serde(with = ...)]` call
    /// site. `String` and `&str` both satisfy the bound.
    pub fn serialize<T: AsRef<str> + ?Sized, S: Serializer>(
        value: &T,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        s.serialize_str(value.as_ref())
    }

    /// Deserialize a `string` field (or JSON `null` → `""`).
    ///
    /// Generic over the return type so that codegen's `string_type` knob (which
    /// can map the field to `smol_str::SmolStr`, `ecow::EcoString`, etc.) works
    /// without a per-type shim. The visitor constructs the target type directly:
    /// `visit_str` goes through `ProtoString::copy_from_str`, which an SSO type
    /// can override to inline short strings without an intermediate `String`.
    /// `String` itself implements `ProtoString`, keeping the
    /// default path zero-extra-cost. Type inference picks `T` from the field
    /// type at the serde call site.
    pub fn deserialize<'de, T, D>(d: D) -> Result<T, D::Error>
    where
        T: crate::ProtoString,
        D: Deserializer<'de>,
    {
        struct V<T>(core::marker::PhantomData<T>);
        impl<'de, T> serde::de::Visitor<'de> for V<T>
        where
            T: crate::ProtoString,
        {
            type Value = T;
            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("a string or null")
            }
            fn visit_unit<E>(self) -> Result<T, E> {
                Ok(T::copy_from_str(""))
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<T, E> {
                Ok(T::copy_from_str(v))
            }
            fn visit_string<E>(self, v: alloc::string::String) -> Result<T, E> {
                Ok(T::from(v))
            }
        }
        d.deserialize_any(V::<T>(core::marker::PhantomData))
    }
}

// ── enum ─────────────────────────────────────────────────────────────────────

/// Serde with-module for `EnumValue<E>` fields that accepts JSON `null` as the default.
///
/// Use with `#[serde(with = "::buffa::json_helpers::proto_enum")]`.
pub mod proto_enum {
    use serde::{Deserializer, Serializer};

    pub fn serialize<E: crate::Enumeration, S: Serializer>(
        value: &crate::EnumValue<E>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        serde::Serialize::serialize(value, s)
    }

    pub fn deserialize<'de, E: crate::Enumeration, D: Deserializer<'de>>(
        d: D,
    ) -> Result<crate::EnumValue<E>, D::Error> {
        struct V<E>(core::marker::PhantomData<E>);
        impl<'de, E: crate::Enumeration> serde::de::Visitor<'de> for V<E> {
            type Value = crate::EnumValue<E>;
            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("a protobuf enum name string, integer value, or null")
            }
            fn visit_unit<Err>(self) -> Result<crate::EnumValue<E>, Err> {
                Ok(crate::EnumValue::from(0))
            }
            fn visit_i64<Err: serde::de::Error>(self, v: i64) -> Result<crate::EnumValue<E>, Err> {
                let i = i32::try_from(v).map_err(|_| {
                    serde::de::Error::invalid_value(
                        serde::de::Unexpected::Signed(v),
                        &"an integer in i32 range",
                    )
                })?;
                Ok(crate::EnumValue::from(i))
            }
            fn visit_u64<Err: serde::de::Error>(self, v: u64) -> Result<crate::EnumValue<E>, Err> {
                let i = i32::try_from(v).map_err(|_| {
                    serde::de::Error::invalid_value(
                        serde::de::Unexpected::Unsigned(v),
                        &"an integer in i32 range",
                    )
                })?;
                Ok(crate::EnumValue::from(i))
            }
            fn visit_str<Err: serde::de::Error>(self, v: &str) -> Result<crate::EnumValue<E>, Err> {
                match E::from_proto_name(v) {
                    Some(e) => Ok(crate::EnumValue::from(e)),
                    None => {
                        if crate::json::ignore_unknown_enum_values() {
                            return Ok(crate::EnumValue::from(0));
                        }
                        Err(serde::de::Error::invalid_value(
                            serde::de::Unexpected::Str(v),
                            &"a known enum variant name",
                        ))
                    }
                }
            }
        }
        super::number::deserialize_any(d, V(core::marker::PhantomData))
    }
}

// ── lenient enum deserialization helpers ──────────────────────────────────────

/// Try to decode a `serde_json::Value` as a closed enum via [`Enumeration`].
///
/// When `ignore_unknown_enum_values` is active, returns `Ok(None)` for a
/// [`ClosedEnumError::Unknown`] value, so the caller can drop the entry from
/// its container (or leave the optional unset). A
/// [`ClosedEnumError::Malformed`] value is an error in both modes. Strict
/// mode propagates every error. [`try_deserialize_enum`] filters unknown
/// names for open enums.
///
/// Why not [`try_deserialize_enum::<E>`]? It routes through
/// `serde_json::from_value::<E>()`, which requires `E: DeserializeOwned` —
/// i.e. the enum itself must `impl Deserialize`. That impl is only emitted
/// by codegen when `generate_json = true`, so closed-enum fields whose enum
/// type lives in an externally-generated crate built *without* json (e.g.
/// `google.protobuf.FieldDescriptorProto.Type` from `buffa-descriptor`)
/// would refuse to compile. Decoding directly via the [`Enumeration`] trait
/// removes the impl requirement. It uses `from_proto_name` for strings and
/// `from_i32` after range-checking integers. Null is handled by the optional
/// field helper before this call and rejected inside containers.
///
/// Lenient filtering works in both `std` and `no_std` builds. Unlike the
/// open-enum helper, this path decodes directly through [`Enumeration`], so
/// it never needs a scoped strict-mode override.
///
/// [`Enumeration`]: crate::Enumeration
#[inline]
fn try_deserialize_closed_enum<E: crate::Enumeration + Default>(
    raw: &serde_json::Value,
) -> Result<Option<E>, serde_json::Error> {
    match decode_closed_enum::<E>(raw) {
        Ok(e) => Ok(Some(e)),
        Err(ClosedEnumError::Unknown(_)) if crate::json::ignore_unknown_enum_values() => Ok(None),
        Err(ClosedEnumError::Unknown(e) | ClosedEnumError::Malformed(e)) => Err(e),
    }
}

/// Why a buffered JSON value is not a variant of a closed enum.
enum ClosedEnumError {
    /// A name, or a number in `i32` range, that the enum does not declare.
    /// Lenient parsing drops the value.
    Unknown(serde_json::Error),
    /// Null, a float, a number outside `i32`, a bool, an object or an array. An
    /// error whether or not parsing is lenient.
    Malformed(serde_json::Error),
}

/// Closed-enum decode of a buffered `serde_json::Value`, bound only on
/// [`Enumeration`]. Every failure is an error here.
///
/// Accepts enum names and integer values. The optional-field helper handles
/// null before calling this function; repeated elements and map values must
/// reject it, even when unknown enum values are ignored.
///
/// [`Enumeration`]: crate::Enumeration
fn decode_closed_enum<E: crate::Enumeration + Default>(
    raw: &serde_json::Value,
) -> Result<E, ClosedEnumError> {
    use serde::de::{Error as _, Unexpected};
    use serde_json::Value;

    // The error names the value's JSON type and leaves its contents out: an
    // object or array here can be as large as the input.
    let malformed = |unexpected: Unexpected<'_>| {
        ClosedEnumError::Malformed(serde_json::Error::invalid_type(
            unexpected,
            &"a protobuf enum name string or integer value",
        ))
    };

    match raw {
        Value::Null => Err(malformed(Unexpected::Unit)),
        Value::String(s) => E::from_proto_name(s).ok_or_else(|| {
            ClosedEnumError::Unknown(serde_json::Error::invalid_value(
                Unexpected::Str(s),
                &"a known enum variant name",
            ))
        }),
        Value::Number(n) if n.is_f64() => {
            Err(malformed(Unexpected::Float(n.as_f64().unwrap_or(f64::NAN))))
        }
        Value::Number(n) => {
            // `as_i64()` / `as_u64()` are exclusive (a `Number` is stored
            // as exactly one of i64 / u64 / f64; the float case is handled
            // above). Try both before declaring it un-coerceable.
            let v32 = n
                .as_i64()
                .and_then(|v| i32::try_from(v).ok())
                .or_else(|| n.as_u64().and_then(|v| i32::try_from(v).ok()))
                .ok_or_else(|| {
                    ClosedEnumError::Malformed(serde_json::Error::custom(alloc::format!(
                        "enum value {n} out of i32 range"
                    )))
                })?;
            E::from_i32(v32).ok_or_else(|| {
                ClosedEnumError::Unknown(serde_json::Error::custom(alloc::format!(
                    "unknown enum value {v32}"
                )))
            })
        }
        Value::Bool(b) => Err(malformed(Unexpected::Bool(*b))),
        Value::Array(_) => Err(malformed(Unexpected::Seq)),
        Value::Object(_) => Err(malformed(Unexpected::Map)),
    }
}

/// Try to deserialize a `serde_json::Value` as `T` under strict enum parsing.
///
/// When `ignore_unknown_enum_values` is active, returns `Ok(None)` for an
/// unknown enum name, so the caller can drop the entry from its container
/// (or leave the optional unset). A string is the one JSON type whose decode
/// can fail on an unknown value: an `EnumValue` keeps an unknown number, so
/// every other failure is a wrong JSON type or a number outside `i32`, and
/// stays an error.
///
/// In `std` builds, filtering temporarily forces strict mode so an unknown
/// enum name remains distinguishable from the default value. In `no_std`
/// builds, `EnumValue` deserialization is already strict, so the process-wide
/// option can filter the resulting error directly. Closed-enum containers use
/// [`try_deserialize_closed_enum`] and follow the same lenient behavior.
#[inline]
fn try_deserialize_enum<T: serde::de::DeserializeOwned>(
    raw: serde_json::Value,
) -> Result<Option<T>, serde_json::Error> {
    // Only a name can fail as unknown; see the doc comment.
    let raw_is_string = raw.is_string();
    let ignore = crate::json::ignore_unknown_enum_values();
    // Run the inner deserialize in STRICT mode so that an unknown enum name
    // is an error and not the default value.
    #[cfg(feature = "std")]
    let result = {
        let strict = crate::json::JsonParseOptions {
            ignore_unknown_enum_values: false,
            ..Default::default()
        };
        crate::json::with_json_parse_options(&strict, || serde_json::from_value::<T>(raw))
    };
    // The inner `EnumValue` deserialize is always strict here; see the doc
    // comment above.
    #[cfg(not(feature = "std"))]
    let result = serde_json::from_value::<T>(raw);
    match result {
        Ok(v) => Ok(Some(v)),
        Err(_) if ignore && raw_is_string => Ok(None),
        Err(e) => Err(e),
    }
}

// ── repeated_enum: Vec<EnumValue<E>> with unknown-value filtering ────────────

/// Serde with-module for `Vec<EnumValue<E>>` repeated enum fields, or any
/// collection that is `From<Vec<EnumValue<E>>>`.
///
/// When `ignore_unknown_enum_values` is active, unknown enum string values
/// are silently skipped instead of producing an error. In default mode this
/// behaves identically to the standard `Vec<EnumValue<E>>` deserialization
/// with null→empty-vec handling.
pub mod repeated_enum {
    use alloc::vec::Vec;
    use serde::{Deserializer, Serializer};

    pub fn serialize<E: crate::Enumeration, S: Serializer>(
        value: &[crate::EnumValue<E>],
        s: S,
    ) -> Result<S::Ok, S::Error> {
        serde::Serialize::serialize(value, s)
    }

    pub fn deserialize<'de, E, C, D>(d: D) -> Result<C, D::Error>
    where
        E: crate::Enumeration,
        C: From<Vec<crate::EnumValue<E>>>,
        D: Deserializer<'de>,
    {
        struct V<E>(core::marker::PhantomData<E>);
        impl<'de, E: crate::Enumeration> serde::de::Visitor<'de> for V<E> {
            type Value = Vec<crate::EnumValue<E>>;

            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("a list of enum values or null")
            }

            fn visit_unit<Err>(self) -> Result<Vec<crate::EnumValue<E>>, Err> {
                Ok(Vec::new())
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Vec<crate::EnumValue<E>>, A::Error> {
                let _depth = crate::json::enter_recursion()?;
                let mut local_used = 0usize;
                let elem_size = core::mem::size_of::<crate::EnumValue<E>>().max(1);
                let mut out = Vec::with_capacity(
                    super::clamp_size_hint_for::<crate::EnumValue<E>>(seq.size_hint(), 0),
                );
                while let Some(super::BufferedEnum(raw)) = seq.next_element()? {
                    match super::try_deserialize_enum::<crate::EnumValue<E>>(raw) {
                        Ok(Some(v)) => {
                            crate::json::charge_element_memory(&mut local_used, elem_size)?;
                            out.push(v);
                        }
                        Ok(None) => continue,
                        Err(e) => return Err(serde::de::Error::custom(e)),
                    }
                }
                Ok(out)
            }
        }
        super::number::deserialize_any(d, V::<E>(core::marker::PhantomData)).map(C::from)
    }
}

// ── map_enum: HashMap<K, EnumValue<E>> with unknown-value filtering ─────────

/// Serde with-module for `HashMap<K, EnumValue<E>>` map fields where the
/// value is an enum type.
///
/// When `ignore_unknown_enum_values` is active, map entries whose value is
/// an unknown enum string are silently dropped. In default mode this behaves
/// identically to standard deserialization with null→empty-map handling.
///
/// The lenient rule assumes that the map's value type is `EnumValue<E>`: it
/// drops an entry whose value is a string that fails to decode.
pub mod map_enum {
    use crate::map_codec::MapStorage;
    use serde::{Deserializer, Serializer};

    pub fn serialize<C, S>(value: &C, s: S) -> Result<S::Ok, S::Error>
    where
        C: MapStorage,
        C::Key: serde::Serialize,
        C::Value: serde::Serialize,
        S: Serializer,
    {
        use serde::ser::SerializeMap;
        let mut map = s.serialize_map(Some(value.storage_len()))?;
        for (k, v) in value.storage_iter() {
            map.serialize_entry(k, v)?;
        }
        map.end()
    }

    pub fn deserialize<'de, C, D>(d: D) -> Result<C, D::Error>
    where
        C: MapStorage + Default,
        C::Key: serde::Deserialize<'de>,
        C::Value: serde::de::DeserializeOwned,
        D: Deserializer<'de>,
    {
        struct V<C>(core::marker::PhantomData<C>);
        impl<'de, C> serde::de::Visitor<'de> for V<C>
        where
            C: MapStorage + Default,
            C::Key: serde::Deserialize<'de>,
            C::Value: serde::de::DeserializeOwned,
        {
            type Value = C;

            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("a map with enum values or null")
            }

            fn visit_unit<Err>(self) -> Result<Self::Value, Err> {
                Ok(C::default())
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let _depth = crate::json::enter_recursion()?;
                let mut local_used = 0usize;
                let entry_size = core::mem::size_of::<(C::Key, C::Value)>().max(1);
                let mut out = C::default();
                while let Some(key) = map.next_key::<C::Key>()? {
                    let super::BufferedEnum(raw) = map.next_value()?;
                    match super::try_deserialize_enum::<C::Value>(raw) {
                        Ok(Some(v)) => {
                            crate::json::charge_element_memory(&mut local_used, entry_size)?;
                            out.storage_insert(key, v);
                        }
                        Ok(None) => continue,
                        Err(e) => return Err(serde::de::Error::custom(e)),
                    }
                }
                Ok(out)
            }
        }
        super::number::deserialize_any(d, V::<C>(core::marker::PhantomData))
    }
}

// ── NullValue: google.protobuf.NullValue fields as JSON null ─────────────────
//
// ProtoJSON writes every `google.protobuf.NullValue` as the literal `null`,
// whatever its number, and reads `null` back as `NULL_VALUE`. The enum modules
// above write the proto name and read `null` as "unset" for an optional field,
// so codegen routes NullValue fields through these modules instead. Oneof
// members and extensions handle NullValue in their own generated code.

/// Serde with-module for a singular `EnumValue<NullValue>` field.
pub mod null_value {
    use serde::{Deserializer, Serializer};

    pub fn serialize<E: crate::Enumeration, S: Serializer>(
        _value: &crate::EnumValue<E>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        s.serialize_unit()
    }

    pub fn deserialize<'de, E: crate::Enumeration, D: Deserializer<'de>>(
        d: D,
    ) -> Result<crate::EnumValue<E>, D::Error> {
        super::proto_enum::deserialize(d)
    }
}

/// Serde with-module for an explicit-presence `Option<EnumValue<NullValue>>`
/// field. Unlike [`opt_enum`], JSON `null` sets the field.
pub mod opt_null_value {
    use serde::{Deserializer, Serializer};

    pub fn serialize<E: crate::Enumeration, S: Serializer>(
        value: &Option<crate::EnumValue<E>>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(_) => s.serialize_unit(),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, E: crate::Enumeration, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<crate::EnumValue<E>>, D::Error> {
        let super::BufferedEnum(raw) = serde::Deserialize::deserialize(d)?;
        super::try_deserialize_enum::<crate::EnumValue<E>>(raw).map_err(serde::de::Error::custom)
    }
}

/// Serde with-module for a repeated `google.protobuf.NullValue` field. Each
/// element is written as `null`; `null` for the whole field is an empty list.
pub mod repeated_null_value {
    use alloc::vec::Vec;
    use serde::{Deserializer, Serializer};

    pub fn serialize<E: crate::Enumeration, S: Serializer>(
        value: &[crate::EnumValue<E>],
        s: S,
    ) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut seq = s.serialize_seq(Some(value.len()))?;
        for _ in value {
            seq.serialize_element(&())?;
        }
        seq.end()
    }

    pub fn deserialize<'de, E, C, D>(d: D) -> Result<C, D::Error>
    where
        E: crate::Enumeration,
        C: From<Vec<crate::EnumValue<E>>>,
        D: Deserializer<'de>,
    {
        super::repeated_enum::deserialize::<E, C, D>(d)
    }
}

/// Serde with-module for a map field whose value is `google.protobuf.NullValue`.
/// Keys are handled as in [`map_enum`].
pub mod map_null_value {
    use crate::map_codec::MapStorage;
    use serde::{Deserializer, Serializer};

    pub fn serialize<C, S>(value: &C, s: S) -> Result<S::Ok, S::Error>
    where
        C: MapStorage,
        C::Key: serde::Serialize,
        S: Serializer,
    {
        use serde::ser::SerializeMap;
        let mut map = s.serialize_map(Some(value.storage_len()))?;
        for (k, _) in value.storage_iter() {
            map.serialize_entry(k, &())?;
        }
        map.end()
    }

    pub fn deserialize<'de, C, D>(d: D) -> Result<C, D::Error>
    where
        C: MapStorage + Default,
        C::Key: serde::Deserialize<'de>,
        C::Value: serde::de::DeserializeOwned,
        D: Deserializer<'de>,
    {
        super::deserialize_null_value_map(d, Ok::<_, core::convert::Infallible>)
    }
}

/// [`map_null_value`] for `Vec<u8>` keys, which are base64-encoded as in
/// [`bytes_key_map`].
pub mod bytes_key_null_value_map {
    use crate::map_codec::MapStorage;
    use serde::{Deserializer, Serializer};

    pub fn serialize<C, S>(value: &C, s: S) -> Result<S::Ok, S::Error>
    where
        C: MapStorage<Key = alloc::vec::Vec<u8>>,
        S: Serializer,
    {
        use serde::ser::SerializeMap;
        let mut map = s.serialize_map(Some(value.storage_len()))?;
        for (k, _) in value.storage_iter() {
            map.serialize_entry(&super::Base64Wrapper(k), &())?;
        }
        map.end()
    }

    pub fn deserialize<'de, C, D>(d: D) -> Result<C, D::Error>
    where
        C: MapStorage<Key = alloc::vec::Vec<u8>> + Default,
        C::Value: serde::de::DeserializeOwned,
        D: Deserializer<'de>,
    {
        super::deserialize_null_value_map(d, |k: alloc::string::String| super::decode_base64(&k))
    }
}

/// Shared visitor of [`map_null_value`] and [`bytes_key_null_value_map`]:
/// reads each key as `K` and converts it with `key`.
fn deserialize_null_value_map<'de, C, K, Err, D>(
    d: D,
    key: fn(K) -> Result<C::Key, Err>,
) -> Result<C, D::Error>
where
    C: crate::map_codec::MapStorage + Default,
    C::Value: serde::de::DeserializeOwned,
    K: serde::Deserialize<'de>,
    Err: core::fmt::Display,
    D: serde::Deserializer<'de>,
{
    struct V<C: crate::map_codec::MapStorage, K, Err>(fn(K) -> Result<C::Key, Err>);
    impl<'de, C, K, Err> serde::de::Visitor<'de> for V<C, K, Err>
    where
        C: crate::map_codec::MapStorage + Default,
        C::Value: serde::de::DeserializeOwned,
        K: serde::Deserialize<'de>,
        Err: core::fmt::Display,
    {
        type Value = C;

        fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            f.write_str("a map with NullValue values or null")
        }

        fn visit_unit<E>(self) -> Result<C, E> {
            Ok(C::default())
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<C, A::Error> {
            let _depth = crate::json::enter_recursion()?;
            let mut local_used = 0usize;
            let entry_size = core::mem::size_of::<(C::Key, C::Value)>().max(1);
            let mut out = C::default();
            while let Some(k) = map.next_key::<K>()? {
                let k = (self.0)(k).map_err(serde::de::Error::custom)?;
                let BufferedEnum(raw) = map.next_value()?;
                if let Some(v) =
                    try_deserialize_enum::<C::Value>(raw).map_err(serde::de::Error::custom)?
                {
                    crate::json::charge_element_memory(&mut local_used, entry_size)?;
                    out.storage_insert(k, v);
                }
            }
            Ok(out)
        }
    }
    d.deserialize_any(V::<C, K, Err>(key))
}

// ── null_as_default: generic null→Default handler ────────────────────────────

/// Generic deserialize function that treats JSON `null` as `T::default()`.
///
/// Use with `#[serde(deserialize_with = "::buffa::json_helpers::null_as_default")]`
/// for repeated fields, map fields, and any other type where null should
/// silently produce the default value.
pub fn null_as_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + serde::Deserialize<'de>,
{
    <Option<T> as serde::Deserialize>::deserialize(d).map(|opt| opt.unwrap_or_default())
}

/// Like [`null_as_default`], but enters one level of the active JSON/YAML
/// recursion limit whenever the input is non-null.
pub fn null_as_default_nested<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + serde::Deserialize<'de>,
{
    serde::de::DeserializeSeed::deserialize(
        NullableDeserializeSeed(crate::__private::NestedMessageSeed::<T>::new()),
        d,
    )
    .map(Option::unwrap_or_default)
}

/// Deserialize a repeated field that uses native serde element decoding
/// (`string`, `bool`, `Message`), treating JSON `null` as an empty collection,
/// enforcing the active JSON/YAML recursion limit, and charging each element
/// against the active element-memory budget.
///
/// Use with `#[serde(deserialize_with = "::buffa::json_helpers::repeated_null_as_default")]`.
pub fn repeated_null_as_default<'de, T, C, D>(d: D) -> Result<C, D::Error>
where
    T: serde::Deserialize<'de>,
    C: From<alloc::vec::Vec<T>>,
    D: serde::Deserializer<'de>,
{
    struct V<T>(core::marker::PhantomData<T>);
    impl<'de, T: serde::Deserialize<'de>> serde::de::Visitor<'de> for V<T> {
        type Value = alloc::vec::Vec<T>;
        fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            f.write_str("an array or null")
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(alloc::vec::Vec::new())
        }
        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(alloc::vec::Vec::new())
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<Self::Value, A::Error> {
            let _depth = crate::json::enter_recursion()?;
            let mut local_used = 0usize;
            let elem_size = core::mem::size_of::<T>().max(1);
            let mut out =
                alloc::vec::Vec::with_capacity(clamp_size_hint_for::<T>(seq.size_hint(), 0));
            while let Some(elem) = seq.next_element::<T>()? {
                crate::json::charge_element_memory(&mut local_used, elem_size)?;
                out.push(elem);
            }
            Ok(out)
        }
    }
    struct SeqSeed<T>(core::marker::PhantomData<T>);
    impl<'de, T: serde::Deserialize<'de>> serde::de::DeserializeSeed<'de> for SeqSeed<T> {
        type Value = alloc::vec::Vec<T>;
        fn deserialize<D2: serde::Deserializer<'de>>(
            self,
            d: D2,
        ) -> Result<Self::Value, D2::Error> {
            d.deserialize_seq(V::<T>(core::marker::PhantomData))
        }
    }
    // Always route through `NullableDeserializeSeed(SeqSeed)` (`deserialize_option`
    // -> `deserialize_seq`) so JSON/YAML `null`, YAML tagged sequences (`!Tag [...]`),
    // and non-self-describing binary formats (`postcard`/`bincode`) all work uniformly.
    serde::de::DeserializeSeed::deserialize(
        NullableDeserializeSeed(SeqSeed::<T>(core::marker::PhantomData)),
        d,
    )
    .map(|opt| C::from(opt.unwrap_or_default()))
}

/// Deserialize a map field that uses native serde key/value decoding
/// (`map<string, string | bool | Message>`), treating JSON `null` as an empty
/// map, enforcing the active JSON/YAML recursion limit, and charging each
/// entry against the active element-memory budget.
///
/// Use with `#[serde(deserialize_with = "::buffa::json_helpers::map_null_as_default")]`.
pub fn map_null_as_default<'de, C, D>(d: D) -> Result<C, D::Error>
where
    C: crate::map_codec::MapStorage + Default,
    C::Key: serde::Deserialize<'de>,
    C::Value: serde::Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    struct V<C>(core::marker::PhantomData<C>);
    impl<'de, C> serde::de::Visitor<'de> for V<C>
    where
        C: crate::map_codec::MapStorage + Default,
        C::Key: serde::Deserialize<'de>,
        C::Value: serde::Deserialize<'de>,
    {
        type Value = C;
        fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            f.write_str("a map or null")
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(C::default())
        }
        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(C::default())
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            let _depth = crate::json::enter_recursion()?;
            let mut local_used = 0usize;
            let entry_size = core::mem::size_of::<(C::Key, C::Value)>().max(1);
            let mut out = C::default();
            while let Some((k, v)) = map.next_entry::<C::Key, C::Value>()? {
                crate::json::charge_element_memory(&mut local_used, entry_size)?;
                out.storage_insert(k, v);
            }
            Ok(out)
        }
    }
    struct MapSeed<C>(core::marker::PhantomData<C>);
    impl<'de, C> serde::de::DeserializeSeed<'de> for MapSeed<C>
    where
        C: crate::map_codec::MapStorage + Default,
        C::Key: serde::Deserialize<'de>,
        C::Value: serde::Deserialize<'de>,
    {
        type Value = C;
        fn deserialize<D2: serde::Deserializer<'de>>(
            self,
            d: D2,
        ) -> Result<Self::Value, D2::Error> {
            d.deserialize_map(V::<C>(core::marker::PhantomData))
        }
    }
    // Always route through `NullableDeserializeSeed(MapSeed)` (`deserialize_option`
    // -> `deserialize_map`) so JSON/YAML `null`, YAML tagged maps (`!Tag {...}`),
    // and non-self-describing binary formats (`postcard`/`bincode`) all work uniformly.
    serde::de::DeserializeSeed::deserialize(
        NullableDeserializeSeed(MapSeed::<C>(core::marker::PhantomData)),
        d,
    )
    .map(Option::unwrap_or_default)
}

// ── shared helper: parse string as integer, accepting floats/exponentials ────

/// Returns `true` if `f` has no fractional part (i.e. it is an exact integer).
///
/// Casts to `i128` and back — if the round-trip preserves the value, `f` has
/// no fractional part.  Deliberately not `f64::trunc()`-based: values outside
/// i128 range saturate, producing a mismatch that correctly returns `false`
/// (such values cannot fit any protobuf integer type anyway).
fn is_exact_integer(f: f64) -> bool {
    f.is_finite() && f == (f as i128 as f64)
}

/// Largest integer-valued `f64` this visitor accepts from an unquoted JSON
/// decimal/exponent token: 2^52 - 1.
///
/// The hazard is not only f64 representability (integers up to 2^53 are
/// exact) but `serde_json`'s *default* float parsing, which is not
/// correctly rounded (that is its opt-in `float_roundtrip` feature) and can
/// be off by an ulp. In `[2^52, 2^53)` an ulp is exactly 1, so a one-ulp
/// parse error silently turns an integer token into the *adjacent* integer
/// — observed: `"9007199254740991.0"` parsing as `…990.0`. Below 2^52 an
/// ulp is at most 0.5, so the same parse error breaks integrality instead
/// and the exactness check below rejects the token loudly rather than
/// mis-decoding it. Quote larger integer values to parse them exactly —
/// the quoted-string path parses the token text digit-by-digit.
const MAX_SAFE_JSON_INTEGER_F64: f64 = 4_503_599_627_370_495.0;

/// Try to parse a string as an integer, handling float notation like `"1.0"`,
/// `"1e5"`, `"1.0e2"`.  Returns `None` if the value is not an exact integer.
fn parse_int_from_str<I: TryFrom<i128>>(v: &str) -> Option<I> {
    // First try direct integer parse.
    if let Ok(n) = v.parse::<i128>() {
        return I::try_from(n).ok();
    }
    let n = parse_exact_decimal_int(v)?;
    I::try_from(n).ok()
}

/// Parse a decimal/exponential string as an exact integer.
///
/// Accepts the numeric string forms the JSON integer helpers intentionally
/// support beyond plain integers: zero-fraction decimals like `"1.0"` and
/// decimal scientific notation like `"1e5"` / `"1.0e2"`. Returns `None` if
/// the value is not mathematically integral or would overflow `i128`.
fn parse_exact_decimal_int(v: &str) -> Option<i128> {
    let (mantissa, exp) = match v.split_once(['e', 'E']) {
        // `i64::from_str` handles the exponent's sign and rejects empty,
        // non-digit, and i64-overflowing exponents.
        Some((m, e)) => (m, e.parse::<i64>().ok()?),
        None => (v, 0),
    };
    let (negative, mantissa) = match mantissa.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, mantissa.strip_prefix('+').unwrap_or(mantissa)),
    };
    let (int_part, frac_part) = mantissa
        .split_once('.')
        .map_or((mantissa, ""), |(i, f)| (i, f));
    if int_part.is_empty() && frac_part.is_empty() {
        return None;
    }
    // Trailing zeros do not affect integrality and would only inflate the
    // significand before we re-scale it. Integer zeros move into the exponent.
    let frac_part = frac_part.trim_end_matches('0');
    let (int_part, trailing_zeros) = if frac_part.is_empty() {
        let trimmed = int_part.trim_end_matches('0');
        (trimmed, int_part.len() - trimmed.len())
    } else {
        (int_part, 0)
    };

    let mut significand = 0i128;
    for digit in int_part.bytes().chain(frac_part.bytes()) {
        if !digit.is_ascii_digit() {
            return None;
        }
        significand = significand
            .checked_mul(10)?
            .checked_add(i128::from(digit - b'0'))?;
    }
    if significand == 0 {
        // Zero is integral under any exponent; short-circuit before the
        // power-of-ten scaling below can overflow on e.g. "0e100".
        return Some(0);
    }

    // value = significand × 10^(exp + trailing_zeros − frac_len)
    let scale = exp
        .checked_add(trailing_zeros as i64)?
        .checked_sub(frac_part.len() as i64)?;
    if scale >= 0 {
        let pow10 = 10i128.checked_pow(u32::try_from(scale).ok()?)?;
        significand = significand.checked_mul(pow10)?;
    } else {
        let divisor = 10i128.checked_pow(u32::try_from(scale.unsigned_abs()).ok()?)?;
        if significand % divisor != 0 {
            return None;
        }
        significand /= divisor;
    }

    if negative {
        significand.checked_neg()
    } else {
        Some(significand)
    }
}

/// Try to interpret an f64 as an exact integer, rejecting magnitudes above
/// [`MAX_SAFE_JSON_INTEGER_F64`] where the value no longer uniquely
/// identifies the JSON token it was parsed from.
fn f64_to_int<I: TryFrom<i128>>(v: f64) -> Option<I> {
    if !(-MAX_SAFE_JSON_INTEGER_F64..=MAX_SAFE_JSON_INTEGER_F64).contains(&v) {
        return None;
    }
    if !is_exact_integer(v) {
        return None;
    }
    I::try_from(v as i128).ok()
}

// ── int32 / uint32 / int64 / uint64 ──────────────────────────────────────────
//
// These four serde with-modules share the same structural shape: a visitor
// that accepts `unit` (-> 0), `i64`, `u64`, `f64`, and `str` inputs.  Only
// the target type and serialization format differ (32-bit as JSON numbers,
// 64-bit as quoted decimal strings).

/// Generates a serde with-module for an integer type.
///
/// Parameters:
/// - `$mod_name` / `$int_type`: module name and Rust integer type.
/// - `serialize_body`: expression for the `serialize` function body, given
///   value identifier and serializer identifier.
/// - `expecting`: expecting string for the visitor.
/// - `doc`: doc string for the generated module.
/// - `visit_i64_body` / `visit_u64_body`: function pointers
///   `fn(value, &Expected) -> Result` for converting incoming visitor values.
/// - `visit_str_body`: function pointer for `visit_str`.
macro_rules! int_serde_module {
    (
        $mod_name:ident, $int_type:ty,
        doc = $doc:expr,
        serialize_body = |$val:ident, $ser:ident| $ser_body:expr,
        expecting = $expecting:expr,
        visit_i64_body = $visit_i64:expr,
        visit_u64_body = $visit_u64:expr,
        visit_str_body = $visit_str:expr $(,)?
    ) => {
        #[doc = $doc]
        pub mod $mod_name {
            use super::*;
            use serde::{Deserializer, Serializer};

            pub fn serialize<S: Serializer>(value: &$int_type, s: S) -> Result<S::Ok, S::Error> {
                let $val = value;
                let $ser = s;
                $ser_body
            }

            pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<$int_type, D::Error> {
                struct Vis;
                impl<'de> serde::de::Visitor<'de> for Vis {
                    type Value = $int_type;
                    fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                        f.write_str($expecting)
                    }
                    fn visit_unit<E>(self) -> Result<$int_type, E> {
                        Ok(0)
                    }
                    fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<$int_type, E> {
                        let convert: fn(i64, &dyn serde::de::Expected) -> Result<$int_type, E> =
                            $visit_i64;
                        convert(v, &self)
                    }
                    fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<$int_type, E> {
                        let convert: fn(u64, &dyn serde::de::Expected) -> Result<$int_type, E> =
                            $visit_u64;
                        convert(v, &self)
                    }
                    fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<$int_type, E> {
                        f64_to_int::<$int_type>(v)
                            .ok_or_else(|| E::invalid_value(serde::de::Unexpected::Float(v), &self))
                    }
                    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<$int_type, E> {
                        let convert: fn(&str, &dyn serde::de::Expected) -> Result<$int_type, E> =
                            $visit_str;
                        convert(v, &self)
                    }
                }
                number::deserialize_any(d, Vis)
            }
        }
    };
}

/// Default `visit_str` implementation: delegates to `parse_int_from_str`.
fn default_visit_str<I: TryFrom<i128>, E: serde::de::Error>(
    v: &str,
    exp: &dyn serde::de::Expected,
) -> Result<I, E> {
    parse_int_from_str::<I>(v).ok_or_else(|| E::invalid_value(serde::de::Unexpected::Str(v), exp))
}

int_serde_module!(
    int32,
    i32,
    doc = "Serde with-module for `i32` fields.\n\n\
           Proto JSON accepts integers as numbers, quoted decimal strings, or\n\
           float notation (e.g. `1.0`, `1e5`).  Serializes as a JSON number.\n\n\
           Use with `#[serde(with = \"::buffa::json_helpers::int32\")]`.",
    serialize_body = |v, s| s.serialize_i32(*v),
    expecting = "an i32 as integer, string, float, or null",
    visit_i64_body = |v, exp| {
        i32::try_from(v)
            .map_err(|_| serde::de::Error::invalid_value(serde::de::Unexpected::Signed(v), exp))
    },
    visit_u64_body = |v, exp| {
        i32::try_from(v)
            .map_err(|_| serde::de::Error::invalid_value(serde::de::Unexpected::Unsigned(v), exp))
    },
    visit_str_body = default_visit_str,
);

int_serde_module!(
    uint32,
    u32,
    doc = "Serde with-module for `u32` fields.\n\n\
           Proto JSON accepts integers as numbers, quoted decimal strings, or\n\
           float notation (e.g. `1.0`, `1e5`).  Serializes as a JSON number.\n\n\
           Use with `#[serde(with = \"::buffa::json_helpers::uint32\")]`.",
    serialize_body = |v, s| s.serialize_u32(*v),
    expecting = "a u32 as integer, string, float, or null",
    visit_i64_body = |v, exp| {
        u32::try_from(v)
            .map_err(|_| serde::de::Error::invalid_value(serde::de::Unexpected::Signed(v), exp))
    },
    visit_u64_body = |v, exp| {
        u32::try_from(v)
            .map_err(|_| serde::de::Error::invalid_value(serde::de::Unexpected::Unsigned(v), exp))
    },
    visit_str_body = default_visit_str,
);

int_serde_module!(
    int64,
    i64,
    doc = "Serde with-module for `i64` fields encoded as a quoted decimal string.\n\n\
           Proto JSON also accepts unquoted integers and float notation.\n\n\
           Use with `#[serde(with = \"::buffa::json_helpers::int64\")]`.",
    serialize_body = |v, s| {
        let mut buffer = itoa::Buffer::new();
        s.serialize_str(buffer.format(*v))
    },
    expecting = "an i64 as a quoted decimal string, integer, float, or null",
    visit_i64_body = |v: i64, _exp| Ok(v),
    visit_u64_body = |v, _exp| {
        i64::try_from(v).map_err(|_| {
            serde::de::Error::invalid_value(serde::de::Unexpected::Unsigned(v), &"an i64 value")
        })
    },
    visit_str_body = default_visit_str,
);

/// `visit_str` for `u64`: tries direct `parse::<u64>` first to handle large
/// values exactly, then falls back to `parse_int_from_str` for float notation.
fn u64_visit_str<E: serde::de::Error>(v: &str, exp: &dyn serde::de::Expected) -> Result<u64, E> {
    if let Ok(n) = v.parse::<u64>() {
        return Ok(n);
    }
    parse_int_from_str::<u64>(v).ok_or_else(|| E::invalid_value(serde::de::Unexpected::Str(v), exp))
}

int_serde_module!(
    uint64,
    u64,
    doc = "Serde with-module for `u64` fields encoded as a quoted decimal string.\n\n\
           Proto JSON also accepts unquoted integers and float notation.\n\n\
           Use with `#[serde(with = \"::buffa::json_helpers::uint64\")]`.",
    serialize_body = |v, s| {
        let mut buffer = itoa::Buffer::new();
        s.serialize_str(buffer.format(*v))
    },
    expecting = "a u64 as a quoted decimal string, integer, float, or null",
    visit_i64_body = |v, _exp| {
        u64::try_from(v).map_err(|_| {
            serde::de::Error::invalid_value(serde::de::Unexpected::Signed(v), &"a u64 value")
        })
    },
    visit_u64_body = |v: u64, _exp| Ok(v),
    visit_str_body = u64_visit_str,
);

// ── float ────────────────────────────────────────────────────────────────────

/// Serde with-module for `float` fields.
///
/// Serializes finite values as JSON numbers. Serializes `NaN` as `"NaN"`,
/// positive infinity as `"Infinity"`, and negative infinity as `"-Infinity"`.
/// Accepts numbers, quoted decimal numbers, and those three string literals on
/// deserialization. A number or quoted decimal outside the `f32` range is an
/// error, not infinity, and `"inf"` / `"nan"` in other spellings are rejected.
///
/// A quoted decimal is parsed straight to `f32`, so it is rounded once, and
/// so is an unquoted integer in the `i64` or `u64` range. Any other unquoted
/// number reaches the visitor as the `f64` the deserializer parsed and is then
/// narrowed to `f32`, so it is rounded twice. The results differ, by one `f32`
/// ulp, when a decimal close to the midpoint between two adjacent `f32` values
/// becomes that midpoint as an `f64`, which then rounds to even:
/// `1.0000000596046448` decodes to `1.0` unquoted and to its nearest `f32`,
/// `1.0000001`, quoted. How close is close enough depends on the `f64` parse
/// (half an `f64` ulp with `serde_json`'s `float_roundtrip` feature, somewhat
/// more without it). Just below the `f32` overflow threshold, the same effect
/// makes an unquoted value an error that parses when quoted.
///
/// protobuf C++ also narrows a parsed `double`; protobuf-go rounds once. The
/// `f64` does not identify the decimal it came from, so the decoding side
/// cannot avoid this. A producer that wants single rounding can quote the
/// value. Tracked in [#647](https://github.com/anthropics/buffa/issues/647).
///
/// Use with `#[serde(with = "::buffa::json_helpers::float")]`.
pub mod float {
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &f32, s: S) -> Result<S::Ok, S::Error> {
        if value.is_nan() {
            s.serialize_str("NaN")
        } else if *value == f32::INFINITY {
            s.serialize_str("Infinity")
        } else if *value == f32::NEG_INFINITY {
            s.serialize_str("-Infinity")
        } else {
            s.serialize_f32(*value)
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<f32, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = f32;

            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str(r#"a float, "NaN", "Infinity", "-Infinity", or null"#)
            }

            fn visit_unit<E>(self) -> Result<f32, E> {
                Ok(0.0)
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<f32, E> {
                match v {
                    "NaN" => Ok(f32::NAN),
                    "Infinity" => Ok(f32::INFINITY),
                    "-Infinity" => Ok(f32::NEG_INFINITY),
                    // Rust's float parser saturates to infinity on overflow
                    // and also spells non-finite values "inf" / "nan" in any
                    // case. The three ProtoJSON tokens were matched above, so
                    // any non-finite result is out of range or not a float.
                    // Parsing straight to f32 rounds once; going via f64
                    // could round a value just below the f32::MAX boundary
                    // up to infinity.
                    _ => match v.parse::<f32>() {
                        Ok(f) if f.is_finite() => Ok(f),
                        _ => Err(E::invalid_value(
                            serde::de::Unexpected::Str(v),
                            &r#"a float within f32 range, or "NaN", "Infinity", "-Infinity""#,
                        )),
                    },
                }
            }

            fn visit_f32<E: serde::de::Error>(self, v: f32) -> Result<f32, E> {
                Ok(v)
            }

            fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<f32, E> {
                // The range check is on the narrowed `f32`: a decimal just
                // above `f32::MAX` that rounds back into range parses, as the
                // canonical text of `f32::MAX` (`3.4028235e+38`) does.
                let f = v as f32;
                if v.is_finite() && !f.is_finite() {
                    return Err(E::invalid_value(
                        serde::de::Unexpected::Float(v),
                        &"a finite f32 value",
                    ));
                }
                Ok(f)
            }

            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<f32, E> {
                Ok(v as f32)
            }

            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<f32, E> {
                Ok(v as f32)
            }
        }
        super::number::deserialize_any(d, V)
    }
}

// ── double ───────────────────────────────────────────────────────────────────

/// Serde with-module for `double` fields.
///
/// Serializes finite values as JSON numbers. Serializes `NaN` as `"NaN"`,
/// positive infinity as `"Infinity"`, and negative infinity as `"-Infinity"`.
/// Accepts numbers, quoted decimal numbers, and those three string literals on
/// deserialization. A quoted decimal outside the `f64` range is an error, not
/// infinity, and `"inf"` / `"nan"` in other spellings are rejected.
///
/// Use with `#[serde(with = "::buffa::json_helpers::double")]`.
pub mod double {
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &f64, s: S) -> Result<S::Ok, S::Error> {
        if value.is_nan() {
            s.serialize_str("NaN")
        } else if *value == f64::INFINITY {
            s.serialize_str("Infinity")
        } else if *value == f64::NEG_INFINITY {
            s.serialize_str("-Infinity")
        } else {
            s.serialize_f64(*value)
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = f64;

            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str(r#"a double, "NaN", "Infinity", "-Infinity", or null"#)
            }

            fn visit_unit<E>(self) -> Result<f64, E> {
                Ok(0.0)
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<f64, E> {
                match v {
                    "NaN" => Ok(f64::NAN),
                    "Infinity" => Ok(f64::INFINITY),
                    "-Infinity" => Ok(f64::NEG_INFINITY),
                    // As for `float`: a non-finite parse result is an
                    // overflow or a spelling ProtoJSON does not have.
                    _ => match v.parse::<f64>() {
                        Ok(f) if f.is_finite() => Ok(f),
                        _ => Err(E::invalid_value(
                            serde::de::Unexpected::Str(v),
                            &r#"a double within f64 range, or "NaN", "Infinity", "-Infinity""#,
                        )),
                    },
                }
            }

            fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<f64, E> {
                Ok(v)
            }

            fn visit_f32<E: serde::de::Error>(self, v: f32) -> Result<f64, E> {
                Ok(v as f64)
            }

            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<f64, E> {
                Ok(v as f64)
            }

            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<f64, E> {
                Ok(v as f64)
            }
        }
        super::number::deserialize_any(d, V)
    }
}

// ── bytes ─────────────────────────────────────────────────────────────────────

/// Serde with-module for `bytes` fields encoded as standard base64 (RFC 4648).
///
/// Serializes as standard padded base64. Accepts standard base64, URL-safe
/// base64, and both padded and unpadded variants on deserialization, as
/// required by the [proto3 JSON spec].
///
/// [proto3 JSON spec]: https://protobuf.dev/programming-guides/proto3/#json
///
/// Use with `#[serde(with = "::buffa::json_helpers::bytes")]`.
pub mod bytes {
    use super::STANDARD;
    use base64::Engine as _;
    use serde::{Deserializer, Serializer};

    /// Serialize as a base64-encoded string.
    ///
    /// Takes `&[u8]` so both `Vec<u8>` and `bytes::Bytes` fields are
    /// accepted via deref coercion at the `#[serde(with = ...)]` call site.
    pub fn serialize<S: Serializer>(value: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&STANDARD.encode(value))
    }

    /// Deserialize from a base64-encoded string (or JSON `null` → empty).
    ///
    /// Generic over the return type so that codegen's `use_bytes_type()`
    /// (which types the field as `bytes::Bytes`) works without a shim:
    /// the visitor produces `Vec<u8>`, the final `.into()` converts.
    /// `Vec<u8>: From<Vec<u8>>` (identity) keeps the default path zero-cost.
    /// Type inference picks `T` from the field type at the serde call site.
    pub fn deserialize<'de, T, D>(d: D) -> Result<T, D::Error>
    where
        T: From<alloc::vec::Vec<u8>>,
        D: Deserializer<'de>,
    {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = alloc::vec::Vec<u8>;

            fn visit_unit<E>(self) -> Result<alloc::vec::Vec<u8>, E> {
                Ok(alloc::vec::Vec::new())
            }

            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("a base64-encoded string, or null")
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<alloc::vec::Vec<u8>, E> {
                super::decode_base64(v).map_err(serde::de::Error::custom)
            }
        }
        // Use deserialize_any (not deserialize_str) so null reaches visit_unit.
        d.deserialize_any(V).map(T::from)
    }
}

// ── ProtoElemJson primitive impls ────────────────────────────────────────────
//
// Delegates to the singular `with` modules above. This is the complete set
// of proto scalar types that can appear as repeated elements or map values.

proto_elem_json_delegate!(i32, int32);
proto_elem_json_delegate!(u32, uint32);
proto_elem_json_delegate!(i64, int64);
proto_elem_json_delegate!(u64, uint64);
proto_elem_json_delegate!(f32, float);
proto_elem_json_delegate!(f64, double);
proto_elem_json_delegate!(bool, proto_bool);
proto_elem_json_delegate!(alloc::string::String, proto_string);
proto_elem_json_delegate!(alloc::vec::Vec<u8>, bytes);

// Only a custom `bytes` element used in a `repeated` / `map` field gets a
// codegen-emitted `ProtoElemJson` impl (forwarding to the `bytes` base64
// with-module) into the generating crate, where the type is local. A custom
// `string` element does NOT: `repeated_serde_module` returns `None` for
// `TYPE_STRING`, so a repeated string serializes through the element's own
// native `Serialize`/`Deserialize` rather than `proto_seq`/`ProtoElemJson`.

// bytes::Bytes — for codegen's `use_bytes_type()` with `repeated bytes`.
// Serialize: `Bytes: Deref<Target=[u8]>` → `bytes::serialize(&[u8], s)`.
// Deserialize: `bytes::deserialize` is generic over `T: From<Vec<u8>>`;
// `Bytes::from(Vec<u8>)` takes ownership of the buffer (zero-copy).
//
// Not using the macro because `bytes::serialize(v, s)` needs `v: &[u8]`
// but `ProtoElemJson::serialize_proto_json` gets `v: &Self = &Bytes`.
// Deref coercion handles it, but being explicit avoids confusion.
impl ProtoElemJson for ::bytes::Bytes {
    fn serialize_proto_json<S: serde::Serializer>(v: &Self, s: S) -> Result<S::Ok, S::Error> {
        bytes::serialize(v, s)
    }
    fn deserialize_proto_json<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        bytes::deserialize(d)
    }
}

// EnumValue<E> (open enums) — uses its own Serialize/Deserialize (which
// handle proto JSON enum semantics: name string on serialize, accept name
// or integer on deserialize, preserve unknown values as the int).
impl<E: crate::Enumeration> ProtoElemJson for crate::EnumValue<E>
where
    Self: serde::Serialize + serde::de::DeserializeOwned,
{
    fn serialize_proto_json<S: serde::Serializer>(v: &Self, s: S) -> Result<S::Ok, S::Error> {
        serde::Serialize::serialize(v, s)
    }
    fn deserialize_proto_json<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        <Self as serde::Deserialize>::deserialize(d)
    }
}

/// Serde with-module for `map<string, ...>` fields where the key's
/// `utf8_validation = NONE` produced `Vec<u8>` keys under strict mapping.
///
/// Keys are serialized/deserialized as base64 strings (same as bytes values).
/// Values use [`ProtoElemJson`] so container-specific ProtoJSON rules apply and
/// `null` values are rejected.
///
/// Use with `#[serde(with = "::buffa::json_helpers::bytes_key_map")]`.
pub mod bytes_key_map {
    use super::{ProtoElemJson, ProtoElemSeed, ProtoJson};
    use crate::map_codec::MapStorage;
    use serde::{Deserializer, Serializer};

    pub fn serialize<C, S>(value: &C, s: S) -> Result<S::Ok, S::Error>
    where
        C: MapStorage<Key = alloc::vec::Vec<u8>>,
        C::Value: ProtoElemJson,
        S: Serializer,
    {
        use serde::ser::SerializeMap;
        let mut map = s.serialize_map(Some(value.storage_len()))?;
        for (k, v) in value.storage_iter() {
            map.serialize_entry(&super::Base64Wrapper(k), &ProtoJson(v))?;
        }
        map.end()
    }

    pub fn deserialize<'de, C, D>(d: D) -> Result<C, D::Error>
    where
        C: MapStorage<Key = alloc::vec::Vec<u8>> + Default,
        C::Value: ProtoElemJson,
        D: Deserializer<'de>,
    {
        struct Vis<C>(core::marker::PhantomData<C>);
        impl<'de, C> serde::de::Visitor<'de> for Vis<C>
        where
            C: MapStorage<Key = alloc::vec::Vec<u8>> + Default,
            C::Value: ProtoElemJson,
        {
            type Value = C;
            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("a map with base64-encoded keys, or null")
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(C::default())
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let _depth = crate::json::enter_recursion()?;
                let mut local_used = 0usize;
                let entry_size = core::mem::size_of::<(C::Key, C::Value)>();
                let mut out = C::default();
                while let Some(key_str) = map.next_key::<alloc::string::String>()? {
                    let k = super::decode_base64(&key_str).map_err(serde::de::Error::custom)?;
                    let v =
                        map.next_value_seed(ProtoElemSeed::<C::Value>(core::marker::PhantomData))?;
                    crate::json::charge_element_memory(&mut local_used, entry_size)?;
                    out.storage_insert(k, v);
                }
                Ok(out)
            }
        }
        super::number::deserialize_any(d, Vis::<C>(core::marker::PhantomData))
    }
}

/// Serde with-module for `HashMap<Vec<u8>, Vec<u8>>` — both key and value
/// base64-encoded. This covers `map<string, string>` with `utf8_validation
/// = NONE` under strict mapping (both key and value normalized to bytes),
/// and `map<string, bytes>` with NONE on the key.
///
/// Use with `#[serde(with = "::buffa::json_helpers::bytes_key_bytes_val_map")]`.
pub mod bytes_key_bytes_val_map {
    use crate::map_codec::MapStorage;
    use serde::{Deserializer, Serializer};

    pub fn serialize<C, S>(value: &C, s: S) -> Result<S::Ok, S::Error>
    where
        C: MapStorage<Key = alloc::vec::Vec<u8>, Value = alloc::vec::Vec<u8>>,
        S: Serializer,
    {
        use serde::ser::SerializeMap;
        let mut map = s.serialize_map(Some(value.storage_len()))?;
        for (k, v) in value.storage_iter() {
            map.serialize_entry(&super::Base64Wrapper(k), &super::Base64Wrapper(v))?;
        }
        map.end()
    }

    pub fn deserialize<'de, C, D>(d: D) -> Result<C, D::Error>
    where
        C: MapStorage<Key = alloc::vec::Vec<u8>, Value = alloc::vec::Vec<u8>> + Default,
        D: Deserializer<'de>,
    {
        struct V<C>(core::marker::PhantomData<C>);
        impl<'de, C> serde::de::Visitor<'de> for V<C>
        where
            C: MapStorage<Key = alloc::vec::Vec<u8>, Value = alloc::vec::Vec<u8>> + Default,
        {
            type Value = C;
            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("a map with base64-encoded keys and values, or null")
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(C::default())
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let _depth = crate::json::enter_recursion()?;
                let mut local_used = 0usize;
                let entry_size = core::mem::size_of::<(C::Key, C::Value)>().max(1);
                let mut out = C::default();
                while let Some((ks, vs)) =
                    map.next_entry::<alloc::string::String, alloc::string::String>()?
                {
                    let k = super::decode_base64(&ks).map_err(serde::de::Error::custom)?;
                    let v = super::decode_base64(&vs).map_err(serde::de::Error::custom)?;
                    crate::json::charge_element_memory(&mut local_used, entry_size)?;
                    out.storage_insert(k, v);
                }
                Ok(out)
            }
        }
        super::number::deserialize_any(d, V::<C>(core::marker::PhantomData))
    }
}

// ── string_key_map: non-string keys stringified, any MapStorage container ────

/// Serde with-module for map fields with non-string key types (int32, int64,
/// uint32, uint64, bool, etc.).
///
/// In proto3 JSON, all map keys are strings.  For non-string key types, the
/// key string is parsed using `FromStr` during deserialization and converted
/// to string using `ToString` during serialization.
///
/// Use with `#[serde(with = "::buffa::json_helpers::string_key_map")]`.
pub mod string_key_map {
    use super::BoxedMessage;
    use crate::map_codec::MapStorage;
    use alloc::string::ToString;
    use core::fmt::Display;
    use core::str::FromStr;
    use serde::{Deserializer, Serializer};

    pub fn serialize<C, S>(value: &C, s: S) -> Result<S::Ok, S::Error>
    where
        C: MapStorage,
        C::Key: Display,
        C::Value: serde::Serialize,
        S: Serializer,
    {
        use serde::ser::SerializeMap;
        let mut map = s.serialize_map(Some(value.storage_len()))?;
        for (k, v) in value.storage_iter() {
            map.serialize_entry(&k.to_string(), v)?;
        }
        map.end()
    }

    pub fn deserialize<'de, C, D>(d: D) -> Result<C, D::Error>
    where
        C: MapStorage + Default,
        C::Key: FromStr,
        <C::Key as FromStr>::Err: Display,
        C::Value: serde::Deserialize<'de>,
        D: Deserializer<'de>,
    {
        deserialize_via::<C, C::Value, D>(d, |value| value)
    }

    /// Like [`deserialize`], but reads each message outside the stack.
    #[doc(hidden)]
    pub fn deserialize_messages<'de, C, D>(d: D) -> Result<C, D::Error>
    where
        C: MapStorage + Default,
        C::Key: FromStr,
        <C::Key as FromStr>::Err: Display,
        C::Value: Default + serde::Deserialize<'de>,
        D: Deserializer<'de>,
    {
        deserialize_via::<C, BoxedMessage<C::Value>, D>(d, |message| *message.0)
    }

    /// Read each value as a `V`, then convert it with `into_value`.
    fn deserialize_via<'de, C, V, D>(d: D, into_value: fn(V) -> C::Value) -> Result<C, D::Error>
    where
        C: MapStorage + Default,
        C::Key: FromStr,
        <C::Key as FromStr>::Err: Display,
        V: serde::Deserialize<'de>,
        D: Deserializer<'de>,
    {
        struct MapVisitor<C: MapStorage, V>(fn(V) -> C::Value);
        impl<'de, C, V> serde::de::Visitor<'de> for MapVisitor<C, V>
        where
            C: MapStorage + Default,
            C::Key: FromStr,
            <C::Key as FromStr>::Err: Display,
            V: serde::Deserialize<'de>,
        {
            type Value = C;
            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("a JSON object with string keys, or null")
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(C::default())
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let _depth = crate::json::enter_recursion()?;
                let mut local_used = 0usize;
                let entry_size = core::mem::size_of::<(C::Key, C::Value)>();
                let mut out = C::default();
                while let Some(key_str) = map.next_key::<alloc::string::String>()? {
                    let key = key_str.parse::<C::Key>().map_err(|e| {
                        serde::de::Error::custom(alloc::format!(
                            "invalid map key '{}': {}",
                            key_str,
                            e
                        ))
                    })?;
                    #[inline(never)]
                    fn insert<C: MapStorage, V>(
                        map: &mut C,
                        key: C::Key,
                        value: V,
                        into_value: fn(V) -> C::Value,
                    ) {
                        map.storage_insert(key, into_value(value));
                    }
                    let value = map.next_value::<V>()?;
                    crate::json::charge_element_memory(&mut local_used, entry_size)?;
                    insert(&mut out, key, value, self.0);
                }
                Ok(out)
            }
        }
        super::number::deserialize_any(d, MapVisitor::<C, V>(into_value))
    }
}

/// Newtype for serializing `&[u8]` as base64 without a separate `with` module.
struct Base64Wrapper<'a>(&'a [u8]);

impl serde::Serialize for Base64Wrapper<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        bytes::serialize(self.0, s)
    }
}

/// Decode a base64 string, accepting standard and URL-safe alphabets with
/// lenient trailing-bit and padding handling.
pub(crate) fn decode_base64(v: &str) -> Result<alloc::vec::Vec<u8>, base64::DecodeError> {
    use base64::Engine as _;
    STANDARD_LENIENT
        .decode(v)
        .or_else(|std_err| URL_SAFE_LENIENT.decode(v).map_err(|_| std_err))
}

// ── Option<T> wrappers for proto2 optional scalar fields ─────────────────────
//
// serde's `#[serde(with = "...")]` on an `Option<T>` field needs the module
// to handle `&Option<T>` / `Option<T>`.  These thin wrappers delegate to the
// inner module for `Some` and pass through `None` transparently.

macro_rules! opt_serde_module {
    ($mod_name:ident, $inner:ident, $ty:ty) => {
        pub mod $mod_name {
            use serde::{Deserializer, Serializer};

            pub fn serialize<S: Serializer>(value: &Option<$ty>, s: S) -> Result<S::Ok, S::Error> {
                match value {
                    Some(v) => super::$inner::serialize(v, s),
                    None => s.serialize_none(),
                }
            }

            pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<$ty>, D::Error> {
                // Use Option<T> deserialization so null → None (unset),
                // not Some(default).  For non-null values, delegate to the
                // inner module's deserializer.
                <Option<super::$mod_name::Helper> as serde::Deserialize>::deserialize(d)
                    .map(|opt| opt.map(|h| h.0))
            }

            /// Newtype that deserializes via the inner module.
            struct Helper($ty);

            impl<'de> serde::Deserialize<'de> for Helper {
                fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                    super::$inner::deserialize(d).map(Helper)
                }
            }
        }
    };
}

opt_serde_module!(opt_int32, int32, i32);
opt_serde_module!(opt_uint32, uint32, u32);
opt_serde_module!(opt_int64, int64, i64);
opt_serde_module!(opt_uint64, uint64, u64);
opt_serde_module!(opt_float, float, f32);
opt_serde_module!(opt_double, double, f64);

/// Option wrapper for bytes fields (base64 encoding).
///
/// Generic over the inner type so both `Option<Vec<u8>>` (default) and
/// `Option<bytes::Bytes>` (codegen's `use_bytes_type()`) work. The
/// `AsRef<[u8]>` bound on serialize and `From<Vec<u8>>` on deserialize are
/// satisfied by both. `bytes::serialize` takes `&[u8]`, so we can't use
/// the `opt_*` macro — `&Option<T>` → `&[u8]` needs explicit unwrap.
pub mod opt_bytes {
    use serde::{Deserializer, Serializer};

    pub fn serialize<T, S>(value: &Option<T>, s: S) -> Result<S::Ok, S::Error>
    where
        T: AsRef<[u8]>,
        S: Serializer,
    {
        match value {
            Some(v) => super::bytes::serialize(v.as_ref(), s),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, T, D>(d: D) -> Result<Option<T>, D::Error>
    where
        T: From<alloc::vec::Vec<u8>>,
        D: Deserializer<'de>,
    {
        // null → None (unset), non-null → delegate to bytes module.
        // The visitor stays Vec<u8>-typed; convert on the way out.
        struct Helper(alloc::vec::Vec<u8>);
        impl<'de> serde::Deserialize<'de> for Helper {
            fn deserialize<D2: Deserializer<'de>>(d: D2) -> Result<Self, D2::Error> {
                super::bytes::deserialize::<alloc::vec::Vec<u8>, _>(d).map(Helper)
            }
        }
        <Option<Helper> as serde::Deserialize>::deserialize(d).map(|opt| opt.map(|h| h.0.into()))
    }
}

// ── opt_enum: Option<EnumValue<E>> with unknown-value → None ─────────────────

/// Serde with-module for `Option<EnumValue<E>>` optional enum fields (proto2).
///
/// When `ignore_unknown_enum_values` is active, unknown enum string values
/// produce `None` (field not set) instead of `Some(default)`. In default
/// mode unknown strings produce an error.
pub mod opt_enum {
    use serde::{Deserializer, Serializer};

    pub fn serialize<E: crate::Enumeration, S: Serializer>(
        value: &Option<crate::EnumValue<E>>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(v) => serde::Serialize::serialize(v, s),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, E: crate::Enumeration, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<crate::EnumValue<E>>, D::Error> {
        // First, deserialize the raw value. null → None immediately.
        let raw: Option<super::BufferedEnum> = serde::Deserialize::deserialize(d)?;
        let raw = match raw {
            Some(super::BufferedEnum(v)) => v,
            None => return Ok(None),
        };

        super::try_deserialize_enum::<crate::EnumValue<E>>(raw).map_err(serde::de::Error::custom)
    }
}

// ── NullableDeserializeSeed ───────────────────────────────────────────────────

/// `DeserializeSeed` that detects JSON null and returns `None` instead of
/// delegating to the inner seed. Used by generated oneof deserializers so
/// that `null` means "this variant is not set".
pub struct NullableDeserializeSeed<S>(pub S);

impl<'de, S> serde::de::DeserializeSeed<'de> for NullableDeserializeSeed<S>
where
    S: serde::de::DeserializeSeed<'de>,
{
    type Value = Option<S::Value>;

    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_option(NullableVisitor(self.0))
    }
}

struct NullableVisitor<S>(S);

impl<'de, S> serde::de::Visitor<'de> for NullableVisitor<S>
where
    S: serde::de::DeserializeSeed<'de>,
{
    type Value = Option<S::Value>;

    fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("a value or null")
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_some<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        self.0.deserialize(d).map(Some)
    }
}

// ── DefaultDeserializeSeed ───────────────────────────────────────────────────

/// `DeserializeSeed` that delegates to the type's standard `Deserialize` impl.
/// Pairs with `NullableDeserializeSeed` for oneof variants that don't
/// need a custom serde helper.
pub struct DefaultDeserializeSeed<T>(core::marker::PhantomData<T>);

impl<T> DefaultDeserializeSeed<T> {
    pub fn new() -> Self {
        Self(core::marker::PhantomData)
    }
}

impl<T> Default for DefaultDeserializeSeed<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<'de, T: serde::Deserialize<'de>> serde::de::DeserializeSeed<'de>
    for DefaultDeserializeSeed<T>
{
    type Value = T;
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<T, D::Error> {
        T::deserialize(d)
    }
}

// ── reading nested messages in place ─────────────────────────────────────────
//
// A nested message is read straight into the memory it ends up in. The
// functions that name its type by value are never inlined, so the stack frames
// that stay open while it is read have no room for it.
//
// Only generated code calls the public items here, so they are hidden from the
// documentation.

/// The key of a JSON object member, borrowed from the input where it can be.
#[doc(hidden)]
pub struct FieldName<'de>(alloc::borrow::Cow<'de, str>);

impl FieldName<'_> {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> serde::Deserialize<'de> for FieldName<'de> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = FieldName<'de>;
            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("a field name")
            }
            fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(FieldName(v.into()))
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                self.visit_string(v.into())
            }
            fn visit_string<E>(self, v: alloc::string::String) -> Result<Self::Value, E> {
                Ok(FieldName(v.into()))
            }
        }
        d.deserialize_str(V)
    }
}

/// Fail if the field `name` was `seen` before, and mark it as seen.
#[doc(hidden)]
pub fn check_duplicate<E: serde::de::Error>(seen: &mut bool, name: &'static str) -> Result<(), E> {
    if core::mem::replace(seen, true) {
        return Err(E::duplicate_field(name));
    }
    Ok(())
}

/// Read the next value of `$map` into `$place` with the function `$deserialize`.
#[doc(hidden)]
#[macro_export]
macro_rules! __next_value_into {
    ($map:ident, $place:expr, $ty:ty, $deserialize:path) => {{
        struct __BuffaSeed<'a>(&'a mut $ty);
        impl<'de> ::serde::de::DeserializeSeed<'de> for __BuffaSeed<'_> {
            type Value = ();
            fn deserialize<__D: ::serde::Deserializer<'de>>(
                self,
                d: __D,
            ) -> ::core::result::Result<(), __D::Error> {
                *self.0 = $deserialize(d)?;
                Ok(())
            }
        }
        $map.next_value_seed(__BuffaSeed(&mut $place))?
    }};
}

/// `DeserializeSeed` that reads the value into an existing one.
struct InPlaceSeed<'a, T>(&'a mut T);

impl<'de, T: serde::Deserialize<'de>> serde::de::DeserializeSeed<'de> for InPlaceSeed<'_, T> {
    type Value = ();

    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        T::deserialize_in_place(d, self.0)
    }
}

/// Read the next value of `map` into `place`.
#[doc(hidden)]
#[inline(never)]
pub fn next_value_into<'de, A, T>(map: &mut A, place: &mut T) -> Result<(), A::Error>
where
    A: serde::de::MapAccess<'de>,
    T: serde::Deserialize<'de>,
{
    map.next_value_seed(InPlaceSeed(place))
}

/// `DeserializeSeed` for a message behind the pointer `P`.
#[doc(hidden)]
pub struct BoxedMessageSeed<T, P>(core::marker::PhantomData<(T, P)>);

impl<T, P> BoxedMessageSeed<T, P> {
    pub fn new() -> Self {
        Self(core::marker::PhantomData)
    }
}

impl<T, P> Default for BoxedMessageSeed<T, P> {
    fn default() -> Self {
        Self::new()
    }
}

impl<'de, T, P> serde::de::DeserializeSeed<'de> for BoxedMessageSeed<T, P>
where
    T: Default + serde::Deserialize<'de>,
    P: crate::ProtoBox<T>,
{
    type Value = P;

    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<P, D::Error> {
        #[inline(never)]
        fn new_default<T: Default, P: crate::ProtoBox<T>>() -> P {
            P::new(T::default())
        }
        let _depth = crate::json::enter_recursion()?;
        let mut local = 0;
        crate::json::charge_element_memory(&mut local, P::HEAP_FOOTPRINT)?;
        let mut message: P = new_default();
        T::deserialize_in_place(d, &mut message)?;
        Ok(message)
    }
}

/// A message that is read into a `Box`, not on the stack.
pub(crate) struct BoxedMessage<T>(pub(crate) alloc::boxed::Box<T>);

impl<'de, T: Default + serde::Deserialize<'de>> serde::Deserialize<'de> for BoxedMessage<T> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        // Map storage and MessageField charge the retained representation.
        // This temporary box only keeps a large value off the caller's stack.
        #[inline(never)]
        fn allocate<T: Default>() -> alloc::boxed::Box<T> {
            alloc::boxed::Box::default()
        }
        let mut value = allocate::<T>();
        T::deserialize_in_place(d, &mut value)?;
        Ok(Self(value))
    }
}

/// Deserialize a repeated message field. JSON `null` is an empty list.
#[doc(hidden)]
pub fn repeated_message<'de, T, D>(d: D) -> Result<alloc::vec::Vec<T>, D::Error>
where
    T: Default + serde::Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    use alloc::vec::Vec;

    struct Push<'a, T>(&'a mut Vec<T>, &'a mut usize);
    impl<'de, T: Default + serde::Deserialize<'de>> serde::de::DeserializeSeed<'de> for Push<'_, T> {
        type Value = ();
        fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
            #[inline(never)]
            fn push_default<T: Default>(list: &mut Vec<T>) -> &mut T {
                let index = list.len();
                list.push(T::default());
                &mut list[index]
            }
            crate::json::charge_element_memory(self.1, core::mem::size_of::<T>().max(1))?;
            T::deserialize_in_place(d, push_default(self.0))
        }
    }

    struct V<T>(core::marker::PhantomData<T>);
    impl<'de, T: Default + serde::Deserialize<'de>> serde::de::Visitor<'de> for V<T> {
        type Value = Vec<T>;
        fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            f.write_str("an array or null")
        }
        fn visit_unit<E>(self) -> Result<Vec<T>, E> {
            Ok(Vec::new())
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<T>, A::Error> {
            let _depth = crate::json::enter_recursion()?;
            let mut list = Vec::new();
            let mut used = 0;
            while seq.next_element_seed(Push(&mut list, &mut used))?.is_some() {}
            Ok(list)
        }
    }
    // Ask explicitly for a sequence so tagged YAML takes the same path
    // as other repeated fields. NullableDeserializeSeed handles JSON null.
    impl<'de, T: Default + serde::Deserialize<'de>> serde::de::DeserializeSeed<'de> for V<T> {
        type Value = Vec<T>;
        fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
            d.deserialize_seq(self)
        }
    }
    serde::de::DeserializeSeed::deserialize(
        NullableDeserializeSeed(V::<T>(core::marker::PhantomData)),
        d,
    )
    .map(Option::unwrap_or_default)
}

// ── message_field_always_present ──────────────────────────────────────────────

/// Deserialize a `MessageField<T>` by always forwarding to `T::deserialize`,
/// including for JSON `null`.
///
/// Normally, `MessageField<T>::deserialize` delegates to `Option<T>`, which
/// maps `null` → `None` (field absent). For types like `google.protobuf.Value`
/// where `null` is a valid value (`NullValue`), this function ensures `null`
/// reaches `T::deserialize` and the field is set rather than absent.
pub fn message_field_always_present<'de, T, P, D>(
    d: D,
) -> Result<crate::MessageField<T, P>, D::Error>
where
    T: Default + serde::Deserialize<'de>,
    P: crate::ProtoBox<T>,
    D: serde::Deserializer<'de>,
{
    let _depth = crate::json::enter_recursion()?;
    if <P as crate::ProtoBox<T>>::HEAP_FOOTPRINT > 0 {
        let mut local = 0usize;
        crate::json::charge_element_memory(&mut local, <P as crate::ProtoBox<T>>::HEAP_FOOTPRINT)?;
    }
    T::deserialize(d).map(crate::MessageField::some)
}

// ── EnumProtoNameRef ──────────────────────────────────────────────────────────

/// Helper to serialize a `&E` by its proto name string.
///
/// Used by `repeated_closed_enum` and `map_closed_enum` serialize functions
/// where elements need proto JSON encoding (name string, not integer).
pub(crate) struct EnumProtoNameRef<'a, E: crate::Enumeration>(pub &'a E);

impl<E: crate::Enumeration> serde::Serialize for EnumProtoNameRef<'_, E> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.0.proto_name())
    }
}

// ── skip_if ───────────────────────────────────────────────────────────────────

/// Predicates for `#[serde(skip_serializing_if = "...")]` on implicit-presence
/// fields.
///
/// Proto3 JSON omits such a field at its protobuf default. Generated
/// `Serialize` impls attach these to the matching field types.
pub mod skip_if {
    pub fn is_zero_i32(v: &i32) -> bool {
        *v == 0
    }
    pub fn is_zero_i64(v: &i64) -> bool {
        *v == 0
    }
    pub fn is_zero_u32(v: &u32) -> bool {
        *v == 0
    }
    pub fn is_zero_u64(v: &u64) -> bool {
        *v == 0
    }
    pub fn is_false(v: &bool) -> bool {
        !*v
    }
    /// Returns `true` only for `+0.0` (all bits clear). Returns `false` for
    /// `-0.0` and NaN, so both are serialized. Differs from `*v == 0.0`, which
    /// is also `true` for `-0.0`.
    pub fn is_zero_f32(v: &f32) -> bool {
        v.to_bits() == 0
    }
    /// Returns `true` only for `+0.0` (all bits clear), and `false` for `-0.0`
    /// and NaN.
    pub fn is_zero_f64(v: &f64) -> bool {
        v.to_bits() == 0
    }
    pub fn is_empty_str(v: &str) -> bool {
        v.is_empty()
    }
    pub fn is_empty_bytes(v: &[u8]) -> bool {
        v.is_empty()
    }
    pub fn is_empty_vec<T>(v: &[T]) -> bool {
        v.is_empty()
    }
    /// Empty-check for a non-default map collection (`BTreeMap` or a custom
    /// map) via the [`MapStorage`](crate::map_codec::MapStorage) surface, so the
    /// `skip_serializing_if` predicate works regardless of the concrete map
    /// type. The default `HashMap` map fields keep `HashMap::is_empty`, so their
    /// generated output is unchanged.
    pub fn is_empty_map<C>(m: &C) -> bool
    where
        C: crate::map_codec::MapStorage,
    {
        m.storage_len() == 0
    }
    pub fn is_unset_message_field<T: Default, P: crate::ProtoBox<T>>(
        v: &crate::MessageField<T, P>,
    ) -> bool {
        v.is_unset()
    }
    pub fn is_default_enum_value<E: crate::Enumeration>(v: &crate::EnumValue<E>) -> bool {
        v.to_i32() == 0
    }
    pub fn is_default_closed_enum<E: crate::Enumeration>(v: &E) -> bool {
        v.to_i32() == 0
    }
}

// ── closed_enum: bare E with proto JSON handling ─────────────────────────────

/// Serde with-module for singular closed enum fields (bare `E`).
///
/// Accepts JSON `null` as `E::default()`, string via `from_proto_name`,
/// and integer via `from_i32`. When `ignore_unknown_enum_values` is active,
/// unknown string values produce `E::default()` instead of an error.
pub mod closed_enum {
    use serde::{Deserializer, Serializer};

    pub fn serialize<E: crate::Enumeration, S: Serializer>(
        value: &E,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        s.serialize_str(value.proto_name())
    }

    pub fn deserialize<'de, E: crate::Enumeration + Default, D: Deserializer<'de>>(
        d: D,
    ) -> Result<E, D::Error> {
        struct V<E>(core::marker::PhantomData<E>);
        impl<'de, E: crate::Enumeration + Default> serde::de::Visitor<'de> for V<E> {
            type Value = E;
            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("a protobuf enum name string, integer value, or null")
            }
            fn visit_unit<Err>(self) -> Result<E, Err> {
                Ok(E::default())
            }
            fn visit_i64<Err: serde::de::Error>(self, v: i64) -> Result<E, Err> {
                let v32 = i32::try_from(v).map_err(|_| {
                    serde::de::Error::custom(alloc::format!("enum value {} out of i32 range", v))
                })?;
                E::from_i32(v32).ok_or_else(|| {
                    serde::de::Error::custom(alloc::format!("unknown enum value {}", v32))
                })
            }
            fn visit_u64<Err: serde::de::Error>(self, v: u64) -> Result<E, Err> {
                let v32 = i32::try_from(v).map_err(|_| {
                    serde::de::Error::custom(alloc::format!("enum value {} out of i32 range", v))
                })?;
                E::from_i32(v32).ok_or_else(|| {
                    serde::de::Error::custom(alloc::format!("unknown enum value {}", v32))
                })
            }
            fn visit_str<Err: serde::de::Error>(self, v: &str) -> Result<E, Err> {
                match E::from_proto_name(v) {
                    Some(e) => Ok(e),
                    None => {
                        if crate::json::ignore_unknown_enum_values() {
                            return Ok(E::default());
                        }
                        Err(serde::de::Error::invalid_value(
                            serde::de::Unexpected::Str(v),
                            &"a known enum variant name",
                        ))
                    }
                }
            }
        }
        super::number::deserialize_any(d, V(core::marker::PhantomData))
    }
}

// ── opt_closed_enum: Option<E> with unknown-value handling ───────────────────

/// Serde with-module for `Option<E>` optional closed enum fields (proto2).
///
/// When `ignore_unknown_enum_values` is active, an unknown enum name, or a
/// number in `i32` range that the enum does not declare, produces `None`
/// (field not set) instead of an error.
pub mod opt_closed_enum {
    use serde::{Deserializer, Serializer};

    pub fn serialize<E: crate::Enumeration, S: Serializer>(
        value: &Option<E>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(v) => s.serialize_str(v.proto_name()),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, E: crate::Enumeration + Default, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<E>, D::Error> {
        let raw: Option<super::BufferedEnum> = serde::Deserialize::deserialize(d)?;
        let raw = match raw {
            Some(super::BufferedEnum(v)) => v,
            None => return Ok(None),
        };

        super::try_deserialize_closed_enum::<E>(&raw).map_err(serde::de::Error::custom)
    }
}

// ── repeated_closed_enum: Vec<E> with unknown-value filtering ────────────────

/// Serde with-module for `Vec<E>` repeated closed enum fields, or any
/// collection that is `From<Vec<E>>`.
///
/// When `ignore_unknown_enum_values` is active, an unknown enum name, or a
/// number in `i32` range that the enum does not declare, is silently
/// skipped.
/// JSON null deserializes to an empty vec, but null elements are rejected.
pub mod repeated_closed_enum {
    use alloc::vec::Vec;
    use serde::{Deserializer, Serializer};

    pub fn serialize<E: crate::Enumeration, S: Serializer>(
        value: &[E],
        s: S,
    ) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut seq = s.serialize_seq(Some(value.len()))?;
        for v in value {
            seq.serialize_element(&crate::json_helpers::EnumProtoNameRef(v))?;
        }
        seq.end()
    }

    pub fn deserialize<'de, E, C, D>(d: D) -> Result<C, D::Error>
    where
        E: crate::Enumeration + Default,
        C: From<Vec<E>>,
        D: Deserializer<'de>,
    {
        struct V<E>(core::marker::PhantomData<E>);
        impl<'de, E: crate::Enumeration + Default> serde::de::Visitor<'de> for V<E> {
            type Value = Vec<E>;

            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("a list of enum values or null")
            }

            fn visit_unit<Err>(self) -> Result<Vec<E>, Err> {
                Ok(Vec::new())
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Vec<E>, A::Error> {
                let _depth = crate::json::enter_recursion()?;
                let mut local_used = 0usize;
                let elem_size = core::mem::size_of::<E>().max(1);
                let mut out =
                    Vec::with_capacity(super::clamp_size_hint_for::<E>(seq.size_hint(), 0));
                while let Some(super::BufferedEnum(raw)) = seq.next_element()? {
                    match super::try_deserialize_closed_enum::<E>(&raw) {
                        Ok(Some(v)) => {
                            crate::json::charge_element_memory(&mut local_used, elem_size)?;
                            out.push(v);
                        }
                        Ok(None) => continue,
                        Err(e) => return Err(serde::de::Error::custom(e)),
                    }
                }
                Ok(out)
            }
        }
        super::number::deserialize_any(d, V::<E>(core::marker::PhantomData)).map(C::from)
    }
}

// ── map_closed_enum: HashMap<K, E> with unknown-value filtering ──────────────

/// Serde with-module for `HashMap<K, E>` map fields where the value is a
/// closed enum type.
///
/// When `ignore_unknown_enum_values` is active, map entries whose value is
/// an unknown enum name, or a number in `i32` range that the enum does not
/// declare, are silently dropped.
/// JSON null deserializes to an empty map, but null values are rejected.
pub mod map_closed_enum {
    use crate::map_codec::MapStorage;
    use serde::{Deserializer, Serializer};

    pub fn serialize<C, S>(value: &C, s: S) -> Result<S::Ok, S::Error>
    where
        C: MapStorage,
        C::Key: serde::Serialize,
        C::Value: crate::Enumeration,
        S: Serializer,
    {
        use serde::ser::SerializeMap;
        let mut map = s.serialize_map(Some(value.storage_len()))?;
        for (k, v) in value.storage_iter() {
            map.serialize_entry(k, &crate::json_helpers::EnumProtoNameRef(v))?;
        }
        map.end()
    }

    pub fn deserialize<'de, C, D>(d: D) -> Result<C, D::Error>
    where
        C: MapStorage + Default,
        C::Key: serde::Deserialize<'de>,
        C::Value: crate::Enumeration + Default,
        D: Deserializer<'de>,
    {
        struct V<C>(core::marker::PhantomData<C>);
        impl<'de, C> serde::de::Visitor<'de> for V<C>
        where
            C: MapStorage + Default,
            C::Key: serde::Deserialize<'de>,
            C::Value: crate::Enumeration + Default,
        {
            type Value = C;

            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("a map with enum values or null")
            }

            fn visit_unit<Err>(self) -> Result<Self::Value, Err> {
                Ok(C::default())
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let _depth = crate::json::enter_recursion()?;
                let mut local_used = 0usize;
                let entry_size = core::mem::size_of::<(C::Key, C::Value)>().max(1);
                let mut out = C::default();
                while let Some(key) = map.next_key::<C::Key>()? {
                    let super::BufferedEnum(raw) = map.next_value()?;
                    match super::try_deserialize_closed_enum::<C::Value>(&raw) {
                        Ok(Some(v)) => {
                            crate::json::charge_element_memory(&mut local_used, entry_size)?;
                            out.storage_insert(key, v);
                        }
                        Ok(None) => continue,
                        Err(e) => return Err(serde::de::Error::custom(e)),
                    }
                }
                Ok(out)
            }
        }
        super::number::deserialize_any(d, V::<C>(core::marker::PhantomData))
    }
}

// ── tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests;
