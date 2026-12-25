//! Snapshots of messages that hold a field the reflective decoder can't read.

use crate::vtable_unvalidated_string::{Name, NameView};
use buffa::{DecodeOptions, Message, MessageName};
use buffa_descriptor::reflect::{DynamicMessage, MapKey, ReflectMessage, ReflectMessageMut, Value};
use buffa_descriptor::{DescriptorPool, FieldDescriptor};
use std::sync::Arc;

const DESCRIPTORS: &[u8] =
    crate::vtable_unvalidated_string::__buffa::reflect::FILE_DESCRIPTOR_SET_BYTES;
/// A `raw` that isn't UTF-8.
const RAW: &[u8] = &[0x0A, 1, 0xFF];

fn field<'a>(message: &'a DynamicMessage, name: &str) -> &'a FieldDescriptor {
    let pool: &'a Arc<DescriptorPool> = message.pool();
    let descriptor = pool.message(message.message_index());
    descriptor.field_by_name(name).unwrap_or_else(|| {
        pool.extension_by_name(&format!("vtable_unvalidated_string.{name}"))
            .unwrap()
            .field()
    })
}

fn value<'a>(message: &'a DynamicMessage, name: &str) -> Option<&'a Value> {
    message.field_by_number(field(message, name).number())
}

fn message<'a>(message: &'a DynamicMessage, name: &str) -> &'a DynamicMessage {
    match value(message, name) {
        Some(Value::Message(m)) => m,
        other => panic!("{name} is {other:?}"),
    }
}

/// A length-delimited record.
fn record(number: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    buffa::encoding::Tag::new(number.into(), buffa::encoding::WireType::LengthDelimited)
        .encode(&mut out);
    buffa::encoding::encode_varint(payload.len() as u64, &mut out);
    out.extend(payload);
    out
}

/// `depth` nested groups with field number 15.
fn groups(depth: usize) -> Vec<u8> {
    [[0x7B].repeat(depth), [0x7C].repeat(depth)].concat()
}

/// The snapshots of the owned message and of the view that `wire` decodes to.
fn snapshots(wire: &[u8]) -> [DynamicMessage; 2] {
    let options = DecodeOptions::new().with_recursion_limit(100_000);
    let owned: Name = options.decode_from_slice(wire).unwrap();
    let view: NameView = options.decode_view(wire).unwrap();
    [owned.to_dynamic(), view.to_dynamic()]
}

#[test]
fn setting_or_clearing_a_field_drops_its_undecoded_record() {
    let wire = [record(3, RAW), RAW.to_vec(), record(6, &[0xFF])].concat();
    for snapshot in snapshots(&wire) {
        let pool = Arc::clone(snapshot.pool());
        let descriptor = pool.message(snapshot.message_index());
        let raw = descriptor.field_by_name("raw").unwrap();
        let tags = descriptor.field_by_name("tags").unwrap();

        assert!(snapshot.has_undecoded_fields());
        let mut set = snapshot.clone();
        set.set(raw, Value::String("[REDACTED]".into()));
        let Some(Value::Message(child)) = set.field_by_number_mut(3) else {
            panic!("child is not set");
        };
        child.clear(raw);
        assert!(!child.has_undecoded_fields());
        assert!(set.has_undecoded_fields());
        set.clear(tags);
        assert!(!set.has_undecoded_fields());
        let sent: Name = set.to_message().unwrap();
        assert_eq!(sent.raw.as_deref(), Some(&b"[REDACTED]"[..]));
        assert_eq!(sent.child.raw, None);
        assert!(sent.tags.is_empty());

        let mut taken = snapshot;
        assert_eq!(taken.take_field(tags), None);
        let sent: Name = taken.to_message().unwrap();
        assert!(sent.tags.is_empty());
        assert_eq!(sent.raw.as_deref(), Some(&[0xFF][..]));
    }
}

