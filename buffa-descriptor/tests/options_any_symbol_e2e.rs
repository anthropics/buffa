//! End-to-end tests for custom-option access, `Any` pack/unpack, and
//! symbol→file lookup, against a protoc-compiled descriptor set that
//! includes `descriptor.proto` and `any.proto`.

#![cfg(feature = "reflect")]

use std::sync::Arc;

use buffa::Message;
use buffa_descriptor::reflect::{
    AnyError, DynamicMessage, ReflectMessage, ReflectMessageMut, Value,
};
use buffa_descriptor::DescriptorPool;

const FDS_BYTES: &[u8] = include_bytes!("protos/reflect_test_options.fds");

fn pool() -> Arc<DescriptorPool> {
    Arc::new(DescriptorPool::decode(FDS_BYTES).expect("pool builds from protoc FDS"))
}

#[cfg(feature = "json")]
fn pool_with_empty() -> Arc<DescriptorPool> {
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let mut p = DescriptorPool::decode(FDS_BYTES).expect("pool builds from protoc FDS");
    p.add_file_descriptor_set(FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("google/protobuf/empty.proto".into()),
            package: Some("google.protobuf".into()),
            syntax: Some("proto3".into()),
            message_type: vec![DescriptorProto {
                name: Some("Empty".into()),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    })
    .expect("pool accepts the hand-built Empty descriptor");
    Arc::new(p)
}

#[cfg(feature = "json")]
#[test]
fn empty_wkt_unknown_fields_follow_parse_mode() {
    let p = pool_with_empty();
    let empty_idx = p.message_index("google.protobuf.Empty").unwrap();
    let input = r#"{"futureField":{"nested":[1,2]},"anotherField":true}"#;

    let err = DynamicMessage::from_json(Arc::clone(&p), empty_idx, input).unwrap_err();
    assert!(
        err.to_string()
            .contains("unknown field \"futureField\" on message google.protobuf.Empty"),
        "{err}"
    );

    let parsed = DynamicMessage::from_json_ignoring_unknown(Arc::clone(&p), empty_idx, input)
        .expect("lenient parsing must ignore unknown Empty fields");
    assert_eq!(parsed.to_json().unwrap(), "{}");
}

#[cfg(feature = "json")]
#[test]
fn empty_wkt_inside_any_unknown_fields_follow_parse_mode() {
    let p = pool_with_empty();
    let any_idx = p.message_index("google.protobuf.Any").unwrap();
    let input = r#"{
        "@type": "type.googleapis.com/google.protobuf.Empty",
        "futureField": {"nested": [1, 2]}
    }"#;

    let err = DynamicMessage::from_json(Arc::clone(&p), any_idx, input).unwrap_err();
    assert!(
        err.to_string()
            .contains("invalid JSON payload for a registered Any message"),
        "{err}"
    );

    let parsed = DynamicMessage::from_json_ignoring_unknown(Arc::clone(&p), any_idx, input)
        .expect("lenient parsing must ignore unknown fields in Any<Empty>");
    assert_eq!(
        parsed.to_json().unwrap(),
        r#"{"@type":"type.googleapis.com/google.protobuf.Empty"}"#
    );
}

#[cfg(feature = "json")]
#[test]
fn any_wkt_wrapper_unknown_fields_follow_parse_mode() {
    let p = pool();
    let any_idx = p.message_index("google.protobuf.Any").unwrap();
    // Any itself has a custom JSON representation, so wrapping one inside
    // another Any exercises the `{"@type": ..., "value": ...}` WKT path.
    let input = r#"{
        "@type": "type.googleapis.com/google.protobuf.Any",
        "value": {
            "@type": "type.googleapis.com/reflect.opt.Annotated",
            "email": "a@example.com"
        },
        "futureField": 1
    }"#;

    let err = DynamicMessage::from_json(Arc::clone(&p), any_idx, input).unwrap_err();
    let error = err.to_string();
    assert!(
        error.contains("Any with a well-known type has an unexpected field"),
        "{error}"
    );
    assert!(!error.contains("futureField"), "{error}");

    DynamicMessage::from_json_ignoring_unknown(Arc::clone(&p), any_idx, input)
        .expect("lenient parsing must ignore unknown Any wrapper fields");
}

