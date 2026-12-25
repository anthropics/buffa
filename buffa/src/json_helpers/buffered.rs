//! JSON values buffered with every object key read as data.
//!
//! Use this module wherever a `Deserialize` impl keeps untrusted input as a
//! [`serde_json::Value`] before it decodes it:
//!
//! - In a hand-written visitor, read a [`BufferedValue`], as in
//!   `let BufferedValue(value) = map.next_value()?;`. Read a
//!   [`BufferedObject`] when the input must be an object.
//! - On a field of a derived impl, name [`value`], [`opt_value`] or
//!   [`object`] in `#[serde(deserialize_with = "...")]`.
//!
//! The `Deserialize` impl of `Value` itself must not read untrusted input.
//! The same is true of the impls of types that hold a `Value`, such as
//! `Map<String, Value>` and `Vec<Value>`. When any crate in the build enables
//! the `raw_value` feature of `serde_json`, that impl reads an object whose
//! first key is `$serde_json::private::RawValue` as the JSON text in the
//! string under that key. The decoded value then differs from the one that a
//! filter, a log or a signature check sees in the request text. Each such
//! string is parsed with a new recursion limit, so nested strings build a
//! value deeper than `serde_json` allows in one parse.
//!
//! The types in this module build the same `Value` and read every object key
//! as data, at every depth. They set no depth limit of their own. The depth of
//! what they build is the depth that the deserializer allows, which is 128
//! for `serde_json` by default.
//!
//! `buffa` buffers through them where a proto3 JSON shape cannot be decoded in
//! one pass. A `google.protobuf.Any` names its type in `@type`, which can
//! follow the fields that it describes. An element of a repeated enum field
//! that is an unknown enum name is dropped, not rejected, when
//! [`ignore_unknown_enum_values`](crate::json::JsonParseOptions::ignore_unknown_enum_values)
//! is set.
//!
//! # Fields of other types
//!
//! For a field that holds a `Value` in another container, write the function
//! for `deserialize_with` from the types:
//!
//! ```
//! use buffa::json_helpers::buffered::BufferedValue;
//! use serde::{Deserialize, Deserializer};
//! use serde_json::Value;
//!
//! fn values<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Value>, D::Error> {
//!     let buffered = Vec::<BufferedValue>::deserialize(deserializer)?;
//!     Ok(buffered.into_iter().map(Value::from).collect())
//! }
//!
//! #[derive(Deserialize)]
//! struct Batch {
//!     #[serde(deserialize_with = "values")]
//!     items: Vec<Value>,
//! }
//!
//! let text = r#"{"items": [{"$serde_json::private::RawValue": "[1, 2]"}]}"#;
//! let batch: Batch = serde_json::from_str(text)?;
//! assert_eq!(batch.items[0]["$serde_json::private::RawValue"], "[1, 2]");
//! # Ok::<(), serde_json::Error>(())
//! ```
//!
//! # The `arbitrary_precision` feature of `serde_json`
//!
//! In a build with that feature, a number that has a fraction or an exponent,
//! or a whole number outside the `i64` and `u64` ranges, reaches a visitor as
//! an object with the key `$serde_json::private::Number`. The types in this
//! module read that object as a number and keep its text, as `Value` does.
//!
//! The JSON text `{"$serde_json::private::Number": "1"}` reaches a visitor in
//! the same form, so in such a build it is the number `1`, here and in
//! `Value`. In a build without the feature it is an object.

use alloc::string::String;
use alloc::vec::Vec;
use core::cell::Cell;
use core::fmt;

use serde::de::{Deserialize, DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};

use super::number::{classify, Object};

/// A [`serde_json::Value`], deserialized with every object key read as data.
///
/// The wrapper selects the `Deserialize` impl and carries no invariant: any
/// `Value` can be wrapped. It accepts the input that `Value` accepts, and
/// builds the same `Value`, except that an object with the key
/// `$serde_json::private::RawValue` stays an object. The
/// [module documentation](self) explains why.
///
/// # Examples
///
/// ```
/// use buffa::json_helpers::buffered::BufferedValue;
///
/// let text = r#"{"$serde_json::private::RawValue": "[1, 2]"}"#;
/// let BufferedValue(value) = serde_json::from_str(text)?;
/// assert_eq!(value["$serde_json::private::RawValue"], "[1, 2]");
/// # Ok::<(), serde_json::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct BufferedValue(pub Value);

/// A JSON object, deserialized with every key read as data at every depth.
///
/// Use it instead of [`BufferedValue`] when the input must be a JSON object,
/// such as a payload whose fields are looked up by name. From `serde_json`,
/// only a JSON object is accepted (so `null` is an error); non-object tokens
/// are rejected without echoing the input value, and an absent YAML document
/// (`visit_none`) deserializes as an empty map.
#[derive(Clone, Debug, PartialEq)]
pub struct BufferedObject(pub Map<String, Value>);

impl From<BufferedValue> for Value {
    fn from(BufferedValue(value): BufferedValue) -> Self {
        value
    }
}

