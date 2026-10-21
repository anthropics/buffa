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

/// The text of the top-level item whose line starts with `header` (for
/// example `pub struct MsgView<'a>`), up to its closing brace at column 0.
pub(super) fn item_text<'c>(content: &'c str, header: &str) -> &'c str {
    let start = content
        .find(&format!("\n{header}"))
        .unwrap_or_else(|| panic!("no line starting `{header}` in: {content}"));
    let item = &content[start + 1..];
    let end = item
        .find("\n}\n")
        .unwrap_or_else(|| panic!("`{header}` does not close: {item}"));
    &item[..end]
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
