use crate::utf8test::*;
use buffa::{Message, MessageView};

macro_rules! bytes_defaults_test {
    ($test:ident, $module:ident) => {
        #[test]
        fn $test() {
            use crate::$module::__buffa::view::RequiredBytesDefaultsView;
            use crate::$module::RequiredBytesDefaults;

            let mut msg = RequiredBytesDefaults::default();
            assert_eq!(&msg.raw_text[..], "café\n".as_bytes());
            assert_eq!(&msg.blob[..], &[0, 255]);
            assert_eq!(msg.checked, "checked");
            let wire = msg.encode_to_vec();
            assert_eq!(
                RequiredBytesDefaults::decode_from_slice(&wire).unwrap(),
                msg
            );

            // LEGACY_REQUIRED defaults reach the view too, including the
            // string normalized to bytes.
            let view = RequiredBytesDefaultsView::decode_view(&[]).unwrap();
            assert_eq!(view.raw_text, "café\n".as_bytes());
            assert_eq!(view.blob, &[0, 255]);
            assert_eq!(view.checked, "checked");
            assert_eq!(view.to_owned_message().unwrap(), msg);

            msg.raw_text = Default::default();
            msg.blob = Default::default();
            msg.checked.clear();
            msg.clear();
            assert_eq!(msg, RequiredBytesDefaults::default());
        }
    };
}

bytes_defaults_test!(vec_bytes_defaults_for_mapped_strings, utf8test);
bytes_defaults_test!(bytes_defaults_for_mapped_strings, utf8_bytes);

#[test]
fn none_fields_are_vec_u8() {
    // Compile-time type check: raw fields are Vec<u8>, validated is String.
    let msg = StringNoValidation {
        raw_name: Some(b"hello".to_vec()),
        validated_name: Some("world".to_string()),
        raw_tags: vec![b"a".to_vec(), b"b".to_vec()],
        raw_comment: Some(b"comment".to_vec()),
        raw_labels: [(b"k".to_vec(), b"v".to_vec())].into_iter().collect(),
        ..Default::default()
    };
    // Round-trip preserves bytes.
    let decoded = StringNoValidation::decode_from_slice(&msg.encode_to_vec()).unwrap();
    assert_eq!(decoded.raw_name, Some(b"hello".to_vec()));
    assert_eq!(decoded.validated_name, Some("world".to_string()));
    assert_eq!(decoded.raw_tags, vec![b"a".to_vec(), b"b".to_vec()]);
    assert_eq!(decoded.raw_comment, Some(b"comment".to_vec()));
    assert_eq!(decoded.raw_labels.get(&b"k".to_vec()), Some(&b"v".to_vec()));
}

#[test]
fn none_accepts_invalid_utf8() {
    // Manually construct wire bytes with an invalid UTF-8 sequence in raw_name.
    // Field 1 (raw_name), wire type 2 (length-delimited), 2 bytes: 0xFF 0xFE.
    let wire = [0x0A, 0x02, 0xFF, 0xFE];
    let decoded = StringNoValidation::decode_from_slice(&wire).unwrap();
    assert_eq!(decoded.raw_name, Some(vec![0xFF, 0xFE]));
}

#[test]
fn verify_rejects_invalid_utf8() {
    // Same bytes, but targeting field 2 (validated_name, VERIFY).
    let wire = [0x12, 0x02, 0xFF, 0xFE];
    let result = StringNoValidation::decode_from_slice(&wire);
    assert!(matches!(result, Err(buffa::DecodeError::InvalidUtf8)));
}

#[test]
fn view_none_fields_are_byte_slices() {
    let msg = StringNoValidation {
        raw_name: Some(b"hello".to_vec()),
        validated_name: Some("world".to_string()),
        ..Default::default()
    };
    let bytes = msg.encode_to_vec();
    let view = __buffa::view::StringNoValidationView::decode_view(&bytes).unwrap();
    // raw_name is Option<&[u8]>, validated_name is Option<&str>.
    let raw: Option<&[u8]> = view.raw_name;
    let validated: Option<&str> = view.validated_name;
    assert_eq!(raw, Some(&b"hello"[..]));
    assert_eq!(validated, Some("world"));
}

#[test]
fn view_none_accepts_invalid_utf8() {
    let wire = [0x0A, 0x02, 0xFF, 0xFE];
    let view = __buffa::view::StringNoValidationView::decode_view(&wire).unwrap();
    assert_eq!(view.raw_name, Some(&[0xFF, 0xFE][..]));
}

