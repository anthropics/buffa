//! What `DynamicMessage`'s `Debug` hides without a `debug_redact` option.

#![cfg(feature = "reflect")]

use std::sync::Arc;

use buffa_descriptor::generated::descriptor::field_descriptor_proto::{Label, Type};
use buffa_descriptor::generated::descriptor::{
    DescriptorProto, FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet, MessageOptions,
};
use buffa_descriptor::reflect::DynamicMessage;
use buffa_descriptor::{DescriptorPool, LinkOptions};

fn field(name: &str, number: i32, ty: Type) -> FieldDescriptorProto {
    FieldDescriptorProto {
        name: Some(name.into()),
        number: Some(number),
        label: Some(Label::LABEL_OPTIONAL),
        r#type: Some(ty),
        ..Default::default()
    }
}

/// The `Debug` output of a message named `Any` in `package`.
fn debug(package: &str, options: LinkOptions, wire: &[u8]) -> String {
    let repeated = Some(Label::LABEL_REPEATED);
    let entry = DescriptorProto {
        name: Some("MapEntry".into()),
        field: vec![
            field("key", 1, Type::TYPE_STRING),
            field("value", 2, Type::TYPE_STRING),
        ],
        options: MessageOptions {
            map_entry: Some(true),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    };
    let message = DescriptorProto {
        name: Some("Any".into()),
        field: vec![
            field("type_url", 1, Type::TYPE_STRING),
            field("value", 2, Type::TYPE_BYTES),
            FieldDescriptorProto {
                label: repeated,
                ..field("list", 3, Type::TYPE_STRING)
            },
            FieldDescriptorProto {
                label: repeated,
                type_name: Some(format!(".{package}.Any.MapEntry")),
                ..field("map", 4, Type::TYPE_MESSAGE)
            },
            field("count", 5, Type::TYPE_INT32),
        ],
        nested_type: vec![entry],
        ..Default::default()
    };
    let set = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            package: Some(package.into()),
            message_type: vec![message],
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut pool = DescriptorPool::with_link_options(options);
    pool.add_file_descriptor_set(set).unwrap();
    let index = pool.message_index(&format!("{package}.Any")).unwrap();
    let message = DynamicMessage::decode(Arc::new(pool), index, wire).unwrap();
    format!("{message:?}")
}

#[test]
fn an_any_shows_only_its_type_url() {
    for on in [false, true] {
        let options = LinkOptions::new().with_redacted_strings(on);
        let text = debug("google.protobuf", options, b"\x0a\x01t\x12\x01s");
        assert!(
            text.contains(r#"{1: String("t"), 2: [REDACTED]}"#),
            "{text}"
        );
    }
}

#[test]
fn other_strings_are_hidden_only_on_request() {
    let wire = b"\x0a\x01s\x12\x01s\x1a\x01s\x22\x06\x0a\x01k\x12\x01s\x28\x07";
    let text = debug("other", LinkOptions::new(), wire);
    assert!(!text.contains("REDACTED"), "{text}");

    let text = debug(
        "other",
        LinkOptions::new().with_redacted_strings(true),
        wire,
    );
    let want = "{1: [REDACTED], 2: [REDACTED], 3: [REDACTED], 4: [REDACTED], 5: I32(7)}";
    assert!(text.contains(want), "{text}");
}
