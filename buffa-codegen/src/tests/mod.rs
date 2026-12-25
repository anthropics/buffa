//! Unit tests for the codegen crate, organized by feature area.
//!
//! Shared descriptor-construction helpers live here; section-specific
//! helpers (proto2_file, json_config) live in their respective modules.

use crate::generated::descriptor::field_descriptor_proto::{Label, Type};
use crate::generated::descriptor::{
    DescriptorProto, EnumDescriptorProto, EnumValueDescriptorProto, FieldDescriptorProto,
    FileDescriptorProto, MessageOptions, OneofDescriptorProto,
};
use crate::*;

pub(super) fn proto3_file(name: &str) -> FileDescriptorProto {
    FileDescriptorProto {
        name: Some(name.to_string()),
        syntax: Some("proto3".to_string()),
        ..Default::default()
    }
}

pub(super) fn enum_value(name: &str, number: i32) -> EnumValueDescriptorProto {
    EnumValueDescriptorProto {
        name: Some(name.to_string()),
        number: Some(number),
        ..Default::default()
    }
}

pub(super) fn make_field(name: &str, number: i32, label: Label, ty: Type) -> FieldDescriptorProto {
    FieldDescriptorProto {
        name: Some(name.to_string()),
        number: Some(number),
        label: Some(label),
        r#type: Some(ty),
        ..Default::default()
    }
}

