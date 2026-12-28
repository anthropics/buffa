//! End-to-end tests for [`DescriptorPool`] linking and editions feature
//! resolution against a `protoc`-compiled `FileDescriptorSet`.
//!
//! Uses `tests/protos/reflect_test.{proto,fds}` and
//! `tests/protos/editions_test.proto`. Regenerate the `.fds` with:
//!
//! ```sh
//! protoc --include_imports --descriptor_set_out=reflect_test.fds \
//!     reflect_test.proto reflect_test_ext.proto editions_test.proto \
//!     closed_enum_test.proto
//! ```

#![cfg(feature = "reflect")]

use std::sync::Arc;

use buffa::editions::{EnumType, FieldPresence};
use buffa_descriptor::{DescriptorPool, FieldKind, PoolError, ScalarType, SingularKind};

const FDS_BYTES: &[u8] = include_bytes!("protos/reflect_test.fds");

mod packed_options {
    use super::{assert_set_rejected_without_mutating_pool, enum_value, scalar_field};
    use buffa_descriptor::generated::descriptor::descriptor_proto::ExtensionRange;
    use buffa_descriptor::generated::descriptor::feature_set::RepeatedFieldEncoding;
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::{Label, Type};
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, Edition, EnumDescriptorProto, FeatureSet, FieldDescriptorProto,
        FieldOptions, FileDescriptorProto, FileDescriptorSet, FileOptions, MessageOptions,
    };
    use buffa_descriptor::{DescriptorPool, FieldKind, PoolError};

    const PACKABLE_TYPES: &[Type] = &[
        Type::TYPE_DOUBLE,
        Type::TYPE_FLOAT,
        Type::TYPE_INT64,
        Type::TYPE_UINT64,
        Type::TYPE_INT32,
        Type::TYPE_FIXED64,
        Type::TYPE_FIXED32,
        Type::TYPE_BOOL,
        Type::TYPE_UINT32,
        Type::TYPE_ENUM,
        Type::TYPE_SFIXED32,
        Type::TYPE_SFIXED64,
        Type::TYPE_SINT32,
        Type::TYPE_SINT64,
    ];
    const NON_PACKABLE_TYPES: &[Type] = &[
        Type::TYPE_STRING,
        Type::TYPE_BYTES,
        Type::TYPE_MESSAGE,
        Type::TYPE_GROUP,
    ];

    fn field(ty: Type, label: Label, packed: Option<bool>) -> FieldDescriptorProto {
        let mut field = scalar_field("value", 1, ty);
        field.label = Some(label);
        field.type_name = match ty {
            Type::TYPE_ENUM => Some(".packed.test.Kind".into()),
            Type::TYPE_MESSAGE => Some(".packed.test.Child".into()),
            Type::TYPE_GROUP => Some(".packed.test.Sample.Child".into()),
            _ => None,
        };
        if ty == Type::TYPE_GROUP {
            field.name = Some("child".into());
        }
        if packed.is_some() {
            field.options = FieldOptions {
                packed,
                ..Default::default()
            }
            .into();
        }
        field
    }

    fn set(syntax: Option<&str>, field: FieldDescriptorProto) -> FileDescriptorSet {
        FileDescriptorSet {
            file: vec![FileDescriptorProto {
                name: Some("packed-options.proto".into()),
                package: Some("packed.test".into()),
                syntax: syntax.map(Into::into),
                message_type: vec![
                    DescriptorProto {
                        name: Some("Sample".into()),
                        field: vec![field],
                        nested_type: vec![DescriptorProto {
                            name: Some("Child".into()),
                            ..Default::default()
                        }],
                        ..Default::default()
                    },
                    DescriptorProto {
                        name: Some("Child".into()),
                        ..Default::default()
                    },
                ],
                enum_type: vec![EnumDescriptorProto {
                    name: Some("Kind".into()),
                    value: vec![enum_value("ZERO", 0), enum_value("ONE", 1)],
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    /// `field` with `features.repeated_field_encoding` set on the field itself.
    fn with_encoding(
        mut field: FieldDescriptorProto,
        encoding: RepeatedFieldEncoding,
    ) -> FieldDescriptorProto {
        field.options = FieldOptions {
            features: FeatureSet {
                repeated_field_encoding: Some(encoding),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        }
        .into();
        field
    }

    fn editions_set(field: FieldDescriptorProto) -> FileDescriptorSet {
        let mut set = set(Some("editions"), field);
        set.file[0].edition = Some(Edition::EDITION_2023);
        set
    }

    #[test]
    fn repeated_field_encoding_feature_is_rejected_where_it_cannot_apply() {
        let mut cases = Vec::new();
        // `PACKED` on a repeated field whose elements cannot be packed.
        for ty in [Type::TYPE_STRING, Type::TYPE_BYTES, Type::TYPE_MESSAGE] {
            cases.push((ty, Label::LABEL_REPEATED, RepeatedFieldEncoding::PACKED));
        }
        // Either value on a field that is not repeated.
        for ty in [Type::TYPE_INT32, Type::TYPE_STRING] {
            for encoding in [
                RepeatedFieldEncoding::PACKED,
                RepeatedFieldEncoding::EXPANDED,
            ] {
                cases.push((ty, Label::LABEL_OPTIONAL, encoding));
            }
        }
        for (ty, label, encoding) in cases {
            assert_set_rejected_without_mutating_pool(
                "packed-options.proto",
                "packed.test.Sample",
                editions_set(with_encoding(field(ty, label, None), encoding)),
                |err| {
                    assert!(
                        matches!(
                            err,
                            PoolError::InvalidRepeatedFieldEncoding { field }
                                if field == "packed.test.Sample.value"
                        ),
                        "type {ty:?}, label {label:?}, encoding {encoding:?}: {err}"
                    );
                    assert_eq!(
                        err.to_string(),
                        "field packed.test.Sample.value sets features.repeated_field_encoding, \
                         but the field is not repeated or its elements cannot be packed"
                    );
                },
            );
        }
    }

    #[test]
    fn repeated_field_encoding_feature_is_rejected_on_a_singular_extension() {
        let mut ext = with_encoding(
            field(Type::TYPE_INT32, Label::LABEL_OPTIONAL, None),
            RepeatedFieldEncoding::PACKED,
        );
        ext.number = Some(100);
        ext.extendee = Some(".packed.test.Sample".into());
        let mut set = editions_set(ext.clone());
        set.file[0].message_type[0].field.clear();
        set.file[0].message_type[0]
            .extension_range
            .push(ExtensionRange {
                start: Some(100),
                end: Some(101),
                ..Default::default()
            });
        set.file[0].extension.push(ext);
        assert_set_rejected_without_mutating_pool(
            "packed-options.proto",
            "packed.test.value",
            set,
            |err| {
                assert!(matches!(
                    err,
                    PoolError::InvalidRepeatedFieldEncoding { field } if field == "packed.test.value"
                ));
            },
        );
    }

    #[test]
    fn repeated_field_encoding_feature_is_accepted_where_it_applies() {
        for (ty, encoding, packed) in [
            (Type::TYPE_INT32, RepeatedFieldEncoding::PACKED, true),
            (Type::TYPE_INT32, RepeatedFieldEncoding::EXPANDED, false),
            (Type::TYPE_ENUM, RepeatedFieldEncoding::EXPANDED, false),
            (Type::TYPE_STRING, RepeatedFieldEncoding::EXPANDED, false),
            (Type::TYPE_MESSAGE, RepeatedFieldEncoding::EXPANDED, false),
        ] {
            let field = with_encoding(field(ty, Label::LABEL_REPEATED, None), encoding);
            let p = DescriptorPool::new(editions_set(field)).unwrap();
            assert_eq!(
                p.message_by_name("packed.test.Sample")
                    .unwrap()
                    .field(1)
                    .unwrap()
                    .is_packed(),
                packed,
                "type {ty:?}, encoding {encoding:?}"
            );
        }
    }

    #[test]
    fn inherited_repeated_field_encoding_applies_only_to_the_fields_it_fits() {
        // A file-level `PACKED` reaches every field; the ones it does not
        // fit ignore it.
        for (ty, label, packed) in [
            (Type::TYPE_INT32, Label::LABEL_REPEATED, true),
            (Type::TYPE_STRING, Label::LABEL_REPEATED, false),
            (Type::TYPE_INT32, Label::LABEL_OPTIONAL, false),
        ] {
            let mut set = editions_set(field(ty, label, None));
            set.file[0].options = FileOptions {
                features: FeatureSet {
                    repeated_field_encoding: Some(RepeatedFieldEncoding::PACKED),
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            }
            .into();
            let p = DescriptorPool::new(set).unwrap();
            assert_eq!(
                p.message_by_name("packed.test.Sample")
                    .unwrap()
                    .field(1)
                    .unwrap()
                    .is_packed(),
                packed,
                "type {ty:?}, label {label:?}"
            );
        }
    }

    #[test]
    fn map_entry_fields_may_carry_the_map_field_repeated_field_encoding() {
        // protoc copies a map field's features onto its entry's key and value.
        let mut map_field = field(Type::TYPE_MESSAGE, Label::LABEL_REPEATED, None);
        map_field.type_name = Some(".packed.test.Sample.ValueEntry".into());
        let map_field = with_encoding(map_field, RepeatedFieldEncoding::EXPANDED);
        let mut set = editions_set(map_field);
        let entry_field = |name: &str, number: i32, ty: Type| {
            let mut f = scalar_field(name, number, ty);
            f.label = Some(Label::LABEL_OPTIONAL);
            with_encoding(f, RepeatedFieldEncoding::EXPANDED)
        };
        set.file[0].message_type[0]
            .nested_type
            .push(DescriptorProto {
                name: Some("ValueEntry".into()),
                field: vec![
                    entry_field("key", 1, Type::TYPE_STRING),
                    entry_field("value", 2, Type::TYPE_INT32),
                ],
                options: MessageOptions {
                    map_entry: Some(true),
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            });
        let p = DescriptorPool::new(set).unwrap();
        assert!(matches!(
            p.message_by_name("packed.test.Sample")
                .unwrap()
                .field(1)
                .unwrap()
                .kind(),
            FieldKind::Map { .. }
        ));
    }

    #[test]
    fn packed_true_is_rejected_for_non_packable_fields() {
        for syntax in [None, Some("proto2"), Some("proto3")] {
            for &ty in PACKABLE_TYPES.iter().chain(NON_PACKABLE_TYPES) {
                if ty == Type::TYPE_GROUP && syntax == Some("proto3") {
                    continue;
                }
                for label in [
                    Label::LABEL_OPTIONAL,
                    Label::LABEL_REQUIRED,
                    Label::LABEL_REPEATED,
                ] {
                    if (label == Label::LABEL_REPEATED && PACKABLE_TYPES.contains(&ty))
                        || (label == Label::LABEL_REQUIRED && syntax == Some("proto3"))
                    {
                        continue;
                    }
                    let field = field(ty, label, Some(true));
                    let full_name =
                        format!("packed.test.Sample.{}", field.name.as_deref().unwrap());
                    assert_set_rejected_without_mutating_pool(
                        "packed-options.proto",
                        "packed.test.Sample",
                        set(syntax, field),
                        |err| {
                            assert!(
                                matches!(err, PoolError::InvalidPackedOption { field } if field == &full_name)
                            );
                            assert_eq!(
                                err.to_string(),
                                format!("field {full_name} sets packed = true but is not a repeated numeric, bool, or enum field"),
                                "syntax {syntax:?}, type {ty:?}, label {label:?}",
                            );
                        },
                    );
                }
            }
        }
    }

    #[test]
    fn packed_false_and_absent_options_are_accepted_for_non_packable_fields() {
        for syntax in [None, Some("proto2"), Some("proto3")] {
            for &ty in PACKABLE_TYPES.iter().chain(NON_PACKABLE_TYPES) {
                if ty == Type::TYPE_GROUP && syntax == Some("proto3") {
                    continue;
                }
                for label in [
                    Label::LABEL_OPTIONAL,
                    Label::LABEL_REQUIRED,
                    Label::LABEL_REPEATED,
                ] {
                    if (label == Label::LABEL_REPEATED && PACKABLE_TYPES.contains(&ty))
                        || (label == Label::LABEL_REQUIRED && syntax == Some("proto3"))
                    {
                        continue;
                    }
                    for packed in [None, Some(false)] {
                        let p = DescriptorPool::new(set(syntax, field(ty, label, packed))).unwrap();
                        assert!(!p
                            .message_by_name("packed.test.Sample")
                            .unwrap()
                            .field(1)
                            .unwrap()
                            .is_packed());
                    }
                }
            }
        }
    }

    #[test]
    fn repeated_packable_fields_honor_the_packed_option() {
        for syntax in [None, Some("proto2"), Some("proto3")] {
            for &ty in PACKABLE_TYPES {
                for packed in [None, Some(false), Some(true)] {
                    let p =
                        DescriptorPool::new(set(syntax, field(ty, Label::LABEL_REPEATED, packed)))
                            .unwrap();
                    let field = p
                        .message_by_name("packed.test.Sample")
                        .unwrap()
                        .field(1)
                        .unwrap();
                    assert_eq!(
                        field.is_packed(),
                        packed.unwrap_or(syntax == Some("proto3"))
                    );
                }
            }
        }
    }

    #[test]
    fn packed_options_use_the_resolved_field_type() {
        for syntax in [None, Some("proto2"), Some("proto3")] {
            for ty in [Type::TYPE_ENUM, Type::TYPE_MESSAGE] {
                let mut field = field(ty, Label::LABEL_REPEATED, Some(true));
                field.r#type = None;
                let set = set(syntax, field);
                if ty == Type::TYPE_ENUM {
                    let p = DescriptorPool::new(set).unwrap();
                    assert!(p
                        .message_by_name("packed.test.Sample")
                        .unwrap()
                        .field(1)
                        .unwrap()
                        .is_packed());
                } else {
                    assert_set_rejected_without_mutating_pool(
                        "packed-options.proto",
                        "packed.test.Sample",
                        set,
                        |err| {
                            assert!(matches!(
                                err,
                                PoolError::InvalidPackedOption { field }
                                    if field == "packed.test.Sample.value"
                            ));
                        },
                    );
                }
            }
        }
    }

    #[test]
    fn map_fields_reject_packed_true() {
        for syntax in [None, Some("proto2"), Some("proto3")] {
            for packed in [None, Some(false), Some(true)] {
                let mut map_field = field(Type::TYPE_MESSAGE, Label::LABEL_REPEATED, packed);
                map_field.name = Some("values".into());
                map_field.type_name = Some(".packed.test.Sample.ValuesEntry".into());
                let mut set = set(syntax, map_field);
                set.file[0].message_type[0]
                    .nested_type
                    .push(DescriptorProto {
                        name: Some("ValuesEntry".into()),
                        options: MessageOptions {
                            map_entry: Some(true),
                            ..Default::default()
                        }
                        .into(),
                        field: vec![
                            scalar_field("key", 1, Type::TYPE_STRING),
                            scalar_field("value", 2, Type::TYPE_INT32),
                        ],
                        ..Default::default()
                    });
                if packed == Some(true) {
                    assert_set_rejected_without_mutating_pool(
                        "packed-options.proto",
                        "packed.test.Sample",
                        set,
                        |err| {
                            assert!(
                                matches!(err, PoolError::InvalidPackedOption { field } if field == "packed.test.Sample.values")
                            );
                            assert_eq!(err.to_string(), "field packed.test.Sample.values sets packed = true but is not a repeated numeric, bool, or enum field");
                        },
                    );
                } else {
                    let p = DescriptorPool::new(set).unwrap();
                    let field = p
                        .message_by_name("packed.test.Sample")
                        .unwrap()
                        .field(1)
                        .unwrap();
                    assert!(matches!(field.kind(), FieldKind::Map { .. }));
                    assert!(!field.is_packed());
                }
            }
        }
    }

    #[test]
    fn packed_extension_options_are_validated_transactionally() {
        for nested in [false, true] {
            for (ty, label, valid) in [
                (Type::TYPE_INT32, Label::LABEL_OPTIONAL, false),
                (Type::TYPE_ENUM, Label::LABEL_OPTIONAL, false),
                (Type::TYPE_STRING, Label::LABEL_REPEATED, false),
                (Type::TYPE_BYTES, Label::LABEL_REPEATED, false),
                (Type::TYPE_MESSAGE, Label::LABEL_REPEATED, false),
                (Type::TYPE_INT32, Label::LABEL_REPEATED, true),
                (Type::TYPE_ENUM, Label::LABEL_REPEATED, true),
            ] {
                let mut ext = field(ty, label, Some(true));
                ext.number = Some(100);
                ext.extendee = Some(".packed.test.Sample".into());
                let mut set = set(Some("proto2"), ext.clone());
                set.file[0].message_type[0].field.clear();
                set.file[0].message_type[0]
                    .extension_range
                    .push(ExtensionRange {
                        start: Some(100),
                        end: Some(101),
                        ..Default::default()
                    });
                let full_name = if nested {
                    set.file[0].message_type[1].extension.push(ext);
                    "packed.test.Child.value"
                } else {
                    set.file[0].extension.push(ext);
                    "packed.test.value"
                };
                if valid {
                    let p = DescriptorPool::new(set).unwrap();
                    assert!(p.extension_by_name(full_name).unwrap().field().is_packed());
                } else {
                    assert_set_rejected_without_mutating_pool(
                        "packed-options.proto",
                        full_name,
                        set,
                        |err| {
                            assert!(
                                matches!(err, PoolError::InvalidPackedOption { field } if field == full_name)
                            );
                            assert_eq!(err.to_string(), format!("field {full_name} sets packed = true but is not a repeated numeric, bool, or enum field"));
                        },
                    );
                }
            }
        }
    }
}

fn pool() -> Arc<DescriptorPool> {
    Arc::new(DescriptorPool::decode(FDS_BYTES).expect("pool builds from protoc FDS"))
}

fn scalar_field(
    name: &str,
    number: i32,
    ty: buffa_descriptor::generated::descriptor::field_descriptor_proto::Type,
) -> buffa_descriptor::generated::descriptor::FieldDescriptorProto {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Label;
    use buffa_descriptor::generated::descriptor::FieldDescriptorProto;

    FieldDescriptorProto {
        name: Some(name.into()),
        number: Some(number),
        label: Some(Label::LABEL_OPTIONAL),
        r#type: Some(ty),
        ..Default::default()
    }
}

fn enum_value(
    name: &str,
    number: i32,
) -> buffa_descriptor::generated::descriptor::EnumValueDescriptorProto {
    buffa_descriptor::generated::descriptor::EnumValueDescriptorProto {
        name: Some(name.into()),
        number: Some(number),
        ..Default::default()
    }
}

fn assert_rejected_without_mutating_pool(
    file_name: &str,
    full_message_name: &str,
    message: buffa_descriptor::generated::descriptor::DescriptorProto,
    assert_error: impl FnOnce(&PoolError),
) {
    use buffa_descriptor::generated::descriptor::{FileDescriptorProto, FileDescriptorSet};

    let mut p = DescriptorPool::decode(FDS_BYTES).unwrap();
    let baseline_message_count = p.messages().len();
    let baseline_file_count = p.files().len();
    let baseline_field_count = p
        .message_by_name("reflect.test.Scalars")
        .unwrap()
        .fields()
        .len();
    let baseline_field_name = p
        .message_by_name("reflect.test.Scalars")
        .unwrap()
        .field(3)
        .unwrap()
        .name()
        .to_owned();

    let set = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some(file_name.into()),
            package: Some("invalid.test".into()),
            syntax: Some("proto3".into()),
            message_type: vec![message],
            ..Default::default()
        }],
        ..Default::default()
    };
    let err = p.add_file_descriptor_set(set).unwrap_err();
    assert_error(&err);

    assert_eq!(p.messages().len(), baseline_message_count);
    assert_eq!(p.files().len(), baseline_file_count);
    assert!(p.file_by_name(file_name).is_none());
    assert!(p.message_by_name(full_message_name).is_none());
    let existing = p.message_by_name("reflect.test.Scalars").unwrap();
    assert_eq!(existing.fields().len(), baseline_field_count);
    assert_eq!(existing.field(3).unwrap().name(), baseline_field_name);
}

fn assert_set_rejected_without_mutating_pool(
    file_name: &str,
    symbol_name: &str,
    set: buffa_descriptor::generated::descriptor::FileDescriptorSet,
    assert_error: impl FnOnce(&PoolError),
) {
    let mut p = DescriptorPool::decode(FDS_BYTES).unwrap();
    let baseline_message_count = p.messages().len();
    let baseline_enum_count = p.enums().len();
    let baseline_service_count = p.services().len();
    let baseline_extension_count = p.extensions().len();
    let baseline_file_count = p.files().len();
    let baseline_field_name = p
        .message_by_name("reflect.test.Scalars")
        .unwrap()
        .field(3)
        .unwrap()
        .name()
        .to_owned();

    let err = p.add_file_descriptor_set(set).unwrap_err();
    assert_error(&err);

    assert_eq!(p.messages().len(), baseline_message_count);
    assert_eq!(p.enums().len(), baseline_enum_count);
    assert_eq!(p.services().len(), baseline_service_count);
    assert_eq!(p.extensions().len(), baseline_extension_count);
    assert_eq!(p.files().len(), baseline_file_count);
    assert!(p.file_by_name(file_name).is_none());
    assert!(p.file_containing_symbol(symbol_name).is_none());
    assert_eq!(
        p.message_by_name("reflect.test.Scalars")
            .unwrap()
            .field(3)
            .unwrap()
            .name(),
        baseline_field_name
    );
}

#[test]
fn unrecognized_file_syntax_is_rejected_without_mutating_pool() {
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    for syntax in ["prot3", "proto4", "PROTO3", " proto3", "proto3 "] {
        let set = FileDescriptorSet {
            file: vec![FileDescriptorProto {
                name: Some("invalid-syntax.proto".into()),
                package: Some("invalid.test".into()),
                syntax: Some(syntax.into()),
                message_type: vec![DescriptorProto {
                    name: Some("InvalidSyntax".into()),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_set_rejected_without_mutating_pool(
            "invalid-syntax.proto",
            "invalid.test.InvalidSyntax",
            set,
            |err| {
                assert!(matches!(
                    err,
                    PoolError::UnrecognizedSyntax { file, syntax: found }
                        if file == "invalid-syntax.proto" && found == syntax
                ));
                assert_eq!(
                    err.to_string(),
                    format!("file invalid-syntax.proto has unrecognized syntax {syntax:?}")
                );
            },
        );
    }
}

#[test]
fn editions_file_without_edition_is_rejected_without_mutating_pool() {
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, Edition, FileDescriptorProto, FileDescriptorSet,
    };

    for edition in [None, Some(Edition::EDITION_UNKNOWN)] {
        let set = FileDescriptorSet {
            file: vec![FileDescriptorProto {
                name: Some("no-edition.proto".into()),
                package: Some("invalid.test".into()),
                syntax: Some("editions".into()),
                edition,
                message_type: vec![DescriptorProto {
                    name: Some("NoEdition".into()),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_set_rejected_without_mutating_pool(
            "no-edition.proto",
            "invalid.test.NoEdition",
            set,
            |err| {
                assert!(matches!(
                    err,
                    PoolError::MissingEdition { file } if file == "no-edition.proto"
                ));
                assert_eq!(
                    err.to_string(),
                    "file no-edition.proto has syntax \"editions\" but its edition is unset \
                     or EDITION_UNKNOWN"
                );
            },
        );
    }
}

#[test]
fn editions_file_with_an_undefined_edition_number_is_rejected() {
    use buffa::Message;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, Edition, FileDescriptorProto, FileDescriptorSet,
    };

    const UNDEFINED_EDITION: i32 = 5000;
    assert_eq!(
        <Edition as buffa::Enumeration>::from_i32(UNDEFINED_EDITION),
        None
    );

    let mut file = FileDescriptorProto {
        name: Some("future-edition.proto".into()),
        syntax: Some("editions".into()),
        message_type: vec![DescriptorProto {
            name: Some("FutureEdition".into()),
            ..Default::default()
        }],
        ..Default::default()
    };
    file.__buffa_unknown_fields.push(buffa::UnknownField {
        number: 14,
        data: buffa::UnknownFieldData::Varint(UNDEFINED_EDITION as u64),
    });
    let set = FileDescriptorSet {
        file: vec![file],
        ..Default::default()
    };
    let bytes = set.encode_to_vec();

    assert_set_rejected_without_mutating_pool(
        "future-edition.proto",
        "FutureEdition",
        set,
        |err| {
            assert!(matches!(
                err,
                PoolError::UnsupportedEdition { file, edition }
                    if file == "future-edition.proto" && *edition == UNDEFINED_EDITION
            ));
            assert_eq!(
                err.to_string(),
                "file future-edition.proto has unsupported edition 5000 (supported: 998..=1002)"
            );
        },
    );
    assert!(matches!(
        DescriptorPool::decode(&bytes),
        Err(PoolError::UnsupportedEdition {
            edition: UNDEFINED_EDITION,
            ..
        })
    ));
}

#[test]
fn edition_2026_file_links_with_the_2023_defaults() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    const EDITION_2026: u64 = 1002;
    let mut file = FileDescriptorProto {
        name: Some("item.proto".into()),
        syntax: Some("editions".into()),
        message_type: vec![DescriptorProto {
            name: Some("Item".into()),
            field: vec![scalar_field("value", 1, Type::TYPE_INT32)],
            ..Default::default()
        }],
        ..Default::default()
    };
    file.__buffa_unknown_fields.push(buffa::UnknownField {
        number: 14,
        data: buffa::UnknownFieldData::Varint(EDITION_2026),
    });

    let pool = DescriptorPool::new(FileDescriptorSet {
        file: vec![file],
        ..Default::default()
    })
    .unwrap();
    let field = pool.message_by_name("Item").unwrap().field(1).unwrap();
    assert_eq!(field.presence(), FieldPresence::Explicit);
}

#[test]
fn editions_file_with_reserved_edition_values_is_rejected() {
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, Edition, FileDescriptorProto, FileDescriptorSet,
    };

    for edition in [
        Edition::EDITION_LEGACY,
        Edition::EDITION_1_TEST_ONLY,
        Edition::EDITION_2_TEST_ONLY,
        Edition::EDITION_UNSTABLE,
        Edition::EDITION_99999_TEST_ONLY,
        Edition::EDITION_MAX,
    ] {
        let set = FileDescriptorSet {
            file: vec![FileDescriptorProto {
                name: Some("unsupported-edition.proto".into()),
                package: Some("invalid.test".into()),
                syntax: Some("editions".into()),
                edition: Some(edition),
                message_type: vec![DescriptorProto {
                    name: Some("BadEdition".into()),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_set_rejected_without_mutating_pool(
            "unsupported-edition.proto",
            "invalid.test.BadEdition",
            set,
            |err| {
                assert!(matches!(
                    err,
                    PoolError::UnsupportedEdition { file, edition: number }
                        if file == "unsupported-edition.proto" && *number == edition as i32
                ));
            },
        );
    }
}

#[test]
fn recognized_file_syntax_keeps_its_field_presence() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, Edition, FileDescriptorProto, FileDescriptorSet,
    };

    for (syntax, edition, presence) in [
        (None, None, FieldPresence::Explicit),
        (Some(""), None, FieldPresence::Explicit),
        (Some("proto2"), None, FieldPresence::Explicit),
        (Some("proto3"), None, FieldPresence::Implicit),
        (
            Some("editions"),
            Some(Edition::EDITION_2023),
            FieldPresence::Explicit,
        ),
        (
            Some("editions"),
            Some(Edition::EDITION_2024),
            FieldPresence::Explicit,
        ),
    ] {
        let set = FileDescriptorSet {
            file: vec![FileDescriptorProto {
                name: Some("valid-syntax.proto".into()),
                syntax: syntax.map(Into::into),
                edition,
                message_type: vec![DescriptorProto {
                    name: Some("ValidSyntax".into()),
                    field: vec![scalar_field("value", 1, Type::TYPE_INT32)],
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut p = DescriptorPool::new(set.clone()).unwrap();
        assert_eq!(
            p.message_by_name("ValidSyntax")
                .unwrap()
                .field(1)
                .unwrap()
                .presence(),
            presence,
            "syntax {syntax:?}, edition {edition:?}"
        );

        let mut readded = set;
        readded.file[0].syntax = Some("prot3".into());
        p.add_file_descriptor_set(readded).unwrap();
        assert_eq!(p.files().len(), 1);
    }
}

#[test]
fn pool_registers_all_types() {
    let p = pool();
    assert!(p.message_by_name("reflect.test.Scalars").is_some());
    assert!(p.message_by_name("reflect.test.Containers").is_some());
    assert!(p.message_by_name("reflect.test.Inner").is_some());
    assert!(p.message_by_name("reflect.test.OneOf").is_some());
    assert!(p.enum_by_name("reflect.test.Color").is_some());
    assert!(p.message_by_name("reflect.editions.Editions").is_some());
    assert!(p.enum_by_name("reflect.editions.Status").is_some());
    // Wrong-kind lookups return None.
    assert!(p.enum_by_name("reflect.test.Scalars").is_none());
    assert!(p.message_by_name("reflect.test.Color").is_none());
    // Unregistered names return None.
    assert!(p.message_by_name("reflect.test.NoSuchType").is_none());
}

#[test]
fn scalar_fields_link_with_proto3_presence() {
    let p = pool();
    let scalars = p.message_by_name("reflect.test.Scalars").unwrap();
    // 17 fields: 15 scalars, f_opt, and f_field_mask.
    assert_eq!(scalars.fields().len(), 17);

    // Lookup by number.
    let f_int32 = scalars.field(3).unwrap();
    assert_eq!(f_int32.name(), "f_int32");
    assert_eq!(f_int32.json_name(), "fInt32");
    assert_eq!(
        f_int32.kind(),
        FieldKind::Singular(SingularKind::Scalar(ScalarType::Int32))
    );
    // proto3 implicit presence.
    assert_eq!(f_int32.presence(), FieldPresence::Implicit);

    // proto3 `optional` → explicit presence + synthetic oneof.
    let f_opt = scalars.field(16).unwrap();
    assert_eq!(f_opt.presence(), FieldPresence::Explicit);
    assert!(f_opt.oneof_index().is_some());
    let oneof_idx = f_opt.oneof_index().unwrap() as usize;
    assert!(scalars.oneofs()[oneof_idx].is_synthetic());
}

#[test]
fn container_fields_link_correctly() {
    let p = pool();
    let containers = p.message_by_name("reflect.test.Containers").unwrap();

    // packed_ints: repeated int32, packed by default (proto3).
    let packed = containers.field(1).unwrap();
    assert_eq!(
        packed.kind(),
        FieldKind::List(SingularKind::Scalar(ScalarType::Int32))
    );
    assert!(packed.is_packed());

    // strings: repeated string, never packed.
    let strings = containers.field(2).unwrap();
    assert_eq!(
        strings.kind(),
        FieldKind::List(SingularKind::Scalar(ScalarType::String))
    );
    assert!(!strings.is_packed());

    // tags: map<string, int32>.
    let tags = containers.field(3).unwrap();
    assert_eq!(
        tags.kind(),
        FieldKind::Map {
            key: ScalarType::String,
            value: SingularKind::Scalar(ScalarType::Int32),
        }
    );

    // children: map<int32, Inner>.
    let children = containers.field(4).unwrap();
    let inner_idx = p.message_index("reflect.test.Inner").unwrap();
    assert_eq!(
        children.kind(),
        FieldKind::Map {
            key: ScalarType::Int32,
            value: SingularKind::Message(inner_idx),
        }
    );

    // nested: Inner — singular message, explicit presence.
    let nested = containers.field(5).unwrap();
    assert_eq!(
        nested.kind(),
        FieldKind::Singular(SingularKind::Message(inner_idx))
    );
    assert_eq!(nested.presence(), FieldPresence::Explicit);

    // color: enum.
    let color = containers.field(6).unwrap();
    let color_idx = p.enum_index("reflect.test.Color").unwrap();
    assert_eq!(
        color.kind(),
        FieldKind::Singular(SingularKind::Enum(color_idx))
    );

    // colors: repeated enum, packed by default.
    let colors = containers.field(7).unwrap();
    assert_eq!(
        colors.kind(),
        FieldKind::List(SingularKind::Enum(color_idx))
    );
    assert!(colors.is_packed());
}

#[test]
fn enum_links_with_proto3_open() {
    let p = pool();
    let color = p.enum_by_name("reflect.test.Color").unwrap();
    assert_eq!(color.enum_type(), EnumType::Open);
    assert_eq!(color.values().len(), 4);
    assert_eq!(color.value(1).unwrap().name(), "RED");
    assert_eq!(color.value_by_name("BLUE").unwrap().number(), 3);
}

#[test]
fn leading_dot_in_package_keeps_other_enums() {
    use buffa_descriptor::generated::descriptor::{
        EnumDescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let file = |package: &str, value: &str| FileDescriptorProto {
        name: Some(format!("{package}.proto")),
        package: Some(package.into()),
        syntax: Some("proto3".into()),
        enum_type: vec![EnumDescriptorProto {
            name: Some("E".into()),
            value: vec![enum_value(value, 0)],
            ..Default::default()
        }],
        ..Default::default()
    };
    let pool = DescriptorPool::new(FileDescriptorSet {
        file: vec![file("a", "OWN"), file(".a", "OTHER"), file(".b", "ALONE")],
        ..Default::default()
    })
    .unwrap();
    assert_eq!(pool.enum_by_name("a.E").unwrap().values()[0].name(), "OWN");
}

#[test]
fn proto3_open_enum_first_value_must_be_zero() {
    use buffa_descriptor::generated::descriptor::{
        EnumDescriptorProto, EnumValueDescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let set = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("proto3-open-enum-nonzero.proto".into()),
            package: Some("invalid.test".into()),
            syntax: Some("proto3".into()),
            enum_type: vec![EnumDescriptorProto {
                name: Some("Status".into()),
                value: vec![
                    EnumValueDescriptorProto {
                        name: Some("ACTIVE".into()),
                        number: Some(1),
                        ..Default::default()
                    },
                    EnumValueDescriptorProto {
                        name: Some("UNSPECIFIED".into()),
                        number: Some(0),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    assert_set_rejected_without_mutating_pool(
        "proto3-open-enum-nonzero.proto",
        "invalid.test.Status",
        set,
        |err| {
            assert!(matches!(
                err,
                PoolError::OpenEnumFirstValueNotZero {
                    enum_name,
                    name,
                    number,
                } if enum_name == "invalid.test.Status"
                    && name == "ACTIVE"
                    && *number == 1
            ));
        },
    );
}

#[test]
fn editions_open_enum_first_value_must_be_zero() {
    use buffa_descriptor::generated::descriptor::feature_set::EnumType as FeatureEnumType;
    use buffa_descriptor::generated::descriptor::{
        Edition, EnumDescriptorProto, EnumOptions, EnumValueDescriptorProto, FeatureSet,
        FileDescriptorProto, FileDescriptorSet,
    };

    let set = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("editions-open-enum-nonzero.proto".into()),
            package: Some("invalid.test".into()),
            syntax: Some("editions".into()),
            edition: Some(Edition::EDITION_2023),
            enum_type: vec![EnumDescriptorProto {
                name: Some("Status".into()),
                value: vec![EnumValueDescriptorProto {
                    name: Some("ACTIVE".into()),
                    number: Some(1),
                    ..Default::default()
                }],
                options: EnumOptions {
                    features: buffa::MessageField::some(FeatureSet {
                        enum_type: Some(FeatureEnumType::OPEN),
                        ..Default::default()
                    }),
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    assert_set_rejected_without_mutating_pool(
        "editions-open-enum-nonzero.proto",
        "invalid.test.Status",
        set,
        |err| {
            assert!(matches!(
                err,
                PoolError::OpenEnumFirstValueNotZero {
                    enum_name,
                    name,
                    number,
                } if enum_name == "invalid.test.Status"
                    && name == "ACTIVE"
                    && *number == 1
            ));
        },
    );
}

#[test]
fn editions_closed_enum_first_value_can_be_nonzero() {
    use buffa_descriptor::generated::descriptor::feature_set::EnumType as FeatureEnumType;
    use buffa_descriptor::generated::descriptor::{
        Edition, EnumDescriptorProto, EnumOptions, EnumValueDescriptorProto, FeatureSet,
        FileDescriptorProto, FileDescriptorSet,
    };

    let pool = DescriptorPool::new(FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("editions-closed-enum-nonzero.proto".into()),
            package: Some("valid.test".into()),
            syntax: Some("editions".into()),
            edition: Some(Edition::EDITION_2023),
            enum_type: vec![EnumDescriptorProto {
                name: Some("Status".into()),
                value: vec![
                    EnumValueDescriptorProto {
                        name: Some("ACTIVE".into()),
                        number: Some(1),
                        ..Default::default()
                    },
                    EnumValueDescriptorProto {
                        name: Some("UNSPECIFIED".into()),
                        number: Some(0),
                        ..Default::default()
                    },
                ],
                options: EnumOptions {
                    features: buffa::MessageField::some(FeatureSet {
                        enum_type: Some(FeatureEnumType::CLOSED),
                        ..Default::default()
                    }),
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    })
    .expect("closed editions enums may start with a non-zero value");

    let status = pool.enum_by_name("valid.test.Status").unwrap();
    assert_eq!(status.enum_type(), EnumType::Closed);
    assert_eq!(status.values()[0].number(), 1);
}

#[test]
fn proto2_enum_first_value_can_be_nonzero() {
    use buffa_descriptor::generated::descriptor::{
        EnumDescriptorProto, EnumValueDescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    // proto2 enums are closed, so the open-enum rule does not apply; a
    // proto2 enum starting at 1 is the common real-world shape.
    let pool = DescriptorPool::new(FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("proto2-enum-nonzero.proto".into()),
            package: Some("valid.test".into()),
            syntax: Some("proto2".into()),
            enum_type: vec![EnumDescriptorProto {
                name: Some("Status".into()),
                value: vec![EnumValueDescriptorProto {
                    name: Some("ACTIVE".into()),
                    number: Some(1),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    })
    .expect("proto2 enums are closed and may start at any number");
    let status = pool.enum_by_name("valid.test.Status").unwrap();
    assert_eq!(status.values()[0].number(), 1);
}

#[test]
fn empty_open_enum_reports_empty_enum_not_the_first_value_rule() {
    use buffa_descriptor::generated::descriptor::{
        EnumDescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    // An empty enum is rejected as `EmptyEnum` (checked first, as protoc
    // does); the open-enum first-value rule must not be the one that fires,
    // nor panic on `value.first()` being `None`.
    let result = DescriptorPool::new(FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("proto3-empty-enum.proto".into()),
            package: Some("valid.test".into()),
            syntax: Some("proto3".into()),
            enum_type: vec![EnumDescriptorProto {
                name: Some("Empty".into()),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    });
    assert!(
        matches!(
            &result,
            Err(buffa_descriptor::PoolError::EmptyEnum { enum_name }) if enum_name == "valid.test.Empty"
        ),
        "{result:?}"
    );
}

#[test]
fn empty_enums_are_rejected_transactionally() {
    use buffa_descriptor::generated::descriptor::{
        EnumDescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let set = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("empty-enum.proto".into()),
            package: Some("invalid.test".into()),
            syntax: Some("proto3".into()),
            enum_type: vec![EnumDescriptorProto {
                name: Some("Empty".into()),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    assert_set_rejected_without_mutating_pool(
        "empty-enum.proto",
        "invalid.test.Empty",
        set,
        |err| {
            assert!(matches!(
                err,
                PoolError::EmptyEnum { enum_name } if enum_name == "invalid.test.Empty"
            ));
        },
    );
}

mod map_enum_defaults {
    use super::{assert_set_rejected_without_mutating_pool, enum_value, scalar_field};
    use buffa::Message;
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::{Label, Type};
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, EnumDescriptorProto, FileDescriptorProto, FileDescriptorSet,
        MessageOptions,
    };
    use buffa_descriptor::{DescriptorPool, PoolError};

    /// The `(nested, enum_first)` arguments of [`set`] that give distinct
    /// descriptor sets: `enum_first` moves a file-level enum into an imported
    /// file and does nothing for a nested enum.
    const SHAPES: [(bool, bool); 3] = [(false, false), (false, true), (true, false)];

    fn set(first: i32, nested: bool, enum_first: bool) -> FileDescriptorSet {
        let enum_name = if nested {
            ".map.test.M.E"
        } else {
            ".map.test.E"
        };
        let enumeration = EnumDescriptorProto {
            name: Some("E".into()),
            value: vec![
                enum_value("FIRST", first),
                enum_value("OTHER", i32::from(first == 0)),
            ],
            ..Default::default()
        };
        let mut message = DescriptorProto {
            name: Some("M".into()),
            field: vec![
                buffa_descriptor::generated::descriptor::FieldDescriptorProto {
                    label: Some(Label::LABEL_REPEATED),
                    type_name: Some(".map.test.M.ValuesEntry".into()),
                    ..scalar_field("values", 1, Type::TYPE_MESSAGE)
                },
            ],
            nested_type: vec![DescriptorProto {
                name: Some("ValuesEntry".into()),
                options: buffa::MessageField::some(MessageOptions {
                    map_entry: Some(true),
                    ..Default::default()
                }),
                field: vec![
                    scalar_field("key", 1, Type::TYPE_STRING),
                    buffa_descriptor::generated::descriptor::FieldDescriptorProto {
                        type_name: Some(enum_name.into()),
                        ..scalar_field("value", 2, Type::TYPE_ENUM)
                    },
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut file = FileDescriptorProto {
            name: Some("map.proto".into()),
            package: Some("map.test".into()),
            syntax: Some("proto2".into()),
            ..Default::default()
        };
        if nested {
            message.enum_type.push(enumeration);
        } else {
            file.enum_type.push(enumeration);
        }
        file.message_type.push(message);
        if enum_first && !nested {
            let imported = FileDescriptorProto {
                name: Some("enum.proto".into()),
                package: file.package.clone(),
                syntax: file.syntax.clone(),
                enum_type: core::mem::take(&mut file.enum_type),
                ..Default::default()
            };
            file.dependency.push("enum.proto".into());
            FileDescriptorSet {
                file: vec![imported, file],
                ..Default::default()
            }
        } else {
            FileDescriptorSet {
                file: vec![file],
                ..Default::default()
            }
        }
    }

    #[test]
    fn rejects_nonzero_first_map_enum_values_transactionally() {
        for first in [-1, 1, i32::MIN, i32::MAX] {
            for (nested, enum_first) in SHAPES {
                let set = set(first, nested, enum_first);
                let expected_enum = if nested { "map.test.M.E" } else { "map.test.E" };
                assert!(DescriptorPool::new(set.clone()).is_err());
                assert!(DescriptorPool::decode(&set.encode_to_vec()).is_err());
                assert_set_rejected_without_mutating_pool("map.proto", "map.test.M", set, |err| {
                    assert!(
                        matches!(err, PoolError::MapEnumFirstValueNotZero { field, enum_name, number } if field == "map.test.M.values" && enum_name == expected_enum && *number == first)
                    );
                    assert!(err.to_string().contains("must be zero"));
                });
            }
        }
    }

    #[test]
    fn checks_imported_enums_in_either_file_order() {
        for first in [0, 7] {
            for reverse in [false, true] {
                let mut set = set(first, false, true);
                if reverse {
                    set.file.reverse();
                }
                assert_eq!(DescriptorPool::new(set).is_ok(), first == 0);
            }
        }
    }

    #[test]
    fn checks_enums_already_in_the_pool() {
        for first in [0, 7] {
            let mut set = set(first, false, true);
            let enumeration = set.file.remove(0);
            let mut pool = DescriptorPool::new(FileDescriptorSet {
                file: vec![enumeration],
                ..Default::default()
            })
            .unwrap();
            assert_eq!(pool.add_file_descriptor_set(set).is_ok(), first == 0);
            assert_eq!(pool.messages().len(), if first == 0 { 2 } else { 0 });
            assert_eq!(pool.enums().len(), 1);
        }
    }

    #[test]
    fn accepts_zero_first_map_enum_values() {
        for (nested, enum_first) in SHAPES {
            DescriptorPool::new(set(0, nested, enum_first)).unwrap();
        }
    }

    /// The rule does not read the syntax. In an editions file it is
    /// reachable for a closed enum only, because an open enum with a nonzero
    /// first value fails its own rule first.
    #[test]
    fn editions_map_enum_values_must_start_at_zero() {
        use buffa_descriptor::generated::descriptor::feature_set::EnumType;
        use buffa_descriptor::generated::descriptor::{Edition, EnumOptions, FeatureSet};

        let mut closed = set(7, false, false);
        closed.file[0].syntax = Some("editions".into());
        closed.file[0].edition = Some(Edition::EDITION_2023);
        let mut open = closed.clone();
        closed.file[0].enum_type[0].options = EnumOptions {
            features: buffa::MessageField::some(FeatureSet {
                enum_type: Some(EnumType::CLOSED),
                ..Default::default()
            }),
            ..Default::default()
        }
        .into();

        let err = DescriptorPool::new(closed.clone()).unwrap_err();
        assert!(
            matches!(&err, PoolError::MapEnumFirstValueNotZero { field, enum_name, number } if field == "map.test.M.values" && enum_name == "map.test.E" && *number == 7),
            "{err:?}"
        );
        let err = DescriptorPool::new(open.clone()).unwrap_err();
        assert!(
            matches!(&err, PoolError::OpenEnumFirstValueNotZero { enum_name, .. } if enum_name == "map.test.E"),
            "{err:?}"
        );

        for set in [&mut closed, &mut open] {
            set.file[0].enum_type[0].value.swap(0, 1);
            DescriptorPool::new(set.clone()).unwrap();
        }
    }

    #[test]
    fn ordinary_proto2_enum_fields_may_start_nonzero() {
        let mut set = set(7, false, false);
        set.file[0].message_type[0].field = vec![
            buffa_descriptor::generated::descriptor::FieldDescriptorProto {
                type_name: Some(".map.test.E".into()),
                ..scalar_field("value", 1, Type::TYPE_ENUM)
            },
        ];
        set.file[0].message_type[0].nested_type.clear();
        DescriptorPool::new(set).unwrap();
    }
}

#[test]
fn scalar_fields_with_type_name_are_rejected_transactionally() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::DescriptorProto;

    let mut field = scalar_field("value", 1, Type::TYPE_INT32);
    field.type_name = Some(".invalid.test.Other".into());

    assert_rejected_without_mutating_pool(
        "scalar-type-name.proto",
        "invalid.test.ScalarTypeName",
        DescriptorProto {
            name: Some("ScalarTypeName".into()),
            field: vec![field],
            ..Default::default()
        },
        |err| {
            assert!(matches!(
                err,
                PoolError::UnexpectedTypeName { field, type_name }
                    if field == "invalid.test.ScalarTypeName.value"
                        && type_name == ".invalid.test.Other"
            ));
            assert_eq!(
                err.to_string(),
                "field invalid.test.ScalarTypeName.value with scalar type has type_name \".invalid.test.Other\""
            );
        },
    );
}

#[test]
fn scalar_extensions_with_type_name_are_rejected_transactionally() {
    use buffa_descriptor::generated::descriptor::descriptor_proto::ExtensionRange;
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let set = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("scalar-extension-type-name.proto".into()),
            package: Some("invalid.test".into()),
            syntax: Some("proto2".into()),
            message_type: vec![DescriptorProto {
                name: Some("Extendable".into()),
                extension_range: vec![ExtensionRange {
                    start: Some(100),
                    end: Some(200),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            extension: vec![FieldDescriptorProto {
                extendee: Some(".invalid.test.Extendable".into()),
                type_name: Some(".invalid.test.Extendable".into()),
                ..scalar_field("flag", 100, Type::TYPE_BOOL)
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    assert_set_rejected_without_mutating_pool(
        "scalar-extension-type-name.proto",
        "invalid.test.Extendable",
        set,
        |err| {
            assert!(
                matches!(
                    err,
                    PoolError::UnexpectedTypeName { field, type_name }
                        if field == "invalid.test.flag"
                            && type_name == ".invalid.test.Extendable"
                ),
                "unexpected error: {err}"
            );
        },
    );
}

#[test]
fn missing_field_type_name_names_the_field() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::DescriptorProto;

    assert_rejected_without_mutating_pool(
        "missing-field-type-name.proto",
        "invalid.test.MissingFieldTypeName",
        DescriptorProto {
            name: Some("MissingFieldTypeName".into()),
            field: vec![scalar_field("value", 1, Type::TYPE_MESSAGE)],
            ..Default::default()
        },
        |err| {
            assert!(
                matches!(
                    err,
                    PoolError::MissingTypeName { field }
                        if field == "invalid.test.MissingFieldTypeName.value"
                ),
                "unexpected error: {err}"
            );
            assert_eq!(
                err.to_string(),
                "field invalid.test.MissingFieldTypeName.value has no type_name"
            );
        },
    );
}

#[test]
fn missing_extension_extendee_names_the_extension() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::{
        FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let set = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("missing-extendee.proto".into()),
            package: Some("invalid.test".into()),
            syntax: Some("proto2".into()),
            extension: vec![FieldDescriptorProto {
                ..scalar_field("flag", 100, Type::TYPE_BOOL)
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    assert_set_rejected_without_mutating_pool(
        "missing-extendee.proto",
        "invalid.test.flag",
        set,
        |err| {
            assert!(
                matches!(
                    err,
                    PoolError::MissingExtendee { extension }
                        if extension == "invalid.test.flag"
                ),
                "unexpected error: {err}"
            );
            assert_eq!(
                err.to_string(),
                "extension invalid.test.flag has no extendee"
            );
        },
    );
}

#[test]
fn missing_method_input_type_names_the_method() {
    use buffa_descriptor::generated::descriptor::{
        FileDescriptorProto, FileDescriptorSet, MethodDescriptorProto, ServiceDescriptorProto,
    };

    let set = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("missing-input-type.proto".into()),
            package: Some("invalid.test".into()),
            syntax: Some("proto3".into()),
            dependency: vec!["reflect_test.proto".into()],
            service: vec![ServiceDescriptorProto {
                name: Some("Gateway".into()),
                method: vec![MethodDescriptorProto {
                    name: Some("Call".into()),
                    output_type: Some(".reflect.test.Inner".into()),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    assert_set_rejected_without_mutating_pool(
        "missing-input-type.proto",
        "invalid.test.Gateway.Call",
        set,
        |err| {
            assert!(
                matches!(
                    err,
                    PoolError::MissingMethodInputType { method }
                        if method == "invalid.test.Gateway.Call"
                ),
                "unexpected error: {err}"
            );
            assert_eq!(
                err.to_string(),
                "method invalid.test.Gateway.Call has no input_type"
            );
        },
    );
}

#[test]
fn missing_method_output_type_names_the_method() {
    use buffa_descriptor::generated::descriptor::{
        FileDescriptorProto, FileDescriptorSet, MethodDescriptorProto, ServiceDescriptorProto,
    };

    let set = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("missing-output-type.proto".into()),
            package: Some("invalid.test".into()),
            syntax: Some("proto3".into()),
            dependency: vec!["reflect_test.proto".into()],
            service: vec![ServiceDescriptorProto {
                name: Some("Gateway".into()),
                method: vec![MethodDescriptorProto {
                    name: Some("Call".into()),
                    input_type: Some(".reflect.test.Inner".into()),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    assert_set_rejected_without_mutating_pool(
        "missing-output-type.proto",
        "invalid.test.Gateway.Call",
        set,
        |err| {
            assert!(
                matches!(
                    err,
                    PoolError::MissingMethodOutputType { method }
                        if method == "invalid.test.Gateway.Call"
                ),
                "unexpected error: {err}"
            );
            assert_eq!(
                err.to_string(),
                "method invalid.test.Gateway.Call has no output_type"
            );
        },
    );
}

#[test]
fn scalar_map_values_with_type_name_are_rejected_transactionally() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::{Label, Type};
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FieldDescriptorProto, MessageOptions,
    };

    let entry = DescriptorProto {
        name: Some("ByIdEntry".into()),
        field: vec![
            scalar_field("key", 1, Type::TYPE_INT32),
            FieldDescriptorProto {
                type_name: Some(".invalid.test.Other".into()),
                ..scalar_field("value", 2, Type::TYPE_STRING)
            },
        ],
        options: buffa::MessageField::some(MessageOptions {
            map_entry: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    };

    assert_rejected_without_mutating_pool(
        "scalar-map-value-type-name.proto",
        "invalid.test.MapValueTypeName",
        DescriptorProto {
            name: Some("MapValueTypeName".into()),
            field: vec![FieldDescriptorProto {
                name: Some("by_id".into()),
                number: Some(1),
                label: Some(Label::LABEL_REPEATED),
                r#type: Some(Type::TYPE_MESSAGE),
                type_name: Some(".invalid.test.MapValueTypeName.ByIdEntry".into()),
                ..Default::default()
            }],
            nested_type: vec![entry],
            ..Default::default()
        },
        |err| {
            assert!(
                matches!(
                    err,
                    PoolError::UnexpectedTypeName { field, type_name }
                        if field == "invalid.test.MapValueTypeName.by_id"
                            && type_name == ".invalid.test.Other"
                ),
                "unexpected error: {err}"
            );
        },
    );
}

/// Links a proto3 file holding one message, `valid.test.Holder`, with the
/// given field, and returns that field's linked kind.
fn linked_kind_of_single_field(
    field: buffa_descriptor::generated::descriptor::FieldDescriptorProto,
) -> FieldKind {
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let number = u32::try_from(field.number.unwrap()).unwrap();
    let mut p = DescriptorPool::decode(FDS_BYTES).unwrap();
    p.add_file_descriptor_set(FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("single-field.proto".into()),
            package: Some("valid.test".into()),
            syntax: Some("proto3".into()),
            message_type: vec![DescriptorProto {
                name: Some("Holder".into()),
                field: vec![field],
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    })
    .unwrap();
    p.message_by_name("valid.test.Holder")
        .unwrap()
        .field(number)
        .unwrap()
        .kind()
}

#[test]
fn scalar_fields_with_an_empty_type_name_are_accepted() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::FieldDescriptorProto;

    let kind = linked_kind_of_single_field(FieldDescriptorProto {
        type_name: Some(String::new()),
        ..scalar_field("value", 1, Type::TYPE_INT32)
    });
    assert_eq!(
        kind,
        FieldKind::Singular(SingularKind::Scalar(ScalarType::Int32))
    );
}

/// A field with `type` unset and `type_name` set: the form whose kind the
/// pool infers.
fn typeless_field(
    name: &str,
    number: i32,
    label: buffa_descriptor::generated::descriptor::field_descriptor_proto::Label,
    type_name: &str,
) -> buffa_descriptor::generated::descriptor::FieldDescriptorProto {
    buffa_descriptor::generated::descriptor::FieldDescriptorProto {
        name: Some(name.into()),
        number: Some(number),
        label: Some(label),
        type_name: Some(type_name.into()),
        ..Default::default()
    }
}

#[test]
fn type_name_infers_missing_message_and_enum_types() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Label;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, EnumDescriptorProto, FieldDescriptorProto, FileDescriptorProto,
        FileDescriptorSet, OneofDescriptorProto,
    };

    let mut p = DescriptorPool::decode(FDS_BYTES).unwrap();
    p.add_file_descriptor_set(FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("inferred-field-type.proto".into()),
            package: Some("valid.test".into()),
            syntax: Some("proto3".into()),
            message_type: vec![
                DescriptorProto {
                    name: Some("Target".into()),
                    ..Default::default()
                },
                DescriptorProto {
                    name: Some("Holder".into()),
                    field: vec![
                        typeless_field("target", 1, Label::LABEL_OPTIONAL, ".valid.test.Target"),
                        typeless_field("kind", 2, Label::LABEL_OPTIONAL, ".valid.test.Kind"),
                        FieldDescriptorProto {
                            oneof_index: Some(0),
                            ..typeless_field(
                                "chosen",
                                3,
                                Label::LABEL_OPTIONAL,
                                ".valid.test.Target",
                            )
                        },
                    ],
                    oneof_decl: vec![OneofDescriptorProto {
                        name: Some("choice".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ],
            enum_type: vec![EnumDescriptorProto {
                name: Some("Kind".into()),
                value: vec![enum_value("KIND_UNSPECIFIED", 0)],
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    })
    .unwrap();

    let holder = p.message_by_name("valid.test.Holder").unwrap();
    assert_eq!(
        holder.field(1).unwrap().kind(),
        FieldKind::Singular(SingularKind::Message(
            p.message_index("valid.test.Target").unwrap()
        ))
    );
    assert_eq!(
        holder.field(2).unwrap().kind(),
        FieldKind::Singular(SingularKind::Enum(p.enum_index("valid.test.Kind").unwrap()))
    );
    assert_eq!(
        holder.field(3).unwrap().kind(),
        FieldKind::Singular(SingularKind::Message(
            p.message_index("valid.test.Target").unwrap()
        ))
    );
    // Presence follows the inferred kind: a proto3 message field has explicit
    // presence, which a `double` would not have.
    assert_eq!(holder.field(1).unwrap().presence(), FieldPresence::Explicit);
    assert_eq!(holder.field(2).unwrap().presence(), FieldPresence::Implicit);
}

/// `files()`, `file_by_name()` and `file_containing_symbol()` return a file
/// exactly as it was added: linking resolves an unset `type` and a
/// `type_name` without its leading dot, but writes neither back (#642).
#[test]
fn file_accessors_return_the_proto_as_added() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Label;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let file = FileDescriptorProto {
        name: Some("as-added.proto".into()),
        package: Some("as_added".into()),
        syntax: Some("proto3".into()),
        message_type: vec![
            DescriptorProto {
                name: Some("Target".into()),
                ..Default::default()
            },
            DescriptorProto {
                name: Some("Holder".into()),
                field: vec![typeless_field(
                    "target",
                    1,
                    Label::LABEL_OPTIONAL,
                    "as_added.Target",
                )],
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let pool = DescriptorPool::new(FileDescriptorSet {
        file: vec![file.clone()],
        ..Default::default()
    })
    .unwrap();

    assert_eq!(
        pool.message_by_name("as_added.Holder")
            .unwrap()
            .field(1)
            .unwrap()
            .kind(),
        FieldKind::Singular(SingularKind::Message(
            pool.message_index("as_added.Target").unwrap()
        ))
    );
    assert_eq!(pool.files(), std::slice::from_ref(&file));
    assert_eq!(pool.file_by_name("as-added.proto"), Some(&file));
    assert_eq!(pool.file_containing_symbol("as_added.Holder"), Some(&file));
}

/// Only a non-empty `type_name` starts the inference: a field with `type`
/// unset and nothing to resolve links as `double`, the proto default.
#[test]
fn fields_with_no_type_and_no_type_name_link_as_double() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Label;
    use buffa_descriptor::generated::descriptor::FieldDescriptorProto;

    for type_name in [None, Some(String::new())] {
        let kind = linked_kind_of_single_field(FieldDescriptorProto {
            name: Some("value".into()),
            number: Some(1),
            label: Some(Label::LABEL_OPTIONAL),
            type_name: type_name.clone(),
            ..Default::default()
        });
        assert_eq!(
            kind,
            FieldKind::Singular(SingularKind::Scalar(ScalarType::Double)),
            "type_name: {type_name:?}"
        );
    }
}

#[test]
fn inferred_kinds_cover_repeated_map_and_extension_fields() {
    use buffa_descriptor::generated::descriptor::descriptor_proto::ExtensionRange;
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::{Label, Type};
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, EnumDescriptorProto, FieldDescriptorProto, FileDescriptorProto,
        FileDescriptorSet, MessageOptions,
    };

    let map_entry = |name: &str, key: Type, value_type_name: &str| DescriptorProto {
        name: Some(name.into()),
        field: vec![
            scalar_field("key", 1, key),
            typeless_field("value", 2, Label::LABEL_OPTIONAL, value_type_name),
        ],
        options: buffa::MessageField::some(MessageOptions {
            map_entry: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    };

    let pool = DescriptorPool::new(FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("inferred-containers.proto".into()),
            package: Some("valid.test".into()),
            syntax: Some("proto2".into()),
            message_type: vec![
                DescriptorProto {
                    name: Some("Target".into()),
                    ..Default::default()
                },
                DescriptorProto {
                    name: Some("Extendable".into()),
                    extension_range: vec![ExtensionRange {
                        start: Some(100),
                        end: Some(200),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                DescriptorProto {
                    name: Some("Holder".into()),
                    field: vec![
                        typeless_field("kinds", 1, Label::LABEL_REPEATED, ".valid.test.Kind"),
                        typeless_field(
                            "by_id",
                            2,
                            Label::LABEL_REPEATED,
                            ".valid.test.Holder.ByIdEntry",
                        ),
                        typeless_field(
                            "by_name",
                            3,
                            Label::LABEL_REPEATED,
                            ".valid.test.Holder.ByNameEntry",
                        ),
                        typeless_field("targets", 4, Label::LABEL_REPEATED, ".valid.test.Target"),
                    ],
                    nested_type: vec![
                        map_entry("ByIdEntry", Type::TYPE_INT32, ".valid.test.Target"),
                        map_entry("ByNameEntry", Type::TYPE_STRING, ".valid.test.Kind"),
                    ],
                    extension: vec![FieldDescriptorProto {
                        extendee: Some(".valid.test.Extendable".into()),
                        ..typeless_field("kind_ext", 101, Label::LABEL_OPTIONAL, ".valid.test.Kind")
                    }],
                    ..Default::default()
                },
            ],
            enum_type: vec![EnumDescriptorProto {
                name: Some("Kind".into()),
                value: vec![enum_value("KIND_UNSPECIFIED", 0)],
                ..Default::default()
            }],
            extension: vec![FieldDescriptorProto {
                extendee: Some(".valid.test.Extendable".into()),
                ..typeless_field(
                    "target_ext",
                    100,
                    Label::LABEL_OPTIONAL,
                    ".valid.test.Target",
                )
            }],
            ..Default::default()
        }],
        ..Default::default()
    })
    .expect("fields with an inferred kind link");

    let target = SingularKind::Message(pool.message_index("valid.test.Target").unwrap());
    let kind = SingularKind::Enum(pool.enum_index("valid.test.Kind").unwrap());
    let holder = pool.message_by_name("valid.test.Holder").unwrap();
    assert_eq!(holder.field(1).unwrap().kind(), FieldKind::List(kind));
    assert_eq!(
        holder.field(2).unwrap().kind(),
        FieldKind::Map {
            key: ScalarType::Int32,
            value: target,
        }
    );
    assert_eq!(
        holder.field(3).unwrap().kind(),
        FieldKind::Map {
            key: ScalarType::String,
            value: kind,
        }
    );
    assert_eq!(holder.field(4).unwrap().kind(), FieldKind::List(target));
    assert_eq!(
        pool.extension_by_name("valid.test.target_ext")
            .unwrap()
            .field()
            .kind(),
        FieldKind::Singular(target)
    );
    assert_eq!(
        pool.extension_by_name("valid.test.Holder.kind_ext")
            .unwrap()
            .field()
            .kind(),
        FieldKind::Singular(kind)
    );
}

/// An inferred message field takes its wire encoding from the edition
/// features, as a field with `TYPE_MESSAGE` does.
#[test]
fn inferred_message_fields_follow_the_message_encoding_feature() {
    use buffa_descriptor::generated::descriptor::feature_set::MessageEncoding;
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Label;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, Edition, FeatureSet, FieldDescriptorProto, FieldOptions,
        FileDescriptorProto, FileDescriptorSet,
    };

    let pool = DescriptorPool::new(FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("inferred-delimited.proto".into()),
            package: Some("valid.test".into()),
            syntax: Some("editions".into()),
            edition: Some(Edition::EDITION_2023),
            message_type: vec![
                DescriptorProto {
                    name: Some("Target".into()),
                    ..Default::default()
                },
                DescriptorProto {
                    name: Some("Holder".into()),
                    field: vec![
                        typeless_field("prefixed", 1, Label::LABEL_OPTIONAL, ".valid.test.Target"),
                        FieldDescriptorProto {
                            options: FieldOptions {
                                features: buffa::MessageField::some(FeatureSet {
                                    message_encoding: Some(MessageEncoding::DELIMITED),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            }
                            .into(),
                            ..typeless_field(
                                "delimited",
                                2,
                                Label::LABEL_OPTIONAL,
                                ".valid.test.Target",
                            )
                        },
                    ],
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        ..Default::default()
    })
    .expect("fields with an inferred kind link");

    let target = SingularKind::Message(pool.message_index("valid.test.Target").unwrap());
    let holder = pool.message_by_name("valid.test.Holder").unwrap();
    let prefixed = holder.field(1).unwrap();
    assert_eq!(prefixed.kind(), FieldKind::Singular(target));
    assert!(!prefixed.is_delimited());
    let delimited = holder.field(2).unwrap();
    assert_eq!(delimited.kind(), FieldKind::Singular(target));
    assert!(delimited.is_delimited());
}

/// A name that no type has is unresolved, written fully qualified or relative.
#[test]
fn unresolved_inferred_type_names_are_rejected_transactionally() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Label;
    use buffa_descriptor::generated::descriptor::DescriptorProto;

    for type_name in [".invalid.test.Missing", "Missing", "Holder.Missing"] {
        assert_rejected_without_mutating_pool(
            "inferred-unresolved.proto",
            "invalid.test.Holder",
            DescriptorProto {
                name: Some("Holder".into()),
                field: vec![typeless_field("value", 1, Label::LABEL_OPTIONAL, type_name)],
                ..Default::default()
            },
            |err| {
                assert!(
                    matches!(
                        err,
                        PoolError::UnresolvedTypeName { type_name: got, field }
                            if got == type_name && field == "invalid.test.Holder.value"
                    ),
                    "unexpected error: {err}"
                );
            },
        );
    }
}

mod relative_type_names {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::{Label, Type};
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet,
        MethodDescriptorProto, ServiceDescriptorProto,
    };
    use buffa_descriptor::{DescriptorPool, FieldKind, PoolError, SingularKind};

    fn msg_field(name: &str, number: i32, type_name: &str) -> FieldDescriptorProto {
        FieldDescriptorProto {
            name: Some(name.into()),
            number: Some(number),
            label: Some(Label::LABEL_OPTIONAL),
            r#type: Some(Type::TYPE_MESSAGE),
            type_name: Some(type_name.into()),
            ..Default::default()
        }
    }

    fn message(
        name: &str,
        field: Vec<FieldDescriptorProto>,
        nested_type: Vec<DescriptorProto>,
    ) -> DescriptorProto {
        DescriptorProto {
            name: Some(name.into()),
            field,
            nested_type,
            ..Default::default()
        }
    }

    fn file(
        name: &str,
        package: Option<&str>,
        dependency: &[&str],
        message_type: Vec<DescriptorProto>,
    ) -> FileDescriptorProto {
        FileDescriptorProto {
            name: Some(name.into()),
            package: package.map(Into::into),
            syntax: Some("proto3".into()),
            dependency: dependency.iter().map(|d| (*d).to_string()).collect(),
            message_type,
            ..Default::default()
        }
    }

    fn empty(name: &str) -> DescriptorProto {
        message(name, vec![], vec![])
    }

    fn link(files: Vec<FileDescriptorProto>) -> Result<DescriptorPool, PoolError> {
        DescriptorPool::new(FileDescriptorSet {
            file: files,
            ..Default::default()
        })
    }

    /// Asserts that field `number` of `message` links to the message `target`.
    fn assert_links(pool: &DescriptorPool, message: &str, number: u32, target: &str) {
        let holder = pool.message_by_name(message).unwrap();
        let expected = SingularKind::Message(pool.message_index(target).unwrap());
        assert_eq!(
            holder.field(number).unwrap().kind(),
            FieldKind::Singular(expected)
        );
    }

    /// protoc and protobuf-go try each enclosing scope, innermost first, so a
    /// package-level `M` wins over a root-level `M` from a file with no
    /// package.
    #[test]
    fn a_name_without_a_leading_dot_resolves_against_the_enclosing_scopes() {
        let mut a = file(
            "a.proto",
            Some("a"),
            &["root.proto"],
            vec![
                empty("M"),
                message(
                    "Holder",
                    vec![msg_field("innermost_scope", 1, "M")],
                    vec![empty("M")],
                ),
                message(
                    "Other",
                    vec![
                        msg_field("package_level", 1, "M"),
                        msg_field("nested", 2, "Holder.M"),
                        msg_field("dotless_full_name", 3, "a.M"),
                        msg_field("root", 4, ".M"),
                    ],
                    vec![],
                ),
            ],
        );
        a.service = vec![ServiceDescriptorProto {
            name: Some("Svc".into()),
            method: vec![MethodDescriptorProto {
                name: Some("Call".into()),
                input_type: Some("M".into()),
                output_type: Some("Holder.M".into()),
                ..Default::default()
            }],
            ..Default::default()
        }];
        let root = file("root.proto", None, &[], vec![empty("M")]);
        let pool = link(vec![root, a]).expect("relative names link");

        assert_links(&pool, "a.Holder", 1, "a.Holder.M");
        assert_links(&pool, "a.Other", 1, "a.M");
        assert_links(&pool, "a.Other", 2, "a.Holder.M");
        assert_links(&pool, "a.Other", 3, "a.M");
        assert_links(&pool, "a.Other", 4, "M");
        let call = &pool.service_by_name("a.Svc").unwrap().methods()[0];
        assert_eq!(call.input(), pool.message_index("a.M").unwrap());
        assert_eq!(call.output(), pool.message_index("a.Holder.M").unwrap());
    }

    /// A compound name stops at the innermost scope that defines its first
    /// component, so `Bar.Baz` inside `Foo` looks in `Foo.Bar` only, as in
    /// protoc.
    #[test]
    fn a_compound_name_stops_at_the_innermost_scope_of_its_first_component() {
        let t = file(
            "t.proto",
            Some("t"),
            &[],
            vec![
                message("Bar", vec![], vec![empty("Baz")]),
                message(
                    "Foo",
                    vec![msg_field("nested_baz", 1, "Bar.Baz")],
                    vec![empty("Bar")],
                ),
            ],
        );
        let err = link(vec![t]).unwrap_err();
        assert!(
            matches!(
                &err,
                PoolError::UnresolvedTypeName { type_name, field }
                    if type_name == "Bar.Baz" && field == "t.Foo.nested_baz"
            ),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn a_partly_qualified_name_resolves_through_an_enclosing_package() {
        let xy = file(
            "xy.proto",
            Some("x.y"),
            &[],
            vec![
                empty("M"),
                message("Holder", vec![msg_field("m", 1, "y.M")], vec![]),
            ],
        );
        let pool = link(vec![xy]).expect("partly qualified name links");
        assert_links(&pool, "x.y.Holder", 1, "x.y.M");
    }

    /// protoc passes over a match in a file the referring file does not
    /// import and keeps looking further out.
    #[test]
    fn a_match_in_a_file_that_is_not_imported_is_passed_over() {
        let hidden = file("hidden.proto", Some("a"), &[], vec![empty("M")]);
        let root = file("root.proto", None, &[], vec![empty("M")]);
        let holder = message("Holder", vec![msg_field("m", 1, "M")], vec![]);
        let user = |deps: &[&str]| file("user.proto", Some("a"), deps, vec![holder.clone()]);

        let linked = link(vec![hidden.clone(), root, user(&["root.proto"])])
            .expect("the imported root-level M links");
        assert_links(&linked, "a.Holder", 1, "M");

        let err = link(vec![hidden, user(&[])]).unwrap_err();
        assert!(
            matches!(
                &err,
                PoolError::TypeNotImported { field, defined_in, .. }
                    if field == "a.Holder.m" && defined_in == "hidden.proto"
            ),
            "unexpected error: {err}"
        );
    }

    /// A file that the referring file does not import can't change what a
    /// compound name refers to.
    #[test]
    fn a_compound_name_ignores_scopes_that_are_not_imported() {
        let other = file("other.proto", Some("a.b"), &[], vec![empty("X")]);
        let b_message = file("b.proto", Some("a"), &[], vec![empty("c")]);
        let user = file(
            "user.proto",
            Some("a"),
            &["b.proto2", "c.proto"],
            vec![message(
                "Holder",
                vec![msg_field("b", 1, "b.M"), msg_field("c", 2, "c.M")],
                vec![],
            )],
        );
        let root_b = file("b.proto2", Some("b"), &[], vec![empty("M")]);
        let root_c = file("c.proto", Some("c"), &[], vec![empty("M")]);
        let pool = link(vec![other, b_message, root_b, root_c, user]).expect("both link");
        assert_links(&pool, "a.Holder", 1, "b.M");
        assert_links(&pool, "a.Holder", 2, "c.M");
    }
}

#[test]
fn oneof_links() {
    let p = pool();
    let oneof = p.message_by_name("reflect.test.OneOf").unwrap();
    assert_eq!(oneof.oneofs().len(), 1);
    let o = &oneof.oneofs()[0];
    assert_eq!(o.name(), "variant");
    assert!(!o.is_synthetic());
    assert_eq!(o.field_indices(), vec![0, 1, 2]);
}

#[test]
fn duplicate_oneof_names_are_rejected_transactionally() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FieldDescriptorProto, OneofDescriptorProto,
    };

    // Each oneof gets a member so the descriptor is invalid for the duplicate
    // name alone (protoc separately rejects an empty oneof).
    let member = |name: &str, number: i32, oneof: i32| FieldDescriptorProto {
        oneof_index: Some(oneof),
        ..scalar_field(name, number, Type::TYPE_INT32)
    };
    assert_rejected_without_mutating_pool(
        "duplicate-oneof-name.proto",
        "invalid.test.DuplicateOneof",
        DescriptorProto {
            name: Some("DuplicateOneof".into()),
            field: vec![member("a", 1, 0), member("b", 2, 1)],
            oneof_decl: vec![
                OneofDescriptorProto {
                    name: Some("choice".into()),
                    ..Default::default()
                },
                OneofDescriptorProto {
                    name: Some("choice".into()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        },
        |err| {
            assert!(matches!(
                err,
                PoolError::DuplicateOneofName { message, name }
                    if message == "invalid.test.DuplicateOneof" && name == "choice"
            ));
            assert_eq!(
                err.to_string(),
                "message invalid.test.DuplicateOneof declares oneof name \"choice\" more than once"
            );
        },
    );
}

#[test]
fn field_oneof_name_collisions_are_rejected_transactionally() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, Edition, FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet,
        OneofDescriptorProto,
    };

    for (syntax, edition) in [
        ("proto2", None),
        ("proto3", None),
        ("editions", Some(Edition::EDITION_2023)),
        ("editions", Some(Edition::EDITION_2024)),
    ] {
        for member in [false, true] {
            for nested in [false, true] {
                let mut fields = vec![FieldDescriptorProto {
                    oneof_index: member.then_some(0),
                    ..scalar_field("choice", 1, Type::TYPE_INT32)
                }];
                if !member {
                    fields.push(FieldDescriptorProto {
                        oneof_index: Some(0),
                        ..scalar_field("value", 2, Type::TYPE_INT32)
                    });
                }
                let message = DescriptorProto {
                    name: Some("Collision".into()),
                    field: fields,
                    oneof_decl: vec![OneofDescriptorProto {
                        name: Some("choice".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                };
                let (message, symbol) = if nested {
                    (
                        DescriptorProto {
                            name: Some("Outer".into()),
                            nested_type: vec![message],
                            ..Default::default()
                        },
                        "invalid.test.Outer.Collision.choice",
                    )
                } else {
                    (message, "invalid.test.Collision.choice")
                };
                assert_set_rejected_without_mutating_pool(
                    "field-oneof-collision.proto",
                    symbol,
                    FileDescriptorSet {
                        file: vec![FileDescriptorProto {
                            name: Some("field-oneof-collision.proto".into()),
                            package: Some("invalid.test".into()),
                            syntax: Some(syntax.into()),
                            edition,
                            message_type: vec![message],
                            ..Default::default()
                        }],
                        ..Default::default()
                    },
                    |err| {
                        assert!(matches!(err, PoolError::DuplicateName(name) if name == symbol));
                        assert_eq!(err.to_string(), format!("duplicate symbol name {symbol:?}"));
                    },
                );
            }
        }
    }
}

#[test]
fn synthetic_oneof_name_collisions_are_rejected_transactionally() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FieldDescriptorProto, OneofDescriptorProto,
    };

    assert_rejected_without_mutating_pool(
        "synthetic-oneof-name-collision.proto",
        "invalid.test.Collision",
        DescriptorProto {
            name: Some("Collision".into()),
            field: vec![
                FieldDescriptorProto {
                    oneof_index: Some(0),
                    proto3_optional: Some(true),
                    ..scalar_field("value", 1, Type::TYPE_INT32)
                },
                scalar_field("_value", 2, Type::TYPE_INT32),
            ],
            oneof_decl: vec![OneofDescriptorProto {
                name: Some("_value".into()),
                ..Default::default()
            }],
            ..Default::default()
        },
        |err| {
            assert!(matches!(
                err,
                PoolError::DuplicateName(name) if name == "invalid.test.Collision._value"
            ));
        },
    );
}

#[test]
fn oneof_names_do_not_conflict_with_json_names_or_other_message_scopes() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet,
        OneofDescriptorProto,
    };

    let mut p = DescriptorPool::decode(FDS_BYTES).unwrap();
    p.add_file_descriptor_set(FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("valid-oneof-name-overlap.proto".into()),
            package: Some("valid.test".into()),
            syntax: Some("proto3".into()),
            message_type: vec![
                DescriptorProto {
                    name: Some("WithOneof".into()),
                    field: vec![
                        FieldDescriptorProto {
                            oneof_index: Some(0),
                            json_name: Some("choice".into()),
                            ..scalar_field("value", 1, Type::TYPE_INT32)
                        },
                        scalar_field("choice_suffix", 2, Type::TYPE_INT32),
                        scalar_field("Choice", 3, Type::TYPE_INT32),
                    ],
                    oneof_decl: vec![OneofDescriptorProto {
                        name: Some("choice".into()),
                        ..Default::default()
                    }],
                    nested_type: vec![DescriptorProto {
                        name: Some("Inner".into()),
                        field: vec![scalar_field("choice", 1, Type::TYPE_INT32)],
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                DescriptorProto {
                    name: Some("Sibling".into()),
                    field: vec![scalar_field("choice", 1, Type::TYPE_INT32)],
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        ..Default::default()
    })
    .unwrap();

    let message = p.message_by_name("valid.test.WithOneof").unwrap();
    assert_eq!(message.oneofs()[0].name(), "choice");
    assert_eq!(message.field_by_name("choice").unwrap().name(), "value");
    assert_eq!(message.fields().len(), 3);
    for name in ["valid.test.WithOneof.Inner", "valid.test.Sibling"] {
        assert_eq!(
            p.message_by_name(name)
                .unwrap()
                .field_by_name("choice")
                .unwrap()
                .name(),
            "choice"
        );
    }
}

#[test]
fn distinct_oneof_names_are_accepted() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet,
        OneofDescriptorProto,
    };

    let mut p = DescriptorPool::decode(FDS_BYTES).unwrap();
    p.add_file_descriptor_set(FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("distinct-oneof-names.proto".into()),
            package: Some("valid.test".into()),
            syntax: Some("proto3".into()),
            message_type: vec![DescriptorProto {
                name: Some("DistinctOneofs".into()),
                field: vec![
                    FieldDescriptorProto {
                        oneof_index: Some(0),
                        ..scalar_field("a", 1, Type::TYPE_INT32)
                    },
                    FieldDescriptorProto {
                        oneof_index: Some(1),
                        ..scalar_field("b", 2, Type::TYPE_STRING)
                    },
                ],
                oneof_decl: vec![
                    OneofDescriptorProto {
                        name: Some("first".into()),
                        ..Default::default()
                    },
                    OneofDescriptorProto {
                        name: Some("second".into()),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    })
    .unwrap();

    let message = p.message_by_name("valid.test.DistinctOneofs").unwrap();
    assert_eq!(
        message
            .oneofs()
            .iter()
            .map(|oneof| oneof.name())
            .collect::<Vec<_>>(),
        ["first", "second"]
    );
    assert_eq!(message.oneofs()[0].field_indices(), [0]);
    assert_eq!(message.oneofs()[1].field_indices(), [1]);
}

#[test]
fn editions_feature_resolution() {
    let p = pool();
    let editions = p.message_by_name("reflect.editions.Editions").unwrap();

    // editions 2023 defaults to explicit presence.
    let explicit = editions.field(2).unwrap();
    assert_eq!(
        explicit.presence(),
        FieldPresence::Explicit,
        "editions 2023 default"
    );

    // explicit IMPLICIT override.
    let implicit = editions.field(1).unwrap();
    assert_eq!(
        implicit.presence(),
        FieldPresence::Implicit,
        "explicit field-level override"
    );

    // editions 2023 defaults to packed.
    let packed_default = editions.field(3).unwrap();
    assert!(
        packed_default.is_packed(),
        "editions 2023 packs by default — this is the case buffa-reflect gets wrong"
    );

    // explicit EXPANDED override.
    let unpacked = editions.field(4).unwrap();
    assert!(!unpacked.is_packed(), "explicit EXPANDED override");

    // Closed enum from editions feature.
    let status = p.enum_by_name("reflect.editions.Status").unwrap();
    assert_eq!(status.enum_type(), EnumType::Closed);
}

#[test]
fn idempotent_re_add() {
    let mut p = DescriptorPool::decode(FDS_BYTES).unwrap();
    let count = p.messages().len();
    use buffa::Message;
    let set =
        buffa_descriptor::generated::descriptor::FileDescriptorSet::decode_from_slice(FDS_BYTES)
            .unwrap();
    p.add_file_descriptor_set(set).unwrap();
    assert_eq!(
        p.messages().len(),
        count,
        "re-adding the same files is a no-op"
    );
}

#[test]
fn failed_add_does_not_mutate_pool_and_retry_succeeds() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::{Label, Type};
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let mut p = DescriptorPool::decode(FDS_BYTES).unwrap();
    let baseline_message_count = p.messages().len();
    let baseline_file_count = p.files().len();

    let broken = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("poison.proto".into()),
            package: Some("poison.test".into()),
            syntax: Some("proto3".into()),
            message_type: vec![DescriptorProto {
                name: Some("RetryMe".into()),
                field: vec![FieldDescriptorProto {
                    name: Some("broken".into()),
                    number: Some(1),
                    label: Some(Label::LABEL_OPTIONAL),
                    r#type: Some(Type::TYPE_MESSAGE),
                    type_name: Some(".poison.test.Missing".into()),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    let err = p.add_file_descriptor_set(broken).unwrap_err();
    assert!(
        err.to_string().contains("unresolved type name"),
        "unexpected error: {err}"
    );
    assert!(
        p.message_by_name("poison.test.RetryMe").is_none(),
        "failed add must not register placeholder descriptors"
    );
    assert!(
        p.file_by_name("poison.proto").is_none(),
        "failed add must not record the file as loaded"
    );
    assert_eq!(p.messages().len(), baseline_message_count);
    assert_eq!(p.files().len(), baseline_file_count);

    let fixed = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("poison.proto".into()),
            package: Some("poison.test".into()),
            syntax: Some("proto3".into()),
            message_type: vec![DescriptorProto {
                name: Some("RetryMe".into()),
                field: vec![FieldDescriptorProto {
                    name: Some("ok".into()),
                    number: Some(1),
                    label: Some(Label::LABEL_OPTIONAL),
                    r#type: Some(Type::TYPE_STRING),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    p.add_file_descriptor_set(fixed)
        .expect("retry with a valid descriptor set succeeds");

    let retry = p
        .message_by_name("poison.test.RetryMe")
        .expect("message loads after the corrected retry");
    assert_eq!(retry.field(1).unwrap().name(), "ok");
    assert_eq!(p.messages().len(), baseline_message_count + 1);
    assert_eq!(p.files().len(), baseline_file_count + 1);
}

#[test]
fn duplicate_field_numbers_are_rejected_without_mutating_pool() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::DescriptorProto;

    assert_rejected_without_mutating_pool(
        "duplicate-number.proto",
        "invalid.test.BadNumber",
        DescriptorProto {
            name: Some("BadNumber".into()),
            field: vec![
                scalar_field("count", 1, Type::TYPE_INT32),
                scalar_field("label", 1, Type::TYPE_STRING),
            ],
            ..Default::default()
        },
        |err| {
            assert!(matches!(
                err,
                PoolError::DuplicateFieldNumber { message, number }
                    if message == "invalid.test.BadNumber" && *number == 1
            ));
        },
    );
}

#[test]
fn implementation_reserved_field_numbers_are_rejected_without_mutating_pool() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::DescriptorProto;

    for number in [
        (buffa::encoding::FIRST_RESERVED_FIELD_NUMBER - 1) as i32,
        (buffa::encoding::LAST_RESERVED_FIELD_NUMBER + 1) as i32,
    ] {
        let name = format!("Allowed{number}");
        assert!(
            add_message_with_syntax(
                "proto3",
                DescriptorProto {
                    name: Some(name),
                    field: vec![scalar_field("value", number, Type::TYPE_INT32)],
                    ..Default::default()
                },
            )
            .is_ok(),
            "field number {number} should be accepted"
        );
    }

    for number in [
        buffa::encoding::FIRST_RESERVED_FIELD_NUMBER as i32,
        buffa::encoding::LAST_RESERVED_FIELD_NUMBER as i32,
    ] {
        let message_name = format!("Reserved{number}");
        let full_name = format!("invalid.test.{message_name}");
        let field_name = format!("{full_name}.value");
        let file_name = format!("implementation-reserved-{number}.proto");

        assert_rejected_without_mutating_pool(
            &file_name,
            &full_name,
            DescriptorProto {
                name: Some(message_name),
                field: vec![scalar_field("value", number, Type::TYPE_INT32)],
                ..Default::default()
            },
            move |err| {
                assert!(
                    matches!(
                        err,
                        PoolError::ReservedFieldNumber {
                            field,
                            number: actual
                        } if field == &field_name && *actual == number
                    ),
                    "unexpected error: {err}"
                );
            },
        );
    }
}

#[test]
fn reserved_message_field_names_are_rejected_without_mutating_pool() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::DescriptorProto;

    assert_rejected_without_mutating_pool(
        "reserved-field-name.proto",
        "invalid.test.ReservedName",
        DescriptorProto {
            name: Some("ReservedName".into()),
            field: vec![scalar_field("old_name", 1, Type::TYPE_STRING)],
            reserved_name: vec!["old_name".into()],
            ..Default::default()
        },
        |err| {
            assert!(matches!(
                err,
                PoolError::ReservedMessageFieldName { message, name }
                    if message == "invalid.test.ReservedName" && name == "old_name"
            ));
        },
    );
}

#[test]
fn duplicate_message_reserved_names_are_rejected_transactionally() {
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let set = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("duplicate-message-reserved-name.proto".into()),
            package: Some("invalid.test".into()),
            syntax: Some("proto3".into()),
            message_type: vec![
                DescriptorProto {
                    name: Some("Valid".into()),
                    reserved_name: vec!["legacy".into()],
                    ..Default::default()
                },
                DescriptorProto {
                    name: Some("Invalid".into()),
                    reserved_name: vec!["legacy".into(), "legacy".into()],
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        ..Default::default()
    };

    assert_set_rejected_without_mutating_pool(
        "duplicate-message-reserved-name.proto",
        "invalid.test.Invalid",
        set,
        |err| {
            assert!(matches!(
                err,
                PoolError::DuplicateMessageReservedName { message, name }
                    if message == "invalid.test.Invalid" && name == "legacy"
            ));
        },
    );
}

#[test]
fn reserved_message_field_numbers_are_rejected_without_mutating_pool() {
    use buffa_descriptor::generated::descriptor::descriptor_proto::ReservedRange;
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::DescriptorProto;

    let max = buffa::encoding::MAX_FIELD_NUMBER as i32;
    for (suffix, start, end, number) in [("start", 7, 8, 7), ("max", max, max + 1, max)] {
        let message_name = format!("ReservedNumber{suffix}");
        let full_name = format!("invalid.test.{message_name}");
        let file_name = format!("reserved-field-number-{suffix}.proto");
        let expected_message = full_name.clone();

        assert_rejected_without_mutating_pool(
            &file_name,
            &full_name,
            DescriptorProto {
                name: Some(message_name),
                field: vec![scalar_field("value", number, Type::TYPE_INT32)],
                reserved_range: vec![ReservedRange {
                    start: Some(start),
                    end: Some(end),
                    ..Default::default()
                }],
                ..Default::default()
            },
            move |err| {
                assert!(matches!(
                    err,
                    PoolError::ReservedMessageFieldNumber {
                        message,
                        name,
                        number: actual,
                    } if message == &expected_message
                        && name == "value"
                        && *actual == number as u32
                ));
            },
        );
    }
}

#[test]
fn invalid_message_reserved_ranges_are_rejected_transactionally() {
    use buffa_descriptor::generated::descriptor::descriptor_proto::ReservedRange;
    use buffa_descriptor::generated::descriptor::DescriptorProto;

    // protoc reads an unset bound as 0 and requires `0 < start < end`, so a
    // missing, zero, negative, empty, or reversed range is one error.
    for (suffix, start, end) in [
        ("missing-start", None, Some(8)),
        ("missing-end", Some(7), None),
        ("missing-both", None, None),
        ("zero-start", Some(0), Some(5)),
        ("negative-start", Some(-3), Some(5)),
        ("empty", Some(7), Some(7)),
        ("reversed", Some(9), Some(5)),
    ] {
        let file_name = format!("reserved-message-range-{suffix}.proto");
        let full_name = "invalid.test.BadMessageRange";
        assert_rejected_without_mutating_pool(
            &file_name,
            full_name,
            DescriptorProto {
                name: Some("BadMessageRange".into()),
                reserved_range: vec![ReservedRange {
                    start,
                    end,
                    ..Default::default()
                }],
                ..Default::default()
            },
            move |err| {
                assert!(
                    matches!(
                        err,
                        PoolError::InvalidMessageReservedRange { message, start: s, end: e }
                            if message == full_name && (*s, *e) == (start, end)
                    ),
                    "unexpected error for {suffix}: {err}"
                );
                if suffix == "missing-end" {
                    assert_eq!(
                        err.to_string(),
                        "message invalid.test.BadMessageRange reserved range 7..unset is \
                         invalid; bounds must satisfy 0 < start < end"
                    );
                }
            },
        );
    }
}

#[test]
fn reserved_message_field_range_end_is_exclusive() {
    use buffa_descriptor::generated::descriptor::descriptor_proto::ReservedRange;
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let pool = DescriptorPool::new(FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("reserved-field-end.proto".into()),
            package: Some("valid.test".into()),
            syntax: Some("proto3".into()),
            message_type: vec![DescriptorProto {
                name: Some("Message".into()),
                field: vec![scalar_field("value", 8, Type::TYPE_INT32)],
                reserved_range: vec![ReservedRange {
                    start: Some(7),
                    end: Some(8),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    })
    .expect("the exclusive range end is available");

    assert_eq!(
        pool.message_by_name("valid.test.Message")
            .unwrap()
            .field(8)
            .unwrap()
            .number(),
        8
    );
}

#[test]
fn fields_inside_extension_ranges_are_rejected_transactionally() {
    use buffa_descriptor::generated::descriptor::descriptor_proto::ExtensionRange;
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    // proto2 throughout: protoc rejects extension ranges in proto3 outright.
    // Two ranges declared out of order, so both the first- and the
    // second-sorted range are exercised.
    let make_set = |package: &str, message_name: &str, number: i32| FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some(format!("field-in-extension-range-{number}.proto")),
            package: Some(package.into()),
            syntax: Some("proto2".into()),
            message_type: vec![DescriptorProto {
                name: Some(message_name.into()),
                field: vec![scalar_field("value", number, Type::TYPE_INT32)],
                extension_range: vec![
                    ExtensionRange {
                        start: Some(20),
                        end: Some(30),
                        ..Default::default()
                    },
                    ExtensionRange {
                        start: Some(7),
                        end: Some(10),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    for (suffix, number) in [("start", 7), ("end-minus-one", 9), ("second-range", 25)] {
        let message_name = format!("FieldInRange{suffix}");
        let full_name = format!("invalid.test.{message_name}");
        let file_name = format!("field-in-extension-range-{number}.proto");
        let expected_message = full_name.clone();

        assert_set_rejected_without_mutating_pool(
            &file_name,
            &full_name,
            make_set("invalid.test", &message_name, number),
            move |err| {
                assert!(
                    matches!(
                        err,
                        PoolError::FieldNumberInExtensionRange {
                            message,
                            name,
                            number: actual,
                        } if message == &expected_message
                            && name == "value"
                            && *actual == number as u32
                    ),
                    "unexpected error for field {number}: {err}"
                );
            },
        );
    }

    // `start - 1` and `end` (exclusive) stay available, and the stored ranges
    // keep declaration order.
    for (message_name, number) in [("BelowStart", 6), ("AtEnd", 10), ("BetweenRanges", 15)] {
        let pool = DescriptorPool::new(make_set("valid.test", message_name, number))
            .unwrap_or_else(|e| panic!("field {number} is outside both ranges: {e}"));
        let message = pool
            .message_by_name(&format!("valid.test.{message_name}"))
            .unwrap();
        assert!(message.field(number as u32).is_some());
        assert_eq!(message.extension_ranges(), &[(20, 30), (7, 10)]);
    }
}

#[test]
fn reserved_and_extension_ranges_must_not_overlap() {
    use buffa_descriptor::generated::descriptor::descriptor_proto::{
        ExtensionRange, ReservedRange,
    };
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let set = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("reserved-extension-overlap.proto".into()),
            package: Some("invalid.test".into()),
            syntax: Some("proto2".into()),
            message_type: vec![DescriptorProto {
                name: Some("RangeMessage".into()),
                reserved_range: vec![ReservedRange {
                    start: Some(7),
                    end: Some(8),
                    ..Default::default()
                }],
                extension_range: vec![ExtensionRange {
                    start: Some(6),
                    end: Some(9),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    assert_set_rejected_without_mutating_pool(
        "reserved-extension-overlap.proto",
        "invalid.test.RangeMessage",
        set,
        |err| {
            assert!(matches!(
                err,
                PoolError::ReservedExtensionRange {
                    message,
                    start: 6,
                    end: 9,
                } if message == "invalid.test.RangeMessage"
            ));
        },
    );
}

#[test]
fn adjacent_reserved_and_extension_ranges_are_accepted() {
    use buffa_descriptor::generated::descriptor::descriptor_proto::{
        ExtensionRange, ReservedRange,
    };
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let pool = DescriptorPool::new(FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("reserved-extension-adjacent.proto".into()),
            package: Some("valid.test".into()),
            syntax: Some("proto2".into()),
            message_type: vec![DescriptorProto {
                name: Some("RangeMessage".into()),
                reserved_range: vec![ReservedRange {
                    start: Some(7),
                    end: Some(8),
                    ..Default::default()
                }],
                extension_range: vec![ExtensionRange {
                    start: Some(8),
                    end: Some(9),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    })
    .expect("adjacent ranges do not overlap");

    assert_eq!(
        pool.message_by_name("valid.test.RangeMessage")
            .unwrap()
            .extension_ranges(),
        &[(8, 9)]
    );
}

#[test]
fn extension_range_bounds_are_half_open_at_the_field_number_limit() {
    use buffa_descriptor::generated::descriptor::descriptor_proto::ExtensionRange;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let max = buffa::encoding::MAX_FIELD_NUMBER as i32;
    let pool = DescriptorPool::new(FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("valid-extension-bounds.proto".into()),
            package: Some("valid.test".into()),
            syntax: Some("proto2".into()),
            message_type: vec![DescriptorProto {
                name: Some("RangeMessage".into()),
                extension_range: vec![
                    ExtensionRange {
                        start: Some(7),
                        end: Some(8),
                        ..Default::default()
                    },
                    ExtensionRange {
                        start: Some(max),
                        end: Some(max + 1),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    })
    .expect("one-element ranges include the maximum field number");

    let message = pool.message_by_name("valid.test.RangeMessage").unwrap();
    assert_eq!(
        message.extension_ranges(),
        &[(7, 8), (max as u32, (max + 1) as u32)]
    );
    assert!(message.in_extension_range(7));
    assert!(!message.in_extension_range(8));
    assert!(message.in_extension_range(max as u32));
    assert!(!message.in_extension_range((max + 1) as u32));
}

#[test]
fn invalid_extension_range_bounds_are_rejected_without_mutating_pool() {
    use buffa_descriptor::generated::descriptor::descriptor_proto::ExtensionRange;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let max = buffa::encoding::MAX_FIELD_NUMBER as i32;
    // protoc reads an unset bound as 0, then requires `0 < start < end`.
    for (suffix, start, end) in [
        ("equal", Some(7), Some(7)),
        ("reversed", Some(8), Some(7)),
        ("max-equal", Some(max + 1), Some(max + 1)),
        ("max-reversed", Some(max + 1), Some(max)),
        ("zero-start", Some(0), Some(5)),
        ("negative-start", Some(-3), Some(5)),
        ("negative-end", Some(3), Some(-5)),
        ("unset-start", None, Some(5)),
        ("unset-end", Some(5), None),
        ("unset-both", None, None),
    ] {
        let message_name = format!("InvalidRange{suffix}");
        let full_name = format!("invalid.test.{message_name}");
        let file_name = format!("invalid-extension-range-{suffix}.proto");
        let expected_message = full_name.clone();

        assert_set_rejected_without_mutating_pool(
            &file_name,
            &full_name,
            FileDescriptorSet {
                file: vec![FileDescriptorProto {
                    name: Some(file_name.clone()),
                    package: Some("invalid.test".into()),
                    syntax: Some("proto2".into()),
                    message_type: vec![DescriptorProto {
                        name: Some(message_name),
                        extension_range: vec![ExtensionRange {
                            start,
                            end,
                            ..Default::default()
                        }],
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            },
            move |err| {
                assert!(
                    matches!(
                        err,
                        PoolError::InvalidExtensionRange {
                            message,
                            start: actual_start,
                            end: actual_end,
                        } if message == &expected_message
                            && *actual_start == start
                            && *actual_end == end
                    ),
                    "unexpected error: {err}"
                );
                if (start, end) == (Some(5), None) {
                    assert_eq!(
                        err.to_string(),
                        format!(
                            "message {expected_message} extension range 5..unset is invalid; \
                             bounds must satisfy 0 < start < end"
                        )
                    );
                }
            },
        );
    }
}

#[test]

fn overlapping_extension_ranges_are_rejected_transactionally() {
    use buffa_descriptor::generated::descriptor::descriptor_proto::ExtensionRange;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    /// `expected` is `(later-declared range, earlier-declared range)`.
    fn assert_rejected(ranges: &[(i32, i32)], expected: ((u32, u32), (u32, u32))) {
        let extension_range = ranges
            .iter()
            .map(|&(start, end)| ExtensionRange {
                start: Some(start),
                end: Some(end),
                ..Default::default()
            })
            .collect();
        // proto2: protoc rejects extension ranges in a proto3 file outright,
        // so a proto3 fixture would be invalid for an unrelated reason.
        assert_set_rejected_without_mutating_pool(
            "overlapping-extension-range.proto",
            "invalid.test.OverlappingExtensionRange",
            FileDescriptorSet {
                file: vec![FileDescriptorProto {
                    name: Some("overlapping-extension-range.proto".into()),
                    package: Some("invalid.test".into()),
                    syntax: Some("proto2".into()),
                    message_type: vec![DescriptorProto {
                        name: Some("OverlappingExtensionRange".into()),
                        extension_range,
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            },
            |err| {
                assert!(
                    matches!(
                        err,
                        PoolError::OverlappingExtensionRange {
                            message,
                            start,
                            end,
                            other_start,
                            other_end,
                        } if message == "invalid.test.OverlappingExtensionRange"
                            && ((*start, *end), (*other_start, *other_end)) == expected
                    ),
                    "unexpected error for {ranges:?}: {err}"
                );
            },
        );
    }

    let max = buffa::encoding::MAX_FIELD_NUMBER;
    // Partial overlap, identical ranges, containment, overlap when the
    // declarations arrive in reverse order, and overlap at the top of the
    // field-number space all fail, naming the later declaration first.
    assert_rejected(&[(10, 20), (19, 30)], ((19, 30), (10, 20)));
    assert_rejected(&[(10, 20), (10, 20)], ((10, 20), (10, 20)));
    assert_rejected(&[(10, 30), (15, 20)], ((15, 20), (10, 30)));
    assert_rejected(&[(20, 30), (10, 25)], ((10, 25), (20, 30)));
    assert_rejected(
        &[(1, max as i32 + 1), (max as i32, max as i32 + 1)],
        ((max, max + 1), (1, max + 1)),
    );
    // Three ranges: the first overlap in start order is reported.
    assert_rejected(&[(10, 100), (50, 60), (20, 30)], ((20, 30), (10, 100)));
}

#[test]
fn adjacent_extension_ranges_are_accepted_in_declaration_order() {
    use buffa_descriptor::generated::descriptor::descriptor_proto::ExtensionRange;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let ranges = [(30, 40), (40, 50)];
    let pool = DescriptorPool::new(FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("adjacent-extension-ranges.proto".into()),
            package: Some("valid.test".into()),
            syntax: Some("proto2".into()),
            message_type: vec![DescriptorProto {
                name: Some("RangeMessage".into()),
                extension_range: ranges
                    .iter()
                    .map(|&(start, end)| ExtensionRange {
                        start: Some(start),
                        end: Some(end),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    })
    .expect("adjacent extension ranges do not overlap");

    assert_eq!(
        pool.message_by_name("valid.test.RangeMessage")
            .unwrap()
            .extension_ranges(),
        &[(30, 40), (40, 50)]
    );
}

#[test]
fn disjoint_extension_ranges_are_accepted_in_declaration_order() {
    use buffa_descriptor::generated::descriptor::descriptor_proto::ExtensionRange;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let ranges = [(40, 50), (10, 20)];
    let pool = DescriptorPool::new(FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("disjoint-extension-ranges.proto".into()),
            package: Some("valid.test".into()),
            syntax: Some("proto2".into()),
            message_type: vec![DescriptorProto {
                name: Some("RangeMessage".into()),
                extension_range: ranges
                    .iter()
                    .map(|&(start, end)| ExtensionRange {
                        start: Some(start),
                        end: Some(end),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    })
    .expect("disjoint extension ranges do not overlap");

    assert_eq!(
        pool.message_by_name("valid.test.RangeMessage")
            .unwrap()
            .extension_ranges(),
        &[(40, 50), (10, 20)]
    );
}

#[test]
fn proto3_messagesets_are_rejected_transactionally() {
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FileDescriptorProto, FileDescriptorSet, MessageOptions,
    };

    for nested in [false, true] {
        let message = DescriptorProto {
            name: Some("MessageSet".into()),
            options: MessageOptions {
                message_set_wire_format: Some(true),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        };
        let full_name = if nested {
            "invalid.test.Parent.MessageSet"
        } else {
            "invalid.test.MessageSet"
        };
        let set = FileDescriptorSet {
            file: vec![FileDescriptorProto {
                name: Some("proto3-messageset.proto".into()),
                package: Some("invalid.test".into()),
                syntax: Some("proto3".into()),
                message_type: vec![if nested {
                    DescriptorProto {
                        name: Some("Parent".into()),
                        nested_type: vec![message],
                        ..Default::default()
                    }
                } else {
                    message
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_set_rejected_without_mutating_pool(
            "proto3-messageset.proto",
            full_name,
            set,
            |err| {
                assert!(
                    matches!(err, PoolError::MessageSetInProto3 { message } if message == full_name),
                    "{err:?}"
                );
                assert_eq!(
                    err.to_string(),
                    format!("message {full_name} uses MessageSet wire format in proto3")
                )
            },
        );
    }
}

/// protoc reports the extension range before the option. A proto3 message
/// with both keeps the error it had before `MessageSetInProto3` existed.
#[test]
fn proto3_messagesets_with_extension_ranges_report_the_range() {
    use buffa_descriptor::generated::descriptor::descriptor_proto::ExtensionRange;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FileDescriptorProto, FileDescriptorSet, MessageOptions,
    };

    let set = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("proto3-messageset-range.proto".into()),
            package: Some("invalid.test".into()),
            syntax: Some("proto3".into()),
            message_type: vec![DescriptorProto {
                name: Some("MessageSet".into()),
                extension_range: vec![ExtensionRange {
                    start: Some(100),
                    end: Some(200),
                    ..Default::default()
                }],
                options: MessageOptions {
                    message_set_wire_format: Some(true),
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    let err = DescriptorPool::new(set).unwrap_err();
    assert!(
        matches!(&err, PoolError::ExtensionRangeInProto3 { message } if message == "invalid.test.MessageSet"),
        "{err:?}"
    );
}

#[test]
fn messageset_options_remain_valid_outside_proto3() {
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, Edition, FileDescriptorProto, FileDescriptorSet, MessageOptions,
    };

    for (syntax, edition) in [
        (None, None),
        (Some("proto2"), None),
        (Some("proto3"), None),
        (Some("editions"), Some(Edition::EDITION_2023)),
    ] {
        for enabled in [None, Some(false), Some(true)] {
            if syntax == Some("proto3") && enabled == Some(true) {
                continue;
            }
            let set = FileDescriptorSet {
                file: vec![FileDescriptorProto {
                    name: Some("messageset-option.proto".into()),
                    syntax: syntax.map(str::to_owned),
                    edition,
                    message_type: vec![DescriptorProto {
                        name: Some("MessageSet".into()),
                        options: MessageOptions {
                            message_set_wire_format: enabled,
                            ..Default::default()
                        }
                        .into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            };
            DescriptorPool::new(set).unwrap();
        }
    }
}

#[test]
fn duplicate_proto_field_names_are_rejected_without_mutating_pool() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::DescriptorProto;

    assert_rejected_without_mutating_pool(
        "duplicate-proto-name.proto",
        "invalid.test.BadProtoName",
        DescriptorProto {
            name: Some("BadProtoName".into()),
            field: vec![
                scalar_field("same", 1, Type::TYPE_INT32),
                scalar_field("same", 2, Type::TYPE_STRING),
            ],
            ..Default::default()
        },
        |err| {
            assert!(matches!(
                err,
                PoolError::DuplicateFieldName { message, name }
                    if message == "invalid.test.BadProtoName" && name == "same"
            ));
        },
    );
}

#[test]
fn duplicate_json_field_names_are_rejected_without_mutating_pool() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::DescriptorProto;

    let mut first = scalar_field("first", 1, Type::TYPE_INT32);
    first.json_name = Some("sameName".into());
    let mut second = scalar_field("second", 2, Type::TYPE_STRING);
    second.json_name = Some("sameName".into());

    assert_rejected_without_mutating_pool(
        "duplicate-json-name.proto",
        "invalid.test.BadJsonName",
        DescriptorProto {
            name: Some("BadJsonName".into()),
            field: vec![first, second],
            ..Default::default()
        },
        |err| {
            assert!(matches!(
                err,
                PoolError::DuplicateFieldName { message, name }
                    if message == "invalid.test.BadJsonName" && name == "sameName"
            ));
        },
    );
}

#[test]
fn proto_and_json_field_name_collisions_are_rejected_without_mutating_pool() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::DescriptorProto;

    let mut first = scalar_field("first", 1, Type::TYPE_INT32);
    first.json_name = Some("sharedName".into());
    let second = scalar_field("sharedName", 2, Type::TYPE_STRING);

    assert_rejected_without_mutating_pool(
        "cross-name-collision.proto",
        "invalid.test.BadCrossName",
        DescriptorProto {
            name: Some("BadCrossName".into()),
            field: vec![first, second],
            ..Default::default()
        },
        |err| {
            assert!(matches!(
                err,
                PoolError::DuplicateFieldName { message, name }
                    if message == "invalid.test.BadCrossName" && name == "sharedName"
            ));
        },
    );
}

#[test]
fn positive_out_of_range_oneof_indices_are_rejected_without_mutating_pool() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::DescriptorProto;

    let mut field = scalar_field("member", 1, Type::TYPE_INT32);
    field.oneof_index = Some(1);

    assert_rejected_without_mutating_pool(
        "positive-oneof-index.proto",
        "invalid.test.BadPositiveOneof",
        DescriptorProto {
            name: Some("BadPositiveOneof".into()),
            field: vec![field],
            ..Default::default()
        },
        |err| {
            assert!(matches!(
                err,
                PoolError::InvalidOneofIndex {
                    message,
                    field,
                    index,
                } if message == "invalid.test.BadPositiveOneof"
                    && field == "invalid.test.BadPositiveOneof.member"
                    && *index == 1
            ));
        },
    );
}

#[test]
fn negative_oneof_indices_are_rejected_without_mutating_pool() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::DescriptorProto;

    let mut field = scalar_field("member", 1, Type::TYPE_INT32);
    field.oneof_index = Some(-1);

    assert_rejected_without_mutating_pool(
        "negative-oneof-index.proto",
        "invalid.test.BadNegativeOneof",
        DescriptorProto {
            name: Some("BadNegativeOneof".into()),
            field: vec![field],
            ..Default::default()
        },
        |err| {
            assert!(matches!(
                err,
                PoolError::InvalidOneofIndex {
                    message,
                    field,
                    index,
                } if message == "invalid.test.BadNegativeOneof"
                    && field == "invalid.test.BadNegativeOneof.member"
                    && *index == -1
            ));
        },
    );
}

fn oneof_cardinality_set(
    syntax: Option<&str>,
    label: Option<buffa_descriptor::generated::descriptor::field_descriptor_proto::Label>,
) -> buffa_descriptor::generated::descriptor::FileDescriptorSet {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, Edition, FileDescriptorProto, FileDescriptorSet, OneofDescriptorProto,
    };

    let mut member = scalar_field("member", 1, Type::TYPE_INT32);
    member.label = label;
    member.oneof_index = Some(0);
    let mut other = scalar_field("other", 2, Type::TYPE_STRING);
    other.oneof_index = Some(0);
    FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("oneof-cardinality.proto".into()),
            package: Some("cardinality.test".into()),
            syntax: syntax.map(Into::into),
            edition: (syntax == Some("editions")).then_some(Edition::EDITION_2023),
            message_type: vec![DescriptorProto {
                name: Some("Choice".into()),
                field: vec![member, other],
                oneof_decl: vec![OneofDescriptorProto {
                    name: Some("choice".into()),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    }
}

#[test]
fn non_optional_oneof_fields_are_rejected_without_mutating_pool() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Label;

    for syntax in [None, Some("proto2"), Some("proto3"), Some("editions")] {
        for label in [Label::LABEL_REQUIRED, Label::LABEL_REPEATED] {
            assert_set_rejected_without_mutating_pool(
                "oneof-cardinality.proto",
                "cardinality.test.Choice",
                oneof_cardinality_set(syntax, Some(label)),
                |err| {
                    assert!(matches!(
                        err,
                        PoolError::InvalidOneofCardinality { field }
                            if field == "cardinality.test.Choice.member"
                    ));
                    assert_eq!(
                        err.to_string(),
                        "field cardinality.test.Choice.member is a oneof member but is not optional"
                    );
                },
            );
        }
    }
}

#[test]
fn non_optional_nested_message_oneof_fields_are_rejected() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::{Label, Type};
    use buffa_descriptor::generated::descriptor::DescriptorProto;

    for label in [Label::LABEL_REQUIRED, Label::LABEL_REPEATED] {
        let mut set = oneof_cardinality_set(Some("proto2"), Some(label));
        let message = &mut set.file[0].message_type[0];
        message.field[0].r#type = Some(Type::TYPE_MESSAGE);
        message.field[0].type_name = Some(".cardinality.test.Outer.Child".into());
        let choice = set.file[0].message_type.remove(0);
        set.file[0].message_type.push(DescriptorProto {
            name: Some("Outer".into()),
            nested_type: vec![
                DescriptorProto {
                    name: Some("Child".into()),
                    ..Default::default()
                },
                choice,
            ],
            ..Default::default()
        });
        assert_set_rejected_without_mutating_pool(
            "oneof-cardinality.proto",
            "cardinality.test.Outer",
            set,
            |err| {
                assert!(matches!(
                    err,
                    PoolError::InvalidOneofCardinality { field }
                        if field == "cardinality.test.Outer.Choice.member"
                ));
            },
        );
    }
}

#[test]
fn invalid_proto3_optional_oneof_labels_keep_the_specific_error() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Label;

    for label in [Label::LABEL_REQUIRED, Label::LABEL_REPEATED] {
        let mut set = oneof_cardinality_set(Some("proto3"), Some(label));
        set.file[0].message_type[0].field[0].proto3_optional = Some(true);
        assert_set_rejected_without_mutating_pool(
            "oneof-cardinality.proto",
            "cardinality.test.Choice",
            set,
            |err| {
                assert!(matches!(
                    err,
                    PoolError::InvalidProto3OptionalCardinality { field }
                        if field == "cardinality.test.Choice.member"
                ));
            },
        );
    }
}

#[test]
fn optional_and_unset_oneof_labels_link_with_explicit_presence() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Label;

    for syntax in [None, Some("proto2"), Some("proto3"), Some("editions")] {
        for label in [None, Some(Label::LABEL_OPTIONAL)] {
            let p = DescriptorPool::new(oneof_cardinality_set(syntax, label)).unwrap();
            let message = p.message_by_name("cardinality.test.Choice").unwrap();
            for field in message.fields() {
                assert!(matches!(field.kind(), FieldKind::Singular(_)));
                assert_eq!(field.presence(), FieldPresence::Explicit);
                assert_eq!(field.oneof_index(), Some(0));
            }
        }
    }
}

#[test]
fn required_and_repeated_fields_outside_oneofs_still_link() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Label;

    for label in [Label::LABEL_REQUIRED, Label::LABEL_REPEATED] {
        let mut set = oneof_cardinality_set(Some("proto2"), Some(label));
        let message = &mut set.file[0].message_type[0];
        message.field[0].oneof_index = None;
        let p = DescriptorPool::new(set).unwrap();
        let field = p
            .message_by_name("cardinality.test.Choice")
            .unwrap()
            .field(1)
            .unwrap();
        assert_eq!(field.oneof_index(), None);
        if label == Label::LABEL_REPEATED {
            assert!(matches!(field.kind(), FieldKind::List(_)));
            assert_eq!(field.presence(), FieldPresence::Implicit);
        } else {
            assert!(matches!(field.kind(), FieldKind::Singular(_)));
            assert_eq!(field.presence(), FieldPresence::LegacyRequired);
        }
    }
}

#[test]
fn proto3_optional_fields_without_oneofs_are_rejected_transactionally() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::DescriptorProto;

    let mut field = scalar_field("value", 1, Type::TYPE_INT32);
    field.proto3_optional = Some(true);

    assert_rejected_without_mutating_pool(
        "proto3-optional-without-oneof.proto",
        "invalid.test.MissingSyntheticOneof",
        DescriptorProto {
            name: Some("MissingSyntheticOneof".into()),
            field: vec![field],
            ..Default::default()
        },
        |err| {
            assert!(matches!(
                err,
                PoolError::Proto3OptionalWithoutOneof { field }
                    if field == "invalid.test.MissingSyntheticOneof.value"
            ));
            assert_eq!(
                err.to_string(),
                "field invalid.test.MissingSyntheticOneof.value is marked proto3_optional but has no oneof"
            );
        },
    );
}

/// A two-file set: `options.proto` declares `MethodOptions`, and a second file
/// with the given `syntax` declares a file-level and a message-nested
/// extension of it, both marked `proto3_optional`.
///
/// protoc sets the flag on an `optional` extension declared in a proto3 file.
/// It allows such an extension only on an options message; the fixture
/// declares `google.protobuf.MethodOptions` itself so the set does not need
/// `descriptor.proto`.
fn proto3_optional_extension_set(
    syntax: &str,
) -> buffa_descriptor::generated::descriptor::FileDescriptorSet {
    use buffa_descriptor::generated::descriptor::descriptor_proto::ExtensionRange;
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let optional_extension = |name: &str, number: i32| FieldDescriptorProto {
        extendee: Some(".google.protobuf.MethodOptions".into()),
        proto3_optional: Some(true),
        ..scalar_field(name, number, Type::TYPE_BOOL)
    };
    FileDescriptorSet {
        file: vec![
            FileDescriptorProto {
                name: Some("options.proto".into()),
                package: Some("google.protobuf".into()),
                syntax: Some("proto2".into()),
                message_type: vec![DescriptorProto {
                    name: Some("MethodOptions".into()),
                    extension_range: vec![ExtensionRange {
                        start: Some(100),
                        end: Some(200),
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            },
            FileDescriptorProto {
                name: Some("proto3-optional-extensions.proto".into()),
                package: Some("valid.test".into()),
                dependency: vec!["options.proto".into()],
                syntax: Some(syntax.into()),
                message_type: vec![DescriptorProto {
                    name: Some("Scope".into()),
                    extension: vec![optional_extension("nested_flag", 101)],
                    ..Default::default()
                }],
                extension: vec![optional_extension("flag", 100)],
                ..Default::default()
            },
        ],
        ..Default::default()
    }
}

/// An extension is never a oneof member, so the oneof rule applies to message
/// fields only.
#[test]
fn proto3_optional_extensions_link_without_a_oneof() {
    let pool = DescriptorPool::new(proto3_optional_extension_set("proto3"))
        .expect("proto3 optional extensions link");
    for name in ["valid.test.flag", "valid.test.Scope.nested_flag"] {
        let ext = pool
            .extension_by_name(name)
            .unwrap_or_else(|| panic!("{name} is registered"));
        assert_eq!(ext.field().presence(), FieldPresence::Explicit, "{name}");
    }
}

#[test]
fn proto3_optional_extensions_are_rejected_outside_proto3_files() {
    // A file-level extension and a message-nested one link in different
    // passes, so each is checked on its own.
    for (nested, expected_field) in [
        (false, "valid.test.flag"),
        (true, "valid.test.Scope.nested_flag"),
    ] {
        let mut set = proto3_optional_extension_set("proto2");
        if nested {
            set.file[1].extension.clear();
        } else {
            set.file[1].message_type[0].extension.clear();
        }
        let err = DescriptorPool::new(set).unwrap_err();
        assert!(
            matches!(
                &err,
                PoolError::Proto3OptionalOutsideProto3 { field } if field == expected_field
            ),
            "unexpected error: {err}"
        );
    }
}

#[test]
fn proto3_optional_fields_must_be_the_only_oneof_member() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::{DescriptorProto, OneofDescriptorProto};

    let mut optional = scalar_field("optional_value", 1, Type::TYPE_INT32);
    optional.oneof_index = Some(0);
    optional.proto3_optional = Some(true);
    let mut other = scalar_field("other_value", 2, Type::TYPE_STRING);
    other.oneof_index = Some(0);

    assert_rejected_without_mutating_pool(
        "proto3-optional-shared-oneof.proto",
        "invalid.test.SharedSyntheticOneof",
        DescriptorProto {
            name: Some("SharedSyntheticOneof".into()),
            field: vec![optional, other],
            oneof_decl: vec![OneofDescriptorProto {
                name: Some("_optional_value".into()),
                ..Default::default()
            }],
            ..Default::default()
        },
        |err| {
            assert!(matches!(
                err,
                PoolError::Proto3OptionalOneofHasMultipleMembers {
                    field,
                    oneof,
                    member_count: 2,
                } if field == "invalid.test.SharedSyntheticOneof.optional_value"
                    && oneof == "invalid.test.SharedSyntheticOneof._optional_value"
            ));
            assert_eq!(
                err.to_string(),
                "field invalid.test.SharedSyntheticOneof.optional_value is marked proto3_optional \
                 but oneof invalid.test.SharedSyntheticOneof._optional_value has 2 members"
            );
        },
    );
}

#[test]
fn synthetic_oneofs_must_follow_real_oneofs() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::{DescriptorProto, OneofDescriptorProto};

    let mut optional = scalar_field("optional_value", 1, Type::TYPE_INT32);
    optional.oneof_index = Some(0);
    optional.proto3_optional = Some(true);
    let mut real = scalar_field("real_value", 2, Type::TYPE_STRING);
    real.oneof_index = Some(1);

    assert_rejected_without_mutating_pool(
        "proto3-optional-oneof-order.proto",
        "invalid.test.WrongOneofOrder",
        DescriptorProto {
            name: Some("WrongOneofOrder".into()),
            field: vec![optional, real],
            oneof_decl: vec![
                OneofDescriptorProto {
                    name: Some("_optional_value".into()),
                    ..Default::default()
                },
                OneofDescriptorProto {
                    name: Some("real_choice".into()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        },
        |err| {
            assert!(matches!(
                err,
                PoolError::RealOneofAfterSyntheticOneof { message, oneof }
                    if message == "invalid.test.WrongOneofOrder"
                        && oneof == "invalid.test.WrongOneofOrder.real_choice"
            ));
            assert_eq!(
                err.to_string(),
                "real oneof invalid.test.WrongOneofOrder.real_choice in message \
                 invalid.test.WrongOneofOrder appears after a synthetic oneof"
            );
        },
    );
}

#[test]
fn proto3_optional_fields_require_optional_cardinality() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::{Label, Type};
    use buffa_descriptor::generated::descriptor::DescriptorProto;

    for (file_name, message_name, label) in [
        (
            "proto3-optional-repeated.proto",
            "RepeatedProto3Optional",
            Label::LABEL_REPEATED,
        ),
        (
            "proto3-optional-required.proto",
            "RequiredProto3Optional",
            Label::LABEL_REQUIRED,
        ),
    ] {
        let mut field = scalar_field("value", 1, Type::TYPE_INT32);
        field.label = Some(label);
        field.proto3_optional = Some(true);
        let expected_field = format!("invalid.test.{message_name}.value");

        assert_rejected_without_mutating_pool(
            file_name,
            &format!("invalid.test.{message_name}"),
            DescriptorProto {
                name: Some(message_name.into()),
                field: vec![field],
                ..Default::default()
            },
            |err| {
                assert!(matches!(
                    err,
                    PoolError::InvalidProto3OptionalCardinality { field }
                        if field == &expected_field
                ));
                assert_eq!(
                    err.to_string(),
                    format!("field {expected_field} is marked proto3_optional but is not optional")
                );
            },
        );
    }
}

mod repeated_field_defaults {
    use super::*;
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::{Label, Type};
    use buffa_descriptor::generated::descriptor::{
        descriptor_proto::ExtensionRange, DescriptorProto, Edition, FieldDescriptorProto,
        FileDescriptorProto, FileDescriptorSet,
    };

    fn file(syntax: Option<&str>, edition: Option<Edition>) -> FileDescriptorProto {
        FileDescriptorProto {
            name: Some("repeated-default.proto".into()),
            package: Some("invalid.test".into()),
            syntax: syntax.map(str::to_owned),
            edition,
            message_type: vec![DescriptorProto {
                name: Some("Defaults".into()),
                field: vec![FieldDescriptorProto {
                    label: Some(Label::LABEL_REPEATED),
                    ..scalar_field("values", 1, Type::TYPE_INT32)
                }],
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn syntaxes() -> [(Option<&'static str>, Option<Edition>); 5] {
        [
            (None, None),
            (Some("proto2"), None),
            (Some("proto3"), None),
            (Some("editions"), Some(Edition::EDITION_2023)),
            (Some("editions"), Some(Edition::EDITION_2024)),
        ]
    }

    fn assert_default_error(err: &PoolError, expected_field: &str) {
        assert!(
            matches!(err, PoolError::RepeatedFieldWithDefault { field } if field == expected_field),
            "unexpected error: {err}"
        );
        assert_eq!(
            err.to_string(),
            format!("repeated field {expected_field} declares a default value")
        );
    }

    #[test]
    fn repeated_scalar_defaults_are_rejected_transactionally() {
        for (syntax, edition) in syntaxes() {
            for (ty, default) in [
                (Type::TYPE_INT32, "0"),
                (Type::TYPE_DOUBLE, "1.5"),
                (Type::TYPE_BOOL, "false"),
                (Type::TYPE_STRING, ""),
                (Type::TYPE_STRING, "text"),
                (Type::TYPE_BYTES, ""),
            ] {
                let mut file = file(syntax, edition);
                let field = &mut file.message_type[0].field[0];
                field.r#type = Some(ty);
                field.default_value = Some(default.into());
                assert_set_rejected_without_mutating_pool(
                    "repeated-default.proto",
                    "invalid.test.Defaults",
                    FileDescriptorSet {
                        file: vec![file],
                        ..Default::default()
                    },
                    |err| assert_default_error(err, "invalid.test.Defaults.values"),
                );
            }
        }
    }

    #[test]
    fn nested_repeated_defaults_are_rejected_transactionally() {
        let mut file = file(Some("proto2"), None);
        file.message_type[0].field[0].default_value = Some("0".into());
        file.message_type = vec![DescriptorProto {
            name: Some("Outer".into()),
            nested_type: file.message_type,
            ..Default::default()
        }];
        assert_set_rejected_without_mutating_pool(
            "repeated-default.proto",
            "invalid.test.Outer.Defaults",
            FileDescriptorSet {
                file: vec![file],
                ..Default::default()
            },
            |err| assert_default_error(err, "invalid.test.Outer.Defaults.values"),
        );
    }

    #[test]
    fn repeated_extension_defaults_are_rejected_transactionally() {
        for message_scoped in [false, true] {
            for (ty, default) in [(Type::TYPE_INT32, "0"), (Type::TYPE_STRING, "")] {
                let mut file = file(Some("proto2"), None);
                file.message_type[0].field.clear();
                file.message_type[0].extension_range = vec![ExtensionRange {
                    start: Some(100),
                    end: Some(101),
                    ..Default::default()
                }];
                let extension = FieldDescriptorProto {
                    label: Some(Label::LABEL_REPEATED),
                    extendee: Some(".invalid.test.Defaults".into()),
                    default_value: Some(default.into()),
                    ..scalar_field("values", 100, ty)
                };
                let symbol = if message_scoped {
                    file.message_type.push(DescriptorProto {
                        name: Some("Scope".into()),
                        extension: vec![extension],
                        ..Default::default()
                    });
                    "invalid.test.Scope.values"
                } else {
                    file.extension.push(extension);
                    "invalid.test.values"
                };
                assert_set_rejected_without_mutating_pool(
                    "repeated-default.proto",
                    symbol,
                    FileDescriptorSet {
                        file: vec![file],
                        ..Default::default()
                    },
                    |err| assert_default_error(err, symbol),
                );
            }
        }
    }

    #[test]
    fn repeated_fields_without_defaults_link_in_every_syntax() {
        for (syntax, edition) in syntaxes() {
            let pool = DescriptorPool::new(FileDescriptorSet {
                file: vec![file(syntax, edition)],
                ..Default::default()
            })
            .unwrap();
            let field = pool
                .message_by_name("invalid.test.Defaults")
                .unwrap()
                .field(1)
                .unwrap();
            assert!(matches!(field.kind(), FieldKind::List(_)));
        }
    }

    #[test]
    fn singular_proto2_defaults_are_accepted() {
        for label in [
            None,
            Some(Label::LABEL_OPTIONAL),
            Some(Label::LABEL_REQUIRED),
        ] {
            let mut file = file(Some("proto2"), None);
            file.message_type[0].field = vec![FieldDescriptorProto {
                label,
                default_value: Some("".into()),
                ..scalar_field("value", 1, Type::TYPE_STRING)
            }];
            let pool = DescriptorPool::new(FileDescriptorSet {
                file: vec![file],
                ..Default::default()
            })
            .unwrap();
            assert_eq!(
                pool.file_by_name("repeated-default.proto")
                    .unwrap()
                    .message_type[0]
                    .field[0]
                    .default_value
                    .as_deref(),
                Some("")
            );
        }
    }

    #[test]
    fn singular_extension_defaults_are_accepted() {
        let mut file = file(Some("proto2"), None);
        file.message_type[0].field.clear();
        file.message_type[0].extension_range = vec![ExtensionRange {
            start: Some(100),
            end: Some(101),
            ..Default::default()
        }];
        file.extension = vec![FieldDescriptorProto {
            extendee: Some(".invalid.test.Defaults".into()),
            default_value: Some("".into()),
            ..scalar_field("value", 100, Type::TYPE_STRING)
        }];
        let pool = DescriptorPool::new(FileDescriptorSet {
            file: vec![file],
            ..Default::default()
        })
        .unwrap();
        assert!(pool.extension_by_name("invalid.test.value").is_some());
    }

    #[test]
    fn decode_rejects_repeated_defaults() {
        use buffa::Message;

        for (ty, default) in [(Type::TYPE_INT32, "0"), (Type::TYPE_STRING, "")] {
            let mut file = file(Some("proto2"), None);
            file.message_type[0].field[0].r#type = Some(ty);
            file.message_type[0].field[0].default_value = Some(default.into());
            let bytes = FileDescriptorSet {
                file: vec![file],
                ..Default::default()
            }
            .encode_to_vec();
            let err = DescriptorPool::decode(&bytes).unwrap_err();
            assert_default_error(&err, "invalid.test.Defaults.values");
        }
    }
}

#[test]
fn proto3_optional_fields_are_rejected_outside_proto3_files() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, Edition, FileDescriptorProto, FileDescriptorSet, OneofDescriptorProto,
    };

    // An unset `syntax` means proto2.
    for (syntax, edition) in [
        (Some("proto2"), None),
        (None, None),
        (Some("editions"), Some(Edition::EDITION_2023)),
    ] {
        let mut field = scalar_field("value", 1, Type::TYPE_INT32);
        field.oneof_index = Some(0);
        field.proto3_optional = Some(true);

        let set = FileDescriptorSet {
            file: vec![FileDescriptorProto {
                name: Some("not-proto3-optional.proto".into()),
                package: Some("invalid.test".into()),
                syntax: syntax.map(Into::into),
                edition,
                message_type: vec![DescriptorProto {
                    name: Some("NotProto3Optional".into()),
                    field: vec![field],
                    oneof_decl: vec![OneofDescriptorProto {
                        name: Some("_value".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };

        assert_set_rejected_without_mutating_pool(
            "not-proto3-optional.proto",
            "invalid.test.NotProto3Optional",
            set,
            |err| {
                assert!(
                    matches!(
                        err,
                        PoolError::Proto3OptionalOutsideProto3 { field }
                            if field == "invalid.test.NotProto3Optional.value"
                    ),
                    "syntax {syntax:?}: {err}"
                );
                assert_eq!(
                    err.to_string(),
                    "field invalid.test.NotProto3Optional.value is marked proto3_optional \
                     outside a proto3 file"
                );
            },
        );
    }
}

#[test]
fn message_and_service_symbol_collisions_are_rejected_transactionally() {
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FileDescriptorProto, FileDescriptorSet, ServiceDescriptorProto,
    };

    let set = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("message-service-collision.proto".into()),
            package: Some("invalid.test".into()),
            syntax: Some("proto3".into()),
            message_type: vec![DescriptorProto {
                name: Some("Foo".into()),
                ..Default::default()
            }],
            service: vec![ServiceDescriptorProto {
                name: Some("Foo".into()),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    assert_set_rejected_without_mutating_pool(
        "message-service-collision.proto",
        "invalid.test.Foo",
        set,
        |err| {
            assert!(matches!(
                err,
                PoolError::DuplicateName(name) if name == "invalid.test.Foo"
            ));
        },
    );
}

#[test]
fn enum_and_service_symbol_collisions_are_rejected_transactionally() {
    use buffa_descriptor::generated::descriptor::{
        EnumDescriptorProto, EnumValueDescriptorProto, FileDescriptorProto, FileDescriptorSet,
        ServiceDescriptorProto,
    };

    let set = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("enum-service-collision.proto".into()),
            package: Some("invalid.test".into()),
            syntax: Some("proto3".into()),
            enum_type: vec![EnumDescriptorProto {
                name: Some("Foo".into()),
                value: vec![EnumValueDescriptorProto {
                    name: Some("FOO_UNSPECIFIED".into()),
                    number: Some(0),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            service: vec![ServiceDescriptorProto {
                name: Some("Foo".into()),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    assert_set_rejected_without_mutating_pool(
        "enum-service-collision.proto",
        "invalid.test.Foo",
        set,
        |err| {
            assert!(matches!(
                err,
                PoolError::DuplicateName(name) if name == "invalid.test.Foo"
            ));
        },
    );
}

#[test]
fn duplicate_rpc_method_names_are_rejected_transactionally() {
    use buffa_descriptor::generated::descriptor::{
        FileDescriptorProto, FileDescriptorSet, MethodDescriptorProto, ServiceDescriptorProto,
    };

    let method = || MethodDescriptorProto {
        name: Some("Run".into()),
        input_type: Some(".reflect.test.Inner".into()),
        output_type: Some(".reflect.test.Inner".into()),
        ..Default::default()
    };
    let set = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("duplicate-method.proto".into()),
            package: Some("invalid.test".into()),
            syntax: Some("proto3".into()),
            dependency: vec!["reflect_test.proto".into()],
            service: vec![ServiceDescriptorProto {
                name: Some("Gateway".into()),
                method: vec![method(), method()],
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    assert_set_rejected_without_mutating_pool(
        "duplicate-method.proto",
        "invalid.test.Gateway.Run",
        set,
        |err| {
            assert!(matches!(
                err,
                PoolError::DuplicateMethodName { service, name }
                    if service == "invalid.test.Gateway" && name == "Run"
            ));
        },
    );
}

#[test]
fn duplicate_enum_value_names_are_rejected_transactionally() {
    use buffa_descriptor::generated::descriptor::{
        EnumDescriptorProto, EnumValueDescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let set = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("duplicate-enum-value.proto".into()),
            package: Some("invalid.test".into()),
            syntax: Some("proto3".into()),
            enum_type: vec![EnumDescriptorProto {
                name: Some("Status".into()),
                value: vec![
                    EnumValueDescriptorProto {
                        name: Some("UNKNOWN".into()),
                        number: Some(0),
                        ..Default::default()
                    },
                    EnumValueDescriptorProto {
                        name: Some("UNKNOWN".into()),
                        number: Some(1),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    assert_set_rejected_without_mutating_pool(
        "duplicate-enum-value.proto",
        "invalid.test.Status",
        set,
        |err| {
            assert!(matches!(
                err,
                PoolError::DuplicateEnumValueName { enum_name, name }
                    if enum_name == "invalid.test.Status" && name == "UNKNOWN"
            ));
        },
    );
}

#[test]
fn reserved_enum_value_numbers_are_rejected_transactionally() {
    use buffa_descriptor::generated::descriptor::enum_descriptor_proto::EnumReservedRange;
    use buffa_descriptor::generated::descriptor::{
        EnumDescriptorProto, EnumValueDescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    for number in [7, 9] {
        let set = FileDescriptorSet {
            file: vec![FileDescriptorProto {
                name: Some(format!("reserved-enum-number-{number}.proto")),
                package: Some("invalid.test".into()),
                syntax: Some("proto3".into()),
                enum_type: vec![
                    EnumDescriptorProto {
                        name: Some("Valid".into()),
                        value: vec![
                            EnumValueDescriptorProto {
                                name: Some("VALID_UNSPECIFIED".into()),
                                number: Some(0),
                                ..Default::default()
                            },
                            EnumValueDescriptorProto {
                                name: Some("ACTIVE".into()),
                                number: Some(1),
                                ..Default::default()
                            },
                        ],
                        ..Default::default()
                    },
                    EnumDescriptorProto {
                        name: Some("Status".into()),
                        value: vec![
                            EnumValueDescriptorProto {
                                name: Some("STATUS_UNSPECIFIED".into()),
                                number: Some(0),
                                ..Default::default()
                            },
                            EnumValueDescriptorProto {
                                name: Some("VALUE".into()),
                                number: Some(number),
                                ..Default::default()
                            },
                        ],
                        reserved_range: vec![EnumReservedRange {
                            start: Some(7),
                            end: Some(9),
                            ..Default::default()
                        }],
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            ..Default::default()
        };

        assert_set_rejected_without_mutating_pool(
            &format!("reserved-enum-number-{number}.proto"),
            "invalid.test.Status",
            set,
            |err| {
                assert!(matches!(
                    err,
                    PoolError::ReservedEnumValueNumber {
                        enum_name,
                        name,
                        number: actual,
                    } if enum_name == "invalid.test.Status"
                        && name == "VALUE"
                        && *actual == number
                ));
            },
        );
    }
}

#[test]
fn enum_reserved_ranges_follow_protoc_bounds_rules() {
    use buffa_descriptor::generated::descriptor::enum_descriptor_proto::EnumReservedRange;
    use buffa_descriptor::generated::descriptor::{
        EnumDescriptorProto, EnumValueDescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let make_set = |file: &str, package: &str, start, end, values: &[i32]| FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some(file.into()),
            package: Some(package.into()),
            syntax: Some("proto2".into()),
            enum_type: vec![EnumDescriptorProto {
                name: Some("Ranged".into()),
                value: values
                    .iter()
                    .map(|&n| EnumValueDescriptorProto {
                        name: Some(format!("V{n}")),
                        number: Some(n),
                        ..Default::default()
                    })
                    .collect(),
                reserved_range: vec![EnumReservedRange {
                    start,
                    end,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    // Unset bounds read as 0 and enum ranges are inclusive and may be
    // negative, so `..8` (0 to 8), `-3..` (-3 to 0) and `..` (0 to 0) are all
    // valid — protoc and protobuf-go accept them — provided no value lands
    // inside.
    for (suffix, start, end) in [
        ("unset-start", None, Some(8)),
        ("unset-end", Some(-3), None),
        ("unset-both", None, None),
        ("negative", Some(-5), Some(-3)),
    ] {
        let file = format!("enum-range-{suffix}.proto");
        let pool = DescriptorPool::new(make_set(&file, "valid.test", start, end, &[10, 11]))
            .unwrap_or_else(|e| panic!("{suffix} should be accepted: {e}"));
        assert!(pool
            .enum_by_name("valid.test.Ranged")
            .unwrap()
            .value(10)
            .is_some());
    }

    // ...and the unset-start range really is honoured as `0 to 8`.
    let err = DescriptorPool::new(make_set(
        "enum-range-hit.proto",
        "invalid.test",
        None,
        Some(8),
        &[5],
    ))
    .unwrap_err();
    assert!(
        matches!(&err, PoolError::ReservedEnumValueNumber { number: 5, .. }),
        "unexpected error: {err}"
    );

    // Only `start > end` is an error.
    assert_set_rejected_without_mutating_pool(
        "enum-range-reversed.proto",
        "invalid.test.Ranged",
        make_set(
            "enum-range-reversed.proto",
            "invalid.test",
            Some(9),
            Some(7),
            &[0],
        ),
        |err| {
            assert!(
                matches!(
                    err,
                    PoolError::InvalidEnumReservedRange { enum_name, start: Some(9), end: Some(7) }
                        if enum_name == "invalid.test.Ranged"
                ),
                "unexpected error: {err}"
            );
            assert_eq!(
                err.to_string(),
                "enum invalid.test.Ranged reserved range 9 to 7 is invalid; start must not exceed end"
            );
        },
    );
}

#[test]
fn reserved_enum_value_names_are_rejected_transactionally() {
    use buffa_descriptor::generated::descriptor::{
        EnumDescriptorProto, EnumValueDescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let set = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("reserved-enum-name.proto".into()),
            package: Some("invalid.test".into()),
            syntax: Some("proto3".into()),
            enum_type: vec![
                EnumDescriptorProto {
                    name: Some("Valid".into()),
                    value: vec![
                        EnumValueDescriptorProto {
                            name: Some("VALID_UNSPECIFIED".into()),
                            number: Some(0),
                            ..Default::default()
                        },
                        EnumValueDescriptorProto {
                            name: Some("ACTIVE".into()),
                            number: Some(1),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                EnumDescriptorProto {
                    name: Some("Status".into()),
                    value: vec![
                        EnumValueDescriptorProto {
                            name: Some("STATUS_UNSPECIFIED".into()),
                            number: Some(0),
                            ..Default::default()
                        },
                        EnumValueDescriptorProto {
                            name: Some("DEPRECATED".into()),
                            number: Some(2),
                            ..Default::default()
                        },
                    ],
                    reserved_name: vec!["DEPRECATED".into()],
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        ..Default::default()
    };

    assert_set_rejected_without_mutating_pool(
        "reserved-enum-name.proto",
        "invalid.test.Status",
        set,
        |err| {
            assert!(matches!(
                err,
                PoolError::ReservedEnumValueName { enum_name, name }
                    if enum_name == "invalid.test.Status" && name == "DEPRECATED"
            ));
        },
    );
}

#[test]
fn duplicate_enum_reserved_names_are_rejected_transactionally() {
    use buffa_descriptor::generated::descriptor::{
        EnumDescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let set = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("duplicate-enum-reserved-name.proto".into()),
            package: Some("invalid.test".into()),
            syntax: Some("proto3".into()),
            enum_type: vec![
                EnumDescriptorProto {
                    name: Some("Valid".into()),
                    reserved_name: vec!["LEGACY".into()],
                    value: vec![enum_value("UNSPECIFIED", 0), enum_value("ACTIVE", 1)],
                    ..Default::default()
                },
                EnumDescriptorProto {
                    name: Some("Invalid".into()),
                    reserved_name: vec!["LEGACY".into(), "LEGACY".into()],
                    value: vec![enum_value("INVALID_UNSPECIFIED", 0)],
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        ..Default::default()
    };

    assert_set_rejected_without_mutating_pool(
        "duplicate-enum-reserved-name.proto",
        "invalid.test.Invalid",
        set,
        |err| {
            assert!(matches!(
                err,
                PoolError::DuplicateEnumReservedName { enum_name, name }
                    if enum_name == "invalid.test.Invalid" && name == "LEGACY"
            ));
        },
    );
}

#[test]
fn non_reserved_enum_values_are_accepted() {
    use buffa_descriptor::generated::descriptor::enum_descriptor_proto::EnumReservedRange;
    use buffa_descriptor::generated::descriptor::{
        EnumDescriptorProto, EnumValueDescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let set = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("valid-enum-value.proto".into()),
            package: Some("valid.test".into()),
            syntax: Some("proto3".into()),
            enum_type: vec![EnumDescriptorProto {
                name: Some("Status".into()),
                value: vec![
                    EnumValueDescriptorProto {
                        name: Some("STATUS_UNSPECIFIED".into()),
                        number: Some(0),
                        ..Default::default()
                    },
                    EnumValueDescriptorProto {
                        name: Some("ACTIVE".into()),
                        number: Some(6),
                        ..Default::default()
                    },
                    EnumValueDescriptorProto {
                        name: Some("AFTER".into()),
                        number: Some(10), // one past the reserved end
                        ..Default::default()
                    },
                ],
                reserved_range: vec![EnumReservedRange {
                    start: Some(7),
                    end: Some(9),
                    ..Default::default()
                }],
                reserved_name: vec!["DEPRECATED".into()],
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    DescriptorPool::new(set).expect("non-reserved enum values are valid");
}

#[test]
fn distinct_reserved_names_and_names_in_different_owners_are_accepted() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, EnumDescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let set = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("valid-reserved-names.proto".into()),
            package: Some("valid.test".into()),
            syntax: Some("proto3".into()),
            message_type: vec![
                DescriptorProto {
                    name: Some("First".into()),
                    field: vec![scalar_field("current", 1, Type::TYPE_STRING)],
                    reserved_name: vec!["legacy".into(), "old_name".into()],
                    ..Default::default()
                },
                DescriptorProto {
                    name: Some("Second".into()),
                    field: vec![scalar_field("current", 1, Type::TYPE_STRING)],
                    reserved_name: vec!["legacy".into()],
                    ..Default::default()
                },
            ],
            enum_type: vec![
                EnumDescriptorProto {
                    name: Some("FirstStatus".into()),
                    value: vec![enum_value("FIRST_UNSPECIFIED", 0), enum_value("ACTIVE", 1)],
                    reserved_name: vec!["LEGACY".into(), "OLD_STATUS".into()],
                    ..Default::default()
                },
                EnumDescriptorProto {
                    name: Some("SecondStatus".into()),
                    value: vec![
                        enum_value("SECOND_UNSPECIFIED", 0),
                        enum_value("STARTED", 1),
                    ],
                    reserved_name: vec!["LEGACY".into()],
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        ..Default::default()
    };

    DescriptorPool::new(set).expect("distinct reserved names should be accepted");
}

#[test]
fn duplicate_enum_value_numbers_are_rejected_without_allow_alias() {
    use buffa_descriptor::generated::descriptor::{
        EnumDescriptorProto, EnumOptions, EnumValueDescriptorProto, FileDescriptorProto,
        FileDescriptorSet,
    };

    for (suffix, allow_alias) in [("unset", None), ("false", Some(false))] {
        let file_name = format!("duplicate-enum-number-{suffix}.proto");
        let set = FileDescriptorSet {
            file: vec![FileDescriptorProto {
                name: Some(file_name.clone()),
                package: Some("invalid.test".into()),
                syntax: Some("proto3".into()),
                enum_type: vec![EnumDescriptorProto {
                    name: Some("Status".into()),
                    options: allow_alias
                        .map(|value| EnumOptions {
                            allow_alias: Some(value),
                            ..Default::default()
                        })
                        .into(),
                    value: vec![
                        EnumValueDescriptorProto {
                            name: Some("UNSPECIFIED".into()),
                            number: Some(0),
                            ..Default::default()
                        },
                        EnumValueDescriptorProto {
                            name: Some("ACTIVE".into()),
                            number: Some(1),
                            ..Default::default()
                        },
                        EnumValueDescriptorProto {
                            name: Some("STARTED".into()),
                            number: Some(1),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };

        assert_set_rejected_without_mutating_pool(&file_name, "invalid.test.Status", set, |err| {
            assert!(matches!(
                err,
                PoolError::DuplicateEnumValueNumber {
                    enum_name,
                    name,
                    number,
                } if enum_name == "invalid.test.Status"
                    && name == "STARTED"
                    && *number == 1
            ));
        });
    }
}

#[test]
fn duplicate_enum_value_numbers_are_accepted_when_allow_alias_is_true() {
    use buffa_descriptor::generated::descriptor::{
        EnumDescriptorProto, EnumOptions, EnumValueDescriptorProto, FileDescriptorProto,
        FileDescriptorSet,
    };

    let set = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("duplicate-enum-number-allowed.proto".into()),
            package: Some("valid.test".into()),
            syntax: Some("proto3".into()),
            enum_type: vec![EnumDescriptorProto {
                name: Some("Status".into()),
                options: EnumOptions {
                    allow_alias: Some(true),
                    ..Default::default()
                }
                .into(),
                value: vec![
                    EnumValueDescriptorProto {
                        name: Some("UNSPECIFIED".into()),
                        number: Some(0),
                        ..Default::default()
                    },
                    EnumValueDescriptorProto {
                        name: Some("ACTIVE".into()),
                        number: Some(1),
                        ..Default::default()
                    },
                    EnumValueDescriptorProto {
                        name: Some("STARTED".into()),
                        number: Some(1),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    let pool = DescriptorPool::new(set).expect("enum aliases should be accepted");
    let status = pool.enum_by_name("valid.test.Status").unwrap();
    assert_eq!(
        status
            .values()
            .iter()
            .map(|value| (value.name(), value.number()))
            .collect::<Vec<_>>(),
        [("UNSPECIFIED", 0), ("ACTIVE", 1), ("STARTED", 1)]
    );
    assert_eq!(status.value(1).unwrap().name(), "ACTIVE");
}

#[test]
fn method_fqn_collisions_with_registered_symbols_are_rejected_transactionally() {
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FileDescriptorProto, FileDescriptorSet, MethodDescriptorProto,
        ServiceDescriptorProto,
    };

    let set = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("method-symbol-collision.proto".into()),
            package: Some("invalid.test".into()),
            syntax: Some("proto3".into()),
            message_type: vec![DescriptorProto {
                name: Some("Gateway".into()),
                nested_type: vec![DescriptorProto {
                    name: Some("Run".into()),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            service: vec![ServiceDescriptorProto {
                name: Some("Gateway".into()),
                method: vec![MethodDescriptorProto {
                    name: Some("Run".into()),
                    input_type: Some(".reflect.test.Inner".into()),
                    output_type: Some(".reflect.test.Inner".into()),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    assert_set_rejected_without_mutating_pool(
        "method-symbol-collision.proto",
        "invalid.test.Gateway.Run",
        set,
        |err| {
            assert!(matches!(
                err,
                PoolError::DuplicateName(name) if name == "invalid.test.Gateway.Run"
            ));
        },
    );
}

#[test]
fn out_of_range_public_dependency_indices_are_rejected_transactionally() {
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let set = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("bad-public-dependency.proto".into()),
            package: Some("invalid.test".into()),
            syntax: Some("proto3".into()),
            // No imports at all, so any index names nothing.
            public_dependency: vec![7],
            message_type: vec![DescriptorProto {
                name: Some("Solo".into()),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    assert_set_rejected_without_mutating_pool(
        "bad-public-dependency.proto",
        "invalid.test.Solo",
        set,
        |err| {
            assert!(matches!(
                err,
                PoolError::InvalidPublicDependencyIndex {
                    index: 7,
                    dependency_count: 0,
                    ..
                }
            ));
            assert_eq!(
                err.to_string(),
                "file bad-public-dependency.proto public_dependency index 7 \
                 is out of range (0 dependencies declared)"
            );
        },
    );
}

#[test]
fn import_public_indices_that_protoc_emits_are_accepted() {
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    // What `import public "b.proto";` compiles to: a `dependency` entry plus
    // its position in `public_dependency`. No .proto in the test corpus uses
    // `import public`, so this is the only cover for a non-empty
    // `public_dependency` reaching the pool.
    let set = FileDescriptorSet {
        file: vec![
            FileDescriptorProto {
                name: Some("b.proto".into()),
                package: Some("pubdep.test".into()),
                syntax: Some("proto3".into()),
                message_type: vec![DescriptorProto {
                    name: Some("Base".into()),
                    ..Default::default()
                }],
                ..Default::default()
            },
            FileDescriptorProto {
                name: Some("a.proto".into()),
                package: Some("pubdep.test".into()),
                syntax: Some("proto3".into()),
                dependency: vec!["b.proto".into()],
                public_dependency: vec![0],
                message_type: vec![DescriptorProto {
                    name: Some("Front".into()),
                    ..Default::default()
                }],
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    let mut p = DescriptorPool::decode(FDS_BYTES).unwrap();
    p.add_file_descriptor_set(set)
        .expect("a re-exporting import links");

    assert!(p.file_by_name("a.proto").is_some());
    assert!(p.message_by_name("pubdep.test.Front").is_some());
    assert!(p.message_by_name("pubdep.test.Base").is_some());
}

#[test]
fn service_descriptor_links() {
    let p = pool();
    let svc = p
        .service_by_name("reflect.test.Demo")
        .expect("Demo service registered");
    assert_eq!(svc.full_name(), "reflect.test.Demo");
    assert_eq!(svc.methods().len(), 4);

    let inner_idx = p.message_index("reflect.test.Inner").unwrap();
    let containers_idx = p.message_index("reflect.test.Containers").unwrap();

    let get = svc.method("Get").expect("Get method");
    assert_eq!(get.name(), "Get");
    assert_eq!(get.input(), inner_idx);
    assert_eq!(get.output(), containers_idx);
    assert!(!get.is_client_streaming());
    assert!(!get.is_server_streaming());

    let push = svc.method("Push").expect("Push method");
    assert!(push.is_client_streaming());
    assert!(!push.is_server_streaming());

    let pull = svc.method("Pull").expect("Pull method");
    assert!(!pull.is_client_streaming());
    assert!(pull.is_server_streaming());

    let sync = svc.method("Sync").expect("Sync method");
    assert!(sync.is_client_streaming());
    assert!(sync.is_server_streaming());

    assert!(svc.method("Nonexistent").is_none());
    assert!(p.service_by_name("reflect.test.Other").is_none());
    // service_index round-trips.
    let idx = p.service_index("reflect.test.Demo").expect("indexed");
    assert_eq!(p.service(idx).full_name(), "reflect.test.Demo");
}

#[test]
fn extensions_link() {
    let p = pool();
    let extendable = p.message_index("reflect.ext.Extendable").unwrap();

    // File-level extension, registered under the package.
    let ext = p
        .extension_by_name("reflect.ext.ext_int32")
        .expect("file-level extension registered");
    assert_eq!(ext.full_name(), "reflect.ext.ext_int32");
    assert_eq!(ext.extendee(), extendable);
    assert_eq!(ext.field().name(), "ext_int32");
    assert_eq!(ext.field().number(), 100);
    assert_eq!(
        ext.field().kind(),
        FieldKind::Singular(SingularKind::Scalar(ScalarType::Int32))
    );
    // proto2 optional → explicit presence.
    assert_eq!(ext.field().presence(), FieldPresence::Explicit);

    // Repeated extension.
    let rep = p.extension_by_name("reflect.ext.ext_repeated").unwrap();
    assert_eq!(
        rep.field().kind(),
        FieldKind::List(SingularKind::Scalar(ScalarType::Int32))
    );

    // Message-typed extension resolves its value type.
    let payload = p.message_index("reflect.ext.Payload").unwrap();
    let msg_ext = p.extension_by_name("reflect.ext.ext_message").unwrap();
    assert_eq!(
        msg_ext.field().kind(),
        FieldKind::Singular(SingularKind::Message(payload))
    );

    // Message-scoped extension is registered under the declaring message.
    let nested = p
        .extension_by_name("reflect.ext.Scope.ext_nested")
        .expect("message-scoped extension registered under its scope");
    assert_eq!(nested.extendee(), extendable);
    assert_eq!(nested.field().number(), 110);
    assert!(p.extension_by_name("reflect.ext.ext_nested").is_none());

    // (extendee, number) lookup and range iteration.
    assert!(p.extension_for(extendable, 100).is_some());
    assert!(p.extension_for(extendable, 99).is_none());
    let all: Vec<u32> = p
        .extensions_of(extendable)
        .map(|e| e.field().number())
        .collect();
    assert_eq!(all, vec![100, 101, 102, 103, 110, 120]);
    // A message with no extensions yields nothing.
    let inner = p.message_index("reflect.test.Inner").unwrap();
    assert_eq!(p.extensions_of(inner).count(), 0);
}

mod extension_field_names {
    use super::{scalar_field, DescriptorPool, FieldKind, PoolError, ScalarType, SingularKind};
    use buffa_descriptor::generated::descriptor::descriptor_proto::ExtensionRange;
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::{Label, Type};
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FieldDescriptorProto, FieldOptions, FileDescriptorProto, FileDescriptorSet,
    };

    const SCOPES: &[(Option<&str>, bool, &str)] = &[
        (None, false, "flag"),
        (Some(""), false, "flag"),
        (Some("test"), false, "test.flag"),
        (None, true, "Outer.Inner.flag"),
        (Some("test"), true, "test.Outer.Inner.flag"),
    ];

    fn extension() -> FieldDescriptorProto {
        FieldDescriptorProto {
            extendee: Some(".host.Host".into()),
            ..scalar_field("flag", 100, Type::TYPE_BOOL)
        }
    }

    fn set(
        package: Option<&str>,
        nested: bool,
        extension: FieldDescriptorProto,
    ) -> FileDescriptorSet {
        let mut file = FileDescriptorProto {
            name: Some("extension-field-names.proto".into()),
            package: package.map(str::to_owned),
            syntax: Some("proto2".into()),
            dependency: vec!["host.proto".into()],
            ..Default::default()
        };
        if nested {
            file.message_type.push(DescriptorProto {
                name: Some("Outer".into()),
                nested_type: vec![DescriptorProto {
                    name: Some("Inner".into()),
                    extension: vec![extension],
                    ..Default::default()
                }],
                ..Default::default()
            });
        } else {
            file.extension.push(extension);
        }
        FileDescriptorSet {
            file: vec![
                FileDescriptorProto {
                    name: Some("host.proto".into()),
                    package: Some("host".into()),
                    syntax: Some("proto2".into()),
                    message_type: vec![DescriptorProto {
                        name: Some("Host".into()),
                        extension_range: vec![ExtensionRange {
                            start: Some(100),
                            end: Some(200),
                            ..Default::default()
                        }],
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                file,
            ],
            ..Default::default()
        }
    }

    #[test]
    fn required_extension_errors_use_declaration_scope() {
        for &(package, nested, expected_field) in SCOPES {
            let extension = FieldDescriptorProto {
                label: Some(Label::LABEL_REQUIRED),
                ..extension()
            };
            let err = DescriptorPool::new(set(package, nested, extension)).unwrap_err();
            assert!(
                matches!(&err, PoolError::RequiredExtension { field } if field == expected_field),
                "unexpected error: {err}"
            );
            assert_eq!(
                err.to_string(),
                format!("extension {expected_field} must not be required")
            );
        }
    }

    #[test]
    fn invalid_extension_numbers_use_bare_names() {
        // 0 fails in link_field; 99 fails the extendee range check in link_extension.
        for number in [0, 99, 19000] {
            let extension = FieldDescriptorProto {
                number: Some(number),
                ..extension()
            };
            let err = DescriptorPool::new(set(None, false, extension)).unwrap_err();
            if number == 19000 {
                assert!(matches!(
                    err,
                    PoolError::ReservedFieldNumber { field, number: 19000 } if field == "flag"
                ));
            } else {
                assert!(matches!(
                    err,
                    PoolError::InvalidFieldNumber { field, number: got }
                        if field == "flag" && got == number
                ));
            }
        }
    }

    #[test]
    fn invalid_extension_options_use_bare_names() {
        let packed = FieldDescriptorProto {
            options: FieldOptions {
                packed: Some(true),
                ..Default::default()
            }
            .into(),
            ..extension()
        };
        let err = DescriptorPool::new(set(None, false, packed)).unwrap_err();
        assert!(matches!(err, PoolError::InvalidPackedOption { field } if field == "flag"));

        let json_name = FieldDescriptorProto {
            json_name: Some("bad\0name".into()),
            ..extension()
        };
        let err = DescriptorPool::new(set(None, false, json_name)).unwrap_err();
        assert!(matches!(
            err,
            PoolError::InvalidJsonName { field, name, .. } if field == "flag" && name == "bad\0name"
        ));
    }

    #[test]
    fn extension_type_resolution_errors_use_bare_names() {
        for (ty, type_name) in [
            (Type::TYPE_MESSAGE, ".Missing"),
            (Type::TYPE_ENUM, ".host.Host"),
        ] {
            let extension = FieldDescriptorProto {
                r#type: Some(ty),
                type_name: Some(type_name.into()),
                ..extension()
            };
            let err = DescriptorPool::new(set(None, false, extension)).unwrap_err();
            if ty == Type::TYPE_MESSAGE {
                assert!(matches!(
                    err,
                    PoolError::UnresolvedTypeName { field, type_name: got }
                        if field == "flag" && got == type_name
                ));
            } else {
                assert!(matches!(
                    err,
                    PoolError::WrongTypeKind { field, type_name: got }
                        if field == "flag" && got == type_name
                ));
            }
        }
    }

    #[test]
    fn extension_type_import_errors_use_bare_names() {
        let extension = FieldDescriptorProto {
            r#type: Some(Type::TYPE_MESSAGE),
            type_name: Some(".Payload".into()),
            ..extension()
        };
        let mut set = set(None, false, extension);
        set.file.push(FileDescriptorProto {
            name: Some("payload.proto".into()),
            message_type: vec![DescriptorProto {
                name: Some("Payload".into()),
                ..Default::default()
            }],
            ..Default::default()
        });
        let err = DescriptorPool::new(set).unwrap_err();
        assert!(matches!(
            err,
            PoolError::TypeNotImported { field, type_name, defined_in, .. }
                if field == "flag" && type_name == ".Payload" && defined_in == "payload.proto"
        ));
    }

    #[test]
    fn nested_message_field_errors_preserve_declaration_scope() {
        for (package, expected_field) in [
            (None, "Outer.Inner.flag"),
            (Some("test"), "test.Outer.Inner.flag"),
        ] {
            let mut set = set(package, true, extension());
            let inner = &mut set.file[1].message_type[0].nested_type[0];
            let mut field = inner.extension.pop().unwrap();
            field.extendee = None;
            field.number = Some(0);
            inner.field.push(field);
            let err = DescriptorPool::new(set).unwrap_err();
            assert!(matches!(
                err,
                PoolError::InvalidFieldNumber { field, number: 0 } if field == expected_field
            ));
        }
    }

    #[test]
    fn valid_extensions_preserve_registration_and_lookup() {
        for &(package, nested, expected_name) in SCOPES {
            let pool = DescriptorPool::new(set(package, nested, extension())).unwrap();
            let ext = pool.extension_by_name(expected_name).unwrap();
            assert_eq!(ext.full_name(), expected_name);
            assert_eq!(ext.json_key(), format!("[{expected_name}]"));
            assert_eq!(ext.field().name(), "flag");
            assert_eq!(ext.field().number(), 100);
            assert_eq!(
                ext.field().kind(),
                FieldKind::Singular(SingularKind::Scalar(ScalarType::Bool))
            );
            assert!(std::ptr::eq(
                pool.extension_by_name(&format!(".{expected_name}"))
                    .unwrap(),
                ext
            ));
            let host = pool.message_index("host.Host").unwrap();
            assert_eq!(ext.extendee(), host);
            assert!(std::ptr::eq(pool.extension_for(host, 100).unwrap(), ext));
        }
    }
}

/// Build a one-message file with the given syntax and add it to a fresh pool.
fn add_message_with_syntax(
    syntax: &str,
    message: buffa_descriptor::generated::descriptor::DescriptorProto,
) -> Result<(), PoolError> {
    use buffa_descriptor::generated::descriptor::{FileDescriptorProto, FileDescriptorSet};

    let mut p = DescriptorPool::decode(FDS_BYTES).unwrap();
    p.add_file_descriptor_set(FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("json-name-leniency.proto".into()),
            package: Some("lenient.test".into()),
            syntax: Some(syntax.into()),
            message_type: vec![message],
            ..Default::default()
        }],
        ..Default::default()
    })
}

/// Two fields resolving to one JSON name is ambiguous, but protobuf permits it
/// where JSON is best-effort, and protoc emits such a descriptor set with only
/// a warning. Rejecting it here would refuse input protoc produced, so proto2
/// keeps the leniency its `json_format` feature already resolves to.
#[test]
fn proto2_json_name_conflicts_are_accepted_as_protoc_emits_them() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::DescriptorProto;

    let mut first = scalar_field("first", 1, Type::TYPE_INT32);
    first.json_name = Some("sameName".into());
    let mut second = scalar_field("second", 2, Type::TYPE_STRING);
    second.json_name = Some("sameName".into());

    add_message_with_syntax(
        "proto2",
        DescriptorProto {
            name: Some("LegacyJsonName".into()),
            field: vec![first, second],
            ..Default::default()
        },
    )
    .expect("proto2 JSON-name conflicts are best-effort, and protoc emits them");
}

/// Pool holding the proto2 message `lenient.test.M` with `fields`, each given
/// the JSON name protoc would assign it.
fn pool_with_proto2_message(
    fields: &[(&str, i32, &str)],
) -> (Arc<DescriptorPool>, buffa_descriptor::MessageIndex) {
    pool_with_message("proto2", None, fields)
}

/// Pool holding the message `lenient.test.M` with `fields` in a file of the
/// given `syntax`, with `options` on the message.
fn pool_with_message(
    syntax: &str,
    options: Option<buffa_descriptor::generated::descriptor::MessageOptions>,
    fields: &[(&str, i32, &str)],
) -> (Arc<DescriptorPool>, buffa_descriptor::MessageIndex) {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let field = fields
        .iter()
        .map(|&(name, number, json_name)| {
            let mut f = scalar_field(name, number, Type::TYPE_INT32);
            f.json_name = Some(json_name.into());
            f
        })
        .collect();
    let mut p = DescriptorPool::decode(FDS_BYTES).unwrap();
    p.add_file_descriptor_set(FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("json-name-lookup.proto".into()),
            package: Some("lenient.test".into()),
            syntax: Some(syntax.into()),
            message_type: vec![DescriptorProto {
                name: Some("M".into()),
                field,
                options: options.into(),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    })
    .unwrap();
    let idx = p.message_index("lenient.test.M").unwrap();
    (Arc::new(p), idx)
}

/// A proto name that is also another field's JSON name (`fooBar` and
/// `foo_bar`, both JSON-named `fooBar`) resolves to the field with that
/// proto name, in either declaration order, as C++'s `FindFieldByName` and
/// protobuf-go's `ByName` do.
#[test]
fn field_by_name_prefers_the_proto_name_over_another_fields_json_name() {
    for fields in [
        [("fooBar", 1, "fooBar"), ("foo_bar", 2, "fooBar")],
        [("foo_bar", 2, "fooBar"), ("fooBar", 1, "fooBar")],
    ] {
        let (p, idx) = pool_with_proto2_message(&fields);
        let md = p.message(idx);
        assert_eq!(
            md.field_by_name("fooBar").unwrap().number(),
            1,
            "{fields:?}"
        );
        assert_eq!(
            md.field_by_name("foo_bar").unwrap().number(),
            2,
            "{fields:?}"
        );
    }
}

/// Two fields sharing only a JSON name resolve to the first declared one, as
/// protobuf-go's `ByJSONName` does, rather than to whichever the sort placed
/// first.
#[test]
fn field_by_name_resolves_a_shared_json_name_to_the_first_declared_field() {
    for (fields, first) in [
        ([("alpha", 1, "sameName"), ("beta", 2, "sameName")], 1),
        ([("beta", 2, "sameName"), ("alpha", 1, "sameName")], 2),
    ] {
        let (p, idx) = pool_with_proto2_message(&fields);
        let md = p.message(idx);
        assert_eq!(
            md.field_by_name("sameName").unwrap().number(),
            first,
            "{fields:?}"
        );
    }
}

/// The reflective JSON parser resolves a key JSON name first, as protobuf-go's
/// protojson does (`ByJSONName`, then `ByTextName`), so `{"fooBar": 5}` sets
/// the first declared field whose JSON name is `fooBar`, in either order.
#[cfg(feature = "json")]
#[test]
fn json_key_resolves_to_the_first_field_with_that_json_name() {
    use buffa_descriptor::{DynamicMessage, Value};

    for (fields, set, unset) in [
        ([("fooBar", 1, "fooBar"), ("foo_bar", 2, "fooBar")], 1, 2),
        ([("foo_bar", 2, "fooBar"), ("fooBar", 1, "fooBar")], 2, 1),
    ] {
        let (p, idx) = pool_with_proto2_message(&fields);
        let msg = DynamicMessage::from_json(Arc::clone(&p), idx, r#"{"fooBar": 5}"#).unwrap();
        assert_eq!(msg.field_by_number(set), Some(&Value::I32(5)), "{fields:?}");
        assert_eq!(msg.field_by_number(unset), None, "{fields:?}");
    }
}

/// With a custom `json_name`, a key can be one field's proto name and another
/// field's JSON name. The JSON parser takes the JSON name, as protojson does,
/// while `field_by_name` takes the proto name.
#[cfg(feature = "json")]
#[test]
fn json_key_prefers_a_custom_json_name_over_another_fields_proto_name() {
    use buffa_descriptor::{DynamicMessage, Value};

    let (p, idx) = pool_with_proto2_message(&[("fooBar", 1, "custom"), ("x", 2, "fooBar")]);
    assert_eq!(p.message(idx).field_by_name("fooBar").unwrap().number(), 1);
    let msg = DynamicMessage::from_json(Arc::clone(&p), idx, r#"{"fooBar": 5}"#).unwrap();
    assert_eq!(msg.field_by_number(2), Some(&Value::I32(5)));
    assert_eq!(msg.field_by_number(1), None);
}

/// protoc compares the JSON names of a proto3 message with each other, not with
/// the proto names, so it writes a set where one field has the proto name of
/// another as its `json_name`.
#[test]
fn proto3_json_name_can_be_the_proto_name_of_another_field() {
    for fields in [
        [("name", 1, "legacyName"), ("display_name", 2, "name")],
        [("display_name", 2, "name"), ("name", 1, "legacyName")],
    ] {
        let (p, idx) = pool_with_message("proto3", None, &fields);
        for (name, number) in [("name", 1), ("legacyName", 1), ("display_name", 2)] {
            assert_eq!(
                p.message(idx).field_by_name(name).unwrap().number(),
                number,
                "{name} in {fields:?}"
            );
        }

        #[cfg(feature = "json")]
        {
            // Each field holds its own number; the output is in declaration order.
            let json = r#"{"legacyName":1,"name":2}"#;
            let msg = buffa_descriptor::DynamicMessage::from_json(p, idx, json).unwrap();
            let [(_, n1, j1), (_, n2, j2)] = fields;
            assert_eq!(
                msg.to_json().unwrap(),
                format!(r#"{{"{j1}":{n1},"{j2}":{n2}}}"#)
            );
        }
    }
}

/// A proto3 message that opts out with `deprecated_legacy_json_field_conflicts`
/// resolves a shared name by the same rules as proto2: `field_by_name` takes
/// the proto name, the JSON parser the first declared field with that JSON
/// name.
// The option is `[deprecated = true]` in descriptor.proto.
#[allow(deprecated)]
#[cfg(feature = "json")]
#[test]
fn proto3_legacy_json_conflict_opt_out_resolves_shared_names_deterministically() {
    use buffa_descriptor::generated::descriptor::MessageOptions;
    use buffa_descriptor::{DynamicMessage, Value};

    for (fields, json_sets) in [
        ([("fooBar", 1, "fooBar"), ("foo_bar", 2, "fooBar")], 1),
        ([("foo_bar", 2, "fooBar"), ("fooBar", 1, "fooBar")], 2),
    ] {
        let opt_out = MessageOptions {
            deprecated_legacy_json_field_conflicts: Some(true),
            ..Default::default()
        };
        let (p, idx) = pool_with_message("proto3", Some(opt_out), &fields);
        let md = p.message(idx);
        assert_eq!(
            md.field_by_name("fooBar").unwrap().number(),
            1,
            "{fields:?}"
        );
        assert_eq!(
            md.field_by_name("foo_bar").unwrap().number(),
            2,
            "{fields:?}"
        );
        let msg = DynamicMessage::from_json(Arc::clone(&p), idx, r#"{"fooBar": 5}"#).unwrap();
        assert_eq!(
            msg.field_by_number(json_sets),
            Some(&Value::I32(5)),
            "{fields:?}"
        );
        assert_eq!(msg.field_by_number(3 - json_sets), None, "{fields:?}");
    }
}

/// A key that is only a proto name still resolves when no field has it as
/// its JSON name.
#[cfg(feature = "json")]
#[test]
fn json_key_falls_back_to_the_proto_name() {
    use buffa_descriptor::{DynamicMessage, Value};

    let (p, idx) = pool_with_proto2_message(&[("foo_bar", 2, "fooBar"), ("fooBar", 1, "fooBar")]);
    let msg = DynamicMessage::from_json(Arc::clone(&p), idx, r#"{"foo_bar": 5}"#).unwrap();
    assert_eq!(msg.field_by_number(2), Some(&Value::I32(5)));
    assert_eq!(msg.field_by_number(1), None);
}

/// `deprecated_legacy_json_field_conflicts` is protoc's own opt-out: it
/// downgrades the conflict to a warning and emits the set. Honour it rather
/// than reject a descriptor set the author explicitly asked protoc to produce.
// The option is `[deprecated = true]` in descriptor.proto, so setting it here
// warns by design — this test is about honoring the deprecated knob.
#[allow(deprecated)]
#[test]
fn deprecated_legacy_json_field_conflicts_opts_a_proto3_message_out() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::{DescriptorProto, MessageOptions};

    let mut first = scalar_field("first", 1, Type::TYPE_INT32);
    first.json_name = Some("sameName".into());
    let mut second = scalar_field("second", 2, Type::TYPE_STRING);
    second.json_name = Some("sameName".into());

    add_message_with_syntax(
        "proto3",
        DescriptorProto {
            name: Some("OptedOut".into()),
            field: vec![first, second],
            options: MessageOptions {
                deprecated_legacy_json_field_conflicts: Some(true),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        },
    )
    .expect("the message opted out of JSON-name conflict checking");
}

/// The leniency is scoped to JSON names: a duplicate *proto* field name is
/// invalid in every syntax and protoc never emits one.
#[test]
fn proto2_still_rejects_duplicate_proto_field_names() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::DescriptorProto;

    let err = add_message_with_syntax(
        "proto2",
        DescriptorProto {
            name: Some("DupProtoName".into()),
            field: vec![
                scalar_field("same", 1, Type::TYPE_INT32),
                scalar_field("same", 2, Type::TYPE_STRING),
            ],
            ..Default::default()
        },
    )
    .expect_err("a duplicate proto field name is invalid whatever the syntax");
    assert!(matches!(
        err,
        PoolError::DuplicateFieldName { ref name, .. } if name == "same"
    ));
}

// ── import visibility (#423) ────────────────────────────────────────────────

mod import_visibility {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::{Label, Type};
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet,
        MethodDescriptorProto, ServiceDescriptorProto,
    };
    use buffa_descriptor::{DescriptorPool, LinkOptions, PoolError};

    /// `<name>.proto` in package `<name>` declaring `message Thing {}`.
    fn leaf(name: &str) -> FileDescriptorProto {
        FileDescriptorProto {
            name: Some(format!("{name}.proto")),
            package: Some(name.into()),
            syntax: Some("proto3".into()),
            message_type: vec![DescriptorProto {
                name: Some("Thing".into()),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    /// A singular message field referencing `type_name`.
    fn msg_field(name: &str, number: i32, type_name: &str) -> FieldDescriptorProto {
        FieldDescriptorProto {
            name: Some(name.into()),
            number: Some(number),
            label: Some(Label::LABEL_OPTIONAL),
            r#type: Some(Type::TYPE_MESSAGE),
            type_name: Some(type_name.into()),
            ..Default::default()
        }
    }

    /// `<name>.proto` in package `<name>` with `message Holder { <target> thing = 1; }`
    /// and the given import lists.
    fn referrer(name: &str, deps: &[&str], public: &[i32], target: &str) -> FileDescriptorProto {
        FileDescriptorProto {
            name: Some(format!("{name}.proto")),
            package: Some(name.into()),
            syntax: Some("proto3".into()),
            dependency: deps.iter().map(|d| (*d).to_string()).collect(),
            public_dependency: public.to_vec(),
            message_type: vec![DescriptorProto {
                name: Some("Holder".into()),
                field: vec![msg_field("thing", 1, target)],
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn set(files: Vec<FileDescriptorProto>) -> FileDescriptorSet {
        FileDescriptorSet {
            file: files,
            ..Default::default()
        }
    }

    fn assert_not_imported(err: &PoolError, file: &str, type_name: &str, defined_in: &str) {
        assert!(
            matches!(
                err,
                PoolError::TypeNotImported { file: f, type_name: t, defined_in: d, .. }
                    if f == file && t == type_name && d == defined_in
            ),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn reference_without_import_is_rejected() {
        let err = DescriptorPool::new(set(vec![leaf("a"), referrer("b", &[], &[], ".a.Thing")]))
            .unwrap_err();
        assert_not_imported(&err, "b.proto", ".a.Thing", "a.proto");
        assert_eq!(
            err.to_string(),
            "field b.Holder.thing references \".a.Thing\", which is defined in a.proto \
             and not imported by b.proto; add a.proto to its dependency list"
        );
    }

    #[test]
    fn reference_from_a_field_with_no_type_is_checked_for_its_import() {
        let mut b = referrer("b", &[], &[], ".a.Thing");
        b.message_type[0].field[0].r#type = None;
        let err = DescriptorPool::new(set(vec![leaf("a"), b])).unwrap_err();
        assert_not_imported(&err, "b.proto", ".a.Thing", "a.proto");
    }

    #[test]
    fn reference_with_import_links() {
        let pool = DescriptorPool::new(set(vec![
            leaf("a"),
            referrer("b", &["a.proto"], &[], ".a.Thing"),
        ]))
        .expect("imported type links");
        assert!(pool.message_by_name("b.Holder").is_some());
    }

    #[test]
    fn import_order_within_a_set_does_not_matter() {
        // The referrer precedes the file it imports; protoc emits sets in
        // dependency order, but hand-built and merged sets need not be.
        DescriptorPool::new(set(vec![
            referrer("b", &["a.proto"], &[], ".a.Thing"),
            leaf("a"),
        ]))
        .expect("links regardless of file order");
    }

    #[test]
    fn same_file_and_nested_references_need_no_import() {
        let file = FileDescriptorProto {
            name: Some("self.proto".into()),
            package: Some("selfref".into()),
            syntax: Some("proto3".into()),
            message_type: vec![DescriptorProto {
                name: Some("Outer".into()),
                field: vec![
                    msg_field("inner", 1, ".selfref.Outer.Inner"),
                    msg_field("me", 2, ".selfref.Outer"),
                ],
                nested_type: vec![DescriptorProto {
                    name: Some("Inner".into()),
                    field: vec![msg_field("up", 1, ".selfref.Outer")],
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        DescriptorPool::new(set(vec![file])).expect("same-file references link");
    }

    #[test]
    fn public_import_chain_is_visible_transitively() {
        // c imports b; b `import public "a.proto"`; c may use a.Thing.
        let b = FileDescriptorProto {
            name: Some("b.proto".into()),
            package: Some("b".into()),
            dependency: vec!["a.proto".into()],
            public_dependency: vec![0],
            ..Default::default()
        };
        DescriptorPool::new(set(vec![
            leaf("a"),
            b,
            referrer("c", &["b.proto"], &[], ".a.Thing"),
        ]))
        .expect("public re-export is visible");
    }

    #[test]
    fn two_hop_public_import_chain_is_visible() {
        // d imports c; c `import public` b; b `import public` a.
        let reexport = |name: &str, dep: &str| FileDescriptorProto {
            name: Some(format!("{name}.proto")),
            package: Some(name.into()),
            dependency: vec![dep.into()],
            public_dependency: vec![0],
            ..Default::default()
        };
        DescriptorPool::new(set(vec![
            leaf("a"),
            reexport("b", "a.proto"),
            reexport("c", "b.proto"),
            referrer("d", &["c.proto"], &[], ".a.Thing"),
        ]))
        .expect("transitive public re-export is visible");
    }

    #[test]
    fn ordinary_transitive_import_is_not_visible() {
        // c imports b; b imports a (not public); c may NOT use a.Thing.
        let b = FileDescriptorProto {
            name: Some("b.proto".into()),
            package: Some("b".into()),
            dependency: vec!["a.proto".into()],
            ..Default::default()
        };
        let err = DescriptorPool::new(set(vec![
            leaf("a"),
            b,
            referrer("c", &["b.proto"], &[], ".a.Thing"),
        ]))
        .unwrap_err();
        assert_not_imported(&err, "c.proto", ".a.Thing", "a.proto");
    }

    #[test]
    fn public_import_cycle_terminates() {
        // a and b publicly import each other; c imports a and uses b.Thing.
        // protoc rejects the cycle itself ("File recursively imports
        // itself"); the pool does not detect import cycles yet, so this pins
        // only that the visibility walk terminates on one.
        let cyc = |name: &str, dep: &str| FileDescriptorProto {
            dependency: vec![dep.into()],
            public_dependency: vec![0],
            ..leaf(name)
        };
        DescriptorPool::new(set(vec![
            cyc("a", "b.proto"),
            cyc("b", "a.proto"),
            referrer("c", &["a.proto"], &[], ".b.Thing"),
        ]))
        .expect("cycle in public imports does not loop and b is visible through a");
    }

    #[test]
    fn weak_dependency_is_visible() {
        let c = FileDescriptorProto {
            weak_dependency: vec![0],
            ..referrer("c", &["a.proto"], &[], ".a.Thing")
        };
        DescriptorPool::new(set(vec![leaf("a"), c])).expect("weak imports resolve like imports");
    }

    #[test]
    fn extendee_and_extension_type_must_be_imported() {
        let extendable = FileDescriptorProto {
            name: Some("base.proto".into()),
            package: Some("base".into()),
            syntax: Some("proto2".into()),
            message_type: vec![DescriptorProto {
                name: Some("Ext".into()),
                extension_range: vec![
                    buffa_descriptor::generated::descriptor::descriptor_proto::ExtensionRange {
                        start: Some(100),
                        end: Some(200),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        let extender = |deps: &[&str], value_type: &str| FileDescriptorProto {
            name: Some("extender.proto".into()),
            package: Some("extender".into()),
            syntax: Some("proto2".into()),
            dependency: deps.iter().map(|d| (*d).to_string()).collect(),
            extension: vec![FieldDescriptorProto {
                extendee: Some(".base.Ext".into()),
                ..msg_field("payload", 100, value_type)
            }],
            ..Default::default()
        };

        // Extendee not imported.
        let err = DescriptorPool::new(set(vec![
            extendable.clone(),
            leaf("a"),
            extender(&["a.proto"], ".a.Thing"),
        ]))
        .unwrap_err();
        assert_not_imported(&err, "extender.proto", ".base.Ext", "base.proto");

        // Extendee imported, value type not.
        let err = DescriptorPool::new(set(vec![
            extendable.clone(),
            leaf("a"),
            extender(&["base.proto"], ".a.Thing"),
        ]))
        .unwrap_err();
        assert_not_imported(&err, "extender.proto", ".a.Thing", "a.proto");

        // Both imported.
        DescriptorPool::new(set(vec![
            extendable,
            leaf("a"),
            extender(&["base.proto", "a.proto"], ".a.Thing"),
        ]))
        .expect("extension links when extendee and value type are imported");
    }

    #[test]
    fn method_types_must_be_imported() {
        let svc = |deps: &[&str]| FileDescriptorProto {
            name: Some("svc.proto".into()),
            package: Some("svc".into()),
            syntax: Some("proto3".into()),
            dependency: deps.iter().map(|d| (*d).to_string()).collect(),
            service: vec![ServiceDescriptorProto {
                name: Some("S".into()),
                method: vec![MethodDescriptorProto {
                    name: Some("Call".into()),
                    input_type: Some(".a.Thing".into()),
                    output_type: Some(".a.Thing".into()),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let err = DescriptorPool::new(set(vec![leaf("a"), svc(&[])])).unwrap_err();
        assert!(
            matches!(&err, PoolError::TypeNotImported { field, .. } if field == "svc.S.Call"),
            "unexpected error: {err}"
        );
        DescriptorPool::new(set(vec![leaf("a"), svc(&["a.proto"])]))
            .expect("method types link when imported");
    }

    #[test]
    fn map_value_type_must_be_imported() {
        let entry = DescriptorProto {
            name: Some("ByIdEntry".into()),
            field: vec![
                FieldDescriptorProto {
                    name: Some("key".into()),
                    number: Some(1),
                    label: Some(Label::LABEL_OPTIONAL),
                    r#type: Some(Type::TYPE_INT32),
                    ..Default::default()
                },
                msg_field("value", 2, ".a.Thing"),
            ],
            options: buffa::MessageField::some(
                buffa_descriptor::generated::descriptor::MessageOptions {
                    map_entry: Some(true),
                    ..Default::default()
                },
            ),
            ..Default::default()
        };
        let holder = |deps: &[&str]| FileDescriptorProto {
            name: Some("m.proto".into()),
            package: Some("m".into()),
            syntax: Some("proto3".into()),
            dependency: deps.iter().map(|d| (*d).to_string()).collect(),
            message_type: vec![DescriptorProto {
                name: Some("Holder".into()),
                field: vec![FieldDescriptorProto {
                    label: Some(Label::LABEL_REPEATED),
                    ..msg_field("by_id", 1, ".m.Holder.ByIdEntry")
                }],
                nested_type: vec![entry.clone()],
                ..Default::default()
            }],
            ..Default::default()
        };
        let err = DescriptorPool::new(set(vec![leaf("a"), holder(&[])])).unwrap_err();
        assert_not_imported(&err, "m.proto", ".a.Thing", "a.proto");
        DescriptorPool::new(set(vec![leaf("a"), holder(&["a.proto"])]))
            .expect("map value type links when imported");
    }

    #[test]
    fn later_set_may_import_files_from_an_earlier_set() {
        let mut pool = DescriptorPool::new(set(vec![leaf("a")])).unwrap();
        pool.add_file_descriptor_set(set(vec![referrer("b", &["a.proto"], &[], ".a.Thing")]))
            .expect("import of an already-pooled file resolves");
        assert!(pool.message_by_name("b.Holder").is_some());

        // And visibility is still enforced across the boundary.
        let err = pool
            .add_file_descriptor_set(set(vec![referrer("c", &[], &[], ".a.Thing")]))
            .unwrap_err();
        assert_not_imported(&err, "c.proto", ".a.Thing", "a.proto");
        assert!(
            pool.file_by_name("c.proto").is_none(),
            "rejected set left the pool unchanged"
        );
        assert!(pool.message_by_name("c.Holder").is_none());
    }

    #[test]
    fn public_reexport_through_an_earlier_set_is_visible() {
        // Set 1: a, and b which `import public` a. Set 2: c imports b, uses a.
        let b = FileDescriptorProto {
            name: Some("b.proto".into()),
            package: Some("b".into()),
            dependency: vec!["a.proto".into()],
            public_dependency: vec![0],
            ..Default::default()
        };
        let mut pool = DescriptorPool::new(set(vec![leaf("a"), b])).unwrap();
        pool.add_file_descriptor_set(set(vec![referrer("c", &["b.proto"], &[], ".a.Thing")]))
            .expect("public re-export recorded in an earlier set is honoured");
    }

    #[test]
    fn public_reexport_of_a_file_from_a_later_set_is_visible() {
        // b `import public`s a, and is added before it.
        let b = FileDescriptorProto {
            name: Some("b.proto".into()),
            dependency: vec!["a.proto".into()],
            public_dependency: vec![0],
            ..Default::default()
        };
        let mut pool = DescriptorPool::new(set(vec![b])).unwrap();
        pool.add_file_descriptor_set(set(vec![
            leaf("a"),
            referrer("c", &["b.proto"], &[], ".a.Thing"),
        ]))
        .expect("a re-exported file may arrive after the file that re-exports it");
    }

    #[test]
    fn a_long_chain_of_public_imports_links_in_linear_time() {
        let file = |i: usize| FileDescriptorProto {
            name: Some(i.to_string()),
            dependency: vec![(i + 1).to_string()],
            public_dependency: vec![0],
            ..Default::default()
        };
        let start = std::time::Instant::now();
        DescriptorPool::new(set((0..20_000).map(file).collect())).unwrap();
        // Under a second, or minutes if each file walks the chain.
        assert!(start.elapsed() < std::time::Duration::from_secs(10));
    }

    #[test]
    fn absent_dependency_is_tolerated_by_default_and_rejected_when_required() {
        // `b` lists an import that is nowhere in the set, but references
        // nothing from it (the option-only-import shape).
        let b = FileDescriptorProto {
            dependency: vec!["a.proto".into(), "google/api/annotations.proto".into()],
            ..referrer("b", &[], &[], ".a.Thing")
        };
        DescriptorPool::new(set(vec![leaf("a"), b.clone()]))
            .expect("an absent, unreferenced import is tolerated by default");

        // A reference *into* the absent file is still an unresolved name, not
        // a visibility error: the file's symbols were never registered.
        let dangling = FileDescriptorProto {
            dependency: vec!["absent.proto".into()],
            ..referrer("d", &[], &[], ".absent.Thing")
        };
        let err = DescriptorPool::new(set(vec![dangling])).unwrap_err();
        assert!(
            matches!(&err, PoolError::UnresolvedTypeName { type_name, .. } if type_name == ".absent.Thing"),
            "unexpected error: {err}"
        );

        let mut strict =
            DescriptorPool::with_link_options(LinkOptions::new().with_required_dependencies(true));
        let err = strict
            .add_file_descriptor_set(set(vec![leaf("a"), b]))
            .unwrap_err();
        assert!(
            matches!(
                &err,
                PoolError::DependencyNotFound { file, dependency }
                    if file == "b.proto" && dependency == "google/api/annotations.proto"
            ),
            "unexpected error: {err}"
        );
        assert_eq!(
            err.to_string(),
            "file b.proto imports google/api/annotations.proto, which is not in the pool"
        );
        assert!(
            strict.file_by_name("a.proto").is_none(),
            "rejected set left the pool unchanged"
        );

        // A missing *weak* dependency is exempt, as under protoc.
        let weak_only = FileDescriptorProto {
            dependency: vec!["a.proto".into(), "gone.proto".into()],
            weak_dependency: vec![1],
            ..referrer("w", &[], &[], ".a.Thing")
        };
        strict
            .add_file_descriptor_set(set(vec![leaf("a"), weak_only]))
            .expect("a missing weak dependency is tolerated even when dependencies are required");
    }

    #[test]
    fn decode_with_link_options_applies_them() {
        use buffa::Message as _;
        let bytes = set(vec![leaf("a"), referrer("b", &[], &[], ".a.Thing")]).encode_to_vec();
        assert!(matches!(
            DescriptorPool::decode(&bytes),
            Err(PoolError::TypeNotImported { .. })
        ));
        let pool = DescriptorPool::decode_with_link_options(
            &bytes,
            &buffa::DecodeOptions::new(),
            LinkOptions::new().with_import_visibility(false),
        )
        .expect("flat resolution when visibility is off");
        assert!(!pool.link_options().import_visibility());
        assert!(pool.message_by_name("b.Holder").is_some());
    }

    #[test]
    fn enum_reference_follows_the_same_rule() {
        use buffa_descriptor::generated::descriptor::{
            EnumDescriptorProto, EnumValueDescriptorProto,
        };
        let enums = FileDescriptorProto {
            name: Some("e.proto".into()),
            package: Some("e".into()),
            syntax: Some("proto3".into()),
            enum_type: vec![EnumDescriptorProto {
                name: Some("Colour".into()),
                value: vec![EnumValueDescriptorProto {
                    name: Some("COLOUR_UNSPECIFIED".into()),
                    number: Some(0),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let user = |deps: &[&str]| FileDescriptorProto {
            name: Some("u.proto".into()),
            package: Some("u".into()),
            syntax: Some("proto3".into()),
            dependency: deps.iter().map(|d| (*d).to_string()).collect(),
            message_type: vec![DescriptorProto {
                name: Some("Paint".into()),
                field: vec![FieldDescriptorProto {
                    r#type: Some(Type::TYPE_ENUM),
                    ..msg_field("colour", 1, ".e.Colour")
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let err = DescriptorPool::new(set(vec![enums.clone(), user(&[])])).unwrap_err();
        assert_not_imported(&err, "u.proto", ".e.Colour", "e.proto");
        DescriptorPool::new(set(vec![enums, user(&["e.proto"])]))
            .expect("enum reference links when imported");
    }

    #[test]
    fn duplicate_file_names_in_one_set_are_rejected() {
        let mut pool = DescriptorPool::new(set(vec![leaf("z")])).unwrap();
        let err = pool
            .add_file_descriptor_set(set(vec![leaf("a"), leaf("a")]))
            .unwrap_err();
        assert!(
            matches!(&err, PoolError::DuplicateFileName { file } if file == "a.proto"),
            "unexpected error: {err}"
        );
        assert_eq!(
            err.to_string(),
            "file a.proto appears more than once in the set"
        );
        assert!(pool.file_by_name("a.proto").is_none());
        // A name already in the pool is an idempotent re-add, not a duplicate.
        pool.add_file_descriptor_set(set(vec![leaf("z"), leaf("z")]))
            .expect("re-adding a pooled file is a no-op");
    }

    #[test]
    fn enforcement_can_be_switched_off() {
        let mut pool =
            DescriptorPool::with_link_options(LinkOptions::new().with_import_visibility(false));
        assert!(!pool.link_options().import_visibility());
        pool.add_file_descriptor_set(set(vec![leaf("a"), referrer("b", &[], &[], ".a.Thing")]))
            .expect("flat resolution when visibility is not enforced");
        assert!(pool.message_by_name("b.Holder").is_some());
    }

    #[test]
    fn defaults_enforce_visibility_and_tolerate_absent_imports() {
        let opts = LinkOptions::default();
        assert!(opts.import_visibility());
        assert!(!opts.required_dependencies());
        assert_eq!(
            DescriptorPool::new(set(vec![])).unwrap().link_options(),
            opts
        );
    }

    #[test]
    fn protoc_output_links_under_the_defaults() {
        // The checked-in `reflect_test.fds` is real `protoc --include_imports`
        // output spanning several files with cross-file references
        // (extensions of messages in another file, WKT imports).
        DescriptorPool::decode(super::FDS_BYTES)
            .expect("protoc output satisfies import visibility");
    }
}

/// `MessageIndex::index` is the descriptor's position in `pool.messages()`,
/// for every message in a real `protoc`-built pool.
#[test]
fn message_index_ordinals_match_slice_positions() {
    let pool = pool();
    assert!(
        pool.messages().len() > 1,
        "fixture should link several messages"
    );

    for (position, desc) in pool.messages().iter().enumerate() {
        let idx = pool
            .message_index(desc.full_name())
            .expect("every linked message resolves by its own full name");
        assert_eq!(idx.index(), position, "message {}", desc.full_name());
    }
}

/// `EnumIndex::index` is the descriptor's position in `pool.enums()`.
#[test]
fn enum_index_ordinals_match_slice_positions() {
    let pool = pool();
    assert!(
        !pool.enums().is_empty(),
        "fixture should link at least one enum"
    );

    for (position, desc) in pool.enums().iter().enumerate() {
        let idx = pool
            .enum_index(desc.full_name())
            .expect("every linked enum resolves by its own full name");
        assert_eq!(idx.index(), position, "enum {}", desc.full_name());
    }
}

/// `ExtensionIndex::index` is the descriptor's position in
/// `pool.extensions()`.
#[test]
fn extension_index_ordinals_match_slice_positions() {
    let pool = pool();
    assert!(
        !pool.extensions().is_empty(),
        "fixture should link at least one extension"
    );

    for (position, desc) in pool.extensions().iter().enumerate() {
        let idx = pool
            .extension_index(desc.full_name())
            .expect("every linked extension resolves by its own registration name");
        assert_eq!(idx.index(), position, "extension {}", desc.full_name());
    }
}

mod messageset_extensions {
    use super::assert_set_rejected_without_mutating_pool;
    use buffa::Message;
    use buffa_descriptor::generated::descriptor::descriptor_proto::ExtensionRange;
    use buffa_descriptor::generated::descriptor::feature_set::MessageEncoding;
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::{Label, Type};
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, Edition, EnumDescriptorProto, EnumValueDescriptorProto, FeatureSet,
        FieldDescriptorProto, FieldOptions, FileDescriptorProto, FileDescriptorSet, FileOptions,
        MessageOptions,
    };
    use buffa_descriptor::{DescriptorPool, PoolError};

    fn descriptor(
        ty: Type,
        label: Option<Label>,
        nested: bool,
        messageset: Option<bool>,
    ) -> FileDescriptorSet {
        let extension = FieldDescriptorProto {
            name: Some("item".into()),
            number: Some(100),
            extendee: Some(".messageset.test.Set".into()),
            label,
            r#type: Some(ty),
            type_name: match ty {
                Type::TYPE_MESSAGE | Type::TYPE_GROUP => Some(".messageset.test.Payload".into()),
                Type::TYPE_ENUM => Some(".messageset.test.Kind".into()),
                _ => None,
            },
            ..Default::default()
        };
        let mut file = FileDescriptorProto {
            name: Some("messageset-extension.proto".into()),
            package: Some("messageset.test".into()),
            syntax: Some("proto2".into()),
            message_type: vec![
                DescriptorProto {
                    name: Some("Set".into()),
                    extension_range: vec![ExtensionRange {
                        start: Some(100),
                        end: Some(200),
                        ..Default::default()
                    }],
                    options: MessageOptions {
                        message_set_wire_format: messageset,
                        ..Default::default()
                    }
                    .into(),
                    ..Default::default()
                },
                DescriptorProto {
                    name: Some("Payload".into()),
                    ..Default::default()
                },
            ],
            enum_type: vec![EnumDescriptorProto {
                name: Some("Kind".into()),
                value: vec![EnumValueDescriptorProto {
                    name: Some("ZERO".into()),
                    number: Some(0),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        if nested {
            file.message_type.push(DescriptorProto {
                name: Some("Scope".into()),
                extension: vec![extension],
                ..Default::default()
            });
        } else {
            file.extension.push(extension);
        }
        FileDescriptorSet {
            file: vec![file],
            ..Default::default()
        }
    }

    #[test]
    fn invalid_messageset_extensions_are_rejected_without_mutating_pool() {
        for ty in [
            Type::TYPE_DOUBLE,
            Type::TYPE_FLOAT,
            Type::TYPE_INT64,
            Type::TYPE_UINT64,
            Type::TYPE_INT32,
            Type::TYPE_FIXED64,
            Type::TYPE_FIXED32,
            Type::TYPE_BOOL,
            Type::TYPE_STRING,
            Type::TYPE_GROUP,
            Type::TYPE_MESSAGE,
            Type::TYPE_BYTES,
            Type::TYPE_UINT32,
            Type::TYPE_ENUM,
            Type::TYPE_SFIXED32,
            Type::TYPE_SFIXED64,
            Type::TYPE_SINT32,
            Type::TYPE_SINT64,
        ] {
            for label in [Some(Label::LABEL_OPTIONAL), Some(Label::LABEL_REPEATED)] {
                if ty == Type::TYPE_MESSAGE && label == Some(Label::LABEL_OPTIONAL) {
                    continue;
                }
                for nested in [false, true] {
                    let set = descriptor(ty, label, nested, Some(true));
                    assert!(
                        DescriptorPool::decode(&set.encode_to_vec()).is_err(),
                        "accepted {ty:?} {label:?}"
                    );
                    let name = if nested {
                        "messageset.test.Scope.item"
                    } else {
                        "messageset.test.item"
                    };
                    assert_set_rejected_without_mutating_pool(
                        "messageset-extension.proto",
                        name,
                        set,
                        |err| {
                            assert!(
                                matches!(err, PoolError::InvalidMessageSetExtension { field } if field == name),
                                "{err}"
                            );
                            assert_eq!(
                                err.to_string(),
                                format!("MessageSet extension {name} must be an optional, length-prefixed message")
                            );
                        },
                    );
                }
            }
        }
    }

    #[test]
    fn optional_messageset_extensions_and_normal_extensions_remain_valid() {
        for nested in [false, true] {
            for label in [None, Some(Label::LABEL_OPTIONAL)] {
                let mut set = descriptor(Type::TYPE_MESSAGE, label, nested, Some(true));
                if label.is_none() {
                    let file = &mut set.file[0];
                    let extension = if nested {
                        &mut file.message_type[2].extension[0]
                    } else {
                        &mut file.extension[0]
                    };
                    extension.r#type = None;
                }
                assert_eq!(
                    DescriptorPool::new(set.clone()).unwrap().extensions().len(),
                    1
                );
                assert_eq!(
                    DescriptorPool::decode(&set.encode_to_vec())
                        .unwrap()
                        .extensions()
                        .len(),
                    1
                );
            }
            for messageset in [None, Some(false)] {
                for ty in [
                    Type::TYPE_INT32,
                    Type::TYPE_GROUP,
                    Type::TYPE_MESSAGE,
                    Type::TYPE_ENUM,
                ] {
                    for label in [Some(Label::LABEL_OPTIONAL), Some(Label::LABEL_REPEATED)] {
                        assert!(
                            DescriptorPool::new(descriptor(ty, label, nested, messageset)).is_ok()
                        );
                    }
                }
            }
        }
    }

    /// The MessageSet fixture as an edition 2023 file whose optional message
    /// extension gets `features.message_encoding` from the extension itself
    /// or from the file. The declared type stays `TYPE_MESSAGE`.
    fn editions_descriptor(
        nested: bool,
        on_extension: bool,
        encoding: MessageEncoding,
    ) -> FileDescriptorSet {
        let mut set = descriptor(
            Type::TYPE_MESSAGE,
            Some(Label::LABEL_OPTIONAL),
            nested,
            Some(true),
        );
        let file = &mut set.file[0];
        file.syntax = Some("editions".into());
        file.edition = Some(Edition::EDITION_2023);
        let features = buffa::MessageField::some(FeatureSet {
            message_encoding: Some(encoding),
            ..Default::default()
        });
        if on_extension {
            let extension = if nested {
                &mut file.message_type[2].extension[0]
            } else {
                &mut file.extension[0]
            };
            extension.options = FieldOptions {
                features,
                ..Default::default()
            }
            .into();
        } else {
            file.options = FileOptions {
                features,
                ..Default::default()
            }
            .into();
        }
        set
    }

    #[test]
    fn delimited_editions_messageset_extensions_are_rejected() {
        for nested in [false, true] {
            let name = if nested {
                "messageset.test.Scope.item"
            } else {
                "messageset.test.item"
            };
            for on_extension in [false, true] {
                assert_set_rejected_without_mutating_pool(
                    "messageset-extension.proto",
                    name,
                    editions_descriptor(nested, on_extension, MessageEncoding::DELIMITED),
                    |err| {
                        assert!(
                            matches!(err, PoolError::InvalidMessageSetExtension { field } if field == name),
                            "nested={nested} on_extension={on_extension}: {err}"
                        );
                    },
                );
                let pool = DescriptorPool::new(editions_descriptor(
                    nested,
                    on_extension,
                    MessageEncoding::LENGTH_PREFIXED,
                ))
                .unwrap();
                assert_eq!(pool.extensions().len(), 1);
            }
        }
    }
}

/// `ServiceIndex::index` is the descriptor's position in `pool.services()`.
#[test]
fn service_index_ordinals_match_slice_positions() {
    use buffa_descriptor::generated::descriptor::{
        FileDescriptorProto, FileDescriptorSet, ServiceDescriptorProto,
    };

    let mut pool = DescriptorPool::decode(FDS_BYTES).expect("pool builds from protoc FDS");
    let first = pool
        .service_index("reflect.test.Demo")
        .expect("fixture service is registered");
    let first_count = pool.services().len();

    pool.add_file_descriptor_set(FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("ordinal-service-append.proto".into()),
            package: Some("ordinal.append".into()),
            syntax: Some("proto3".into()),
            service: vec![ServiceDescriptorProto {
                name: Some("Later".into()),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    })
    .expect("an empty service links");

    assert_eq!(pool.services().len(), first_count + 1);
    assert_eq!(
        pool.service(first).full_name(),
        "reflect.test.Demo",
        "adding a file preserves existing service ordinals"
    );

    for (position, desc) in pool.services().iter().enumerate() {
        let idx = pool
            .service_index(desc.full_name())
            .expect("every linked service resolves by its own full name");
        assert_eq!(idx.index(), position, "service {}", desc.full_name());
    }
}

/// The ordinals are dense over `0..len`, which is what lets a caller size a
/// side table once and index it directly instead of hashing or binary
/// searching.
#[test]
fn message_ordinals_are_dense_so_a_side_table_can_be_indexed_directly() {
    let pool = pool();

    let mut table = vec![None; pool.messages().len()];
    for desc in pool.messages() {
        let idx = pool.message_index(desc.full_name()).expect("resolves");
        table[idx.index()] = Some(desc.full_name());
    }

    assert!(
        table.iter().all(Option::is_some),
        "every slot filled means the ordinals cover 0..len with no gaps"
    );
}

/// Adding a file only appends: every existing ordinal is unchanged and the
/// new message takes the next one, so a side table sized earlier has only to
/// grow.
#[test]
fn index_ordinals_survive_adding_a_file() {
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let mut pool = DescriptorPool::decode(FDS_BYTES).expect("pool builds from protoc FDS");
    let before: Vec<(String, usize)> = pool
        .messages()
        .iter()
        .map(|desc| {
            let idx = pool.message_index(desc.full_name()).expect("resolves");
            (desc.full_name().to_string(), idx.index())
        })
        .collect();

    pool.add_file_descriptor_set(FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("ordinal-append.proto".into()),
            package: Some("ordinal.append".into()),
            syntax: Some("proto3".into()),
            message_type: vec![DescriptorProto {
                name: Some("Late".into()),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    })
    .expect("a message-only file links");

    for (name, ordinal) in &before {
        let idx = pool.message_index(name).expect("still resolves");
        assert_eq!(idx.index(), *ordinal, "message {name}");
    }
    let late = pool.message_index("ordinal.append.Late").expect("added");
    assert_eq!(late.index(), before.len());
    assert_eq!(pool.messages().len(), before.len() + 1);
}

#[test]
fn empty_oneofs_are_rejected_transactionally() {
    use buffa_descriptor::generated::descriptor::{DescriptorProto, OneofDescriptorProto};

    assert_rejected_without_mutating_pool(
        "empty-oneof.proto",
        "invalid.test.EmptyOneof",
        DescriptorProto {
            name: Some("EmptyOneof".into()),
            oneof_decl: vec![OneofDescriptorProto {
                name: Some("choice".into()),
                ..Default::default()
            }],
            ..Default::default()
        },
        |err| {
            assert!(matches!(
                err,
                PoolError::EmptyOneof { oneof }
                    if oneof == "invalid.test.EmptyOneof.choice"
            ));
            assert_eq!(
                err.to_string(),
                "oneof invalid.test.EmptyOneof.choice has no fields"
            );
        },
    );
}

#[test]
fn nonconsecutive_oneof_fields_are_rejected_transactionally() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, Edition, FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet,
        OneofDescriptorProto,
    };

    for (syntax, edition) in [
        ("proto2", None),
        ("proto3", None),
        ("editions", Some(Edition::EDITION_2023)),
    ] {
        for separator_oneof in [None, Some(1)] {
            for nested in [false, true] {
                let mut message = DescriptorProto {
                    name: Some("Split".into()),
                    field: [Some(0), separator_oneof, Some(0)]
                        .into_iter()
                        .enumerate()
                        .map(|(i, oneof_index)| FieldDescriptorProto {
                            oneof_index,
                            ..scalar_field(&format!("field_{i}"), i as i32 + 1, Type::TYPE_INT32)
                        })
                        .collect(),
                    oneof_decl: vec![OneofDescriptorProto {
                        name: Some("choice".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                };
                if separator_oneof.is_some() {
                    message.oneof_decl.push(OneofDescriptorProto {
                        name: Some("other".into()),
                        ..Default::default()
                    });
                }
                let name = if nested {
                    "invalid.test.Outer.Split"
                } else {
                    "invalid.test.Split"
                };
                if nested {
                    message = DescriptorProto {
                        name: Some("Outer".into()),
                        nested_type: vec![message],
                        ..Default::default()
                    };
                }
                let set = FileDescriptorSet {
                    file: vec![FileDescriptorProto {
                        name: Some("split-oneof.proto".into()),
                        package: Some("invalid.test".into()),
                        syntax: Some(syntax.into()),
                        edition,
                        message_type: vec![message],
                        ..Default::default()
                    }],
                    ..Default::default()
                };
                assert!(matches!(DescriptorPool::new(set.clone()),
                    Err(PoolError::NonconsecutiveOneofFields { oneof })
                        if oneof == format!("{name}.choice")));
                assert_set_rejected_without_mutating_pool("split-oneof.proto", name, set, |err| {
                    assert!(matches!(err, PoolError::NonconsecutiveOneofFields { oneof }
                            if oneof == &format!("{name}.choice")));
                    assert_eq!(
                        err.to_string(),
                            format!("oneof {name}.choice has member fields that are not declared consecutively")
                    );
                });
            }
        }
    }
}

#[test]
fn consecutive_oneof_fields_allow_unsorted_field_numbers() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FieldDescriptorProto, OneofDescriptorProto,
    };

    let message = DescriptorProto {
        name: Some("Consecutive".into()),
        field: [
            (None, 10),
            (Some(0), 7),
            (Some(0), 2),
            (Some(1), 4),
            (None, 1),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (oneof_index, number))| FieldDescriptorProto {
            oneof_index,
            ..scalar_field(&format!("field_{i}"), number, Type::TYPE_INT32)
        })
        .collect(),
        oneof_decl: ["choice", "single"]
            .into_iter()
            .map(|name| OneofDescriptorProto {
                name: Some(name.into()),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    let set = buffa_descriptor::generated::descriptor::FileDescriptorSet {
        file: vec![
            buffa_descriptor::generated::descriptor::FileDescriptorProto {
                name: Some("consecutive.proto".into()),
                syntax: Some("proto3".into()),
                message_type: vec![message],
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    DescriptorPool::new(set).expect("contiguity depends on declaration order, not field numbers");
}

#[test]
fn empty_oneof_validation_covers_syntax_nesting_and_declaration_order() {
    use buffa::Message;
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, Edition, FileDescriptorProto, FileDescriptorSet, OneofDescriptorProto,
    };

    for (syntax, edition) in [
        (None, None),
        (Some("proto2"), None),
        (Some("proto3"), None),
        (Some("editions"), Some(Edition::EDITION_2023)),
        (Some("editions"), Some(Edition::EDITION_2024)),
    ] {
        for nested in [false, true] {
            for empty_index in 0..3 {
                let field = |name: &str, number: i32, oneof_index: i32| {
                    buffa_descriptor::generated::descriptor::FieldDescriptorProto {
                        oneof_index: Some(oneof_index),
                        ..scalar_field(name, number, Type::TYPE_INT32)
                    }
                };
                let mut message = DescriptorProto {
                    name: Some("EmptyOneof".into()),
                    field: vec![scalar_field("ordinary", 1, Type::TYPE_STRING)],
                    oneof_decl: vec![],
                    ..Default::default()
                };
                for index in 0..3 {
                    let name = if index == empty_index {
                        "empty".to_owned()
                    } else {
                        format!("choice_{index}")
                    };
                    message.oneof_decl.push(OneofDescriptorProto {
                        name: Some(name),
                        ..Default::default()
                    });
                    if index != empty_index {
                        message
                            .field
                            .push(field(&format!("value_{index}"), index + 2, index));
                    }
                }
                let message_name = if nested {
                    "invalid.test.Outer.EmptyOneof"
                } else {
                    "invalid.test.EmptyOneof"
                };
                if nested {
                    message = DescriptorProto {
                        name: Some("Outer".into()),
                        nested_type: vec![message],
                        ..Default::default()
                    };
                }
                let set = FileDescriptorSet {
                    file: vec![FileDescriptorProto {
                        name: Some("empty-oneof-syntax.proto".into()),
                        package: Some("invalid.test".into()),
                        syntax: syntax.map(Into::into),
                        edition,
                        message_type: vec![message],
                        ..Default::default()
                    }],
                    ..Default::default()
                };
                let expected_oneof = format!("{message_name}.empty");
                for err in [
                    DescriptorPool::new(set.clone()).unwrap_err(),
                    DescriptorPool::decode(&set.encode_to_vec()).unwrap_err(),
                ] {
                    assert!(
                        matches!(err, PoolError::EmptyOneof { ref oneof }
                            if oneof == &expected_oneof),
                        "syntax {syntax:?}, nested {nested}, index {empty_index}: {err}"
                    );
                }
                assert_set_rejected_without_mutating_pool(
                    "empty-oneof-syntax.proto",
                    message_name,
                    set.clone(),
                    |err| {
                        assert!(
                            matches!(err, PoolError::EmptyOneof { oneof }
                                if oneof == &format!("{message_name}.empty")),
                            "syntax {syntax:?}, nested {nested}, index {empty_index}: {err}"
                        );
                    },
                );

                let mut valid_set = set;
                let message = &mut valid_set.file[0].message_type[0];
                let message = if nested {
                    &mut message.nested_type[0]
                } else {
                    message
                };
                message.oneof_decl.remove(empty_index as usize);
                for field in &mut message.field {
                    if let Some(index) = &mut field.oneof_index {
                        if *index > empty_index {
                            *index -= 1;
                        }
                    }
                }
                let valid_pool = DescriptorPool::new(valid_set).unwrap();
                let message = valid_pool.message_by_name(message_name).unwrap();
                assert_eq!(message.oneofs().len(), 2);
                assert!(message
                    .oneofs()
                    .iter()
                    .all(|oneof| oneof.field_indices().len() == 1));
            }
        }
    }
}

#[test]
fn empty_oneof_rejection_allows_retry_with_a_member() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::Type;
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet,
        OneofDescriptorProto,
    };

    let mut set = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("retry-oneof.proto".into()),
            syntax: Some("proto3".into()),
            message_type: vec![DescriptorProto {
                name: Some("Retry".into()),
                oneof_decl: vec![OneofDescriptorProto {
                    name: Some("choice".into()),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut p = DescriptorPool::decode(FDS_BYTES).unwrap();
    assert!(matches!(
        p.add_file_descriptor_set(set.clone()),
        Err(PoolError::EmptyOneof { oneof }) if oneof == "Retry.choice"
    ));
    set.file[0].message_type[0]
        .field
        .push(FieldDescriptorProto {
            oneof_index: Some(0),
            ..scalar_field("value", 1, Type::TYPE_INT32)
        });
    p.add_file_descriptor_set(set).unwrap();
    let message = p.message_by_name("Retry").unwrap();
    assert_eq!(message.oneofs()[0].field_indices(), [0]);
    assert_eq!(message.field(1).unwrap().oneof_index(), Some(0));
}

mod message_field_defaults {
    use super::*;
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::{Label, Type};
    use buffa_descriptor::generated::descriptor::{
        descriptor_proto::ExtensionRange, DescriptorProto, Edition, EnumDescriptorProto,
        FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet, OneofDescriptorProto,
    };

    fn file(syntax: Option<&str>, edition: Option<Edition>) -> FileDescriptorProto {
        FileDescriptorProto {
            name: Some("message-default.proto".into()),
            package: Some("invalid.test".into()),
            syntax: syntax.map(str::to_owned),
            edition,
            message_type: vec![DescriptorProto {
                name: Some("Defaults".into()),
                field: vec![FieldDescriptorProto {
                    type_name: Some(".invalid.test.Defaults.Payload".into()),
                    ..scalar_field("payload", 1, Type::TYPE_MESSAGE)
                }],
                nested_type: vec![DescriptorProto {
                    name: Some("Payload".into()),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn syntaxes() -> [(Option<&'static str>, Option<Edition>); 5] {
        [
            (None, None),
            (Some("proto2"), None),
            (Some("proto3"), None),
            (Some("editions"), Some(Edition::EDITION_2023)),
            (Some("editions"), Some(Edition::EDITION_2024)),
        ]
    }

    fn extension_file(nested: bool, mut extension: FieldDescriptorProto) -> FileDescriptorProto {
        let mut file = file(Some("proto2"), None);
        let message = &mut file.message_type[0];
        message.field.clear();
        message.extension_range = vec![ExtensionRange {
            start: Some(100),
            end: Some(101),
            ..Default::default()
        }];
        extension.extendee = Some(".invalid.test.Defaults".into());
        if nested {
            message.extension.push(extension);
        } else {
            file.extension.push(extension);
        }
        file
    }

    fn assert_default_error(err: &PoolError, expected_field: &str) {
        assert!(
            matches!(err, PoolError::MessageFieldWithDefault { field } if field == expected_field),
            "unexpected error: {err}"
        );
        assert_eq!(
            err.to_string(),
            format!("message field {expected_field} declares a default value")
        );
    }

    #[test]
    fn message_defaults_are_rejected_transactionally() {
        for (syntax, edition) in syntaxes() {
            for ty in [Some(Type::TYPE_MESSAGE), None] {
                for default in ["", "payload"] {
                    let mut file = file(syntax, edition);
                    let field = &mut file.message_type[0].field[0];
                    field.r#type = ty;
                    field.default_value = Some(default.into());
                    assert_set_rejected_without_mutating_pool(
                        "message-default.proto",
                        "invalid.test.Defaults",
                        FileDescriptorSet {
                            file: vec![file],
                            ..Default::default()
                        },
                        |err| assert_default_error(err, "invalid.test.Defaults.payload"),
                    );
                }
            }
        }
    }

    #[test]
    fn group_defaults_are_rejected() {
        for default in ["", "payload"] {
            let mut file = file(Some("proto2"), None);
            file.message_type[0].field[0].r#type = Some(Type::TYPE_GROUP);
            file.message_type[0].field[0].default_value = Some(default.into());
            let err = DescriptorPool::new(FileDescriptorSet {
                file: vec![file],
                ..Default::default()
            })
            .unwrap_err();
            assert_default_error(&err, "invalid.test.Defaults.payload");
        }
    }

    #[test]
    fn message_extension_defaults_are_rejected() {
        for nested in [false, true] {
            for ty in [Some(Type::TYPE_MESSAGE), Some(Type::TYPE_GROUP), None] {
                for default in ["", "payload"] {
                    let file = extension_file(
                        nested,
                        FieldDescriptorProto {
                            type_name: Some(".invalid.test.Defaults.Payload".into()),
                            r#type: ty,
                            default_value: Some(default.into()),
                            ..scalar_field("payload", 100, Type::TYPE_MESSAGE)
                        },
                    );
                    let expected_field = if nested {
                        "invalid.test.Defaults.payload"
                    } else {
                        "invalid.test.payload"
                    };
                    assert_set_rejected_without_mutating_pool(
                        "message-default.proto",
                        expected_field,
                        FileDescriptorSet {
                            file: vec![file],
                            ..Default::default()
                        },
                        |err| assert_default_error(err, expected_field),
                    );
                }
            }
        }
    }

    #[test]
    fn valid_extensions_are_accepted() {
        for nested in [false, true] {
            for ty in [Some(Type::TYPE_MESSAGE), Some(Type::TYPE_GROUP), None] {
                let pool = DescriptorPool::new(FileDescriptorSet {
                    file: vec![extension_file(
                        nested,
                        FieldDescriptorProto {
                            r#type: ty,
                            type_name: Some(".invalid.test.Defaults.Payload".into()),
                            ..scalar_field("payload", 100, Type::TYPE_MESSAGE)
                        },
                    )],
                    ..Default::default()
                })
                .unwrap();
                let expected_field = if nested {
                    "invalid.test.Defaults.payload"
                } else {
                    "invalid.test.payload"
                };
                assert!(pool.extension_by_name(expected_field).is_some());
            }
            let pool = DescriptorPool::new(FileDescriptorSet {
                file: vec![extension_file(
                    nested,
                    FieldDescriptorProto {
                        default_value: Some("".into()),
                        ..scalar_field("payload", 100, Type::TYPE_STRING)
                    },
                )],
                ..Default::default()
            })
            .unwrap();
            let expected_field = if nested {
                "invalid.test.Defaults.payload"
            } else {
                "invalid.test.payload"
            };
            assert!(pool.extension_by_name(expected_field).is_some());
        }
    }

    #[test]
    fn oneof_message_defaults_are_rejected() {
        let mut file = file(Some("proto2"), None);
        let message = &mut file.message_type[0];
        message.oneof_decl = vec![OneofDescriptorProto {
            name: Some("choice".into()),
            ..Default::default()
        }];
        message.field[0].oneof_index = Some(0);
        message.field[0].default_value = Some("".into());
        let err = DescriptorPool::new(FileDescriptorSet {
            file: vec![file],
            ..Default::default()
        })
        .unwrap_err();
        assert_default_error(&err, "invalid.test.Defaults.payload");
    }

    #[test]
    fn decode_rejects_message_defaults() {
        use buffa::Message;

        for ty in [Some(Type::TYPE_MESSAGE), Some(Type::TYPE_GROUP), None] {
            for default in ["", "payload"] {
                let mut file = file(Some("proto2"), None);
                file.message_type[0].field[0].r#type = ty;
                file.message_type[0].field[0].default_value = Some(default.into());
                let bytes = FileDescriptorSet {
                    file: vec![file],
                    ..Default::default()
                }
                .encode_to_vec();
                let err = DescriptorPool::decode(&bytes).unwrap_err();
                assert_default_error(&err, "invalid.test.Defaults.payload");
            }
        }
    }

    #[test]
    fn message_fields_without_defaults_are_accepted() {
        for (syntax, edition) in syntaxes() {
            for ty in [Some(Type::TYPE_MESSAGE), None] {
                let mut file = file(syntax, edition);
                file.message_type[0].field[0].r#type = ty;
                let pool = DescriptorPool::new(FileDescriptorSet {
                    file: vec![file],
                    ..Default::default()
                })
                .unwrap();
                assert!(matches!(
                    pool.message_by_name("invalid.test.Defaults")
                        .unwrap()
                        .field(1)
                        .unwrap()
                        .kind(),
                    FieldKind::Singular(SingularKind::Message(_))
                ));
            }
        }
        let mut file = file(Some("proto2"), None);
        file.message_type[0].field[0].r#type = Some(Type::TYPE_GROUP);
        let pool = DescriptorPool::new(FileDescriptorSet {
            file: vec![file],
            ..Default::default()
        })
        .unwrap();
        assert!(pool
            .message_by_name("invalid.test.Defaults")
            .unwrap()
            .field(1)
            .unwrap()
            .is_delimited());
    }

    #[test]
    fn scalar_and_enum_defaults_are_accepted() {
        for oneof in [false, true] {
            for (ty, default) in [
                (Type::TYPE_INT32, "0"),
                (Type::TYPE_INT32, "7"),
                (Type::TYPE_BOOL, "false"),
                (Type::TYPE_STRING, ""),
                (Type::TYPE_STRING, "text"),
                (Type::TYPE_BYTES, ""),
                (Type::TYPE_ENUM, "CHOICE_ZERO"),
            ] {
                let mut file = file(Some("proto2"), None);
                let message = &mut file.message_type[0];
                message.enum_type = vec![EnumDescriptorProto {
                    name: Some("Choice".into()),
                    value: vec![enum_value("CHOICE_ZERO", 0)],
                    ..Default::default()
                }];
                message.field = vec![FieldDescriptorProto {
                    type_name: (ty == Type::TYPE_ENUM)
                        .then(|| ".invalid.test.Defaults.Choice".into()),
                    default_value: Some(default.into()),
                    ..scalar_field("value", 1, ty)
                }];
                if oneof {
                    message.oneof_decl = vec![OneofDescriptorProto {
                        name: Some("choice".into()),
                        ..Default::default()
                    }];
                    message.field[0].oneof_index = Some(0);
                } else {
                    message.field[0].label = Some(Label::LABEL_REQUIRED);
                }
                let pool = DescriptorPool::new(FileDescriptorSet {
                    file: vec![file],
                    ..Default::default()
                })
                .unwrap();
                assert_eq!(
                    pool.file_by_name("message-default.proto")
                        .unwrap()
                        .message_type[0]
                        .field[0]
                        .default_value
                        .as_deref(),
                    Some(default)
                );
            }
        }
    }
}

#[test]
fn messageset_declared_fields_are_rejected_transactionally() {
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FileDescriptorProto, FileDescriptorSet, MessageOptions,
    };
    for nested in [false, true] {
        let message = DescriptorProto {
            name: Some("Container".into()),
            options: MessageOptions {
                message_set_wire_format: Some(true),
                ..Default::default()
            }
            .into(),
            field: vec![scalar_field(
                "value",
                1,
                buffa_descriptor::generated::descriptor::field_descriptor_proto::Type::TYPE_INT32,
            )],
            ..Default::default()
        };
        let (message, name) = if nested {
            (
                DescriptorProto {
                    name: Some("Outer".into()),
                    nested_type: vec![message],
                    ..Default::default()
                },
                "invalid.test.Outer.Container",
            )
        } else {
            (message, "invalid.test.Container")
        };
        let set = FileDescriptorSet {
            file: vec![FileDescriptorProto {
                name: Some("messageset-fields.proto".into()),
                package: Some("invalid.test".into()),
                syntax: Some("proto2".into()),
                message_type: vec![message],
                ..Default::default()
            }],
            ..Default::default()
        };
        let bytes = buffa::Message::encode_to_vec(&set);
        for err in [
            DescriptorPool::new(set.clone()).unwrap_err(),
            DescriptorPool::decode(&bytes).unwrap_err(),
        ] {
            assert!(matches!(err, PoolError::MessageSetWithFields { message } if message == name));
        }
        assert_set_rejected_without_mutating_pool("messageset-fields.proto", name, set, |err| {
            assert!(matches!(err, PoolError::MessageSetWithFields { message } if message == name));
            assert_eq!(
                err.to_string(),
                format!(
                    "MessageSet {name} declares a field; a MessageSet can have extensions only"
                )
            );
        });
    }
}

#[test]
fn messageset_field_validation_preserves_valid_messages() {
    use buffa_descriptor::generated::descriptor::{
        descriptor_proto::ExtensionRange, field_descriptor_proto::Type, DescriptorProto,
        FileDescriptorProto, FileDescriptorSet, MessageOptions,
    };
    for option in [None, Some(false), Some(true)] {
        let set = FileDescriptorSet {
            file: vec![FileDescriptorProto {
                name: Some("messageset-valid.proto".into()),
                package: Some("valid.test".into()),
                syntax: Some("proto2".into()),
                message_type: vec![
                    DescriptorProto {
                        name: Some("Container".into()),
                        options: MessageOptions {
                            message_set_wire_format: option,
                            ..Default::default()
                        }
                        .into(),
                        field: if option == Some(true) {
                            vec![]
                        } else {
                            vec![scalar_field("value", 1, Type::TYPE_INT32)]
                        },
                        extension_range: vec![ExtensionRange {
                            start: Some(100),
                            end: Some(200),
                            ..Default::default()
                        }],
                        ..Default::default()
                    },
                    DescriptorProto {
                        name: Some("Payload".into()),
                        ..Default::default()
                    },
                ],
                extension: vec![
                    buffa_descriptor::generated::descriptor::FieldDescriptorProto {
                        extendee: Some(".valid.test.Container".into()),
                        type_name: Some(".valid.test.Payload".into()),
                        ..scalar_field("payload", 100, Type::TYPE_MESSAGE)
                    },
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        let bytes = buffa::Message::encode_to_vec(&set);
        for pool in [
            DescriptorPool::new(set).unwrap(),
            DescriptorPool::decode(&bytes).unwrap(),
        ] {
            assert_eq!(
                pool.message_by_name("valid.test.Container")
                    .unwrap()
                    .fields()
                    .len(),
                usize::from(option != Some(true))
            );
            assert_eq!(pool.extensions().len(), 1);
        }
    }
}