impl From<BufferedObject> for Map<String, Value> {
    fn from(BufferedObject(object): BufferedObject) -> Self {
        object
    }
}

/// Deserializes a [`serde_json::Value`] as [`BufferedValue`] does.
///
/// Name it in `#[serde(deserialize_with = "...")]` on a field of type `Value`.
/// The result differs from what `Value`'s own impl builds in the case that
/// [`BufferedValue`] describes.
///
/// # Errors
///
/// Returns an error if `deserializer` fails, for example when `serde_json`
/// finds input nested past its recursion limit. Returns an error if
/// `deserializer` produces a value that a `Value` cannot hold, such as bytes.
///
/// # Examples
///
/// ```
/// #[derive(serde::Deserialize)]
/// struct Event {
///     #[serde(deserialize_with = "buffa::json_helpers::buffered::value")]
///     payload: serde_json::Value,
/// }
///
/// let text = r#"{"payload": {"$serde_json::private::RawValue": "[1, 2]"}}"#;
/// let event: Event = serde_json::from_str(text)?;
/// assert_eq!(event.payload["$serde_json::private::RawValue"], "[1, 2]");
/// # Ok::<(), serde_json::Error>(())
/// ```
pub fn value<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Value, D::Error> {
    BufferedValue::deserialize(deserializer).map(Value::from)
}

/// Deserializes an `Option<serde_json::Value>` as [`BufferedValue`] does.
///
/// JSON `null` deserializes to `None`, and so does a missing field when the
/// field has `#[serde(default)]`. Without `default`, serde rejects input that
/// omits a field with `deserialize_with`.
///
/// # Errors
///
/// Returns the errors that [`value`] returns.
///
/// # Examples
///
/// ```
/// #[derive(serde::Deserialize)]
/// struct Event {
///     #[serde(default, deserialize_with = "buffa::json_helpers::buffered::opt_value")]
///     payload: Option<serde_json::Value>,
/// }
///
/// let event: Event = serde_json::from_str("{}")?;
/// assert_eq!(event.payload, None);
/// # Ok::<(), serde_json::Error>(())
/// ```
pub fn opt_value<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    DeserializeSeed::deserialize(
        super::NullableDeserializeSeed(super::DefaultDeserializeSeed::<BufferedValue>::new()),
        deserializer,
    )
    .map(|value| value.map(Value::from))
}

/// Deserializes a `serde_json::Map<String, Value>` as [`BufferedObject`] does.
///
/// Name it in `#[serde(deserialize_with = "...")]` on a field of type
/// `Map<String, Value>`, including a field with `#[serde(flatten)]` that
/// collects the keys that no other field names.
///
/// # Errors
///
/// Returns the errors that [`value`] returns. Returns an error if the input
/// is not an object.
pub fn object<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Map<String, Value>, D::Error> {
    BufferedObject::deserialize(deserializer).map(Map::from)
}

impl<'de> Deserialize<'de> for BufferedValue {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(ValueVisitor).map(Self)
    }
}

impl<'de> Deserialize<'de> for BufferedObject {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let map = if d.is_human_readable() {
            super::number::deserialize_any(d, ObjectVisitor)?
        } else {
            d.deserialize_map(ObjectVisitor)?
        };
        Ok(Self(map))
    }
}

/// Deserializes a JSON object as [`object`] does, additionally rejecting
/// duplicate `"@type"` keys and `serde_json`'s synthetic
/// `$serde_json::private::Number` token.
#[doc(hidden)]
pub fn object_unique<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Map<String, Value>, D::Error> {
    let visitor = UniqueObjectVisitor;
    if deserializer.is_human_readable() {
        deserializer.deserialize_any(visitor)
    } else {
        deserializer.deserialize_map(visitor)
    }
}

/// Deserializes a JSON object as [`charged_object`] does, additionally
/// rejecting duplicate `"@type"` keys and `serde_json`'s synthetic
/// `$serde_json::private::Number` token.
#[doc(hidden)]
pub fn charged_object_unique<'de, D: Deserializer<'de>>(
    deserializer: D,
    remaining: &Cell<usize>,
    per_member: usize,
    per_element: usize,
    limit_msg: &'static str,
) -> Result<Map<String, Value>, D::Error> {
    let visitor = ChargingUniqueObjectVisitor(Budget {
        remaining,
        per_member,
        per_element,
        limit_msg,
    });
    if deserializer.is_human_readable() {
        deserializer.deserialize_any(visitor)
    } else {
        deserializer.deserialize_map(visitor)
    }
}

// A synthetic number is a single-entry object. In a real Any, the same
// spelling may name a payload field, even when it precedes @type.
fn finish_any_object<E: Error>(out: Map<String, Value>) -> Result<Map<String, Value>, E> {
    if out.len() == 1 && out.contains_key(super::SERDE_JSON_NUMBER_KEY) {
        return Err(E::invalid_type(
            serde::de::Unexpected::Other("number"),
            &"a map",
        ));
    }
    Ok(out)
}

