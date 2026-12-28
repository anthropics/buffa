//! Conversion of a message to a [`serde_json::Value`] with short `float` text.
//!
//! A `Value` stores every fractional number as an `f64`, so
//! `serde_json::to_value` turns the `f32` `0.1` into `0.10000000149011612`.
//! [`to_value`] stores the `f64` that [`widen`] picks instead, so that the
//! `Value` prints `0.1`.

use core::fmt::Write;

use serde::ser::{self, Serialize, Serializer};

use crate::f32_digits::F32Digits;

/// Like `serde_json::to_value`, with each `f32` converted by [`widen`].
pub(crate) fn to_value<T: Serialize>(value: &T) -> serde_json::Result<serde_json::Value> {
    value.serialize(ShortFloats(serde_json::value::Serializer))
}

/// The `f64` nearest to the shortest digits of `v`, which prints with those
/// digits.
///
/// Two values, ±7.038531e-26, keep their exact `f64` value and its longer
/// digits. A reader that parses an `f64` and narrows it would take the short
/// digits to a neighbouring `f32`. The text encoder's `write_f32` does the
/// same.
pub(crate) fn widen(v: f32) -> f64 {
    let mut digits = F32Digits::new();
    // Exponent form keeps the text short for very large and small values.
    let written = write!(digits, "{v:e}").is_ok();
    digits
        .as_str()
        .filter(|_| written)
        .and_then(|digits| digits.parse::<f64>().ok())
        .filter(|&short| short as f32 == v)
        .unwrap_or(f64::from(v))
}

/// Wraps a serializer, or one of its compound states, and every value that
/// passes through it, so that nested `f32`s reach `serialize_f32` below.
struct ShortFloats<S>(S);

/// A value that serializes itself through [`ShortFloats`].
struct Wrapped<'a, T: ?Sized>(&'a T);

impl<T: Serialize + ?Sized> Serialize for Wrapped<'_, T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(ShortFloats(s))
    }
}

macro_rules! forward_scalars {
    ($($method:ident: $ty:ty),* $(,)?) => {$(
        fn $method(self, v: $ty) -> Result<S::Ok, S::Error> {
            self.0.$method(v)
        }
    )*};
}

impl<S: Serializer> Serializer for ShortFloats<S> {
    type Ok = S::Ok;
    type Error = S::Error;
    type SerializeSeq = ShortFloats<S::SerializeSeq>;
    type SerializeTuple = ShortFloats<S::SerializeTuple>;
    type SerializeTupleStruct = ShortFloats<S::SerializeTupleStruct>;
    type SerializeTupleVariant = ShortFloats<S::SerializeTupleVariant>;
    type SerializeMap = ShortFloats<S::SerializeMap>;
    type SerializeStruct = ShortFloats<S::SerializeStruct>;
    type SerializeStructVariant = ShortFloats<S::SerializeStructVariant>;

    fn serialize_f32(self, v: f32) -> Result<S::Ok, S::Error> {
        self.0.serialize_f64(widen(v))
    }

    forward_scalars! {
        serialize_bool: bool,
        serialize_i8: i8,
        serialize_i16: i16,
        serialize_i32: i32,
        serialize_i64: i64,
        serialize_i128: i128,
        serialize_u8: u8,
        serialize_u16: u16,
        serialize_u32: u32,
        serialize_u64: u64,
        serialize_u128: u128,
        serialize_f64: f64,
        serialize_char: char,
        serialize_str: &str,
        serialize_bytes: &[u8],
        serialize_unit_struct: &'static str,
    }

    fn serialize_none(self) -> Result<S::Ok, S::Error> {
        self.0.serialize_none()
    }

    fn serialize_some<T: Serialize + ?Sized>(self, v: &T) -> Result<S::Ok, S::Error> {
        self.0.serialize_some(&Wrapped(v))
    }

    fn serialize_unit(self) -> Result<S::Ok, S::Error> {
        self.0.serialize_unit()
    }

    fn serialize_unit_variant(
        self,
        name: &'static str,
        index: u32,
        variant: &'static str,
    ) -> Result<S::Ok, S::Error> {
        self.0.serialize_unit_variant(name, index, variant)
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        name: &'static str,
        v: &T,
    ) -> Result<S::Ok, S::Error> {
        self.0.serialize_newtype_struct(name, &Wrapped(v))
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        name: &'static str,
        index: u32,
        variant: &'static str,
        v: &T,
    ) -> Result<S::Ok, S::Error> {
        self.0
            .serialize_newtype_variant(name, index, variant, &Wrapped(v))
    }

    fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq, S::Error> {
        self.0.serialize_seq(len).map(ShortFloats)
    }

    fn serialize_tuple(self, len: usize) -> Result<Self::SerializeTuple, S::Error> {
        self.0.serialize_tuple(len).map(ShortFloats)
    }

