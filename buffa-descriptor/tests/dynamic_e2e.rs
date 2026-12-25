//! End-to-end tests for [`DynamicMessage`] encode/decode and the
//! [`ReflectMessage`] trait surface against a `protoc`-compiled
//! `FileDescriptorSet`.

#![cfg(feature = "reflect")]

use std::sync::Arc;

use buffa::encoding::{encode_varint, Tag, WireType};
use buffa::DecodeError;
use buffa_descriptor::reflect::{
    DynamicMessage, MapKey, MapValue, ReflectCow, ReflectError, ReflectMessage, ReflectMessageMut,
    Value, ValueRef,
};
use buffa_descriptor::DescriptorPool;

const FDS_BYTES: &[u8] = include_bytes!("protos/reflect_test.fds");

fn pool() -> Arc<DescriptorPool> {
    Arc::new(DescriptorPool::decode(FDS_BYTES).expect("pool builds from protoc FDS"))
}

fn varint_field(number: u32, value: i32) -> Vec<u8> {
    use buffa::encoding::{encode_varint, Tag, WireType};

    let mut wire = Vec::new();
    Tag::new(number, WireType::Varint).encode(&mut wire);
    encode_varint(value as u64, &mut wire);
    wire
}

fn packed_field(number: u32, values: &[i32]) -> Vec<u8> {
    use buffa::encoding::{encode_varint, Tag, WireType};

    let mut payload = Vec::new();
    for &value in values {
        encode_varint(value as u64, &mut payload);
    }
    let mut wire = Vec::new();
    Tag::new(number, WireType::LengthDelimited).encode(&mut wire);
    encode_varint(payload.len() as u64, &mut wire);
    wire.extend_from_slice(&payload);
    wire
}

fn map_status_entry(key: &str, values: &[i32]) -> (Vec<u8>, Vec<u8>) {
    use buffa::encoding::{encode_varint, Tag, WireType};

    let mut entry = Vec::new();
    Tag::new(1, WireType::LengthDelimited).encode(&mut entry);
    buffa::types::encode_string(key, &mut entry);
    for &value in values {
        Tag::new(2, WireType::Varint).encode(&mut entry);
        encode_varint(value as u64, &mut entry);
    }
    let mut wire = Vec::new();
    Tag::new(5, WireType::LengthDelimited).encode(&mut wire);
    encode_varint(entry.len() as u64, &mut wire);
    wire.extend_from_slice(&entry);
    (entry, wire)
}

fn assert_oneof_member_survives_decode_error(
    initial_number: u32,
    initial_value: Value,
    replacement: &[u8],
    expected_error: DecodeError,
) {
    let p = pool();
    let oneof_idx = p.message_index("reflect.test.OneOf").unwrap();
    let md = p.message_by_name("reflect.test.OneOf").unwrap();
    let mut msg = DynamicMessage::new(Arc::clone(&p), oneof_idx);
    msg.set(md.field(initial_number).unwrap(), initial_value.clone());

    assert_eq!(msg.merge(replacement), Err(expected_error));
    assert_eq!(msg.field_by_number(initial_number), Some(&initial_value));
    assert_eq!(
        msg.which_oneof(&md.oneofs()[0]).unwrap().number(),
        initial_number
    );
}

fn message_with_valid_nested() -> DynamicMessage {
    let p = pool();
    let containers_idx = p.message_index("reflect.test.Containers").unwrap();
    let inner_idx = p.message_index("reflect.test.Inner").unwrap();
    let inner_md = p.message_by_name("reflect.test.Inner").unwrap();
    let containers_md = p.message_by_name("reflect.test.Containers").unwrap();

    let mut inner = DynamicMessage::new(Arc::clone(&p), inner_idx);
    inner.set(inner_md.field(1).unwrap(), Value::String("first".into()));
    let mut msg = DynamicMessage::new(Arc::clone(&p), containers_idx);
    msg.set(containers_md.field(5).unwrap(), Value::Message(inner));

    let bytes = msg.encode_to_vec();
    DynamicMessage::decode(Arc::clone(&p), containers_idx, &bytes).unwrap()
}

fn assert_nested_id(msg: &DynamicMessage, expected: &str) {
    let Some(Value::Message(nested)) = msg.field_by_number(5) else {
        panic!("nested message missing");
    };
    assert!(matches!(
        nested.field_by_number(1),
        Some(Value::String(value)) if value.as_str() == expected
    ));
}

fn nested_occurrence(inner: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    Tag::new(5, WireType::LengthDelimited).encode(&mut bytes);
    encode_varint(inner.len() as u64, &mut bytes);
    bytes.extend_from_slice(inner);
    bytes
}

fn message_with_valid_group() -> DynamicMessage {
    let p = pool();
    let idx = p.message_index("reflect.ext.Extendable").unwrap();
    let mut bytes = Vec::new();
    Tag::new(120, WireType::StartGroup).encode(&mut bytes);
    Tag::new(1, WireType::Varint).encode(&mut bytes);
    encode_varint(77, &mut bytes);
    Tag::new(120, WireType::EndGroup).encode(&mut bytes);
    DynamicMessage::decode(Arc::clone(&p), idx, &bytes).unwrap()
}

fn assert_group_value(msg: &DynamicMessage) {
    let Some(Value::Message(group)) = msg.field_by_number(120) else {
        panic!("group message missing");
    };
    assert_eq!(group.field_by_number(1), Some(&Value::I32(77)));
}

#[test]
fn dynamic_message_scalar_round_trip() {
    let p = pool();
    let idx = p.message_index("reflect.test.Scalars").unwrap();
    let mut msg = DynamicMessage::new(Arc::clone(&p), idx);
    let md = p.message_by_name("reflect.test.Scalars").unwrap();

    // Set every field through the descriptor-keyed API.
    msg.set(md.field(1).unwrap(), Value::F64(1.5));
    msg.set(md.field(2).unwrap(), Value::F32(2.5));
    msg.set(md.field(3).unwrap(), Value::I32(-3));
    msg.set(md.field(4).unwrap(), Value::I64(-4));
    msg.set(md.field(5).unwrap(), Value::U32(5));
    msg.set(md.field(6).unwrap(), Value::U64(6));
    msg.set(md.field(7).unwrap(), Value::I32(-7));
    msg.set(md.field(8).unwrap(), Value::I64(-8));
    msg.set(md.field(9).unwrap(), Value::U32(9));
    msg.set(md.field(10).unwrap(), Value::U64(10));
    msg.set(md.field(11).unwrap(), Value::I32(-11));
    msg.set(md.field(12).unwrap(), Value::I64(-12));
    msg.set(md.field(13).unwrap(), Value::Bool(true));
    msg.set(md.field(14).unwrap(), Value::String("hello".into()));
    msg.set(md.field(15).unwrap(), Value::Bytes(vec![1, 2, 3]));
    msg.set(md.field(16).unwrap(), Value::I32(99));

    let bytes = msg.encode_to_vec();
    let decoded = DynamicMessage::decode(Arc::clone(&p), idx, &bytes).unwrap();
    assert_eq!(msg, decoded);

    // Spot-check a few values.
    assert_eq!(decoded.field_by_number(3), Some(&Value::I32(-3)));
    assert_eq!(
        decoded.field_by_number(14),
        Some(&Value::String("hello".into()))
    );
    assert_eq!(decoded.field_by_number(16), Some(&Value::I32(99)));
}

#[test]
fn dynamic_message_containers_round_trip() {
    let p = pool();
    let containers_idx = p.message_index("reflect.test.Containers").unwrap();
    let inner_idx = p.message_index("reflect.test.Inner").unwrap();
    let mut msg = DynamicMessage::new(Arc::clone(&p), containers_idx);
    let md = p.message_by_name("reflect.test.Containers").unwrap();

    // Repeated packed ints.
    msg.set(
        md.field(1).unwrap(),
        Value::List(vec![Value::I32(1), Value::I32(2), Value::I32(300)]),
    );

    // Repeated strings (unpacked).
    msg.set(
        md.field(2).unwrap(),
        Value::List(vec![Value::String("a".into()), Value::String("b".into())]),
    );

    // map<string, int32>.
    let mut tags = MapValue::new();
    tags.insert(MapKey::String("k1".into()), Value::I32(10));
    tags.insert(MapKey::String("k2".into()), Value::I32(20));
    msg.set(md.field(3).unwrap(), Value::Map(tags));

    // map<int32, Inner>.
    let inner_md = p.message_by_name("reflect.test.Inner").unwrap();
    let mut child = DynamicMessage::new(Arc::clone(&p), inner_idx);
    child.set(inner_md.field(1).unwrap(), Value::String("c1".into()));
    child.set(inner_md.field(2).unwrap(), Value::I32(42));
    let mut children = MapValue::new();
    children.insert(MapKey::I32(1), Value::Message(child.clone()));
    msg.set(md.field(4).unwrap(), Value::Map(children));

    // Nested singular message.
    msg.set(md.field(5).unwrap(), Value::Message(child));

    // Enum.
    msg.set(md.field(6).unwrap(), Value::EnumNumber(2));

    // Repeated enum (packed).
    msg.set(
        md.field(7).unwrap(),
        Value::List(vec![Value::EnumNumber(1), Value::EnumNumber(3)]),
    );

    // Round-trip.
    let bytes = msg.encode_to_vec();
    let decoded = DynamicMessage::decode(Arc::clone(&p), containers_idx, &bytes).unwrap();
    assert_eq!(msg, decoded);

    // The encoded length should match the actual bytes written.
    assert_eq!(msg.encoded_len(), bytes.len());
}

#[test]
fn dynamic_message_map_duplicate_entries_keep_last_value() {
    let p = pool();
    let idx = p.message_index("reflect.test.Containers").unwrap();
    let mut wire = Vec::new();
    for (key, value) in [
        ("b", 1),
        ("a", 2),
        ("b", 3),
        ("a", 4),
        ("b", 5),
        ("a", 6),
        ("b", 7),
    ] {
        let mut entry = Vec::new();
        Tag::new(1, WireType::LengthDelimited).encode(&mut entry);
        buffa::types::encode_string(key, &mut entry);
        Tag::new(2, WireType::Varint).encode(&mut entry);
        encode_varint(value, &mut entry);
        Tag::new(3, WireType::LengthDelimited).encode(&mut wire);
        encode_varint(entry.len() as u64, &mut wire);
        wire.extend_from_slice(&entry);
    }
    let msg = DynamicMessage::decode(Arc::clone(&p), idx, &wire).unwrap();
    let Some(Value::Map(tags)) = msg.field_by_number(3) else {
        panic!("tags must be a map");
    };
    assert_eq!(
        tags.entries(),
        &[
            (MapKey::String("a".into()), Value::I32(6)),
            (MapKey::String("b".into()), Value::I32(7)),
        ]
    );
    assert_eq!(
        DynamicMessage::decode(p, idx, &msg.encode_to_vec()).unwrap(),
        msg
    );
}

#[test]
fn map_message_values_reject_group_wire_encoding() {
    let p = pool();
    let idx = p.message_index("reflect.test.Containers").unwrap();

    // `children` is map<int32, Inner>. Map values always use the
    // length-delimited message encoding.
    let mut entry = Vec::new();
    Tag::new(1, WireType::Varint).encode(&mut entry);
    encode_varint(7, &mut entry);
    Tag::new(2, WireType::StartGroup).encode(&mut entry);
    Tag::new(1, WireType::LengthDelimited).encode(&mut entry);
    buffa::types::encode_string("group", &mut entry);
    Tag::new(2, WireType::EndGroup).encode(&mut entry);

    let mut wire = Vec::new();
    Tag::new(4, WireType::LengthDelimited).encode(&mut wire);
    encode_varint(entry.len() as u64, &mut wire);
    wire.extend_from_slice(&entry);

    assert_eq!(
        DynamicMessage::decode(Arc::clone(&p), idx, &wire),
        Err(DecodeError::WireTypeMismatch {
            field_number: 2,
            expected: WireType::LengthDelimited as u8,
            actual: WireType::StartGroup as u8,
        })
    );
}

