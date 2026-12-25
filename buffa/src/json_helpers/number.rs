//! JSON numbers in a build with `serde_json`'s `arbitrary_precision` feature.
//!
//! With that feature, `serde_json` keeps the text of a number that is not an
//! integer in the `i64` or `u64` range, and hands it to a visitor through
//! `visit_map`, as an object with the one key `$serde_json::private::Number` and
//! the text as the value. Any crate in the build can enable the feature, so
//! `buffa` cannot see it at compile time.
//!
//! [`deserialize_any`] puts an adapter around a visitor, so that the visitor
//! gets the same calls in every build: a number reaches `visit_u64`,
//! `visit_i64` or `visit_f64`, and an object reaches `visit_map`. Use it in
//! place of `Deserializer::deserialize_any` wherever the input can be a number.
//!
//! In a build without the feature, an object with that key is an ordinary
//! object. In a build with it, `serde_json` reads that object as a number, and
//! so does this module.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;
use core::sync::atomic::{AtomicU8, Ordering};

use serde::de::{
    DeserializeSeed, Deserializer, EnumAccess, Error, IntoDeserializer, MapAccess, SeqAccess,
    Visitor,
};
use serde_json::Number;

/// The key under which `serde_json` hands over the text of a number.
const KEY: &str = "$serde_json::private::Number";

/// Returns whether `serde_json` hands numbers to a visitor as objects, which
/// it does when any crate in the build enables `arbitrary_precision`.
#[inline]
fn numbers_are_objects() -> bool {
    const UNKNOWN: u8 = 0;
    const NO: u8 = 1;
    const YES: u8 = 2;
    // The answer is fixed for a build, so threads that race store the same
    // value, and no other memory depends on it.
    static ANSWER: AtomicU8 = AtomicU8::new(UNKNOWN);

    match ANSWER.load(Ordering::Relaxed) {
        UNKNOWN => {
            let yes = numbers_keep_their_text();
            ANSWER.store(if yes { YES } else { NO }, Ordering::Relaxed);
            yes
        }
        answer => answer == YES,
    }
}

#[cold]
fn numbers_keep_their_text() -> bool {
    let number = "1.00".parse::<Number>();
    number.is_ok_and(|number| number.to_string() == "1.00")
}

/// What a deserializer passed to `visit_map`.
pub(super) enum Object<A> {
    /// A number, with the text that it had in the input.
    Number(Number),
    /// An object, with every entry still to be read.
    Map(Entries<A>),
}

// The marker can come from ordinary untrusted JSON. Let the parser
// propagate syntax and I/O errors, but never echo an invalid scalar.
struct NumberText;

#[derive(Debug, thiserror::Error)]
enum NumberErrorReason {
    #[error("expected JSON number text")]
    InvalidText,
}

impl<'de> DeserializeSeed<'de> for NumberText {
    type Value = Number;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Number, D::Error> {
        d.deserialize_any(self)
    }
}

macro_rules! reject_number_payload {
    ($($method:ident($ty:ty)),+ $(,)?) => {$(
        fn $method<E: Error>(self, _: $ty) -> Result<Number, E> {
            Err(E::custom(NumberErrorReason::InvalidText))
        }
    )+};
}

impl<'de> Visitor<'de> for NumberText {
    type Value = Number;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JSON number text")
    }

    fn visit_str<E: Error>(self, text: &str) -> Result<Number, E> {
        text.parse()
            .map_err(|_| E::custom(NumberErrorReason::InvalidText))
    }

    reject_number_payload!(
        visit_i64(i64),
        visit_u64(u64),
        visit_i128(i128),
        visit_u128(u128),
        visit_f64(f64),
        visit_bool(bool),
        visit_bytes(&[u8]),
    );
}

/// Tells a number from an object.
#[inline]
pub(super) fn classify<'de, A: MapAccess<'de>>(mut map: A) -> Result<Object<A>, A::Error> {
    if !numbers_are_objects() {
        return Ok(Object::Map(Entries { first: None, map }));
    }
    match map.next_key::<String>()? {
        Some(key) if key == KEY => map.next_value_seed(NumberText).map(Object::Number),
        first => Ok(Object::Map(Entries {
            first: Some(first),
            map,
        })),
    }
}

/// The entries of an object whose first key [`classify`] may have read.
pub(super) struct Entries<A> {
    /// The answer to the first `next_key` call, if it is already known.
    first: Option<Option<String>>,
    map: A,
}

impl<'de, A: MapAccess<'de>> MapAccess<'de> for Entries<A> {
    type Error = A::Error;

    #[inline]
    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, A::Error> {
        match self.first.take() {
            Some(first) => first
                .map(|key| seed.deserialize(FirstKey(key, core::marker::PhantomData)))
                .transpose(),
            None => self.map.next_key_seed(seed),
        }
    }

    #[inline]
    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, A::Error> {
        self.map.next_value_seed(seed)
    }

    fn size_hint(&self) -> Option<usize> {
        let read = usize::from(matches!(self.first, Some(Some(_))));
        self.map.size_hint()?.checked_add(read)
    }
}

