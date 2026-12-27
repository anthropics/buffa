//! `decode_from_str` must reject a non-repeated field specified twice and
//! two members of the same oneof, matching protoc and Go's text parsers.
//! `merge_from_str` keeps merge semantics and still accepts them.

use buffa::text::{decode_from_str, merge_from_str, ParseErrorKind};
use buffa_test::basic::{Inventory, Person};

fn assert_duplicate(input: &str) {
    let err = decode_from_str::<Person>(input).expect_err("duplicate must be rejected");
    assert_eq!(err.kind, ParseErrorKind::DuplicateField, "input: {input}");
}

#[test]
fn duplicate_singular_scalar_is_rejected() {
    assert_duplicate("id: 1 id: 2");
}

#[test]
fn duplicate_singular_message_is_rejected() {
    assert_duplicate(r#"address { street: "a" } address { city: "b" } "#);
}

#[test]
fn duplicate_inside_nested_message_is_rejected() {
    assert_duplicate(r#"address { street: "a" street: "b" }"#);
}

#[test]
fn two_members_of_one_oneof_are_rejected() {
    assert_duplicate(r#"email: "a@b.c" phone: "555""#);
}

#[test]
fn same_oneof_member_twice_is_rejected() {
    assert_duplicate(r#"email: "a@b.c" email: "d@e.f""#);
}

#[test]
fn merge_from_str_still_accepts_duplicate_singular() {
    let mut msg = Person::default();
    merge_from_str(&mut msg, "id: 1 id: 2").unwrap();
    assert_eq!(msg.id, 2);
}

#[test]
fn repeated_field_may_repeat_in_decode() {
    let decoded: Person = decode_from_str(r#"tags: "a" tags: "b""#).unwrap();
    assert_eq!(decoded.tags, vec!["a".to_string(), "b".to_string()]);
}

#[test]
fn map_field_may_repeat_in_decode() {
    let decoded: Inventory =
        decode_from_str(r#"stock { key: "a" value: 1 } stock { key: "b" value: 2 }"#).unwrap();
    assert_eq!(decoded.stock.get("a"), Some(&1));
    assert_eq!(decoded.stock.get("b"), Some(&2));
}

#[test]
fn single_occurrence_still_decodes() {
    let decoded: Person = decode_from_str("id: 7").unwrap();
    assert_eq!(decoded.id, 7);
}

#[test]
fn duplicate_reports_duplicate_name_position() {
    let err = decode_from_str::<Person>("id: 1\nid: 2").expect_err("duplicate must be rejected");
    assert_eq!(err.kind, ParseErrorKind::DuplicateField);
    assert_eq!((err.line, err.col), (2, 1));
}

#[test]
fn decode_with_element_memory_limit_also_rejects_duplicates() {
    let err =
        buffa::text::decode_from_str_with_element_memory_limit::<Person>("id: 1 id: 2", usize::MAX)
            .expect_err("duplicate must be rejected");
    assert_eq!(err.kind, ParseErrorKind::DuplicateField);
}

#[test]
fn merge_from_str_still_accepts_duplicate_oneof_members() {
    let mut msg = Person::default();
    merge_from_str(&mut msg, r#"email: "a@b.c" phone: "123""#).unwrap();
    assert!(matches!(
        msg.contact,
        Some(buffa_test::basic::person::Contact::Phone(_))
    ));
}

#[test]
fn repeated_message_elements_track_separately() {
    let decoded: Person =
        decode_from_str(r#"addresses { street: "a" } addresses { street: "b" }"#).unwrap();
    assert_eq!(decoded.addresses.len(), 2);
}

#[test]
fn duplicate_explicit_presence_scalar_is_rejected() {
    assert_duplicate("maybe_age: 1 maybe_age: 2");
}

#[test]
fn duplicate_enum_is_rejected() {
    assert_duplicate("status: ACTIVE status: INACTIVE");
}

#[test]
fn duplicate_oneof_message_variant_is_rejected() {
    assert_duplicate(r#"home_address { street: "x" } email: "a@b.c""#);
}

#[test]
fn duplicate_map_entry_key_is_rejected() {
    let err = decode_from_str::<Inventory>(r#"stock { key: "a" key: "b" value: 1 }"#)
        .expect_err("duplicate map-entry key must be rejected");
    assert_eq!(err.kind, ParseErrorKind::DuplicateField);
}