    fn serialize_tuple_struct(
        self,
        name: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleStruct, S::Error> {
        self.0.serialize_tuple_struct(name, len).map(ShortFloats)
    }

    fn serialize_tuple_variant(
        self,
        name: &'static str,
        index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleVariant, S::Error> {
        self.0
            .serialize_tuple_variant(name, index, variant, len)
            .map(ShortFloats)
    }

    fn serialize_map(self, len: Option<usize>) -> Result<Self::SerializeMap, S::Error> {
        self.0.serialize_map(len).map(ShortFloats)
    }

    fn serialize_struct(
        self,
        name: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStruct, S::Error> {
        self.0.serialize_struct(name, len).map(ShortFloats)
    }

    fn serialize_struct_variant(
        self,
        name: &'static str,
        index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStructVariant, S::Error> {
        self.0
            .serialize_struct_variant(name, index, variant, len)
            .map(ShortFloats)
    }

    fn collect_str<T: core::fmt::Display + ?Sized>(self, v: &T) -> Result<S::Ok, S::Error> {
        self.0.collect_str(v)
    }

    fn is_human_readable(&self) -> bool {
        self.0.is_human_readable()
    }
}

macro_rules! forward_compound {
    ($($name:ident :: $method:ident ( $($key:ident: $key_ty:ty)? )),* $(,)?) => {$(
        impl<S: ser::$name> ser::$name for ShortFloats<S> {
            type Ok = S::Ok;
            type Error = S::Error;

            fn $method<T: Serialize + ?Sized>(
                &mut self,
                $($key: $key_ty,)?
                v: &T,
            ) -> Result<(), S::Error> {
                self.0.$method($($key,)? &Wrapped(v))
            }

            fn end(self) -> Result<S::Ok, S::Error> {
                self.0.end()
            }
        }
    )*};
}

forward_compound! {
    SerializeSeq::serialize_element(),
    SerializeTuple::serialize_element(),
    SerializeTupleStruct::serialize_field(),
    SerializeTupleVariant::serialize_field(),
    SerializeStruct::serialize_field(key: &'static str),
    SerializeStructVariant::serialize_field(key: &'static str),
}

impl<S: ser::SerializeMap> ser::SerializeMap for ShortFloats<S> {
    type Ok = S::Ok;
    type Error = S::Error;

    // Keys are not wrapped: a proto map key is never a `float`.
    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<(), S::Error> {
        self.0.serialize_key(key)
    }

    fn serialize_value<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), S::Error> {
        self.0.serialize_value(&Wrapped(v))
    }

    fn end(self) -> Result<S::Ok, S::Error> {
        self.0.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::collections::BTreeMap;
    use alloc::string::ToString;

    /// `#[derive(Serialize)]` reaches the seq, map, struct, tuple, option,
    /// newtype and enum-variant paths.
    #[derive(serde::Serialize)]
    enum Shape {
        Unit,
        New(f32),
        Tuple(f32, f64),
        Struct { v: Option<f32> },
    }

    #[derive(serde::Serialize)]
    struct Pair(f32, f32);

    #[derive(serde::Serialize)]
    struct All {
        float: f32,
        double: f64,
        list: [f32; 2],
        seq: alloc::vec::Vec<f32>,
        map: BTreeMap<i32, f32>,
        pair: Pair,
        shapes: [Shape; 4],
        number: serde_json::Value,
    }

    #[test]
    fn nested_f32_keeps_its_shortest_digits() {
        let all = All {
            float: 0.1,
            // Only an `f32` is shortened. A `double` can hold these digits.
            double: f64::from(0.1_f32),
            list: [1e-7, 0.5],
            seq: alloc::vec![3.3],
            map: BTreeMap::from([(-3, 0.2)]),
            pair: Pair(0.3, 16_777_216.0),
            shapes: [
                Shape::Unit,
                Shape::New(0.1),
                Shape::Tuple(0.1, 0.1),
                Shape::Struct { v: Some(0.1) },
            ],
            number: serde_json::json!(0.25),
        };
        assert_eq!(
            to_value(&all).unwrap(),
            serde_json::json!({
                "float": 0.1,
                "double": 0.10000000149011612,
                "list": [1e-7, 0.5],
                "seq": [3.3],
                "map": {"-3": 0.2},
                "pair": [0.3, 16777216.0],
                "shapes": ["Unit", {"New": 0.1}, {"Tuple": [0.1, 0.1]}, {"Struct": {"v": 0.1}}],
                "number": 0.25,
            })
        );
    }

    #[test]
    fn widen_reads_back_as_the_same_f32() {
        let edges = [0.0, f32::MIN_POSITIVE, f32::from_bits(1), f32::MAX];
        let spread = (0..0x7f80_0000).step_by(65_521).map(f32::from_bits);
        for v in edges.into_iter().chain(spread).flat_map(|v| [v, -v]) {
            let wide = widen(v);
            assert_eq!((wide as f32).to_bits(), v.to_bits(), "{v:e}");
            assert_eq!(wide.to_string(), v.to_string());
        }
    }

    #[test]
    fn widen_keeps_the_exact_value_where_a_narrowing_reader_would_miss() {
        for v in [f32::from_bits(0x15ae_43fd), -f32::from_bits(0x15ae_43fd)] {
            assert_eq!(widen(v), f64::from(v));
        }
    }

    /// `serde_json` passes a `RawValue`, and with `arbitrary_precision` a
    /// `Number`, through `serialize_struct` under a private name. The wrapper
    /// must hand both over unchanged. `task test-arbitrary-precision` runs
    /// this with that feature.
    #[test]
    fn serde_json_private_types_pass_through() {
        #[derive(serde::Serialize)]
        struct Holder {
            raw: alloc::boxed::Box<serde_json::value::RawValue>,
            number: serde_json::Number,
        }

        let holder = Holder {
            raw: serde_json::from_str(r#"{"a": [0.1, "b"]}"#).unwrap(),
            number: serde_json::from_str("1.00000000000000000001").unwrap(),
        };
        let value = to_value(&holder).unwrap();
        assert_eq!(value, serde_json::to_value(&holder).unwrap());
        assert_eq!(value["raw"], serde_json::json!({"a": [0.1, "b"]}));
        assert_eq!(value["number"], serde_json::Value::Number(holder.number));
    }
}