#[test]
fn setting_a_oneof_member_drops_the_undecoded_record_of_another() {
    for mut snapshot in snapshots(&record(7, &[0xFF])) {
        let pool = Arc::clone(snapshot.pool());
        let descriptor = pool.message(snapshot.message_index());
        let right = descriptor.field_by_name("right").unwrap();
        snapshot.set(right, Value::String("new".into()));
        assert_eq!(snapshot.encode_to_vec(), record(8, b"new"));
    }
}

#[test]
fn last_record_wins_even_if_it_does_not_decode() {
    // `raw`, and the members of `choice`. 0xFF isn't UTF-8.
    for (first, last) in [
        (record(1, b"ok"), record(1, &[0xFF])),
        (record(1, &[0xFF]), record(1, b"ok")),
        (record(8, b"ok"), record(7, &[0xFF])),
        (record(7, &[0xFF]), record(8, b"ok")),
    ] {
        // In one record of the extension, and in two.
        for wire in [
            record(100, &[&first[..], &last].concat()),
            [record(100, &first), record(100, &last)].concat(),
        ] {
            for snapshot in snapshots(&wire) {
                assert_eq!(message(&snapshot, "alias").encode_to_vec(), last);
                // Also if the last one decodes: the generated accessor can
                // fail on the one before it.
                assert!(snapshot.has_undecoded_fields());
            }
        }
    }
}

#[test]
fn undecodable_field_leaves_no_partial_value() {
    // The last element, or the last field, is cut off.
    let numbers = record(101, &[1, 0x80]);
    let sizes = record(102, &[1, 2, 0x80]);
    let alias = [
        record(100, &record(2, b"a")),
        record(100, &[&record(2, b"b")[..], &[0x80]].concat()),
    ]
    .concat();
    for snapshot in snapshots(&[&alias[..], &numbers, &sizes].concat()) {
        assert_eq!(value(&snapshot, "numbers"), None);
        assert_eq!(value(&snapshot, "sizes"), None);
        assert_eq!(message(&snapshot, "alias").encode_to_vec(), record(2, b"a"));
        assert_eq!(
            snapshot.encode_to_vec(),
            [&alias[..], &numbers, &sizes].concat()
        );
    }
    // Earlier elements stay.
    let wire = [record(101, &[7]), numbers].concat();
    for snapshot in snapshots(&wire) {
        assert_eq!(
            value(&snapshot, "numbers"),
            Some(&Value::List(vec![Value::I32(7)]))
        );
        assert_eq!(snapshot.encode_to_vec(), wire);
    }
}

#[test]
fn deep_unknown_group_does_not_hide_the_message_around_it() {
    let inner = [record(2, b"a"), groups(101)].concat();
    // `child`, `children`, and `part`, which is a group itself.
    let part = [&[0x4B][..], &inner, &[0x4C]].concat();
    for wire in [
        record(3, &inner),
        record(4, &inner),
        record(100, &inner),
        part,
    ] {
        for snapshot in snapshots(&wire) {
            assert!(snapshot.unknown_fields().is_empty());
            // Generated code can't read an extension with such a group.
            assert!(snapshot.has_undecoded_fields());
            assert_eq!(snapshot.encode_to_vec(), wire);
        }
    }
}

#[test]
fn merging_into_a_snapshot_replaces_an_undecoded_record() {
    let wire = [record(3, RAW), RAW.to_vec()].concat();
    let newer = [record(3, &record(1, b"a")), record(1, b"b")].concat();
    for mut snapshot in snapshots(&wire) {
        snapshot.merge(&newer).unwrap();
        assert!(snapshot.has_undecoded_fields());
        assert_eq!(
            snapshot.encode_to_vec(),
            [record(1, b"b"), record(3, &record(1, b"a"))].concat()
        );
    }
}

