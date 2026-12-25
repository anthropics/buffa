//! YAML has the limit on nested `Any` values and extensions that JSON has.
//!
//! The registry is set once per process, so this binary holds a single test.

use buffa_types::google::protobuf::Any;

#[test]
fn nested_any_values_are_refused_past_ten_levels() {
    let mut reg = buffa::type_registry::TypeRegistry::new();
    buffa_types::register_wkt_types(&mut reg);
    buffa::type_registry::set_type_registry(reg);

    let nest = |levels: usize| {
        let open = format!("{{\"@type\": \"{}\", value: ", Any::TYPE_URL);
        format!("{}{{}}{}", open.repeat(levels), "}".repeat(levels))
    };
    buffa_yaml::from_str::<Any>(&nest(10)).expect("within the cap");
    let err = buffa_yaml::from_str::<Any>(&nest(11)).unwrap_err();
    assert!(
        err.to_string().starts_with("YAML deserialization failed"),
        "{err}"
    );
    // Check the cause before the public YAML boundary removes carrier text.
    let cause = serde_norway::from_str::<Any>(&nest(11)).unwrap_err();
    assert!(
        cause.to_string().contains("deeper than 10 levels"),
        "{cause}"
    );
}
