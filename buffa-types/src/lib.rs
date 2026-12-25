//! Protobuf well-known types for buffa.
//!
//! This crate provides Rust types for Google's well-known `.proto` types:
//!
//! - [`google::protobuf::Timestamp`] — Unix timestamp with nanosecond precision
//! - [`google::protobuf::Duration`] — Signed duration with nanosecond precision
//! - [`google::protobuf::Any`] — Any value with an attached type URL
//! - [`google::protobuf::Struct`] / [`google::protobuf::Value`] / [`google::protobuf::ListValue`]
//!   — JSON-like dynamic values
//! - [`google::protobuf::FieldMask`] — Specifies a subset of fields referenced in a message
//! - [`google::protobuf::Empty`] — A generic empty message
//! - [`google::protobuf::Api`] / [`google::protobuf::Type`] / [`google::protobuf::Enum`] /
//!   [`google::protobuf::SourceContext`] — API and type descriptors used by googleapis
//!   (`api.proto`, `type.proto`, `source_context.proto`), with their parts
//!   [`google::protobuf::Method`], [`google::protobuf::Mixin`], [`google::protobuf::Field`],
//!   [`google::protobuf::EnumValue`], and [`google::protobuf::Option`]. That last one
//!   shadows the prelude `Option` in any module that glob-imports `google::protobuf::*`;
//!   it is not re-exported at the crate root.
//! - Wrapper types: [`google::protobuf::BoolValue`], [`google::protobuf::Int32Value`],
//!   [`google::protobuf::Int64Value`], [`google::protobuf::UInt32Value`],
//!   [`google::protobuf::UInt64Value`], [`google::protobuf::FloatValue`],
//!   [`google::protobuf::DoubleValue`], [`google::protobuf::StringValue`],
//!   [`google::protobuf::BytesValue`]
//!
//! # Usage
//!
//! ```rust,no_run
//! use buffa_types::google::protobuf::Timestamp;
//! use buffa::Message;
//!
//! let ts = Timestamp { seconds: 1_000_000_000, nanos: 0, ..Default::default() };
//! let bytes = ts.encode_to_vec();
//! let decoded = Timestamp::decode_from_slice(&bytes).unwrap();
//! assert_eq!(ts, decoded);
//! ```
//!
//! # Ergonomic helpers
//!
//! The crate adds conversions and helper methods to the generated types:
//!
//! - `Timestamp` ↔ [`std::time::SystemTime`](https://doc.rust-lang.org/std/time/struct.SystemTime.html) (requires `std` feature)
//! - `Duration` ↔ [`core::time::Duration`] (also available without `std`)
//! - `Timestamp` ↔ [`chrono::DateTime`](https://docs.rs/chrono/latest/chrono/struct.DateTime.html) (requires `chrono` feature; any time
//!   zone in, `Utc` out)
//! - `Duration` ↔ [`chrono::TimeDelta`](https://docs.rs/chrono/latest/chrono/struct.TimeDelta.html) (requires `chrono` feature)
//! - `Timestamp` ↔ [`jiff::Timestamp`](https://docs.rs/jiff/latest/jiff/struct.Timestamp.html) (requires `jiff` feature)
//! - `Duration` ↔ [`jiff::SignedDuration`](https://docs.rs/jiff/latest/jiff/struct.SignedDuration.html) (requires `jiff` feature)
//! - [`Any`] packing and unpacking: [`Any::pack_message`],
//!   [`Any::unpack_message`], [`Any::is_message`]
//! - [`FieldMask`] path helpers: [`FieldMask::covers`], [`FieldMask::is_subset_of`],
//!   [`FieldMask::overlaps`], [`FieldMask::normalize`], [`FieldMask::union`],
//!   [`FieldMask::intersection`]
//! - `Value` constructors: [`Value::null`](google::protobuf::Value::null), `From<f64>`, `From<String>`, `From<bool>`, etc.
//! - Collection impls: [`Struct`], [`ListValue`] and [`FieldMask`] each have
//!   `len`, `is_empty`, `iter`, `IntoIterator`, `FromIterator` and `Extend`.
//!   `FromIterator` and `Extend` take items that convert into the element:
//!   `Into<Value>` for [`ListValue`], `Into<String>` for [`FieldMask`], and
//!   `(K, V)` pairs with `K: Into<String>` and `V: Into<Value>` for
//!   [`Struct`].
//!   [`Struct`] iterates through [`StructIter`], [`StructIterMut`] and
//!   [`StructIntoIter`], in unspecified order.
//! - Wrapper type `From`/`Into` impls
//!
//! # Equality and hashing
//!
//! Every well-known type implements `PartialEq`. All but five also implement
//! `Eq` and `Hash`, so each of them can be a `HashMap` or `HashSet` key. The
//! five are `DoubleValue`, `FloatValue`, `Value`, `Struct` and `ListValue`,
//! which contain a floating-point value. `f32` and `f64` are `PartialEq` only,
//! because NaN differs from itself. `Value` holds an `f64` number, and
//! `Struct` and `ListValue` hold `Value` messages.
//!
//! `==` and `Hash` work field by field, and they include the unknown fields
//! that decoding preserved. So a message decoded from a peer that sent an
//! unknown field differs from one built in code with the same field values,
//! although `Debug` prints the two alike:
//!
//! ```rust
//! use buffa::Message;
//! use buffa_types::google::protobuf::Timestamp;
//!
//! let built = Timestamp::default();
//! // Field 99 is unknown to `Timestamp`.
//! let decoded = Timestamp::decode_from_slice(&[0x98, 0x06, 0x07]).unwrap();
//! assert_eq!(format!("{built:?}"), format!("{decoded:?}"));
//! assert_ne!(built, decoded);
//! ```
//!
//! Three types compare their fields as stored, which is stricter than what
//! the value means:
//!
//! - [`FieldMask`]: the order of the paths and repeated paths count. Call
//!   [`FieldMask::normalize`] on both masks first to compare them without
//!   regard to order, duplicates, and paths that another path covers.
//! - [`Any`]: `type_url` and the payload bytes are compared, and the payload
//!   is not decoded. Two encodings of one message differ.
//! - `Timestamp` and `Duration`: `seconds` and `nanos` are compared without
//!   normalizing. A value with `nanos` outside its valid range differs from
//!   the in-range value for the same instant or span.
//!
//! # Cargo features
//!
//! - **`std`** (default) — standard-library integration (`SystemTime`
//!   conversions, `std::error::Error`). Without it the crate is `no_std` + `alloc`.
//! - **`json`** — proto3 canonical JSON serde for the JSON-mappable WKTs
//!   (`Timestamp`, `Duration`, `Any`, `Struct`/`Value`/`ListValue`, `FieldMask`,
//!   `Empty`, wrappers). `Api`/`Type`/`Enum`/`SourceContext` and the messages
//!   they contain have no serde impls; a `json = true` message embedding one
//!   of them does not compile.
//! - **`arbitrary`** — `arbitrary::Arbitrary` derives for fuzzing. Enables
//!   `std`, which the generated derives and their map implementations require.
//! - **`chrono`** — `Timestamp` ↔ `chrono::DateTime` and `Duration` ↔
//!   `chrono::TimeDelta` conversions. `no_std`-compatible (`chrono` is pulled
//!   with `default-features = false`).
//! - **`jiff`** — `Timestamp` ↔ `jiff::Timestamp` and `Duration` ↔
//!   `jiff::SignedDuration` conversions. `no_std`-compatible (`jiff` is pulled
//!   with `default-features = false` + `alloc`).
//! - **`reflect`** — runtime reflection: the WKT view types implement
//!   `buffa_descriptor::reflect::ReflectMessage`, so a message that has a WKT
//!   field can reflect over it. This pulls a `buffa-descriptor` dependency and
//!   requires `std` (the embedded descriptor pool uses `std::sync::OnceLock`).
//!   If you reach for `&view as &dyn ReflectMessage` on a WKT view and the
//!   compiler says `ReflectMessage` is not implemented, enable this feature.

