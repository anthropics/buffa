//! The cap on nested `Any` values and extensions in text format, without `std`.
//!
//! The registry is set once per process, so this binary holds a single test.
//! Run it with `--no-default-features --features text`.

#![cfg(all(not(feature = "std"), feature = "text"))]

use buffa::text::TextEncoder;
use buffa::type_registry::{set_type_registry, TextAnyEntry, TextExtEntry, TypeRegistry};
use buffa::unknown_fields::{UnknownField, UnknownFieldData, UnknownFields};

const URL: &str = "type.googleapis.com/test.Node";

/// Writes an `Any` whose payload has an extension that holds the same `Any`.
fn write_any(enc: &mut TextEncoder<'_>) -> core::fmt::Result {
    enc.try_write_any_expanded(URL, &[]).map(drop)
}

fn write_payload(enc: &mut TextEncoder<'_>) -> core::fmt::Result {
    let mut fields = UnknownFields::new();
    fields.push(UnknownField {
        number: 100,
        data: UnknownFieldData::LengthDelimited(Vec::new()),
    });
    enc.write_map_entry(|enc| enc.write_extension_fields("test.Node", &fields))
}

#[test]
fn nested_expansions_stop_at_ten() {
    let mut reg = TypeRegistry::new();
    reg.register_text_any(TextAnyEntry {
        type_url: URL,
        text_encode: |_, enc| write_payload(enc),
        text_merge: |_| unreachable!("the test only encodes"),
    });
    reg.register_text_ext(TextExtEntry {
        number: 100,
        full_name: "test.node",
        extendee: "test.Node",
        text_encode: |_, _, enc| enc.write_map_entry(write_any),
        text_merge: |_, _| unreachable!("the test only encodes"),
    });
    set_type_registry(reg);

    let mut text = String::new();
    write_any(&mut TextEncoder::new(&mut text)).unwrap();
    assert_eq!(text.matches('[').count(), 10, "{text}");

    // Starting from the extension, the 11th level is an extension. Its record
    // is written as bytes, so the text does not read as an empty message.
    let mut text = String::new();
    write_payload(&mut TextEncoder::new(&mut text)).unwrap();
    assert_eq!(text.matches('[').count(), 11, "{text}");
    assert!(text.contains(r#"[test.node]: "\242\006\000""#), "{text}");
}
