//! Vtable reflection through generated messages whose list and map newtypes
//! take their `ReflectList` / `ReflectMap` impls from the remote derive's
//! `reflect` key.

use crate::remote_derive_reflect::{Containers, Item};
use buffa::Message;
use buffa_descriptor::reflect::{DynamicMessage, MapKey, Reflectable, ValueRef};

fn item(id: i32) -> Item {
    Item {
        id,
        ..Default::default()
    }
}

fn sample() -> Containers {
    Containers {
        numbers: vec![7, 11, 13].into(),
        names: vec!["a".to_string(), "b".to_string()].into(),
        items: vec![item(1), item(2)].into(),
        scores: [("alpha".to_string(), -2), ("mu".to_string(), 300)]
            .into_iter()
            .collect(),
        by_id: [(5, item(50))].into_iter().collect(),
        ..Default::default()
    }
}

/// `to_dynamic` copies every field through the derived impls. The result must
/// equal the message that the descriptor-driven decoder reads from the wire,
/// which does not use them.
#[test]
fn reflected_copy_equals_the_wire_decoded_message() {
    for msg in [sample(), Containers::default()] {
        let reflected = msg.reflect();
        let descriptor = reflected.message_descriptor();
        let pool = crate::remote_derive_reflect::__buffa::reflect::descriptor_pool();
        let index = pool
            .message_index(descriptor.full_name())
            .expect("the pool has the message");
        let decoded = DynamicMessage::decode(pool.clone(), index, &msg.encode_to_vec())
            .expect("decode through the descriptor");
        assert_eq!(reflected.to_dynamic(), decoded);
    }
}

#[test]
fn fields_are_read_through_the_derived_impls() {
    let msg = sample();
    let reflected = msg.reflect();
    let descriptor = reflected.message_descriptor();
    let get = |name: &str| reflected.get(descriptor.field_by_name(name).expect("field"));

    let ValueRef::List(numbers) = get("numbers") else {
        panic!("`numbers` is a list");
    };
    assert_eq!(numbers.len(), 3);
    assert!(matches!(numbers.get(1), Some(ValueRef::I32(11))));
    assert!(numbers.get(3).is_none());

    let ValueRef::Map(scores) = get("scores") else {
        panic!("`scores` is a map");
    };
    assert_eq!(scores.len(), 2);
    assert!(matches!(scores.get_str("mu"), Some(ValueRef::I32(300))));
    assert!(scores.get_str("absent").is_none());

    let ValueRef::Map(by_id) = get("by_id") else {
        panic!("`by_id` is a map");
    };
    assert!(matches!(
        by_id.get(&MapKey::I32(5)),
        Some(ValueRef::Message(_))
    ));
    assert!(by_id.get(&MapKey::I32(6)).is_none());
}