#[test]
fn setting_a_field_keeps_the_unknown_enum_numbers_of_it() {
    // The number 2 isn't in `Size`.
    let wire = [record(102, &[1, 2]), record(1, &[0xFF])].concat();
    for mut snapshot in snapshots(&wire) {
        let pool = Arc::clone(snapshot.pool());
        let sizes = pool
            .extension_by_name("vtable_unvalidated_string.sizes")
            .unwrap()
            .field();
        snapshot.set(sizes, Value::List(Vec::new()));
        let numbers: Vec<u32> = snapshot.unknown_fields().iter().map(|f| f.number).collect();
        assert_eq!(numbers, [1, 102]);
    }
}

#[test]
fn undecoded_fields_are_reported_at_any_depth() {
    // 150 levels of `child`, which one extension can hold 100 of.
    let deep = (0..100).fold(Vec::new(), |inner, _| record(3, &inner));
    let deep = (0..50).fold(record(100, &deep), |inner, _| record(3, &inner));
    let wires = [
        deep,
        record(3, RAW),
        record(4, RAW),
        record(5, &[record(1, b"key"), record(2, RAW)].concat()),
        record(100, &record(9, &[])),
    ];
    let expected = [true, true, true, true, false];
    for (wire, expected) in wires.iter().zip(expected) {
        for snapshot in snapshots(wire) {
            assert_eq!(snapshot.has_undecoded_fields(), expected);
            assert_eq!(snapshot.encode_to_vec(), *wire);
        }
    }
}

#[test]
fn map_entry_with_an_undecodable_key_is_reported() {
    let entry = record(
        5,
        &[record(1, &[0xFF]), record(2, &record(2, b"a"))].concat(),
    );
    let pool = Arc::clone(Name::default().to_dynamic().pool());
    let index = pool.message_index(Name::FULL_NAME).unwrap();
    // `Empty` keeps the entry as it is.
    let source = buffa_types::google::protobuf::Empty::decode_from_slice(&entry).unwrap();
    let snapshot = DynamicMessage::from_message(&source, pool, index);
    assert_eq!(value(&snapshot, "by_key"), None);
    assert!(snapshot.has_undecoded_fields());
    assert_eq!(snapshot.encode_to_vec(), entry);
}

