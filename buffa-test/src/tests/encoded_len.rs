//! `encoded_len` sizes a message without filling a `SizeCache` (#551).
//!
//! It runs its own generated method, so each shape that nests a message has
//! to be sized there as in `compute_size`, which sizes what `encode` writes.

use crate::basic::{person, Address, Inventory, Person};
use crate::map_omit_defaults::{maps, Maps};
use crate::nested::TreeNode;
use crate::proto2::with_groups::{Item, MyGroup};
use crate::proto2::{view_coverage, ViewCoverage, WithGroups};
use buffa::{Message, MessageField, SizeCache};

#[track_caller]
fn assert_sizes_agree<M: Message>(msg: &M) {
    let written = msg.encode_to_vec().len();
    assert!(written > 0, "the message should have content");
    assert_eq!(msg.compute_size(&mut SizeCache::new()) as usize, written);
    assert_eq!(msg.compute_size_uncached() as usize, written);
    assert_eq!(msg.encoded_len() as usize, written);
}

/// Long enough that its length prefix takes two bytes.
fn address() -> Address {
    Address {
        street: "s".repeat(200),
        zip_code: 5,
        ..Default::default()
    }
}

#[test]
fn singular_repeated_and_oneof_messages() {
    let mut msg = Person {
        id: 7,
        address: MessageField::some(address()),
        addresses: vec![address(), Address::default(), address()],
        contact: Some(person::Contact::HomeAddress(Box::new(address()))),
        ..Default::default()
    };
    assert_sizes_agree(&msg);
    msg.contact = Some(person::Contact::Email("e@example.com".into()));
    assert_sizes_agree(&msg);
}

#[test]
fn map_values() {
    let mut msg = Inventory::default();
    msg.locations.insert("far".into(), address());
    msg.locations.insert(String::new(), Address::default());
    msg.stock.insert("bolt".into(), 300);
    assert_sizes_agree(&msg);
}

#[test]
fn map_values_that_omit_defaults() {
    let mut msg = Maps::default();
    msg.leaves.insert(0, maps::Leaf::default());
    msg.leaves.insert(
        1,
        maps::Leaf {
            n: 5,
            ..Default::default()
        },
    );
    assert_sizes_agree(&msg);
}

#[test]
fn groups() {
    let msg = WithGroups {
        mygroup: MessageField::some(MyGroup {
            a: Some(1),
            b: Some("b".repeat(200)),
            ..Default::default()
        }),
        item: vec![
            Item {
                id: Some(300),
                ..Default::default()
            },
            Item::default(),
        ],
        ..Default::default()
    };
    assert_sizes_agree(&msg);

    let msg = ViewCoverage {
        choice: Some(view_coverage::Choice::Payload(Box::new(
            view_coverage::Payload {
                x: Some(300),
                ..Default::default()
            },
        ))),
        ..Default::default()
    };
    assert_sizes_agree(&msg);
}

#[test]
fn unknown_fields_of_a_nested_message() {
    // Field 99, varint 42, inside `address`.
    let nested = [0x98, 0x06, 0x2a];
    let mut wire = vec![0x3a, nested.len() as u8];
    wire.extend_from_slice(&nested);
    let msg = Person::decode_from_slice(&wire).unwrap();
    assert_eq!(msg.encoded_len() as usize, wire.len());
    assert_sizes_agree(&msg);
}

/// More nested messages than `SizeCache` holds inline, both wide and deep.
#[test]
fn more_messages_than_the_inline_cache_holds() {
    let mut msg = TreeNode {
        name: "leaf".into(),
        ..Default::default()
    };
    for _ in 0..40 {
        msg = TreeNode {
            children: vec![msg, TreeNode::default()],
            ..Default::default()
        };
    }
    assert_sizes_agree(&msg);
}

/// A table message has no size-only method of its own and takes the provided
/// one, also below an unrolled message.
#[cfg(has_table_codec)]
#[test]
fn table_messages() {
    use crate::brt::{Cold, Hot, Leaf};
    let leaf = Leaf {
        s: "s".repeat(200),
        ..Default::default()
    };
    let hot = Hot {
        a: 1,
        leaf: MessageField::some(leaf.clone()),
        leaves: vec![leaf.clone(); 20],
        ..Default::default()
    };
    assert_sizes_agree(&hot);
    assert_sizes_agree(&Cold {
        hots: vec![hot; 2],
        leaf: MessageField::some(leaf),
        ..Default::default()
    });
}
