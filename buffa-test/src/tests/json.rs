//! JSON serialize/deserialize round-trips via generated serde impls.

#[test]
fn test_json_scalar_round_trip() {
    use crate::json_types::Scalar;

    let msg = Scalar {
        int32_val: -42,
        int64_val: i64::MAX,
        uint32_val: u32::MAX,
        uint64_val: u64::MAX,
        float_val: 1.5,
        double_val: std::f64::consts::PI,
        bool_val: true,
        string_val: "hello".into(),
        bytes_val: vec![0xDE, 0xAD],
        ..Default::default()
    };
    let json = serde_json::to_string(&msg).expect("serialize");
    let decoded: Scalar = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(decoded.int32_val, -42);
    assert_eq!(decoded.int64_val, i64::MAX);
    assert_eq!(decoded.uint64_val, u64::MAX);
    assert!(decoded.bool_val);
    assert_eq!(decoded.string_val, "hello");
}

#[test]
fn test_json_enum_round_trip() {
    use crate::json_types::{Color, WithEnum};

    let msg = WithEnum {
        color: buffa::EnumValue::Known(Color::RED),
        colors: vec![
            buffa::EnumValue::Known(Color::GREEN),
            buffa::EnumValue::Known(Color::BLUE),
        ],
        ..Default::default()
    };
    let json = serde_json::to_string(&msg).expect("serialize");
    assert!(
        json.contains("\"RED\""),
        "enum should serialize as name: {json}"
    );
    let decoded: WithEnum = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(decoded.color, Color::RED);
}

#[test]
fn standalone_enum_json_errors_omit_input() {
    use crate::json_types::Color;
    use serde_json::{from_value, json};

    for (input, expected) in [
        (json!("unrecognized-marker"), "unknown enum name"),
        (json!(123456), "unknown enum number"),
        (json!(-123456), "unknown enum number"),
        (json!(i64::MIN), "enum number out of i32 range"),
        (json!(u64::MAX), "enum number out of i32 range"),
        (json!(1.0), "expected a protobuf enum name or integer"),
        (json!(true), "expected a protobuf enum name or integer"),
    ] {
        let err = from_value::<Color>(input).unwrap_err();
        assert_eq!(err.to_string(), expected);
    }

    for input in [json!("RED"), json!(1)] {
        assert_eq!(from_value::<Color>(input).unwrap(), Color::RED);
    }
    assert_eq!(from_value::<Color>(json!(null)).unwrap(), Color::default());
}

/// Non-JSON carriers (YAML, for one) hand integers outside the 64-bit range to
/// `visit_i128` / `visit_u128`, whose serde defaults echo the number. Every
/// enum visitor must report the fixed out-of-range reason instead.
#[test]
fn enum_128_bit_integer_errors_omit_input() {
    use crate::json_types::Color;
    use crate::p2json::Tier;
    use buffa::json_helpers::{closed_enum, proto_enum};
    use buffa::EnumValue;
    use serde::de::value::{Error, I128Deserializer, U128Deserializer};
    use serde::Deserialize;

    const EXPECTED: &str = "enum number out of i32 range";
    let u = || U128Deserializer::<Error>::new(u128::MAX);
    let i = || I128Deserializer::<Error>::new(i128::MIN);
    let check = |err: Error| {
        let msg = err.to_string();
        assert_eq!(msg, EXPECTED);
        assert!(!msg.contains(&u128::MAX.to_string()), "{msg}");
        assert!(!msg.contains(&i128::MIN.to_string()), "{msg}");
    };

    check(EnumValue::<Color>::deserialize(u()).unwrap_err());
    check(EnumValue::<Color>::deserialize(i()).unwrap_err());
    check(proto_enum::deserialize::<Color, _>(u()).unwrap_err());
    check(proto_enum::deserialize::<Color, _>(i()).unwrap_err());
    check(closed_enum::deserialize::<Tier, _>(u()).unwrap_err());
    check(closed_enum::deserialize::<Tier, _>(i()).unwrap_err());
    // Generated standalone `Deserialize` (`closed_enum::deserialize_strict`).
    check(Color::deserialize(u()).unwrap_err());
    check(Tier::deserialize(i()).unwrap_err());

    // An in-range number delivered as a 128-bit integer takes the usual path.
    let u1 = || U128Deserializer::<Error>::new(1);
    let i1 = || I128Deserializer::<Error>::new(1);
    assert_eq!(EnumValue::<Color>::deserialize(u1()).unwrap(), Color::RED);
    assert_eq!(EnumValue::<Color>::deserialize(i1()).unwrap(), Color::RED);
    assert_eq!(
        proto_enum::deserialize::<Color, _>(u1()).unwrap(),
        Color::RED
    );
    assert_eq!(
        proto_enum::deserialize::<Color, _>(i1()).unwrap(),
        Color::RED
    );
    assert_eq!(
        closed_enum::deserialize::<Tier, _>(u1()).unwrap(),
        Tier::PRO
    );
    assert_eq!(
        closed_enum::deserialize::<Tier, _>(i1()).unwrap(),
        Tier::PRO
    );
    assert_eq!(Color::deserialize(i1()).unwrap(), Color::RED);
    assert_eq!(Tier::deserialize(u1()).unwrap(), Tier::PRO);
    let err = Tier::deserialize(I128Deserializer::<Error>::new(123456)).unwrap_err();
    assert_eq!(err.to_string(), "unknown enum number");
}

