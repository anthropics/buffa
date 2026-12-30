//! View type codegen: struct fields, repeated views, oneof views.

use super::*;

// -----------------------------------------------------------------------
// View codegen tests
// -----------------------------------------------------------------------

#[test]
fn test_view_explicit_presence_scalar_is_option() {
    // proto3 optional: synthetic oneof wrapping a single field.
    let mut file = proto3_file("opt_scalar.proto");
    file.message_type.push(DescriptorProto {
        name: Some("Msg".to_string()),
        field: vec![FieldDescriptorProto {
            name: Some("value".to_string()),
            number: Some(1),
            label: Some(Label::LABEL_OPTIONAL),
            r#type: Some(Type::TYPE_INT32),
            proto3_optional: Some(true),
            oneof_index: Some(0),
            ..Default::default()
        }],
        oneof_decl: vec![OneofDescriptorProto {
            name: Some("_value".to_string()),
            ..Default::default()
        }],
        ..Default::default()
    });
    let files = generate(
        &[file],
        &["opt_scalar.proto".to_string()],
        &CodeGenConfig::default(),
    )
    .expect("should generate");
    let content = &joined(&files);
    // View struct field should be Option<i32>.
    assert!(
        content.contains("pub value: ::core::option::Option<i32>"),
        "view field for proto3 optional i32 must be ::core::option::Option<i32>: {content}"
    );
    // The synthetic oneof must not produce a view enum (it only wraps one field).
    // No `_ValueView` enum should appear.
    assert!(
        !content.contains("pub enum ValueView"),
        "synthetic oneof must not produce a view enum: {content}"
    );
}

// -----------------------------------------------------------------------
// Required-field presence on views (#170)
// -----------------------------------------------------------------------

fn proto2_file(name: &str) -> FileDescriptorProto {
    FileDescriptorProto {
        name: Some(name.to_string()),
        syntax: Some("proto2".to_string()),
        ..Default::default()
    }
}

#[test]
fn test_view_required_fields_get_presence_tracking() {
    let mut file = proto2_file("req.proto");
    file.message_type.push(DescriptorProto {
        name: Some("Layer".to_string()),
        field: vec![
            make_field("version", 15, Label::LABEL_REQUIRED, Type::TYPE_UINT32),
            make_field("name", 1, Label::LABEL_REQUIRED, Type::TYPE_STRING),
            make_field("extent", 5, Label::LABEL_OPTIONAL, Type::TYPE_UINT32),
        ],
        ..Default::default()
    });
    let files = generate(
        &[file],
        &["req.proto".to_string()],
        &CodeGenConfig::default(),
    )
    .expect("should generate");
    let content = &joined(&files);

    // A hidden seen-bit word on the view struct...
    assert!(
        content.contains("pub __buffa_required_seen_0: u64"),
        "view must carry a seen-bit word for required fields: {content}"
    );
    // ...has_* accessors for the required fields only...
    assert!(
        content.contains("pub const fn has_version(&self) -> bool"),
        "required field must get a has_* accessor: {content}"
    );
    assert!(
        content.contains("pub const fn has_name(&self) -> bool"),
        "required field must get a has_* accessor: {content}"
    );
    assert!(
        !content.contains("fn has_extent"),
        "proto2 optional must not get a has_* accessor (it is Option<T>): {content}"
    );
    // ...and the decode arms set the bits.
    assert!(
        content.contains("view.__buffa_required_seen_0 |= 1u64"),
        "decode arm must set the seen bit: {content}"
    );
    assert!(
        content.contains("view.__buffa_required_seen_0 |= 2u64"),
        "second required field must use the next bit: {content}"
    );
}

