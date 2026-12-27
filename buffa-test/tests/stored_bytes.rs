//! Decoding the bytes that an `Any` or an extension holds under the
//! element-memory limit.
//!
//! The caller of such a decode often cannot pass limits or receive an error, so
//! valid data has to fit, and data that does not fit must not look empty.

use std::mem::size_of;

use buffa::text::{decode_from_str, encode_to_string, encode_to_string_pretty};
use buffa::type_registry::{set_type_registry, TypeRegistry};
use buffa::{
    DecodeError, DecodeOptions, ExtensionSet, Message, UnknownField, UnknownFieldData,
    DEFAULT_ELEMENT_MEMORY_LIMIT,
};
use buffa_test::stored_bytes::{__buffa::ext, item, Carrier, Item, Items, Nest, Small, Wide};
use buffa_types::google::protobuf::Any;

const ITEMS_URL: &str = "type.googleapis.com/test.storedbytes.Items";
const NEST_URL: &str = "type.googleapis.com/test.storedbytes.Nest";

fn register_types() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let mut registry = TypeRegistry::new();
        buffa_test::stored_bytes::__buffa::register_types(&mut registry);
        buffa_test::extjson::__buffa::register_types(&mut registry);
        buffa_types::register_wkt_types(&mut registry);
        set_type_registry(registry);
    });
}

fn small_item(n: i32) -> Item {
    Item {
        kind: Some(item::Kind::from(Small {
            n: Some(n),
            ..Default::default()
        })),
        ..Default::default()
    }
}

fn wide_item() -> Item {
    Item {
        kind: Some(item::Kind::from(Wide {
            s7: Some("x".into()),
            ..Default::default()
        })),
        ..Default::default()
    }
}

/// A list whose elements fit the default limit, but not together with the
/// messages in their oneofs.
fn small_items() -> Vec<Item> {
    let n = DEFAULT_ELEMENT_MEMORY_LIMIT / (size_of::<Item>() + size_of::<Small>()) + 1;
    assert!(n * size_of::<Item>() < DEFAULT_ELEMENT_MEMORY_LIMIT);
    vec![small_item(1); n]
}

/// As `small_items`, but the decoded size is about 150 times the encoded size.
fn wide_items() -> Vec<Item> {
    vec![wide_item(); 100_000]
}

fn any_of(items: Vec<Item>) -> Any {
    let items = Items {
        items,
        ..Default::default()
    };
    Any::pack(&items, ITEMS_URL)
}

#[test]
fn any_with_many_small_oneof_messages_is_expanded() {
    register_types();
    let items = small_items();
    let n = items.len();
    let any = any_of(items);

    let text = encode_to_string(&any);
    assert_eq!(text.matches("small {n: 1}").count(), n);

    let json = serde_json::to_value(&any).unwrap();
    assert_eq!(json["items"].as_array().unwrap().len(), n);
}

#[test]
fn any_over_the_limit_keeps_its_bytes_in_text_and_fails_in_json() {
    register_types();
    let any = any_of(wide_items());

    let text = encode_to_string(&any);
    assert!(text.starts_with(&format!("type_url: \"{ITEMS_URL}\" value: \"")));
    assert_eq!(decode_from_str::<Any>(&text).unwrap(), any);

    let err = serde_json::to_value(&any).unwrap_err().to_string();
    assert!(err.contains("(the limit is 33554432 bytes)"), "{err}");
}

/// Only the outermost value gets a limit that scales with its length.
#[test]
fn any_over_the_default_limit_inside_an_any_is_not_expanded() {
    register_types();
    // Expanded if it is the outermost value.
    let inner = any_of(small_items());
    let nest = Nest {
        any: Some(inner.clone()).into(),
        ..Default::default()
    };
    let outer = Any::pack(&nest, NEST_URL);

    let inner_text = encode_vanilla(&inner);
    let text = encode_to_string(&outer);
    assert!(text == format!("[{NEST_URL}] {{any {{{inner_text}}}}}"));
    assert!(decode_from_str::<Any>(&text).unwrap() == outer);

    let err = serde_json::to_value(&outer).unwrap_err().to_string();
    assert!(err.contains("(the limit is 33554432 bytes)"), "{err}");
}

