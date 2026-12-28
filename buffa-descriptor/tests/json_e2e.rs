//! End-to-end tests for [`DynamicMessage`]'s descriptor-driven JSON codec.

#![cfg(all(feature = "reflect", feature = "json"))]

use std::sync::Arc;
use std::time::{Duration, Instant};

use buffa::encoding::{encode_varint, Tag, WireType};
use buffa_descriptor::generated::descriptor::descriptor_proto::ExtensionRange;
use buffa_descriptor::generated::descriptor::field_descriptor_proto::{Label, Type};
use buffa_descriptor::generated::descriptor::{
    DescriptorProto, FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet,
};
use buffa_descriptor::reflect::{DynamicMessage, MapKey, MapValue, ReflectMessageMut, Value};
use buffa_descriptor::DescriptorPool;

const FDS_BYTES: &[u8] = include_bytes!("protos/reflect_test.fds");

fn pool() -> Arc<DescriptorPool> {
    Arc::new(DescriptorPool::decode(FDS_BYTES).expect("pool builds from protoc FDS"))
}

/// Only `field_mut` and `field_by_number_mut` can store such a message. Binary
/// encoding omits it.
#[test]
fn json_message_of_another_type_or_pool_is_null() {
    let p = pool();
    let new = |p: &Arc<DescriptorPool>, name| {
        DynamicMessage::new(Arc::clone(p), p.message_index(name).unwrap())
    };
    let mut m = new(&p, "reflect.test.Containers");
    let nested = p.message_by_name("reflect.test.Containers").unwrap();
    let nested = nested.field_by_name("nested").unwrap();
    m.set(nested, Value::Message(new(&p, "reflect.test.Inner")));
    assert_eq!(m.to_json().unwrap(), r#"{"nested":{}}"#);
    for other in [
        new(&p, "reflect.test.Scalars"),
        new(&pool(), "reflect.test.Inner"),
    ] {
        *m.field_by_number_mut(nested.number()).unwrap() = Value::Message(other);
        assert_eq!(m.to_json().unwrap(), r#"{"nested":null}"#);
    }
}

#[test]
fn json_field_mask_round_trip_and_rejects_invalid_paths() {
    let p = pool();
    let idx = p.message_index("reflect.test.Scalars").unwrap();

    let wildcard_input = r#"{"fFieldMask":"*"}"#;
    let wildcard = DynamicMessage::from_json(Arc::clone(&p), idx, wildcard_input).unwrap();
    assert_eq!(wildcard.to_json().unwrap(), wildcard_input);

    let valid_input = r#"{"fFieldMask":"fooBar,foo.barBaz,Foo,foo.Bar"}"#;
    let valid = DynamicMessage::from_json(Arc::clone(&p), idx, valid_input).unwrap();
    assert_eq!(valid.to_json().unwrap(), valid_input);

    for input in [
        r#"{"fFieldMask":" "}"#,
        r#"{"fFieldMask":"foo, barBaz"}"#,
        r#"{"fFieldMask":"foo,bar-baz"}"#,
        r#"{"fFieldMask":"foo/bar"}"#,
        r#"{"fFieldMask":"3d"}"#,
        r#"{"fFieldMask":"foo,"}"#,
        r#"{"fFieldMask":".foo"}"#,
        r#"{"fFieldMask":"foo."}"#,
        r#"{"fFieldMask":"foo..bar"}"#,
    ] {
        assert!(
            DynamicMessage::from_json(Arc::clone(&p), idx, input).is_err(),
            "JSON {input} must be rejected"
        );
    }

    let field_mask_idx = p.message_index("google.protobuf.FieldMask").unwrap();
    let field_mask_md = p.message_by_name("google.protobuf.FieldMask").unwrap();
    let scalars_md = p.message_by_name("reflect.test.Scalars").unwrap();
    for path in [
        " ", "foo bar", "foo-bar", "foo/bar", "3d", "", ".foo", "foo.", "foo..bar",
    ] {
        let mut mask = DynamicMessage::new(Arc::clone(&p), field_mask_idx);
        mask.set(
            field_mask_md.field(1).unwrap(),
            Value::List(vec![Value::String(path.into())]),
        );
        let mut msg = DynamicMessage::new(Arc::clone(&p), idx);
        msg.set(scalars_md.field(17).unwrap(), Value::Message(mask));
        assert!(msg.to_json().is_err(), "path {path:?} must be rejected");
    }
}

#[test]
fn json_scalar_round_trip() {
    let p = pool();
    let idx = p.message_index("reflect.test.Scalars").unwrap();
    let md = p.message_by_name("reflect.test.Scalars").unwrap();
    let mut msg = DynamicMessage::new(Arc::clone(&p), idx);
    msg.set(md.field(3).unwrap(), Value::I32(-42));
    msg.set(md.field(4).unwrap(), Value::I64(i64::MAX));
    msg.set(md.field(13).unwrap(), Value::Bool(true));
    msg.set(md.field(14).unwrap(), Value::String("hi".into()));
    msg.set(md.field(15).unwrap(), Value::Bytes(vec![1, 2, 3]));

    let json = msg.to_json().unwrap();
    // 64-bit integers serialize as quoted strings.
    assert!(json.contains(&format!("\"{}\"", i64::MAX)));
    // bytes serialize as base64.
    assert!(json.contains("\"AQID\""));

    let parsed = DynamicMessage::from_json(Arc::clone(&p), idx, &json).unwrap();
    assert_eq!(msg, parsed);
}

#[test]
fn json_bytes_follow_shared_base64_decoder_rules() {
    let p = pool();
    let idx = p.message_index("reflect.test.Scalars").unwrap();

    let accepted: &[(&str, &[u8])] = &[
        // One byte: either alphabet, padded or unpadded.
        ("+w==", &[0xfb]),
        ("-w==", &[0xfb]),
        ("+w", &[0xfb]),
        ("-w", &[0xfb]),
        // Non-zero trailing bits and a short pad are tolerated.
        ("Zh==", b"f"),
        ("Zg=", b"f"),
        // Two bytes.
        ("Zm8=", b"fo"),
        ("Zm8", b"fo"),
        ("+/8=", &[0xfb, 0xff]),
        ("-_8", &[0xfb, 0xff]),
        // Three bytes: a whole group, no padding in either form.
        ("Zm9v", b"foo"),
        ("++++", &[0xfb, 0xef, 0xbe]),
        ("----", &[0xfb, 0xef, 0xbe]),
        // A whole group followed by a partial one.
        ("Zm9vYg==", b"foob"),
        ("Zm9vYg", b"foob"),
    ];
    for &(encoded, expected) in accepted {
        let input = format!(r#"{{"fBytes":"{encoded}"}}"#);
        let parsed = DynamicMessage::from_json(Arc::clone(&p), idx, &input)
            .unwrap_or_else(|e| panic!("base64 input {encoded} must be accepted: {e}"));
        assert_eq!(
            parsed.field_by_number(15),
            Some(&Value::Bytes(expected.to_vec())),
            "decoded bytes for {encoded}"
        );
    }

    for (encoded, why) in [
        ("+_", "both alphabets"),
        ("/-", "both alphabets"),
        ("++--", "both alphabets"),
        ("Zm9v+w-_", "both alphabets"),
        ("Zg===", "excess padding"),
        ("Zm8==", "excess padding"),
        ("Zm9v=", "excess padding"),
        ("Zm9v==", "excess padding"),
        ("=", "padding with no data"),
        ("==", "padding with no data"),
        ("====", "padding with no data"),
        ("Zg==Zg==", "padding before the end"),
        ("Zm9vZ", "lone trailing character"),
        ("Zm 9v", "character outside both alphabets"),
    ] {
        let input = format!(r#"{{"fBytes":"{encoded}"}}"#);
        assert!(
            DynamicMessage::from_json(Arc::clone(&p), idx, &input).is_err(),
            "base64 input {encoded} must be rejected: {why}"
        );
    }
}

#[test]
fn json_bytes_serialize_as_standard_padded_base64() {
    let p = pool();
    let idx = p.message_index("reflect.test.Scalars").unwrap();
    let md = p.message_by_name("reflect.test.Scalars").unwrap();

    let cases: &[(&[u8], &str)] = &[
        (b"f", "Zg=="),
        (b"fo", "Zm8="),
        (b"foo", "Zm9v"),
        (b"foob", "Zm9vYg=="),
        // Sextets 62 and 63 are `+` and `/`, not the URL-safe `-` and `_`.
        (&[0xfb, 0xff], "+/8="),
        (&[0xfb, 0xef, 0xbe], "++++"),
        (&[0xff, 0xff, 0xff], "////"),
    ];
    for &(bytes, encoded) in cases {
        let mut msg = DynamicMessage::new(Arc::clone(&p), idx);
        msg.set(md.field(15).unwrap(), Value::Bytes(bytes.to_vec()));
        let json = msg.to_json().unwrap();
        assert_eq!(json, format!(r#"{{"fBytes":"{encoded}"}}"#));
        let parsed = DynamicMessage::from_json(Arc::clone(&p), idx, &json).unwrap();
        assert_eq!(parsed, msg, "round trip of {encoded}");
    }

    // An empty value is the proto3 default: left out on output, accepted as
    // `""` on input.
    let empty = DynamicMessage::new(Arc::clone(&p), idx);
    assert_eq!(empty.to_json().unwrap(), "{}");
    let parsed = DynamicMessage::from_json(Arc::clone(&p), idx, r#"{"fBytes":""}"#).unwrap();
    assert_eq!(parsed.field_by_number(15), Some(&Value::Bytes(Vec::new())));
    assert_eq!(parsed.to_json().unwrap(), "{}");
}

#[test]
fn json_integer_parsing_matches_generated_messages() {
    let p = pool();
    let idx = p.message_index("reflect.test.Scalars").unwrap();

    let parsed = DynamicMessage::from_json(
        Arc::clone(&p),
        idx,
        r#"{
            "fInt32": "1.5e3",
            "fInt64": "9007199254740993.0",
            "fUint32": "1200e-2",
            "fUint64": "18446744073709551615.0"
        }"#,
    )
    .expect("exact quoted decimal and exponent forms must parse");
    assert_eq!(parsed.field_by_number(3), Some(&Value::I32(1_500)));
    assert_eq!(
        parsed.field_by_number(4),
        Some(&Value::I64(9_007_199_254_740_993))
    );
    assert_eq!(parsed.field_by_number(5), Some(&Value::U32(12)));
    assert_eq!(parsed.field_by_number(6), Some(&Value::U64(u64::MAX)));

    let safe_unquoted =
        DynamicMessage::from_json(Arc::clone(&p), idx, r#"{"fInt64": 4503599627370495.0}"#)
            .expect("unquoted integer floats below 2^52 must still parse");
    assert_eq!(
        safe_unquoted.field_by_number(4),
        Some(&Value::I64(4_503_599_627_370_495))
    );

    // serde_json can round integer-valued float tokens at this magnitude
    // before the visitor sees them. Generated decoders reject them, and the
    // reflective path must do the same instead of accepting an adjacent value.
    for input in [
        r#"{"fInt64": 4503599627370496.0}"#,
        r#"{"fInt64": 9007199254740991.0}"#,
        r#"{"fInt64": -9007199254740991.0}"#,
        r#"{"fUint64": 9007199254740991.0}"#,
    ] {
        let err = DynamicMessage::from_json(Arc::clone(&p), idx, input)
            .expect_err("unsafe unquoted integer float must be rejected");
        assert!(
            err.to_string().contains("invalid value"),
            "rejection should name the offending value, got: {err}"
        );
    }
}

#[test]
fn json_quoted_integers_accept_large_rescaled_significands() {
    let p = pool();
    let idx = p.message_index("reflect.test.Scalars").unwrap();
    let zeros = "0".repeat(80);
    let parsed = DynamicMessage::from_json(
        Arc::clone(&p),
        idx,
        &format!(
            r#"{{
                "fInt32": "{}{zeros}e-80",
                "fInt64": "{}{zeros}.000e-80",
                "fUint32": "{}{zeros}E-80",
                "fUint64": "{}{zeros}e-80"
            }}"#,
            i32::MIN,
            i64::MIN,
            u32::MAX,
            u64::MAX
        ),
    )
    .expect("large significands that rescale into range must parse exactly");
    assert_eq!(parsed.field_by_number(3), Some(&Value::I32(i32::MIN)));
    assert_eq!(parsed.field_by_number(4), Some(&Value::I64(i64::MIN)));
    assert_eq!(parsed.field_by_number(5), Some(&Value::U32(u32::MAX)));
    assert_eq!(parsed.field_by_number(6), Some(&Value::U64(u64::MAX)));
    let canonical = parsed.to_json().unwrap();
    let reparsed = DynamicMessage::from_json(p, idx, &canonical).unwrap();
    assert_eq!(reparsed, parsed);
}

/// The quoted-string path covers the full range exactly and rejects the
/// same inputs the generated decoders reject: overflow, negative values for
/// unsigned fields, and non-integral forms.
#[test]
fn json_quoted_integer_bounds_match_generated_messages() {
    let p = pool();
    let idx = p.message_index("reflect.test.Scalars").unwrap();

    let parsed = DynamicMessage::from_json(
        Arc::clone(&p),
        idx,
        &format!(
            r#"{{"fInt32": "{}", "fInt64": "{}", "fUint32": "{}", "fUint64": "{}"}}"#,
            i32::MIN,
            i64::MIN,
            u32::MAX,
            u64::MAX
        ),
    )
    .expect("quoted extremes parse exactly");
    assert_eq!(parsed.field_by_number(3), Some(&Value::I32(i32::MIN)));
    assert_eq!(parsed.field_by_number(4), Some(&Value::I64(i64::MIN)));
    assert_eq!(parsed.field_by_number(5), Some(&Value::U32(u32::MAX)));
    assert_eq!(parsed.field_by_number(6), Some(&Value::U64(u64::MAX)));

    let max = DynamicMessage::from_json(
        Arc::clone(&p),
        idx,
        &format!(r#"{{"fInt32": "{}", "fInt64": "{}"}}"#, i32::MAX, i64::MAX),
    )
    .expect("quoted signed maxima parse exactly");
    assert_eq!(max.field_by_number(3), Some(&Value::I32(i32::MAX)));
    assert_eq!(max.field_by_number(4), Some(&Value::I64(i64::MAX)));

    for input in [
        r#"{"fInt32": "2147483648"}"#,
        r#"{"fInt64": "9223372036854775808"}"#,
        r#"{"fUint32": "4294967296"}"#,
        r#"{"fUint64": "18446744073709551616"}"#,
        r#"{"fUint64": "-1"}"#,
        r#"{"fUint32": "-0.5e1"}"#,
        r#"{"fInt64": "1.5"}"#,
        r#"{"fInt32": "1e-1"}"#,
        r#"{"fInt64": "abc"}"#,
    ] {
        let err = DynamicMessage::from_json(Arc::clone(&p), idx, input)
            .expect_err("out-of-range or non-integral quoted integer must be rejected");
        assert!(
            err.to_string().contains("invalid value"),
            "rejection should name the offending value for {input}, got: {err}"
        );
    }
}

/// An unquoted `float` reaches the reflective parser as an `f64` and is
/// narrowed, as in generated code, so a decimal next to an `f32` midpoint
/// decodes differently from the same decimal quoted (#647).
#[test]
fn json_unquoted_float_rounds_through_f64_as_generated_messages_do() {
    let p = pool();
    let idx = p.message_index("reflect.test.Scalars").unwrap();
    let parse = |json: &str| {
        let msg = DynamicMessage::from_json(Arc::clone(&p), idx, json).expect("float parses");
        match msg.field_by_number(2) {
            Some(Value::F32(f)) => f.to_bits(),
            other => panic!("expected F32, got {other:?}"),
        }
    };
    assert_eq!(parse(r#"{"fFloat": 1.0000000596046448}"#), 0x3f80_0000);
    assert_eq!(parse(r#"{"fFloat": "1.0000000596046448"}"#), 0x3f80_0001);
}

/// Quoted floats go through the same `json_helpers` modules as generated
/// messages, so out-of-range strings are rejected rather than saturating to
/// infinity, and only the three exact tokens spell a non-finite value.
#[test]
fn json_quoted_float_bounds_match_generated_messages() {
    let p = pool();
    let idx = p.message_index("reflect.test.Scalars").unwrap();

    let parsed = DynamicMessage::from_json(
        Arc::clone(&p),
        idx,
        r#"{"fFloat": "-1.5e38", "fDouble": "1.7976931348623157e308"}"#,
    )
    .expect("quoted in-range floats parse");
    assert_eq!(parsed.field_by_number(2), Some(&Value::F32(-1.5e38)));
    assert_eq!(parsed.field_by_number(1), Some(&Value::F64(f64::MAX)));

    let inf = DynamicMessage::from_json(
        Arc::clone(&p),
        idx,
        r#"{"fFloat": "Infinity", "fDouble": "-Infinity"}"#,
    )
    .expect("the exact infinity tokens parse");
    assert_eq!(inf.field_by_number(2), Some(&Value::F32(f32::INFINITY)));
    assert_eq!(inf.field_by_number(1), Some(&Value::F64(f64::NEG_INFINITY)));

    for input in [
        r#"{"fFloat": "3.5e38"}"#,
        r#"{"fFloat": "-3.5e38"}"#,
        r#"{"fFloat": "1e400"}"#,
        r#"{"fDouble": "1e400"}"#,
        r#"{"fDouble": "-1e400"}"#,
        r#"{"fFloat": "inf"}"#,
        r#"{"fDouble": "-INF"}"#,
        r#"{"fDouble": "nan"}"#,
    ] {
        let err = DynamicMessage::from_json(Arc::clone(&p), idx, input)
            .expect_err("out-of-range or non-token quoted float must be rejected");
        assert!(
            err.to_string().contains("invalid value"),
            "rejection should name the offending value for {input}, got: {err}"
        );
    }
}

#[test]
fn json_containers_round_trip() {
    let p = pool();
    let containers_idx = p.message_index("reflect.test.Containers").unwrap();
    let inner_idx = p.message_index("reflect.test.Inner").unwrap();
    let md = p.message_by_name("reflect.test.Containers").unwrap();
    let inner_md = p.message_by_name("reflect.test.Inner").unwrap();

    let mut inner = DynamicMessage::new(Arc::clone(&p), inner_idx);
    inner.set(inner_md.field(1).unwrap(), Value::String("c1".into()));
    inner.set(inner_md.field(2).unwrap(), Value::I32(7));

    let mut msg = DynamicMessage::new(Arc::clone(&p), containers_idx);
    msg.set(
        md.field(1).unwrap(),
        Value::List(vec![Value::I32(1), Value::I32(2)]),
    );
    let mut tags = MapValue::new();
    tags.insert(MapKey::String("a".into()), Value::I32(1));
    msg.set(md.field(3).unwrap(), Value::Map(tags));
    msg.set(md.field(5).unwrap(), Value::Message(inner));
    msg.set(md.field(6).unwrap(), Value::EnumNumber(2)); // GREEN

    let json = msg.to_json().unwrap();
    // Enum serializes as a string name.
    assert!(json.contains("\"GREEN\""));
    // json_name camelCase.
    assert!(json.contains("\"packedInts\""));

    let parsed = DynamicMessage::from_json(Arc::clone(&p), containers_idx, &json).unwrap();
    assert_eq!(msg, parsed);
}

#[test]
fn json_map_duplicate_keys_keep_last_value() {
    let p = pool();
    let idx = p.message_index("reflect.test.Containers").unwrap();
    let msg = DynamicMessage::from_json(
        p,
        idx,
        r#"{"tags":{"b":1,"a":2,"b":3,"a":4,"b":5,"a":6,"b":7}}"#,
    )
    .unwrap();
    let Some(Value::Map(tags)) = msg.field_by_number(3) else {
        panic!("tags must be a map");
    };
    assert_eq!(
        tags.entries(),
        &[
            (MapKey::String("a".into()), Value::I32(6)),
            (MapKey::String("b".into()), Value::I32(7)),
        ]
    );
    assert_eq!(msg.to_json().unwrap(), r#"{"tags":{"a":6,"b":7}}"#);
}

#[test]
fn json_default_omitted() {
    let p = pool();
    let idx = p.message_index("reflect.test.Scalars").unwrap();
    let msg = DynamicMessage::new(Arc::clone(&p), idx);
    assert_eq!(msg.to_json().unwrap(), "{}");
}

#[test]
fn json_accepts_proto_field_names() {
    let p = pool();
    let idx = p.message_index("reflect.test.Scalars").unwrap();
    // Both camelCase json_name and snake_case proto name accepted.
    let m1 = DynamicMessage::from_json(Arc::clone(&p), idx, r#"{"fInt32": 5}"#).unwrap();
    let m2 = DynamicMessage::from_json(Arc::clone(&p), idx, r#"{"f_int32": 5}"#).unwrap();
    assert_eq!(m1, m2);
    assert_eq!(m1.field_by_number(3), Some(&Value::I32(5)));
}

#[test]
fn json_rejects_duplicate_field_keys() {
    let p = pool();
    let idx = p.message_index("reflect.test.Scalars").unwrap();
    // Exact duplicate key.
    assert!(
        DynamicMessage::from_json(Arc::clone(&p), idx, r#"{"fInt32": 1, "fInt32": 2}"#).is_err(),
        "exact duplicate key must be rejected"
    );
    // Same field via its proto name and its JSON name — still a duplicate.
    assert!(
        DynamicMessage::from_json(Arc::clone(&p), idx, r#"{"f_int32": 1, "fInt32": 2}"#).is_err(),
        "proto-name/json-name duplicate must be rejected"
    );
    // Two distinct fields are fine.
    assert!(
        DynamicMessage::from_json(Arc::clone(&p), idx, r#"{"fInt32": 1, "fInt64": "2"}"#).is_ok()
    );
}

#[test]
fn json_unknown_fields_error_by_default_and_skip_when_lenient() {
    let p = pool();
    let idx = p.message_index("reflect.test.Scalars").unwrap();
    let input = r#"{"fInt32": 5, "noSuchField": {"nested": [1, 2, {"deep": true}]}}"#;
    // Strict mode: unknown field is an error.
    assert!(DynamicMessage::from_json(Arc::clone(&p), idx, input).is_err());
    // Lenient mode: unknown field (and its arbitrarily nested value) is
    // skipped; known fields still parse.
    let m = DynamicMessage::from_json_ignoring_unknown(Arc::clone(&p), idx, input)
        .expect("lenient parse succeeds");
    assert_eq!(m.field_by_number(3), Some(&Value::I32(5)));
    // Lenient mode still rejects malformed values on *known* fields.
    assert!(DynamicMessage::from_json_ignoring_unknown(
        Arc::clone(&p),
        idx,
        r#"{"fInt32": "not a number"}"#
    )
    .is_err());
}

/// Assert `input` fails a strict parse of `Containers` but succeeds a
/// lenient one, returning the lenient result.
fn assert_strict_rejects_lenient_accepts(input: &str) -> DynamicMessage {
    let p = pool();
    let idx = p.message_index("reflect.test.Containers").unwrap();
    assert!(
        DynamicMessage::from_json(Arc::clone(&p), idx, input).is_err(),
        "strict parse must reject: {input}"
    );
    DynamicMessage::from_json_ignoring_unknown(Arc::clone(&p), idx, input)
        .unwrap_or_else(|e| panic!("lenient parse must accept {input}: {e}"))
}

#[test]
fn json_lenient_mode_propagates_to_nested_messages() {
    // `nested` (field 5) is a singular Inner; the unknown field inside it is
    // skipped and the known `id` field still parses.
    let m = assert_strict_rejects_lenient_accepts(r#"{"nested": {"id": "x", "futureField": 1}}"#);
    let Some(Value::Message(inner)) = m.field_by_number(5) else {
        panic!("nested message not set");
    };
    assert_eq!(inner.field_by_number(1), Some(&Value::String("x".into())));
}

#[test]
fn json_lenient_mode_propagates_to_repeated_message_elements() {
    // `inners` (field 8) is a repeated Inner — exercises the
    // ListVisitor → SingularSeed → nested-message path.
    let m = assert_strict_rejects_lenient_accepts(
        r#"{"inners": [{"id": "a"}, {"id": "b", "futureField": 1}]}"#,
    );
    let Some(Value::List(items)) = m.field_by_number(8) else {
        panic!("repeated message field not set");
    };
    assert_eq!(items.len(), 2);
    let Value::Message(second) = &items[1] else {
        panic!("element is not a message");
    };
    assert_eq!(second.field_by_number(1), Some(&Value::String("b".into())));
}

#[test]
fn json_lenient_mode_propagates_to_map_values() {
    // `children` (field 4) is a map<int32, Inner> — exercises the
    // MapFieldVisitor → SingularSeed → nested-message path.
    let m = assert_strict_rejects_lenient_accepts(
        r#"{"children": {"1": {"id": "c", "futureField": true}}}"#,
    );
    let Some(Value::Map(entries)) = m.field_by_number(4) else {
        panic!("map field not set");
    };
    assert_eq!(entries.len(), 1);
}

/// The `float` text the two paths must agree on: `(value, canonical form)`.
///
/// The canonical form is the shortest decimal that round-trips as an **`f32`**,
/// which is what the shared `json_helpers::float` serializer produces (asserted
/// case by case below, so a change there shows up here too). Each case is one
/// where the widened `f64` spelling differs: `0.1`/`1.6` gain the `f64` tail
/// digits, `f32::MAX` changes both digits and exponent form, `1e-45` (the
/// smallest subnormal) and the integral value differ in digits an `f32` cannot
/// represent at all.
const FLOAT_CASES: &[(f32, &str)] = &[
    (0.1, "0.1"),
    (1.6, "1.6"),
    (f32::MAX, "3.4028235e+38"),
    (f32::MIN, "-3.4028235e+38"),
    (1e-45, "1e-45"),
    (1079984100.0, "1079984100.0"),
];

/// The typed path's `float` serialization is codegen's
/// `#[serde(with = "::buffa::json_helpers::float")]` on the generated field
/// (`buffa-codegen/src/message.rs`, `buffa-codegen/src/oneof.rs`), which
/// lowers to exactly this call. `buffa-types`' `FloatValue` wrapper
/// (`wrapper_ext.rs`) is the same function on the same serializer.
fn typed_float_text(value: f32) -> String {
    struct TypedFloat(f32);

    impl serde::Serialize for TypedFloat {
        fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            buffa::json_helpers::float::serialize(&self.0, s)
        }
    }

    serde_json::to_string(&TypedFloat(value)).expect("f32 always serializes")
}

fn scalars_with_float(pool: &Arc<DescriptorPool>, value: f32) -> DynamicMessage {
    let idx = pool.message_index("reflect.test.Scalars").unwrap();
    let md = pool.message_by_name("reflect.test.Scalars").unwrap();
    let mut msg = DynamicMessage::new(Arc::clone(pool), idx);
    // `f_float` is a plain proto3 `float` field (field 2), not a wrapper.
    msg.set(md.field(2).unwrap(), Value::F32(value));
    msg
}

/// A `float` field must print the same text whether the message is typed or
/// dynamic: the widened `f64` spelling is a different value's text, and
/// consumers that compare or cache JSON (ETags, canonical-form hashes, golden
/// fixtures) see two documents for one message.
#[test]
fn json_float_text_matches_typed_path() {
    let p = pool();

    for (value, canonical) in FLOAT_CASES {
        assert_eq!(
            typed_float_text(*value),
            *canonical,
            "expectation drift: the typed path no longer prints {canonical:?} for {value}"
        );
        assert_eq!(
            scalars_with_float(&p, *value).to_json().unwrap(),
            format!(r#"{{"fFloat":{canonical}}}"#),
            "reflective text for {value} must be the canonical f32-precision form"
        );
    }
}

/// The reflective decoder has to read what the encoder side writes — its own
/// output and, since the two paths now agree on text, the canonical form the
/// typed path emits. Both directions go through the shared `json_helpers`
/// range rule, so an in-range value near `f32::MAX` is never rejected.
#[test]
fn json_float_round_trips_and_reads_canonical_text() {
    let p = pool();
    let idx = p.message_index("reflect.test.Scalars").unwrap();

    for (value, canonical) in FLOAT_CASES {
        let written = scalars_with_float(&p, *value).to_json().unwrap();
        let parsed = DynamicMessage::from_json(Arc::clone(&p), idx, &written)
            .unwrap_or_else(|e| panic!("reflective parse of its own output {written} failed: {e}"));
        assert_eq!(
            parsed.field_by_number(2),
            Some(&Value::F32(*value)),
            "reflective round trip of {value} changed the value"
        );

        let canonical_input = format!(r#"{{"fFloat":{canonical}}}"#);
        let read = DynamicMessage::from_json(Arc::clone(&p), idx, &canonical_input)
            .unwrap_or_else(|e| panic!("canonical text {canonical_input} must parse: {e}"));
        assert_eq!(
            read.field_by_number(2),
            Some(&Value::F32(*value)),
            "canonical text {canonical_input} must read back as {value}"
        );
    }

    // Sharing the helper's range rule must not turn overflow into saturation:
    // past the point where narrowing to `f32` yields infinity it is still an
    // error, exactly as on the typed path.
    for input in [r#"{"fFloat": 3.5e38}"#, r#"{"fFloat": -3.5e38}"#] {
        let err = DynamicMessage::from_json(Arc::clone(&p), idx, input)
            .expect_err("out-of-range unquoted float must be rejected");
        assert!(
            err.to_string().contains("invalid value"),
            "rejection should name the offending value for {input}, got: {err}"
        );
    }
}

/// The proto3 JSON special tokens are unchanged by routing `float` through the
/// shared helper: `NaN` / `Infinity` / `-Infinity` stay strings on the way out
/// and re-parse to the same non-finite value.
#[test]
fn json_float_special_values_keep_the_protojson_tokens() {
    let p = pool();
    let idx = p.message_index("reflect.test.Scalars").unwrap();

    for (value, text) in [
        (f32::NAN, r#"{"fFloat":"NaN"}"#),
        (f32::INFINITY, r#"{"fFloat":"Infinity"}"#),
        (f32::NEG_INFINITY, r#"{"fFloat":"-Infinity"}"#),
    ] {
        let written = scalars_with_float(&p, value).to_json().unwrap();
        assert_eq!(written, text, "special-value text for {value}");
        let parsed = DynamicMessage::from_json(Arc::clone(&p), idx, text)
            .unwrap_or_else(|e| panic!("{text} must parse: {e}"));
        assert_eq!(parsed.to_json().unwrap(), text, "re-write of {text}");
    }
}

/// `double` keeps its own `f64`-precision text: the fix is `f32`-specific, so
/// the shared `float` helper must not be applied to the `double` branch.
#[test]
fn json_double_text_is_f64_precision() {
    let p = pool();
    let idx = p.message_index("reflect.test.Scalars").unwrap();
    let md = p.message_by_name("reflect.test.Scalars").unwrap();
    let mut msg = DynamicMessage::new(Arc::clone(&p), idx);
    // `f_double` is field 1.
    msg.set(md.field(1).unwrap(), Value::F64(0.1));
    assert_eq!(msg.to_json().unwrap(), r#"{"fDouble":0.1}"#);
}

#[test]
fn json_unknown_enum_name_error_names_the_value() {
    let p = pool();
    let idx = p.message_index("reflect.test.Containers").unwrap();
    let err = DynamicMessage::from_json(p, idx, r#"{"color": "PURPLE"}"#).unwrap_err();
    assert!(
        err.to_string()
            .contains(r#"invalid value: string "PURPLE", expected a known enum variant name"#),
        "got: {err}"
    );
}

#[test]
fn generated_enum_unknown_name_error_names_the_value() {
    use buffa_descriptor::generated::descriptor::Edition;
    let err = serde_json::from_str::<Edition>(r#""PURPLE""#).unwrap_err();
    assert_eq!(
        err.to_string(),
        r#"invalid value: string "PURPLE", expected a known enum variant name at line 1 column 8"#
    );
}

fn int32_field(name: &str, number: i32) -> FieldDescriptorProto {
    FieldDescriptorProto {
        name: Some(name.into()),
        number: Some(number),
        label: Some(Label::LABEL_OPTIONAL),
        r#type: Some(Type::TYPE_INT32),
        ..Default::default()
    }
}

/// `message Wide` with `fields` and an extension range from 100 on, with
/// `extensions` of it, and `message List { repeated Wide items = 1; }`.
fn wide_pool(
    fields: Vec<FieldDescriptorProto>,
    extensions: Vec<FieldDescriptorProto>,
) -> Arc<DescriptorPool> {
    let items = FieldDescriptorProto {
        label: Some(Label::LABEL_REPEATED),
        r#type: Some(Type::TYPE_MESSAGE),
        type_name: Some(".wide.Wide".into()),
        ..int32_field("items", 1)
    };
    let set = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("wide.proto".into()),
            package: Some("wide".into()),
            message_type: vec![
                DescriptorProto {
                    name: Some("Wide".into()),
                    field: fields,
                    extension_range: vec![ExtensionRange {
                        start: Some(100),
                        end: Some(20_000),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                DescriptorProto {
                    name: Some("List".into()),
                    field: vec![items],
                    ..Default::default()
                },
            ],
            extension: extensions
                .into_iter()
                .map(|extension| FieldDescriptorProto {
                    extendee: Some(".wide.Wide".into()),
                    ..extension
                })
                .collect(),
            ..Default::default()
        }],
        ..Default::default()
    };
    Arc::new(DescriptorPool::new(set).unwrap())
}

#[test]
fn to_json_writes_fields_as_declared_then_extensions_by_number() {
    // The message holds most of the fields of its type, then few of them
    // because of the other fields, then because of the other extensions.
    for (other_fields, other_extensions) in [(0, 0), (60, 0), (0, 60)] {
        let unset = FieldDescriptorProto {
            label: Some(Label::LABEL_REPEATED),
            ..int32_field("unset", 4)
        };
        let mut fields = vec![
            int32_field("third", 3),
            int32_field("first", 1),
            unset,
            int32_field("second", 2),
        ];
        fields.extend((10..10 + other_fields).map(|n| int32_field(&format!("f{n}"), n)));
        let mut extensions = vec![int32_field("late", 150), int32_field("early", 101)];
        extensions.extend((200..200 + other_extensions).map(|n| int32_field(&format!("e{n}"), n)));
        let pool = wide_pool(fields, extensions);
        let idx = pool.message_index("wide.Wide").unwrap();
        let mut wire = Vec::new();
        for number in [1, 2, 3, 101, 150] {
            Tag::new(number, WireType::Varint).encode(&mut wire);
            encode_varint(u64::from(number), &mut wire);
        }
        let mut message = DynamicMessage::decode(Arc::clone(&pool), idx, &wire).unwrap();
        // An empty list is stored and is not set.
        let unset = pool.message(idx).field(4).unwrap();
        message.set(unset, Value::List(Vec::new()));
        assert_eq!(
            message.to_json().unwrap(),
            r#"{"third":3,"first":1,"second":2,"[wide.early]":101,"[wide.late]":150}"#
        );
    }
}

#[test]
fn to_json_of_a_wide_type_is_linear_in_the_fields_that_are_set() {
    const FIELDS: i32 = 4_000;
    const ITEMS: usize = 1_000;
    let pool = wide_pool(
        (1..=99)
            .chain(20_000..20_000 + FIELDS)
            .map(|n| int32_field(&format!("f{n}"), n))
            .collect(),
        (100..100 + FIELDS)
            .map(|n| int32_field(&format!("e{n}"), n))
            .collect(),
    );
    let idx = pool.message_index("wide.List").unwrap();
    // Empty items, then one with a field and an extension.
    let mut wire = [0x0a, 0x00].repeat(ITEMS);
    let mut item = Vec::new();
    for number in [100, 20_000] {
        Tag::new(number, WireType::Varint).encode(&mut item);
        encode_varint(1, &mut item);
    }
    Tag::new(1, WireType::LengthDelimited).encode(&mut wire);
    encode_varint(item.len() as u64, &mut wire);
    wire.extend_from_slice(&item);
    let message = DynamicMessage::decode(pool, idx, &wire).unwrap();
    let start = Instant::now();
    let json = message.to_json().unwrap();
    let took = start.elapsed();
    assert!(json.ends_with(r#"{},{"f20000":1,"[wide.e100]":1}]}"#));
    // Some milliseconds, or seconds if each item asks every field and
    // extension of its type.
    assert!(took < Duration::from_secs(1));
}
