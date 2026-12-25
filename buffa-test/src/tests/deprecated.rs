//! `[deprecated = true]`: marking a field, oneof variant or enum value
//! deprecated must not change what the codec does — the value still
//! round-trips, prints, and serializes. Reading these fields from consumer code is exactly what the
//! `#[deprecated]` markers exist to warn about, hence the module-level allow.

#![allow(deprecated)]

use crate::deprecated::__buffa::oneof;
use crate::deprecated::__buffa::view::{LegacyProfileOwnedView, LegacyProfileView};
use crate::deprecated::*;
use buffa::text::encode_to_string;
use buffa::{Enumeration, Message, MessageView};

fn profile() -> LegacyProfile {
    LegacyProfile {
        display_name: "Ada".to_string(),
        nick: "ada-l".to_string(),
        old_tags: vec!["legacy".to_string(), "archived".to_string()],
        old_attrs: [("tier".to_string(), "0".to_string())]
            .into_iter()
            .collect(),
        counter: 7,
        levels: Some(Levels {
            low: 1,
            high: 9,
            ..Default::default()
        })
        .into(),
        channel: Some(oneof::legacy_profile::Channel::Email(
            "ada@example.com".to_string(),
        )),
        ..Default::default()
    }
}

#[test]
fn deprecated_fields_round_trip() {
    let decoded = crate::tests::round_trip(&profile());
    assert_eq!(decoded.display_name, "Ada");
    assert_eq!(decoded.nick, "ada-l");
    assert_eq!(decoded.old_tags, vec!["legacy", "archived"]);
    assert_eq!(decoded.old_attrs.get("tier").map(String::as_str), Some("0"));
    assert_eq!(decoded.counter, 7);
    assert_eq!(
        decoded.levels.as_option().map(|l| (l.low, l.high)),
        Some((1, 9))
    );
}

#[test]
fn deprecated_values_survive_view_round_trip() {
    let bytes = profile().encode_to_vec();
    let view = LegacyProfileView::decode_view(&bytes).expect("view decode");
    let owned = view.to_owned_message().expect("view to_owned");
    assert_eq!(owned, profile());
}

#[test]
fn deprecated_fields_read_through_the_view_and_its_owned_handle() {
    let bytes = profile().encode_to_vec();
    let view = LegacyProfileView::decode_view(&bytes).expect("view decode");
    assert_eq!(view.display_name, "Ada");
    assert_eq!(view.counter, 7);
    assert!(format!("{view:?}").contains("display_name: \"Ada\""));

    let handle = LegacyProfileOwnedView::decode(bytes.into()).expect("owned view decode");
    assert_eq!(handle.display_name(), "Ada");
    assert_eq!(handle.counter(), 7);
    assert_eq!(handle.old_tags().iter().count(), 2);
}

#[test]
fn has_accessors_of_deprecated_required_fields_report_presence() {
    use crate::deprecated_proto2::__buffa::view::QuotaView;
    use crate::deprecated_proto2::{Limits, Quota};

    let absent = QuotaView::default();
    assert!(!absent.has_limits());
    assert!(!absent.has_code());

    let bytes = Quota {
        limits: Some(Limits::default()).into(),
        code: 0,
        ..Default::default()
    }
    .encode_to_vec();
    let view = QuotaView::decode_view(&bytes).expect("view decode");
    assert!(view.has_limits());
    assert!(view.has_code());
}

#[test]
fn deprecated_enum_value_keeps_name_and_default_semantics() {
    assert_eq!(Routing::LEGACY.to_i32(), 1);
    assert_eq!(Routing::LEGACY.proto_name(), "LEGACY");
    // The alias names the same value, so it resolves to the same variant.
    assert_eq!(Routing::OLD_LEGACY, Routing::LEGACY);
    assert_eq!(
        Routing::from_proto_name("OLD_LEGACY"),
        Some(Routing::LEGACY)
    );
    assert!(
        Routing::values().contains(&Routing::LEGACY),
        "values() must still list the deprecated value"
    );
    // Deprecation of the first value does not move the declared default.
    assert_eq!(Degenerate::default(), Degenerate::DEAD);
}