/// The carrier's integer width must not change the enum's i32 range or
/// known/unknown-value rules. Compare against the established 64-bit path.
#[test]
fn enum_128_bit_integer_range_matches_64_bit() {
    use crate::json_types::Color;
    use crate::p2json::Tier;
    use buffa::EnumValue;
    use serde::de::value::{
        Error, I128Deserializer, I64Deserializer, U128Deserializer, U64Deserializer,
    };
    use serde::de::DeserializeOwned;

    fn compare<T: DeserializeOwned + core::fmt::Debug + PartialEq>() {
        for value in [
            i64::MIN,
            i64::from(i32::MIN) - 1,
            i64::from(i32::MIN),
            -1,
            0,
            1,
            i64::from(i32::MAX),
            i64::from(i32::MAX) + 1,
            i64::MAX,
        ] {
            let expected =
                T::deserialize(I64Deserializer::<Error>::new(value)).map_err(|e| e.to_string());
            let actual = T::deserialize(I128Deserializer::<Error>::new(i128::from(value)))
                .map_err(|e| e.to_string());
            assert_eq!(actual, expected);
        }
        for value in [
            0,
            1,
            u64::try_from(i32::MAX).unwrap(),
            u64::try_from(i32::MAX).unwrap() + 1,
            u64::MAX,
        ] {
            let expected =
                T::deserialize(U64Deserializer::<Error>::new(value)).map_err(|e| e.to_string());
            let actual = T::deserialize(U128Deserializer::<Error>::new(u128::from(value)))
                .map_err(|e| e.to_string());
            assert_eq!(actual, expected);
        }
    }
    compare::<EnumValue<Color>>();
    compare::<Color>();
    compare::<Tier>();
}

#[test]
fn standalone_enum_json_remains_strict_in_lenient_mode() {
    use crate::json_types::Color;

    let opts = buffa::json::JsonParseOptions::new().ignore_unknown_enum_values(true);
    buffa::json::with_json_parse_options(&opts, || {
        for (input, expected) in [
            (serde_json::json!("unknown-marker"), "unknown enum name"),
            (serde_json::json!(123456), "unknown enum number"),
        ] {
            let err = serde_json::from_value::<Color>(input).unwrap_err();
            assert_eq!(err.to_string(), expected);
        }
    });
}

#[test]
fn test_json_oneof_round_trip() {
    use crate::json_types::WithOneof;

    let msg = WithOneof {
        value: Some(crate::json_types::__buffa::oneof::with_oneof::Value::Text(
            "hello".into(),
        )),
        ..Default::default()
    };
    let json = serde_json::to_string(&msg).expect("serialize");
    let decoded: WithOneof = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(decoded.value, msg.value);
}

