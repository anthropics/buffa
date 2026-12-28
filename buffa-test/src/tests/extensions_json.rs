//! Extension JSON registry integration: message/enum/repeated extension types
//! round-trip through `serde_json` via the generated `register_types` +
//! the runtime's `#[serde(flatten)]` wrapper.

use super::install_type_registry;
use crate::extjson::__buffa::ext::{
    ANN, ANNS, BIGS, BRANCH, COLOR, COLORS, KID, KIDS, NULL_VALUE, NULL_VALUES, NUMS, RATIO,
    RATIOS, VALUE, VALUES, WEIGHT,
};
use crate::extjson::{Ann, Branch, Carrier, Color, Tree};
use buffa::{Enumeration, ExtensionSet};
use buffa_types::google::protobuf::Any;

/// Serialize `carrier` to JSON, then deserialize back. Asserts the intermediate
/// JSON matches `expected`, and returns the round-tripped carrier.
fn json_roundtrip(carrier: &Carrier, expected: serde_json::Value) -> Carrier {
    install_type_registry();
    let json = serde_json::to_value(carrier).expect("serialize");
    assert_eq!(json, expected);
    serde_json::from_value(json).expect("deserialize")
}

#[test]
fn singular_scalar_still_works() {
    // Sanity check: the pre-existing singular-scalar path is unchanged.
    let mut c = Carrier::default();
    c.set_extension(&WEIGHT, -7);
    let back = json_roundtrip(&c, serde_json::json!({"[buffa.test.extjson.weight]": -7}));
    assert_eq!(back.extension(&WEIGHT), Some(-7));
}

#[test]
fn message_extension_json_roundtrip() {
    let mut c = Carrier::default();
    c.set_extension(
        &ANN,
        Ann {
            doc: Some("hello".into()),
            priority: Some(5),
            ..Default::default()
        },
    );
    let back = json_roundtrip(
        &c,
        serde_json::json!({
            "[buffa.test.extjson.ann]": {"doc": "hello", "priority": 5}
        }),
    );
    let got = back.extension(&ANN).expect("ANN present");
    assert_eq!(got.doc.as_deref(), Some("hello"));
    assert_eq!(got.priority, Some(5));
}

#[test]
fn enum_extension_json_emits_variant_name() {
    let mut c = Carrier::default();
    c.set_extension(&COLOR, Color::GREEN.to_i32());
    let back = json_roundtrip(
        &c,
        serde_json::json!({"[buffa.test.extjson.color]": "GREEN"}),
    );
    assert_eq!(back.extension(&COLOR), Some(1));
}