/// The `type_url` and `value` fields of `any` as text.
fn encode_vanilla(any: &Any) -> String {
    let mut value = String::new();
    buffa::text::escape_bytes(&any.value, &mut value).unwrap();
    format!("type_url: \"{}\" value: {value}", any.type_url)
}

#[test]
fn values_over_the_limit_are_written_in_pretty_mode() {
    register_types();
    let any = any_of(wide_items());
    let nest = Nest {
        any: Some(any.clone()).into(),
        ..Default::default()
    };
    let fields = encode_vanilla(&any).replace(" value", "\n  value");
    assert!(encode_to_string_pretty(&nest) == format!("any {{\n  {fields}\n}}\n"));

    let [(_, mut carrier), ..] = carriers_over_the_limit();
    carrier.set_extension(&ext::LIST, vec![small_item(1)]);
    let text = encode_to_string_pretty(&carrier);
    assert!(text.starts_with("x: 7\n[test.storedbytes.single]: \""));
    assert!(text.ends_with("\"\n[test.storedbytes.list] {\n  small {\n    n: 1\n  }\n}\n"));
}

/// `any_encode_text` called with a name that the caller wrote.
#[test]
fn any_over_the_limit_is_a_bytes_literal_after_a_hand_written_name() {
    let any = any_of(wide_items());
    let mut text = String::new();
    let mut encoder = buffa::text::TextEncoder::new(&mut text);
    encoder.write_extension_name("x").unwrap();
    buffa::type_registry::any_encode_text::<Items>(&any.value, &mut encoder).unwrap();
    let mut value = String::new();
    buffa::text::escape_bytes(&any.value, &mut value).unwrap();
    assert!(text == format!("[x]: {value}"));
}

#[test]
fn corrupt_any_still_prints_an_empty_body() {
    register_types();
    let any = Any {
        type_url: ITEMS_URL.into(),
        value: vec![0x0A, 0x05].into(),
        ..Default::default()
    };
    assert_eq!(encode_to_string(&any), format!("[{ITEMS_URL}] {{}}"));
}

#[test]
fn extensions_with_many_small_oneof_messages_are_complete() {
    register_types();
    let items = small_items();
    let n = items.len();
    let mut carrier = Carrier::default();
    carrier.set_extension(
        &ext::SINGLE,
        Items {
            items: items.clone(),
            ..Default::default()
        },
    );
    carrier.set_extension(&ext::LIST, items);

    assert_eq!(carrier.extension(&ext::SINGLE).unwrap().items.len(), n);
    assert_eq!(carrier.extension(&ext::LIST).len(), n);
    let text = encode_to_string(&carrier);
    assert_eq!(text.matches("small {n: 1}").count(), 2 * n);
    let json = serde_json::to_value(&carrier).unwrap();
    assert_eq!(json["[test.storedbytes.list]"].as_array().unwrap().len(), n);
}