/// Deserializes a key that is already read, as `serde_json` does: a map with
/// integer or `bool` keys has them in quotes.
struct FirstKey<E>(String, core::marker::PhantomData<E>);

macro_rules! deserialize_quoted {
    ($($method:ident => $visit:ident($ty:ty),)*) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, E> {
            match self.0.parse::<$ty>() {
                // `parse` accepts `+1` and `01`, which are not JSON numbers.
                Ok(key) if key.to_string() == self.0 => visitor.$visit(key),
                _ => visitor.visit_string(self.0),
            }
        }
    )*};
}

impl<'de, E: Error> Deserializer<'de> for FirstKey<E> {
    type Error = E;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, E> {
        visitor.visit_string(self.0)
    }

    deserialize_quoted! {
        deserialize_bool => visit_bool(bool),
        deserialize_i8 => visit_i8(i8),
        deserialize_i16 => visit_i16(i16),
        deserialize_i32 => visit_i32(i32),
        deserialize_i64 => visit_i64(i64),
        deserialize_u8 => visit_u8(u8),
        deserialize_u16 => visit_u16(u16),
        deserialize_u32 => visit_u32(u32),
        deserialize_u64 => visit_u64(u64),
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, E> {
        visitor.visit_some(self)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, E> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, E> {
        self.0
            .into_deserializer()
            .deserialize_enum(name, variants, visitor)
    }

    serde::forward_to_deserialize_any! {
        i128 u128 f32 f64 char str string bytes byte_buf unit unit_struct seq
        tuple tuple_struct map struct identifier ignored_any
    }
}

/// Deserializes any JSON value into `visitor`, which gets a number through
/// `visit_u64`, `visit_i64` or `visit_f64` in every build.
///
/// The [module documentation](self) explains why it is needed.
///
/// `buffa-types` and `buffa-descriptor` call this function. Like
/// [`wkt`](super::wkt), it is not a supported entry point.
///
/// # Errors
///
/// Returns the errors of `deserializer` and `visitor`. Returns an error for a
/// number outside the `f64` range, as `serde_json` does without the feature.
#[inline]
pub fn deserialize_any<'de, D: Deserializer<'de>, V: Visitor<'de>>(
    deserializer: D,
    visitor: V,
) -> Result<V::Value, D::Error> {
    deserializer.deserialize_any(NumberVisitor::<_, false>(visitor))
}

/// Preserve the integer kind for enum visitors. They report an out-of-range
/// integer differently from a fractional value, even when it exceeds 64 bits.
///
/// # Errors
///
/// Returns the errors of the deserializer and enum visitor.
#[doc(hidden)]
pub fn deserialize_enum_number<'de, D: Deserializer<'de>, V: Visitor<'de>>(
    deserializer: D,
    visitor: V,
) -> Result<V::Value, D::Error> {
    deserializer.deserialize_any(NumberVisitor::<_, true>(visitor))
}

/// Forwards every call to the visitor inside it, except that a number which
/// arrives as an object goes to a number method.
struct NumberVisitor<V, const ENUM: bool>(V);

macro_rules! forward {
    ($($method:ident($ty:ty),)*) => {$(
        #[inline]
        fn $method<E: Error>(self, v: $ty) -> Result<V::Value, E> {
            self.0.$method(v)
        }
    )*};
}