fn read_unique_object<'de, A: MapAccess<'de>>(mut map: A) -> Result<Map<String, Value>, A::Error> {
    let mut out = Map::new();
    while let Some(key) = map.next_key_seed(super::StringKeySeed)? {
        if key == "@type" && out.contains_key("@type") {
            return Err(Error::custom("duplicate key in JSON object"));
        }
        let BufferedValue(value) = map.next_value()?;
        out.insert(key, value);
    }
    finish_any_object(out)
}

struct UniqueObjectVisitor;

impl<'de> Visitor<'de> for UniqueObjectVisitor {
    type Value = Map<String, Value>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a map")
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(Map::new())
    }

    fn visit_enum<A: serde::de::EnumAccess<'de>>(self, tagged: A) -> Result<Self::Value, A::Error> {
        super::deserialize_tagged(self, tagged)
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        read_unique_object(map)
    }

    crate::__buffa_reject_other_json_kinds!(bool, i64, u64, i128, u128, f64, str, bytes, unit, seq);
}

fn read_charging_unique_object<'de, A: MapAccess<'de>>(
    mut map: A,
    budget: Budget<'_>,
) -> Result<Map<String, Value>, A::Error> {
    let mut out = Map::new();
    while let Some(key) = map.next_key_seed(super::StringKeySeed)? {
        if key == "@type" && out.contains_key("@type") {
            return Err(Error::custom("duplicate key in JSON object"));
        }
        let value = map.next_value_seed(ChargingValue(budget))?;
        budget.charge(budget.per_member)?;
        out.insert(key, value);
    }
    finish_any_object(out)
}

struct ChargingUniqueObjectVisitor<'a>(Budget<'a>);

impl<'de> Visitor<'de> for ChargingUniqueObjectVisitor<'_> {
    type Value = Map<String, Value>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a map")
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(Map::new())
    }

    fn visit_enum<A: serde::de::EnumAccess<'de>>(self, tagged: A) -> Result<Self::Value, A::Error> {
        super::deserialize_tagged(self, tagged)
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        read_charging_unique_object(map, self.0)
    }

    crate::__buffa_reject_other_json_kinds!(bool, i64, u64, i128, u128, f64, str, bytes, unit, seq);
}

fn read_object<'de, A: MapAccess<'de>>(mut map: A) -> Result<Map<String, Value>, A::Error> {
    let mut out = Map::new();
    while let Some(key) = map.next_key_seed(super::StringKeySeed)? {
        let BufferedValue(value) = map.next_value()?;
        out.insert(key, value);
    }
    Ok(out)
}

/// A [`serde_json::Value`] read where an enum value is expected.
///
/// An array or object is an error before its contents are read, because
/// buffering them can take many times their size in memory.
pub(super) struct BufferedEnum(pub(super) Value);

impl<'de> Deserialize<'de> for BufferedEnum {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(EnumVisitor).map(Self)
    }
}

struct EnumVisitor;

impl<'de> Visitor<'de> for EnumVisitor {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a protobuf enum name string or integer value")
    }

    // Each scalar method forwards to `ValueVisitor`. There is no `visit_seq`
    // or `visit_map`, so an array or object is an invalid type.
    fn visit_bool<E: Error>(self, v: bool) -> Result<Value, E> {
        ValueVisitor.visit_bool(v)
    }
    fn visit_i64<E: Error>(self, v: i64) -> Result<Value, E> {
        ValueVisitor.visit_i64(v)
    }
    fn visit_i128<E: Error>(self, v: i128) -> Result<Value, E> {
        ValueVisitor.visit_i128(v)
    }
    fn visit_u64<E: Error>(self, v: u64) -> Result<Value, E> {
        ValueVisitor.visit_u64(v)
    }
    fn visit_u128<E: Error>(self, v: u128) -> Result<Value, E> {
        ValueVisitor.visit_u128(v)
    }
    fn visit_f64<E: Error>(self, v: f64) -> Result<Value, E> {
        ValueVisitor.visit_f64(v)
    }
    fn visit_str<E: Error>(self, v: &str) -> Result<Value, E> {
        ValueVisitor.visit_str(v)
    }
    fn visit_string<E: Error>(self, v: String) -> Result<Value, E> {
        ValueVisitor.visit_string(v)
    }
    fn visit_none<E: Error>(self) -> Result<Value, E> {
        ValueVisitor.visit_none()
    }
    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        d.deserialize_any(self)
    }
    fn visit_unit<E: Error>(self) -> Result<Value, E> {
        ValueVisitor.visit_unit()
    }
}

struct ObjectVisitor;

impl<'de> Visitor<'de> for ObjectVisitor {
    type Value = Map<String, Value>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a map")
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(Map::new())
    }

    fn visit_enum<A: serde::de::EnumAccess<'de>>(self, tagged: A) -> Result<Self::Value, A::Error> {
        super::deserialize_tagged(self, tagged)
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        read_object(map)
    }

    crate::__buffa_reject_other_json_kinds!(bool, i64, u64, i128, u128, f64, str, bytes, unit, seq);
}