#[test]
fn view_with_a_deep_group_converts_within_the_stack_that_decoded_it() {
    std::thread::Builder::new()
        // A debug build takes about 8 MiB to decode the view, and 14 MiB
        // to decode the group recursively.
        .stack_size(12 << 20)
        .spawn(|| {
            let wire = groups(10_000);
            let view: NameView = DecodeOptions::new()
                .with_recursion_limit(10_000)
                .decode_view(&wire)
                .unwrap();
            assert_eq!(view.to_dynamic().encode_to_vec(), wire);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn set_adopts_a_message_with_an_undecoded_field_from_another_pool() {
    // The group is an unknown field, deeper than a strict decode accepts.
    let wire = [RAW, &groups(101)].concat();
    let [inner, _] = snapshots(&wire);
    let deep = snapshots(&wire[RAW.len()..])[0].clone();
    let pool = Arc::new(DescriptorPool::decode(DESCRIPTORS).unwrap());
    let mut outer = DynamicMessage::new_by_name(Arc::clone(&pool), Name::FULL_NAME).unwrap();
    let descriptor = pool.message_by_name(Name::FULL_NAME).unwrap();
    let set = |outer: &mut DynamicMessage, name: &str, value| {
        outer.set(descriptor.field_by_name(name).unwrap(), value);
    };
    set(&mut outer, "child", Value::Message(deep));
    set(&mut outer, "child", Value::Message(inner.clone()));
    set(
        &mut outer,
        "children",
        Value::List(vec![Value::Message(inner.clone())]),
    );
    let entries = vec![(MapKey::String("key".into()), Value::Message(inner))];
    set(
        &mut outer,
        "by_key",
        Value::Map(buffa_descriptor::reflect::MapValue::from_entries(entries)),
    );
    let sent: Name = DecodeOptions::new()
        .with_recursion_limit(200)
        .decode_from_slice(&outer.encode_to_vec())
        .unwrap();
    let expected = Some(vec![0xFF]);
    assert_eq!(sent.child.raw, expected);
    assert_eq!(sent.children[0].raw, expected);
    assert_eq!(sent.by_key["key"].raw, expected);
}

#[test]
fn set_keeps_reporting_a_replaced_record_from_another_pool() {
    let replaced = record(100, &[record(7, &[0xFF]), record(8, b"ok")].concat());
    let pool = Arc::new(DescriptorPool::decode(DESCRIPTORS).unwrap());
    let descriptor = pool.message_by_name(Name::FULL_NAME).unwrap();
    for inner in snapshots(&replaced) {
        let mut outer = DynamicMessage::new_by_name(Arc::clone(&pool), Name::FULL_NAME).unwrap();
        let child = descriptor.field_by_name("child").unwrap();
        outer.set(child, Value::Message(inner));
        assert!(outer.has_undecoded_fields());
    }
}

#[test]
fn set_adopts_a_message_that_only_the_new_pool_fails_to_decode() {
    use buffa_descriptor::generated::descriptor::FileDescriptorSet;

    // The pool of the message lacks its extensions.
    let mut files = FileDescriptorSet::decode_from_slice(DESCRIPTORS).unwrap();
    for file in &mut files.file {
        file.extension.clear();
    }
    let source = Arc::new(DescriptorPool::new(files).unwrap());
    let index = source.message_index(Name::FULL_NAME).unwrap();
    let cut_off = record(101, &[1, 0x80]);
    let inner = DynamicMessage::decode(source, index, &cut_off).unwrap();
    assert!(!inner.has_undecoded_fields());

    let mut outer = Name::default().to_dynamic();
    let pool = Arc::clone(outer.pool());
    let descriptor = pool.message(outer.message_index());
    outer.set(
        descriptor.field_by_name("child").unwrap(),
        Value::Message(inner),
    );
    assert!(outer.has_undecoded_fields());
    assert_eq!(outer.encode_to_vec(), record(3, &cut_off));
}

#[test]
fn set_keeps_the_memory_limits_for_a_message_from_another_pool() {
    let own = Name::default().to_dynamic();
    let other = Arc::new(DescriptorPool::decode(DESCRIPTORS).unwrap());
    let index = other.message_index(Name::FULL_NAME).unwrap();
    // More unknown fields than `DynamicMessage::decode` allows, after a field
    // that doesn't decode.
    let unknown = [0xA0, 0x06, 0].repeat(buffa::DEFAULT_UNKNOWN_FIELD_LIMIT + 1);
    for prefix in [&[][..], RAW] {
        let wire = [prefix, &unknown].concat();
        let options = DecodeOptions::new().with_unknown_field_limit(usize::MAX);
        let name: Name = options.decode_from_slice(&wire).unwrap();
        let child = DynamicMessage::from_message(&name, Arc::clone(&other), index);
        let mut target = own.clone();
        let error = target
            .try_set(field(&own, "child"), Value::Message(child))
            .unwrap_err();
        assert!(error.to_string().contains("unknown field"), "{error}");
    }
}

#[test]
fn a_replaced_message_with_an_undecoded_field_is_still_reported() {
    let entry = |value: &[u8]| record(5, &[record(1, b"k"), record(2, value)].concat());
    for (first, last) in [
        // Another member of the oneof, and another entry with the same key.
        (record(10, RAW), record(8, b"ok")),
        (entry(RAW), entry(&record(2, b"ok"))),
        // The field is deeper in the message.
        (record(10, &record(3, RAW)), record(8, b"ok")),
        (entry(&record(4, &entry(RAW))), entry(&record(2, b"ok"))),
    ] {
        // In an extension, so that the typed message keeps both.
        let wire = record(100, &[&first[..], &last].concat());
        for snapshot in snapshots(&wire) {
            assert_eq!(message(&snapshot, "alias").encode_to_vec(), last);
            assert!(snapshot.has_undecoded_fields());
        }
    }
}