#[test]
fn oneof_none_variant_is_vec_u8() {
    use crate::utf8test::__buffa::oneof::oneof_no_validation::Content as ContentOneof;
    let msg = OneofNoValidation {
        content: Some(ContentOneof::RawText(b"bytes".to_vec())),
        ..Default::default()
    };
    let decoded = OneofNoValidation::decode_from_slice(&msg.encode_to_vec()).unwrap();
    assert_eq!(
        decoded.content,
        Some(ContentOneof::RawText(b"bytes".to_vec()))
    );
}

#[test]
fn user_can_validate_or_trust() {
    // Demonstrate the explicit-at-call-site pattern.
    let msg = StringNoValidation {
        raw_name: Some(b"valid utf-8".to_vec()),
        ..Default::default()
    };
    let decoded = StringNoValidation::decode_from_slice(&msg.encode_to_vec()).unwrap();
    let raw_bytes = decoded.raw_name.unwrap();
    // Option 1: checked (same cost as VERIFY would have been).
    let s = std::str::from_utf8(&raw_bytes).unwrap();
    assert_eq!(s, "valid utf-8");
    // Option 2: unchecked (caller asserts validity — the 11% win).
    // SAFETY: we just constructed this from valid UTF-8 above.
    let s = unsafe { std::str::from_utf8_unchecked(&raw_bytes) };
    assert_eq!(s, "valid utf-8");
}

#[test]
fn view_to_dynamic_keeps_string_that_is_not_utf8() {
    use crate::vtable_unvalidated_string::{Name, NameView};
    use buffa_descriptor::reflect::ReflectMessage;

    let msg = Name {
        raw: Some(vec![0xFF]),
        checked: Some("valid".to_string()),
        ..Default::default()
    };
    let wire = msg.encode_to_vec();
    let dynamic = NameView::decode_view(&wire).unwrap().to_dynamic();
    assert_eq!(
        Name::decode_from_slice(&dynamic.encode_to_vec()).unwrap(),
        msg
    );
}

#[test]
fn to_dynamic_keeps_the_messages_around_an_undecodable_field() {
    use crate::vtable_unvalidated_string::{Name, NameView};
    use buffa_descriptor::reflect::ReflectMessage;

    // A `raw` that isn't UTF-8, and an `alias` extension that is cut off.
    for field in [&[0x0A, 1, 0xFF][..], &[0xA2, 0x06, 1, 0x08]] {
        let inner = Name::decode_from_slice(field).unwrap();
        let msg = Name {
            child: inner.clone().into(),
            children: vec![inner.clone()],
            by_key: [("key".to_string(), inner)].into_iter().collect(),
            ..Default::default()
        };
        let wire = msg.encode_to_vec();
        let view = NameView::decode_view(&wire).unwrap();
        for dynamic in [msg.to_dynamic(), view.to_dynamic()] {
            assert!(dynamic.unknown_fields().is_empty());
            assert_eq!(dynamic.encode_to_vec(), wire);
        }
    }
}