#[test]
fn text_and_json_still_carry_deprecated_fields() {
    let text = encode_to_string(&profile());
    assert!(text.contains("display_name"), "text: {text}");
    assert!(text.contains("counter: 7"), "text: {text}");

    let json = serde_json::to_string(&profile()).expect("json encode");
    assert!(json.contains("\"displayName\":\"Ada\""), "json: {json}");
    let decoded: LegacyProfile = serde_json::from_str(&json).expect("json decode");
    assert_eq!(decoded.display_name, "Ada");
}

#[test]
fn deprecated_oneof_variants_round_trip_in_every_format() {
    use crate::deprecated::__buffa::view::LegacyContactView;
    use oneof::legacy_contact::Method;

    for method in [
        Method::Fax("555".to_string()),
        Method::from(Levels {
            low: 1,
            high: 9,
            ..Default::default()
        }),
        Method::Raw(vec![0, 159]),
        Method::Routing(Routing::LEGACY.into()),
        Method::Pager("42".to_string()),
    ] {
        let msg = LegacyContact {
            method: Some(method),
            ..Default::default()
        };
        assert_eq!(crate::tests::round_trip(&msg), msg);

        let bytes = msg.encode_to_vec();
        let view = LegacyContactView::decode_view(&bytes).expect("view decode");
        assert_eq!(view.to_owned_message().expect("view to_owned"), msg);

        let json = serde_json::to_string(&msg).expect("json encode");
        assert_eq!(serde_json::to_string(&view).expect("view json"), json);
        let decoded: LegacyContact = serde_json::from_str(&json).expect("json decode");
        assert_eq!(decoded, msg, "json: {json}");

        let text = encode_to_string(&msg);
        let decoded: LegacyContact = buffa::text::decode_from_str(&text).expect("text decode");
        assert_eq!(decoded, msg, "text: {text}");
    }
}

#[test]
fn deprecated_oneof_variants_round_trip_through_the_lazy_view() {
    use crate::deprecated::__buffa::lazy_view::LegacyContactLazyView;
    use crate::deprecated::legacy_contact::MethodLazyView;
    use buffa::LazyMessageView;
    use oneof::legacy_contact::Method;

    for method in [
        Method::Fax("555".to_string()),
        Method::from(Levels {
            low: 1,
            high: 9,
            ..Default::default()
        }),
        Method::Pager("42".to_string()),
    ] {
        let msg = LegacyContact {
            method: Some(method),
            ..Default::default()
        };
        let bytes = msg.encode_to_vec();
        let view = LegacyContactLazyView::decode_lazy(&bytes).expect("lazy decode");
        match (&view.method, &msg.method) {
            (Some(MethodLazyView::Fax(v)), Some(Method::Fax(m))) => assert_eq!(v, m),
            (Some(MethodLazyView::Pager(v)), Some(Method::Pager(m))) => assert_eq!(v, m),
            (Some(MethodLazyView::Levels(v)), Some(Method::Levels(m))) => {
                let levels = v.get_or_default().expect("deferred decode");
                assert_eq!((levels.low, levels.high), (m.low, m.high));
            }
            other => panic!("variants differ: {other:?}"),
        }
        assert_eq!(view.to_owned_message().expect("lazy to_owned"), msg);
        assert_eq!(view.encode_to_vec(), bytes);
    }
}

/// With `deprecated_markers(false)`, code that denies the lint may name the
/// variants, the fields and the enum values that have the option.
#[deny(deprecated)]
#[test]
fn markers_turned_off_leave_variants_quiet() {
    use crate::deprecated_unmarked::__buffa::lazy_view::LegacyContactLazyView;
    use crate::deprecated_unmarked::legacy_contact::{Method, MethodLazyView, MethodView};
    use crate::deprecated_unmarked::{Audit, LegacyContact, LegacyContactView, Levels, Routing};
    use buffa::LazyMessageView;

    let msg = LegacyContact {
        method: Some(Method::Levels(Box::new(Levels {
            low: 1,
            ..Default::default()
        }))),
        ..Default::default()
    };
    let bytes = msg.encode_to_vec();
    let view = LegacyContactView::decode_view(&bytes).expect("view decode");
    assert!(matches!(&view.method, Some(MethodView::Levels(l)) if l.low == 1));
    let lazy = LegacyContactLazyView::decode_lazy(&bytes).expect("lazy decode");
    assert!(matches!(&lazy.method, Some(MethodLazyView::Levels(_))));
    assert_eq!(lazy.to_owned_message().expect("lazy to_owned"), msg);

    assert_eq!(Audit::default().legacy_action, "");
    assert_eq!(Routing::LEGACY.to_i32(), 1);
}