#[cfg(feature = "json")]
#[test]
fn any_json_spreads_payload_extensions() {
    let p = pool();
    let opts_idx = p.message_index("google.protobuf.MessageOptions").unwrap();
    let audited = p.extension_by_name("reflect.opt.audited").unwrap();

    let mut opts = DynamicMessage::new(Arc::clone(&p), opts_idx);
    opts.set(audited.field(), Value::Bool(true));
    assert_eq!(opts.to_json().unwrap(), r#"{"[reflect.opt.audited]":true}"#);

    let any = opts.pack_any().expect("Any is in the pool");
    let json = any.to_json().unwrap();
    assert_eq!(
        json,
        r#"{"@type":"type.googleapis.com/google.protobuf.MessageOptions","[reflect.opt.audited]":true}"#
    );

    let any_idx = p.message_index("google.protobuf.Any").unwrap();
    let parsed = DynamicMessage::from_json(Arc::clone(&p), any_idx, &json).unwrap();
    assert_eq!(parsed.unpack_any().unwrap(), opts);
}

#[cfg(feature = "json")]
#[test]
fn any_json_accepts_a_bare_type_name_unless_strict() {
    use buffa_descriptor::DynamicMessageSeed;

    let p = pool();
    let any_idx = p.message_index("google.protobuf.Any").unwrap();
    let strict = DynamicMessageSeed::new(Arc::clone(&p), any_idx).strict_any_type_urls(true);

    let bare = r#"{"@type":"reflect.opt.Annotated"}"#;
    let nested_bare = r#"{"@type":"type.googleapis.com/google.protobuf.Any","value":{"@type":"reflect.opt.Annotated"}}"#;
    for (input, reason) in [
        (bare, "@type must contain a '/'"),
        (
            nested_bare,
            "invalid JSON value for a registered Any well-known type",
        ),
    ] {
        let parsed = DynamicMessage::from_json(Arc::clone(&p), any_idx, input)
            .unwrap_or_else(|err| panic!("{input}: {err}"));
        assert_eq!(parsed.to_json().unwrap(), input);

        let err = strict.clone().parse_json(input).unwrap_err();
        assert!(err.to_string().contains(reason), "{input}: {err}");
    }

    let parsed = DynamicMessage::from_json(Arc::clone(&p), any_idx, bare).unwrap();
    assert_eq!(
        parsed
            .unpack_any()
            .unwrap()
            .message_descriptor()
            .full_name(),
        "reflect.opt.Annotated"
    );

    // A bare name the pool does not know is an error in both modes, and a
    // type URL parses in both.
    let unknown = r#"{"@type":"no.Such"}"#;
    assert!(DynamicMessage::from_json(Arc::clone(&p), any_idx, unknown).is_err());
    assert!(strict.clone().parse_json(unknown).is_err());
    let url = r#"{"@type":"type.googleapis.com/google.protobuf.Any","value":{"@type":"x/reflect.opt.Annotated"}}"#;
    let parsed = DynamicMessage::from_json(Arc::clone(&p), any_idx, url).unwrap();
    assert_eq!(parsed.to_json().unwrap(), url);
    assert_eq!(strict.parse_json(url).unwrap(), parsed);
}

/// Read a custom option off a re-encoded options message: decode it as a
/// `DynamicMessage` of `options_type` and pull the extension's value. This
/// is the documented generic flow for reading a custom option by name when
/// the consumer has no compile-time knowledge of the option type.
fn read_custom_option(
    pool: &Arc<DescriptorPool>,
    options_bytes: &[u8],
    options_type: &str,
    ext_name: &str,
) -> Value {
    let idx = pool.message_index(options_type).unwrap();
    let dyn_opts = DynamicMessage::decode(Arc::clone(pool), idx, options_bytes).unwrap();
    let ext = pool
        .extension_by_name(ext_name)
        .expect("custom option registered");
    dyn_opts.get(ext.field()).to_owned()
}

#[test]
fn field_custom_option() {
    let p = pool();
    let annotated = p.message_by_name("reflect.opt.Annotated").unwrap();
    let email = annotated.field(1).unwrap();
    let opts = email.options().expect("field carries options");
    let val = read_custom_option(
        &p,
        &opts.encode_to_vec(),
        "google.protobuf.FieldOptions",
        "reflect.opt.pii_class",
    );
    assert_eq!(val, Value::String("email".into()));

    // A field with no custom option has no options at all.
    assert!(annotated.field(2).unwrap().options().is_none());
}

#[test]
fn message_custom_option() {
    let p = pool();
    let annotated = p.message_by_name("reflect.opt.Annotated").unwrap();
    let opts = annotated.options().expect("message carries options");
    let val = read_custom_option(
        &p,
        &opts.encode_to_vec(),
        "google.protobuf.MessageOptions",
        "reflect.opt.audited",
    );
    assert_eq!(val, Value::Bool(true));
}

#[test]
fn method_custom_option() {
    let p = pool();
    let svc = p.service_by_name("reflect.opt.AnnotatedService").unwrap();
    let method = svc.method("Do").unwrap();
    let opts = method.options().expect("method carries options");
    let val = read_custom_option(
        &p,
        &opts.encode_to_vec(),
        "google.protobuf.MethodOptions",
        "reflect.opt.http_path",
    );
    assert_eq!(val, Value::String("/v1/do".into()));
}

#[test]
fn any_pack_unpack_round_trip() {
    let p = pool();
    let annotated_md = p.message_by_name("reflect.opt.Annotated").unwrap();
    let ann_idx = p.message_index("reflect.opt.Annotated").unwrap();

    let mut ann = DynamicMessage::new(Arc::clone(&p), ann_idx);
    ann.set(annotated_md.field(2).unwrap(), Value::I32(7));

    let any = ann.pack_any().expect("Any is in the pool");
    assert_eq!(any.message_descriptor().full_name(), "google.protobuf.Any");
    assert_eq!(
        any.field_by_number(1),
        Some(&Value::String(
            "type.googleapis.com/reflect.opt.Annotated".into()
        ))
    );

    let back = any.unpack_any().expect("unpacks");
    assert_eq!(
        back.message_descriptor().full_name(),
        "reflect.opt.Annotated"
    );
    assert_eq!(back.field_by_number(2), Some(&Value::I32(7)));
    assert_eq!(back, ann);
}

#[test]
fn any_errors() {
    let p = pool();
    let ann_idx = p.message_index("reflect.opt.Annotated").unwrap();
    let ann = DynamicMessage::new(Arc::clone(&p), ann_idx);
    // unpack on a non-Any.
    assert!(matches!(ann.unpack_any(), Err(AnyError::NotAny { .. })));

    // An Any with no type_url at all.
    let any_idx = p.message_index("google.protobuf.Any").unwrap();
    let empty_any = DynamicMessage::new(Arc::clone(&p), any_idx);
    assert!(matches!(
        empty_any.unpack_any(),
        Err(AnyError::MissingTypeUrl)
    ));

    // An Any with an unregistered type_url, or with a dot before its type name.
    let any_md = p.message(any_idx);
    for type_url in [
        "type.googleapis.com/no.Such",
        "type.googleapis.com/.reflect.opt.Annotated",
    ] {
        let mut any = DynamicMessage::new(Arc::clone(&p), any_idx);
        any.set(any_md.field(1).unwrap(), Value::String(type_url.into()));
        assert!(matches!(
            any.unpack_any(),
            Err(AnyError::UnknownType { .. })
        ));
        #[cfg(feature = "json")]
        {
            assert!(any.to_json().is_err());
            let json = format!(r#"{{"@type":"{type_url}"}}"#);
            assert!(DynamicMessage::from_json(Arc::clone(&p), any_idx, &json).is_err());
        }
    }

    // An Any with a valid type_url but malformed value bytes.
    let mut bad = DynamicMessage::new(Arc::clone(&p), any_idx);
    bad.set(
        any_md.field(1).unwrap(),
        Value::String("type.googleapis.com/reflect.opt.Annotated".into()),
    );
    // A length-delimited tag claiming more bytes than follow — a decode error.
    bad.set(any_md.field(2).unwrap(), Value::Bytes(vec![0x0a, 0xff]));
    assert!(matches!(bad.unpack_any(), Err(AnyError::Decode { .. })));
}

#[test]
fn symbol_to_file() {
    let p = pool();
    let this = "reflect_test_options.proto";
    // Message, service, method, extension all resolve to the declaring file.
    assert_eq!(
        p.file_containing_symbol("reflect.opt.Annotated")
            .and_then(|f| f.name.as_deref()),
        Some(this)
    );
    assert_eq!(
        p.file_containing_symbol("reflect.opt.AnnotatedService")
            .and_then(|f| f.name.as_deref()),
        Some(this)
    );
    assert_eq!(
        p.file_containing_symbol("reflect.opt.AnnotatedService.Do")
            .and_then(|f| f.name.as_deref()),
        Some(this),
        "method symbols resolve"
    );
    assert_eq!(
        p.file_containing_symbol("reflect.opt.pii_class")
            .and_then(|f| f.name.as_deref()),
        Some(this),
        "extension symbols resolve"
    );
    assert_eq!(
        p.file_containing_symbol("reflect.opt.Annotated.email")
            .and_then(|f| f.name.as_deref()),
        Some(this),
        "field symbols resolve"
    );
    // A WKT resolves to its own file (transitive import).
    assert_eq!(
        p.file_containing_symbol("google.protobuf.Any")
            .and_then(|f| f.name.as_deref()),
        Some("google/protobuf/any.proto")
    );
    // Leading dot accepted; unknown symbol is None.
    assert!(p.file_containing_symbol(".reflect.opt.Annotated").is_some());
    assert!(p.file_containing_symbol("reflect.opt.Nope").is_none());
}

fn enum_symbol_file(
    package: Option<&str>,
) -> buffa_descriptor::generated::descriptor::FileDescriptorProto {
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, EnumDescriptorProto, EnumOptions, EnumValueDescriptorProto,
        FileDescriptorProto,
    };

    let make_enum = || EnumDescriptorProto {
        name: Some("State".into()),
        value: [("STATE_UNKNOWN", 0), ("STATE_READY", 1), ("STATE_ALIAS", 1)]
            .into_iter()
            .map(|(name, number)| EnumValueDescriptorProto {
                name: Some(name.into()),
                number: Some(number),
                ..Default::default()
            })
            .collect(),
        options: EnumOptions {
            allow_alias: Some(true),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    };

    FileDescriptorProto {
        name: Some("enum_symbols.proto".into()),
        package: package.map(str::to_owned),
        syntax: Some("proto3".into()),
        enum_type: vec![make_enum()],
        message_type: vec![DescriptorProto {
            name: Some("Container".into()),
            enum_type: vec![make_enum()],
            nested_type: vec![DescriptorProto {
                name: Some("Nested".into()),
                enum_type: vec![make_enum()],
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    }
}

#[test]
fn symbol_to_file_for_enum_values_uses_parent_scope() {
    use buffa_descriptor::generated::descriptor::FileDescriptorSet;

    for package in [None, Some(""), Some("reflect.symbol")] {
        let set = FileDescriptorSet {
            file: vec![enum_symbol_file(package)],
            ..Default::default()
        };
        let p = DescriptorPool::decode(set.encode_to_vec().as_slice()).unwrap();
        let prefix = package
            .filter(|name| !name.is_empty())
            .map(|name| format!("{name}."))
            .unwrap_or_default();

        for scope in ["", "Container.", "Container.Nested."] {
            let enum_name = format!("{prefix}{scope}State");
            assert!(p.enum_by_name(&enum_name).is_some());
            assert_eq!(
                p.file_containing_symbol(&enum_name)
                    .and_then(|file| file.name.as_deref()),
                Some("enum_symbols.proto")
            );

            for name in ["STATE_UNKNOWN", "STATE_READY", "STATE_ALIAS"] {
                let symbol = format!("{prefix}{scope}{name}");
                for query in [symbol.clone(), format!(".{symbol}")] {
                    assert_eq!(
                        p.file_containing_symbol(&query)
                            .and_then(|file| file.name.as_deref()),
                        Some("enum_symbols.proto"),
                        "package={package:?}, query={query}"
                    );
                }
                assert!(p
                    .file_containing_symbol(&format!("{enum_name}.{name}"))
                    .is_none());
            }
        }
        assert!(p
            .file_containing_symbol(&format!("{prefix}MISSING"))
            .is_none());
    }
}

#[test]
fn symbol_to_file_for_root_enum_values_after_adding_files() {
    use buffa_descriptor::generated::descriptor::FileDescriptorSet;

    let mut p = DescriptorPool::decode(FDS_BYTES).unwrap();
    let mut named = enum_symbol_file(Some("added.symbol"));
    named.name = Some("named_enum_symbols.proto".into());
    for file in [enum_symbol_file(None), named] {
        p.add_file_descriptor_set(FileDescriptorSet {
            file: vec![file],
            ..Default::default()
        })
        .unwrap();

        for symbol in ["STATE_UNKNOWN", "STATE_READY", "STATE_ALIAS"] {
            assert_eq!(
                p.file_containing_symbol(symbol)
                    .and_then(|file| file.name.as_deref()),
                Some("enum_symbols.proto")
            );
        }
        assert_eq!(
            p.file_containing_symbol("reflect.opt.Annotated")
                .and_then(|file| file.name.as_deref()),
            Some("reflect_test_options.proto")
        );
    }
    assert_eq!(
        p.file_containing_symbol("added.symbol.STATE_READY")
            .and_then(|file| file.name.as_deref()),
        Some("named_enum_symbols.proto")
    );
}