#[test]
fn reflected_json_matches_generated_bytes_for_owned_messages_and_views() {
    use crate::vtable_unvalidated_string::{Name, NameView, FILE_DESCRIPTOR_SET_BYTES};
    use buffa_descriptor::reflect::{DynamicMessage, ReflectMessage};
    use buffa_descriptor::DescriptorPool;
    use std::sync::Arc;

    let msg = Name {
        raw: Some(b"abc".to_vec()),
        checked: Some("abc".into()),
        tags: vec![b"abc".to_vec()],
        ..Default::default()
    };
    let json = serde_json::to_value(&msg).unwrap();
    assert_eq!(
        json,
        serde_json::json!({"raw":"YWJj", "checked":"abc", "tags":["YWJj"]})
    );
    let wire = msg.encode_to_vec();
    let view = NameView::decode_view(&wire).unwrap();
    for snapshot in [msg.to_dynamic(), view.to_dynamic()] {
        assert_eq!(serde_json::to_value(&snapshot).unwrap(), json);
        let parse = |s: &str| {
            DynamicMessage::from_json(Arc::clone(snapshot.pool()), snapshot.message_index(), s)
        };
        assert_eq!(
            parse(&json.to_string())
                .unwrap()
                .to_message::<Name>()
                .unwrap(),
            msg
        );
        assert!(parse(r#"{"raw":"/w=="}"#).is_err());
        assert!(parse(r#"{"raw":"!!!"}"#).is_err());
        assert_eq!(parse(r#"{"raw":null}"#).unwrap().to_json().unwrap(), "{}");
    }

    // The exported schema is unchanged. A pool without the codegen option
    // still reads the same wire bytes as ordinary strings.
    let pool = Arc::new(DescriptorPool::decode(FILE_DESCRIPTOR_SET_BYTES).unwrap());
    let idx = pool
        .message_index("vtable_unvalidated_string.Name")
        .unwrap();
    let plain = DynamicMessage::from_message(&msg, pool, idx);
    assert_eq!(serde_json::to_value(plain).unwrap()["raw"], "abc");
}

#[test]
fn json_none_fields_base64_encode() {
    use buffa_descriptor::reflect::{DynamicMessage, Reflectable};
    // With strict_utf8_mapping, NONE string fields are Vec<u8> and
    // JSON-serialize as base64 (the proto3 JSON encoding for bytes).
    let msg = StringNoValidation {
        raw_name: Some(b"hello".to_vec()),
        validated_name: Some("world".to_string()),
        raw_labels: [(b"k".to_vec(), b"v".to_vec())].into_iter().collect(),
        ..Default::default()
    };
    let json = serde_json::to_string(&msg).unwrap();
    // "hello" base64 = "aGVsbG8=", "world" stays literal (VERIFY field),
    // "k" = "aw==", "v" = "dg==".
    assert!(json.contains(r#""rawName":"aGVsbG8=""#), "json: {json}");
    assert!(json.contains(r#""validatedName":"world""#), "json: {json}");
    assert!(
        json.contains(r#""rawLabels":{"aw==":"dg=="}"#),
        "json: {json}"
    );
    // Round-trip.
    let decoded: StringNoValidation = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded.raw_name, Some(b"hello".to_vec()));
    assert_eq!(decoded.validated_name, Some("world".to_string()));
    assert_eq!(decoded.raw_labels.get(&b"k".to_vec()), Some(&b"v".to_vec()));
    let snapshot = msg.reflect().to_dynamic();
    assert_eq!(
        serde_json::to_value(&snapshot).unwrap(),
        serde_json::to_value(&msg).unwrap()
    );
    let parsed =
        DynamicMessage::from_json(snapshot.pool().clone(), snapshot.message_index(), &json)
            .unwrap();
    assert_eq!(parsed.to_message::<StringNoValidation>().unwrap(), msg);
}

#[test]
fn json_none_bytes_key_map_values_use_proto_json_and_reject_null() {
    use buffa_types::google::protobuf::{
        BoolValue, Int32Value, StringValue, Timestamp, UInt32Value, Value,
    };

    let msg = WrapperMapNoValidation {
        flags: [(b"key".to_vec(), BoolValue::from(true))]
            .into_iter()
            .collect(),
        counts: [(b"key".to_vec(), Int32Value::from(7))]
            .into_iter()
            .collect(),
        labels: [(b"key".to_vec(), StringValue::from("value"))]
            .into_iter()
            .collect(),
        totals: [(b"key".to_vec(), UInt32Value::from(9))]
            .into_iter()
            .collect(),
        stamps: [(b"key".to_vec(), Timestamp::from_unix_secs(1))]
            .into_iter()
            .collect(),
        values: [(b"key".to_vec(), Value::null())].into_iter().collect(),
        ..Default::default()
    };
    let json = serde_json::to_value(&msg).unwrap();
    assert_eq!(json["flags"]["a2V5"], serde_json::json!(true));
    assert_eq!(json["counts"]["a2V5"], serde_json::json!(7));
    assert_eq!(json["labels"]["a2V5"], serde_json::json!("value"));
    assert_eq!(json["totals"]["a2V5"], serde_json::json!(9));
    assert_eq!(
        json["stamps"]["a2V5"],
        serde_json::json!("1970-01-01T00:00:01Z")
    );

    let decoded: WrapperMapNoValidation = serde_json::from_value(json).unwrap();
    assert!(decoded.flags.get(&b"key".to_vec()).unwrap().value);
    assert_eq!(decoded.counts.get(&b"key".to_vec()).unwrap().value, 7);
    assert_eq!(decoded.labels.get(&b"key".to_vec()).unwrap().value, "value");
    assert_eq!(decoded.totals.get(&b"key".to_vec()).unwrap().value, 9);
    assert_eq!(decoded.stamps.get(&b"key".to_vec()).unwrap().seconds, 1);
    assert!(decoded.values.get(&b"key".to_vec()).unwrap().is_null());

    for input in [
        r#"{"flags":{"a2V5":null}}"#,
        r#"{"counts":{"a2V5":null}}"#,
        r#"{"labels":{"a2V5":null}}"#,
        r#"{"totals":{"a2V5":null}}"#,
        r#"{"stamps":{"a2V5":null}}"#,
    ] {
        assert!(
            serde_json::from_str::<WrapperMapNoValidation>(input).is_err(),
            "null wrapper map values must be rejected: {input}"
        );
    }
}
