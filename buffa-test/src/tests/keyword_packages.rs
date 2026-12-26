//! Proto packages with a segment named `crate`, `super` or `self`.
//!
//! Compilation of the generated code is the primary regression guard. With an
//! unescaped `super`, the path to `kw.super.v1.Target` would lead to the
//! message of the same name in package `v1`, so the tests also name the type
//! they expect.

use super::round_trip;
use crate::keyword_packages::kw::{app, crate_, self_, super_};

#[test]
fn references_name_the_escaped_modules() {
    let msg = app::Holder {
        from_crate: buffa::MessageField::some(crate_::v1::Target {
            name: "crate".into(),
            ..Default::default()
        }),
        from_super: buffa::MessageField::some(super_::v1::Target {
            name: "super".into(),
            sibling: buffa::MessageField::some(crate_::v1::Target {
                name: "sibling".into(),
                ..Default::default()
            }),
            ..Default::default()
        }),
        from_self: vec![self_::v1::Target {
            name: "self".into(),
            ..Default::default()
        }],
        inner: buffa::MessageField::some(app::holder::Inner {
            nested: buffa::MessageField::some(super_::v1::target::Nested {
                id: 7,
                ..Default::default()
            }),
            ..Default::default()
        }),
        pick: Some(app::holder::Pick::from(crate_::v1::Target {
            name: "picked".into(),
            ..Default::default()
        })),
        ..Default::default()
    };
    assert_eq!(round_trip(&msg), msg);

    let json = serde_json::to_string(&msg).expect("serialize");
    assert_eq!(
        serde_json::from_str::<app::Holder>(&json).expect("deserialize"),
        msg
    );
}

#[test]
fn views_name_the_escaped_modules() {
    use buffa::{Message, MessageView};

    let bytes = app::Holder {
        from_super: buffa::MessageField::some(super_::v1::Target {
            name: "super".into(),
            ..Default::default()
        }),
        ..Default::default()
    }
    .encode_to_vec();
    let view = app::HolderView::decode_view(&bytes).expect("decode");
    let from_super: &super_::v1::TargetView<'_> = &view.from_super;
    assert_eq!(from_super.name, "super");
}