#![cfg_attr(not(feature = "std"), no_std)]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![deny(rustdoc::broken_intra_doc_links)]
extern crate alloc;

// Compiles the Rust example in the crate README as a doctest.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;

// Extension modules (ergonomic helpers — hand-written, not generated).
mod any_ext;
mod duration_ext;
mod empty_ext;
mod field_mask_ext;
mod timestamp_ext;
mod value_ext;
#[cfg(feature = "json")]
mod view_serde_ext;
mod wrapper_ext;

#[cfg(feature = "chrono")]
mod duration_chrono;
#[cfg(feature = "chrono")]
mod timestamp_chrono;

#[cfg(feature = "jiff")]
mod duration_jiff;
#[cfg(feature = "jiff")]
mod timestamp_jiff;

// Well-known type Rust structs — generated once by `gen_wkt_types`, checked
// into src/generated/. These protos are Google-owned and frozen; regeneration
// is only needed when buffa-codegen's output format changes. See the
// `task gen-wkt-types` target and the `check-generated-code` CI job.
//
// The checked-in approach means consumers of buffa-types need only the
// `buffa` runtime — NOT protoc, NOT buffa-build, NOT buffa-codegen.
//
// The allow attributes suppress lints that fire on generated code:
//   derivable_impls      — enum Default impls are explicit rather than derived
//   match_single_binding — empty messages generate a single-arm wildcard merge
#[allow(
    clippy::derivable_impls,
    clippy::match_single_binding,
    non_camel_case_types
)]
pub mod google {
    pub mod protobuf {
        include!("generated/google.protobuf.mod.rs");
    }
}