#[test]
fn test_view_required_message_field_uses_is_set() {
    let mut file = proto2_file("req_msg.proto");
    file.message_type.push(DescriptorProto {
        name: Some("Inner".to_string()),
        field: vec![make_field("x", 1, Label::LABEL_OPTIONAL, Type::TYPE_INT32)],
        ..Default::default()
    });
    file.message_type.push(DescriptorProto {
        name: Some("Outer".to_string()),
        field: vec![FieldDescriptorProto {
            name: Some("inner".to_string()),
            number: Some(1),
            label: Some(Label::LABEL_REQUIRED),
            r#type: Some(Type::TYPE_MESSAGE),
            type_name: Some(".Inner".to_string()),
            ..Default::default()
        }],
        ..Default::default()
    });
    let files = generate(
        &[file],
        &["req_msg.proto".to_string()],
        &CodeGenConfig::default(),
    )
    .expect("should generate");
    let content = &joined(&files);

    // Presence delegates to MessageFieldView::is_set — no bit word needed.
    assert!(
        content.contains("pub const fn has_inner(&self) -> bool"),
        "required message field must get a has_* accessor: {content}"
    );
    assert!(
        content.contains("self.inner.is_set()"),
        "message-field has_* must delegate to is_set: {content}"
    );
    let outer_view = files
        .iter()
        .filter(|f| f.content.contains("pub struct OuterView"))
        .map(|f| f.content.as_str())
        .collect::<String>();
    assert!(
        !outer_view.contains("__buffa_required_seen"),
        "no seen-bit word when all required fields are message-typed: {outer_view}"
    );
}

#[test]
fn test_view_without_required_fields_is_unchanged() {
    let mut file = proto3_file("plain.proto");
    file.message_type.push(DescriptorProto {
        name: Some("Msg".to_string()),
        field: vec![make_field(
            "value",
            1,
            Label::LABEL_OPTIONAL,
            Type::TYPE_INT32,
        )],
        ..Default::default()
    });
    let files = generate(
        &[file],
        &["plain.proto".to_string()],
        &CodeGenConfig::default(),
    )
    .expect("should generate");
    let content = &joined(&files);
    assert!(
        !content.contains("__buffa_required_seen"),
        "proto3 views must not grow presence words: {content}"
    );
    assert!(
        !content.contains("fn has_"),
        "proto3 views must not grow has_* accessors: {content}"
    );
}

#[test]
fn test_view_more_than_64_required_fields_use_two_words() {
    let mut file = proto2_file("req_many.proto");
    let fields: Vec<FieldDescriptorProto> = (1..=65)
        .map(|i| make_field(&format!("f{i}"), i, Label::LABEL_REQUIRED, Type::TYPE_INT32))
        .collect();
    file.message_type.push(DescriptorProto {
        name: Some("Wide".to_string()),
        field: fields,
        ..Default::default()
    });
    let files = generate(
        &[file],
        &["req_many.proto".to_string()],
        &CodeGenConfig::default(),
    )
    .expect("should generate");
    let content = &joined(&files);
    assert!(
        content.contains("pub __buffa_required_seen_0: u64"),
        "first word must exist: {content}"
    );
    assert!(
        content.contains("pub __buffa_required_seen_1: u64"),
        "65th required field must spill into a second word: {content}"
    );
    assert!(
        content.contains("view.__buffa_required_seen_1 |= 1u64"),
        "bit 64 must target the second word: {content}"
    );
    for f in &files {
        syn::parse_file(&f.content)
            .unwrap_or_else(|e| panic!("generated file {} must parse: {e}", f.name));
    }
}