struct ValueVisitor;

impl<'de> Visitor<'de> for ValueVisitor {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any valid JSON value")
    }

    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(Value::Number(v.into()))
    }

    fn visit_i128<E: Error>(self, v: i128) -> Result<Value, E> {
        if let Ok(n) = i64::try_from(v) {
            return Ok(Value::Number(n.into()));
        }
        if let Ok(n) = u64::try_from(v) {
            return Ok(Value::Number(n.into()));
        }
        Number::deserialize(serde::de::value::I128Deserializer::<E>::new(v))
            .map(Value::Number)
            .map_err(|_| E::invalid_type(serde::de::Unexpected::Other("integer"), &self))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(Value::Number(v.into()))
    }

    fn visit_u128<E: Error>(self, v: u128) -> Result<Value, E> {
        if let Ok(n) = u64::try_from(v) {
            return Ok(Value::Number(n.into()));
        }
        Number::deserialize(serde::de::value::U128Deserializer::<E>::new(v))
            .map(Value::Number)
            .map_err(|_| E::invalid_type(serde::de::Unexpected::Other("integer"), &self))
    }

    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        // A non-finite float has no JSON form; `serde_json` buffers it as
        // `null`, and so does this.
        Ok(Number::from_f64(v).map_or(Value::Null, Value::Number))
    }

    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(Value::String(String::from(v)))
    }

    fn visit_string<E>(self, v: String) -> Result<Value, E> {
        Ok(Value::String(v))
    }

    fn visit_none<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        BufferedValue::deserialize(d).map(|BufferedValue(v)| v)
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut out = Vec::new();
        while let Some(BufferedValue(element)) = seq.next_element()? {
            out.push(element);
        }
        Ok(Value::Array(out))
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Value, A::Error> {
        match classify(map)? {
            Object::Number(number) => Ok(Value::Number(number)),
            Object::Map(entries) => read_object(entries).map(Value::Object),
        }
    }

    fn visit_enum<A: serde::de::EnumAccess<'de>>(self, tagged: A) -> Result<Value, A::Error> {
        super::deserialize_tagged(self, tagged)
    }

    crate::__buffa_reject_other_json_kinds!(bytes);
}

/// Buffers a JSON object as [`object`] does, and charges `remaining` for what
/// it buffers.
///
/// At every depth, each object member subtracts `per_member` from `remaining`
/// after it is read, and each array element subtracts `per_element`. A member
/// whose name repeats an earlier one is charged again. A charge larger than
/// `remaining` fails with `D::Error::custom(limit_msg)` and leaves `remaining`
/// unchanged. The input after that value is not read, and what is buffered
/// and not yet charged is at most one value for each level of nesting.
///
/// The function only subtracts. A caller that later drops the buffer reads
/// `remaining` before and after the call, and adds the difference back
/// itself.
///
/// `buffa-descriptor`'s reflective JSON parser calls this function to charge
/// the buffer of a `google.protobuf.Any` payload to its element-memory limit.
/// Like [`wkt`](super::wkt), it is not a supported entry point.
#[doc(hidden)]
pub fn charged_object<'de, D: Deserializer<'de>>(
    deserializer: D,
    remaining: &Cell<usize>,
    per_member: usize,
    per_element: usize,
    limit_msg: &'static str,
) -> Result<Map<String, Value>, D::Error> {
    let visitor = ChargingObjectVisitor(Budget {
        remaining,
        per_member,
        per_element,
        limit_msg,
    });
    if deserializer.is_human_readable() {
        super::number::deserialize_any(deserializer, visitor)
    } else {
        deserializer.deserialize_map(visitor)
    }
}

/// What [`charged_object`] charges: `per_member` bytes of `remaining` for
/// each admitted object member and `per_element` for each admitted array
/// element, and an error with the text `limit_msg` for a charge larger than
/// `remaining`.
#[derive(Clone, Copy)]
struct Budget<'a> {
    remaining: &'a Cell<usize>,
    per_member: usize,
    per_element: usize,
    limit_msg: &'static str,
}

impl Budget<'_> {
    fn charge<E: Error>(&self, bytes: usize) -> Result<(), E> {
        let left = self.remaining.get();
        if bytes > left {
            return Err(E::custom(self.limit_msg));
        }
        self.remaining.set(left - bytes);
        Ok(())
    }
}

/// Buffers a value as [`BufferedValue`] does, charging the budget for each
/// array element and object member inside it.
#[derive(Clone, Copy)]
struct ChargingValue<'a>(Budget<'a>);

impl<'de> DeserializeSeed<'de> for ChargingValue<'_> {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        d.deserialize_any(ChargingValueVisitor(self.0))
    }
}