#[test]
fn enum_extension_json_accepts_numeric() {
    install_type_registry();
    let c: Carrier =
        serde_json::from_str(r#"{"[buffa.test.extjson.color]": 2}"#).expect("deserialize");
    assert_eq!(c.extension(&COLOR), Some(2));
}

#[test]
fn null_unsets_ordinary_extension() {
    install_type_registry();
    let c: Carrier = serde_json::from_value(serde_json::json!({
        "[buffa.test.extjson.weight]": null
    }))
    .expect("deserialize");
    assert_eq!(c.extension(&WEIGHT), None);
}

#[test]
fn null_unsets_message_extension() {
    install_type_registry();
    let c: Carrier = serde_json::from_value(serde_json::json!({
        "[buffa.test.extjson.ann]": null
    }))
    .expect("deserialize");
    assert_eq!(c.extension(&ANN), None);
}

#[test]
fn null_unsets_enum_extension() {
    install_type_registry();
    let c: Carrier = serde_json::from_value(serde_json::json!({
        "[buffa.test.extjson.color]": null
    }))
    .expect("deserialize");
    assert_eq!(c.extension(&COLOR), None);
}

#[test]
fn null_unsets_repeated_extension() {
    install_type_registry();
    let c: Carrier = serde_json::from_value(serde_json::json!({
        "[buffa.test.extjson.nums]": null
    }))
    .expect("deserialize");
    assert!(c.extension(&NUMS).is_empty());
}

#[test]
fn null_is_present_for_value_extension() {
    install_type_registry();
    let c: Carrier = serde_json::from_value(serde_json::json!({
        "[buffa.test.extjson.value]": null
    }))
    .expect("deserialize");
    let value = c.extension(&VALUE).expect("VALUE present");
    assert!(value.is_null());
    assert_eq!(
        serde_json::to_value(&c).expect("serialize"),
        serde_json::json!({"[buffa.test.extjson.value]": null})
    );
}

#[test]
fn null_is_present_for_null_value_extension() {
    install_type_registry();
    let c: Carrier = serde_json::from_value(serde_json::json!({
        "[buffa.test.extjson.null_value]": null
    }))
    .expect("deserialize");
    assert_eq!(c.extension(&NULL_VALUE), Some(0));
    assert_eq!(
        serde_json::to_value(&c).expect("serialize"),
        serde_json::json!({"[buffa.test.extjson.null_value]": null})
    );
}

#[test]
fn repeated_value_extension_preserves_null_elements() {
    install_type_registry();
    let c: Carrier = serde_json::from_value(serde_json::json!({
        "[buffa.test.extjson.values]": [null]
    }))
    .expect("deserialize");
    let values = c.extension(&VALUES);
    assert_eq!(values.len(), 1);
    assert!(values[0].is_null());
    assert_eq!(
        serde_json::to_value(&c).expect("serialize"),
        serde_json::json!({"[buffa.test.extjson.values]": [null]})
    );
}

#[test]
fn repeated_null_value_extension_preserves_null_elements() {
    install_type_registry();
    let c: Carrier = serde_json::from_value(serde_json::json!({
        "[buffa.test.extjson.null_values]": [null]
    }))
    .expect("deserialize");
    assert_eq!(c.extension(&NULL_VALUES), vec![0]);
    assert_eq!(
        serde_json::to_value(&c).expect("serialize"),
        serde_json::json!({"[buffa.test.extjson.null_values]": [null]})
    );
}

#[test]
fn null_unsets_repeated_value_and_null_value_extensions() {
    // The present-value exception is singular-only: `null` on the whole
    // repeated field is absence, as for every other repeated extension.
    install_type_registry();
    let c: Carrier = serde_json::from_value(serde_json::json!({
        "[buffa.test.extjson.values]": null,
        "[buffa.test.extjson.null_values]": null
    }))
    .expect("deserialize");
    assert!(c.extension(&VALUES).is_empty());
    assert!(c.extension(&NULL_VALUES).is_empty());
}

#[test]
fn repeated_scalar_extension_json_roundtrip() {
    let mut c = Carrier::default();
    c.set_extension(&NUMS, vec![1, -2, 3]);
    let back = json_roundtrip(
        &c,
        serde_json::json!({"[buffa.test.extjson.nums]": [1, -2, 3]}),
    );
    assert_eq!(back.extension(&NUMS), vec![1, -2, 3]);
}

#[test]
fn repeated_int64_extension_json_stringifies_elements() {
    let mut c = Carrier::default();
    c.set_extension(&BIGS, vec![7_i64, 9_999_999_999]);
    let back = json_roundtrip(
        &c,
        serde_json::json!({"[buffa.test.extjson.bigs]": ["7", "9999999999"]}),
    );
    assert_eq!(back.extension(&BIGS), vec![7, 9_999_999_999]);
}

#[test]
fn repeated_message_extension_json_roundtrip() {
    let mut c = Carrier::default();
    c.set_extension(
        &ANNS,
        vec![
            Ann {
                doc: Some("a".into()),
                ..Default::default()
            },
            Ann {
                doc: Some("b".into()),
                ..Default::default()
            },
        ],
    );
    let back = json_roundtrip(
        &c,
        serde_json::json!({
            "[buffa.test.extjson.anns]": [{"doc": "a"}, {"doc": "b"}]
        }),
    );
    let got = back.extension(&ANNS);
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].doc.as_deref(), Some("a"));
    assert_eq!(got[1].doc.as_deref(), Some("b"));
}