// Message WKTs use custom ProtoJSON serde implementations rather than the
// generated field representation. Implement the container bridge for them:
// the nine scalar wrappers are the elements/values of repeated and map fields
// (`proto_seq` / `proto_map`), and every other message WKT can be the value of
// a bytes-keyed map (`bytes_key_map`).
#[cfg(feature = "json")]
macro_rules! impl_wkt_proto_elem_json {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl buffa::json_helpers::ProtoElemJson for $ty {
                fn serialize_proto_json<S: serde::Serializer>(
                    value: &Self,
                    s: S,
                ) -> Result<S::Ok, S::Error> {
                    serde::Serialize::serialize(value, s)
                }

                fn deserialize_proto_json<'de, D: serde::Deserializer<'de>>(
                    d: D,
                ) -> Result<Self, D::Error> {
                    <Self as serde::Deserialize>::deserialize(d)
                }
            }
        )+
    };
}

#[cfg(feature = "json")]
impl_wkt_proto_elem_json!(
    google::protobuf::Any,
    google::protobuf::BoolValue,
    google::protobuf::BytesValue,
    google::protobuf::DoubleValue,
    google::protobuf::Duration,
    google::protobuf::Empty,
    google::protobuf::FieldMask,
    google::protobuf::FloatValue,
    google::protobuf::Int32Value,
    google::protobuf::Int64Value,
    google::protobuf::ListValue,
    google::protobuf::StringValue,
    google::protobuf::Struct,
    google::protobuf::Timestamp,
    google::protobuf::UInt32Value,
    google::protobuf::UInt64Value,
);

// `Value` is the one message WKT for which JSON `null` is a valid element
// value, rather than an absent container member.
#[cfg(feature = "json")]
impl buffa::json_helpers::ProtoElemJson for google::protobuf::Value {
    fn serialize_proto_json<S: serde::Serializer>(value: &Self, s: S) -> Result<S::Ok, S::Error> {
        serde::Serialize::serialize(value, s)
    }

    fn deserialize_proto_json<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        <Self as serde::Deserialize>::deserialize(d)
    }

    fn deserialize_proto_json_null<E: serde::de::Error>() -> Result<Self, E> {
        Ok(Self::null())
    }
}

// Convenience re-exports of the most commonly-used well-known types.
// Full paths (`google::protobuf::*`) remain available for disambiguation.
// Wrapper types (Int32Value, etc.) are NOT re-exported to avoid name
// collisions with similarly-named types in user code.
pub use google::protobuf::{
    Any, Duration, Empty, FieldMask, ListValue, NullValue, Struct, Timestamp, Value,
};

// Re-export error and iterator types from extension modules (these are
// hand-written types in private modules, so re-exporting is the only way to
// make them accessible).
pub use duration_ext::DurationError;
pub use timestamp_ext::TimestampError;
pub use value_ext::{StructIntoIter, StructIter, StructIterMut};

#[cfg(feature = "chrono")]
#[cfg_attr(docsrs, doc(cfg(feature = "chrono")))]
pub use duration_chrono::DurationChronoError;

#[cfg(feature = "jiff")]
#[cfg_attr(docsrs, doc(cfg(feature = "jiff")))]
pub use duration_jiff::DurationJiffError;

// Re-export the WKT registry function for `Any` JSON + text support.
pub use any_ext::register_wkt_types;

#[cfg(test)]
mod full_name_tests {
    use super::google::protobuf::*;
    use buffa::MessageName;

    // Regression test: the WKT FQNs are baked into Any type-URLs, JSON
    // serialization, and the type registry. Codegen must keep emitting them
    // verbatim — these strings are observable on the wire.
    #[test]
    fn well_known_types_full_names_match_proto() {
        assert_eq!(Timestamp::FULL_NAME, "google.protobuf.Timestamp");
        assert_eq!(Duration::FULL_NAME, "google.protobuf.Duration");
        assert_eq!(Any::FULL_NAME, "google.protobuf.Any");
        assert_eq!(Empty::FULL_NAME, "google.protobuf.Empty");
        assert_eq!(FieldMask::FULL_NAME, "google.protobuf.FieldMask");
        assert_eq!(Struct::FULL_NAME, "google.protobuf.Struct");
        assert_eq!(Value::FULL_NAME, "google.protobuf.Value");
        assert_eq!(ListValue::FULL_NAME, "google.protobuf.ListValue");
        assert_eq!(Api::FULL_NAME, "google.protobuf.Api");
        assert_eq!(Type::FULL_NAME, "google.protobuf.Type");
        assert_eq!(Enum::FULL_NAME, "google.protobuf.Enum");
        assert_eq!(EnumValue::FULL_NAME, "google.protobuf.EnumValue");
        assert_eq!(Field::FULL_NAME, "google.protobuf.Field");
        assert_eq!(Method::FULL_NAME, "google.protobuf.Method");
        assert_eq!(Mixin::FULL_NAME, "google.protobuf.Mixin");
        assert_eq!(SourceContext::FULL_NAME, "google.protobuf.SourceContext");
        assert_eq!(Option::FULL_NAME, "google.protobuf.Option");
    }
}