/// The four shapes of a message extension, each over the limit: singular and
/// repeated, with and without group encoding.
fn carriers_over_the_limit() -> [(&'static str, Carrier); 4] {
    use buffa_test::stored_bytes::{group_item, GroupItem, GroupItems};

    let mut carriers = [(); 4].map(|()| Carrier {
        x: Some(7),
        ..Default::default()
    });
    let items = Items {
        items: wide_items(),
        ..Default::default()
    };
    carriers[0].set_extension(&ext::SINGLE, items);
    carriers[1].set_extension(&ext::LIST, wide_items());
    let items = GroupItems {
        items: wide_items(),
        ..Default::default()
    };
    carriers[2].set_extension(&ext::GROUPITEMS, items);
    let item = GroupItem {
        kind: Some(group_item::Kind::from(Wide {
            s7: Some("x".into()),
            ..Default::default()
        })),
        ..Default::default()
    };
    carriers[3].set_extension(&ext::GROUPITEM, vec![item; 100_000]);
    let mut names = ["single", "list", "groupitems", "groupitem"].into_iter();
    carriers.map(|carrier| (names.next().unwrap(), carrier))
}

#[test]
fn extension_over_the_limit_keeps_its_bytes_in_text_and_fails_in_json() {
    register_types();
    for (name, carrier) in carriers_over_the_limit() {
        // The records of the extension, as the extendee encodes them.
        let records = Carrier {
            x: None,
            ..carrier.clone()
        }
        .encode_to_vec();
        let mut literal = String::new();
        buffa::text::escape_bytes(&records, &mut literal).unwrap();
        let text = encode_to_string(&carrier);
        assert!(
            text == format!("x: 7 [test.storedbytes.{name}]: {literal}"),
            "{name}"
        );
        assert!(decode_from_str::<Carrier>(&text).is_err(), "{name}");

        let err = serde_json::to_value(&carrier).unwrap_err().to_string();
        assert!(
            err.contains("(the limit is 33554432 bytes)"),
            "{name}: {err}"
        );
        assert!(err.contains("extension_with_options"), "{name}: {err}");
    }
}

#[test]
fn extension_with_options_reports_a_value_over_the_limit() {
    let [(_, single), (_, list), ..] = carriers_over_the_limit();
    let default = DecodeOptions::new();
    let unlimited = DecodeOptions::new().with_element_memory_limit(usize::MAX);
    let over = DecodeError::ElementMemoryLimitExceeded;

    assert_eq!(single.extension(&ext::SINGLE), None);
    let read = |options| single.extension_with_options(&ext::SINGLE, options);
    assert_eq!(read(&default).unwrap_err(), over);
    assert_eq!(read(&unlimited).unwrap().unwrap().items.len(), 100_000);

    assert!(list.extension(&ext::LIST).len() < 100_000);
    let read = |options| list.extension_with_options(&ext::LIST, options);
    assert_eq!(read(&default).unwrap_err(), over);
    assert_eq!(read(&unlimited).unwrap().len(), 100_000);

    // Only a limit is an error: an absent or malformed value reads as before.
    let mut carrier = Carrier::default();
    let read = |carrier: &Carrier| carrier.extension_with_options(&ext::SINGLE, &default);
    assert_eq!(read(&carrier), Ok(None));
    carrier.unknown_fields_mut().push(UnknownField {
        number: ext::SINGLE.number(),
        data: UnknownFieldData::LengthDelimited(vec![0x0A, 0x05]),
    });
    assert_eq!(read(&carrier), Ok(None));
}

#[test]
fn extension_with_options_reports_the_recursion_and_unknown_field_limits() {
    let deep = small_item(1);
    let mut unknown = Item::default();
    for number in [50, 51] {
        unknown.unknown_fields_mut().push(UnknownField {
            number,
            data: UnknownFieldData::Varint(1),
        });
    }
    let no_depth = DecodeOptions::new().with_recursion_limit(0);
    let one_unknown = DecodeOptions::new().with_unknown_field_limit(1);
    for (item, options, error) in [
        (deep, no_depth, DecodeError::RecursionLimitExceeded),
        (unknown, one_unknown, DecodeError::UnknownFieldLimitExceeded),
    ] {
        let mut carrier = Carrier::default();
        let list = vec![item.clone(), Item::default()];
        carrier.set_extension(&ext::LIST, list.clone());
        assert_eq!(carrier.extension(&ext::LIST), list);
        assert_eq!(
            carrier.extension_with_options(&ext::LIST, &options),
            Err(error.clone())
        );
        let items = Items {
            items: vec![item],
            ..Default::default()
        };
        carrier.set_extension(&ext::SINGLE, items);
        assert_eq!(
            carrier.extension_with_options(&ext::SINGLE, &options),
            Err(error)
        );
    }
}

/// `extension`, JSON and text skip an element that is nested too deeply.
#[test]
fn extension_skips_an_element_over_the_recursion_limit() {
    use buffa_test::extjson::{__buffa::ext::VALUES, Carrier};
    use buffa_types::google::protobuf::{ListValue, Value};

    register_types();
    let mut deep = Value::from(1.0);
    for _ in 0..buffa::RECURSION_LIMIT {
        deep = Value::from(ListValue::from_iter([deep]));
    }
    let mut carrier = Carrier::default();
    carrier.set_extension(&VALUES, vec![Value::from(1.0), deep, Value::from(2.0)]);
    assert_eq!(
        carrier.extension(&VALUES),
        [Value::from(1.0), Value::from(2.0)]
    );
    assert_eq!(
        encode_to_string(&carrier),
        "[buffa.test.extjson.values] {number_value: 1} \
         [buffa.test.extjson.values] {number_value: 2}"
    );
    assert_eq!(
        serde_json::to_value(&carrier).unwrap(),
        serde_json::json!({ "[buffa.test.extjson.values]": [1.0, 2.0] })
    );
    assert_eq!(
        carrier.extension_with_options(&VALUES, &DecodeOptions::new()),
        Err(DecodeError::RecursionLimitExceeded)
    );
}

/// A record of another wire type is skipped also after elements that use the
/// whole limit. A malformed message is charged, and skipped if that fits.
#[test]
fn malformed_extension_record_is_skipped_when_the_limit_is_used_up() {
    let mut carrier = Carrier::default();
    let list = vec![Item::default(); 2];
    carrier.set_extension(&ext::LIST, list.clone());
    let options = DecodeOptions::new().with_element_memory_limit(2 * size_of::<Item>());
    for data in [
        UnknownFieldData::Varint(1),
        UnknownFieldData::LengthDelimited(vec![0xFF]),
    ] {
        let mut carrier = carrier.clone();
        carrier.unknown_fields_mut().push(UnknownField {
            number: ext::LIST.number(),
            data,
        });
        assert_eq!(carrier.extension(&ext::LIST), list);
        let larger = DecodeOptions::new().with_element_memory_limit(3 * size_of::<Item>());
        assert_eq!(
            carrier.extension_with_options(&ext::LIST, &larger),
            Ok(list.clone())
        );
    }
    carrier.unknown_fields_mut().push(UnknownField {
        number: ext::LIST.number(),
        data: UnknownFieldData::Varint(1),
    });
    assert_eq!(
        carrier.extension_with_options(&ext::LIST, &options),
        Ok(list)
    );
}

#[test]
fn scalar_extension_is_not_charged() {
    use buffa_test::extjson::{__buffa::ext::NUMS, Carrier};

    let mut carrier = Carrier::default();
    carrier.unknown_fields_mut().push(UnknownField {
        number: NUMS.number(),
        data: UnknownFieldData::LengthDelimited(vec![1, 2]),
    });
    let options = DecodeOptions::new().with_element_memory_limit(0);
    assert_eq!(
        carrier.extension_with_options(&NUMS, &options),
        Ok(vec![1, 2])
    );
}

#[test]
fn any_with_a_large_struct_serializes_as_json() {
    use buffa_types::google::protobuf::{ListValue, Struct, Value};

    register_types();
    let n = 600_000;
    let empty = || Value::from(ListValue::default());
    let list = Value::from(ListValue::from_iter((0..n).map(|_| empty())));
    let value = Struct::from_iter([("list", list)]);
    assert_eq!(
        Struct::decode_from_slice(&value.encode_to_vec()).unwrap_err(),
        DecodeError::ElementMemoryLimitExceeded
    );
    let any = Any::pack(&value, Struct::TYPE_URL);
    let json = serde_json::to_value(&any).unwrap();
    assert_eq!(json["value"]["list"].as_array().unwrap().len(), n);
}
