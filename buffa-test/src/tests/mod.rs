//! Integration tests grouped by proto file / feature area.
//!
//! All sub-modules share the generated code from `crate::basic`, `crate::proto2`,
//! etc. (included at the crate root via `include!`) and the helpers below.

#![allow(clippy::module_inception)]

use buffa::Message;

/// Round-trip encode → decode helper used across test modules.
pub(super) fn round_trip<M: Message>(msg: &M) -> M {
    let bytes = msg.encode_to_vec();
    M::decode(&mut bytes.as_slice()).expect("decode failed")
}

/// Encode field `num` as a varint with value `v` — used by closed-enum
/// unknown-value tests that need hand-built wire bytes.
pub(super) fn varint_field(num: u32, v: u64) -> Vec<u8> {
    use buffa::encoding::{encode_varint, Tag, WireType};
    let mut wire = Vec::new();
    Tag::new(num, WireType::Varint).encode(&mut wire);
    encode_varint(v, &mut wire);
    wire
}

/// Encode repeated unpacked occurrences of field `num`, one varint each.
pub(super) fn repeated_varint_field(num: u32, values: &[u64]) -> Vec<u8> {
    let mut wire = Vec::new();
    for value in values {
        wire.extend(varint_field(num, *value));
    }
    wire
}

/// Encode field `num` as a length-delimited record wrapping `payload`.
pub(super) fn length_delimited_field(num: u32, payload: &[u8]) -> Vec<u8> {
    use buffa::encoding::{encode_varint, Tag, WireType};
    let mut wire = Vec::new();
    Tag::new(num, WireType::LengthDelimited).encode(&mut wire);
    encode_varint(payload.len() as u64, &mut wire);
    wire.extend_from_slice(payload);
    wire
}

/// Encode field `num` as a packed varint payload.
pub(super) fn packed_field(num: u32, values: &[u64]) -> Vec<u8> {
    use buffa::encoding::encode_varint;
    let mut payload = Vec::new();
    for value in values {
        encode_varint(*value, &mut payload);
    }
    length_delimited_field(num, &payload)
}

/// Install the process-wide type registry the JSON tests resolve
/// `"[pkg.ext]"` keys against.
///
/// `set_type_registry` replaces the installed registry rather than merging
/// into it, and every test module runs as threads of one process. A module
/// that installed only its own entries would remove another module's while
/// that module's tests run, so every module that needs the registry calls
/// this helper, which registers all of them and installs once.
pub(super) fn install_type_registry() {
    use buffa::type_registry::{set_type_registry, TypeRegistry};

    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let mut reg = TypeRegistry::new();
        crate::extjson::__buffa::register_types(&mut reg);
        crate::groupext::__buffa::register_types(&mut reg);
        crate::strictjson::__buffa::register_types(&mut reg);
        crate::msgset::__buffa::register_types(&mut reg);
        set_type_registry(reg);
    });
}

mod any_type_url;
mod arbitrary_bytes;
mod basic;
mod box_type;
mod bytes_type;
mod closed_enum;
mod collision;
mod cross_ref;
mod debug_redact;
mod deprecated;
mod edge_cases;
#[cfg(has_edition_2024)]
mod editions_2024;
mod editions_enum_json;
mod element_memory_limit;
mod encode_as_option;
mod ext_options;
mod extensions;
mod extensions_json;
mod idiomatic_fields;
mod idiomatic_imports;
mod inline_field;
mod json;
mod json_private_key;
mod keyword;
mod keyword_collisions;
mod lazy_views;
mod map_omit_defaults;
mod map_type;
mod map_type_custom;
mod message_set;
mod mod_collision;
mod nesting;
mod nestpkg;
mod null_value_json;
mod oneof_struct_field_attr;
mod open_enums;
mod owned_view;
mod proto2;
mod proto3_semantics;
mod remote_derive_serde;
mod repeated_enum_json;
mod repeated_type;
mod rope_encode;
mod scoped_unknown_fields;
mod shared_pool;
mod skip_debug;
mod strict_json;
mod string_map;
mod string_type;
#[cfg(has_table_codec)]
mod table_codec;
mod textproto;
mod type_prefix;
mod unbox_oneof;
mod undecoded_fields;
mod utf8_validation;
mod view;
mod view_json;
mod with_setters;
mod wkt;