#[test]
fn test_view_required_editions_legacy_required_tracked() {
    // Editions 2023: presence comes from features, not the proto2 label —
    // `field_presence = LEGACY_REQUIRED` must get the same tracking.
    use crate::generated::descriptor::{
        feature_set::FieldPresence, Edition, FeatureSet, FieldOptions,
    };

    let mut token = make_field("token", 1, Label::LABEL_OPTIONAL, Type::TYPE_STRING);
    token.options = FieldOptions {
        features: FeatureSet {
            field_presence: Some(FieldPresence::LEGACY_REQUIRED),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    }
    .into();
    let note = make_field("note", 2, Label::LABEL_OPTIONAL, Type::TYPE_STRING);

    let file = FileDescriptorProto {
        name: Some("ed_req.proto".to_string()),
        edition: Some(Edition::EDITION_2023),
        message_type: vec![DescriptorProto {
            name: Some("Rec".to_string()),
            field: vec![token, note],
            ..Default::default()
        }],
        ..Default::default()
    };
    let files = generate(
        &[file],
        &["ed_req.proto".to_string()],
        &CodeGenConfig::default(),
    )
    .expect("should generate");
    let content = &joined(&files);

    assert!(
        content.contains("pub const fn has_token(&self) -> bool"),
        "editions LEGACY_REQUIRED field must get a has_* accessor: {content}"
    );
    assert!(
        content.contains("pub __buffa_required_seen_0: u64"),
        "editions LEGACY_REQUIRED field must get a seen-bit word: {content}"
    );
    assert!(
        !content.contains("fn has_note"),
        "editions explicit-presence field must not get a has_* accessor: {content}"
    );
}

#[test]
fn test_view_required_interspersed_scalar_and_message_bits() {
    // Bit positions are assigned to scalar-like required fields only — a
    // message-typed required field between two scalars must not consume a
    // bit, so the second scalar lands on bit 1 (mask 2), not bit 2 (mask 4).
    let mut file = proto2_file("req_mix.proto");
    file.message_type.push(DescriptorProto {
        name: Some("Inner".to_string()),
        field: vec![make_field("x", 1, Label::LABEL_OPTIONAL, Type::TYPE_INT32)],
        ..Default::default()
    });
    let mut middle = make_field("m", 2, Label::LABEL_REQUIRED, Type::TYPE_MESSAGE);
    middle.type_name = Some(".Inner".to_string());
    file.message_type.push(DescriptorProto {
        name: Some("Mixed".to_string()),
        field: vec![
            make_field("a", 1, Label::LABEL_REQUIRED, Type::TYPE_INT32),
            middle,
            make_field("b", 3, Label::LABEL_REQUIRED, Type::TYPE_INT32),
        ],
        ..Default::default()
    });
    let files = generate(
        &[file],
        &["req_mix.proto".to_string()],
        &CodeGenConfig::default(),
    )
    .expect("should generate");
    let content = &joined(&files);

    assert!(
        content.contains("view.__buffa_required_seen_0 |= 1u64"),
        "first scalar must take bit 0: {content}"
    );
    assert!(
        content.contains("view.__buffa_required_seen_0 |= 2u64"),
        "scalar after a message-typed required field must take bit 1: {content}"
    );
    assert!(
        !content.contains("|= 4u64"),
        "message-typed required field must not consume a bit: {content}"
    );
    assert!(
        content.contains("self.m.is_set()"),
        "message-typed required field must delegate to is_set: {content}"
    );
}

#[test]
fn test_view_required_group_uses_is_set() {
    // Required group fields delegate presence to `MessageFieldView::is_set`,
    // exactly like message fields — no seen-bit word.
    let mut file = proto2_file("req_group.proto");
    let mut group_field = make_field("item", 1, Label::LABEL_REQUIRED, Type::TYPE_GROUP);
    group_field.type_name = Some(".Wrap.Item".to_string());
    file.message_type.push(DescriptorProto {
        name: Some("Wrap".to_string()),
        field: vec![group_field],
        nested_type: vec![DescriptorProto {
            name: Some("Item".to_string()),
            field: vec![make_field("x", 1, Label::LABEL_OPTIONAL, Type::TYPE_INT32)],
            ..Default::default()
        }],
        ..Default::default()
    });
    let files = generate(
        &[file],
        &["req_group.proto".to_string()],
        &CodeGenConfig::default(),
    )
    .expect("should generate");
    let content = &joined(&files);

    assert!(
        content.contains("pub const fn has_item(&self) -> bool"),
        "required group field must get a has_* accessor: {content}"
    );
    assert!(
        content.contains("self.item.is_set()"),
        "required group has_* must delegate to is_set: {content}"
    );
    let wrap_view = files
        .iter()
        .filter(|f| f.content.contains("pub struct WrapView"))
        .map(|f| f.content.as_str())
        .collect::<String>();
    assert!(
        !wrap_view.contains("__buffa_required_seen"),
        "no seen-bit word when all required fields are group-typed: {wrap_view}"
    );
}

#[test]
fn test_lazy_view_required_presence_parity() {
    // With `lazy_views` enabled, the lazy struct carries the same seen-bit
    // word and has_* accessors as the eager view, so the two families answer
    // presence identically.
    let mut file = proto2_file("req_lazy.proto");
    file.message_type.push(DescriptorProto {
        name: Some("Layer".to_string()),
        field: vec![
            make_field("version", 15, Label::LABEL_REQUIRED, Type::TYPE_UINT32),
            make_field("name", 1, Label::LABEL_REQUIRED, Type::TYPE_STRING),
        ],
        ..Default::default()
    });
    let files = generate(
        &[file],
        &["req_lazy.proto".to_string()],
        &CodeGenConfig {
            lazy_views: true,
            ..Default::default()
        },
    )
    .expect("should generate");
    let content = &joined(&files);

    assert!(
        content.contains("pub struct LayerLazyView"),
        "lazy_views must emit the lazy struct: {content}"
    );
    assert_eq!(
        content.matches("pub __buffa_required_seen_0: u64").count(),
        2,
        "both the eager and lazy structs must carry the seen-bit word: {content}"
    );
    assert_eq!(
        content
            .matches("pub const fn has_version(&self) -> bool")
            .count(),
        2,
        "both the eager and lazy views must expose has_*: {content}"
    );
}

#[test]
fn test_view_repeated_message_field() {
    let mut file = proto3_file("rep_msg.proto");
    file.message_type.push(DescriptorProto {
        name: Some("Item".to_string()),
        field: vec![make_field(
            "val",
            1,
            Label::LABEL_OPTIONAL,
            Type::TYPE_INT32,
        )],
        ..Default::default()
    });
    file.message_type.push(DescriptorProto {
        name: Some("Container".to_string()),
        field: vec![FieldDescriptorProto {
            name: Some("items".to_string()),
            number: Some(1),
            label: Some(Label::LABEL_REPEATED),
            r#type: Some(Type::TYPE_MESSAGE),
            type_name: Some(".Item".to_string()),
            ..Default::default()
        }],
        ..Default::default()
    });
    let files = generate(
        &[file],
        &["rep_msg.proto".to_string()],
        &CodeGenConfig::default(),
    )
    .expect("should generate");
    let content = &joined(&files);
    // Both Item and Container views should be generated.
    assert!(
        content.contains("pub struct ItemView"),
        "missing ItemView: {content}"
    );
    assert!(
        content.contains("pub struct ContainerView"),
        "missing ContainerView: {content}"
    );
    // The items field on ContainerView must be RepeatedView<'_, ItemView<'_>>.
    assert!(
        content.contains("RepeatedView") && content.contains("ItemView"),
        "ContainerView.items must be RepeatedView<ItemView>: {content}"
    );
    // The per-field decode method must be generated for both view types
    // (the tag loop itself is provided by the MessageView trait).
    assert!(
        content.contains("fn merge_view_field"),
        "missing merge_view_field impl: {content}"
    );
    assert!(
        content.contains("#[inline]\n    fn merge_view_field"),
        "merge_view_field must inline into the cross-crate decode loop: {content}"
    );
}

#[test]
fn test_view_packed_varint_loop_uses_force_inlined_decoder() {
    // View-path packed payloads decode via the bulk extenders (plain
    // varint and fixed-width families); the unpacked fallback keeps the
    // plain per-element decoders.
    let mut file = proto3_file("packed_view_inline.proto");
    file.message_type.push(DescriptorProto {
        name: Some("PackedViewInline".to_string()),
        field: vec![
            make_field("ids", 1, Label::LABEL_REPEATED, Type::TYPE_UINT64),
            make_field("hashes", 2, Label::LABEL_REPEATED, Type::TYPE_FIXED32),
        ],
        ..Default::default()
    });
    let files = generate(
        &[file],
        &["packed_view_inline.proto".to_string()],
        &CodeGenConfig::default(),
    )
    .expect("should generate");
    let content = &joined(&files);
    assert!(
        content.contains("extend_packed_uint64(") && content.contains("view.ids.as_mut_vec()"),
        "view packed uint64 payload must decode via the bulk extender: {content}"
    );
    assert!(
        content.contains("decode_uint64(&mut cur)"),
        "view unpacked fallback must keep the plain decoder: {content}"
    );
    assert!(
        content.contains("extend_packed_fixed32(") && content.contains("view.hashes.as_mut_vec()"),
        "view fixed32 packed payload must decode via the bulk extender: {content}"
    );
    assert!(
        content.contains("decode_fixed32(&mut cur)"),
        "view fixed32 unpacked fallback must keep the plain decoder: {content}"
    );
}

#[test]
fn test_view_packed_scalar_reserves_capacity() {
    let mut file = proto3_file("packed_view.proto");
    file.message_type.push(DescriptorProto {
        name: Some("PackedView".to_string()),
        field: vec![
            // varint kinds: divisor = 1 (payload.len() is an upper bound)
            make_field("ids", 1, Label::LABEL_REPEATED, Type::TYPE_UINT32),
            make_field("flags", 2, Label::LABEL_REPEATED, Type::TYPE_BOOL),
            // 4-byte fixed kinds: divisor = 4
            make_field("ratios", 3, Label::LABEL_REPEATED, Type::TYPE_FLOAT),
            make_field("hashes", 4, Label::LABEL_REPEATED, Type::TYPE_FIXED32),
            // 8-byte fixed kinds: divisor = 8
            make_field("scores", 5, Label::LABEL_REPEATED, Type::TYPE_DOUBLE),
            make_field("offsets", 6, Label::LABEL_REPEATED, Type::TYPE_SFIXED64),
            // Non-packable repeated: must NOT emit a packed reserve(...) call.
            make_field("names", 7, Label::LABEL_REPEATED, Type::TYPE_STRING),
        ],
        ..Default::default()
    });
    let files = generate(
        &[file],
        &["packed_view.proto".to_string()],
        &CodeGenConfig::default(),
    )
    .expect("should generate");
    let content = &joined(&files);
    // Varint kinds decode via the bulk extenders, which reserve the counted
    // element count internally (a varint is 1-10 bytes, so the byte length
    // is not the count).
    assert!(
        content.contains("extend_packed_uint32(") && content.contains("view.ids.as_mut_vec()"),
        "uint32 packed view must decode via the bulk extender: {content}"
    );
    assert!(
        content.contains("extend_packed_bool(") && content.contains("view.flags.as_mut_vec()"),
        "bool packed view must decode via the bulk extender: {content}"
    );
    assert!(
        !content.contains("view.ids.reserve("),
        "uint32 packed view must not emit a separate reserve: {content}"
    );
    // Fixed-width kinds decode via the bulk extenders, which validate
    // alignment and reserve the exact element count internally — the arm
    // itself must not emit a reserve call or a decode loop.
    assert!(
        content.contains("extend_packed_float(") && content.contains("view.ratios.as_mut_vec()"),
        "float packed view must decode via the bulk extender: {content}"
    );
    assert!(
        content.contains("extend_packed_fixed32(") && content.contains("view.hashes.as_mut_vec()"),
        "fixed32 packed view must decode via the bulk extender: {content}"
    );
    assert!(
        content.contains("extend_packed_double(") && content.contains("view.scores.as_mut_vec()"),
        "double packed view must decode via the bulk extender: {content}"
    );
    assert!(
        content.contains("extend_packed_sfixed64(")
            && content.contains("view.offsets.as_mut_vec()"),
        "sfixed64 packed view must decode via the bulk extender: {content}"
    );
    assert!(
        !content.contains("view.ratios.reserve("),
        "float packed view must not emit a separate reserve: {content}"
    );
    // Non-packable repeated types (string/bytes/message) must not emit
    // a packed-reserve call — there is no packed wire payload for them.
    assert!(
        !content.contains("view.names.reserve("),
        "string repeated view must not emit a packed-reserve call: {content}"
    );
}

#[test]
fn test_view_oneof_with_message_variant() {
    let mut file = proto3_file("oneof_msg.proto");
    file.message_type.push(DescriptorProto {
        name: Some("Body".to_string()),
        field: vec![make_field(
            "data",
            1,
            Label::LABEL_OPTIONAL,
            Type::TYPE_INT32,
        )],
        ..Default::default()
    });
    file.message_type.push(DescriptorProto {
        name: Some("Request".to_string()),
        field: vec![
            FieldDescriptorProto {
                name: Some("count".to_string()),
                number: Some(1),
                label: Some(Label::LABEL_OPTIONAL),
                r#type: Some(Type::TYPE_INT32),
                oneof_index: Some(0),
                ..Default::default()
            },
            FieldDescriptorProto {
                name: Some("body".to_string()),
                number: Some(2),
                label: Some(Label::LABEL_OPTIONAL),
                r#type: Some(Type::TYPE_MESSAGE),
                type_name: Some(".Body".to_string()),
                oneof_index: Some(0),
                ..Default::default()
            },
        ],
        oneof_decl: vec![OneofDescriptorProto {
            name: Some("payload".to_string()),
            ..Default::default()
        }],
        ..Default::default()
    });
    let files = generate(
        &[file],
        &["oneof_msg.proto".to_string()],
        &CodeGenConfig::default(),
    )
    .expect("should generate");
    let content = &joined(&files);
    // View struct must reference its view-oneof enum at the sentinel path.
    // (Prettyplease may wrap the path across lines, so check the
    // tail segment.)
    assert!(
        content.contains("__buffa::view::oneof::request::Payload"),
        "RequestView must reference __buffa::view::oneof::request::Payload: {content}"
    );
    // The oneof view enum must have both variants.
    assert!(
        content.contains("Count(i32)"),
        "Payload view must have Count(i32): {content}"
    );
    assert!(
        content.contains("BodyView") && content.contains("::buffa::alloc::boxed::Box<"),
        "Payload view must have boxed BodyView variant: {content}"
    );
    // Decode arm for the message variant must consume one recursion level.
    assert!(
        content.contains("ctx.descend()?"),
        "message-type oneof variant must check recursion depth: {content}"
    );
}

/// Under `map_entries_omit_defaults`, a view leaves a closed enum map value
/// out at the enum's default, its first value, and an open one at 0, as a
/// missing value decodes to those.
#[test]
fn map_entries_omit_defaults_compares_view_enum_values_with_their_default() {
    let entry = |name: &str, value_type: &str| DescriptorProto {
        name: Some(name.to_string()),
        field: vec![
            make_field("key", 1, Label::LABEL_OPTIONAL, Type::TYPE_INT32),
            FieldDescriptorProto {
                type_name: Some(value_type.to_string()),
                ..make_field("value", 2, Label::LABEL_OPTIONAL, Type::TYPE_ENUM)
            },
        ],
        options: Some(MessageOptions {
            map_entry: Some(true),
            ..Default::default()
        })
        .into(),
        ..Default::default()
    };
    let map = |name: &str, number: i32, entry_type: &str| FieldDescriptorProto {
        type_name: Some(entry_type.to_string()),
        ..make_field(name, number, Label::LABEL_REPEATED, Type::TYPE_MESSAGE)
    };
    // `A = 1` first: protoc rejects this as a map value, and a descriptor
    // built another way can have it.
    let first_is_one = |name: &str| EnumDescriptorProto {
        name: Some(name.to_string()),
        value: vec![enum_value("A", 1), enum_value("B", 0)],
        ..Default::default()
    };
    let file = FileDescriptorProto {
        name: Some("enum_maps.proto".to_string()),
        package: Some("em".to_string()),
        syntax: Some("proto2".to_string()),
        enum_type: vec![first_is_one("Closed"), first_is_one("Opened")],
        message_type: vec![DescriptorProto {
            name: Some("Maps".to_string()),
            field: vec![
                map("closed", 1, ".em.Maps.ClosedEntry"),
                map("opened", 2, ".em.Maps.OpenedEntry"),
            ],
            nested_type: vec![
                entry("ClosedEntry", ".em.Closed"),
                entry("OpenedEntry", ".em.Opened"),
            ],
            ..Default::default()
        }],
        ..Default::default()
    };
    let config = CodeGenConfig {
        map_entries_omit_defaults: true,
        feature_overrides: open_enum_overrides(&[".em.Opened"]),
        ..CodeGenConfig::default()
    };
    let files =
        generate(&[file], &["enum_maps.proto".to_string()], &config).expect("should generate");
    // Without whitespace and the trailing commas prettyplease adds.
    let view: String = files
        .iter()
        .filter(|f| f.name.contains("__view"))
        .flat_map(|f| f.content.split_whitespace())
        .collect::<String>()
        .replace(",>", ">");
    // In the size pass, and twice in the write pass: the length and the field.
    let closed =
        "!<::buffa::map_codec::ClosedEnum<_>as::buffa::map_codec::MapCodec>::is_default(v)";
    assert_eq!(view.matches(closed).count(), 3, "{view}");
    assert_eq!(view.matches("v.to_i32()!=0").count(), 3, "{view}");
}

// -----------------------------------------------------------------------
// Path-scoped view generation (#854)
// -----------------------------------------------------------------------

fn generate_views_file() -> FileDescriptorProto {
    let msg = |name: &str| DescriptorProto {
        name: Some(name.to_string()),
        field: vec![make_field(
            "value",
            1,
            Label::LABEL_OPTIONAL,
            Type::TYPE_INT32,
        )],
        ..Default::default()
    };
    let mut file = proto3_file("views.proto");
    file.package = Some("example".to_string());
    file.message_type = vec![msg("Keep"), msg("Drop")];
    file
}

#[test]
fn test_generate_views_in_can_disable_one_message() {
    let config = CodeGenConfig {
        generate_views_in: vec![(".example.Drop".to_string(), false)],
        ..Default::default()
    };
    let files = generate(
        &[generate_views_file()],
        &["views.proto".to_string()],
        &config,
    )
    .expect("should generate");
    let content = joined(&files);
    assert!(
        content.contains("pub struct KeepView"),
        "enabled message view must be generated: {content}"
    );
    assert!(
        content.contains("pub struct KeepOwnedView"),
        "enabled message owned-view wrapper must be generated: {content}"
    );
    assert!(
        !content.contains("pub struct DropView"),
        "disabled message view must not be generated: {content}"
    );
    assert!(
        !content.contains("pub struct DropOwnedView"),
        "disabled message owned-view wrapper must not be generated: {content}"
    );
    assert!(
        !content.contains("pub use self::__buffa::view::DropView"),
        "disabled message view must not be re-exported: {content}"
    );
    assert!(
        !content.contains("pub use self::__buffa::view::DropOwnedView"),
        "disabled message owned-view wrapper must not be re-exported: {content}"
    );
    assert!(
        !content.contains("DropLazyView"),
        "disabled message lazy view must not be generated: {content}"
    );
}

#[test]
fn test_generate_views_in_can_enable_one_message_when_globally_off() {
    let config = CodeGenConfig {
        generate_views: false,
        generate_views_in: vec![(".example.Keep".to_string(), true)],
        ..Default::default()
    };
    let files = generate(
        &[generate_views_file()],
        &["views.proto".to_string()],
        &config,
    )
    .expect("should generate");
    let content = joined(&files);
    assert!(
        content.contains("pub struct KeepView"),
        "rule-enabled message view must be generated: {content}"
    );
    assert!(
        content.contains("pub struct KeepOwnedView"),
        "rule-enabled owned-view wrapper must be generated: {content}"
    );
    assert!(
        !content.contains("pub struct DropView"),
        "non-matching message stays without a view: {content}"
    );
}

#[test]
fn test_generate_views_in_nested_message_rules() {
    let make = || {
        let mut file = proto3_file("nested_views.proto");
        file.package = Some("example".to_string());
        file.message_type = vec![DescriptorProto {
            name: Some("Parent".to_string()),
            nested_type: vec![DescriptorProto {
                name: Some("Inner".to_string()),
                field: vec![make_field(
                    "value",
                    1,
                    Label::LABEL_OPTIONAL,
                    Type::TYPE_INT32,
                )],
                ..Default::default()
            }],
            ..Default::default()
        }];
        file
    };

    let config = CodeGenConfig {
        generate_views_in: vec![(".example.Parent.Inner".to_string(), false)],
        ..Default::default()
    };
    let files =
        generate(&[make()], &["nested_views.proto".to_string()], &config).expect("should generate");
    let content = joined(&files);
    assert!(
        content.contains("pub struct ParentView"),
        "parent view remains when only its nested message is disabled: {content}"
    );
    assert!(
        !content.contains("pub struct InnerView"),
        "disabled nested view must not be generated: {content}"
    );
    assert!(
        !content.contains("pub struct InnerOwnedView"),
        "disabled nested owned-view wrapper must not be generated: {content}"
    );

    let config = CodeGenConfig {
        generate_views_in: vec![(".example.Parent".to_string(), false)],
        ..Default::default()
    };
    let files =
        generate(&[make()], &["nested_views.proto".to_string()], &config).expect("should generate");
    let content = joined(&files);
    assert!(
        !content.contains("pub struct ParentView"),
        "a parent rule covers nested messages too: {content}"
    );
    assert!(
        !content.contains("pub struct InnerView"),
        "a parent rule covers nested messages too: {content}"
    );
}

#[test]
fn test_generate_views_in_enable_only_nested_when_globally_off() {
    // Parent disabled, nested Inner enabled by rule: the parent gets no
    // view, but the nested view and its natural re-export are generated
    // (the `nested_views_enabled` branch in collect_natural_reexports).
    let mut file = proto3_file("nested_only.proto");
    file.package = Some("example".to_string());
    file.message_type = vec![DescriptorProto {
        name: Some("Parent".to_string()),
        nested_type: vec![DescriptorProto {
            name: Some("Inner".to_string()),
            field: vec![make_field(
                "value",
                1,
                Label::LABEL_OPTIONAL,
                Type::TYPE_INT32,
            )],
            ..Default::default()
        }],
        ..Default::default()
    }];
    let config = CodeGenConfig {
        generate_views: false,
        generate_views_in: vec![(".example.Parent.Inner".to_string(), true)],
        ..Default::default()
    };
    let files =
        generate(&[file], &["nested_only.proto".to_string()], &config).expect("should generate");
    let content = joined(&files);
    assert!(
        !content.contains("pub struct ParentView"),
        "parent view must not be generated when only its nested message is enabled: {content}"
    );
    assert!(
        content.contains("pub struct InnerView"),
        "rule-enabled nested view must be generated: {content}"
    );
    assert!(
        content
            .lines()
            .any(|l| l.contains("pub use") && l.contains("InnerView")),
        "rule-enabled nested view must be re-exported: {content}"
    );
}

#[test]
fn test_generate_views_in_lazy_and_oneof_selective() {
    // Globally off + lazy on + only Kind enabled: Kind gets eager view,
    // lazy view, view-oneof enum and re-exports; Plain gets none of them.
    let mut file = proto3_file("selective_lazy.proto");
    file.package = Some("example".to_string());
    let mut a = make_field("a", 1, Label::LABEL_OPTIONAL, Type::TYPE_STRING);
    a.oneof_index = Some(0);
    let mut b = make_field("b", 2, Label::LABEL_OPTIONAL, Type::TYPE_INT32);
    b.oneof_index = Some(0);
    file.message_type = vec![
        DescriptorProto {
            name: Some("Kind".to_string()),
            field: vec![a, b],
            oneof_decl: vec![OneofDescriptorProto {
                name: Some("kind".to_string()),
                ..Default::default()
            }],
            ..Default::default()
        },
        DescriptorProto {
            name: Some("Plain".to_string()),
            field: vec![make_field(
                "value",
                1,
                Label::LABEL_OPTIONAL,
                Type::TYPE_INT32,
            )],
            ..Default::default()
        },
    ];
    let config = CodeGenConfig {
        generate_views: false,
        lazy_views: true,
        generate_views_in: vec![(".example.Kind".to_string(), true)],
        ..Default::default()
    };
    let files =
        generate(&[file], &["selective_lazy.proto".to_string()], &config).expect("should generate");
    let content = joined(&files);
    assert!(
        content.contains("pub struct KindView"),
        "enabled message view must be generated: {content}"
    );
    assert!(
        content.contains("pub struct KindLazyView"),
        "enabled message lazy view must be generated: {content}"
    );
    assert!(
        content
            .lines()
            .any(|l| l.contains("pub enum") && l.contains("Kind")),
        "enabled message view-oneof enum must be generated: {content}"
    );
    for needle in ["KindView", "KindLazyView"] {
        assert!(
            content
                .lines()
                .any(|l| l.contains("pub use") && l.contains(needle)),
            "enabled message {needle} must be re-exported: {content}"
        );
    }
    assert!(
        !content.contains("pub struct PlainView"),
        "non-matching message view must not be generated: {content}"
    );
    assert!(
        !content.contains("PlainLazyView"),
        "non-matching message lazy view must not be generated: {content}"
    );
    assert!(
        !content
            .lines()
            .any(|l| l.contains("pub use") && l.contains("PlainView")),
        "non-matching message view must not be re-exported: {content}"
    );
}