#[test]
fn test_json_oneof_all_scalar_types_round_trip() {
    // Exercises serde_helper_path dispatch for all proto3-JSON-special
    // scalar types in oneof position, and the corresponding runtime
    // json_helpers::{int64, uint32, uint64, float, double, bytes} paths.
    use crate::json_types::__buffa::oneof::with_oneof_types::Kind as KindOneof;
    use crate::json_types::WithOneofTypes;

    #[rustfmt::skip]
    let cases: &[(KindOneof, &str)] = &[
        // int64 → quoted decimal string.
        (KindOneof::I64(i64::MAX),       r#"{"i64":"9223372036854775807"}"#),
        (KindOneof::I64(-1),             r#"{"i64":"-1"}"#),
        // uint32 → unquoted integer.
        (KindOneof::U32(u32::MAX),       r#"{"u32":4294967295}"#),
        // uint64 → quoted decimal string.
        (KindOneof::U64(u64::MAX),       r#"{"u64":"18446744073709551615"}"#),
        // float → JSON number.
        (KindOneof::F32(1.5),            r#"{"f32":1.5}"#),
        // double → JSON number.
        (KindOneof::F64(3.25),           r#"{"f64":3.25}"#),
        // bytes → base64-encoded string.
        (KindOneof::B(vec![0xDE, 0xAD]), r#"{"b":"3q0="}"#),
    ];

    for (kind, expected_json) in cases {
        let msg = WithOneofTypes {
            kind: Some(kind.clone()),
            ..Default::default()
        };
        let json = serde_json::to_string(&msg).expect("serialize");
        assert_eq!(json, *expected_json, "serialize mismatch for {kind:?}");

        let decoded: WithOneofTypes = serde_json::from_str(&json).expect("deserialize");
        match (&decoded.kind, kind) {
            (Some(KindOneof::F32(a)), KindOneof::F32(b)) => assert_eq!(a, b),
            (Some(KindOneof::F64(a)), KindOneof::F64(b)) => assert_eq!(a, b),
            (a, b) => assert_eq!(a, &Some(b.clone()), "deserialize mismatch"),
        }
    }
}

#[test]
fn test_json_oneof_float_special_values() {
    // NaN/Infinity/-Infinity serialize as string tokens per proto3-JSON spec.
    use crate::json_types::__buffa::oneof::with_oneof_types::Kind as KindOneof;
    use crate::json_types::WithOneofTypes;

    #[rustfmt::skip]
    let cases: &[(KindOneof, &str)] = &[
        (KindOneof::F32(f32::NAN),          r#"{"f32":"NaN"}"#),
        (KindOneof::F32(f32::INFINITY),     r#"{"f32":"Infinity"}"#),
        (KindOneof::F32(f32::NEG_INFINITY), r#"{"f32":"-Infinity"}"#),
        (KindOneof::F64(f64::NAN),          r#"{"f64":"NaN"}"#),
        (KindOneof::F64(f64::INFINITY),     r#"{"f64":"Infinity"}"#),
        (KindOneof::F64(f64::NEG_INFINITY), r#"{"f64":"-Infinity"}"#),
    ];

    for (kind, expected_json) in cases {
        let msg = WithOneofTypes {
            kind: Some(kind.clone()),
            ..Default::default()
        };
        let json = serde_json::to_string(&msg).expect("serialize");
        assert_eq!(json, *expected_json, "serialize mismatch for {kind:?}");

        let decoded: WithOneofTypes = serde_json::from_str(&json).expect("deserialize");
        // Check class equality for NaN (NaN != NaN).
        match (decoded.kind.unwrap(), kind) {
            (KindOneof::F32(a), KindOneof::F32(b)) => {
                assert_eq!(a.is_nan(), b.is_nan(), "{kind:?}");
                if !b.is_nan() {
                    assert_eq!(a, *b, "{kind:?}");
                }
            }
            (KindOneof::F64(a), KindOneof::F64(b)) => {
                assert_eq!(a.is_nan(), b.is_nan(), "{kind:?}");
                if !b.is_nan() {
                    assert_eq!(a, *b, "{kind:?}");
                }
            }
            _ => panic!("variant mismatch"),
        }
    }
}

#[test]
fn test_json_oneof_null_value() {
    // google.protobuf.NullValue in a oneof serializes as JSON null.
    // On deserialize, JSON null populates the NullValue variant (not unset).
    use crate::json_types::__buffa::oneof::with_oneof_types::Kind as KindOneof;
    use crate::json_types::WithOneofTypes;
    use buffa_types::google::protobuf::NullValue;

    let msg = WithOneofTypes {
        kind: Some(KindOneof::Nv(NullValue::NULL_VALUE.into())),
        ..Default::default()
    };
    let json = serde_json::to_string(&msg).expect("serialize");
    assert_eq!(json, r#"{"nv":null}"#);

    let decoded: WithOneofTypes = serde_json::from_str(&json).expect("deserialize");
    assert!(
        matches!(decoded.kind, Some(KindOneof::Nv(_))),
        "expected Nv variant, got {:?}",
        decoded.kind
    );
}

#[test]
fn test_json_oneof_float_deserialize_from_integer() {
    // proto3-JSON: float/double fields accept integer JSON values.
    // Exercises json_helpers::float::visit_i64/visit_u64.
    use crate::json_types::__buffa::oneof::with_oneof_types::Kind as KindOneof;
    use crate::json_types::WithOneofTypes;

    let decoded: WithOneofTypes = serde_json::from_str(r#"{"f32": 42}"#).unwrap();
    assert_eq!(decoded.kind, Some(KindOneof::F32(42.0)));

    let decoded: WithOneofTypes = serde_json::from_str(r#"{"f64": -7}"#).unwrap();
    assert_eq!(decoded.kind, Some(KindOneof::F64(-7.0)));
}

#[test]
fn test_json_oneof_float_deserialize_overflow_rejected() {
    // A finite f64 that overflows f32 range should be rejected.
    // Exercises json_helpers::float::visit_f64 overflow check.
    use crate::json_types::WithOneofTypes;
    let result: Result<WithOneofTypes, _> = serde_json::from_str(r#"{"f32": 1e300}"#);
    assert!(result.is_err(), "1e300 should overflow f32");
}

#[test]
fn test_json_map_round_trip() {
    use crate::json_types::WithMap;

    let msg = WithMap {
        labels: [("env".into(), "prod".into())].into_iter().collect(),
        counts: [("hits".into(), 42)].into_iter().collect(),
        ..Default::default()
    };
    let json = serde_json::to_string(&msg).expect("serialize");
    let decoded: WithMap = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(decoded.labels["env"], "prod");
    assert_eq!(decoded.counts["hits"], 42);
}

const SIGNED_32BIT_COLLECTIONS: &[(&str, bool)] = &[
    ("int32Values", true),
    ("sint32Values", true),
    ("sfixed32Values", true),
    ("int32Map", false),
    ("sint32Map", false),
    ("sfixed32Map", false),
    ("int32KeyMap", false),
];

const UNSIGNED_32BIT_COLLECTIONS: &[(&str, bool)] = &[
    ("uint32Values", true),
    ("fixed32Values", true),
    ("uint32Map", false),
    ("fixed32Map", false),
    ("uint32KeyMap", false),
];

fn integer_collection_json(field: &str, repeated: bool, value: &str) -> String {
    if repeated {
        format!(r#"{{"{field}":[{value}]}}"#)
    } else {
        format!(r#"{{"{field}":{{"1":{value}}}}}"#)
    }
}

#[test]
fn test_json_32bit_signed_collections_numeric_forms() {
    use crate::json_types::IntegerCollections;

    let cases = [
        ("0", 0),
        (r#""0""#, 0),
        ("1", 1),
        (r#""1""#, 1),
        ("1.0", 1),
        (r#""1.0""#, 1),
        ("1e2", 100),
        (r#""1e2""#, 100),
        ("1.5e1", 15),
        (r#""1.5e1""#, 15),
        (r#""150e-1""#, 15),
        ("-1", -1),
        (r#""-1""#, -1),
        ("-1.0", -1),
        (r#""-1e2""#, -100),
        ("-2147483648", i32::MIN),
        (r#""-2147483648""#, i32::MIN),
        ("-2147483648.0", i32::MIN),
        ("2147483647", i32::MAX),
        (r#""2147483647""#, i32::MAX),
        (r#""2147483647e0""#, i32::MAX),
    ];

    for &(field, repeated) in SIGNED_32BIT_COLLECTIONS {
        for &(input, expected) in &cases {
            let json = integer_collection_json(field, repeated, input);
            let decoded: IntegerCollections =
                serde_json::from_str(&json).unwrap_or_else(|err| panic!("{json}: {err}"));
            let encoded = serde_json::to_value(&decoded).unwrap();
            let expected = if repeated {
                serde_json::json!([expected])
            } else {
                serde_json::json!({"1": expected})
            };
            assert_eq!(encoded[field], expected, "{json}");
        }
    }
}

#[test]
fn test_json_32bit_unsigned_collections_numeric_forms() {
    use crate::json_types::IntegerCollections;

    let cases = [
        ("0", 0),
        (r#""0""#, 0),
        ("1", 1),
        (r#""1""#, 1),
        ("1.0", 1),
        (r#""1.0""#, 1),
        ("1e2", 100),
        (r#""1e2""#, 100),
        ("1.5e1", 15),
        (r#""1.5e1""#, 15),
        (r#""150e-1""#, 15),
        ("4294967295", u32::MAX),
        (r#""4294967295""#, u32::MAX),
        ("4294967295.0", u32::MAX),
        (r#""4294967295e0""#, u32::MAX),
    ];

    for &(field, repeated) in UNSIGNED_32BIT_COLLECTIONS {
        for &(input, expected) in &cases {
            let json = integer_collection_json(field, repeated, input);
            let decoded: IntegerCollections =
                serde_json::from_str(&json).unwrap_or_else(|err| panic!("{json}: {err}"));
            let encoded = serde_json::to_value(&decoded).unwrap();
            let expected = if repeated {
                serde_json::json!([expected])
            } else {
                serde_json::json!({"1": expected})
            };
            assert_eq!(encoded[field], expected, "{json}");
        }
    }
}

#[test]
fn test_json_32bit_collections_reject_invalid_values() {
    use crate::json_types::IntegerCollections;

    for &(field, repeated) in SIGNED_32BIT_COLLECTIONS
        .iter()
        .chain(UNSIGNED_32BIT_COLLECTIONS)
    {
        let unsigned = UNSIGNED_32BIT_COLLECTIONS.contains(&(field, repeated));
        let out_of_range = if unsigned {
            ["-1", r#""-1""#, "4294967296", r#""4294967296""#]
        } else {
            [
                "-2147483649",
                r#""-2147483649""#,
                "2147483648",
                r#""2147483648""#,
            ]
        };
        for input in [
            "null",
            "true",
            "[]",
            "{}",
            r#""""#,
            r#""text""#,
            r#""NaN""#,
            r#""Infinity""#,
            "1.5",
            r#""1.5""#,
            "1e-1",
            r#""1e-1""#,
            "1e100",
            r#""1e100""#,
        ]
        .into_iter()
        .chain(out_of_range)
        {
            let json = integer_collection_json(field, repeated, input);
            assert!(
                serde_json::from_str::<IntegerCollections>(&json).is_err(),
                "accepted {json}"
            );
        }
    }
}

#[test]
fn test_json_32bit_collections_accept_empty_and_null_containers() {
    use crate::json_types::IntegerCollections;

    assert_eq!(
        serde_json::from_str::<IntegerCollections>("{}").unwrap(),
        IntegerCollections::default()
    );
    for &(field, repeated) in SIGNED_32BIT_COLLECTIONS
        .iter()
        .chain(UNSIGNED_32BIT_COLLECTIONS)
    {
        for container in ["null", if repeated { "[]" } else { "{}" }] {
            let json = format!(r#"{{"{field}":{container}}}"#);
            assert_eq!(
                serde_json::from_str::<IntegerCollections>(&json).unwrap(),
                IntegerCollections::default(),
                "{json}"
            );
        }
    }
}

#[test]
fn test_json_32bit_collections_with_oneof() {
    use crate::json_types::{__buffa::oneof::mixed_oneof_and_fields::Choice, MixedOneofAndFields};

    let decoded: MixedOneofAndFields = serde_json::from_str(
        r#"{"numbers":["1",2.0,3e1],"counts":{"a":"4","b":5.0,"c":6e1},"text":"hello"}"#,
    )
    .unwrap();
    assert_eq!(decoded.numbers, [1, 2, 30]);
    assert_eq!(decoded.counts["a"], 4);
    assert_eq!(decoded.counts["b"], 5);
    assert_eq!(decoded.counts["c"], 60);
    assert_eq!(decoded.choice, Some(Choice::Text("hello".into())));
    let json = serde_json::to_string(&decoded).unwrap();
    assert_eq!(
        serde_json::from_str::<MixedOneofAndFields>(&json).unwrap(),
        decoded
    );

    for json in [
        r#"{"numbers":[null],"text":"hello"}"#,
        r#"{"counts":{"a":null},"text":"hello"}"#,
        r#"{"numbers":["1.5"],"num":1}"#,
        r#"{"counts":{"a":"2147483648"},"num":1}"#,
    ] {
        assert!(serde_json::from_str::<MixedOneofAndFields>(json).is_err());
    }
}

#[test]
fn test_json_null_for_simple_containers_is_empty() {
    // proto3-JSON: null for repeated/map fields → empty, not error.
    // Regression guard: when map<string,string> and repeated string use
    // derive serde (for performance), null-handling must still work via
    // the deserialize_with = null_as_default fallback.
    use crate::json_types::{MixedOneofAndFields, WithMap};

    // map<string, string> null → empty.
    let decoded: WithMap = serde_json::from_str(r#"{"labels": null}"#).unwrap();
    assert!(decoded.labels.is_empty());

    // map<string, int32> null → empty.
    let decoded: WithMap = serde_json::from_str(r#"{"counts": null}"#).unwrap();
    assert!(decoded.counts.is_empty());

    // repeated string null → empty.
    let decoded: MixedOneofAndFields = serde_json::from_str(r#"{"tags": null}"#).unwrap();
    assert!(decoded.tags.is_empty());
}

#[test]
fn test_json_timestamp_round_trip() {
    use crate::json_types::WithTimestamp;

    let msg = WithTimestamp {
        created: buffa::MessageField::some(buffa_types::google::protobuf::Timestamp {
            seconds: 1_700_000_000,
            nanos: 500_000_000,
            ..Default::default()
        }),
        ..Default::default()
    };
    let json = serde_json::to_string(&msg).expect("serialize");
    let decoded: WithTimestamp = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(decoded.created.seconds, 1_700_000_000);
    assert_eq!(decoded.created.nanos, 500_000_000);
}

#[test]
fn test_json_nested_round_trip() {
    use crate::json_types::{Color, Nested, Scalar, WithEnum};

    let msg = Nested {
        scalar: buffa::MessageField::some(Scalar {
            int32_val: 42,
            string_val: "inner".into(),
            ..Default::default()
        }),
        items: vec![Scalar {
            bool_val: true,
            ..Default::default()
        }],
        with_enum: buffa::MessageField::some(WithEnum {
            color: buffa::EnumValue::Known(Color::BLUE),
            ..Default::default()
        }),
        ..Default::default()
    };
    let json = serde_json::to_string(&msg).expect("serialize");
    let decoded: Nested = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(decoded.scalar.int32_val, 42);
    assert_eq!(decoded.scalar.string_val, "inner");
    assert_eq!(decoded.items.len(), 1);
    assert!(decoded.items[0].bool_val);
    assert_eq!(decoded.with_enum.color, Color::BLUE);
}

// ── Proto2 closed-enum JSON ────────────────────────────────────────
// Proto2 enums are closed (bare E, not EnumValue<E>). JSON codegen must
// route through closed_enum / repeated_closed_enum / map_closed_enum
// helpers rather than the open-enum variants. Coverage-driven: these
// helpers previously had zero call-site tests.

#[test]
fn test_proto2_closed_enum_json_round_trip() {
    use crate::p2json::{ClosedEnumJson, Tier};

    let mut by_name = buffa::Map::default();
    by_name.insert("alice".to_string(), Tier::PRO);
    by_name.insert("bob".to_string(), Tier::FREE);

    let msg = ClosedEnumJson {
        tier: Some(Tier::ENTERPRISE),
        tiers: vec![Tier::FREE, Tier::PRO],
        by_name,
        ..Default::default()
    };

    let json = serde_json::to_string(&msg).expect("serialize");
    // Closed enum serializes as proto name string.
    assert!(json.contains(r#""tier":"ENTERPRISE""#), "json: {json}");
    assert!(json.contains(r#""tiers":["FREE","PRO"]"#), "json: {json}");
    assert!(json.contains(r#""alice":"PRO""#), "json: {json}");

    let decoded: ClosedEnumJson = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(decoded.tier, Some(Tier::ENTERPRISE));
    assert_eq!(decoded.tiers, vec![Tier::FREE, Tier::PRO]);
    assert_eq!(decoded.by_name.get("alice"), Some(&Tier::PRO));
    assert_eq!(decoded.by_name.get("bob"), Some(&Tier::FREE));
}

#[test]
fn test_proto2_closed_enum_json_deserialize_integer() {
    // Proto3-JSON allows enum values as integers.
    use crate::p2json::{ClosedEnumJson, Tier};
    let json = r#"{"tier": 1, "tiers": [0, 2], "byName": {"x": 1}}"#;
    let decoded: ClosedEnumJson = serde_json::from_str(json).expect("deserialize");
    assert_eq!(decoded.tier, Some(Tier::PRO));
    assert_eq!(decoded.tiers, vec![Tier::FREE, Tier::ENTERPRISE]);
    assert_eq!(decoded.by_name.get("x"), Some(&Tier::PRO));
}

#[test]
fn test_proto2_closed_enum_json_unknown_value_rejected() {
    // Closed enums reject unknown values by default (unlike open enums).
    use crate::p2json::ClosedEnumJson;
    let json = r#"{"tier": "UNKNOWN_TIER"}"#;
    let result: Result<ClosedEnumJson, _> = serde_json::from_str(json);
    assert!(
        result.is_err(),
        "expected error for unknown closed-enum value"
    );
}

#[test]
fn closed_enum_json_diagnostics_do_not_echo_collection_values() {
    use crate::p2json::ClosedEnumJson;
    use serde_json::{from_value, json};

    for (value, expected, unknown) in [
        (json!("unrecognized-marker"), "unknown enum name", true),
        (json!(123456), "unknown enum number", true),
        (json!(u64::MAX), "enum number out of i32 range", false),
        (
            json!(42.25),
            "expected a protobuf enum name or integer",
            false,
        ),
        (
            json!(true),
            "expected a protobuf enum name or integer",
            false,
        ),
    ] {
        for input in [
            json!({"tier": value}),
            json!({"tiers": [value]}),
            json!({"byName": {"a": value}}),
        ] {
            let err = from_value::<ClosedEnumJson>(input.clone()).unwrap_err();
            assert_eq!(err.to_string(), expected);

            let opts = buffa::json::JsonParseOptions::new().ignore_unknown_enum_values(true);
            let result =
                buffa::json::with_json_parse_options(&opts, || from_value::<ClosedEnumJson>(input));
            if unknown {
                assert_eq!(result.unwrap(), ClosedEnumJson::default());
            } else {
                assert_eq!(result.unwrap_err().to_string(), expected);
            }
        }
    }
}

#[test]
fn test_proto2_closed_enum_json_null_defaults() {
    // null for closed-enum fields → None / empty.
    use crate::p2json::ClosedEnumJson;
    let json = r#"{"tier": null, "tiers": null, "byName": null}"#;
    let decoded: ClosedEnumJson = serde_json::from_str(json).expect("deserialize");
    assert_eq!(decoded.tier, None);
    assert!(decoded.tiers.is_empty());
    assert!(decoded.by_name.is_empty());
}

#[test]
fn test_open_enum_json_rejects_null_elements() {
    use crate::json_types::EnumCollections;

    for ignore_unknown_enum_values in [false, true] {
        let opts = buffa::json::JsonParseOptions::new()
            .ignore_unknown_enum_values(ignore_unknown_enum_values);
        buffa::json::with_json_parse_options(&opts, || {
            for json in [
                r#"{"colors":["RED",null]}"#,
                r#"{"colorsByName":{"a":null}}"#,
            ] {
                assert!(
                    serde_json::from_str::<EnumCollections>(json).is_err(),
                    "accepted {json}, lenient={ignore_unknown_enum_values}"
                );
            }

            let nulls: EnumCollections =
                serde_json::from_str(r#"{"nulls":[null],"nullsByName":{"a":null}}"#).unwrap();
            assert_eq!(nulls.nulls.len(), 1);
            assert_eq!(nulls.nulls_by_name.len(), 1);
        });
    }
}

#[test]
fn test_proto2_closed_enum_json_rejects_null_elements() {
    use crate::p2json::ClosedEnumJson;

    for ignore_unknown_enum_values in [false, true] {
        let opts = buffa::json::JsonParseOptions::new()
            .ignore_unknown_enum_values(ignore_unknown_enum_values);
        buffa::json::with_json_parse_options(&opts, || {
            for json in [
                r#"{"tiers":[null]}"#,
                r#"{"tiers":[null,"PRO"]}"#,
                r#"{"tiers":["PRO",null]}"#,
                r#"{"tiers":["FREE",null,2]}"#,
                r#"{"tiers":["UNKNOWN",null]}"#,
                r#"{"byName":{"a":null}}"#,
                r#"{"byName":{"a":null,"b":"PRO"}}"#,
                r#"{"byName":{"a":1,"b":null}}"#,
                r#"{"byName":{"a":"UNKNOWN","b":null}}"#,
            ] {
                let result = serde_json::from_str::<ClosedEnumJson>(json);
                assert!(
                    result.is_err(),
                    "accepted {json}, lenient={ignore_unknown_enum_values}"
                );
            }
        });
    }
}

// ── proto3 `optional` (explicit presence) for all scalar types ──────────
// Covers optional_serde_module type dispatch: each type uses a distinct
// opt_* helper (opt_int64, opt_uint64, opt_float, etc.). Previously only
// optional int32/string were tested.

#[test]
fn test_json_optional_scalars_round_trip() {
    use crate::json_types::{Color, OptionalScalars};

    let msg = OptionalScalars {
        o_i32: Some(-42),
        o_u32: Some(u32::MAX),
        o_i64: Some(i64::MIN),
        o_u64: Some(u64::MAX),
        o_f32: Some(1.5),
        o_f64: Some(-3.25),
        o_bytes: Some(vec![0xDE, 0xAD]),
        o_color: Some(buffa::EnumValue::Known(Color::BLUE)),
        ..Default::default()
    };

    let json = serde_json::to_string(&msg).expect("serialize");
    // int64/uint64 quoted; others unquoted; bytes base64; enum as name.
    assert!(
        json.contains(r#""oI64":"-9223372036854775808""#),
        "json: {json}"
    );
    assert!(
        json.contains(r#""oU64":"18446744073709551615""#),
        "json: {json}"
    );
    assert!(json.contains(r#""oU32":4294967295"#), "json: {json}");
    assert!(json.contains(r#""oF32":1.5"#), "json: {json}");
    assert!(json.contains(r#""oBytes":"3q0=""#), "json: {json}");
    assert!(json.contains(r#""oColor":"BLUE""#), "json: {json}");

    let decoded: OptionalScalars = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(decoded.o_i32, Some(-42));
    assert_eq!(decoded.o_u32, Some(u32::MAX));
    assert_eq!(decoded.o_i64, Some(i64::MIN));
    assert_eq!(decoded.o_u64, Some(u64::MAX));
    assert_eq!(decoded.o_f32, Some(1.5));
    assert_eq!(decoded.o_f64, Some(-3.25));
    assert_eq!(decoded.o_bytes, Some(vec![0xDE, 0xAD]));
    assert_eq!(decoded.o_color, Some(Color::BLUE.into()));
}

#[test]
fn test_json_optional_scalars_unset_omitted() {
    // All-unset (None) → empty JSON object (skip_serializing_if).
    use crate::json_types::OptionalScalars;
    let msg = OptionalScalars::default();
    let json = serde_json::to_string(&msg).expect("serialize");
    assert_eq!(json, "{}");

    // Empty JSON → all None.
    let decoded: OptionalScalars = serde_json::from_str("{}").expect("deserialize");
    assert_eq!(decoded.o_i64, None);
    assert_eq!(decoded.o_u64, None);
    assert_eq!(decoded.o_f32, None);
    assert_eq!(decoded.o_color, None);
}

#[test]
fn test_json_optional_scalars_null_is_unset() {
    // proto3-JSON: null for an optional field → field not set (None).
    use crate::json_types::OptionalScalars;
    let json = r#"{"oI64": null, "oU64": null, "oF32": null, "oColor": null}"#;
    let decoded: OptionalScalars = serde_json::from_str(json).expect("deserialize");
    assert_eq!(decoded.o_i64, None);
    assert_eq!(decoded.o_u64, None);
    assert_eq!(decoded.o_f32, None);
    assert_eq!(decoded.o_color, None);
}

#[test]
fn test_json_optional_open_enum_integer_deserialize() {
    // opt_enum: open enum accepts integer value, including unknown.
    use crate::json_types::{Color, OptionalScalars};
    let decoded: OptionalScalars = serde_json::from_str(r#"{"oColor": 2}"#).unwrap();
    assert_eq!(decoded.o_color, Some(Color::GREEN.into()));
    // Unknown integer → EnumValue::Unknown.
    let decoded: OptionalScalars = serde_json::from_str(r#"{"oColor": 99}"#).unwrap();
    assert_eq!(decoded.o_color, Some(buffa::EnumValue::Unknown(99)));
}

// ── Mixed oneof + non-oneof fields (custom Deserialize) ─────────────────
// When a message has oneofs, a hand-generated Deserialize impl is emitted
// that must handle ALL fields, not just the oneof. Previously no test message
// had both oneof and non-oneof fields.

#[test]
fn test_json_mixed_oneof_and_fields_round_trip() {
    use crate::json_types::__buffa::oneof::mixed_oneof_and_fields::Choice as ChoiceOneof;
    use crate::json_types::{MixedOneofAndFields, Scalar};

    let msg = MixedOneofAndFields {
        id: 12345,
        tags: vec!["a".into(), "b".into()],
        counts: [("x".into(), 10)].into_iter().collect(),
        scalar: buffa::MessageField::some(Scalar {
            int32_val: 42,
            ..Default::default()
        }),
        dynamic: buffa::MessageField::some(buffa_types::google::protobuf::Value::from(3.14)),
        snake_case_field: 7,
        choice: Some(ChoiceOneof::Text("hello".into())),
        ..Default::default()
    };

    let json = serde_json::to_string(&msg).expect("serialize");
    // id is int64 → quoted string.
    assert!(json.contains(r#""id":"12345""#), "json: {json}");
    // json_name override used for serialization.
    assert!(json.contains(r#""snakeCaseField":7"#), "json: {json}");
    assert!(json.contains(r#""text":"hello""#), "json: {json}");
    assert!(json.contains(r#""dynamic":3.14"#), "json: {json}");

    let decoded: MixedOneofAndFields = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(decoded.id, 12345);
    assert_eq!(decoded.tags, vec!["a", "b"]);
    assert_eq!(decoded.counts.get("x"), Some(&10));
    assert_eq!(decoded.scalar.int32_val, 42);
    assert_eq!(decoded.dynamic.as_number(), Some(3.14));
    assert_eq!(decoded.snake_case_field, 7);
    assert_eq!(decoded.choice, Some(ChoiceOneof::Text("hello".into())));
}

#[test]
fn test_json_mixed_oneof_deserialize_proto_name_alias() {
    // Non-oneof fields in a custom-Deserialize message accept both
    // json_name and proto_name (covers the `json_name | proto_name` match arm).
    use crate::json_types::MixedOneofAndFields;
    // snake_case_field has json_name="snakeCaseField"; both should work.
    let decoded: MixedOneofAndFields = serde_json::from_str(r#"{"snake_case_field": 99}"#).unwrap();
    assert_eq!(decoded.snake_case_field, 99);
    let decoded: MixedOneofAndFields = serde_json::from_str(r#"{"snakeCaseField": 88}"#).unwrap();
    assert_eq!(decoded.snake_case_field, 88);
}

#[test]
fn test_json_mixed_value_field_null_forwarding() {
    // google.protobuf.Value: JSON null is a VALID value (NullValue),
    // not "field absent". The custom Deserialize must forward null to
    // Value's own Deserialize rather than skipping the field.
    use crate::json_types::MixedOneofAndFields;
    use buffa_types::google::protobuf::__buffa::oneof::value::Kind as KindOneof;
    use buffa_types::google::protobuf::NullValue;

    let decoded: MixedOneofAndFields = serde_json::from_str(r#"{"dynamic": null}"#).unwrap();
    assert!(decoded.dynamic.is_set(), "null should set the Value field");
    assert!(
        matches!(decoded.dynamic.kind, Some(KindOneof::NullValue(_))),
        "expected NullValue, got {:?}",
        decoded.dynamic.kind
    );

    // vs. absent field → MessageField unset.
    let decoded: MixedOneofAndFields = serde_json::from_str("{}").unwrap();
    assert!(!decoded.dynamic.is_set());
    let _ = NullValue::NULL_VALUE; // silence unused import if not needed
}

/// Text that would appear in a diagnostic that echoes one of the inputs of
/// [`test_json_wrong_kind_errors_omit_the_input`].
const WRONG_KIND_MARKERS: [&str; 5] = [
    "123456789",
    "1.5e",
    "true",
    "marker",
    "340282366920938463463374607431768211455",
];

fn assert_wrong_kinds_redacted<T: serde::de::DeserializeOwned>(field: &str, kinds: &[&str]) {
    for kind in kinds {
        let input = if field.is_empty() {
            kind.to_string()
        } else {
            format!(r#"{{"{field}":{kind}}}"#)
        };
        let text = match serde_json::from_str::<T>(&input) {
            Err(e) => e.to_string(),
            Ok(_) => panic!("{input} decoded"),
        };
        for marker in WRONG_KIND_MARKERS {
            assert!(
                !text.contains(marker),
                "error for {input} echoes {marker:?}: {text}"
            );
        }
    }
}

#[test]
fn test_json_wrong_kind_errors_omit_the_input() {
    use crate::json_types::{MixedOneofAndFields, Scalar, WithOneof, WrongKindFields};

    const INT: &str = "123456789";
    const FLOAT: &str = "-1.5e300";
    const BOOL: &str = "true";
    const STR: &str = r#""marker-secret""#;
    const SEQ: &str = "[]";
    const MAP: &str = "{}";
    let not_bool = [INT, FLOAT, STR, SEQ, MAP];
    let not_string = [INT, FLOAT, BOOL, SEQ, MAP];
    let not_array = [INT, FLOAT, BOOL, STR, MAP];
    let not_object = [INT, FLOAT, BOOL, STR, SEQ];

    // Singular fields of a derived and of a custom (oneof) `Deserialize`.
    assert_wrong_kinds_redacted::<Scalar>("boolVal", &not_bool);
    assert_wrong_kinds_redacted::<Scalar>("stringVal", &not_string);
    assert_wrong_kinds_redacted::<MixedOneofAndFields>("text", &not_string);
    assert_wrong_kinds_redacted::<WithOneof>("flag", &not_bool);
    // Optional, repeated and map positions.
    assert_wrong_kinds_redacted::<WrongKindFields>("oBool", &not_bool);
    assert_wrong_kinds_redacted::<WrongKindFields>("oString", &not_string);
    assert_wrong_kinds_redacted::<WrongKindFields>("flags", &not_array);
    assert_wrong_kinds_redacted::<WrongKindFields>("names", &not_array);
    assert_wrong_kinds_redacted::<MixedOneofAndFields>("tags", &not_array);
    assert_wrong_kinds_redacted::<WrongKindFields>("boolMap", &not_object);
    assert_wrong_kinds_redacted::<WrongKindFields>("labels", &not_object);
    assert_wrong_kinds_redacted::<WrongKindFields>("intKeyStrings", &not_object);
    // Elements and values.
    assert_wrong_kinds_redacted::<WrongKindFields>("flags", &[r#"["marker-secret"]"#]);
    assert_wrong_kinds_redacted::<WrongKindFields>("names", &["[true]", "[123456789]"]);
    assert_wrong_kinds_redacted::<MixedOneofAndFields>("tags", &["[-1.5e300]"]);
    assert_wrong_kinds_redacted::<WrongKindFields>("boolMap", &[r#"{"k":"marker-secret"}"#]);
    assert_wrong_kinds_redacted::<WrongKindFields>("labels", &[r#"{"k":true}"#]);
    assert_wrong_kinds_redacted::<WrongKindFields>("intKeyStrings", &[r#"{"1":123456789}"#]);
    // A message with a custom `Deserialize` given a non-object.
    assert_wrong_kinds_redacted::<MixedOneofAndFields>("", &not_object);
    assert_wrong_kinds_redacted::<WithOneof>("", &not_object);

    let de = serde::de::IntoDeserializer::<serde::de::value::Error>::into_deserializer(u128::MAX);
    let text = <MixedOneofAndFields as serde::Deserialize>::deserialize(de)
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default();
    assert!(text.contains("invalid type"), "{text}");
    assert!(!text.contains(WRONG_KIND_MARKERS[4]), "{text}");

    // `serde_json`'s `arbitrary_precision` feature hands a number to the
    // visitor as an object with this key; it is rejected as a number.
    let token = r#"{"$serde_json::private::Number":"1.5"}"#;
    let err = serde_json::from_str::<MixedOneofAndFields>(token).unwrap_err();
    assert!(err.to_string().starts_with("invalid type: number"), "{err}");
}

#[test]
fn typed_message_errors_keep_reader_and_parser_categories() {
    use crate::json_types::WithOneof;
    use std::io::{self, Read};

    struct BrokenReader;
    impl Read for BrokenReader {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
    }

    assert!(serde_json::from_reader::<_, WithOneof>(BrokenReader)
        .unwrap_err()
        .is_io());
    assert!(serde_json::from_str::<WithOneof>("").unwrap_err().is_eof());
    assert!(serde_json::from_str::<WithOneof>("{?")
        .unwrap_err()
        .is_syntax());
    let err = serde_json::from_str::<WithOneof>(r#""marker-secret""#).unwrap_err();
    assert!(err.is_data());
    assert!(!err.to_string().contains("marker-secret"));
}

#[test]
fn test_json_bool_and_string_containers_round_trip() {
    use crate::json_types::WrongKindFields;

    let json = r#"{"oBool":false,"oString":"","flags":[true,false],"names":["a",""],"boolMap":{"k":true},"labels":{"k":"v"},"intKeyStrings":{"-1":"x"}}"#;
    let decoded: WrongKindFields = serde_json::from_str(json).unwrap();
    assert_eq!(decoded.o_bool, Some(false));
    assert_eq!(decoded.o_string.as_deref(), Some(""));
    assert_eq!(decoded.flags, [true, false]);
    assert_eq!(decoded.names, ["a", ""]);
    assert_eq!(decoded.bool_map.get("k"), Some(&true));
    assert_eq!(decoded.labels.get("k").map(String::as_str), Some("v"));
    assert_eq!(
        decoded.int_key_strings.get(&-1).map(String::as_str),
        Some("x")
    );
    let back: WrongKindFields =
        serde_json::from_str(&serde_json::to_string(&decoded).unwrap()).unwrap();
    assert_eq!(back, decoded);

    // null keeps its meaning: unset for optional fields, empty for containers.
    let nulls = r#"{"oBool":null,"oString":null,"flags":null,"names":null,"boolMap":null,"labels":null,"intKeyStrings":null}"#;
    assert_eq!(
        serde_json::from_str::<WrongKindFields>(nulls).unwrap(),
        WrongKindFields::default()
    );
    // A null element or map value is still rejected.
    for json in [
        r#"{"flags":[null]}"#,
        r#"{"names":[null]}"#,
        r#"{"boolMap":{"k":null}}"#,
        r#"{"labels":{"k":null}}"#,
    ] {
        assert!(
            serde_json::from_str::<WrongKindFields>(json).is_err(),
            "{json}"
        );
    }
}

#[test]
fn messages_named_like_generated_helpers_round_trip() {
    use crate::json_types::{__buffa::oneof::_s, _S, _V};

    let json = r#"{"value":1,"items":[{"value":2,"text":"a"}],"visitor":{"value":3}}"#;
    let message: _S = serde_json::from_str(json).unwrap();
    assert!(matches!(&message.kind, Some(_s::Kind::Visitor(v)) if v.value == 3));
    let first: &_V = &message.items[0];
    assert_eq!(first.value, 2);
    assert_eq!(serde_json::to_string(&message).unwrap(), json);

    let json = r#"{"nested":{},"items":[{"byName":{"a":{}}}]}"#;
    let message: crate::json_types::__Visitor = serde_json::from_str(json).unwrap();
    assert!(message.items[0].by_name.contains_key("a"));
    assert_eq!(serde_json::to_string(&message).unwrap(), json);
}

#[test]
fn test_json_flattened_message_field() {
    use crate::json_types::Scalar;
    use buffa::{Inline, MessageField};

    #[derive(serde::Serialize, serde::Deserialize)]
    struct Outer {
        id: i32,
        #[serde(flatten)]
        boxed: MessageField<Scalar, Box<Scalar>>,
    }
    #[derive(serde::Serialize, serde::Deserialize)]
    struct OuterInline {
        id: i32,
        #[serde(flatten)]
        inline: MessageField<Scalar, Inline<Scalar>>,
    }

    let json = r#"{"id":1,"int32Val":2}"#;
    let outer: Outer = serde_json::from_str(json).unwrap();
    assert_eq!((outer.id, outer.boxed.int32_val), (1, 2));
    assert_eq!(serde_json::to_string(&outer).unwrap(), json);
    let outer: OuterInline = serde_json::from_str(json).unwrap();
    assert_eq!((outer.id, outer.inline.int32_val), (1, 2));
    assert_eq!(serde_json::to_string(&outer).unwrap(), json);
}

#[test]
fn test_json_nested_messages_fit_the_stack() {
    use crate::json_types::Deep;

    assert!(std::mem::size_of::<Deep>() > 3000);
    // Close to `serde_json`'s limit of 128 nested values.
    for (open, close, levels) in [
        (r#"{"singular":"#, "}", 125),
        (r#"{"member":"#, "}", 125),
        (r#"{"repeated":["#, "]}", 62),
        (r#"{"byName":{"":"#, "}}", 62),
        (r#"{"byNumber":{"1":"#, "}}", 62),
        (r#"{"list":{"items":["#, "]}}", 41),
    ] {
        let json = format!("{}{{}}{}", open.repeat(levels), close.repeat(levels));
        std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(move || serde_json::from_str::<Deep>(&json).map(drop))
            .unwrap()
            .join()
            .unwrap()
            .unwrap();
    }
}

#[test]
fn test_json_message_must_be_an_object_with_distinct_keys() {
    use crate::json_types::{MixedOneofAndFields, Scalar};

    assert!(serde_json::from_str::<Scalar>("[1]").is_err());
    assert!(serde_json::from_str::<Scalar>(r#"{"int32Val":1,"int32_val":1}"#).is_err());
    assert!(serde_json::from_str::<MixedOneofAndFields>(r#"{"id":1,"id":1}"#).is_err());
    assert!(serde_json::from_str::<MixedOneofAndFields>(r#"{"num":1,"num":null}"#).is_err());
}