/// `mapwire.M` with one map field per key type (`map<K, int32>`) and one per
/// value type (`map<int32, V>`), numbered from 1. Returns the pool and, per
/// field, `(number, key wire type, value wire type)`.
fn map_wire_type_pool() -> (Arc<DescriptorPool>, Vec<(u32, WireType, WireType)>) {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::{Label, Type};
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, EnumDescriptorProto, EnumValueDescriptorProto, FieldDescriptorProto,
        FileDescriptorProto, FileDescriptorSet, MessageOptions,
    };
    use Type::*;
    use WireType::{Fixed32, Fixed64, LengthDelimited, Varint};

    let keys = [
        (TYPE_INT32, Varint),
        (TYPE_SINT32, Varint),
        (TYPE_SFIXED32, Fixed32),
        (TYPE_INT64, Varint),
        (TYPE_SINT64, Varint),
        (TYPE_SFIXED64, Fixed64),
        (TYPE_UINT32, Varint),
        (TYPE_FIXED32, Fixed32),
        (TYPE_UINT64, Varint),
        (TYPE_FIXED64, Fixed64),
        (TYPE_BOOL, Varint),
        (TYPE_STRING, LengthDelimited),
    ];
    let values = [
        (TYPE_DOUBLE, None, Fixed64),
        (TYPE_FLOAT, None, Fixed32),
        (TYPE_INT64, None, Varint),
        (TYPE_UINT64, None, Varint),
        (TYPE_INT32, None, Varint),
        (TYPE_FIXED64, None, Fixed64),
        (TYPE_FIXED32, None, Fixed32),
        (TYPE_BOOL, None, Varint),
        (TYPE_STRING, None, LengthDelimited),
        (TYPE_BYTES, None, LengthDelimited),
        (TYPE_UINT32, None, Varint),
        (TYPE_SFIXED32, None, Fixed32),
        (TYPE_SFIXED64, None, Fixed64),
        (TYPE_SINT32, None, Varint),
        (TYPE_SINT64, None, Varint),
        (TYPE_ENUM, Some(".mapwire.E"), Varint),
        (TYPE_MESSAGE, Some(".mapwire.Leaf"), LengthDelimited),
    ];
    let specs: Vec<(Type, WireType, Type, Option<&str>, WireType)> = keys
        .iter()
        .map(|&(kt, kw)| (kt, kw, TYPE_INT32, None, Varint))
        .chain(
            values
                .iter()
                .map(|&(vt, name, vw)| (TYPE_INT32, Varint, vt, name, vw)),
        )
        .collect();

    let field = |name: &str, number: i32, label: Label, ty: Type, type_name: Option<&str>| {
        FieldDescriptorProto {
            name: Some(name.into()),
            number: Some(number),
            label: Some(label),
            r#type: Some(ty),
            type_name: type_name.map(Into::into),
            ..Default::default()
        }
    };
    let mut m = DescriptorProto {
        name: Some("M".into()),
        ..Default::default()
    };
    let mut wires = Vec::new();
    for (i, (kt, kw, vt, vname, vw)) in specs.into_iter().enumerate() {
        let number = i as i32 + 1;
        // The entry name protoc derives from the field name `f{number}`.
        let entry = format!("F{number}Entry");
        m.nested_type.push(DescriptorProto {
            name: Some(entry.clone()),
            field: vec![
                field("key", 1, Label::LABEL_OPTIONAL, kt, None),
                field("value", 2, Label::LABEL_OPTIONAL, vt, vname),
            ],
            options: Some(MessageOptions {
                map_entry: Some(true),
                ..Default::default()
            })
            .into(),
            ..Default::default()
        });
        m.field.push(field(
            &format!("f{number}"),
            number,
            Label::LABEL_REPEATED,
            TYPE_MESSAGE,
            Some(&format!(".mapwire.M.{entry}")),
        ));
        wires.push((number as u32, kw, vw));
    }
    let file = FileDescriptorProto {
        name: Some("mapwire.proto".into()),
        package: Some("mapwire".into()),
        syntax: Some("proto3".into()),
        message_type: vec![
            m,
            DescriptorProto {
                name: Some("Leaf".into()),
                ..Default::default()
            },
        ],
        enum_type: vec![EnumDescriptorProto {
            name: Some("E".into()),
            value: vec![EnumValueDescriptorProto {
                name: Some("E_ZERO".into()),
                number: Some(0),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    let pool = DescriptorPool::new(FileDescriptorSet {
        file: vec![file],
        ..Default::default()
    })
    .expect("pool builds from hand-built descriptor");
    (Arc::new(pool), wires)
}

/// A map entry field 1 or 2 tagged with any wire type but the one its declared
/// key or value type uses is a decode error, as in the owned map codec
/// (`map_codec::merge_entry`), for every key type and every value type. The
/// tag is checked before the payload is read, so the mismatch is reported
/// rather than the field being decoded as a value of the wrong shape.
#[test]
fn map_entry_key_and_value_wire_types_are_checked() {
    use WireType::{EndGroup, Fixed32, Fixed64, LengthDelimited, StartGroup, Varint};

    let (p, maps) = map_wire_type_pool();
    let idx = p.message_index("mapwire.M").unwrap();

    // Well formed for every field type whose wire type is `wt`: a varint that
    // is valid as bool/enum/int, fixed-width bytes, an empty string/bytes/
    // message.
    let entry_field = |number: u32, wt: WireType| {
        let mut b = Vec::new();
        Tag::new(number, wt).encode(&mut b);
        match wt {
            Varint => b.push(1),
            Fixed64 => b.extend_from_slice(&[1; 8]),
            Fixed32 => b.extend_from_slice(&[1; 4]),
            LengthDelimited => b.push(0),
            _ => {}
        }
        b
    };
    let decode = |number: u32, key: Vec<u8>, value: Vec<u8>| {
        let mut entry = key;
        entry.extend_from_slice(&value);
        let mut wire = Vec::new();
        Tag::new(number, LengthDelimited).encode(&mut wire);
        encode_varint(entry.len() as u64, &mut wire);
        wire.extend_from_slice(&entry);
        DynamicMessage::decode(Arc::clone(&p), idx, &wire)
    };

    for (number, key_wt, value_wt) in maps {
        let control = decode(number, entry_field(1, key_wt), entry_field(2, value_wt));
        assert!(control.is_ok(), "map field {number}: {control:?}");

        for wt in [
            Varint,
            Fixed64,
            LengthDelimited,
            StartGroup,
            EndGroup,
            Fixed32,
        ] {
            if wt != key_wt {
                assert_eq!(
                    decode(number, entry_field(1, wt), entry_field(2, value_wt)),
                    Err(DecodeError::WireTypeMismatch {
                        field_number: 1,
                        expected: key_wt as u8,
                        actual: wt as u8,
                    }),
                    "map field {number}: key tagged {wt:?}, expected {key_wt:?}"
                );
            }
            if wt != value_wt {
                assert_eq!(
                    decode(number, entry_field(1, key_wt), entry_field(2, wt)),
                    Err(DecodeError::WireTypeMismatch {
                        field_number: 2,
                        expected: value_wt as u8,
                        actual: wt as u8,
                    }),
                    "map field {number}: value tagged {wt:?}, expected {value_wt:?}"
                );
            }
        }
    }
}

/// `merge_closed_enum_map_field` is a separate decoder from the generic map
/// path: a closed-enum map value or key with the wrong wire type is an error
/// there too, not an unknown-enum entry preserved verbatim.
#[test]
fn closed_enum_map_entry_wire_types_are_checked() {
    let p = pool();
    let idx = p.message_index("reflect.closed.Contexts").unwrap();

    // `labels` is map<string, Status>: key length-delimited, value varint.
    let decode = |key_wt: WireType, value_wt: WireType| {
        let mut entry = Vec::new();
        Tag::new(1, key_wt).encode(&mut entry);
        match key_wt {
            WireType::LengthDelimited => entry.extend_from_slice(&[1, b'k']),
            _ => entry.push(1),
        }
        Tag::new(2, value_wt).encode(&mut entry);
        match value_wt {
            WireType::Fixed32 => entry.extend_from_slice(&[1; 4]),
            _ => entry.push(99),
        }
        let mut wire = Vec::new();
        Tag::new(5, WireType::LengthDelimited).encode(&mut wire);
        encode_varint(entry.len() as u64, &mut wire);
        wire.extend_from_slice(&entry);
        DynamicMessage::decode(Arc::clone(&p), idx, &wire)
    };

    // Control: well-typed, and the unknown value 99 still takes the
    // preserved-entry path.
    let ok = decode(WireType::LengthDelimited, WireType::Varint).unwrap();
    assert_eq!(ok.unknown_fields().iter().count(), 1);

    assert_eq!(
        decode(WireType::Varint, WireType::Varint),
        Err(DecodeError::WireTypeMismatch {
            field_number: 1,
            expected: WireType::LengthDelimited as u8,
            actual: WireType::Varint as u8,
        })
    );
    assert_eq!(
        decode(WireType::LengthDelimited, WireType::Fixed32),
        Err(DecodeError::WireTypeMismatch {
            field_number: 2,
            expected: WireType::Varint as u8,
            actual: WireType::Fixed32 as u8,
        })
    );
}

/// A message field that is not declared as a group is not read from one.
#[test]
fn group_encoded_message_fields_are_unknown() {
    let p = pool();
    let idx = p.message_index("reflect.test.Containers").unwrap();

    let mut wire = Vec::new();
    // `nested` (5) and `inners` (8) are Inner { string id = 1; }.
    for number in [5, 8] {
        Tag::new(number, WireType::StartGroup).encode(&mut wire);
        Tag::new(1, WireType::LengthDelimited).encode(&mut wire);
        buffa::types::encode_string("g", &mut wire);
        Tag::new(number, WireType::EndGroup).encode(&mut wire);
    }

    let msg = DynamicMessage::decode(Arc::clone(&p), idx, &wire).unwrap();
    assert_eq!(msg.unknown_fields().iter().count(), 2);
    assert_eq!(msg.encode_to_vec(), wire);
}

#[test]
fn closed_enum_unknown_singular_oneof_and_extension_values_are_unknown() {
    let p = pool();
    let idx = p.message_index("reflect.closed.Contexts").unwrap();
    let mut msg = DynamicMessage::new(Arc::clone(&p), idx);
    let mut wire = varint_field(1, 99);
    wire.extend(varint_field(4, 99));
    wire.extend(varint_field(100, 99));

    msg.merge(&wire).unwrap();

    assert!(msg.field_by_number(1).is_none());
    assert!(msg.field_by_number(4).is_none());
    assert!(msg.field_by_number(100).is_none());
    let unknowns: Vec<_> = msg.unknown_fields().iter().collect();
    assert_eq!(unknowns.len(), 3);
    assert_eq!(
        unknowns
            .iter()
            .map(|field| field.number)
            .collect::<Vec<_>>(),
        vec![1, 4, 100]
    );
    assert!(unknowns
        .iter()
        .all(|field| matches!(field.data, buffa::UnknownFieldData::Varint(99))));
    assert_eq!(msg.encode_to_vec(), wire);
}

#[test]
fn editions_closed_enum_unknown_value_is_unknown() {
    let p = pool();
    let idx = p.message_index("reflect.editions.Editions").unwrap();
    let mut msg = DynamicMessage::new(Arc::clone(&p), idx);

    msg.merge(&varint_field(5, 99)).unwrap();

    assert!(msg.field_by_number(5).is_none());
    assert!(matches!(
        msg.unknown_fields().iter().next().map(|field| &field.data),
        Some(buffa::UnknownFieldData::Varint(99))
    ));
}

#[test]
fn closed_enum_unknown_unpacked_repeated_values_are_unknown() {
    let p = pool();
    let idx = p.message_index("reflect.closed.Contexts").unwrap();
    let mut msg = DynamicMessage::new(Arc::clone(&p), idx);
    let mut wire = varint_field(2, 0);
    wire.extend(varint_field(2, 99));
    wire.extend(varint_field(2, 1));
    wire.extend(varint_field(2, 42));

    msg.merge(&wire).unwrap();

    assert_eq!(
        msg.field_by_number(2),
        Some(&Value::List(vec![
            Value::EnumNumber(0),
            Value::EnumNumber(1)
        ]))
    );
    let unknowns: Vec<_> = msg
        .unknown_fields()
        .iter()
        .filter(|field| field.number == 2)
        .collect();
    assert_eq!(unknowns.len(), 2);
    assert!(matches!(
        unknowns[0].data,
        buffa::UnknownFieldData::Varint(99)
    ));
    assert!(matches!(
        unknowns[1].data,
        buffa::UnknownFieldData::Varint(42)
    ));
}

#[test]
fn closed_enum_unknown_packed_repeated_values_are_unknown() {
    let p = pool();
    let idx = p.message_index("reflect.closed.Contexts").unwrap();
    let mut msg = DynamicMessage::new(Arc::clone(&p), idx);
    let wire = packed_field(3, &[0, 99, 1]);

    msg.merge(&wire).unwrap();

    assert_eq!(
        msg.field_by_number(3),
        Some(&Value::List(vec![
            Value::EnumNumber(0),
            Value::EnumNumber(1)
        ]))
    );
    let unknowns: Vec<_> = msg
        .unknown_fields()
        .iter()
        .filter(|field| field.number == 3)
        .collect();
    assert_eq!(unknowns.len(), 1);
    assert!(matches!(
        unknowns[0].data,
        buffa::UnknownFieldData::Varint(99)
    ));
}

#[test]
fn closed_enum_map_unknown_values_preserve_whole_entries() {
    let p = pool();
    let idx = p.message_index("reflect.closed.Contexts").unwrap();
    let mut msg = DynamicMessage::new(Arc::clone(&p), idx);
    let (bad_entry, mut wire) = map_status_entry("bad", &[1, 99]);
    let (_, good_wire) = map_status_entry("ok", &[99, 1]);
    wire.extend_from_slice(&good_wire);

    msg.merge(&wire).unwrap();

    let Some(Value::Map(labels)) = msg.field_by_number(5) else {
        panic!("labels map missing");
    };
    assert!(labels.get_str("bad").is_none());
    assert_eq!(labels.get_str("ok"), Some(&Value::EnumNumber(1)));
    let unknowns: Vec<_> = msg
        .unknown_fields()
        .iter()
        .filter(|field| field.number == 5)
        .collect();
    assert_eq!(unknowns.len(), 1);
    assert!(matches!(
        &unknowns[0].data,
        buffa::UnknownFieldData::LengthDelimited(payload) if payload == &bad_entry
    ));
}

#[test]
fn merge_keeps_existing_nested_message_when_length_varint_is_truncated() {
    let mut msg = message_with_valid_nested();
    let mut malformed = Vec::new();
    Tag::new(5, WireType::LengthDelimited).encode(&mut malformed);
    malformed.push(0x80);

    assert_eq!(msg.merge(&malformed), Err(DecodeError::UnexpectedEof));
    assert_nested_id(&msg, "first");
}

#[test]
fn merge_keeps_existing_nested_message_when_declared_length_is_too_large() {
    let mut msg = message_with_valid_nested();
    let mut malformed = Vec::new();
    Tag::new(5, WireType::LengthDelimited).encode(&mut malformed);
    malformed.push(2);
    malformed.push(0x0a);

    assert_eq!(msg.merge(&malformed), Err(DecodeError::UnexpectedEof));
    assert_nested_id(&msg, "first");
}

#[cfg(target_pointer_width = "32")]
#[test]
fn merge_keeps_existing_nested_message_when_length_does_not_fit_usize() {
    let mut msg = message_with_valid_nested();
    let mut malformed = Vec::new();
    Tag::new(5, WireType::LengthDelimited).encode(&mut malformed);
    encode_varint(u64::MAX, &mut malformed);

    assert_eq!(msg.merge(&malformed), Err(DecodeError::MessageTooLarge));
    assert_nested_id(&msg, "first");
}

#[test]
fn merge_keeps_existing_nested_message_when_nested_payload_is_malformed() {
    let mut msg = message_with_valid_nested();
    let malformed = nested_occurrence(&[0x0a, 0x02, b'x']);

    assert_eq!(msg.merge(&malformed), Err(DecodeError::UnexpectedEof));
    assert_nested_id(&msg, "first");
}

#[test]
fn merge_keeps_existing_nested_message_when_wrong_wire_type_is_truncated() {
    let mut msg = message_with_valid_nested();
    let mut malformed = Vec::new();
    Tag::new(5, WireType::Varint).encode(&mut malformed);

    assert_eq!(msg.merge(&malformed), Err(DecodeError::UnexpectedEof));
    assert_nested_id(&msg, "first");
}

#[test]
fn merge_keeps_existing_group_when_group_payload_is_malformed() {
    let mut msg = message_with_valid_group();
    let mut malformed = Vec::new();
    Tag::new(120, WireType::StartGroup).encode(&mut malformed);
    Tag::new(1, WireType::Varint).encode(&mut malformed);

    assert_eq!(msg.merge(&malformed), Err(DecodeError::UnexpectedEof));
    assert_group_value(&msg);
}

#[test]
fn try_set_rejects_values_that_do_not_match_field_kind() {
    let p = pool();
    let scalars_idx = p.message_index("reflect.test.Scalars").unwrap();
    let scalars = p.message_by_name("reflect.test.Scalars").unwrap();
    let mut msg = DynamicMessage::new(Arc::clone(&p), scalars_idx);

    msg.set(scalars.field(3).unwrap(), Value::I32(7));
    let err = msg
        .try_set(scalars.field(3).unwrap(), Value::String("bad".into()))
        .unwrap_err();
    assert!(matches!(
        err,
        ReflectError::WrongValueKind {
            ref message,
            ref field_name,
            number,
            ref expected,
            ref actual,
        } if message == "reflect.test.Scalars"
            && field_name == "f_int32"
            && number == 3
            && expected == "int32"
            && actual == "string"
    ));
    assert_eq!(msg.field_by_number(3), Some(&Value::I32(7)));
}

#[test]
fn try_set_rejects_values_with_mismatched_container_contents() {
    let p = pool();
    let containers_idx = p.message_index("reflect.test.Containers").unwrap();
    let md = p.message_by_name("reflect.test.Containers").unwrap();
    let mut msg = DynamicMessage::new(Arc::clone(&p), containers_idx);

    let err = msg
        .try_set(
            md.field(1).unwrap(),
            Value::List(vec![Value::I32(1), Value::String("bad".into())]),
        )
        .unwrap_err();
    assert!(matches!(
        err,
        ReflectError::WrongValueKind {
            ref field_name,
            ref expected,
            ref actual,
            ..
        } if field_name == "packed_ints" && expected == "list<int32>" && actual == "list element string"
    ));

    let mut wrong_key = MapValue::new();
    wrong_key.insert(MapKey::I32(1), Value::I32(7));
    let err = msg
        .try_set(md.field(3).unwrap(), Value::Map(wrong_key))
        .unwrap_err();
    assert!(matches!(
        err,
        ReflectError::WrongValueKind {
            ref field_name,
            ref expected,
            ref actual,
            ..
        } if field_name == "tags" && expected == "map<string, int32>" && actual == "map key i32"
    ));

    let mut wrong_value = MapValue::new();
    wrong_value.insert(MapKey::String("k".into()), Value::String("bad".into()));
    let err = msg
        .try_set(md.field(3).unwrap(), Value::Map(wrong_value))
        .unwrap_err();
    assert!(matches!(
        err,
        ReflectError::WrongValueKind {
            ref field_name,
            ref expected,
            ref actual,
            ..
        } if field_name == "tags"
            && expected == "map<string, int32>"
            && actual == "map value string"
    ));
}

#[test]
fn try_set_rejects_message_values_with_wrong_descriptor() {
    let p = pool();
    let containers_idx = p.message_index("reflect.test.Containers").unwrap();
    let scalars_idx = p.message_index("reflect.test.Scalars").unwrap();
    let md = p.message_by_name("reflect.test.Containers").unwrap();

    let mut msg = DynamicMessage::new(Arc::clone(&p), containers_idx);
    let wrong_message = DynamicMessage::new(Arc::clone(&p), scalars_idx);
    let err = msg
        .try_set(md.field(5).unwrap(), Value::Message(wrong_message))
        .unwrap_err();
    assert!(matches!(
        err,
        ReflectError::WrongValueKind {
            ref field_name,
            ref expected,
            ref actual,
            ..
        } if field_name == "nested"
            && expected == "message reflect.test.Inner"
            && actual == "message reflect.test.Scalars"
    ));
}

#[test]
#[should_panic(expected = "expects int32, got string")]
fn set_panics_if_value_does_not_match_field_kind() {
    let p = pool();
    let scalars_idx = p.message_index("reflect.test.Scalars").unwrap();
    let scalars = p.message_by_name("reflect.test.Scalars").unwrap();
    let mut msg = DynamicMessage::new(Arc::clone(&p), scalars_idx);

    msg.set(scalars.field(3).unwrap(), Value::String("bad".into()));
}

#[test]
fn encode_skips_invalid_values_left_by_mutable_field_access() {
    let p = pool();
    let idx = p.message_index("reflect.test.Scalars").unwrap();
    let md = p.message_by_name("reflect.test.Scalars").unwrap();
    let mut msg = DynamicMessage::new(Arc::clone(&p), idx);

    msg.set(md.field(3).unwrap(), Value::I32(7));
    *msg.field_by_number_mut(3).unwrap() = Value::String("bad".into());

    let bytes = msg.encode_to_vec();
    assert!(bytes.is_empty());
    assert_eq!(msg.encoded_len(), bytes.len());
}

#[test]
fn dynamic_message_unknown_fields_preserved() {
    let p = pool();
    let idx = p.message_index("reflect.test.Scalars").unwrap();

    // Build wire bytes with a known field (int32 #3) and an unknown field
    // (#17, varint). Use buffa's own Tag encoder so the wire bytes are
    // correct by construction.
    use buffa::encoding::{Tag, WireType};
    let mut wire = Vec::new();
    Tag::new(3, WireType::Varint).encode(&mut wire);
    wire.push(7u8); // f_int32 = 7
    Tag::new(17, WireType::Varint).encode(&mut wire);
    wire.push(0x05u8); // unknown field 17 = 5

    let decoded = DynamicMessage::decode(Arc::clone(&p), idx, &wire).unwrap();
    assert_eq!(decoded.field_by_number(3), Some(&Value::I32(7)));
    assert_eq!(decoded.unknown_fields().len(), 1);

    // Round-trip preserves the unknown field.
    let re_encoded = decoded.encode_to_vec();
    assert_eq!(re_encoded.len(), wire.len());
}

#[test]
fn dynamic_message_equality_compares_unknown_fields_by_value() {
    let p = pool();
    let idx = p.message_index("reflect.test.Scalars").unwrap();
    let decode = |wire: &[u8]| DynamicMessage::decode(Arc::clone(&p), idx, wire).unwrap();

    // Same contents: equal, so the comparison is not unconditionally false.
    assert_eq!(decode(&varint_field(17, 1)), decode(&varint_field(17, 1)));

    // Same number, different payload.
    assert_ne!(decode(&varint_field(17, 1)), decode(&varint_field(17, 2)));

    // Same number and payload, different wire type.
    let mut fixed = Vec::new();
    Tag::new(17, WireType::Fixed32).encode(&mut fixed);
    fixed.extend_from_slice(&1u32.to_le_bytes());
    assert_ne!(decode(&varint_field(17, 1)), decode(&fixed));

    // Unknown fields keep arrival order, and equality is order-sensitive.
    let mut a = varint_field(17, 1);
    a.extend(varint_field(18, 2));
    let mut b = varint_field(18, 2);
    b.extend(varint_field(17, 1));
    assert_ne!(decode(&a), decode(&b));
}

#[test]
fn reflect_message_get_has_for_each() {
    let p = pool();
    let idx = p.message_index("reflect.test.Scalars").unwrap();
    let mut msg = DynamicMessage::new(Arc::clone(&p), idx);
    let md = p.message_by_name("reflect.test.Scalars").unwrap();

    msg.set(md.field(3).unwrap(), Value::I32(42));
    msg.set(md.field(14).unwrap(), Value::String("abc".into()));

    // get returns the set value.
    let v = msg.get(md.field(3).unwrap());
    assert!(matches!(v, buffa_descriptor::reflect::ValueRef::I32(42)));

    // get on an absent field returns the default.
    let v = msg.get(md.field(13).unwrap());
    assert!(matches!(
        v,
        buffa_descriptor::reflect::ValueRef::Bool(false)
    ));

    // has reflects presence.
    assert!(msg.has(md.field(3).unwrap()));
    assert!(!msg.has(md.field(13).unwrap()));

    // for_each_set visits exactly the set fields.
    let mut seen = Vec::new();
    msg.for_each_set(&mut |fd, _| seen.push(fd.number()));
    seen.sort();
    assert_eq!(seen, vec![3, 14]);
}

#[test]
fn dynamic_message_empty_containers_have_returns_false() {
    let p = pool();
    let containers_idx = p.message_index("reflect.test.Containers").unwrap();
    let mut msg = DynamicMessage::new(Arc::clone(&p), containers_idx);
    let md = p.message_by_name("reflect.test.Containers").unwrap();

    // Empty list and map — has() should be false, for_each_set should skip.
    msg.set(md.field(1).unwrap(), Value::List(Vec::new()));
    msg.set(md.field(3).unwrap(), Value::Map(MapValue::new()));

    assert!(!msg.has(md.field(1).unwrap()));
    assert!(!msg.has(md.field(3).unwrap()));

    let mut count = 0;
    msg.for_each_set(&mut |_, _| count += 1);
    assert_eq!(count, 0);
}

#[test]
fn for_each_set_visits_exactly_the_fields_has_reports() {
    let p = pool();
    let scalars_idx = p.message_index("reflect.test.Scalars").unwrap();
    let md = p.message_by_name("reflect.test.Scalars").unwrap();
    let mut msg = DynamicMessage::new(Arc::clone(&p), scalars_idx);

    // One of each presence outcome, so neither side can be right by accident:
    //   implicit + default     -> absent
    //   implicit + non-default -> present
    //   explicit + default     -> present
    msg.set(md.field(3).unwrap(), Value::I32(0));
    msg.set(md.field(4).unwrap(), Value::I64(7));
    msg.set(md.field(13).unwrap(), Value::Bool(false));
    msg.set(md.field(14).unwrap(), Value::String(String::new()));
    msg.set(md.field(16).unwrap(), Value::I32(0));

    let mut visited = Vec::new();
    msg.for_each_set(&mut |fd, _| visited.push(fd.number()));
    visited.sort_unstable();

    let mut reported: Vec<u32> = md
        .fields()
        .iter()
        .filter(|fd| msg.has(fd))
        .map(|fd| fd.number())
        .collect();
    reported.sort_unstable();

    assert_eq!(visited, reported);
    // Pin the set itself too, so the parity assertion cannot pass by both
    // sides being empty. Field 16 is the discriminating case: `optional
    // int32` holding 0 is present, while implicit field 3 holding 0 is not.
    assert_eq!(visited, vec![4, 16]);
}

#[test]
fn for_each_set_agrees_with_has_on_containers() {
    let p = pool();
    let containers_idx = p.message_index("reflect.test.Containers").unwrap();
    let md = p.message_by_name("reflect.test.Containers").unwrap();
    let mut msg = DynamicMessage::new(Arc::clone(&p), containers_idx);

    let mut tags = MapValue::new();
    tags.insert(MapKey::String("k".into()), Value::I32(1));

    msg.set(md.field(1).unwrap(), Value::List(Vec::new()));
    msg.set(
        md.field(2).unwrap(),
        Value::List(vec![Value::String("s".into())]),
    );
    msg.set(md.field(3).unwrap(), Value::Map(tags));
    msg.set(md.field(4).unwrap(), Value::Map(MapValue::new()));

    let mut visited = Vec::new();
    msg.for_each_set(&mut |fd, _| visited.push(fd.number()));
    visited.sort_unstable();

    let mut reported: Vec<u32> = md
        .fields()
        .iter()
        .filter(|fd| msg.has(fd))
        .map(|fd| fd.number())
        .collect();
    reported.sort_unstable();

    assert_eq!(visited, reported);
    // The empty list (1) and empty map (4) are skipped; the populated ones stay.
    assert_eq!(visited, vec![2, 3]);
}

#[test]
fn iter_set_fields_on_an_empty_message_yields_nothing() {
    let p = pool();
    let scalars_idx = p.message_index("reflect.test.Scalars").unwrap();
    let msg = DynamicMessage::new(Arc::clone(&p), scalars_idx);
    assert_eq!(msg.iter_set_fields().count(), 0);
}

/// Asserts that `iter_set_fields` yields exactly `expected`, in that order,
/// and that `for_each_set`, `.rev()` and a clone taken mid-iteration agree.
fn assert_iter_set_fields_yields(msg: &DynamicMessage, expected: &[u32]) {
    let forward: Vec<u32> = msg.iter_set_fields().map(|(fd, _)| fd.number()).collect();
    assert_eq!(forward, expected);

    let mut via_callback = Vec::new();
    msg.for_each_set(&mut |fd, _| via_callback.push(fd.number()));
    assert_eq!(via_callback, expected);

    let reversed: Vec<u32> = msg
        .iter_set_fields()
        .rev()
        .map(|(fd, _)| fd.number())
        .collect();
    let expected_reversed: Vec<u32> = expected.iter().rev().copied().collect();
    assert_eq!(reversed, expected_reversed);

    let mut partly_consumed = msg.iter_set_fields();
    assert_eq!(
        partly_consumed.next().map(|(fd, _)| fd.number()),
        expected.first().copied()
    );
    let from_clone: Vec<u32> = partly_consumed.clone().map(|(fd, _)| fd.number()).collect();
    let from_original: Vec<u32> = partly_consumed.map(|(fd, _)| fd.number()).collect();
    let rest = expected.get(1..).unwrap_or_default();
    assert_eq!(from_clone, rest);
    assert_eq!(from_original, rest);
}

#[test]
fn iter_set_fields_yields_present_fields_in_ascending_number_order() {
    let p = pool();

    // Fields are set in descending order so insertion order cannot pass.
    let scalars_idx = p.message_index("reflect.test.Scalars").unwrap();
    let md = p.message_by_name("reflect.test.Scalars").unwrap();
    let mut scalars = DynamicMessage::new(Arc::clone(&p), scalars_idx);
    // Explicit presence at the default: present.
    scalars.set(md.field(16).unwrap(), Value::I32(0));
    // Implicit presence at the default: absent.
    scalars.set(md.field(14).unwrap(), Value::String(String::new()));
    scalars.set(md.field(13).unwrap(), Value::Bool(false));
    scalars.set(md.field(3).unwrap(), Value::I32(0));
    // Implicit presence, non-default: present.
    scalars.set(md.field(4).unwrap(), Value::I64(7));
    scalars.set(md.field(1).unwrap(), Value::F64(1.5));
    assert_iter_set_fields_yields(&scalars, &[1, 4, 16]);

    let containers_idx = p.message_index("reflect.test.Containers").unwrap();
    let md = p.message_by_name("reflect.test.Containers").unwrap();
    let mut containers = DynamicMessage::new(Arc::clone(&p), containers_idx);
    let mut tags = MapValue::new();
    tags.insert(MapKey::String("k".into()), Value::I32(1));
    containers.set(
        md.field(7).unwrap(),
        Value::List(vec![Value::EnumNumber(1), Value::EnumNumber(2)]),
    );
    // Implicit-presence enum at its default (0): absent.
    containers.set(md.field(6).unwrap(), Value::EnumNumber(0));
    // Empty map and empty list: absent.
    containers.set(md.field(4).unwrap(), Value::Map(MapValue::new()));
    containers.set(md.field(3).unwrap(), Value::Map(tags));
    containers.set(
        md.field(2).unwrap(),
        Value::List(vec![Value::String("s".into())]),
    );
    containers.set(md.field(1).unwrap(), Value::List(Vec::new()));
    assert_iter_set_fields_yields(&containers, &[2, 3, 7]);
}

#[test]
fn iter_set_fields_items_outlive_the_iteration() {
    // A nested message collected from the iterator is read after the loop ends.
    let p = pool();
    let containers_idx = p.message_index("reflect.test.Containers").unwrap();
    let containers_md = p.message_by_name("reflect.test.Containers").unwrap();
    let inner_idx = p.message_index("reflect.test.Inner").unwrap();
    let inner_md = p.message_by_name("reflect.test.Inner").unwrap();

    let mut inner = DynamicMessage::new(Arc::clone(&p), inner_idx);
    inner.set(inner_md.field(1).unwrap(), Value::String("child".into()));

    let mut msg = DynamicMessage::new(Arc::clone(&p), containers_idx);
    msg.set(containers_md.field(5).unwrap(), Value::Message(inner));

    let worklist: Vec<_> = msg.iter_set_fields().collect();
    assert_eq!(worklist.len(), 1);

    let (fd, value) = worklist[0];
    assert_eq!(fd.number(), 5);
    let Value::Message(nested) = value else {
        panic!("expected a message value, got {value:?}");
    };
    match nested.get(inner_md.field(1).unwrap()) {
        ValueRef::String(s) => assert_eq!(s, "child"),
        other => panic!("expected a string, got {other:?}"),
    }
}

#[test]
fn which_oneof_resolves_set_member() {
    let p = pool();
    let oneof_idx = p.message_index("reflect.test.OneOf").unwrap();
    let md = p.message_by_name("reflect.test.OneOf").unwrap();
    let oneof = &md.oneofs()[0];

    // Empty message — no oneof member set.
    let empty = DynamicMessage::new(Arc::clone(&p), oneof_idx);
    assert!(empty.which_oneof(oneof).is_none());

    // Set one member.
    let mut msg = DynamicMessage::new(Arc::clone(&p), oneof_idx);
    msg.set(md.field(2).unwrap(), Value::String("hello".into()));
    let active = msg.which_oneof(oneof).expect("a member is set");
    assert_eq!(active.number(), 2);
    assert_eq!(active.name(), "text");

    // Switch to a different member — last write wins.
    msg.set(md.field(1).unwrap(), Value::I32(42));
    let active = msg.which_oneof(oneof).expect("a member is set");
    assert_eq!(active.number(), 1);
    assert_eq!(active.name(), "num");
}

#[test]
fn malformed_oneof_varint_preserves_previous_member() {
    // field 1 (num), followed by a varint with no terminating byte.
    assert_oneof_member_survives_decode_error(
        2,
        Value::String("Alice".into()),
        &[0x08, 0x80],
        DecodeError::UnexpectedEof,
    );
}

#[test]
fn truncated_oneof_message_preserves_previous_member() {
    // field 3 (msg), length 2, but only one payload byte is available.
    assert_oneof_member_survives_decode_error(
        2,
        Value::String("Alice".into()),
        &[0x1a, 0x02, 0x0a],
        DecodeError::UnexpectedEof,
    );
}

#[test]
fn wrong_oneof_group_terminator_preserves_previous_member() {
    // field 3 (msg) starts a group, then ends with field 2 instead of field 3.
    assert_oneof_member_survives_decode_error(
        2,
        Value::String("Alice".into()),
        &[0x1b, 0x08, 0x01, 0x14],
        DecodeError::InvalidEndGroup(2),
    );
}

#[test]
fn invalid_utf8_oneof_replacement_preserves_previous_member() {
    // field 2 (text) contains an invalid UTF-8 byte and replaces field 1.
    assert_oneof_member_survives_decode_error(
        1,
        Value::I32(42),
        &[0x12, 0x01, 0xff],
        DecodeError::InvalidUtf8,
    );
}

#[test]
fn unknown_fields_reachable_through_dyn_reflect_message() {
    // The PII-interceptor case: a recursive walk over `&dyn ReflectMessage`
    // must be able to reach the unknown fields of *nested* messages, not
    // just the root. `unknown_fields()` is on the trait for exactly this.
    use buffa::{UnknownFieldData, UnknownFields};

    let p = pool();
    let containers_idx = p.message_index("reflect.test.Containers").unwrap();
    let inner_idx = p.message_index("reflect.test.Inner").unwrap();
    let md = p.message_by_name("reflect.test.Containers").unwrap();

    // Build an Inner whose wire bytes carry a field its descriptor doesn't
    // declare (number 99, a string), then nest it in a Containers.
    let mut inner = DynamicMessage::new(Arc::clone(&p), inner_idx);
    inner.set(
        p.message(inner_idx).field(1).unwrap(),
        Value::String("known".into()),
    );
    let mut inner_bytes = inner.encode_to_vec();
    buffa::encoding::Tag::new(99, buffa::encoding::WireType::LengthDelimited)
        .encode(&mut inner_bytes);
    buffa::encoding::encode_varint(11, &mut inner_bytes);
    inner_bytes.extend_from_slice(b"555-12-3456");
    let inner_with_unknown =
        DynamicMessage::decode(Arc::clone(&p), inner_idx, &inner_bytes).unwrap();
    assert_eq!(inner_with_unknown.unknown_fields().len(), 1);

    let mut outer = DynamicMessage::new(Arc::clone(&p), containers_idx);
    outer.set(md.field(5).unwrap(), Value::Message(inner_with_unknown));

    // Walk through the trait object only — the way a generic interceptor
    // sees the message — and collect every length-delimited unknown payload
    // at any depth.
    fn collect_unknown_strings(msg: &dyn ReflectMessage, out: &mut Vec<String>) {
        for uf in msg.unknown_fields().iter() {
            if let UnknownFieldData::LengthDelimited(b) = &uf.data {
                if let Ok(s) = core::str::from_utf8(b) {
                    out.push(s.to_owned());
                }
            }
        }
        msg.for_each_set(&mut |_, v| {
            if let buffa_descriptor::reflect::ValueRef::Message(cow) = v {
                collect_unknown_strings(&*cow, out);
            }
        });
    }
    let mut found = Vec::new();
    collect_unknown_strings(&outer, &mut found);
    assert_eq!(found, vec!["555-12-3456".to_string()]);

    // The root itself has no unknown fields — only the nested Inner does —
    // so a non-recursive check would have missed the payload entirely.
    assert!(ReflectMessage::unknown_fields(&outer).is_empty());
    let _: &UnknownFields = outer.unknown_fields();
}

#[test]
fn field_mut_redacts_strings_at_any_depth() {
    // The mutating-interceptor use case: redact every string in a message
    // tree in place, through `&mut DynamicMessage`, without read-clone-set-back.
    use buffa_descriptor::FieldKind;

    let p = pool();
    let containers_idx = p.message_index("reflect.test.Containers").unwrap();
    let inner_idx = p.message_index("reflect.test.Inner").unwrap();
    let cmd = p.message_by_name("reflect.test.Containers").unwrap();
    let imd = p.message_by_name("reflect.test.Inner").unwrap();

    // strings (field 2, repeated string), nested.id (5→1), inners[].id (8→1).
    let mut nested = DynamicMessage::new(Arc::clone(&p), inner_idx);
    nested.set(imd.field(1).unwrap(), Value::String("secret-nested".into()));
    let mut elem = DynamicMessage::new(Arc::clone(&p), inner_idx);
    elem.set(imd.field(1).unwrap(), Value::String("secret-elem".into()));

    let mut msg = DynamicMessage::new(Arc::clone(&p), containers_idx);
    msg.set(
        cmd.field(2).unwrap(),
        Value::List(vec![Value::String("secret-top".into())]),
    );
    msg.set(cmd.field(5).unwrap(), Value::Message(nested));
    msg.set(
        cmd.field(8).unwrap(),
        Value::List(vec![Value::Message(elem)]),
    );

    redact_strings(&mut msg);

    // The descriptor-keyed `field_mut` entry point also mutates in place.
    if let Some(Value::List(items)) = msg.field_mut(cmd.field(2).unwrap()) {
        items.push(Value::String("appended".into()));
    }

    // Top-level repeated string redacted.
    let Some(Value::List(strings)) = msg.field_by_number(2) else {
        panic!("strings missing");
    };
    assert_eq!(strings[0], Value::String("[REDACTED]".into()));
    assert_eq!(strings[1], Value::String("appended".into()));
    // Nested singular message's string redacted in place.
    let Some(Value::Message(n)) = msg.field_by_number(5) else {
        panic!("nested missing");
    };
    assert_eq!(
        n.field_by_number(1),
        Some(&Value::String("[REDACTED]".into()))
    );
    // Repeated message element's string redacted in place.
    let Some(Value::List(items)) = msg.field_by_number(8) else {
        panic!("inners missing");
    };
    let Value::Message(e) = &items[0] else {
        panic!("elem not a message");
    };
    assert_eq!(
        e.field_by_number(1),
        Some(&Value::String("[REDACTED]".into()))
    );

    // Recursive redactor: clone the Arc pool so the descriptor borrow is
    // independent of the `&mut DynamicMessage` borrow.
    fn redact_strings(msg: &mut DynamicMessage) {
        let pool = Arc::clone(msg.pool());
        let md = pool.message(msg.message_index());
        for fd in md.fields() {
            let Some(value) = msg.field_by_number_mut(fd.number()) else {
                continue;
            };
            match fd.kind() {
                FieldKind::Singular(_) => redact_value(value),
                FieldKind::List(_) => {
                    if let Value::List(items) = value {
                        for v in items {
                            redact_value(v);
                        }
                    }
                }
                FieldKind::Map { .. } => {}
            }
        }
    }

    fn redact_value(v: &mut Value) {
        match v {
            Value::String(s) => *s = "[REDACTED]".into(),
            Value::Message(inner) => redact_strings(inner),
            _ => {}
        }
    }
}

#[test]
fn debug_output_redacts_debug_redact_fields() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::{Label, Type};
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FieldDescriptorProto, FieldOptions, FileDescriptorProto, FileDescriptorSet,
    };

    // Hand-built descriptor (rather than the shared protoc-compiled .fds) so
    // the `[debug_redact = true]` option is exercised without regenerating the
    // checked-in descriptor set.
    let file = FileDescriptorProto {
        name: Some("redact.proto".into()),
        package: Some("redact.test".into()),
        syntax: Some("proto3".into()),
        message_type: vec![DescriptorProto {
            name: Some("Credentials".into()),
            field: vec![
                FieldDescriptorProto {
                    name: Some("api_key".into()),
                    number: Some(1),
                    label: Some(Label::LABEL_OPTIONAL),
                    r#type: Some(Type::TYPE_STRING),
                    options: FieldOptions {
                        debug_redact: Some(true),
                        ..Default::default()
                    }
                    .into(),
                    ..Default::default()
                },
                FieldDescriptorProto {
                    name: Some("org_id".into()),
                    number: Some(2),
                    label: Some(Label::LABEL_OPTIONAL),
                    r#type: Some(Type::TYPE_STRING),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        ..Default::default()
    };
    let p = Arc::new(
        DescriptorPool::new(FileDescriptorSet {
            file: vec![file],
            ..Default::default()
        })
        .expect("pool builds from hand-built descriptor"),
    );

    let idx = p.message_index("redact.test.Credentials").unwrap();
    let md = p.message_by_name("redact.test.Credentials").unwrap();
    let mut msg = DynamicMessage::new(Arc::clone(&p), idx);
    msg.set(
        md.field(1).unwrap(),
        Value::String("sk-super-secret".into()),
    );
    msg.set(md.field(2).unwrap(), Value::String("org_123".into()));

    let out = format!("{msg:?}");
    assert!(
        !out.contains("sk-super-secret"),
        "redacted field leaked: {out}"
    );
    assert!(out.contains("[REDACTED]"), "placeholder missing: {out}");
    assert!(
        out.contains("org_123"),
        "unannotated field must still print: {out}"
    );
}

fn foreign_field_pool() -> Arc<DescriptorPool> {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::{Label, Type};
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let file = FileDescriptorProto {
        name: Some("foreign.proto".into()),
        package: Some("foreign.test".into()),
        syntax: Some("proto3".into()),
        message_type: vec![
            DescriptorProto {
                name: Some("Owner".into()),
                field: vec![FieldDescriptorProto {
                    name: Some("owned".into()),
                    number: Some(1),
                    label: Some(Label::LABEL_OPTIONAL),
                    r#type: Some(Type::TYPE_STRING),
                    ..Default::default()
                }],
                ..Default::default()
            },
            DescriptorProto {
                name: Some("Foreign".into()),
                field: vec![FieldDescriptorProto {
                    name: Some("alien".into()),
                    number: Some(1),
                    label: Some(Label::LABEL_OPTIONAL),
                    r#type: Some(Type::TYPE_STRING),
                    ..Default::default()
                }],
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    Arc::new(
        DescriptorPool::new(FileDescriptorSet {
            file: vec![file],
            ..Default::default()
        })
        .expect("pool builds from hand-built descriptor"),
    )
}

#[test]
fn try_set_and_try_clear_reject_foreign_field_descriptors() {
    let p = foreign_field_pool();
    let p2 = foreign_field_pool();
    let owner_idx = p.message_index("foreign.test.Owner").unwrap();
    let owner_md = p.message_by_name("foreign.test.Owner").unwrap();
    let owner_field = owner_md.field(1).unwrap();
    let foreign_same_pool = p
        .message_by_name("foreign.test.Foreign")
        .unwrap()
        .field(1)
        .unwrap();
    let foreign_other_pool = p2
        .message_by_name("foreign.test.Owner")
        .unwrap()
        .field(1)
        .unwrap();

    let mut msg = DynamicMessage::new(Arc::clone(&p), owner_idx);
    msg.try_set(owner_field, Value::String("kept".into()))
        .expect("owned field sets cleanly");

    let err = msg
        .try_set(foreign_same_pool, Value::String("wrong".into()))
        .unwrap_err();
    assert!(matches!(
        err,
        ReflectError::FieldNotMember {
            ref message,
            ref field_name,
            number,
        } if message == "foreign.test.Owner" && field_name == "alien" && number == 1
    ));
    assert_eq!(msg.field_by_number(1), Some(&Value::String("kept".into())));

    let err = msg.try_clear(foreign_other_pool).unwrap_err();
    assert!(matches!(
        err,
        ReflectError::FieldNotMember {
            ref message,
            ref field_name,
            number,
        } if message == "foreign.test.Owner" && field_name == "owned" && number == 1
    ));
    assert_eq!(msg.field_by_number(1), Some(&Value::String("kept".into())));

    msg.try_clear(owner_field)
        .expect("owned field clears cleanly");
    assert_eq!(msg.field_by_number(1), None);
}

#[test]
#[should_panic(expected = "is not a member of foreign.test.Owner")]
fn set_panics_on_foreign_field_descriptor() {
    let p = foreign_field_pool();
    let owner_idx = p.message_index("foreign.test.Owner").unwrap();
    let foreign = p
        .message_by_name("foreign.test.Foreign")
        .unwrap()
        .field(1)
        .unwrap();

    let mut msg = DynamicMessage::new(Arc::clone(&p), owner_idx);
    msg.set(foreign, Value::String("boom".into()));
}

// ── Cross-pool message values (issue #297) ─────────────────────────────────

/// A nested message built against a *different* pool instance of the same
/// schema is re-homed on `set`, not rejected — the adoption rule documented on
/// `ReflectMessageMut::try_set`. Two pools decoded from the same bytes stand in
/// for the cross-crate shape, where the nested type's pool is its defining
/// crate's.
#[test]
fn set_rehomes_singular_message_from_a_foreign_pool() {
    let parent_pool = pool();
    let foreign_pool = pool(); // same bytes, different Arc — the cross-crate shape

    let containers = parent_pool
        .message_by_name("reflect.test.Containers")
        .unwrap();
    let inner_idx = foreign_pool.message_index("reflect.test.Inner").unwrap();
    let foreign_inner_md = foreign_pool.message_by_name("reflect.test.Inner").unwrap();

    let mut foreign_inner = DynamicMessage::new(Arc::clone(&foreign_pool), inner_idx);
    foreign_inner.set(foreign_inner_md.field(2).unwrap(), Value::I32(7));

    let mut parent = DynamicMessage::new(
        Arc::clone(&parent_pool),
        parent_pool
            .message_index("reflect.test.Containers")
            .unwrap(),
    );
    parent
        .try_set(containers.field(5).unwrap(), Value::Message(foreign_inner))
        .expect("a same-schema message from another pool is re-homed, not rejected");

    // Stored value is now homed in the parent's pool, and survives a round-trip.
    let Some(Value::Message(stored)) = parent.field_by_number(5) else {
        panic!("nested field not set");
    };
    assert!(
        Arc::ptr_eq(stored.pool(), &parent_pool),
        "re-homed into parent pool"
    );
    let bytes = parent.encode_to_vec();
    let back = DynamicMessage::decode(
        Arc::clone(&parent_pool),
        parent_pool
            .message_index("reflect.test.Containers")
            .unwrap(),
        &bytes,
    )
    .unwrap();
    assert_eq!(back, parent);
}

/// The same re-homing applies inside repeated and map fields — a vtable walk
/// surfaces those elements through `ValueRef::to_owned` too.
#[test]
fn set_rehomes_message_elements_in_lists_and_maps() {
    let parent_pool = pool();
    let foreign_pool = pool();

    let containers = parent_pool
        .message_by_name("reflect.test.Containers")
        .unwrap();
    let inner_idx = foreign_pool.message_index("reflect.test.Inner").unwrap();
    let foreign_inner_md = foreign_pool.message_by_name("reflect.test.Inner").unwrap();

    let mut foreign_inner = DynamicMessage::new(Arc::clone(&foreign_pool), inner_idx);
    foreign_inner.set(foreign_inner_md.field(2).unwrap(), Value::I32(9));

    let mut parent = DynamicMessage::new(
        Arc::clone(&parent_pool),
        parent_pool
            .message_index("reflect.test.Containers")
            .unwrap(),
    );

    parent
        .try_set(
            containers.field(8).unwrap(),
            Value::List(vec![Value::Message(foreign_inner.clone())]),
        )
        .expect("foreign list element is re-homed");
    parent
        .try_set(
            containers.field(4).unwrap(),
            Value::Map(MapValue::from_entries(vec![(
                MapKey::I32(1),
                Value::Message(foreign_inner),
            )])),
        )
        .expect("foreign map value is re-homed");

    let bytes = parent.encode_to_vec();
    let back = DynamicMessage::decode(
        Arc::clone(&parent_pool),
        parent_pool
            .message_index("reflect.test.Containers")
            .unwrap(),
        &bytes,
    )
    .unwrap();
    assert_eq!(back, parent);
}

/// Re-homing is keyed on the message's full name: a *different* message type
/// from another pool is still rejected, so #272's validation keeps its teeth.
#[test]
fn set_still_rejects_a_different_message_type_from_a_foreign_pool() {
    let parent_pool = pool();
    let foreign_pool = pool();

    let containers = parent_pool
        .message_by_name("reflect.test.Containers")
        .unwrap();
    let scalars_idx = foreign_pool.message_index("reflect.test.Scalars").unwrap();
    let wrong_type = DynamicMessage::new(Arc::clone(&foreign_pool), scalars_idx);

    let err = parent_pool
        .message_index("reflect.test.Containers")
        .map(|idx| DynamicMessage::new(Arc::clone(&parent_pool), idx))
        .unwrap()
        .try_set(containers.field(5).unwrap(), Value::Message(wrong_type))
        .expect_err("Scalars is not an Inner, whatever pool it came from");
    assert!(matches!(err, ReflectError::WrongValueKind { .. }));
}

/// Two pools that disagree about a same-named type reinterpret the value's
/// bytes against the target's schema, exactly as if they had arrived from a
/// peer built on the other schema: what the target does not recognize lands in
/// unknown fields and is re-emitted on the next encode. Adoption is keyed on
/// the full name, so this is the documented consequence of taking equal names
/// to mean equal schemas — nothing is lost, but a field whose type is not
/// wire-compatible reads as unset rather than raising.
#[test]
fn set_reinterprets_a_same_named_message_whose_schema_diverges() {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::{Label, Type};
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    // `skew.Holder{ skew.Payload sub = 1 }`, with Payload.v typed per `v_type`
    // and an optional field 7 the other side may not know.
    let build = |v_type: Type, with_extra: bool| {
        let mut fields = vec![FieldDescriptorProto {
            name: Some("v".into()),
            number: Some(1),
            label: Some(Label::LABEL_OPTIONAL),
            r#type: Some(v_type),
            ..Default::default()
        }];
        if with_extra {
            fields.push(FieldDescriptorProto {
                name: Some("extra".into()),
                number: Some(7),
                label: Some(Label::LABEL_OPTIONAL),
                r#type: Some(Type::TYPE_STRING),
                ..Default::default()
            });
        }
        let file = FileDescriptorProto {
            name: Some("skew.proto".into()),
            package: Some("skew".into()),
            syntax: Some("proto3".into()),
            message_type: vec![
                DescriptorProto {
                    name: Some("Holder".into()),
                    field: vec![FieldDescriptorProto {
                        name: Some("sub".into()),
                        number: Some(1),
                        label: Some(Label::LABEL_OPTIONAL),
                        r#type: Some(Type::TYPE_MESSAGE),
                        type_name: Some(".skew.Payload".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                DescriptorProto {
                    name: Some("Payload".into()),
                    field: fields,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        Arc::new(
            DescriptorPool::new(FileDescriptorSet {
                file: vec![file],
                ..Default::default()
            })
            .expect("pool builds from hand-built descriptor"),
        )
    };

    let adopt = |target: &Arc<DescriptorPool>, payload: DynamicMessage| {
        let holder_md = target.message_by_name("skew.Holder").unwrap();
        let mut holder = DynamicMessage::new(
            Arc::clone(target),
            target.message_index("skew.Holder").unwrap(),
        );
        holder
            .try_set(holder_md.field(1).unwrap(), Value::Message(payload))
            .expect("same full name is the adoption key, whatever the schema says");
        let Some(Value::Message(stored)) = holder.field_by_number(1) else {
            panic!("nested field not set");
        };
        stored.clone()
    };

    let payload_of = |p: &Arc<DescriptorPool>, v: Value| {
        let md = p.message_by_name("skew.Payload").unwrap();
        let mut m = DynamicMessage::new(Arc::clone(p), p.message_index("skew.Payload").unwrap());
        m.try_set(md.field(1).unwrap(), v).unwrap();
        m
    };

    // Wire-compatible types are reinterpreted, as protobuf itself defines them
    // to be: an int32 read against an int64 field is that same value.
    let stored = adopt(
        &build(Type::TYPE_INT64, false),
        payload_of(&build(Type::TYPE_INT32, false), Value::I32(-1)),
    );
    assert_eq!(stored.field_by_number(1), Some(&Value::I64(-1)));

    // A wire-incompatible type is not an error: the bytes go to unknown fields,
    // so the field reads unset and the value survives the next encode.
    let stored = adopt(
        &build(Type::TYPE_INT32, false),
        payload_of(&build(Type::TYPE_STRING, false), Value::String("hi".into())),
    );
    assert_eq!(stored.field_by_number(1), None, "not readable as an int32");
    assert_eq!(stored.unknown_fields().iter().count(), 1, "kept verbatim");

    // A field the target's schema lacks likewise round-trips intact.
    let src = build(Type::TYPE_INT32, true);
    let src_md = src.message_by_name("skew.Payload").unwrap();
    let mut rich =
        DynamicMessage::new(Arc::clone(&src), src.message_index("skew.Payload").unwrap());
    rich.try_set(src_md.field(1).unwrap(), Value::I32(5))
        .unwrap();
    rich.try_set(src_md.field(7).unwrap(), Value::String("keepme".into()))
        .unwrap();
    let stored = adopt(&build(Type::TYPE_INT32, false), rich);
    assert_eq!(stored.field_by_number(1), Some(&Value::I32(5)));
    let bytes = stored.encode_to_vec();
    assert!(
        bytes.windows(6).any(|w| w == b"keepme"),
        "the field this pool cannot name is re-emitted intact"
    );
}

/// `decode_with_options` is the escape hatch for bytes this process produced
/// itself, where the untrusted-input defaults can only reject work already
/// paid for. It has to honour the supplied limits in both directions.
#[test]
fn decode_with_options_honours_the_supplied_limits() {
    use buffa::DecodeOptions;

    let p = pool();
    let idx = p.message_index("reflect.test.Containers").unwrap();

    // `children` is map<int32, Inner>; an empty entry is 2 wire bytes.
    let mut wire = Vec::new();
    for _ in 0..2000 {
        wire.push((4 << 3) | 2);
        wire.push(0x00);
    }

    let tight = DecodeOptions::new().with_element_memory_limit(64);
    assert!(
        matches!(
            DynamicMessage::decode_with_options(Arc::clone(&p), idx, &wire, &tight),
            Err(buffa::DecodeError::ElementMemoryLimitExceeded)
        ),
        "a tightened budget must be enforced"
    );

    let loose = DecodeOptions::new().with_element_memory_limit(usize::MAX);
    let msg = DynamicMessage::decode_with_options(Arc::clone(&p), idx, &wire, &loose)
        .expect("a lifted budget accepts the same bytes");
    // Every entry carried the default key, so they collapse to one.
    assert!(msg.field_by_number(4).is_some());

    // And the default entry point still applies the defaults.
    assert!(DynamicMessage::decode(Arc::clone(&p), idx, &wire).is_ok());
}

/// A map entry whose value is a message costs exactly one recursion level, the
/// same as the owned and view decoders spend. Charging two made this decoder
/// reject nesting the other two accept, which surfaced as a panic in the
/// infallible `ReflectMessage::to_dynamic`.
#[test]
fn a_message_valued_map_entry_costs_one_recursion_level() {
    use buffa::DecodeOptions;

    let p = pool();
    let idx = p.message_index("reflect.test.Containers").unwrap();

    // children[0] = Inner{} — one map entry holding an empty message value.
    // Entry body: key tag+varint (field 1), value tag+len (field 2).
    let entry = [0x08u8, 0x00, 0x12, 0x00];
    let mut wire = vec![(4 << 3) | 2, entry.len() as u8];
    wire.extend_from_slice(&entry);

    // One level is enough: the entry itself is not charged, and the message
    // value descends exactly once. Two would mean this decoder rejects
    // nesting the owned and view decoders accept.
    let one = DecodeOptions::new().with_recursion_limit(1);
    assert!(
        DynamicMessage::decode_with_options(Arc::clone(&p), idx, &wire, &one).is_ok(),
        "a message-valued map entry must cost exactly one recursion level"
    );

    // Still bounded, though — the level is spent, not skipped.
    let none = DecodeOptions::new().with_recursion_limit(0);
    assert!(
        matches!(
            DynamicMessage::decode_with_options(Arc::clone(&p), idx, &wire, &none),
            Err(buffa::DecodeError::RecursionLimitExceeded)
        ),
        "the value's descent must still be charged"
    );
}

/// A local helper: `count` elements of value 0 in field `number`, packed.
fn packed_zeros(number: u32, count: usize) -> Vec<u8> {
    use buffa::encoding::{encode_varint, Tag, WireType};
    let mut wire = Vec::new();
    Tag::new(number, WireType::LengthDelimited).encode(&mut wire);
    encode_varint(count as u64, &mut wire);
    wire.resize(wire.len() + count, 0x00);
    wire
}

/// `count` elements of value 0 in field `number`, one tag each.
fn unpacked_zeros(number: u32, count: usize) -> Vec<u8> {
    use buffa::encoding::{Tag, WireType};
    let mut wire = Vec::new();
    for _ in 0..count {
        Tag::new(number, WireType::Varint).encode(&mut wire);
        wire.push(0x00);
    }
    wire
}

/// How many elements it takes to overshoot the default budget four times.
fn overshoot(per_element: usize) -> usize {
    4 * buffa::DEFAULT_ELEMENT_MEMORY_LIMIT / per_element
}

/// Packed scalars are exempt from the element-memory budget in the generated
/// and view decoders, where a 1-byte varint becomes a 4-byte `i32`. The
/// reflective decoder stores every element as a 64-byte `Value` instead — a
/// 64x ratio rather than 4x — so the exemption does not carry over.
#[test]
fn reflective_packed_scalars_are_charged_element_memory() {
    let p = pool();
    let idx = p.message_index("reflect.test.Containers").unwrap();
    let value_size = core::mem::size_of::<buffa_descriptor::reflect::Value>();

    // field 1 = packed_ints
    let wire = packed_zeros(1, overshoot(value_size));
    assert!(
        matches!(
            DynamicMessage::decode(Arc::clone(&p), idx, &wire),
            Err(buffa::DecodeError::ElementMemoryLimitExceeded)
        ),
        "a packed run that materializes 4x the budget must be rejected"
    );

    // The bound is a ceiling, not a wall.
    let small = packed_zeros(1, 3);
    let msg = DynamicMessage::decode(Arc::clone(&p), idx, &small).expect("ordinary packed decodes");
    assert!(msg.field_by_number(1).is_some());
}

/// `merge_closed_enum_list` and `merge_closed_enum_map_field` are separate
/// implementations of repeated and map decode, reached when the element type
/// is a closed enum. Each has to charge what its generic sibling charges.
/// Value 0 is declared, so these land in the list rather than being diverted
/// to unknowns, which are separately count-limited.
#[test]
fn reflective_closed_enum_elements_are_charged_element_memory() {
    let p = pool();
    let idx = p.message_index("reflect.closed.Contexts").unwrap();
    let value_size = core::mem::size_of::<buffa_descriptor::reflect::Value>();
    let entry_size = core::mem::size_of::<buffa_descriptor::reflect::MapKey>() + value_size;

    // field 3 = packed closed enum.
    let packed = packed_zeros(3, overshoot(value_size));
    assert!(
        matches!(
            DynamicMessage::decode(Arc::clone(&p), idx, &packed),
            Err(buffa::DecodeError::ElementMemoryLimitExceeded)
        ),
        "the packed closed-enum arm must charge"
    );

    // field 2 = unpacked closed enum, two wire bytes per element.
    let unpacked = unpacked_zeros(2, overshoot(value_size));
    assert!(
        matches!(
            DynamicMessage::decode(Arc::clone(&p), idx, &unpacked),
            Err(buffa::DecodeError::ElementMemoryLimitExceeded)
        ),
        "the unpacked closed-enum arm must charge too"
    );

    // field 5 = map<string, Status>. An empty entry defaults both halves.
    let mut map_wire = Vec::new();
    for _ in 0..overshoot(entry_size) {
        map_wire.push((5 << 3) | 2);
        map_wire.push(0x00);
    }
    assert!(
        matches!(
            DynamicMessage::decode(Arc::clone(&p), idx, &map_wire),
            Err(buffa::DecodeError::ElementMemoryLimitExceeded)
        ),
        "the closed-enum map path must charge what the generic map path charges"
    );
}

/// `fixedw.Packed { repeated fixed32 narrow = 1; repeated double wide = 2; }`.
/// The protoc-compiled test schema has no repeated fixed-width field.
fn fixed_width_pool() -> Arc<DescriptorPool> {
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::{Label, Type};
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let repeated = |name: &str, number: i32, r#type: Type| FieldDescriptorProto {
        name: Some(name.into()),
        number: Some(number),
        label: Some(Label::LABEL_REPEATED),
        r#type: Some(r#type),
        ..Default::default()
    };
    let file = FileDescriptorProto {
        name: Some("fixedw.proto".into()),
        package: Some("fixedw".into()),
        syntax: Some("proto3".into()),
        message_type: vec![DescriptorProto {
            name: Some("Packed".into()),
            field: vec![
                repeated("narrow", 1, Type::TYPE_FIXED32),
                repeated("wide", 2, Type::TYPE_DOUBLE),
            ],
            ..Default::default()
        }],
        ..Default::default()
    };
    Arc::new(
        DescriptorPool::new(FileDescriptorSet {
            file: vec![file],
            ..Default::default()
        })
        .expect("pool builds from hand-built descriptor"),
    )
}

/// One packed record for field `number` whose payload is `payload` verbatim.
fn packed_record(number: u32, payload: &[u8]) -> Vec<u8> {
    let mut wire = Vec::new();
    Tag::new(number, WireType::LengthDelimited).encode(&mut wire);
    encode_varint(payload.len() as u64, &mut wire);
    wire.extend_from_slice(payload);
    wire
}

/// A packed fixed-width payload states its element count up front, and each
/// element becomes a `Value` several times its wire size. The up-front
/// reservation has to stay inside the element-memory budget just as the
/// per-element charge does.
#[test]
fn packed_fixed_width_reservation_is_capped_by_element_memory() {
    use buffa::DecodeOptions;

    let p = fixed_width_pool();
    let idx = p.message_index("fixedw.Packed").unwrap();
    let value_size = core::mem::size_of::<Value>();
    let budget_elements = 16;
    let opts = DecodeOptions::new().with_element_memory_limit(budget_elements * value_size);

    for (number, width) in [(1, 4), (2, 8)] {
        let wire = packed_record(number, &vec![0u8; 1000 * width]);
        // `merge_with_options` leaves what it decoded in place on error, which
        // is what makes the list's capacity observable.
        let mut msg = DynamicMessage::new(Arc::clone(&p), idx);
        assert_eq!(
            msg.merge_with_options(&wire, &opts),
            Err(DecodeError::ElementMemoryLimitExceeded),
            "field {number}"
        );
        let Some(Value::List(list)) = msg.field_by_number(number) else {
            panic!("field {number} holds the elements decoded before the limit");
        };
        assert_eq!(list.len(), budget_elements, "field {number}");
        // `Vec` may round a reservation up, so allow amortized growth's
        // factor of two. An unclamped reservation would be 1000 elements.
        assert!(
            list.capacity() <= 2 * budget_elements,
            "field {number}: reserved {} elements under a budget of {budget_elements}",
            list.capacity()
        );
    }
}

#[test]
fn packed_fixed_width_records_for_one_field_concatenate() {
    let p = fixed_width_pool();
    let idx = p.message_index("fixedw.Packed").unwrap();

    let first: Vec<u8> = [1u32, 2].iter().flat_map(|v| v.to_le_bytes()).collect();
    let second: Vec<u8> = [3u32, 4, 5].iter().flat_map(|v| v.to_le_bytes()).collect();
    let mut wire = packed_record(1, &first);
    wire.extend(packed_record(1, &second));
    wire.extend(packed_record(2, &1.5f64.to_le_bytes()));
    wire.extend(packed_record(2, &(-2.5f64).to_le_bytes()));

    let msg = DynamicMessage::decode(Arc::clone(&p), idx, &wire).unwrap();
    assert_eq!(
        msg.field_by_number(1),
        Some(&Value::List((1..=5).map(Value::U32).collect()))
    );
    assert_eq!(
        msg.field_by_number(2),
        Some(&Value::List(vec![Value::F64(1.5), Value::F64(-2.5)]))
    );
}

/// A payload that is not a whole number of elements decodes the complete
/// elements and then runs out of bytes inside the last one.
#[test]
fn packed_fixed_width_payload_with_a_partial_element_is_eof() {
    let p = fixed_width_pool();
    let idx = p.message_index("fixedw.Packed").unwrap();

    for (number, len) in [(1, 6), (1, 3), (2, 12), (2, 7)] {
        let wire = packed_record(number, &vec![0u8; len]);
        assert_eq!(
            DynamicMessage::decode(Arc::clone(&p), idx, &wire).err(),
            Some(DecodeError::UnexpectedEof),
            "field {number}, {len}-byte payload"
        );
    }
}

#[test]
fn packed_closed_enum_keeps_valid_values_before_truncated_varint() {
    let p = pool();
    let idx = p.message_index("reflect.closed.Contexts").unwrap();
    let mut msg = DynamicMessage::new(Arc::clone(&p), idx);
    msg.merge(&packed_field(3, &[0])).unwrap();

    let mut wire = Vec::new();
    Tag::new(3, WireType::LengthDelimited).encode(&mut wire);
    encode_varint(2, &mut wire);
    wire.extend_from_slice(&[1, 0x80]);

    assert_eq!(msg.merge(&wire), Err(DecodeError::UnexpectedEof));
    assert_eq!(
        msg.field_by_number(3),
        Some(&Value::List(vec![
            Value::EnumNumber(0),
            Value::EnumNumber(1)
        ]))
    );
}

#[test]
fn decode_of_a_large_oneof_is_linear_in_its_members() {
    use buffa::encoding::{encode_varint, Tag, WireType};
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::{Label, Type};
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet,
        OneofDescriptorProto,
    };
    use std::time::{Duration, Instant};

    const MEMBERS: u32 = 18_000;
    let set = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("large_oneof.proto".into()),
            syntax: Some("proto3".into()),
            message_type: vec![DescriptorProto {
                name: Some("Large".into()),
                field: (1..=MEMBERS)
                    .map(|n| FieldDescriptorProto {
                        name: Some(format!("f{n}")),
                        number: Some(n as i32),
                        label: Some(Label::LABEL_OPTIONAL),
                        r#type: Some(Type::TYPE_BOOL),
                        oneof_index: Some(0),
                        ..Default::default()
                    })
                    .collect(),
                oneof_decl: vec![OneofDescriptorProto {
                    name: Some("one".into()),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    let pool = Arc::new(DescriptorPool::new(set).unwrap());
    let idx = pool.message_index("Large").unwrap();
    let mut wire = Vec::new();
    // Each member in turn, so that each one replaces the last.
    for n in 1..=MEMBERS {
        Tag::new(n, WireType::Varint).encode(&mut wire);
        encode_varint(1, &mut wire);
    }
    let start = Instant::now();
    let message = DynamicMessage::decode(pool, idx, &wire).unwrap();
    let took = start.elapsed();
    assert!(message.field_by_number(MEMBERS).is_some());
    assert!(message.field_by_number(MEMBERS - 1).is_none());
    // Some milliseconds, or seconds if each record looks up every member.
    assert!(took < Duration::from_secs(1));
}

/// Reflective map decode must not be quadratic in the entry count.
///
/// `MapValue` is a sorted `Vec`, so a sorted insert per wire entry shifts the
/// tail each time. Entries arriving in *descending* key order then land at
/// index 0 every time, and the decode moves `O(n^2)` bytes — a few megabytes
/// of wire turning into minutes of `memmove`. Ascending order is O(1)
/// amortized and hides it completely, so the order is the whole test.
///
/// Timing would flake in CI, so this measures the wall-clock ratio between
/// the two orders rather than an absolute: with a batched decode they are
/// within a small factor, and with a per-entry sorted insert the descending
/// case is orders of magnitude worse.
#[test]
fn reflective_map_decode_is_not_quadratic_in_entry_order() {
    use buffa::encoding::{encode_varint, Tag, WireType};
    use std::time::Instant;

    let p = pool();
    let idx = p.message_index("reflect.test.Containers").unwrap();

    // field 3 is map<string, int32>; build N entries with distinct keys.
    let build = |keys: Box<dyn Iterator<Item = usize>>| {
        let mut wire = Vec::new();
        for k in keys {
            let key = format!("k{k:08}");
            let mut entry = Vec::new();
            Tag::new(1, WireType::LengthDelimited).encode(&mut entry);
            buffa::types::encode_string(&key, &mut entry);
            Tag::new(2, WireType::Varint).encode(&mut entry);
            encode_varint(1, &mut entry);
            Tag::new(3, WireType::LengthDelimited).encode(&mut wire);
            encode_varint(entry.len() as u64, &mut wire);
            wire.extend_from_slice(&entry);
        }
        wire
    };

    const N: usize = 20_000;
    let ascending = build(Box::new(0..N));
    let descending = build(Box::new((0..N).rev()));

    let time = |wire: &[u8]| {
        let t = Instant::now();
        let m = DynamicMessage::decode(Arc::clone(&p), idx, wire).expect("decodes");
        let d = t.elapsed();
        assert_eq!(
            m.field_by_number(3).map(|v| match v {
                Value::Map(m) => m.len(),
                _ => 0,
            }),
            Some(N),
            "every distinct key must survive"
        );
        d
    };

    let asc = time(&ascending);
    let desc = time(&descending);

    // An absolute bound rather than a ratio against `asc`. Both orders are
    // now linear and finish in milliseconds, so a ratio would flake the
    // moment a shared runner stalls the second run — while the quadratic
    // version takes minutes at this size, leaving enormous headroom under a
    // few seconds. A slow runner cannot reach the bound; a regression cannot
    // stay under it.
    assert!(
        desc < core::time::Duration::from_secs(5),
        "descending-key decode of {N} entries took {desc:?} (ascending {asc:?}); \
         a per-entry sorted insert is quadratic in this order"
    );
}

/// A pool with `google.protobuf.Value`.
fn value_pool() -> Arc<DescriptorPool> {
    let fds = include_bytes!("protos/json_struct_test.fds");
    Arc::new(DescriptorPool::decode(fds).expect("pool"))
}

fn length_delimited_field(number: u32, payload: &[u8]) -> Vec<u8> {
    use buffa::encoding::{Tag, WireType};

    let mut wire = Vec::new();
    Tag::new(number, WireType::LengthDelimited).encode(&mut wire);
    buffa::types::encode_bytes(payload, &mut wire);
    wire
}

/// A singular message can arrive in many pieces. Its maps are sorted once, when
/// the message that holds it is complete: the root, a list element or a map value.
#[test]
fn maps_of_a_message_in_pieces_are_sorted_once() {
    use length_delimited_field as field;
    use std::time::{Duration, Instant};

    // A `Value` whose `struct_value` arrives in one piece per map entry.
    fn value(keys: impl Iterator<Item = usize>) -> Vec<u8> {
        keys.flat_map(|k| field(5, &field(1, &field(1, format!("{k:08}").as_bytes()))))
            .collect()
    }

    let pool = value_pool();
    let idx = pool.message_index("google.protobuf.Value").unwrap();
    let decode = |wire: &[u8]| DynamicMessage::decode(Arc::clone(&pool), idx, wire).unwrap();

    let in_list = |v: Vec<u8>| field(6, &field(1, &v));
    let in_map = |v: Vec<u8>| field(5, &field(1, &field(2, &v)));
    for hold in [&|v| v, &in_list, &in_map] as [&dyn Fn(Vec<u8>) -> Vec<u8>; 3] {
        assert_eq!(
            decode(&hold(value((0..9).rev()))).encode_to_vec(),
            decode(&hold(value(0..9))).encode_to_vec(),
        );
    }

    // Milliseconds, or minutes with a sort for each piece.
    let wire = value((0..40_000).rev());
    let start = Instant::now();
    decode(&wire);
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[test]
fn encode_is_linear_in_nesting_depth() {
    use std::time::{Duration, Instant};

    // A list of 500,000 empty `Value`s in 45 further lists of one `Value` each.
    let mut wire = [0x0a, 0x00].repeat(500_000);
    for _ in 0..45 {
        wire = length_delimited_field(1, &length_delimited_field(6, &wire));
    }
    let pool = value_pool();
    let idx = pool.message_index("google.protobuf.ListValue").unwrap();
    let list = DynamicMessage::decode(pool, idx, &wire).unwrap();
    let start = Instant::now();
    assert_eq!(list.encode_to_vec(), wire);
    // Under a second, or many if each level measures what is below it.
    assert!(start.elapsed() < Duration::from_secs(3));
}

/// A map inside a *group*-encoded message is normalized too.
///
/// Map entries are appended unsorted during a decode and sorted once at the
/// end. If that pass skipped a group, a map decoded inside one would escape
/// unsorted and its binary-search lookups would silently miss keys that are
/// present.
///
/// The descriptor is built by hand rather than compiled, because no checked-in
/// test proto pairs a group with a map.
#[test]
fn a_map_inside_a_group_is_normalized() {
    use buffa::encoding::{encode_varint, Tag, WireType};
    use buffa_descriptor::generated::descriptor::field_descriptor_proto::{Label, Type};
    use buffa_descriptor::generated::descriptor::{
        DescriptorProto, FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet,
        MessageOptions,
    };

    fn field(name: &str, number: i32, label: Label, ty: Type) -> FieldDescriptorProto {
        FieldDescriptorProto {
            name: Some(name.to_string()),
            number: Some(number),
            label: Some(label),
            r#type: Some(ty),
            ..Default::default()
        }
    }

    // map<int32, int32> is a repeated message field whose entry type carries
    // the map_entry option.
    let entry = DescriptorProto {
        name: Some("MEntry".to_string()),
        field: vec![
            field("key", 1, Label::LABEL_OPTIONAL, Type::TYPE_INT32),
            field("value", 2, Label::LABEL_OPTIONAL, Type::TYPE_INT32),
        ],
        options: MessageOptions {
            map_entry: Some(true),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    };
    let mut map_field = field("m", 1, Label::LABEL_REPEATED, Type::TYPE_MESSAGE);
    map_field.type_name = Some(".g.Outer.TheGroup.MEntry".to_string());

    let group = DescriptorProto {
        name: Some("TheGroup".to_string()),
        field: vec![map_field],
        nested_type: vec![entry],
        ..Default::default()
    };
    let mut group_field = field("thegroup", 7, Label::LABEL_OPTIONAL, Type::TYPE_GROUP);
    group_field.type_name = Some(".g.Outer.TheGroup".to_string());

    let outer = DescriptorProto {
        name: Some("Outer".to_string()),
        field: vec![group_field],
        nested_type: vec![group],
        ..Default::default()
    };
    let pool = Arc::new(
        buffa_descriptor::DescriptorPool::new(FileDescriptorSet {
            file: vec![FileDescriptorProto {
                name: Some("g.proto".to_string()),
                package: Some("g".to_string()),
                syntax: Some("proto2".to_string()),
                message_type: vec![outer],
                ..Default::default()
            }],
            ..Default::default()
        })
        .expect("pool builds"),
    );
    let idx = pool.message_index("g.Outer").unwrap();

    // Group-framed body holding map entries in *descending* key order, which
    // is the order an unsorted append leaves visibly wrong.
    let mut wire = Vec::new();
    Tag::new(7, WireType::StartGroup).encode(&mut wire);
    for k in (0..64i64).rev() {
        let mut e = Vec::new();
        Tag::new(1, WireType::Varint).encode(&mut e);
        encode_varint(k as u64, &mut e);
        Tag::new(2, WireType::Varint).encode(&mut e);
        encode_varint((k * 10) as u64, &mut e);
        Tag::new(1, WireType::LengthDelimited).encode(&mut wire);
        encode_varint(e.len() as u64, &mut wire);
        wire.extend_from_slice(&e);
    }
    Tag::new(7, WireType::EndGroup).encode(&mut wire);

    let msg = DynamicMessage::decode(Arc::clone(&pool), idx, &wire).expect("group decodes");
    let Some(Value::Message(inner)) = msg.field_by_number(7) else {
        panic!("group field missing");
    };
    let Some(Value::Map(m)) = inner.field_by_number(1) else {
        panic!("map field missing");
    };
    assert_eq!(m.len(), 64, "every distinct key survives");
    // The lookups are binary searches, so they only work on a sorted map.
    for k in 0..64i64 {
        assert_eq!(
            m.get(&MapKey::I32(k as i32)),
            Some(&Value::I32((k * 10) as i32)),
            "key {k} must be findable after a group decode"
        );
    }
}

// ── Unset message fields ────────────────────────────────────────────────────

/// `get()` on message field `number` of `msg`, which must be message-typed.
fn get_message(msg: &dyn ReflectMessage, number: u32) -> ReflectCow<'_> {
    let fd = msg
        .message_descriptor()
        .field(number)
        .expect("field declared");
    match msg.get(fd) {
        ValueRef::Message(cow) => cow,
        other => panic!("field {number} is not a message: {other:?}"),
    }
}

#[test]
fn unset_message_field_reads_as_a_borrowed_empty_message() {
    let p = pool();
    let inner_idx = p.message_index("reflect.test.Inner").unwrap();
    let nested_fd = p
        .message_by_name("reflect.test.Containers")
        .unwrap()
        .field(5)
        .unwrap();
    let mut msg = DynamicMessage::new_by_name(Arc::clone(&p), "reflect.test.Containers").unwrap();
    let count = Arc::strong_count(&p);

    let cow = get_message(&msg, 5);
    assert!(matches!(cow, ReflectCow::Empty(_)));
    assert_eq!(
        Arc::strong_count(&p),
        count,
        "get() must not clone the pool"
    );

    let inner: &dyn ReflectMessage = &*cow;
    let imd = inner.message_descriptor();
    assert_eq!(imd.full_name(), "reflect.test.Inner");
    assert!(Arc::ptr_eq(inner.pool(), &p));
    assert!(inner.unknown_fields().is_empty());
    assert!(imd.fields().iter().all(|fd| !inner.has(fd)));
    assert!(matches!(
        inner.get(imd.field(1).unwrap()),
        ValueRef::String("")
    ));
    assert!(matches!(inner.get(imd.field(2).unwrap()), ValueRef::I32(0)));
    let empty = DynamicMessage::new(Arc::clone(&p), inner_idx);
    assert_eq!(cow.to_dynamic(), empty);

    // Materializing the default and setting it makes the field present.
    let owned = msg.get(nested_fd).to_owned();
    assert_eq!(owned, Value::Message(empty));
    msg.set(nested_fd, owned);
    assert!(msg.has(nested_fd));
    assert!(matches!(get_message(&msg, 5), ReflectCow::Borrowed(_)));
}

#[test]
fn empty_message_reads_nest_and_do_not_keep_the_pool_alive() {
    let fds = include_bytes!("protos/reflect_test_options.fds");
    let p = Arc::new(DescriptorPool::decode(fds).unwrap());
    let weak = Arc::downgrade(&p);
    let file =
        DynamicMessage::new_by_name(Arc::clone(&p), "google.protobuf.FileDescriptorProto").unwrap();
    {
        let options = get_message(&file, 8);
        // `get()` on the empty message returns another empty message.
        let features = get_message(&*options, 50);
        assert!(matches!(options, ReflectCow::Empty(_)));
        assert!(matches!(features, ReflectCow::Empty(_)));
        assert_eq!(
            features.message_descriptor().full_name(),
            "google.protobuf.FeatureSet"
        );
        assert_eq!(Arc::strong_count(&p), 2);
        // An owned snapshot takes a count and releases it on drop.
        let snapshot = features.to_dynamic();
        assert_eq!(Arc::strong_count(&p), 3);
        drop(snapshot);
    }
    drop(file);
    drop(p);
    assert!(weak.upgrade().is_none(), "the pool must be freed");
}

#[test]
fn take_field_returns_owned_value_and_respects_presence() {
    let p = pool();
    let idx = p.message_index("reflect.test.Scalars").unwrap();
    let md = p.message_by_name("reflect.test.Scalars").unwrap();
    let mut msg = DynamicMessage::new(Arc::clone(&p), idx);

    // A non-default implicit-presence value is returned and removed.
    let text = md.field(14).unwrap();
    msg.set(text, Value::String("hello".into()));
    assert_eq!(msg.take_field(text), Some(Value::String("hello".into())));
    assert!(msg.field_by_number(14).is_none());
    assert_eq!(msg.take_field(text), None);

    // A stored implicit default is not semantically present, but is still
    // cleared from the backing map.
    let implicit = md.field(3).unwrap();
    msg.set(implicit, Value::I32(0));
    assert!(!msg.has(implicit));
    assert_eq!(msg.field_by_number(3), Some(&Value::I32(0)));
    assert_eq!(msg.take_field(implicit), None);
    assert!(msg.field_by_number(3).is_none());

    // Explicit presence preserves a default-valued field as a real value.
    let explicit = md.field(16).unwrap();
    msg.set(explicit, Value::I32(0));
    assert!(msg.has(explicit));
    assert_eq!(msg.take_field(explicit), Some(Value::I32(0)));
    assert!(!msg.has(explicit));
}

#[test]
fn take_field_moves_out_containers_and_skips_empty_ones() {
    let p = pool();
    let idx = p.message_index("reflect.test.Containers").unwrap();
    let md = p.message_by_name("reflect.test.Containers").unwrap();
    let inner_idx = p.message_index("reflect.test.Inner").unwrap();
    let mut msg = DynamicMessage::new(Arc::clone(&p), idx);

    let nested = md.field(5).unwrap();
    msg.set(
        nested,
        Value::Message(DynamicMessage::new(Arc::clone(&p), inner_idx)),
    );
    assert!(matches!(msg.take_field(nested), Some(Value::Message(_))));
    assert!(!msg.has(nested));

    let strings = md.field(2).unwrap();
    msg.set(strings, Value::List(vec![Value::String("a".into())]));
    assert_eq!(
        msg.take_field(strings),
        Some(Value::List(vec![Value::String("a".into())]))
    );

    // An empty list is stored but not set, so it is removed and not returned.
    msg.set(strings, Value::List(Vec::new()));
    assert!(msg.field_by_number(2).is_some());
    assert_eq!(msg.take_field(strings), None);
    assert!(msg.field_by_number(2).is_none());
}

#[test]
fn take_field_of_a_oneof_member_leaves_the_oneof_unset() {
    let p = pool();
    let idx = p.message_index("reflect.test.OneOf").unwrap();
    let md = p.message_by_name("reflect.test.OneOf").unwrap();
    let oneof = &md.oneofs()[0];
    let text = md.field(2).unwrap();

    let mut msg = DynamicMessage::new(Arc::clone(&p), idx);
    msg.set(text, Value::String("hello".into()));
    assert_eq!(msg.take_field(text), Some(Value::String("hello".into())));
    assert!(msg.which_oneof(oneof).is_none());
}

#[test]
fn take_field_by_number_follows_the_same_presence_rule() {
    let p = pool();
    let idx = p.message_index("reflect.test.Scalars").unwrap();
    let md = p.message_by_name("reflect.test.Scalars").unwrap();
    let mut msg = DynamicMessage::new(Arc::clone(&p), idx);

    msg.set(md.field(14).unwrap(), Value::String("hello".into()));
    assert_eq!(
        msg.take_field_by_number(14),
        Some(Value::String("hello".into()))
    );
    assert_eq!(msg.take_field_by_number(14), None);

    // A stored implicit default is removed and not returned.
    msg.set(md.field(3).unwrap(), Value::I32(0));
    assert_eq!(msg.take_field_by_number(3), None);
    assert!(msg.field_by_number(3).is_none());

    // No field 9999 on this message.
    assert_eq!(msg.take_field_by_number(9999), None);
}

#[test]
fn try_take_field_rejects_a_foreign_descriptor_and_leaves_the_field() {
    let p = foreign_field_pool();
    let owner_idx = p.message_index("foreign.test.Owner").unwrap();
    let owner_field = p
        .message_by_name("foreign.test.Owner")
        .unwrap()
        .field(1)
        .unwrap();
    // Same number, different message type.
    let foreign = p
        .message_by_name("foreign.test.Foreign")
        .unwrap()
        .field(1)
        .unwrap();

    let mut msg = DynamicMessage::new(Arc::clone(&p), owner_idx);
    msg.set(owner_field, Value::String("kept".into()));

    let err = msg.try_take_field(foreign).unwrap_err();
    assert!(matches!(
        err,
        ReflectError::FieldNotMember {
            ref message,
            ref field_name,
            number,
        } if message == "foreign.test.Owner" && field_name == "alien" && number == 1
    ));
    assert_eq!(msg.field_by_number(1), Some(&Value::String("kept".into())));

    assert_eq!(
        msg.try_take_field(owner_field),
        Ok(Some(Value::String("kept".into())))
    );
}

#[test]
#[should_panic(expected = "is not a member of foreign.test.Owner")]
fn take_field_panics_on_a_foreign_descriptor() {
    let p = foreign_field_pool();
    let owner_idx = p.message_index("foreign.test.Owner").unwrap();
    let foreign = p
        .message_by_name("foreign.test.Foreign")
        .unwrap()
        .field(1)
        .unwrap();

    let mut msg = DynamicMessage::new(Arc::clone(&p), owner_idx);
    let _ = msg.take_field(foreign);
}

/// Repeating a singular message field that contains a map must not re-normalize
/// the map on every merge (`O(n^2)`). Normalizing once at the end of the
/// top-level decode keeps 15,000 repeated singular merges fast and accurate.
#[test]
fn repeated_singular_submessage_with_map_is_not_quadratic() {
    use buffa::encoding::{encode_varint, Tag, WireType};
    use buffa_descriptor::generated::descriptor::{
        field_descriptor_proto::{Label, Type},
        DescriptorProto, FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet,
        MessageOptions,
    };

    let map_entry = DescriptorProto {
        name: Some("TagsEntry".into()),
        field: vec![
            FieldDescriptorProto {
                name: Some("key".into()),
                number: Some(1),
                label: Some(Label::LABEL_OPTIONAL),
                r#type: Some(Type::TYPE_INT32),
                ..Default::default()
            },
            FieldDescriptorProto {
                name: Some("value".into()),
                number: Some(2),
                label: Some(Label::LABEL_OPTIONAL),
                r#type: Some(Type::TYPE_INT32),
                ..Default::default()
            },
        ],
        options: buffa::MessageField::some(MessageOptions {
            map_entry: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    };
    let inner = DescriptorProto {
        name: Some("Inner".into()),
        field: vec![FieldDescriptorProto {
            name: Some("tags".into()),
            number: Some(1),
            label: Some(Label::LABEL_REPEATED),
            r#type: Some(Type::TYPE_MESSAGE),
            type_name: Some(".quad.Inner.TagsEntry".into()),
            ..Default::default()
        }],
        nested_type: vec![map_entry],
        ..Default::default()
    };
    let outer = DescriptorProto {
        name: Some("Outer".into()),
        field: vec![FieldDescriptorProto {
            name: Some("inner".into()),
            number: Some(1),
            label: Some(Label::LABEL_OPTIONAL),
            r#type: Some(Type::TYPE_MESSAGE),
            type_name: Some(".quad.Inner".into()),
            ..Default::default()
        }],
        ..Default::default()
    };
    let fds = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("quad.proto".into()),
            package: Some("quad".into()),
            syntax: Some("proto3".into()),
            message_type: vec![inner, outer],
            ..Default::default()
        }],
        ..Default::default()
    };
    let pool = Arc::new(DescriptorPool::new(fds).unwrap());
    let outer_idx = pool.message_index("quad.Outer").unwrap();

    // 15,000 occurrences of `Outer.inner`, each contributing one descending key
    // to `Inner.tags`. Previously `O(n^2)` (~112M comparisons / several seconds).
    const N: i32 = 15_000;
    let mut wire = Vec::with_capacity(N as usize * 16);
    for k in (0..N).rev() {
        let mut entry = Vec::new();
        Tag::new(1, WireType::Varint).encode(&mut entry);
        encode_varint(k as u64, &mut entry);
        Tag::new(2, WireType::Varint).encode(&mut entry);
        encode_varint((k * 2) as u64, &mut entry);

        let mut inner_bytes = Vec::new();
        Tag::new(1, WireType::LengthDelimited).encode(&mut inner_bytes);
        encode_varint(entry.len() as u64, &mut inner_bytes);
        inner_bytes.extend_from_slice(&entry);

        Tag::new(1, WireType::LengthDelimited).encode(&mut wire);
        encode_varint(inner_bytes.len() as u64, &mut wire);
        wire.extend_from_slice(&inner_bytes);
    }

    let msg = DynamicMessage::decode(Arc::clone(&pool), outer_idx, &wire).unwrap();
    let Some(Value::Message(inner_msg)) = msg.field_by_number(1) else {
        panic!("expected inner message");
    };
    let Some(Value::Map(tags)) = inner_msg.field_by_number(1) else {
        panic!("expected tags map");
    };
    assert_eq!(tags.len(), N as usize);
    assert_eq!(
        tags.get(&buffa_descriptor::reflect::MapKey::I32(0)),
        Some(&Value::I32(0))
    );
    assert_eq!(
        tags.get(&buffa_descriptor::reflect::MapKey::I32(N - 1)),
        Some(&Value::I32((N - 1) * 2))
    );
}

/// Singular sub-message trees must be charged against the element-memory budget
/// so a small wire payload cannot expand by hundreds of megabytes in `DynamicMessage`.
#[test]
fn singular_submessage_tree_is_bounded_by_element_memory_limit() {
    use buffa::encoding::{encode_varint, Tag, WireType};
    use buffa_descriptor::generated::descriptor::{
        field_descriptor_proto::{Label, Type},
        DescriptorProto, FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet,
    };

    let node = DescriptorProto {
        name: Some("Tree".into()),
        field: vec![
            FieldDescriptorProto {
                name: Some("left".into()),
                number: Some(1),
                label: Some(Label::LABEL_OPTIONAL),
                r#type: Some(Type::TYPE_MESSAGE),
                type_name: Some(".tree.Tree".into()),
                ..Default::default()
            },
            FieldDescriptorProto {
                name: Some("right".into()),
                number: Some(2),
                label: Some(Label::LABEL_OPTIONAL),
                r#type: Some(Type::TYPE_MESSAGE),
                type_name: Some(".tree.Tree".into()),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let fds = FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("tree.proto".into()),
            package: Some("tree".into()),
            syntax: Some("proto3".into()),
            message_type: vec![node],
            ..Default::default()
        }],
        ..Default::default()
    };
    let pool = Arc::new(DescriptorPool::new(fds).unwrap());
    let tree_idx = pool.message_index("tree.Tree").unwrap();

    // Depth-17 full binary tree: 131,071 internal nodes + 131,072 leaves (< 1 MB wire).
    let mut subtree: Vec<u8> = Vec::new();
    for _ in 0..17 {
        let mut next = Vec::with_capacity(2 * (subtree.len() + 4));
        for field_num in [1u32, 2u32] {
            Tag::new(field_num, WireType::LengthDelimited).encode(&mut next);
            encode_varint(subtree.len() as u64, &mut next);
            next.extend_from_slice(&subtree);
        }
        subtree = next;
    }
    assert!(
        subtree.len() < 1024 * 1024,
        "wire was {} bytes",
        subtree.len()
    );

    let err = DynamicMessage::decode(Arc::clone(&pool), tree_idx, &subtree)
        .expect_err("sub-1MB binary tree of singular sub-messages must hit default 32 MiB budget");
    assert_eq!(err, DecodeError::ElementMemoryLimitExceeded);
}