/// Reads an object, charging `budget` for each member and buffering each
/// value through [`ChargingValue`], so that nested values charge the same
/// budget.
///
/// A member is charged after its value is read. The value's own contents were
/// charged as they were built.
fn read_charging_object<'de, A: MapAccess<'de>>(
    mut map: A,
    budget: Budget<'_>,
) -> Result<Map<String, Value>, A::Error> {
    let mut out = Map::new();
    while let Some(key) = map.next_key_seed(super::StringKeySeed)? {
        let value = map.next_value_seed(ChargingValue(budget))?;
        budget.charge(budget.per_member)?;
        out.insert(key, value);
    }
    Ok(out)
}

struct ChargingObjectVisitor<'a>(Budget<'a>);

impl<'de> Visitor<'de> for ChargingObjectVisitor<'_> {
    type Value = Map<String, Value>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a map")
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(Map::new())
    }

    fn visit_enum<A: serde::de::EnumAccess<'de>>(self, tagged: A) -> Result<Self::Value, A::Error> {
        super::deserialize_tagged(self, tagged)
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        read_charging_object(map, self.0)
    }

    crate::__buffa_reject_other_json_kinds!(bool, i64, u64, i128, u128, f64, str, bytes, unit, seq);
}

struct ChargingValueVisitor<'a>(Budget<'a>);

