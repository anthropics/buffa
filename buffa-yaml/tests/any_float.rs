//! The type registry is set once per process, so this test has its own binary.

use buffa_types::google::protobuf::{Any, BytesValue, DoubleValue, FloatValue};

#[test]
fn native_float_specials_in_any() {
    let mut reg = buffa::type_registry::TypeRegistry::new();
    buffa_types::register_wkt_types(&mut reg);
    buffa::type_registry::set_type_registry(reg);

    for (input, expected) in [
        (".inf", f64::INFINITY),
        ("-.inf", f64::NEG_INFINITY),
        (".nan", f64::NAN),
        ("1.25", 1.25),
        ("null", 0.0),
    ] {
        let yaml = format!("value: {input}\n'@type': {}\n", DoubleValue::TYPE_URL);
        let any: Any = buffa_yaml::from_str(&yaml).unwrap();
        let double = any.unpack_message::<DoubleValue>().unwrap().unwrap().value;

        let yaml = format!("'@type': {}\nvalue: {input}\n", FloatValue::TYPE_URL);
        let any: Any = buffa_yaml::from_str(&yaml).unwrap();
        let float = any.unpack_message::<FloatValue>().unwrap().unwrap().value;
        for actual in [double, f64::from(float)] {
            assert!(
                actual == expected || (actual.is_nan() && expected.is_nan()),
                "{input} became {actual}"
            );
        }
    }

    let yaml = format!(
        "'@type': {}\nvalue:\n  value: -.inf\n  '@type': example.org/google.protobuf.DoubleValue\n",
        Any::TYPE_URL
    );
    let outer: Any = buffa_yaml::from_str(&yaml).unwrap();
    let inner = outer.unpack_message::<Any>().unwrap().unwrap();
    let double = inner.unpack_message::<DoubleValue>().unwrap().unwrap();
    assert_eq!(double.value, f64::NEG_INFINITY);

    // "Infinity" would decode as base64 if the conversion applied to bytes.
    let yaml = format!("'@type': {}\nvalue: .inf\n", BytesValue::TYPE_URL);
    let any: Any = buffa_yaml::from_str(&yaml).unwrap();
    assert!(any
        .unpack_message::<BytesValue>()
        .unwrap()
        .unwrap()
        .value
        .is_empty());
}