#[test]
fn nested_extensions_are_expanded_up_to_the_cap() {
    install_type_registry();
    let cap = buffa::type_registry::MAX_ANY_EXPANSION_DEPTH as usize;
    let wrap_kid = |kid: Tree, _| {
        let mut parent = Tree::default();
        parent.set_extension(&KID, kid);
        parent
    };
    let wrap_kids = |kid: Tree, _| {
        let mut parent = Tree::default();
        parent.set_extension(&KIDS, vec![kid]);
        parent
    };
    let at_cap = [
        (0..cap).fold(Tree::default(), wrap_kid),
        (0..cap).fold(Tree::default(), wrap_kids),
    ];
    let wrap_branch = |tree: Tree, _| {
        let mut parent = Tree::default();
        parent.set_extension(
            &BRANCH,
            Branch {
                tree: buffa::MessageField::some(tree),
                ..Default::default()
            },
        );
        parent
    };
    // The innermost message is past the cap, with the records of its extension.
    let mut two_kids = Tree::default();
    two_kids.set_extension(&KIDS, vec![Tree::default(), Tree::default()]);
    let past_cap = [
        (
            (0..cap + 1).fold(Tree::default(), wrap_kid),
            r#"[buffa.test.extjson.kid]: "\252\006\000""#,
        ),
        (
            (0..cap).fold(two_kids, wrap_kids),
            r#"[buffa.test.extjson.kids]: "\242\006\000\242\006\000""#,
        ),
        (
            (0..cap + 1).fold(Tree::default(), wrap_branch),
            r#"[buffa.test.extjson.branch]: "\263\006\n\000\264\006""#,
        ),
    ];

    for tree in at_cap {
        serde_json::to_string(&tree).expect("within the cap");
        // An `Any` around the extensions counts as one more level.
        let any = buffa_types::google::protobuf::Any::pack_message(&tree);
        serde_json::to_string(&any).expect_err("past the cap");
        assert_eq!(
            buffa::text::encode_to_string(&tree).matches('[').count(),
            cap
        );
    }
    for (tree, records) in past_cap {
        let err = serde_json::to_string(&tree).unwrap_err().to_string();
        assert!(err.contains(&format!("{cap} levels")), "{err}");
        // The first extension past the cap keeps its records, as bytes that the
        // parser refuses: an empty body would lose them without an error.
        let text = buffa::text::encode_to_string(&tree);
        assert_eq!(text.matches('[').count(), cap + 1, "{text}");
        assert!(text.contains(records), "{text}");
        let err = buffa::text::decode_from_str::<Tree>(&text).unwrap_err();
        assert_eq!(
            err.kind,
            buffa::text::ParseErrorKind::RecursionLimitExceeded
        );
    }
}

#[test]
fn text_reads_nested_expansions_up_to_the_cap() {
    let kid = |body: String| format!("[buffa.test.extjson.kid] {{{body}}}");
    let kids = |body: String| format!("[buffa.test.extjson.kids]: [{{{body}}}]");
    let branch = |body: String| format!("[buffa.test.extjson.branch] {{tree {{{body}}}}}");
    let any = |body: String| format!("any {{[{}] {{{body}}}}}", Tree::TYPE_URL);

    install_type_registry();
    let deepest = 10;
    let wraps: [&[&dyn Fn(String) -> String]; 5] = [
        &[&kid],
        &[&kids],
        &[&branch],
        &[&any],
        &[&any, &kid, &branch],
    ];
    for wraps in wraps {
        let nest = |depth| {
            let wraps = wraps.iter().cycle().take(depth);
            wraps.fold(String::new(), |body, wrap| wrap(body))
        };
        let tree: Tree = buffa::text::decode_from_str(&nest(deepest)).expect("within the cap");
        let written = buffa::text::encode_to_string(&tree);
        buffa::text::decode_from_str::<Tree>(&written).expect("what the encoder writes");
        // Nesting in an earlier value doesn't count for the next one.
        let twice = format!("{} {}", nest(deepest), nest(deepest));
        buffa::text::decode_from_str::<Tree>(&twice).expect("within the cap twice");

        let err = buffa::text::decode_from_str::<Tree>(&nest(deepest + 1)).unwrap_err();
        assert_eq!(
            err.kind,
            buffa::text::ParseErrorKind::RecursionLimitExceeded
        );
    }
}