impl<'de, V: Visitor<'de>, const ENUM: bool> Visitor<'de> for NumberVisitor<V, ENUM> {
    type Value = V::Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.expecting(f)
    }

    // The other integer methods and `visit_char` default to these.
    forward! {
        visit_bool(bool),
        visit_i64(i64),
        visit_u64(u64),
        visit_f32(f32),
        visit_f64(f64),
        visit_str(&str),
        visit_borrowed_str(&'de str),
        visit_string(String),
        visit_bytes(&[u8]),
        visit_borrowed_bytes(&'de [u8]),
        visit_byte_buf(Vec<u8>),
    }

    // With the feature, an integer outside the `i64` and `u64` ranges that was
    // buffered in a `serde_json::Value` arrives here. Without it, `serde_json`
    // has already parsed that integer as an `f64`.
    fn visit_i128<E: Error>(self, v: i128) -> Result<V::Value, E> {
        if !ENUM && numbers_are_objects() {
            self.0.visit_f64(v as f64)
        } else {
            self.0.visit_i128(v)
        }
    }

    fn visit_u128<E: Error>(self, v: u128) -> Result<V::Value, E> {
        if !ENUM && numbers_are_objects() {
            self.0.visit_f64(v as f64)
        } else {
            self.0.visit_u128(v)
        }
    }

    fn visit_none<E: Error>(self) -> Result<V::Value, E> {
        self.0.visit_none()
    }

    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<V::Value, D::Error> {
        self.0.visit_some(d)
    }

    fn visit_unit<E: Error>(self) -> Result<V::Value, E> {
        self.0.visit_unit()
    }

    fn visit_newtype_struct<D: Deserializer<'de>>(self, d: D) -> Result<V::Value, D::Error> {
        self.0.visit_newtype_struct(d)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<V::Value, A::Error> {
        self.0.visit_seq(seq)
    }

    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<V::Value, A::Error> {
        self.0.visit_enum(data)
    }

    #[inline]
    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<V::Value, A::Error> {
        if !numbers_are_objects() {
            // Nothing is read ahead, so a build without the feature decodes an
            // object exactly as it would without this adapter.
            return self.0.visit_map(map);
        }
        let number = match classify(map)? {
            Object::Map(entries) => return self.0.visit_map(entries),
            Object::Number(number) => number,
        };
        if ENUM {
            if let Some(v) = number.as_u128() {
                return self.0.visit_u128(v);
            }
            if let Some(v) = number.as_i128() {
                return self.0.visit_i128(v);
            }
        }
        if let Some(v) = number.as_u64() {
            self.0.visit_u64(v)
        } else if let Some(v) = number.as_i64() {
            self.0.visit_i64(v)
        } else if let Some(v) = number.as_f64() {
            self.0.visit_f64(v)
        } else {
            Err(A::Error::custom("number out of range"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json_helpers::buffered::BufferedValue;
    use crate::json_helpers::{double, float, int64, map_enum, proto_map, proto_str_key_map};
    use crate::EnumValue;
    use alloc::collections::BTreeMap;
    use alloc::format;
    use serde::de::DeserializeOwned;
    use serde::Deserialize;

    // Each test must pass both with and without `serde_json`'s
    // `arbitrary_precision` feature: `task test-arbitrary-precision` runs them
    // with it.

    macro_rules! with_module {
        ($($name:ident($ty:ty) = $path:literal,)*) => {$(
            #[derive(Debug, PartialEq, Deserialize)]
            struct $name(#[serde(deserialize_with = $path)] $ty);
        )*};
    }
    with_module! {
        Double(f64) = "double::deserialize",
        Float(f32) = "float::deserialize",
        Int64(i64) = "int64::deserialize",
        Doubles(BTreeMap<String, f64>) = "proto_map::deserialize",
        DoublesByInt(BTreeMap<i32, f64>) = "proto_map::deserialize",
        DoublesByName(BTreeMap<Name, f64>) = "proto_str_key_map::deserialize",
        EnumsByInt(BTreeMap<i32, EnumValue<Color>>) = "map_enum::deserialize",
        EnumsByUint(BTreeMap<u64, EnumValue<Color>>) = "map_enum::deserialize",
        EnumsByBool(BTreeMap<bool, EnumValue<Color>>) = "map_enum::deserialize",
        Labels(BTreeMap<String, String>) = "crate::json_helpers::string_key_map::deserialize",
    }

    #[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
    struct Name(String);

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    enum Color {
        Red,
        Green,
    }

    impl crate::Enumeration for Color {
        fn from_i32(v: i32) -> Option<Self> {
            [Self::Red, Self::Green]
                .into_iter()
                .find(|c| c.to_i32() == v)
        }
        fn to_i32(&self) -> i32 {
            *self as i32
        }
        fn proto_name(&self) -> &'static str {
            match self {
                Self::Red => "RED",
                Self::Green => "GREEN",
            }
        }
        fn from_proto_name(name: &str) -> Option<Self> {
            [Self::Red, Self::Green]
                .into_iter()
                .find(|c| c.proto_name() == name)
        }
    }

    /// Decodes `text` directly and through a buffered value, as the payload of
    /// an `Any` is decoded, and returns the result that both have.
    fn decode<T: DeserializeOwned + PartialEq + fmt::Debug>(text: &str) -> Option<T> {
        let direct = serde_json::from_str::<T>(text).ok();
        let buffered = serde_json::from_str::<BufferedValue>(text)
            .and_then(|BufferedValue(value)| serde_json::from_value::<T>(value))
            .ok();
        assert_eq!(direct, buffered, "{text}");
        direct
    }

    #[test]
    fn numeric_fields_accept_every_form_of_a_number() {
        for (text, expected) in [
            ("1.5", 1.5),
            ("-2.5e-3", -0.0025),
            ("1e3", 1000.0),
            ("7", 7.0),
            ("18446744073709551616", 18446744073709551616.0),
            ("-9223372036854775809", -9223372036854775809.0),
            ("123456789012345678901234567890", 1.2345678901234568e29),
        ] {
            assert_eq!(decode(text), Some(Double(expected)), "{text}");
            assert_eq!(decode(text), Some(Float(expected as f32)), "{text}");
        }
        for (text, expected) in [("1.0", 1), ("1e3", 1000), ("-2.50e1", -25)] {
            assert_eq!(decode(text), Some(Int64(expected)), "{text}");
        }
    }

    #[test]
    fn numeric_fields_reject_a_number_that_does_not_fit() {
        assert_eq!(decode::<Double>("1e400"), None);
        assert_eq!(decode::<Float>("3.5e38"), None);
        for text in ["1.5", "1e-1", "18446744073709551616", "1e19"] {
            assert_eq!(decode::<Int64>(text), None, "{text}");
        }
    }

    #[test]
    fn a_number_is_not_a_map() {
        // The text of the number must not become the value of an entry.
        assert_eq!(decode::<Doubles>("1.5"), None);
        assert_eq!(decode::<Labels>("1.5"), None);
        assert_eq!(decode::<Labels>("18446744073709551616"), None);
        assert_eq!(decode::<EnumsByInt>("1.5"), None);
    }

    #[test]
    fn maps_keep_every_kind_of_key() {
        let doubles = [("a", 1.5), ("b", 2.0)].map(|(k, v)| (String::from(k), v));
        assert_eq!(decode(r#"{"a":1.5,"b":2}"#), Some(Doubles(doubles.into())));
        assert_eq!(decode("{}"), Some(Doubles(BTreeMap::new())));
        assert_eq!(
            decode(r#"{"-7":1.5,"8":2e0}"#),
            Some(DoublesByInt([(-7, 1.5), (8, 2.0)].into()))
        );
        assert_eq!(
            decode(r#"{"a":1.5}"#),
            Some(DoublesByName([(Name("a".into()), 1.5)].into()))
        );

        let green = EnumValue::Known(Color::Green);
        assert_eq!(
            decode(r#"{"-7":"GREEN","8":1}"#),
            Some(EnumsByInt([(-7, green), (8, green)].into()))
        );
        assert_eq!(
            decode(r#"{"18446744073709551615":"GREEN"}"#),
            Some(EnumsByUint([(u64::MAX, green)].into()))
        );
        assert_eq!(
            decode(r#"{"true":"GREEN","false":"RED"}"#),
            Some(EnumsByBool(
                [(true, green), (false, EnumValue::Known(Color::Red))].into()
            ))
        );
        for key in ["01", "+1", " 1", "1.5", "x"] {
            let text = format!(r#"{{"{key}":"GREEN"}}"#);
            assert_eq!(decode::<EnumsByInt>(&text), None, "{key}");
        }
    }

    #[test]
    fn numbers_survive_serde_flatten() {
        // `flatten` buffers in a type of serde's own, as the generated impl of
        // a message with extensions does.
        #[derive(Deserialize)]
        struct Outer {
            #[serde(flatten)]
            inner: Inner,
        }
        #[derive(Deserialize)]
        struct Inner {
            double: Double,
            value: BufferedValue,
        }
        let text = r#"{"double":1.5,"value":[2.5]}"#;
        let Outer { inner } = serde_json::from_str(text).unwrap();
        assert_eq!(inner.double, Double(1.5));
        assert_eq!(inner.value.0[0].as_f64(), Some(2.5));
    }

    #[test]
    fn a_buffered_number_keeps_the_text_that_serde_json_keeps() {
        for text in ["1.50", "0.12345678901234567890123", "1e400"] {
            let expected = serde_json::from_str::<serde_json::Value>(text).ok();
            let buffered = serde_json::from_str::<BufferedValue>(text).ok();
            assert_eq!(buffered.map(|value| value.0), expected, "{text}");
        }
    }

    #[test]
    fn the_number_key_is_a_number_only_where_serde_json_reads_it_as_one() {
        let text = format!(r#"{{"{KEY}":"1.5"}}"#);
        let is_number = serde_json::from_str::<serde_json::Value>(&text)
            .unwrap()
            .is_number();
        assert_eq!(numbers_are_objects(), is_number);
        assert_eq!(decode::<Double>(&text).is_some(), is_number);
        // Elsewhere it is a map entry like any other.
        assert_eq!(decode::<Doubles>(&text).is_none(), is_number);

        // The text under the key must be a JSON number, and the only entry.
        for value in [r#""NaN""#, r#""+1""#, r#""""#, "1.5", r#""1","b":2"#] {
            let text = format!(r#"{{"{KEY}":{value}}}"#);
            assert!(serde_json::from_str::<Double>(&text).is_err(), "{text}");
        }
    }
}