#[test]
fn deprecated_oneof_variants_round_trip_through_the_table_codec() {
    use oneof::table_contact::Method;

    for method in [
        Method::Fax("555".to_string()),
        Method::from(Levels {
            low: 1,
            high: 9,
            ..Default::default()
        }),
        Method::Code(7),
    ] {
        let msg = TableContact {
            method: Some(method),
            ..Default::default()
        };
        assert_eq!(crate::tests::round_trip(&msg), msg);
    }
}

/// The proto2 half: `[default = OLD]` where `OLD` is deprecated stays the
/// declared default. That default is also why the generated `Default` impl and
/// `clear` need the guard — they name the deprecated variant.
#[test]
fn deprecated_enum_default_is_still_the_declared_default() {
    use crate::deprecated_proto2::{Holder, Size};

    assert_eq!(Holder::default().size, Size::OLD);
    let mut holder = Holder {
        size: Size::NEW,
        note: Some("n".to_string()),
        ..Default::default()
    };
    <Holder as Message>::clear(&mut holder);
    assert_eq!(
        holder.size,
        Size::OLD,
        "clear restores the declared default"
    );
    assert!(holder.note.is_none());
}

/// An alias of a deprecated value as the declared default: `STARTER` is
/// number 1, whose variant is `BASIC`.
#[test]
fn alias_of_deprecated_value_is_still_the_declared_default() {
    use crate::deprecated_proto2::{Plan, Tier};

    assert_eq!(Plan::default().tier, Tier::BASIC);
    assert_eq!(Tier::STARTER, Tier::BASIC);
}

/// An enum with a deprecated value implements `Arbitrary` without the derive.
/// The impl maps input to variants exactly as the derive does, so marking a
/// value deprecated does not change what a fuzz input builds.
#[cfg(feature = "arbitrary")]
#[test]
fn arbitrary_for_a_deprecated_enum_matches_the_derive() {
    use arbitrary::{Arbitrary, Unstructured};

    /// As many variants as `Routing` has, in the same order.
    #[derive(Arbitrary, Clone, Copy, Debug)]
    enum Derived {
        Unspecified,
        Legacy,
        Modern,
    }

    // Declaration order, which is the order the derive numbers variants in.
    let declared = [
        Routing::ROUTING_UNSPECIFIED,
        Routing::LEGACY,
        Routing::MODERN,
    ];
    assert_eq!(Routing::values(), declared);
    assert_eq!(Routing::size_hint(0), Derived::size_hint(0));
    for seed in 0..=u8::MAX {
        // Vary the high byte of the little-endian `u32`, which decides the
        // variant, and leave bytes after it for the next draw.
        let raw = [0x5a, 0xa5, 0x3c, seed, 9, 9];
        let mut ours = Unstructured::new(&raw);
        let mut theirs = Unstructured::new(&raw);
        let routing = Routing::arbitrary(&mut ours).unwrap();
        let derived = Derived::arbitrary(&mut theirs).unwrap();
        assert_eq!(routing, declared[derived as usize], "seed {seed}");
        assert_eq!(ours.len(), theirs.len(), "seed {seed}");
    }
    // Exhausted input yields the first value, as it does for the derive.
    assert_eq!(
        Routing::arbitrary(&mut Unstructured::new(&[])).unwrap(),
        declared[0]
    );

    // The messages keep the derive.
    LegacyProfile::arbitrary(&mut Unstructured::new(&[7; 64])).expect("arbitrary message");
}

/// A oneof enum with deprecated variants keeps the derive, which reaches each
/// of them.
#[cfg(feature = "arbitrary")]
#[test]
fn arbitrary_reaches_deprecated_oneof_variants() {
    use arbitrary::{Arbitrary, Unstructured};
    use oneof::legacy_contact::Method;

    let mut seen = std::collections::HashSet::new();
    for seed in 0..=u8::MAX {
        // The high byte of the first little-endian `u32` picks the variant.
        let raw = [0, 0, 0, seed, 1, 2, 3, 4, 5, 6, 7, 8, 9, 9, 9, 9];
        let method = Method::arbitrary(&mut Unstructured::new(&raw)).expect("arbitrary oneof");
        seen.insert(std::mem::discriminant(&method));
    }
    assert_eq!(seen.len(), 6, "every variant of `method` is reachable");
}
