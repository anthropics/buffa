//! The cap on nested `Any` values and extensions in JSON parsing, without `std`.
//!
//! The registry is set once per process, so this binary holds a single test.
//! Run it with `--no-default-features --features json`.

#![cfg(all(not(feature = "std"), feature = "json"))]

use buffa::extension_registry::{deserialize_extensions, helpers};
use buffa::type_registry::{
    any_from_json, enter_any_expansion, set_type_registry, JsonAnyEntry, JsonExtEntry, TypeRegistry,
};
use buffa::UnknownFields;
use buffa_types::google::protobuf::Any;
use serde::Deserialize;

const NODE_URL: &str = "type.googleapis.com/test.Node";

/// A message that holds only extensions.
#[derive(Clone, Debug, Default, PartialEq)]
struct Node {
    unknown: UnknownFields,
}

impl<'de> Deserialize<'de> for Node {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        deserialize_extensions("test.Node", d).map(|unknown| Self { unknown })
    }
}

impl buffa::DefaultInstance for Node {
    fn default_instance() -> &'static Self {
        static INSTANCE: Node = Node {
            unknown: UnknownFields::new(),
        };
        &INSTANCE
    }
}

impl buffa::Message for Node {
    fn compute_size(&self, _cache: &mut buffa::SizeCache) -> u32 {
        u32::try_from(self.unknown.encoded_len()).unwrap()
    }
    fn write_to(&self, _cache: &mut buffa::SizeCache, buf: &mut impl buffa::EncodeSink) {
        self.unknown.write_to(buf);
    }
    fn merge_field(
        &mut self,
        tag: buffa::encoding::Tag,
        buf: &mut impl buffa::bytes::Buf,
        _ctx: buffa::DecodeContext<'_>,
    ) -> Result<(), buffa::DecodeError> {
        buffa::encoding::skip_field(tag, buf)
    }
    fn clear(&mut self) {
        self.unknown.clear();
    }
}

/// A message with the derived `Deserialize`, which also reads an array of its
/// fields. The test only parses, so it encodes as empty.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
struct Holder {
    node: Node,
}

impl buffa::DefaultInstance for Holder {
    fn default_instance() -> &'static Self {
        static INSTANCE: Holder = Holder {
            node: Node {
                unknown: UnknownFields::new(),
            },
        };
        &INSTANCE
    }
}

impl buffa::Message for Holder {
    fn compute_size(&self, _cache: &mut buffa::SizeCache) -> u32 {
        0
    }
    fn write_to(&self, _cache: &mut buffa::SizeCache, _buf: &mut impl buffa::EncodeSink) {}
    fn merge_field(
        &mut self,
        tag: buffa::encoding::Tag,
        buf: &mut impl buffa::bytes::Buf,
        _ctx: buffa::DecodeContext<'_>,
    ) -> Result<(), buffa::DecodeError> {
        buffa::encoding::skip_field(tag, buf)
    }
    fn clear(&mut self) {
        self.node.unknown.clear();
    }
}

fn install_registry() {
    let extension = |number, full_name, from_json| JsonExtEntry {
        number,
        full_name,
        extendee: "test.Node",
        to_json: |_, _| unreachable!("the test only parses"),
        from_json,
    };
    let any = |type_url, from_json, is_wkt| JsonAnyEntry {
        type_url,
        to_json: |_| unreachable!("the test only parses"),
        from_json,
        is_wkt,
    };
    let mut reg = TypeRegistry::new();
    reg.register_json_ext(extension(
        100,
        "test.node",
        helpers::message_from_json::<Node>,
    ));
    reg.register_json_ext(extension(
        101,
        "test.group",
        helpers::group_from_json::<Node>,
    ));
    reg.register_json_ext(extension(
        102,
        "test.nodes",
        helpers::repeated_message_from_json::<Node>,
    ));
    reg.register_json_ext(extension(
        103,
        "test.any",
        helpers::message_from_json::<Any>,
    ));
    reg.register_json_ext(extension(104, "test.number", helpers::int32_from_json));
    reg.register_json_ext(extension(
        105,
        "test.numbers",
        helpers::repeated_int32_from_json,
    ));
    reg.register_json_ext(extension(
        106,
        "test.holders",
        helpers::repeated_message_from_json::<Holder>,
    ));
    reg.register_json_any(any(NODE_URL, any_from_json::<Node>, false));
    reg.register_json_any(any(Any::TYPE_URL, any_from_json::<Any>, true));
    set_type_registry(reg);
}

/// `levels` times `"{open}{close}"` around `innermost`.
fn nest(levels: usize, open: &str, innermost: &str, close: &str) -> String {
    format!("{}{innermost}{}", open.repeat(levels), close.repeat(levels))
}

#[test]
fn a_parse_is_limited_by_its_own_nesting_only() {
    install_registry();

    // Stands in for other threads that use up the count that all threads share.
    let other_threads: Vec<_> = core::iter::from_fn(enter_any_expansion).collect();
    assert_eq!(other_threads.len(), 100);

    let parse = |json: &str| serde_json::from_str::<Node>(json).map_err(|e| e.to_string());
    let assert_refused = |result: Result<Node, String>| {
        let err = result.expect_err("past the cap");
        assert!(err.contains("nested deeper than 10 levels"), "{err}");
    };

    // Scalar extensions are not expansions, so they add no level at the cap.
    let scalars = r#"{"[test.number]":1,"[test.numbers]":[1,2]}"#;
    for (open, close) in [
        (r#"{"[test.node]":"#, "}"),
        (r#"{"[test.group]":"#, "}"),
        (r#"{"[test.nodes]":[{},"#, "]}"),
        // Each holder is an array of its one field.
        (r#"{"[test.holders]":[["#, "]]}"),
    ] {
        parse(&nest(10, open, scalars, close)).expect("within the cap");
        assert_refused(parse(&nest(11, open, scalars, close)));
    }

    // Three levels each time: an `Any` extension, its payload, an extension in that.
    let open = format!(r#"{{"[test.any]":{{"@type":"{NODE_URL}","[test.number]":1,"[test.node]":"#);
    parse(&nest(3, &open, scalars, "}}")).expect("9 levels");
    assert_refused(parse(&nest(4, &open, scalars, "}}")));

    // Siblings do not add up.
    let nine = nest(9, r#"{"[test.node]":"#, "{}", "}");
    parse(&format!(r#"{{"[test.nodes]":[{nine},{nine}]}}"#)).expect("10 levels, twice");

    // An `Any` in an `Any` holds its JSON under "value".
    let open = format!(r#"{{"@type":"{}","value":"#, Any::TYPE_URL);
    serde_json::from_str::<Any>(&nest(10, &open, "{}", "}")).expect("within the cap");
    let err = serde_json::from_str::<Any>(&nest(11, &open, "{}", "}")).unwrap_err();
    assert!(err.to_string().contains("deeper than 10 levels"), "{err}");

    drop(other_threads);
}