impl<'de> Visitor<'de> for ChargingValueVisitor<'_> {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any valid JSON value")
    }

    // A scalar has no children, and the container that admits it charges it.
    // Each scalar method forwards to `ValueVisitor`, so the two build the
    // same value for NaN and for wide integers.
    fn visit_bool<E: Error>(self, v: bool) -> Result<Value, E> {
        ValueVisitor.visit_bool(v)
    }
    fn visit_i64<E: Error>(self, v: i64) -> Result<Value, E> {
        ValueVisitor.visit_i64(v)
    }
    fn visit_i128<E: Error>(self, v: i128) -> Result<Value, E> {
        ValueVisitor.visit_i128(v)
    }
    fn visit_u64<E: Error>(self, v: u64) -> Result<Value, E> {
        ValueVisitor.visit_u64(v)
    }
    fn visit_u128<E: Error>(self, v: u128) -> Result<Value, E> {
        ValueVisitor.visit_u128(v)
    }
    fn visit_f64<E: Error>(self, v: f64) -> Result<Value, E> {
        ValueVisitor.visit_f64(v)
    }
    fn visit_str<E: Error>(self, v: &str) -> Result<Value, E> {
        ValueVisitor.visit_str(v)
    }
    fn visit_string<E: Error>(self, v: String) -> Result<Value, E> {
        ValueVisitor.visit_string(v)
    }
    fn visit_none<E: Error>(self) -> Result<Value, E> {
        ValueVisitor.visit_none()
    }
    fn visit_unit<E: Error>(self) -> Result<Value, E> {
        ValueVisitor.visit_unit()
    }

    // The values inside a container go through the charging seed, so the
    // whole subtree draws on the one budget.
    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        ChargingValue(self.0).deserialize(d)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let budget = self.0;
        let mut out = Vec::new();
        while let Some(element) = seq.next_element_seed(ChargingValue(budget))? {
            budget.charge(budget.per_element)?;
            out.push(element);
        }
        Ok(Value::Array(out))
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Value, A::Error> {
        match classify(map)? {
            Object::Number(number) => Ok(Value::Number(number)),
            Object::Map(entries) => read_charging_object(entries, self.0).map(Value::Object),
        }
    }

    fn visit_enum<A: serde::de::EnumAccess<'de>>(self, tagged: A) -> Result<Value, A::Error> {
        super::deserialize_tagged(self, tagged)
    }

    crate::__buffa_reject_other_json_kinds!(bytes);
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;
    use alloc::string::ToString;
    use serde_json::json;

    const RAW_VALUE_KEY: &str = "$serde_json::private::RawValue";

    fn buffer(text: &str) -> serde_json::Result<Value> {
        serde_json::from_str(text).map(|BufferedValue(v)| v)
    }

    fn depth(v: &Value) -> usize {
        match v {
            Value::Array(a) => 1 + a.iter().map(depth).max().unwrap_or(0),
            Value::Object(o) => 1 + o.values().map(depth).max().unwrap_or(0),
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => 0,
        }
    }

    /// `levels` objects with the private key, each inside `arrays` arrays and
    /// holding the next level as a JSON string.
    fn nested_raw_values(levels: usize, arrays: usize) -> alloc::string::String {
        let mut inner = "0".to_string();
        for _ in 0..levels {
            let object = json!({ RAW_VALUE_KEY: inner }).to_string();
            inner = format!("{}{object}{}", "[".repeat(arrays), "]".repeat(arrays));
        }
        inner
    }

    /// The tests of the private key also pass against `serde_json::Value`'s
    /// own `Deserialize` impl unless `serde_json` has `raw_value` on. It is a
    /// dev-dependency feature of this crate, so a test build always has it.
    #[test]
    fn the_test_build_has_serde_json_raw_value_enabled() {
        let text = json!({ RAW_VALUE_KEY: "[1]" }).to_string();
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value, json!([1]));
    }

    #[test]
    fn ordinary_json_buffers_as_serde_json_does() {
        for text in [
            "null",
            "true",
            "0",
            "-1",
            "18446744073709551615",
            "-9223372036854775808",
            "1.5",
            "1e400",
            r#""a\"é\n""#,
            "[]",
            "{}",
            r#"[1, [2, [3, {"a": [null]}]], "x"]"#,
            r#"{"a": 1, "b": {"c": [true, false]}, "a": 2}"#,
            r#"{"$serde_json::private::Number": "1"}"#,
        ] {
            let expected = serde_json::from_str::<Value>(text).map_err(|e| e.to_string());
            let got = buffer(text).map_err(|e| e.to_string());
            assert_eq!(got, expected, "{text}");
        }
    }

    #[test]
    fn the_raw_value_key_is_data_in_json_text() {
        let text = json!({ RAW_VALUE_KEY: "[1]" }).to_string();
        let mut expected = Map::new();
        expected.insert(RAW_VALUE_KEY.to_string(), Value::String("[1]".to_string()));
        assert_eq!(buffer(&text).unwrap(), Value::Object(expected.clone()));

        let in_list = format!("[{text}]");
        assert_eq!(
            buffer(&in_list).unwrap(),
            Value::Array(alloc::vec![Value::Object(expected.clone())])
        );

        let BufferedObject(object) = serde_json::from_str(&format!(r#"{{"f": {text}}}"#)).unwrap();
        assert_eq!(object["f"], Value::Object(expected));
    }

    #[test]
    fn the_raw_value_key_is_data_in_a_value_that_is_already_built() {
        // A payload buffered once is decoded again from the `Value`, where
        // `serde_json`'s own impl would parse the string.
        let built = json!({ "f": [{ RAW_VALUE_KEY: "[1]" }] });
        let BufferedValue(again) = BufferedValue::deserialize(built.clone()).unwrap();
        assert_eq!(again, built);
        let BufferedObject(object) = BufferedObject::deserialize(built.clone()).unwrap();
        assert_eq!(Value::Object(object), built);
    }

    #[test]
    fn nested_raw_value_strings_do_not_add_depth() {
        // Parsed as JSON, this is 3 * 121 levels deep. As data it is 120
        // arrays around one object.
        let text = nested_raw_values(3, 120);
        let value = buffer(&text).unwrap();
        assert_eq!(depth(&value), 121);

        let too_deep = nested_raw_values(1, 128);
        let err = buffer(&too_deep).unwrap_err();
        assert!(err.to_string().contains("recursion limit"), "{err}");
    }

    #[test]
    fn an_object_buffer_accepts_what_a_serde_json_map_accepts() {
        for text in ["{}", r#"{"a": [1]}"#] {
            let expected = serde_json::from_str::<Map<String, Value>>(text).unwrap();
            let BufferedObject(got) = serde_json::from_str(text).unwrap();
            assert_eq!(got, expected, "{text}");

            let built: Value = serde_json::from_str(text).unwrap();
            let expected = Map::<String, Value>::deserialize(built.clone()).unwrap();
            let BufferedObject(got) = BufferedObject::deserialize(built).unwrap();
            assert_eq!(got, expected, "{text}");
        }
        for (text, secret) in [
            ("null", None),
            ("[]", None),
            ("123456789", Some("123456789")),
            (r#""secret-value""#, Some("secret-value")),
            ("true", Some("true")),
        ] {
            assert!(serde_json::from_str::<Map<String, Value>>(text).is_err());
            let err = serde_json::from_str::<BufferedObject>(text)
                .unwrap_err()
                .to_string();
            if let Some(secret) = secret {
                assert!(
                    !err.contains(secret),
                    "error for {text} echoed value: {err}"
                );
            }

            let built: Value = serde_json::from_str(text).unwrap();
            assert!(Map::<String, Value>::deserialize(built.clone()).is_err());
            let err = BufferedObject::deserialize(built).unwrap_err().to_string();
            if let Some(secret) = secret {
                assert!(
                    !err.contains(secret),
                    "error for {text} echoed value: {err}"
                );
            }
        }
    }

    #[test]
    fn the_field_functions_read_the_raw_value_key_as_data() {
        #[derive(Debug, serde::Deserialize)]
        struct Fields {
            #[serde(deserialize_with = "value")]
            required: Value,
            #[serde(default, deserialize_with = "opt_value")]
            optional: Option<Value>,
            #[serde(deserialize_with = "object")]
            named: Map<String, Value>,
            #[serde(flatten, deserialize_with = "object")]
            rest: Map<String, Value>,
        }

        let hidden = json!({ RAW_VALUE_KEY: "[1]" });
        let built = json!({
            "required": hidden,
            "optional": hidden,
            "named": { "a": hidden },
            "other": hidden,
        });
        let from_text: Fields = serde_json::from_str(&built.to_string()).unwrap();
        let from_value: Fields = serde_json::from_value(built).unwrap();
        for fields in [from_text, from_value] {
            assert_eq!(fields.required, hidden);
            assert_eq!(fields.optional, Some(hidden.clone()));
            assert_eq!(fields.named["a"], hidden);
            assert_eq!(fields.rest["other"], hidden);
        }

        for text in [
            r#"{"required": 1, "named": {}}"#,
            r#"{"required": 1, "named": {}, "optional": null}"#,
        ] {
            let fields: Fields = serde_json::from_str(text).unwrap();
            assert_eq!(fields.optional, None, "{text}");
        }
        let err = serde_json::from_str::<Fields>(r#"{"required": 1, "named": null}"#).unwrap_err();
        assert!(err.to_string().contains("expected a map"), "{err}");
    }

    #[test]
    fn a_field_with_a_field_function_and_no_default_is_required() {
        #[derive(Debug, serde::Deserialize)]
        struct Fields {
            #[serde(deserialize_with = "opt_value")]
            #[allow(dead_code)]
            optional: Option<Value>,
        }

        let err = serde_json::from_str::<Fields>("{}").unwrap_err();
        assert!(
            err.to_string().contains("missing field `optional`"),
            "{err}"
        );
    }

    #[test]
    fn a_buffer_converts_into_what_it_holds() {
        let built = json!({ "a": [1] });
        let buffered = BufferedValue::deserialize(built.clone()).unwrap();
        assert_eq!(buffered, BufferedValue(built.clone()));
        assert_eq!(Value::from(buffered), built);

        let object = BufferedObject::deserialize(built.clone()).unwrap();
        assert_eq!(Value::Object(object.into()), built);
    }

    #[test]
    fn a_float_with_no_json_form_buffers_as_null() {
        use serde::de::value::{Error, F64Deserializer};
        for v in [f64::NAN, f64::INFINITY] {
            let BufferedValue(value) =
                BufferedValue::deserialize(F64Deserializer::<Error>::new(v)).unwrap();
            assert_eq!(value, Value::Null);
        }
    }

    #[test]
    fn wide_integers_buffer_as_serde_json_does() {
        use serde::de::value::{Error, I128Deserializer, U128Deserializer};
        let small = BufferedValue::deserialize(I128Deserializer::<Error>::new(-5)).unwrap();
        assert_eq!(small.0, json!(-5));
        let small = BufferedValue::deserialize(U128Deserializer::<Error>::new(5)).unwrap();
        assert_eq!(small.0, json!(5));
        let wide = U128Deserializer::<Error>::new(u128::MAX);
        assert_eq!(
            BufferedValue::deserialize(wide).map(|v| v.0).ok(),
            Value::deserialize(U128Deserializer::<Error>::new(u128::MAX)).ok(),
        );
    }

    const CHARGED_OUT: &str = "charged out";

    /// Buffers `text` through [`ChargingValue`] at `per_member` bytes for each
    /// object member and `per_element` for each array element, and returns
    /// the result with the bytes left of `limit`.
    fn charge_at(
        text: &str,
        per_member: usize,
        per_element: usize,
        limit: usize,
    ) -> (serde_json::Result<Value>, usize) {
        let remaining = Cell::new(limit);
        let budget = Budget {
            remaining: &remaining,
            per_member,
            per_element,
            limit_msg: CHARGED_OUT,
        };
        let result =
            ChargingValue(budget).deserialize(&mut serde_json::Deserializer::from_str(text));
        (result, remaining.get())
    }

    /// [`charge_at`] with one rate, `per_value`, for members and elements.
    fn charge(text: &str, per_value: usize, limit: usize) -> (serde_json::Result<Value>, usize) {
        charge_at(text, per_value, per_value, limit)
    }

    #[test]
    fn a_charging_buffer_builds_what_a_plain_buffer_does() {
        for text in [
            "null",
            "true",
            "-1",
            "1.5",
            r#""x""#,
            "[1,[2,[3,{}]]]",
            r#"{"a":1,"b":{"c":[true,false]},"a":2}"#,
            r#"{"$serde_json::private::RawValue":"[1]"}"#,
            r#"{"$serde_json::private::Number":"1"}"#,
        ] {
            let got = charge(text, 1, usize::MAX).0.map_err(|e| e.to_string());
            let expected = serde_json::from_str::<BufferedValue>(text)
                .map(|BufferedValue(v)| v)
                .map_err(|e| e.to_string());
            assert_eq!(got, expected, "{text}");
        }
    }

    #[test]
    fn a_charging_buffer_reads_the_raw_value_key_as_data() {
        let text = json!({ RAW_VALUE_KEY: "[1]" }).to_string();
        let value = charge(&text, 1, usize::MAX).0.unwrap();
        assert_eq!(value[RAW_VALUE_KEY], Value::String("[1]".to_string()));
    }

    /// Four values are admitted: the members `a` and `b`, and the two
    /// elements of `b`'s array. Scalars at the top level cost nothing.
    #[test]
    fn each_array_element_and_object_member_is_charged_once() {
        let text = r#"{"a":1,"b":[1,2]}"#;
        let (value, left) = charge(text, 1, 10);
        assert_eq!(value.unwrap(), json!({"a":1,"b":[1,2]}));
        assert_eq!(left, 6);

        // Each charge is `per_value` bytes.
        assert_eq!(charge(text, 64, 1000).1, 1000 - 4 * 64);

        assert_eq!(charge("7", 1, 0).0.unwrap(), json!(7));
        assert_eq!(charge("[]", 1, 0).0.unwrap(), json!([]));
        assert_eq!(charge("{}", 1, 0).0.unwrap(), json!({}));
    }

    /// A member and an element are charged at their own rates, at every
    /// depth.
    #[test]
    fn members_and_elements_are_charged_at_their_own_rates() {
        // Three members (`a`, `b`, `c`) and four elements: three in `a`'s
        // array and one in `c`'s.
        let text = r#"{"a":[1,{"b":2,"c":[3]},4]}"#;
        let (value, left) = charge_at(text, 100, 1, 1000);
        assert_eq!(value.unwrap(), json!({"a":[1,{"b":2,"c":[3]},4]}));
        assert_eq!(left, 1000 - (3 * 100 + 4));

        // One byte short of the last member's charge.
        let (result, _) = charge_at(text, 100, 1, 303);
        let err = result.unwrap_err();
        assert!(err.to_string().starts_with(CHARGED_OUT), "{err}");
    }

    #[test]
    fn a_charge_larger_than_what_is_left_fails_and_leaves_the_rest() {
        let text = r#"{"a":1,"b":[1,2]}"#;
        // Three values fit in 7 bytes at 2 bytes each. The fourth is refused,
        // and the odd byte stays.
        let (result, left) = charge(text, 2, 7);
        let err = result.unwrap_err();
        assert!(err.to_string().starts_with(CHARGED_OUT), "{err}");
        assert_eq!(left, 1);

        // The exact fit is accepted.
        let (result, left) = charge(text, 2, 8);
        assert!(result.is_ok());
        assert_eq!(left, 0);
    }

    /// The failed charge ends the parse where it happens. The text after it is
    /// not valid JSON, and the error is the budget's.
    #[test]
    fn a_failed_charge_stops_before_the_rest_of_the_input_is_read() {
        let (result, left) = charge("[1,2,!", 1, 1);
        let err = result.unwrap_err();
        assert!(err.to_string().starts_with(CHARGED_OUT), "{err}");
        assert_eq!(left, 0);

        let (result, _) = charge(r#"{"a":[1,2],"b":!"#, 1, 2);
        let err = result.unwrap_err();
        assert!(err.to_string().starts_with(CHARGED_OUT), "{err}");
    }

    /// The object buffer charges its own members too, and it reads a `Value`
    /// that is already built as it reads JSON text. A nested `Any` payload
    /// reaches it in that form.
    #[test]
    fn an_object_buffer_charges_from_text_and_from_a_built_value() {
        let text = r#"{"a":{"b":[1,2,3]},"c":null}"#;
        let expected = json!({"a":{"b":[1,2,3]},"c":null});

        // The members `a`, `b` and `c` at 10 bytes each, and three elements
        // at 1 byte each.
        let remaining = Cell::new(33);
        let from_text = charged_object(
            &mut serde_json::Deserializer::from_str(text),
            &remaining,
            10,
            1,
            CHARGED_OUT,
        )
        .unwrap();
        assert_eq!(Value::Object(from_text), expected);
        assert_eq!(remaining.get(), 0);

        let remaining = Cell::new(33);
        let from_value = charged_object(expected.clone(), &remaining, 10, 1, CHARGED_OUT).unwrap();
        assert_eq!(Value::Object(from_value), expected);
        assert_eq!(remaining.get(), 0);

        let remaining = Cell::new(32);
        let err = charged_object(expected, &remaining, 10, 1, CHARGED_OUT).unwrap_err();
        assert!(err.to_string().starts_with(CHARGED_OUT), "{err}");
    }

    #[test]
    fn a_charged_object_buffer_accepts_what_a_plain_one_accepts() {
        let remaining = Cell::new(usize::MAX);
        for text in ["{}", r#"{"a": [1]}"#, "null", "[]", "1", r#""x""#, "true"] {
            let expected =
                object(&mut serde_json::Deserializer::from_str(text)).map_err(|e| e.to_string());
            let got = charged_object(
                &mut serde_json::Deserializer::from_str(text),
                &remaining,
                1,
                1,
                CHARGED_OUT,
            )
            .map_err(|e| e.to_string());
            assert_eq!(got, expected, "{text}");

            // The same input as a `Value` that is already built.
            let built: Value = serde_json::from_str(text).unwrap();
            let expected = object(built.clone()).map_err(|e| e.to_string());
            let got =
                charged_object(built, &remaining, 1, 1, CHARGED_OUT).map_err(|e| e.to_string());
            assert_eq!(got, expected, "{text}");
        }
    }
}