#[test]
fn json_reads_nested_expansions_up_to_the_cap() {
    let kid = |tree| {
        let mut parent = Tree::default();
        parent.set_extension(&KID, tree);
        parent
    };
    let kids = |tree| {
        let mut parent = Tree::default();
        parent.set_extension(&KIDS, vec![tree]);
        parent
    };
    let branch = |tree| {
        let mut parent = Tree::default();
        parent.set_extension(
            &BRANCH,
            Branch {
                tree: buffa::MessageField::some(tree),
                ..Default::default()
            },
        );
        parent
    };
    let any = |tree: Tree| Tree {
        any: buffa::MessageField::some(Any::pack_message(&tree)),
        ..Default::default()
    };

    install_type_registry();
    let cap = buffa::type_registry::MAX_ANY_EXPANSION_DEPTH as usize;
    // The last one alternates, so `Any` and extensions must share the count.
    let wraps: [&[&dyn Fn(Tree) -> Tree]; 5] = [
        &[&kid],
        &[&kids],
        &[&branch],
        &[&any],
        &[&any, &kid, &branch],
    ];
    for (case, wraps) in wraps.into_iter().enumerate() {
        let nest = |depth| {
            let wraps = wraps.iter().cycle().take(depth);
            wraps.fold(Tree::default(), |tree, wrap| wrap(tree))
        };
        let at_cap = nest(cap);
        let json = serde_json::to_string(&at_cap).expect("within the cap");
        assert_eq!(serde_json::from_str::<Tree>(&json).unwrap(), at_cap);

        let past_cap = format!(r#"{{"[buffa.test.extjson.kid]":{json}}}"#);
        let err = serde_json::from_str::<Tree>(&past_cap).unwrap_err();
        let err = err.to_string();
        assert!(err.contains(&format!("{cap} levels")), "case {case}: {err}");
        // The refusal released every level it had entered.
        assert_eq!(serde_json::from_str::<Tree>(&json).unwrap(), at_cap);
    }
}

#[test]
fn dynamic_message_reads_json_nested_past_the_cap() {
    use buffa_descriptor::reflect::DynamicMessage;

    let depth = 60;
    let open = format!(r#"{{"@type":"{}","value":"#, Any::TYPE_URL);
    let json = format!("{}{{}}{}", open.repeat(depth), "}".repeat(depth));

    let pool = buffa_types::google::protobuf::__buffa::reflect::descriptor_pool();
    let index = pool.message_index("google.protobuf.Any").unwrap();
    let message = DynamicMessage::from_json(pool.clone(), index, &json).expect("no cap");
    let mut any: Any = message.to_message().expect("an Any");
    let mut levels = 0;
    while !any.type_url.is_empty() {
        any = buffa::Message::decode_from_slice(&any.value).expect("the next Any");
        levels += 1;
    }
    assert_eq!(levels, depth);
}

#[test]
fn repeated_enum_extension_json_roundtrip() {
    let mut c = Carrier::default();
    c.set_extension(&COLORS, vec![Color::RED.to_i32(), Color::BLUE.to_i32()]);
    let back = json_roundtrip(
        &c,
        serde_json::json!({"[buffa.test.extjson.colors]": ["RED", "BLUE"]}),
    );
    assert_eq!(back.extension(&COLORS), vec![0, 2]);
}

#[test]
fn multiple_extension_types_coexist_in_json() {
    let mut c = Carrier::default();
    c.x = Some(99);
    c.set_extension(&WEIGHT, 42);
    c.set_extension(&COLOR, Color::BLUE.to_i32());
    c.set_extension(&NUMS, vec![10, 20]);

    install_type_registry();
    let json = serde_json::to_value(&c).expect("serialize");
    // Key set, not order (serde_json object iteration order is deterministic
    // but tied to insertion; the flatten wrapper emits in unknown-field order).
    assert_eq!(json["x"], serde_json::json!(99));
    assert_eq!(json["[buffa.test.extjson.weight]"], serde_json::json!(42));
    assert_eq!(
        json["[buffa.test.extjson.color]"],
        serde_json::json!("BLUE")
    );
    assert_eq!(
        json["[buffa.test.extjson.nums]"],
        serde_json::json!([10, 20])
    );

    let back: Carrier = serde_json::from_value(json).expect("deserialize");
    assert_eq!(back.x, Some(99));
    assert_eq!(back.extension(&WEIGHT), Some(42));
    assert_eq!(back.extension(&COLOR), Some(2));
    assert_eq!(back.extension(&NUMS), vec![10, 20]);
}

// ── Codegen-emitted Any entries via register_types ────────────────────────
//
// `register_types` populates BOTH the extension registry and the Any registry;
// these tests verify the Any half. `install_type_registry()` installs the
// unified registry once, so `with_any_registry` sees every message in
// ext_json.proto.

#[test]
fn json_any_const_has_correct_shape() {
    // The `#[doc(hidden)]` const is stable enough to name directly in tests
    // — if codegen renames it, this test catches the drift.
    use crate::extjson::__CARRIER_JSON_ANY;
    assert_eq!(__CARRIER_JSON_ANY.type_url, Carrier::TYPE_URL);
    assert!(!__CARRIER_JSON_ANY.is_wkt, "user messages are not WKTs");
}

#[test]
fn register_types_populates_any_registry() {
    install_type_registry();
    buffa::any_registry::with_any_registry(|r| {
        let r = r.expect("registry installed by install_type_registry");
        // Every message in ext_json.proto: Carrier and Ann.
        assert!(r.lookup(Carrier::TYPE_URL).is_some());
        assert!(r.lookup(Ann::TYPE_URL).is_some());
        // Not WKTs — codegen always emits is_wkt: false.
        assert!(!r.lookup(Carrier::TYPE_URL).unwrap().is_wkt);
    });
}

#[test]
fn any_json_resolves_a_generated_message_by_its_bare_name() {
    use buffa::json::{with_json_parse_options, JsonParseOptions};
    use buffa_types::google::protobuf::Any;

    install_type_registry();
    let json = r#"{"@type":"buffa.test.extjson.Ann","doc":"bare"}"#;
    let any: Any = serde_json::from_str(json).expect("bare name resolves");
    assert_eq!(any.type_url, "buffa.test.extjson.Ann");
    let ann: Ann = any.unpack_message().expect("decode").expect("is an Ann");
    assert_eq!(ann.doc.as_deref(), Some("bare"));
    assert_eq!(serde_json::to_string(&any).expect("serialize"), json);

    let strict = JsonParseOptions::new().strict_any_type_urls(true);
    with_json_parse_options(&strict, || {
        let err = serde_json::from_str::<Any>(json).expect_err("strict rejects a bare name");
        assert!(err.to_string().contains("must contain a '/'"), "{err}");
    });
}

#[test]
fn json_any_roundtrips_message_through_json() {
    // Exercise the generated fn pointers directly: encode a message to wire
    // bytes, run it through the entry's to_json, verify the JSON shape, then
    // back through from_json and verify the bytes decode to the same message.
    // This is what Any's serde impl does under the hood.
    use crate::extjson::__ANN_JSON_ANY;
    use buffa::Message;

    let ann = Ann {
        doc: Some("via any entry".into()),
        priority: Some(3),
        ..Default::default()
    };
    let wire = ann.encode_to_vec();

    let json = (__ANN_JSON_ANY.to_json)(&wire).expect("to_json");
    assert_eq!(json["doc"], serde_json::json!("via any entry"));
    assert_eq!(json["priority"], serde_json::json!(3));

    let bytes_back = (__ANN_JSON_ANY.from_json)(json).expect("from_json");
    let ann_back = Ann::decode_from_slice(&bytes_back).expect("decode");
    assert_eq!(ann_back.doc.as_deref(), Some("via any entry"));
    assert_eq!(ann_back.priority, Some(3));
}

// ── `float` digits ────────────────────────────────────────────────────────

#[test]
fn float_in_an_extension_keeps_its_shortest_digits() {
    let ann = Ann {
        score: Some(0.1),
        ..Default::default()
    };
    let mut c = Carrier::default();
    c.set_extension(&ANN, ann.clone());
    c.set_extension(&ANNS, vec![ann]);
    c.set_extension(&RATIO, 0.1);
    c.set_extension(&RATIOS, vec![1e-7, 3.3]);
    let back = json_roundtrip(
        &c,
        serde_json::json!({
            "[buffa.test.extjson.ann]": {"score": 0.1},
            "[buffa.test.extjson.anns]": [{"score": 0.1}],
            "[buffa.test.extjson.ratio]": 0.1,
            "[buffa.test.extjson.ratios]": [1e-7, 3.3],
        }),
    );
    assert_eq!(back.extension(&RATIO), Some(0.1));
    assert_eq!(back.extension(&RATIOS), vec![1e-7, 3.3]);
}

#[test]
fn float_in_a_group_extension_keeps_its_shortest_digits() {
    use crate::groupext::__buffa::ext::{DELIM_INNER, DELIM_REPEATED};
    use crate::groupext::{Carrier, Inner};

    install_type_registry();
    let inner = Inner {
        f: Some(0.1),
        ..Default::default()
    };
    let mut c = Carrier::default();
    c.set_extension(&DELIM_INNER, inner.clone());
    c.set_extension(&DELIM_REPEATED, vec![inner]);
    assert_eq!(
        serde_json::to_value(&c).expect("serialize"),
        serde_json::json!({
            "[buffa.test.groupext.delim_inner]": {"f": 0.1},
            "[buffa.test.groupext.delim_repeated]": [{"f": 0.1}],
        })
    );
}

#[test]
fn float_in_an_any_keeps_its_shortest_digits() {
    install_type_registry();
    let ann = Ann {
        score: Some(0.1),
        ..Default::default()
    };
    let any = Any::pack_message(&ann);
    let json = r#"{"@type":"type.googleapis.com/buffa.test.extjson.Ann","score":0.1}"#;
    assert_eq!(serde_json::to_string(&any).expect("serialize"), json);

    // The payload of the outer `Any` holds the `Any` above.
    let tree = Tree {
        any: buffa::MessageField::some(any),
        ..Default::default()
    };
    assert_eq!(
        serde_json::to_string(&Any::pack_message(&tree)).expect("serialize"),
        format!(r#"{{"@type":"type.googleapis.com/buffa.test.extjson.Tree","any":{json}}}"#),
    );
}