/// Concatenate all generated-file contents for snapshot-style assertions.
///
/// Each proto emits up to 5 content files + 1 `.mod.rs`; tests that
/// assert "the output contains substring X" don't care which file it
/// lands in.
pub(super) fn joined(files: &[GeneratedFile]) -> String {
    files
        .iter()
        .map(|f| f.content.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

mod comments;
mod custom_attributes;
mod debug_redact;
mod deprecation;
mod descriptor_text;
mod element_memory_limit;
mod excluded_refs;
mod feature_gating;
mod field_rule_warnings;
mod generation;
mod idiomatic_enums;
mod idiomatic_fields;
mod idiomatic_imports;
mod inferred_field_types;
mod json_codegen;
mod keyword_escaped_fields;
mod lifetime_anchor;
mod map_type;
mod naming;
mod owned_view_codegen;
mod plugin_response;
mod pointer_repr;
mod proto2;
mod reexports;
mod reflect_view;
mod repeated_type;
mod shared_corpus_context;
mod shared_pool;
mod size_arithmetic;
mod skip_debug;
mod table_codec;
mod view_codegen;

/// Wrap paths as `EnumType(Open)` feature overrides — the shape used by the
/// open-enum override tests.
pub(super) fn open_enum_overrides(paths: &[&str]) -> Vec<(String, FeatureOverride)> {
    paths
        .iter()
        .map(|p| {
            (
                (*p).to_string(),
                FeatureOverride::EnumType(EnumTypeOverride::Open),
            )
        })
        .collect()
}

#[test]
fn invalid_descriptor_identifiers_return_error_and_underscore_names_succeed() {
    use crate::generated::descriptor::{
        EnumDescriptorProto, EnumValueDescriptorProto, MethodDescriptorProto, OneofDescriptorProto,
        ServiceDescriptorProto,
    };

    let config = CodeGenConfig::default();

    let mut bad_msg = proto3_file("bad_msg.proto");
    bad_msg.message_type.push(DescriptorProto {
        name: Some("a-b".to_string()),
        ..Default::default()
    });
    assert!(generate(&[bad_msg], &["bad_msg.proto".to_string()], &config).is_err());

    let mut bad_field = proto3_file("bad_field.proto");
    bad_field.message_type.push(DescriptorProto {
        name: Some("Good".to_string()),
        field: vec![make_field(
            "a-b",
            1,
            Label::LABEL_OPTIONAL,
            Type::TYPE_INT32,
        )],
        ..Default::default()
    });
    assert!(generate(&[bad_field], &["bad_field.proto".to_string()], &config).is_err());

    let mut empty_field = proto3_file("empty_field.proto");
    empty_field.message_type.push(DescriptorProto {
        name: Some("Good".to_string()),
        field: vec![make_field("", 1, Label::LABEL_OPTIONAL, Type::TYPE_INT32)],
        ..Default::default()
    });
    assert!(generate(&[empty_field], &["empty_field.proto".to_string()], &config).is_err());

    let mut bad_enum = proto3_file("bad_enum.proto");
    bad_enum.enum_type.push(EnumDescriptorProto {
        name: Some("123Bad".to_string()),
        value: vec![EnumValueDescriptorProto {
            name: Some("OK".to_string()),
            number: Some(0),
            ..Default::default()
        }],
        ..Default::default()
    });
    assert!(generate(&[bad_enum], &["bad_enum.proto".to_string()], &config).is_err());

    let mut bad_eval = proto3_file("bad_eval.proto");
    bad_eval.enum_type.push(EnumDescriptorProto {
        name: Some("GoodEnum".to_string()),
        value: vec![EnumValueDescriptorProto {
            name: Some("BAD-VAL".to_string()),
            number: Some(0),
            ..Default::default()
        }],
        ..Default::default()
    });
    assert!(generate(&[bad_eval], &["bad_eval.proto".to_string()], &config).is_err());

    let mut empty_oneof = proto3_file("empty_oneof.proto");
    empty_oneof.message_type.push(DescriptorProto {
        name: Some("Good".to_string()),
        oneof_decl: vec![OneofDescriptorProto {
            name: Some(String::new()),
            ..Default::default()
        }],
        ..Default::default()
    });
    assert!(generate(&[empty_oneof], &["empty_oneof.proto".to_string()], &config).is_err());

    let mut bad_ext = proto3_file("bad_ext.proto");
    let mut ext = make_field("bad-ext", 100, Label::LABEL_OPTIONAL, Type::TYPE_INT32);
    ext.extendee = Some(".test.Good".to_string());
    bad_ext.extension.push(ext);
    assert!(generate(&[bad_ext], &["bad_ext.proto".to_string()], &config).is_err());

    let mut bad_svc = proto3_file("bad_svc.proto");
    bad_svc.service.push(ServiceDescriptorProto {
        name: Some("GoodSvc".to_string()),
        method: vec![MethodDescriptorProto {
            name: Some("bad-method".to_string()),
            ..Default::default()
        }],
        ..Default::default()
    });
    assert!(generate(&[bad_svc], &["bad_svc.proto".to_string()], &config).is_err());

    // Protoc-valid `_1`/`_2`/`_3` and bare `_` identifiers generate cleanly.
    let mut under_digits = proto3_file("underscore_digits.proto");
    let mut oneof_member = make_field("_2", 1, Label::LABEL_OPTIONAL, Type::TYPE_INT32);
    oneof_member.oneof_index = Some(0);
    under_digits.message_type.push(DescriptorProto {
        name: Some("UnderDigits".to_string()),
        field: vec![
            oneof_member,
            make_field("_3", 2, Label::LABEL_OPTIONAL, Type::TYPE_STRING),
        ],
        oneof_decl: vec![OneofDescriptorProto {
            name: Some("_1".to_string()),
            ..Default::default()
        }],
        ..Default::default()
    });
    let files = generate(
        &[under_digits],
        &["underscore_digits.proto".to_string()],
        &config,
    )
    .expect("_1/_2/_3 identifiers must generate cleanly");
    assert!(files
        .iter()
        .find(|f| f.name == "underscore_digits.rs")
        .unwrap()
        .content
        .contains("#[allow(non_snake_case)]"));
    for f in &files {
        syn::parse_file(&f.content).expect("valid Rust");
    }

    let mut bare_under_msg = proto3_file("bare_under_msg.proto");
    bare_under_msg.package = Some("_".to_string());
    bare_under_msg.message_type.push(DescriptorProto {
        name: Some("_".to_string()),
        field: vec![
            make_field("_", 1, Label::LABEL_OPTIONAL, Type::TYPE_INT32),
            make_field("__", 2, Label::LABEL_OPTIONAL, Type::TYPE_INT32),
        ],
        ..Default::default()
    });
    let files = generate(
        &[bare_under_msg],
        &["bare_under_msg.proto".to_string()],
        &config,
    )
    .expect("bare `_` message must generate cleanly");
    for f in &files {
        syn::parse_file(&f.content).expect("valid Rust");
    }

    let mut bare_under_enum = proto3_file("bare_under_enum.proto");
    bare_under_enum.package = Some("_".to_string());
    bare_under_enum.enum_type.push(EnumDescriptorProto {
        name: Some("_".to_string()),
        value: vec![EnumValueDescriptorProto {
            name: Some("_".to_string()),
            number: Some(0),
            ..Default::default()
        }],
        ..Default::default()
    });
    let files = generate(
        &[bare_under_enum],
        &["bare_under_enum.proto".to_string()],
        &config,
    )
    .expect("bare `_` enum must generate cleanly");
    for f in &files {
        syn::parse_file(&f.content).expect("valid Rust");
    }
}
