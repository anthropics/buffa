//! `codec_strategy = Table` against the default unrolled codec.
//!
//! `build.rs` compiles each schema under two package names, one unrolled and
//! one with the table codec, so every message exists in both forms; `lib.rs`
//! lists the modules. The tests build the same value in both, and check that
//! the two codecs produce the same bytes and sizes, decode the same values,
//! and reject the same malformed input with the same error.

use core::fmt::Debug;

use buffa::{DecodeError, Message};

use super::{length_delimited_field, varint_field};

mod maps;

/// The error, or the value's re-encoding and `Debug` text.
type Outcome = Result<(Vec<u8>, String), DecodeError>;

/// The `Debug` text has the `Rpc` prefix of the `tcx` types removed, so that
/// they compare with the unprefixed ones.
fn outcome<M: Message + Debug>(wire: &[u8]) -> Outcome {
    M::decode_from_slice(wire).map(|m| (m.encode_to_vec(), format!("{m:?}").replace("Rpc", "")))
}

/// Decode `wire` with both codecs from a buffer of two chunks, split at every
/// offset, and require the outcomes to equal the one from a single slice.
#[track_caller]
fn assert_same_chained<U: Message + Debug, T: Message + Debug>(wire: &[u8]) {
    use buffa::bytes::Buf;
    let (unrolled, table) = (outcome::<U>(wire), outcome::<T>(wire));
    assert_eq!(unrolled, table);
    for split in 0..=wire.len() {
        let (head, tail) = wire.split_at(split);
        let u = U::decode(&mut head.chain(tail)).map(|m| (m.encode_to_vec(), format!("{m:?}")));
        let t = T::decode(&mut head.chain(tail))
            .map(|m| (m.encode_to_vec(), format!("{m:?}").replace("Rpc", "")));
        assert_eq!(u, unrolled, "unrolled, split at {split}");
        assert_eq!(t, table, "table, split at {split}");
    }
}

/// Decode `wire` with both codecs and require the same outcome.
///
/// One difference is allowed, between two rejections, and only when
/// `may_overrun`, which is for a message that has sub-messages. The unrolled
/// codec reads a sub-message's fields from the whole buffer, so a string or
/// group that runs past the end of its sub-message is read, and possibly
/// rejected for its content, before the overrun is noticed. The table decodes a
/// sub-message from a slice of exactly its length, so it reports
/// `UnexpectedEof` first.
#[track_caller]
fn assert_same_decode<U: Message + Debug, T: Message + Debug>(wire: &[u8], may_overrun: bool) {
    let (unrolled, table) = (outcome::<U>(wire), outcome::<T>(wire));
    let both_rejected_and_table_hit_the_end =
        may_overrun && unrolled.is_err() && table == Err(DecodeError::UnexpectedEof);
    assert!(
        unrolled == table || both_rejected_and_table_hit_the_end,
        "codecs disagree on {wire:02x?}: unrolled {unrolled:?}, table {table:?}"
    );
}

/// Both codecs encode `unrolled` and `table` (the same value in each form) to
/// the same bytes and length, and both decode those bytes to the same value.
#[track_caller]
fn assert_same_codec<U: Message + Debug + PartialEq, T: Message + Debug + PartialEq>(
    unrolled: &U,
    table: &T,
) -> Vec<u8> {
    let wire = unrolled.encode_to_vec();
    assert_eq!(wire, table.encode_to_vec(), "encoded bytes differ");
    assert_eq!(unrolled.encoded_len(), table.encoded_len());
    assert_eq!(wire.len(), table.encoded_len() as usize);
    let (mut framed_u, mut framed_t) = (Vec::new(), Vec::new());
    unrolled.encode_length_delimited(&mut framed_u);
    table.encode_length_delimited(&mut framed_t);
    assert_eq!(framed_u, framed_t, "length-delimited bytes differ");
    assert_eq!(
        unrolled.encode_to_bytes(),
        table.encode_to_bytes(),
        "encode_to_bytes differs"
    );
    let decoded_t = T::decode_from_slice(&wire).expect("table decodes its own output");
    assert_eq!(&decoded_t, table);
    assert_eq!(decoded_t.encode_to_vec(), wire);
    let decoded_u = U::decode_from_slice(&wire).expect("unrolled decodes its own output");
    assert_eq!(&decoded_u, unrolled);
    assert_eq!(format!("{decoded_u:?}"), format!("{decoded_t:?}"));
    wire
}

/// Both codecs give the same outcome on every prefix of `wire`, on every input
/// that differs from it in one byte, and on a run of pseudo-random inputs.
#[track_caller]
fn assert_same_on_corrupt_input<U: Message + Debug, T: Message + Debug>(
    wire: &[u8],
    may_overrun: bool,
) {
    for end in 0..=wire.len() {
        assert_same_decode::<U, T>(&wire[..end], may_overrun);
    }
    let mut flipped = wire.to_vec();
    for i in 0..wire.len() {
        let original = flipped[i];
        for xor in [0x01, 0x07, 0x80, 0xff] {
            flipped[i] = original ^ xor;
            assert_same_decode::<U, T>(&flipped, may_overrun);
        }
        flipped[i] = original;
    }
    // xorshift64, so the run is the same every time.
    let mut state = 0x9e37_79b9_7f4a_7c15_u64 ^ wire.len() as u64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for _ in 0..3000 {
        let len = (next() % 48) as usize;
        let mut noise: Vec<u8> = (0..len).map(|_| next() as u8).collect();
        assert_same_decode::<U, T>(&noise, may_overrun);
        // Noise after a valid prefix reaches the later fields.
        let keep = (next() as usize) % (wire.len() + 1);
        noise.splice(0..0, wire[..keep].iter().copied());
        assert_same_decode::<U, T>(&noise, may_overrun);
    }
}

/// Builds the same values in a generated module, `$m`: `tcu` or `tct`.
macro_rules! samples {
    ($name:ident, $m:ident) => {
        mod $name {
            use crate::$m::{Color, Inner, Nested, Optionals, Repeateds, Scalars, Sparse};
            use buffa::{EnumValue, MessageField};

            pub fn inner(id: i32, label: &str, tags: &[i32]) -> Inner {
                Inner {
                    id,
                    label: label.into(),
                    tags: tags.to_vec(),
                    ..Default::default()
                }
            }

            pub fn scalars() -> Scalars {
                Scalars {
                    i32: -7,
                    i64: i64::MIN,
                    u32: u32::MAX,
                    u64: u64::MAX,
                    s32: -300,
                    s64: i64::MAX,
                    b: true,
                    f32: 0xdead_beef,
                    f64: 0x0123_4567_89ab_cdef,
                    sf32: i32::MIN,
                    sf64: -5,
                    fl: 1.5,
                    db: -2.25,
                    s: "héllo".into(),
                    by: vec![0, 255, 7],
                    color: EnumValue::from(Color::GREEN),
                    ..Default::default()
                }
            }

            /// Explicit presence: every field set, several to a zero value.
            pub fn optionals() -> Optionals {
                Optionals {
                    i32: Some(0),
                    i64: Some(-1),
                    u32: Some(0),
                    u64: Some(1 << 40),
                    s32: Some(0),
                    s64: Some(-1),
                    b: Some(false),
                    f32: Some(0),
                    f64: Some(9),
                    sf32: Some(0),
                    sf64: Some(-9),
                    fl: Some(0.0),
                    db: Some(f64::MAX),
                    s: Some(String::new()),
                    by: Some(Vec::new()),
                    color: Some(EnumValue::from(Color::COLOR_UNSPECIFIED)),
                    ..Default::default()
                }
            }

            pub fn repeateds() -> Repeateds {
                Repeateds {
                    i32: vec![1, -1, 300, i32::MIN],
                    i64: vec![0, i64::MAX],
                    u32: vec![u32::MAX, 0],
                    u64: vec![u64::MAX],
                    s32: vec![-1, 1, -300],
                    s64: vec![i64::MIN, 5],
                    b: vec![true, false, true],
                    f32: vec![1, 2, 3],
                    f64: vec![u64::MAX, 0],
                    sf32: vec![-1, 1],
                    sf64: vec![i64::MIN],
                    fl: vec![0.5, -0.5, f32::INFINITY],
                    db: vec![1.0e300, -0.0],
                    s: vec!["a".into(), String::new(), "ccc".into()],
                    by: vec![vec![1, 2], Vec::new(), vec![255]],
                    color: vec![
                        EnumValue::from(Color::RED),
                        EnumValue::from(Color::GREEN),
                        EnumValue::from(9),
                    ],
                    unpacked_i32: vec![4, 5, 6],
                    unpacked_color: vec![EnumValue::from(Color::GREEN), EnumValue::from(-3)],
                    ..Default::default()
                }
            }

            pub fn nested() -> Nested {
                let leaf = Nested {
                    tail: 3,
                    ..Default::default()
                };
                let mid = Nested {
                    tail: 2,
                    next: MessageField::some(leaf.clone()),
                    kids: vec![leaf.clone(), Nested::default()],
                    ..Default::default()
                };
                Nested {
                    inner: MessageField::some(inner(1, "one", &[1, 2, 3])),
                    inners: vec![inner(2, "two", &[]), Inner::default(), inner(3, "", &[9])],
                    scalars: MessageField::some(scalars()),
                    optionals: MessageField::some(optionals()),
                    repeateds: MessageField::some(repeateds()),
                    next: MessageField::some(mid.clone()),
                    kids: vec![mid, leaf],
                    tail: 1,
                    ..Default::default()
                }
            }

            pub fn sparse() -> Sparse {
                Sparse {
                    a: 1,
                    mid: -2,
                    far: "far".into(),
                    max: 3,
                    ..Default::default()
                }
            }
        }
    };
}

samples!(u, tcu);
samples!(t, tct);

#[test]
fn scalars_agree() {
    let wire = assert_same_codec(&u::scalars(), &t::scalars());
    assert_same_on_corrupt_input::<crate::tcu::Scalars, crate::tct::Scalars>(&wire, false);
}

#[test]
fn explicit_presence_is_kept_for_zero_values() {
    let wire = assert_same_codec(&u::optionals(), &t::optionals());
    // Every field is on the wire, though many hold the type's zero value.
    let decoded = <crate::tct::Optionals as Message>::decode_from_slice(&wire).unwrap();
    assert_eq!(decoded.i32, Some(0));
    assert_eq!(decoded.s, Some(String::new()));
    assert_same_on_corrupt_input::<crate::tcu::Optionals, crate::tct::Optionals>(&wire, false);
}

#[test]
fn repeated_fields_agree() {
    let wire = assert_same_codec(&u::repeateds(), &t::repeateds());
    assert_same_on_corrupt_input::<crate::tcu::Repeateds, crate::tct::Repeateds>(&wire, false);
}

#[test]
fn nested_messages_agree() {
    let wire = assert_same_codec(&u::nested(), &t::nested());
    assert_same_on_corrupt_input::<crate::tcu::Nested, crate::tct::Nested>(&wire, true);
}

#[test]
fn sparse_field_numbers_agree() {
    let wire = assert_same_codec(&u::sparse(), &t::sparse());
    assert_same_on_corrupt_input::<crate::tcu::Sparse, crate::tct::Sparse>(&wire, false);
}

#[test]
fn empty_and_default_messages_encode_to_nothing() {
    assert!(crate::tct::Nested::default().encode_to_vec().is_empty());
    assert!(crate::tct::Empty::default().encode_to_vec().is_empty());
    assert_eq!(crate::tct::Nested::default().encoded_len(), 0);
}

#[test]
fn unpacked_and_packed_input_are_both_accepted() {
    // Field 1 of `Repeateds` is packed; a sender may write it unpacked, and
    // field 17 is unpacked but a sender may pack it.
    let mut wire = Vec::new();
    wire.extend(varint_field(1, 5));
    wire.extend(varint_field(1, 6));
    wire.extend(length_delimited_field(17, &[7, 8]));
    wire.extend(varint_field(17, 9));
    assert_same_decode::<crate::tcu::Repeateds, crate::tct::Repeateds>(&wire, false);
    let decoded = <crate::tct::Repeateds as Message>::decode_from_slice(&wire).unwrap();
    assert_eq!(decoded.i32, [5, 6]);
    assert_eq!(decoded.unpacked_i32, [7, 8, 9]);
}

#[test]
fn unknown_fields_are_kept() {
    let mut wire = u::scalars().encode_to_vec();
    wire.extend(varint_field(999, 42));
    wire.extend(length_delimited_field(1000, b"xyz"));
    // A group with an unknown field inside.
    wire.extend([0xf3, 0x3e]);
    wire.extend(varint_field(1, 5));
    wire.extend([0xf4, 0x3e]);
    assert_same_decode::<crate::tcu::Scalars, crate::tct::Scalars>(&wire, false);
    let decoded = <crate::tct::Scalars as Message>::decode_from_slice(&wire).unwrap();
    assert!(!decoded.__buffa_unknown_fields.is_empty());
    assert_eq!(decoded.encode_to_vec().len(), wire.len());
    // Unknown fields come back out, and clear() drops them.
    let mut cleared = decoded;
    cleared.clear();
    assert_eq!(cleared, crate::tct::Scalars::default());
}

#[test]
fn a_known_field_with_the_wrong_wire_type_is_unknown_alike() {
    // `i32` (field 1) as a length-delimited record, `s` (field 14) as a varint.
    let mut wire = length_delimited_field(1, b"ab");
    wire.extend(varint_field(14, 3));
    assert_same_decode::<crate::tcu::Scalars, crate::tct::Scalars>(&wire, false);
}

#[test]
fn merging_appends_repeated_and_merges_singular_message_fields() {
    let first = t::nested().encode_to_vec();
    let second = {
        let mut m = t::nested();
        m.tail = 99;
        m.inner = buffa::MessageField::some(t::inner(50, "", &[4]));
        m.encode_to_vec()
    };
    let mut merged_t = crate::tct::Nested::default();
    merged_t.merge_from_slice(&first).unwrap();
    merged_t.merge_from_slice(&second).unwrap();
    let mut merged_u = crate::tcu::Nested::default();
    merged_u.merge_from_slice(&first).unwrap();
    merged_u.merge_from_slice(&second).unwrap();
    assert_eq!(merged_t.encode_to_vec(), merged_u.encode_to_vec());
    assert_eq!(format!("{merged_t:?}"), format!("{merged_u:?}"));
    // The repeated field doubled, and the label of the merged `inner` survived
    // the second message's empty label.
    assert_eq!(merged_t.kids.len(), 4);
    assert_eq!(merged_t.inner.label, "one");
    assert_eq!(merged_t.inner.id, 50);
    assert_eq!(merged_t.tail, 99);
}

#[test]
fn recursion_depth_is_limited_like_the_unrolled_codec() {
    // `next` nested a thousand deep.
    let mut wire = Vec::new();
    for _ in 0..1000 {
        let mut outer = length_delimited_field(6, &wire);
        std::mem::swap(&mut outer, &mut wire);
    }
    assert_same_decode::<crate::tcu::Nested, crate::tct::Nested>(&wire, true);
    assert!(<crate::tct::Nested as Message>::decode_from_slice(&wire).is_err());
}

#[test]
fn invalid_utf8_is_rejected() {
    let wire = length_delimited_field(14, &[0xff, 0xfe]);
    assert_eq!(
        <crate::tct::Scalars as Message>::decode_from_slice(&wire),
        Err(DecodeError::InvalidUtf8)
    );
    assert_same_decode::<crate::tcu::Scalars, crate::tct::Scalars>(&wire, false);
}

#[test]
fn messages_with_a_oneof_or_maps_and_their_holders_round_trip() {
    // A message with a oneof, a message with maps and the messages that hold
    // them are all tables.
    let with_oneof = crate::tct::WithOneof {
        choice: Some(crate::tct::with_oneof::Choice::B("x".into())),
        c: 4,
        ..Default::default()
    };
    let decoded =
        <crate::tct::WithOneof as Message>::decode_from_slice(&with_oneof.encode_to_vec()).unwrap();
    assert_eq!(decoded, with_oneof);

    let mixed = crate::tct::Mixed {
        inner: buffa::MessageField::some(t::inner(1, "a", &[1])),
        holds: buffa::MessageField::some(crate::tct::HoldsMap {
            o: buffa::MessageField::some(with_oneof),
            x: 2,
            ..Default::default()
        }),
        ..Default::default()
    };
    let decoded =
        <crate::tct::Mixed as Message>::decode_from_slice(&mixed.encode_to_vec()).unwrap();
    assert_eq!(decoded, mixed);
}

#[test]
fn a_table_message_with_a_map_round_trips() {
    let with_map = crate::tct::WithMap {
        m: [("k".to_string(), 3)].into_iter().collect(),
        ..Default::default()
    };
    let decoded =
        <crate::tct::WithMap as Message>::decode_from_slice(&with_map.encode_to_vec()).unwrap();
    assert_eq!(decoded, with_map);
}

// ---------------------------------------------------------------------------
// proto2: required fields, defaults, closed enums
// ---------------------------------------------------------------------------

macro_rules! req_samples {
    ($name:ident, $m:ident) => {
        mod $name {
            use crate::$m::{Color, Inner, Req};
            use buffa::MessageField;

            pub fn req() -> Req {
                Req {
                    a: 0,
                    s: String::new(),
                    d: Some(7),
                    unpacked: vec![1, 2, 3],
                    packed: vec![-1, 4, 5],
                    c: Some(Color::BLUE),
                    cs: vec![Color::RED, Color::GREEN],
                    packed_cs: vec![Color::BLUE, Color::RED],
                    i: MessageField::some(Inner {
                        id: Some(4),
                        ..Default::default()
                    }),
                    ri: MessageField::some(Inner::default()),
                    by: Some(b"ab".to_vec()),
                    st: Some("xyz".into()),
                    flag: Some(false),
                    ..Default::default()
                }
            }
        }
    };
}

req_samples!(req_u, tc2u);
req_samples!(req_t, tc2t);

#[test]
fn proto2_required_and_defaulted_fields_agree() {
    let wire = assert_same_codec(&req_u::req(), &req_t::req());
    // `a` and `s` are required, so they are written though they hold zero and "".
    assert!(wire.starts_with(&[0x08, 0x00, 0x12, 0x00]));
    assert_same_on_corrupt_input::<crate::tc2u::Req, crate::tc2t::Req>(&wire, true);
}

#[test]
fn a_message_that_omits_its_required_fields_encodes_them_anyway() {
    let wire = crate::tc2t::Req::default().encode_to_vec();
    assert_eq!(wire, crate::tc2u::Req::default().encode_to_vec());
}

#[test]
fn closed_enum_values_without_a_variant_go_to_unknown_fields() {
    // `c` (field 6), `cs` (7, unpacked) and `packed_cs` (9) with the values 99
    // and 2 (GREEN).
    let mut wire = varint_field(6, 99);
    wire.extend(varint_field(7, 99));
    wire.extend(varint_field(7, 2));
    wire.extend(length_delimited_field(9, &[99, 2]));
    assert_same_decode::<crate::tc2u::Req, crate::tc2t::Req>(&wire, false);
    let decoded = <crate::tc2t::Req as Message>::decode_from_slice(&wire).unwrap();
    assert_eq!(decoded.c, None);
    assert_eq!(decoded.cs, [crate::tc2t::Color::GREEN]);
    assert_eq!(decoded.packed_cs, [crate::tc2t::Color::GREEN]);
    assert!(!decoded.__buffa_unknown_fields.is_empty());
}

#[test]
fn groups_stay_unrolled() {
    let grouped = crate::tc2t::Grouped {
        a: Some(1),
        g: buffa::MessageField::some(crate::tc2t::grouped::G {
            x: Some(2),
            ..Default::default()
        }),
        ..Default::default()
    };
    let decoded =
        <crate::tc2t::Grouped as Message>::decode_from_slice(&grouped.encode_to_vec()).unwrap();
    assert_eq!(decoded, grouped);
}

#[test]
fn a_table_generated_with_a_type_prefix_boxed_fields_and_no_unknown_slot_agrees() {
    // `tcx` has `RpcNested` and friends, boxes its message fields, and drops
    // unknown fields, so it agrees with `tcu` on everything it keeps.
    let wire = u::nested().encode_to_vec();
    let decoded = <crate::tcx::RpcNested as Message>::decode_from_slice(&wire).unwrap();
    assert_eq!(decoded.encode_to_vec(), wire);
    assert_eq!(decoded.encoded_len() as usize, wire.len());

    let mut with_unknown = wire.clone();
    with_unknown.extend(varint_field(999, 1));
    let decoded = <crate::tcx::RpcNested as Message>::decode_from_slice(&with_unknown).unwrap();
    assert_eq!(
        decoded.encode_to_vec(),
        wire,
        "the unknown field is dropped"
    );
}

// ---------------------------------------------------------------------------
// More schema shapes: nested declarations, shadowed names, every kind, editions
// features, and messages with more fields than a dense slot can count
// ---------------------------------------------------------------------------

macro_rules! shape_samples {
    ($name:ident, $m:ident, $m2:ident, $m3:ident, $wide:ident) => {
        mod $name {
            use crate::$m::outer::{Deep, Inner};
            use crate::$m::{
                Aux, Color, Entry, Kind, Mixed, Option as Opt, Outer, Table, Vec as Vc, WithOneof,
            };
            use buffa::{EnumValue, MessageField};

            pub fn outer() -> Outer {
                let deep = Deep {
                    y: -5,
                    back: MessageField::some(Inner {
                        x: 1,
                        s: "in".into(),
                        deeps: vec![Deep {
                            y: 2,
                            ..Default::default()
                        }],
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                Outer {
                    a: 1,
                    inner: MessageField::some(Inner {
                        x: 2,
                        s: "s".into(),
                        deeps: vec![deep.clone(), Deep::default()],
                        ..Default::default()
                    }),
                    deep: MessageField::some(deep.clone()),
                    inners: vec![
                        Inner::default(),
                        Inner {
                            x: 9,
                            ..Default::default()
                        },
                    ],
                    qualified: MessageField::some(deep),
                    color: EnumValue::from(Color::RED),
                    f63: 63,
                    f64: 64,
                    ..Default::default()
                }
            }

            pub fn aux() -> Aux {
                let option = |v| Opt {
                    v,
                    ..Default::default()
                };
                let entry = Entry {
                    k: MessageField::some(Kind {
                        t: MessageField::some(Table {
                            v: MessageField::some(Vc {
                                o: MessageField::some(option(1)),
                                os: vec![option(2), option(3)],
                                ..Default::default()
                            }),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    s: "e".into(),
                    ..Default::default()
                };
                Aux {
                    e: MessageField::some(entry.clone()),
                    es: vec![entry, Entry::default()],
                    ..Default::default()
                }
            }

            pub fn mixed() -> Mixed {
                mixed_with_map(true)
            }

            /// Without the map, whose entries a corrupted input can multiply and
            /// whose `Debug` order then differs between two `HashMap`s.
            pub fn mixed_without_map() -> Mixed {
                mixed_with_map(false)
            }

            fn mixed_with_map(with_map: bool) -> Mixed {
                let nested = || crate::$m::Nested {
                    inner: MessageField::some(inner()),
                    inners: vec![inner(), crate::$m::Inner::default()],
                    next: MessageField::some(crate::$m::Nested {
                        tail: 7,
                        ..Default::default()
                    }),
                    tail: 1,
                    ..Default::default()
                };
                Mixed {
                    inner: MessageField::some(inner()),
                    holds: MessageField::some(crate::$m::HoldsMap {
                        o: MessageField::some(WithOneof {
                            choice: Some(crate::$m::with_oneof::Choice::I(Box::new(inner()))),
                            c: 4,
                            ..Default::default()
                        }),
                        x: 2,
                        m: if with_map {
                            MessageField::some(crate::$m::WithMap {
                                inners: [("k".to_string(), inner())].into_iter().collect(),
                                ..Default::default()
                            })
                        } else {
                            MessageField::none()
                        },
                        ..Default::default()
                    }),
                    nested: MessageField::some(nested()),
                    many: vec![nested(), crate::$m::Nested::default()],
                    ..Default::default()
                }
            }

            pub fn inner() -> crate::$m::Inner {
                crate::$m::Inner {
                    id: 3,
                    label: "l".into(),
                    tags: vec![1, 2],
                    ..Default::default()
                }
            }

            pub fn all_required() -> crate::$m2::AllRequired {
                use crate::$m2::Color as C2;
                crate::$m2::AllRequired {
                    i32: -1,
                    i64: -2,
                    u32: 3,
                    u64: 4,
                    s32: -5,
                    s64: -6,
                    b: true,
                    f32: 7,
                    f64: 8,
                    sf32: -9,
                    sf64: -10,
                    fl: 1.25,
                    db: -2.5,
                    s: "req".into(),
                    by: vec![9, 8],
                    color: C2::BLUE,
                    ..Default::default()
                }
            }

            pub fn all_repeated() -> crate::$m2::AllRepeated {
                use crate::$m2::Color as C2;
                crate::$m2::AllRepeated {
                    i32: vec![1, -2],
                    i64: vec![3, -4],
                    u32: vec![5, 6],
                    u64: vec![7],
                    s32: vec![-8, 9],
                    s64: vec![-10],
                    b: vec![true, false],
                    f32: vec![11, 12],
                    f64: vec![13],
                    sf32: vec![-14],
                    sf64: vec![-15, 16],
                    fl: vec![0.5, 1.5],
                    db: vec![2.5],
                    s: vec!["a".into(), "".into()],
                    by: vec![vec![1], vec![]],
                    color: vec![C2::RED, C2::GREEN],
                    ..Default::default()
                }
            }

            pub fn editions() -> crate::$m3::E {
                use crate::$m3::{Child, Closed, OpenE};
                crate::$m3::E {
                    explicit: Some(0),
                    implicit: 5,
                    required: 0,
                    closed: Some(Closed::C_B),
                    expanded: vec![1, 2, 3],
                    packed: vec![4, 5, 6],
                    closed_rep: vec![Closed::C_A, Closed::C_B],
                    open: Some(EnumValue::from(OpenE::O_B)),
                    s: Some("s".into()),
                    b: Some(vec![1]),
                    raw: Some("raw".into()),
                    child: MessageField::some(Child {
                        z: Some(1),
                        ..Default::default()
                    }),
                    children: vec![
                        Child::default(),
                        Child {
                            z: Some(2),
                            ..Default::default()
                        },
                    ],
                    implicit_s: "i".into(),
                    ..Default::default()
                }
            }

            pub fn wide() -> crate::$wide::Wide {
                use crate::$wide::Leaf;
                let leaf = |x| {
                    MessageField::some(Leaf {
                        x,
                        ..Default::default()
                    })
                };
                crate::$wide::Wide {
                    f1: leaf(1),
                    f128: leaf(128),
                    f256: leaf(256),
                    f280: leaf(280),
                    f281: 281,
                    f300: -300,
                    ..Default::default()
                }
            }
        }
    };
}

shape_samples!(shapes_u, tcu, tc2u, tc3u, wideu);
shape_samples!(shapes_t, tct, tc2t, tc3t, widet);

#[test]
fn nested_declarations_and_mutual_recursion_agree() {
    let wire = assert_same_codec(&shapes_u::outer(), &shapes_t::outer());
    assert_same_on_corrupt_input::<crate::tcu::Outer, crate::tct::Outer>(&wire, true);
}

#[test]
fn messages_named_like_what_generated_code_uses_agree() {
    let wire = assert_same_codec(&shapes_u::aux(), &shapes_t::aux());
    assert_same_on_corrupt_input::<crate::tcu::Aux, crate::tct::Aux>(&wire, true);
}

#[test]
fn unrolled_messages_inside_a_table_tree_agree() {
    // `Mixed.inner` is a table in `tct`, and so are `Mixed` and `HoldsMap`,
    // which hold `WithMap`, which is not, and `WithOneof` holds a table
    // message in a oneof variant.
    let wire = assert_same_codec(&shapes_u::mixed(), &shapes_t::mixed());
    assert_same_chained::<crate::tcu::Mixed, crate::tct::Mixed>(&wire);
    let wire = assert_same_codec(
        &shapes_u::mixed_without_map(),
        &shapes_t::mixed_without_map(),
    );
    assert_same_on_corrupt_input::<crate::tcu::Mixed, crate::tct::Mixed>(&wire, true);
}

#[test]
fn required_fields_of_every_type_agree() {
    let wire = assert_same_codec(&shapes_u::all_required(), &shapes_t::all_required());
    assert_same_on_corrupt_input::<crate::tc2u::AllRequired, crate::tc2t::AllRequired>(
        &wire, false,
    );
    // And the defaults are written too.
    let defaults = crate::tc2t::AllRequired::default().encode_to_vec();
    assert_eq!(
        defaults,
        crate::tc2u::AllRequired::default().encode_to_vec()
    );
    assert!(!defaults.is_empty());
}

#[test]
fn unpacked_repeated_fields_of_every_type_agree() {
    let wire = assert_same_codec(&shapes_u::all_repeated(), &shapes_t::all_repeated());
    assert_same_on_corrupt_input::<crate::tc2u::AllRepeated, crate::tc2t::AllRepeated>(
        &wire, false,
    );
}

#[test]
fn editions_features_agree() {
    let wire = assert_same_codec(&shapes_u::editions(), &shapes_t::editions());
    assert_same_on_corrupt_input::<crate::tc3u::E, crate::tc3t::E>(&wire, true);
    // A closed enum value with no variant is unknown, as in unrolled code.
    let mut unknown = varint_field(4, 99);
    unknown.extend(varint_field(5, 99));
    assert_same_decode::<crate::tc3u::E, crate::tc3t::E>(&unknown, false);
}

#[test]
fn a_message_with_more_than_255_fields_agrees() {
    let wire = assert_same_codec(&shapes_u::wide(), &shapes_t::wide());
    assert_same_on_corrupt_input::<crate::wideu::Wide, crate::widet::Wide>(&wire, true);
}

#[test]
fn nested_messages_decode_the_same_from_a_buffer_of_two_chunks() {
    assert_same_chained::<crate::tcu::Nested, crate::tct::Nested>(&u::nested().encode_to_vec());
    let outer = shapes_u::outer().encode_to_vec();
    assert_same_chained::<crate::tcu::Outer, crate::tct::Outer>(&outer);
    let editions = shapes_u::editions().encode_to_vec();
    assert_same_chained::<crate::tc3u::E, crate::tc3t::E>(&editions);
}

// Messages with one entry fewer than, exactly, and one entry more than the 255
// that a dense slot can count. Each sets the fields either side of the end of
// its dense array (63 is the last number in it, 64 the first that the table
// searches for) and its first and last fields.
macro_rules! edge_widths {
    ($($name:ident: $ty:ident, $last:ident;)*) => {$(
        #[test]
        fn $name() {
            let unrolled = crate::wideu::$ty {
                f1: 1,
                f63: 63,
                f64: 64,
                $last: 9,
                ..Default::default()
            };
            let table = crate::widet::$ty {
                f1: 1,
                f63: 63,
                f64: 64,
                $last: 9,
                ..Default::default()
            };
            let wire = assert_same_codec(&unrolled, &table);
            assert_same_on_corrupt_input::<crate::wideu::$ty, crate::widet::$ty>(&wire, false);
        }
    )*};
}

edge_widths! {
    both_lookups_of_a_message_with_254_fields_agree: W254, f254;
    both_lookups_of_a_message_with_255_fields_agree: W255, f255;
    both_lookups_of_a_message_with_256_fields_agree: W256, f256;
}

#[test]
fn fields_named_like_rust_keywords_agree() {
    use buffa::MessageField;
    macro_rules! keywords {
        ($m:ident) => {
            crate::$m::Keywords {
                r#type: 1,
                r#match: "m".into(),
                r#fn: vec![2, 3],
                r#ref: MessageField::some(crate::$m::Inner {
                    id: 4,
                    ..Default::default()
                }),
                ..Default::default()
            }
        };
    }
    let wire = assert_same_codec(&keywords!(tcu), &keywords!(tct));
    assert_same_on_corrupt_input::<crate::tcu::Keywords, crate::tct::Keywords>(&wire, true);
}

#[test]
fn negative_zero_and_nan_are_written_by_both_codecs() {
    // Implicit-presence floats are skipped when their bits are zero, and
    // `-0.0` and NaN are not zero bits.
    macro_rules! floats {
        ($m:ident) => {
            crate::$m::Scalars {
                fl: -0.0,
                db: f64::NAN,
                ..Default::default()
            }
        };
    }
    let (unrolled, table) = (floats!(tcu), floats!(tct));
    assert_eq!(unrolled.encode_to_vec(), table.encode_to_vec());
    assert!(!table.encode_to_vec().is_empty());
    let zero = crate::tct::Scalars::default();
    assert!(zero.encode_to_vec().is_empty());
}

#[test]
fn clear_restores_proto2_defaults_like_unrolled_code() {
    let wire = {
        let mut wire = varint_field(1, 5);
        wire.extend(length_delimited_field(2, b"s"));
        wire.extend(varint_field(3, 9));
        wire.extend(length_delimited_field(10, &varint_field(1, 1)));
        wire
    };
    let mut unrolled = crate::tc2u::Req::decode_from_slice(&wire).unwrap();
    let mut table = crate::tc2t::Req::decode_from_slice(&wire).unwrap();
    unrolled.clear();
    table.clear();
    assert_eq!(format!("{unrolled:?}"), format!("{table:?}"));
    assert_eq!(unrolled.encode_to_vec(), table.encode_to_vec());
}

/// Referencing a message's table is a compile error when it fell back to
/// unrolled code, so these pin which messages the table really covers.
#[test]
fn the_messages_the_table_can_handle_use_it() {
    fn is_table<M: Message>(_: &'static buffa::table::Table<M>) {}
    macro_rules! tables {
        ($($path:path),* $(,)?) => { $( is_table(&$path); )* };
    }
    tables!(
        crate::tct::__BUFFA_TABLE_Scalars,
        crate::tct::__BUFFA_TABLE_Optionals,
        crate::tct::__BUFFA_TABLE_Repeateds,
        crate::tct::__BUFFA_TABLE_Nested,
        crate::tct::__BUFFA_TABLE_Sparse,
        crate::tct::__BUFFA_TABLE_Empty,
        crate::tct::__BUFFA_TABLE_Inner,
        crate::tct::__BUFFA_TABLE_Outer,
        crate::tct::outer::__BUFFA_TABLE_Inner,
        crate::tct::outer::__BUFFA_TABLE_Deep,
        crate::tct::__BUFFA_TABLE_Option,
        crate::tct::__BUFFA_TABLE_Vec,
        crate::tct::__BUFFA_TABLE_Table,
        crate::tct::__BUFFA_TABLE_Kind,
        crate::tct::__BUFFA_TABLE_Entry,
        crate::tct::__BUFFA_TABLE_Aux,
        crate::tct::__BUFFA_TABLE_Keywords,
        crate::tct::__BUFFA_TABLE_HoldsMap,
        crate::tct::__BUFFA_TABLE_Mixed,
        crate::tct::__BUFFA_TABLE_WithOneof,
        crate::tct::__BUFFA_TABLE_WithMap,
        crate::tc2t::__BUFFA_TABLE_Req,
        crate::tc2t::__BUFFA_TABLE_AllRequired,
        crate::tc2t::__BUFFA_TABLE_AllRepeated,
        crate::tc2t::__BUFFA_TABLE_ClosedOneof,
        crate::tc3t::__BUFFA_TABLE_E,
        crate::tc3t::__BUFFA_TABLE_Child,
        crate::widet::__BUFFA_TABLE_Wide,
        crate::widet::__BUFFA_TABLE_W254,
        crate::widet::__BUFFA_TABLE_W255,
        crate::widet::__BUFFA_TABLE_W256,
        crate::widet::__BUFFA_TABLE_WideOneof,
        crate::tcx::__BUFFA_TABLE_RpcNested,
        crate::tc4t::__BUFFA_TABLE_Kinds,
        crate::tc4t::__BUFFA_TABLE_Interleaved,
        crate::tc4t::__BUFFA_TABLE_Tree,
        crate::tc4t::__BUFFA_TABLE_Pair,
        crate::tc4t::__BUFFA_TABLE_Twins,
        crate::tc4t::__BUFFA_TABLE_Sparse,
        crate::tc4t::__BUFFA_TABLE_Outer,
        crate::tc4t::outer::__BUFFA_TABLE_Sub,
        crate::tc4x::__BUFFA_TABLE_RpcKinds,
        crate::tc4x::__BUFFA_TABLE_RpcTwins,
        crate::tc5t::__BUFFA_TABLE_Leaf,
        crate::tc5t::__BUFFA_TABLE_Held,
        crate::tc5t::__BUFFA_TABLE_Names,
        crate::tc6t::__BUFFA_TABLE_Inner,
        crate::tc6t::__BUFFA_TABLE_Closed,
        crate::xat::__BUFFA_TABLE_Leaf,
        crate::xat::__BUFFA_TABLE_Wrap,
        crate::xbt::__BUFFA_TABLE_Holder,
        crate::xbt::holder::__BUFFA_TABLE_Sub,
        crate::xti::xati::__BUFFA_TABLE_Leaf,
        crate::xti::xati::__BUFFA_TABLE_Wrap,
        crate::xti::xbti::__BUFFA_TABLE_Holder,
        crate::xti::xbti::holder::__BUFFA_TABLE_Sub,
        crate::brt::__BUFFA_TABLE_Leaf,
        crate::brt::__BUFFA_TABLE_Cold,
        crate::brt::__BUFFA_TABLE_Wkt,
        crate::brt::__BUFFA_TABLE_Pick,
        crate::xe::__BUFFA_TABLE_Leaf,
        crate::xft::__BUFFA_TABLE_Holder,
    );
}

#[test]
fn messages_held_across_packages_agree_in_every_layout() {
    use buffa::MessageField;
    // The same values in each layout: one holder for each member of its oneof
    // (whose members are messages of the other package, one of them unrolled
    // in the table layouts), and one with none.
    macro_rules! samples {
        ($xa:ident, $xb:ident) => {{
            use $xb::holder::Pick;
            let leaf = |x| $xa::Leaf {
                x,
                s: "s".into(),
                ..Default::default()
            };
            let wrap = || $xa::Wrap {
                leaf: MessageField::some(leaf(4)),
                leaves: vec![leaf(5)],
                ..Default::default()
            };
            let sub = || $xb::holder::Sub {
                l: MessageField::some(leaf(6)),
                ..Default::default()
            };
            // Unrolled in the table layouts.
            let cold = |c| $xa::Cold {
                c,
                s: "cold".into(),
                ..Default::default()
            };
            [
                None,
                Some(Pick::N(7)),
                Some(Pick::Pl(Box::new(leaf(8)))),
                Some(Pick::Pw(Box::new(wrap()))),
                Some(Pick::Ps(Box::new(sub()))),
                Some(Pick::Pc(Box::new(cold(9)))),
            ]
            .into_iter()
            .map(|pick| $xb::Holder {
                leaf: MessageField::some(leaf(1)),
                leaves: vec![leaf(2), leaf(3)],
                wrap: MessageField::some(wrap()),
                sub: MessageField::some(sub()),
                // Unrolled in the table layouts.
                cold: MessageField::some(cold(7)),
                colds: vec![$xa::Cold::default(), cold(8)],
                pick,
                // One entry each, so that the bytes do not depend on the
                // iteration order of the `HashMap`s.
                by_name: [("n".to_string(), leaf(10))].into_iter().collect(),
                subs: [(
                    8,
                    $xb::holder::Sub {
                        l: MessageField::some(leaf(9)),
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
                modes: [("m".to_string(), buffa::EnumValue::from($xa::Mode::M1))]
                    .into_iter()
                    .collect(),
                // Unrolled in the table layouts: a map value reached through
                // its `Message` impl.
                cold_map: [("c".to_string(), cold(11))].into_iter().collect(),
                ..Default::default()
            })
            .collect::<Vec<_>>()
        }};
    }
    use crate::xti::{xati, xbti};
    use crate::{xat, xau, xbt, xbu};
    let unrolled = samples!(xau, xbu);
    let table = samples!(xat, xbt);
    let idiomatic = samples!(xati, xbti);
    for ((u, t), i) in unrolled.iter().zip(&table).zip(&idiomatic) {
        let wire = assert_same_codec(u, t);
        assert_eq!(i.encode_to_vec(), wire);
        let decoded = xbti::Holder::decode_from_slice(&wire).unwrap();
        assert_eq!(&decoded, i);
        assert_same_chained::<xbu::Holder, xbt::Holder>(&wire);
        assert_same_on_corrupt_input::<xbu::Holder, xbt::Holder>(&wire, true);
    }
}

// ---------------------------------------------------------------------------
// Messages that hold messages without a table
// ---------------------------------------------------------------------------

/// Builds the same values of `table_bridge.proto` in `$m`: `bru` or `brt`.
macro_rules! bridge_samples {
    ($name:ident, $m:ident) => {
        mod $name {
            use crate::$m::pick::Choice;
            use crate::$m::{Cold, Hot, Leaf, MapBridge, Pick, Wkt};
            use buffa::MessageField;
            use buffa_types::google::protobuf::{
                Any, Duration, Empty, FieldMask, Int32Value, StringValue, Struct, Timestamp, Value,
            };

            pub fn leaf(x: i32, s: &str, tags: &[i32]) -> Leaf {
                Leaf {
                    x,
                    s: s.into(),
                    tags: tags.to_vec(),
                    ..Default::default()
                }
            }

            /// A `Hot`, which holds a `Cold` if `with_back`.
            pub fn hot(a: i32, with_back: bool) -> Hot {
                Hot {
                    a,
                    leaf: MessageField::some(leaf(a, "hot leaf", &[1, 2])),
                    back: if with_back {
                        MessageField::some(Cold {
                            tail: a + 100,
                            leaf: MessageField::some(leaf(a, "back", &[])),
                            ..Default::default()
                        })
                    } else {
                        MessageField::none()
                    },
                    leaves: vec![leaf(a + 1, "l", &[3]), Leaf::default()],
                    blob: vec![1, 2, 3],
                    ..Default::default()
                }
            }

            pub fn cold() -> Cold {
                Cold {
                    hot: MessageField::some(hot(1, true)),
                    hots: vec![hot(2, false), Hot::default(), hot(3, true)],
                    leaf: MessageField::some(leaf(4, "c", &[5, 6])),
                    leaves: vec![leaf(6, "", &[]), Leaf::default()],
                    tail: 7,
                    ..Default::default()
                }
            }

            /// One `Pick` for each member of its oneof, and one with none.
            pub fn picks() -> Vec<Pick> {
                let mut st = Struct::new();
                st.insert("k", 1.5);
                [
                    None,
                    Some(Choice::N(7)),
                    Some(Choice::Leaf(Box::new(leaf(1, "l", &[2])))),
                    Some(Choice::Hot(Box::new(hot(2, true)))),
                    Some(Choice::Cold(Box::new(cold()))),
                    Some(Choice::Ts(Box::new(Timestamp::from_unix(1_700_000_000, 5)))),
                    Some(Choice::Any(Box::new(Any::pack(
                        &Timestamp::from_unix(1, 2),
                        "type.googleapis.com/google.protobuf.Timestamp",
                    )))),
                    Some(Choice::Val(Box::new(Value::from("v")))),
                    Some(Choice::S("s".into())),
                ]
                .into_iter()
                .map(|choice| Pick {
                    choice,
                    tail: MessageField::some(leaf(9, "tail", &[])),
                    ..Default::default()
                })
                .collect()
            }

            /// Every kind of map value, with entries that are defaults.
            pub fn map_bridge() -> MapBridge {
                let mut st = Struct::new();
                st.insert("k", 1.5);
                MapBridge {
                    leaves: [
                        ("a".into(), leaf(1, "l", &[2])),
                        ("b".into(), Leaf::default()),
                    ]
                    .into_iter()
                    .collect(),
                    hots: [(-1, hot(2, true)), (7, Hot::default())]
                        .into_iter()
                        .collect(),
                    colds: [("c".into(), cold()), ("d".into(), Cold::default())]
                        .into_iter()
                        .collect(),
                    stamps: [
                        ("t".into(), Timestamp::from_unix(1_700_000_000, 5)),
                        ("z".into(), Timestamp::default()),
                    ]
                    .into_iter()
                    .collect(),
                    anys: [
                        (
                            1,
                            Any::pack(
                                &Timestamp::from_unix(1, 2),
                                "type.googleapis.com/google.protobuf.Timestamp",
                            ),
                        ),
                        (2, Any::default()),
                    ]
                    .into_iter()
                    .collect(),
                    values: [
                        ("s".into(), Value::from("v")),
                        ("n".into(), Value::null()),
                        ("f".into(), Value::from(2.5)),
                    ]
                    .into_iter()
                    .collect(),
                    durations: [("d".into(), Duration::from_secs_nanos(-3, -4))]
                        .into_iter()
                        .collect(),
                    wrapped: [
                        ("zero".into(), Int32Value::from(0)),
                        ("one".into(), Int32Value::from(1)),
                    ]
                    .into_iter()
                    .collect(),
                    tail: 5,
                    ..Default::default()
                }
            }

            pub fn wkt() -> Wkt {
                let mut st = Struct::new();
                st.insert("k", 1.5);
                Wkt {
                    ts: MessageField::some(Timestamp::from_unix(1_700_000_000, 5)),
                    dur: MessageField::some(Duration::from_secs_nanos(-3, -4)),
                    any: MessageField::some(Any::pack(
                        &Timestamp::from_unix(1, 2),
                        "type.googleapis.com/google.protobuf.Timestamp",
                    )),
                    st: MessageField::some(st),
                    val: MessageField::some(Value::from("v")),
                    mask: MessageField::some(FieldMask::from_paths(["a.b", "c"])),
                    wrapped: MessageField::some(Int32Value::from(0)),
                    wrapped_s: MessageField::some(StringValue::from("w")),
                    empty: MessageField::some(Empty::default()),
                    times: vec![Timestamp::from_unix(1, 0), Timestamp::default()],
                    anys: vec![Any::default()],
                    values: vec![Value::from(true), Value::null(), Value::from(2.5)],
                    cold: MessageField::some(cold()),
                    ..Default::default()
                }
            }
        }
    };
}

bridge_samples!(bru_s, bru);
bridge_samples!(brt_s, brt);

#[test]
fn messages_that_hold_each_other_across_both_codecs_agree() {
    // `Cold` is a table and holds `Hot`, which is not and holds a `Cold`.
    let wire = assert_same_codec(&bru_s::cold(), &brt_s::cold());
    assert_same_chained::<crate::bru::Cold, crate::brt::Cold>(&wire);
    assert_same_on_corrupt_input::<crate::bru::Cold, crate::brt::Cold>(&wire, true);

    // The unrolled message as a root, holding table messages.
    let wire = assert_same_codec(&bru_s::hot(9, true), &brt_s::hot(9, true));
    assert_same_chained::<crate::bru::Hot, crate::brt::Hot>(&wire);
    assert_same_on_corrupt_input::<crate::bru::Hot, crate::brt::Hot>(&wire, true);
}

#[test]
fn map_values_that_have_no_table_agree() {
    // `Leaf` and `Cold` are tables in `brt`, `Hot` is not, and the well-known
    // types never are, so this map holder reaches each through its `Message`
    // impl or its table.
    let wire = assert_same_codec(&bru_s::map_bridge(), &brt_s::map_bridge());
    assert_same_chained::<crate::bru::MapBridge, crate::brt::MapBridge>(&wire);
    assert_same_on_corrupt_input::<crate::bru::MapBridge, crate::brt::MapBridge>(&wire, true);
    // A value set to its default is still written, as an empty record.
    for (field, key) in [
        (1, length_delimited_field(1, b"k")),
        (2, varint_field(1, 5)),
        (4, length_delimited_field(1, b"k")),
        (8, length_delimited_field(1, b"k")),
    ] {
        let wire = length_delimited_field(field, &[key, length_delimited_field(2, b"")].concat());
        assert_same_decode::<crate::bru::MapBridge, crate::brt::MapBridge>(&wire, false);
        let decoded = crate::brt::MapBridge::decode_from_slice(&wire).unwrap();
        assert_eq!(decoded.encode_to_vec(), wire, "field {field}");
    }
}

#[test]
fn a_map_entry_that_fails_leaves_the_message_as_unrolled_code_does() {
    let opts = buffa::DecodeOptions::new();
    // Fields 2 and 5 have `int32` keys, the others `string` keys.
    let key = |field: u32| match field {
        2 | 5 => varint_field(1, 5),
        _ => length_delimited_field(1, b"k"),
    };
    let mut wires = Vec::new();
    for field in 1..=8u32 {
        // Cut short at the tag, inside the entry's length, and inside its key.
        wires.push(tag(field, 2));
        wires.push([tag(field, 2), vec![0x05, 0x0a]].concat());
        wires.push(length_delimited_field(field, &[0x0a, 0x05, b'k']));
        // A value that does not decode, after a key that does: a field that
        // is complete, and then a tag with nothing after it.
        let value = length_delimited_field(2, &[0x08, 0x05, 0x10]);
        let entry = [key(field), value].concat();
        wires.push(length_delimited_field(field, &entry));
        // A value whose length is past the end of the entry.
        let entry = [key(field), vec![0x12, 0x7f, 0x08]].concat();
        wires.push(length_delimited_field(field, &entry));
    }
    // A string key that is not UTF-8.
    wires.push(length_delimited_field(
        1,
        &[length_delimited_field(1, &[0xff, 0xfe])].concat(),
    ));
    let valid_first = length_delimited_field(
        1,
        &[
            length_delimited_field(1, b"new"),
            length_delimited_field(2, &[0x08, 0x09]),
        ]
        .concat(),
    );
    let mut failed = 0;
    for wire in wires {
        for prefix in [&[][..], &valid_first[..]] {
            let wire = [prefix, &wire[..]].concat();
            failed += usize::from(crate::brt::MapBridge::decode_from_slice(&wire).is_err());
            assert_same_merge(&opts, &bru_s::map_bridge(), &brt_s::map_bridge(), &wire);
            assert_same_merge(
                &opts,
                &crate::bru::MapBridge::default(),
                &crate::brt::MapBridge::default(),
                &wire,
            );
        }
    }
    // Most of the inputs fail, and so exercise the failure paths.
    assert!(failed >= 60, "only {failed} of the inputs fail");
}

#[test]
fn a_map_value_that_nests_deeply_hits_the_same_recursion_limit_in_both_codecs() {
    // `Cold.hot` (1) holds `Hot.back` (3), which holds a `Cold` again, so each
    // level is two messages, and the map's value is the first.
    fn cold(levels: usize) -> Vec<u8> {
        if levels == 0 {
            return Vec::new();
        }
        length_delimited_field(1, &length_delimited_field(3, &cold(levels - 1)))
    }
    let mut accepted = Vec::new();
    for levels in [1, 10, 40, 47, 48, 49, 50, 51, 60] {
        let entry = [
            length_delimited_field(1, b"k"),
            length_delimited_field(2, &cold(levels)),
        ]
        .concat();
        let wire = length_delimited_field(3, &entry);
        assert_same_decode::<crate::bru::MapBridge, crate::brt::MapBridge>(&wire, true);
        accepted.push(crate::brt::MapBridge::decode_from_slice(&wire).is_ok());
    }
    // The depths straddle the limit.
    assert!(
        accepted.contains(&true) && accepted.contains(&false),
        "{accepted:?}"
    );
}

#[test]
fn well_known_types_held_by_a_table_message_agree() {
    let wire = assert_same_codec(&bru_s::wkt(), &brt_s::wkt());
    assert_same_chained::<crate::bru::Wkt, crate::brt::Wkt>(&wire);
    assert_same_on_corrupt_input::<crate::bru::Wkt, crate::brt::Wkt>(&wire, true);
    // Set to their defaults, they are still written, as empty records.
    let wire = assert_same_codec(
        &crate::bru::Wkt {
            ts: buffa::MessageField::some(Default::default()),
            wrapped: buffa::MessageField::some(Default::default()),
            ..Default::default()
        },
        &crate::brt::Wkt {
            ts: buffa::MessageField::some(Default::default()),
            wrapped: buffa::MessageField::some(Default::default()),
            ..Default::default()
        },
    );
    assert_eq!(wire, [0x0a, 0x00, 0x3a, 0x00]);
}

/// The tests that compare a table message with an unrolled one that it holds
/// mean nothing if the rule that leaves the child unrolled stops matching, so
/// these check the generated code itself.
#[test]
fn the_children_set_to_unrolled_have_no_table_and_their_holders_reach_them_through_the_message_impl(
) {
    let out = |file: &str| match file {
        "brt" => include_str!(concat!(env!("OUT_DIR"), "/brt.rs")),
        "xat" => include_str!(concat!(env!("OUT_DIR"), "/xat.rs")),
        "xbt" => include_str!(concat!(env!("OUT_DIR"), "/xbt.rs")),
        "xati" => include_str!(concat!(env!("OUT_DIR"), "/cross_package_idiomatic/xati.rs")),
        "xbti" => include_str!(concat!(env!("OUT_DIR"), "/cross_package_idiomatic/xbti.rs")),
        "xft" => include_str!(concat!(env!("OUT_DIR"), "/xft.rs")),
        _ => unreachable!(),
    };
    // `Hot` is unrolled, and `Cold`, which holds it, is a table.
    let bridge = out("brt");
    assert!(bridge.contains("pub struct Hot "));
    assert!(!bridge.contains("__BUFFA_TABLE_Hot"));
    assert!(bridge.contains("static __BUFFA_TABLE_Cold"));
    assert!(bridge.contains("new_via_message"));
    // `Cold` is unrolled in every layout of the cross-package schema, and
    // `Holder` reaches it and the tables of `Leaf` and `Wrap` next to it.
    for (dep, user) in [("xat", "xbt"), ("xati", "xbti")] {
        assert!(out(dep).contains("pub struct Cold "), "{dep}");
        assert!(!out(dep).contains("__BUFFA_TABLE_Cold"), "{dep}");
        assert!(out(dep).contains("static __BUFFA_TABLE_Leaf"), "{dep}");
        assert!(out(user).contains("new_via_message"), "{user}");
        assert!(out(user).contains("static __BUFFA_TABLE_Holder"), "{user}");
    }
    // The messages of `xe` come from another crate, so `Holder` cannot name
    // their tables.
    assert!(out("xft").contains("new_via_message"));
}

/// `Any.value` is a `Bytes` in `buffa-types`, which codegen cannot inspect, so
/// a table message that holds an `Any` copies the payload out of the slice it
/// decodes from, where its unrolled twin shares it with a `Bytes` input. The
/// documentation names this, so it is pinned here.
#[test]
fn a_table_message_copies_the_payload_of_an_any_it_holds() {
    use buffa::bytes::Bytes;
    use buffa::MessageField;
    use buffa_types::google::protobuf::Any;
    fn any(fill: u8) -> Any {
        let mut any = Any::default();
        any.type_url = "type.googleapis.com/x".into();
        any.value = Bytes::from(vec![fill; 64]);
        any
    }
    macro_rules! sample {
        ($m:ident) => {
            crate::$m::Wkt {
                any: MessageField::some(any(1)),
                anys: vec![any(2), any(3)],
                ..Default::default()
            }
        };
    }
    let wire = assert_same_codec(&sample!(bru), &sample!(brt));
    let src = Bytes::from(wire);
    let range = src.as_ptr() as usize..src.as_ptr() as usize + src.len();
    let aliases = |b: &Bytes| range.contains(&(b.as_ptr() as usize));

    let unrolled = crate::bru::Wkt::decode(&mut src.clone()).unwrap();
    let table = crate::brt::Wkt::decode(&mut src.clone()).unwrap();
    assert_eq!(unrolled.any.as_option().unwrap().value, any(1).value);
    assert_eq!(table.any.as_option().unwrap().value, any(1).value);
    assert!(aliases(&unrolled.any.as_option().unwrap().value));
    assert!(unrolled.anys.iter().all(|a| aliases(&a.value)));
    assert!(!aliases(&table.any.as_option().unwrap().value));
    assert!(table.anys.iter().all(|a| !aliases(&a.value)));
    assert_eq!(table.anys, unrolled.anys);
}

#[test]
fn oneof_members_without_a_table_agree() {
    // `Hot` is unrolled in `brt`, and the well-known types have no table, so
    // those members are reached through their `Message` impl; `Leaf` and
    // `Cold` have tables.
    let (unrolled, table) = (bru_s::picks(), brt_s::picks());
    assert_eq!(unrolled.len(), 9);
    for (u, t) in unrolled.iter().zip(&table) {
        let wire = assert_same_codec(u, t);
        assert_same_chained::<crate::bru::Pick, crate::brt::Pick>(&wire);
        assert_same_on_corrupt_input::<crate::bru::Pick, crate::brt::Pick>(&wire, true);
    }
}

#[test]
fn oneof_members_without_a_table_merge_and_fail_alike() {
    let opts = buffa::DecodeOptions::new();
    let wires: [&[u8]; 8] = [
        // `hot` twice, which merges: {a = 1}, then {leaf = {x = 5}}.
        &[0x1a, 0x02, 0x08, 0x01, 0x1a, 0x04, 0x12, 0x02, 0x08, 0x05],
        // `ts` twice: {seconds = 1}, then {nanos = 2}.
        &[0x2a, 0x02, 0x08, 0x01, 0x2a, 0x02, 0x10, 0x02],
        // Another member replaces the one that is set, in both orders.
        &[0x12, 0x02, 0x08, 0x03, 0x1a, 0x02, 0x08, 0x01],
        &[0x1a, 0x02, 0x08, 0x01, 0x12, 0x02, 0x08, 0x03],
        // A member that fails to decode after a complete one.
        &[0x1a, 0x02, 0x08, 0x01, 0x1a, 0x05, 0x08],
        &[0x2a, 0x02, 0x08, 0x01, 0x2a, 0x03, 0x08],
        // Bad UTF-8 in a message member.
        &[0x1a, 0x03, 0x12, 0x01, 0xff],
        &[0x3a, 0x02, 0xc3, 0x28],
    ];
    macro_rules! starts {
        ($m:ident, $s:ident) => {
            [
                crate::$m::Pick::default(),
                $s::picks()[3].clone(),
                $s::picks()[5].clone(),
                $s::picks()[6].clone(),
            ]
        };
    }
    let (start_u, start_t) = (starts!(bru, bru_s), starts!(brt, brt_s));
    for wire in wires {
        assert_same_decode::<crate::bru::Pick, crate::brt::Pick>(wire, false);
        for (u, t) in start_u.iter().zip(&start_t) {
            assert_same_merge(&opts, u, t, wire);
        }
    }
    let merged = <crate::brt::Pick as Message>::decode_from_slice(wires[0]).unwrap();
    let Some(crate::brt::pick::Choice::Hot(hot)) = merged.choice else {
        panic!("expected a Hot, got {:?}", merged.choice);
    };
    assert_eq!((hot.a, hot.leaf.as_option().unwrap().x), (1, 5));
}

#[test]
fn messages_from_another_crate_agree() {
    macro_rules! sample {
        ($m:ident) => {{
            let leaf = |x: i32, s: &str| crate::xe::Leaf {
                x,
                s: s.into(),
                kids: vec![crate::xe::Leaf::default()],
                ..Default::default()
            };
            // One holder for each member of its oneof, whose message member
            // is from another crate, and one with none.
            [
                None,
                Some(crate::$m::holder::Pick::N(5)),
                Some(crate::$m::holder::Pick::Pl(Box::new(leaf(6, "pl")))),
            ]
            .into_iter()
            .map(|pick| crate::$m::Holder {
                leaf: buffa::MessageField::some(leaf(1, "a")),
                leaves: vec![leaf(2, "b"), leaf(3, "")],
                tail: 4,
                pick,
                // A map value from another crate.
                by_name: [("k".to_string(), leaf(7, "m"))].into_iter().collect(),
                ..Default::default()
            })
            .collect::<Vec<_>>()
        }};
    }
    for (u, t) in sample!(xfu).iter().zip(&sample!(xft)) {
        let wire = assert_same_codec(u, t);
        assert_same_chained::<crate::xfu::Holder, crate::xft::Holder>(&wire);
        assert_same_on_corrupt_input::<crate::xfu::Holder, crate::xft::Holder>(&wire, true);
    }
}

/// The wire form of `Cold` with `hot` set to a `Hot` with `back` set to a
/// `Cold`, and so on, `pairs` times, innermost empty.
fn cold_hot_chain(pairs: usize) -> Vec<u8> {
    let wrap = |tag: u8, inner: Vec<u8>| {
        let mut wire = vec![tag];
        buffa::encoding::encode_varint(inner.len() as u64, &mut wire);
        wire.extend(inner);
        wire
    };
    let mut wire = Vec::new();
    for _ in 0..pairs {
        // `Hot.back` (3), then `Cold.hot` (1).
        wire = wrap(0x0a, wrap(0x1a, wire));
    }
    wire
}

#[test]
fn nesting_through_both_codecs_is_limited_alike() {
    for pairs in [1, 40, 49, 50, 51, 60] {
        let wire = cold_hot_chain(pairs);
        assert_same_decode::<crate::bru::Cold, crate::brt::Cold>(&wire, false);
    }
    assert_eq!(
        <crate::brt::Cold as Message>::decode_from_slice(&cold_hot_chain(60)),
        Err(DecodeError::RecursionLimitExceeded)
    );
    assert!(<crate::brt::Cold as Message>::decode_from_slice(&cold_hot_chain(40)).is_ok());
    for limit in [1, 2, 3, 10] {
        let wire = cold_hot_chain(6);
        assert_eq!(
            buffa::DecodeOptions::new()
                .with_recursion_limit(limit)
                .decode_from_slice::<crate::bru::Cold>(&wire)
                .map(|m| m.encode_to_vec()),
            buffa::DecodeOptions::new()
                .with_recursion_limit(limit)
                .decode_from_slice::<crate::brt::Cold>(&wire)
                .map(|m| m.encode_to_vec()),
            "limit {limit}"
        );
    }
}

#[test]
fn the_element_memory_limit_covers_repeated_children_without_a_table() {
    // 1000 empty elements of `Cold.hots` (2), which is unrolled in `brt`, then of
    // `Cold.leaves` (4), which is a table.
    for tag in [0x12, 0x22] {
        let wire: Vec<u8> = (0..1000).flat_map(|_| [tag, 0x00]).collect();
        for limit in [100, 10_000, 100_000_000] {
            let decode_u = buffa::DecodeOptions::new()
                .with_element_memory_limit(limit)
                .decode_from_slice::<crate::bru::Cold>(&wire)
                .map(|m| m.encode_to_vec());
            let decode_t = buffa::DecodeOptions::new()
                .with_element_memory_limit(limit)
                .decode_from_slice::<crate::brt::Cold>(&wire)
                .map(|m| m.encode_to_vec());
            assert_eq!(decode_u, decode_t, "tag {tag:#x}, limit {limit}");
        }
    }
    let wire: Vec<u8> = (0..1000).flat_map(|_| [0x12, 0x00]).collect();
    assert_eq!(
        buffa::DecodeOptions::new()
            .with_element_memory_limit(100)
            .decode_from_slice::<crate::brt::Cold>(&wire)
            .map(|_| ()),
        Err(DecodeError::ElementMemoryLimitExceeded)
    );
}

#[test]
fn the_element_memory_limit_covers_boxed_messages() {
    use core::mem::size_of;
    // `Held.leaf` (2) and `Held.again` (3) are in a oneof, `Held.single` (5) is
    // not. Each occurs twice, and only the first allocates.
    for (tag, size) in [
        (0x12, size_of::<crate::tc5t::Leaf>()),
        (0x1a, size_of::<crate::tc5t::Held>()),
        (0x2a, size_of::<crate::tc5t::Leaf>()),
    ] {
        for limit in [size, size - 1] {
            let options = buffa::DecodeOptions::new().with_element_memory_limit(limit);
            let wire = [tag, 0, tag, 0];
            let u = options.decode_from_slice::<crate::tc5u::Held>(&wire);
            let t = options.decode_from_slice::<crate::tc5t::Held>(&wire);
            assert_eq!(u.is_ok(), limit == size, "unrolled, tag {tag:#x}");
            assert_eq!(t.is_ok(), limit == size, "table, tag {tag:#x}");
        }
    }
}

/// Boxed messages can have a budget of their own, which also covers those under
/// a nested message, a list element and a map value.
#[test]
fn boxed_messages_can_have_their_own_budget() {
    use core::{cell::Cell, mem::size_of};

    /// The charges for elements and for boxed messages.
    fn charge<M: Message>(wire: &[u8]) -> (usize, usize) {
        let (elements, boxed) = (Cell::new(usize::MAX), Cell::new(usize::MAX));
        let unknown_fields = Cell::new(0);
        let ctx = buffa::DecodeContext::new(buffa::RECURSION_LIMIT, &unknown_fields)
            .with_element_memory(&elements)
            .with_boxed_message_memory(&boxed);
        M::default().merge(&mut &wire[..], ctx).unwrap();
        (usize::MAX - elements.get(), usize::MAX - boxed.get())
    }

    // `Held.again.leaf` and `Held.single`.
    let held = [0x1a, 2, 0x12, 0, 0x2a, 0];
    let element = size_of::<crate::tc5t::Held>();
    let boxed = element + 2 * size_of::<crate::tc5t::Leaf>();
    assert_eq!(charge::<crate::tc5u::Held>(&held), (0, boxed));
    assert_eq!(charge::<crate::tc5t::Held>(&held), (0, boxed));

    // `HoldsHeld.list` and `HoldsHeld.by_id`, with `held` as the message.
    let list = [&[0x12, 6][..], &held].concat();
    let by_id = [&[0x0a, 10, 0x08, 1, 0x12, 6][..], &held].concat();
    assert_eq!(charge::<crate::tc5u::HoldsHeld>(&list), (element, boxed));
    assert_eq!(charge::<crate::tc5t::HoldsHeld>(&list), (element, boxed));
    let entry = size_of::<i32>() + element;
    assert_eq!(charge::<crate::tc5u::HoldsHeld>(&by_id), (entry, boxed));
    assert_eq!(charge::<crate::tc5t::HoldsHeld>(&by_id), (entry, boxed));

    // A group, `Grouped.choice`, with a message in its oneof.
    assert_eq!(
        charge::<crate::stored_bytes::Grouped>(&[0x0b, 0x0a, 0, 0x0c]),
        (0, size_of::<crate::stored_bytes::Small>())
    );
}

#[test]
fn a_child_split_across_occurrences_merges_alike() {
    // `Cold.hot` (1) twice: {a = 1}, then {leaf = {x = 5}}; and `Cold.leaf` (3).
    let wire = [
        0x0a, 0x02, 0x08, 0x01, // hot { a = 1 }
        0x0a, 0x04, 0x12, 0x02, 0x08, 0x05, // hot { leaf { x = 5 } }
        0x1a, 0x02, 0x08, 0x02, // leaf { x = 2 }
        0x1a, 0x02, 0x12, 0x00, // leaf { s = "" }
    ];
    assert_same_decode::<crate::bru::Cold, crate::brt::Cold>(&wire, false);
    let merged = <crate::brt::Cold as Message>::decode_from_slice(&wire).unwrap();
    let hot = merged.hot.as_option().unwrap();
    assert_eq!((hot.a, hot.leaf.as_option().unwrap().x), (1, 5));
    assert_eq!(merged.leaf.as_option().unwrap().x, 2);
}

#[test]
fn unknown_fields_in_a_child_without_a_table_are_kept() {
    // `Cold.hot` holds `{a = 1, <unknown field 100: varint 3>}`.
    let wire = [0x0a, 0x05, 0x08, 0x01, 0xa0, 0x06, 0x03];
    assert_same_decode::<crate::bru::Cold, crate::brt::Cold>(&wire, false);
    let decoded = <crate::brt::Cold as Message>::decode_from_slice(&wire).unwrap();
    assert_eq!(
        decoded
            .hot
            .as_option()
            .unwrap()
            .__buffa_unknown_fields
            .len(),
        1
    );
    assert_eq!(decoded.encode_to_vec(), wire);
}

#[test]
fn a_child_without_a_table_is_encoded_into_every_kind_of_sink() {
    let mut cold = brt_s::cold();
    // Enough bytes in a child that has no table to fill several segments.
    cold.hots[1].blob = vec![0xab; 64 * 1024];
    let expected = cold.encode_to_vec();
    assert_eq!(expected.len() as u32, cold.encoded_len());
    let mut unrolled = bru_s::cold();
    unrolled.hots[1].blob = vec![0xab; 64 * 1024];
    assert_eq!(unrolled.encode_to_vec(), expected);

    let mut rope = buffa::Rope::new();
    cold.encode(&mut rope);
    assert_eq!(&rope.to_contiguous_bytes()[..], &expected[..]);
    let mut bytes_mut = buffa::bytes::BytesMut::new();
    cold.encode(&mut bytes_mut);
    assert_eq!(&bytes_mut[..], &expected[..]);
    // Room for only a few bytes at a time, so the message is staged.
    let mut chunked = buffa::bytes::BytesMut::with_capacity(1);
    cold.encode_length_delimited(&mut chunked);
    let mut framed = Vec::new();
    buffa::encoding::encode_varint(expected.len() as u64, &mut framed);
    framed.extend_from_slice(&expected);
    assert_eq!(&chunked[..], &framed[..]);
}

#[test]
fn a_holder_of_a_bytes_typed_message_is_unrolled_and_decodes_without_copying() {
    use crate::tbz::{
        holds_blob_in_oneof, Blob, HoldsBlob, HoldsBlobInOneof, HoldsBlobs, HoldsPick,
    };
    use buffa::bytes::Bytes;
    use buffa::MessageField;
    // The plan ran on this schema, so `Plain` has a table, and `HoldsBlob`
    // and `HoldsBlobs` do not, or their `Bytes` fields would be copied.
    let generated = include_str!(concat!(env!("OUT_DIR"), "/table_bytes.rs"));
    assert!(generated.contains("static __BUFFA_TABLE_Plain"));
    assert!(generated.contains("static __BUFFA_TABLE_HoldsPlain"));
    assert!(!generated.contains("__BUFFA_TABLE_Blob"));
    assert!(!generated.contains("__BUFFA_TABLE_HoldsBlob"));
    // Also the one that holds it in a oneof member, and its own holder.
    assert!(!generated.contains("__BUFFA_TABLE_HoldsBlobInOneof"));
    assert!(!generated.contains("__BUFFA_TABLE_HoldsPick"));
    // And through a map value, with its own holder. A map of plain messages is
    // a table.
    assert!(!generated.contains("__BUFFA_TABLE_HoldsBlobInMap"));
    assert!(!generated.contains("__BUFFA_TABLE_HoldsMapHolder"));
    assert!(generated.contains("static __BUFFA_TABLE_HoldsPlainInMap"));

    let blob = |fill: u8| Blob {
        data: Bytes::from(vec![fill; 64]),
        chunks: vec![Bytes::from(vec![fill + 1; 64])],
        ..Default::default()
    };
    let msg = HoldsBlobs {
        inner: MessageField::some(HoldsBlob {
            blob: MessageField::some(blob(1)),
            blobs: vec![blob(3), blob(5)],
            tail: 9,
            ..Default::default()
        }),
        ..Default::default()
    };
    let src = Bytes::from(msg.encode_to_vec());
    let range = src.as_ptr() as usize..src.as_ptr() as usize + src.len();
    let aliases = |b: &Bytes| range.contains(&(b.as_ptr() as usize));

    let decoded = HoldsBlobs::decode(&mut src.clone()).unwrap();
    assert_eq!(decoded, msg);
    let inner = decoded.inner.as_option().unwrap();
    let held = inner.blob.as_option().unwrap();
    assert!(aliases(&held.data) && aliases(&held.chunks[0]));
    assert!(inner
        .blobs
        .iter()
        .all(|b| aliases(&b.data) && aliases(&b.chunks[0])));

    // The oneof member decodes without copying too.
    let msg = HoldsPick {
        inner: MessageField::some(HoldsBlobInOneof {
            pick: Some(holds_blob_in_oneof::Pick::Blob(Box::new(blob(7)))),
            ..Default::default()
        }),
        ..Default::default()
    };
    let src = Bytes::from(msg.encode_to_vec());
    let range = src.as_ptr() as usize..src.as_ptr() as usize + src.len();
    let aliases = |b: &Bytes| range.contains(&(b.as_ptr() as usize));
    let decoded = HoldsPick::decode(&mut src.clone()).unwrap();
    assert_eq!(decoded, msg);
    let Some(holds_blob_in_oneof::Pick::Blob(held)) = &decoded.inner.as_option().unwrap().pick
    else {
        panic!("expected a Blob");
    };
    assert!(aliases(&held.data) && aliases(&held.chunks[0]));

    // And the map value does.
    let msg = crate::tbz::HoldsMapHolder {
        inner: MessageField::some(crate::tbz::HoldsBlobInMap {
            blobs: [("a".to_string(), blob(9)), ("b".to_string(), blob(11))]
                .into_iter()
                .collect(),
            tail: 2,
            ..Default::default()
        }),
        ..Default::default()
    };
    let src = Bytes::from(msg.encode_to_vec());
    let range = src.as_ptr() as usize..src.as_ptr() as usize + src.len();
    let aliases = |b: &Bytes| range.contains(&(b.as_ptr() as usize));
    let decoded = crate::tbz::HoldsMapHolder::decode(&mut src.clone()).unwrap();
    assert_eq!(decoded, msg);
    let held = &decoded.inner.as_option().unwrap().blobs;
    assert_eq!(held.len(), 2);
    assert!(held
        .values()
        .all(|b| aliases(&b.data) && aliases(&b.chunks[0])));
}

// ---------------------------------------------------------------------------
// Oneofs
// ---------------------------------------------------------------------------

macro_rules! oneof_samples {
    ($name:ident, $m:ident) => {
        mod $name {
            use crate::$m::{
                interleaved as il, kinds::V, outer as ou, sparse as sp, tree as tr, Color,
                Interleaved, Kinds, Leaf, Outer, Pair, Sparse, Tree,
            };
            use buffa::{EnumValue, MessageField};

            pub fn leaf(id: i32, label: &str) -> Leaf {
                Leaf {
                    id,
                    label: label.into(),
                    ..Default::default()
                }
            }

            /// A message for every member, with a value that is not the
            /// default and one that is, and a message with none.
            pub fn kinds() -> Vec<Kinds> {
                [
                    V::I32(-5),
                    V::I32(0),
                    V::I64(i64::MIN),
                    V::I64(0),
                    V::U32(u32::MAX),
                    V::U32(0),
                    V::U64(u64::MAX),
                    V::U64(0),
                    V::S32(-3),
                    V::S32(0),
                    V::S64(i64::MIN),
                    V::S64(0),
                    V::F32(7),
                    V::F32(0),
                    V::F64(u64::MAX),
                    V::F64(0),
                    V::Sf32(-1),
                    V::Sf32(0),
                    V::Sf64(i64::MIN),
                    V::Sf64(0),
                    V::Fl(1.5),
                    V::Fl(0.0),
                    V::Db(-2.25),
                    V::Db(0.0),
                    V::B(true),
                    V::B(false),
                    V::S("héllo".into()),
                    V::S(String::new()),
                    V::By(vec![0, 1, 255]),
                    V::By(vec![]),
                    V::E(EnumValue::from(Color::GREEN)),
                    V::E(EnumValue::from(Color::COLOR_UNSPECIFIED)),
                    V::E(EnumValue::from(9)),
                    V::M(Box::new(leaf(4, "m"))),
                    V::M(Box::default()),
                ]
                .into_iter()
                .map(|v| Kinds {
                    v: Some(v),
                    ..Default::default()
                })
                .chain([Kinds::default()])
                .collect()
            }

            /// Every combination of what the two oneofs hold, around ordinary
            /// fields of numbers below, between and above theirs.
            pub fn interleaved() -> Vec<Interleaved> {
                let mut out = Vec::new();
                for first in [
                    None,
                    Some(il::First::F1(0)),
                    Some(il::First::F1(7)),
                    Some(il::First::F2("f".into())),
                ] {
                    for second in [
                        None,
                        Some(il::Second::S1(Box::new(leaf(1, "a")))),
                        Some(il::Second::S2(vec![1, 2])),
                    ] {
                        out.push(Interleaved {
                            a: 1,
                            first: first.clone(),
                            b: 2,
                            second,
                            tail: "t".into(),
                            r: vec![1, 2],
                            opt: Some(0),
                            ..Default::default()
                        });
                    }
                }
                out
            }

            pub fn tree() -> Tree {
                let node = |node| Tree {
                    node: Some(node),
                    ..Default::default()
                };
                node(tr::Node::Left(Box::new(node(tr::Node::Pair(Box::new(
                    Pair {
                        a: MessageField::some(node(tr::Node::Leaf(3))),
                        b: MessageField::some(node(tr::Node::Name("n".into()))),
                        ..Default::default()
                    },
                ))))))
            }

            pub fn sparse() -> Vec<Sparse> {
                [
                    Some(sp::O::Lo(0)),
                    Some(sp::O::Far(-1)),
                    Some(sp::O::End("e".into())),
                    None,
                ]
                .into_iter()
                .map(|o| Sparse {
                    o,
                    mid: 5,
                    ..Default::default()
                })
                .collect()
            }

            pub fn outer() -> Vec<Outer> {
                let sub = |pick| ou::Sub {
                    pick,
                    ..Default::default()
                };
                let picks = || {
                    [
                        Some(ou::sub::Pick::Type(1)),
                        Some(ou::sub::Pick::Match("m".into())),
                        Some(ou::sub::Pick::Self_(0)),
                        None,
                    ]
                };
                let mut out = Vec::new();
                for pick in picks() {
                    for o in [
                        None,
                        Some(ou::O::X(Box::new(sub(pick.clone())))),
                        Some(ou::O::Nested(Box::default())),
                        Some(ou::O::Leaf(Box::new(leaf(2, "l")))),
                    ] {
                        out.push(Outer {
                            sub: MessageField::some(sub(pick.clone())),
                            o,
                            subs: vec![sub(None), sub(pick.clone())],
                            ..Default::default()
                        });
                    }
                }
                out
            }
        }
    };
}

oneof_samples!(oneofs_u, tc4u);
oneof_samples!(oneofs_t, tc4t);

#[test]
fn a_oneof_member_of_every_type_agrees() {
    let (unrolled, table) = (oneofs_u::kinds(), oneofs_t::kinds());
    assert_eq!(unrolled.len(), table.len());
    for (u, t) in unrolled.iter().zip(&table) {
        let wire = assert_same_codec(u, t);
        assert_same_chained::<crate::tc4u::Kinds, crate::tc4t::Kinds>(&wire);
        assert_same_on_corrupt_input::<crate::tc4u::Kinds, crate::tc4t::Kinds>(&wire, true);
    }
}

#[test]
fn a_member_that_is_set_is_written_even_with_its_default_value() {
    for (i, kinds) in oneofs_t::kinds().iter().enumerate() {
        let wire = kinds.encode_to_vec();
        assert_eq!(wire.is_empty(), kinds.v.is_none(), "sample {i}");
    }
    let zero = crate::tc4t::Kinds {
        v: Some(crate::tc4t::kinds::V::I32(0)),
        ..Default::default()
    };
    assert_eq!(zero.encode_to_vec(), [0x08, 0x00]);
}

#[test]
fn a_oneof_is_written_where_its_lowest_member_is_whichever_member_is_set() {
    let (unrolled, table) = (oneofs_u::interleaved(), oneofs_t::interleaved());
    for (u, t) in unrolled.iter().zip(&table) {
        let wire = assert_same_codec(u, t);
        assert_same_chained::<crate::tc4u::Interleaved, crate::tc4t::Interleaved>(&wire);
        assert_same_on_corrupt_input::<crate::tc4u::Interleaved, crate::tc4t::Interleaved>(
            &wire, true,
        );
    }
    // `first` (2, 5) is written at 2, before `b` (3), and `second` (4, 7)
    // at 4, before `tail` (6), whichever of their members is set.
    let msg = &table[table.len() - 1];
    assert_eq!(
        msg.encode_to_vec(),
        [
            0x08, 0x01, // a = 1
            0x2a, 0x01, b'f', // first: f2 = "f", at 2 in the order
            0x18, 0x02, // b = 2
            0x3a, 0x02, 0x01, 0x02, // second: s2, at 4 in the order
            0x32, 0x01, b't', // tail
            0x42, 0x02, 0x01, 0x02, // r, packed
            0x48, 0x00, // opt = 0
        ]
    );
}

#[test]
fn recursion_through_a_oneof_agrees() {
    let wire = assert_same_codec(&oneofs_u::tree(), &oneofs_t::tree());
    assert_same_chained::<crate::tc4u::Tree, crate::tc4t::Tree>(&wire);
    assert_same_on_corrupt_input::<crate::tc4u::Tree, crate::tc4t::Tree>(&wire, true);
}

#[test]
fn oneof_members_outside_the_dense_lookup_agree() {
    for (u, t) in oneofs_u::sparse().iter().zip(&oneofs_t::sparse()) {
        let wire = assert_same_codec(u, t);
        assert_same_on_corrupt_input::<crate::tc4u::Sparse, crate::tc4t::Sparse>(&wire, false);
    }
}

#[test]
fn oneofs_in_nested_messages_and_keyword_named_members_agree() {
    let (unrolled, table) = (oneofs_u::outer(), oneofs_t::outer());
    assert!(!table.is_empty());
    for (u, t) in unrolled.iter().zip(&table) {
        let wire = assert_same_codec(u, t);
        assert_same_on_corrupt_input::<crate::tc4u::Outer, crate::tc4t::Outer>(&wire, true);
    }
}

/// The `Kinds` that the table codec decodes `wire` to, which must decode.
fn kinds_from(wire: &[u8]) -> crate::tc4t::Kinds {
    <crate::tc4t::Kinds as Message>::decode_from_slice(wire).unwrap()
}

/// The places in [`oneof_wires`] of the inputs that a test reads back.
const LAST_MEMBER_WINS: usize = 0;
const MESSAGE_MERGES_INTO_ITSELF: usize = 2;
const MESSAGE_REPLACED_BY_NEW_ONE: usize = 3;
const OPEN_ENUM_KEEPS_ANY_NUMBER: usize = 6;

/// Inputs that exercise how a decode picks and replaces the member.
fn oneof_wires() -> Vec<Vec<u8>> {
    let cat = |parts: &[Vec<u8>]| parts.concat();
    let leaf = |id: u64, label: &[u8]| {
        let mut payload = varint_field(1, id);
        payload.extend(length_delimited_field(2, label));
        payload
    };
    vec![
        // The last member wins, whatever order the numbers come in.
        cat(&[
            varint_field(1, 5),
            length_delimited_field(14, b"hi"),
            varint_field(3, 9),
        ]),
        cat(&[
            length_delimited_field(14, b"hi"),
            varint_field(1, 5),
            varint_field(1, 6),
        ]),
        // A message member merges into itself, and a member of another number
        // replaces it and starts a new one from nothing.
        cat(&[
            length_delimited_field(17, &varint_field(1, 4)),
            length_delimited_field(17, &length_delimited_field(2, b"x")),
        ]),
        cat(&[
            length_delimited_field(17, &leaf(4, b"x")),
            varint_field(1, 1),
            length_delimited_field(17, &varint_field(1, 2)),
        ]),
        cat(&[
            length_delimited_field(17, &leaf(4, b"x")),
            length_delimited_field(17, &[]),
        ]),
        // Unknown fields between members.
        cat(&[varint_field(99, 1), varint_field(1, 5), varint_field(98, 2)]),
        // An open enum keeps a number it does not name, and a default one is set.
        varint_field(16, 9),
        varint_field(16, 0),
        // A string that is not UTF-8, and one that is empty.
        length_delimited_field(14, &[0xff]),
        cat(&[varint_field(1, 5), length_delimited_field(14, &[0xff])]),
        length_delimited_field(14, &[]),
        // A wrong wire type for each kind of member.
        length_delimited_field(1, b"x"),
        varint_field(14, 1),
        varint_field(15, 1),
        varint_field(17, 1),
        cat(&[varint_field(1, 5), length_delimited_field(3, &[1])]),
        // A varint that is too long, and a sub-message that runs past its
        // buffer.
        vec![
            0x08, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01,
        ],
        vec![0x8a, 0x01, 0x05, 0x08],
    ]
}

#[test]
fn decoding_picks_and_replaces_the_member_the_way_the_unrolled_codec_does() {
    for wire in oneof_wires() {
        assert_same_decode::<crate::tc4u::Kinds, crate::tc4t::Kinds>(&wire, true);
        assert_same_chained::<crate::tc4u::Kinds, crate::tc4t::Kinds>(&wire);
    }
    // And what those come to, for the ones that decode.
    use crate::tc4t::kinds::V;
    assert_eq!(
        kinds_from(&oneof_wires()[LAST_MEMBER_WINS]).v,
        Some(V::U32(9)),
        "the last member wins"
    );
    let merged = kinds_from(&oneof_wires()[MESSAGE_MERGES_INTO_ITSELF]).v;
    let Some(V::M(m)) = merged else {
        panic!("{merged:?}")
    };
    assert_eq!((m.id, m.label.as_str()), (4, "x"));
    let replaced = kinds_from(&oneof_wires()[MESSAGE_REPLACED_BY_NEW_ONE]).v;
    let Some(V::M(m)) = replaced else {
        panic!("{replaced:?}")
    };
    assert_eq!(
        (m.id, m.label.as_str()),
        (2, ""),
        "a new message starts empty"
    );
    assert_eq!(
        kinds_from(&oneof_wires()[OPEN_ENUM_KEEPS_ANY_NUMBER]).v,
        Some(V::E(buffa::EnumValue::from(9)))
    );
}

/// A tag: field `number` with wire type `wire_type`.
fn tag(number: u32, wire_type: u32) -> Vec<u8> {
    let mut tag = Vec::new();
    let mut v = u64::from(number << 3 | wire_type);
    while v >= 0x80 {
        tag.push(v as u8 | 0x80);
        v >>= 7;
    }
    tag.push(v as u8);
    tag
}

/// Merge `wire` into a copy of each start value, one per codec, with `opts`,
/// and require the same result and the same message afterwards, whether the
/// merge succeeded or failed part of the way.
#[track_caller]
fn assert_same_merge<U, T>(opts: &buffa::DecodeOptions, unrolled: &U, table: &T, wire: &[u8])
where
    U: Message + Debug + Clone,
    T: Message + Debug + Clone,
{
    let (mut u, mut t) = (unrolled.clone(), table.clone());
    let (ru, rt) = (
        opts.merge_from_slice(&mut u, wire),
        opts.merge_from_slice(&mut t, wire),
    );
    let context = format!("merging {wire:02x?} into {unrolled:?}");
    assert_eq!(ru, rt, "results differ {context}");
    // A table with a type name prefix names its messages differently.
    assert_eq!(
        format!("{u:?}"),
        format!("{t:?}").replace("Rpc", ""),
        "messages differ afterwards {context} ({ru:?})"
    );
    assert_eq!(
        u.encode_to_vec(),
        t.encode_to_vec(),
        "encodings differ afterwards {context}"
    );
}

/// The wire types of the members of `Kinds`, by field number.
fn kinds_wire_type(number: u32) -> u32 {
    match number {
        7 | 9 | 11 => 5,
        8 | 10 | 12 => 1,
        14 | 15 | 17 => 2,
        _ => 0,
    }
}

/// Inputs that fail in a member of every kind, in each of the ways it can: a
/// tag with nothing after it, a value that is cut short, and a string that is
/// not UTF-8.
fn failing_kinds_wires() -> Vec<Vec<u8>> {
    let mut wires = Vec::new();
    for number in 1..=17 {
        let wt = kinds_wire_type(number);
        wires.push(tag(number, wt));
        wires.push([tag(number, wt), vec![0x80]].concat());
        wires.push([tag(number, wt), vec![0x05, 0x01]].concat());
    }
    wires.push([tag(14, 2), vec![0x01, 0xff]].concat());
    // The message member: a length that is not a message's, one that is too
    // large, and content that does not decode, after a field that does.
    wires.push([tag(17, 2), vec![0x80, 0x80, 0x80, 0x80, 0x08]].concat());
    wires.push([tag(17, 2), vec![0x03, 0x08, 0x05, 0x10]].concat());
    wires.push([tag(17, 2), vec![0x04, 0x08, 0x05, 0x12, 0x03, b'x']].concat());
    wires
}

#[test]
fn a_member_that_fails_to_decode_leaves_the_message_as_unrolled_code_does() {
    let opts = buffa::DecodeOptions::new();
    let (unrolled, table) = (oneofs_u::kinds(), oneofs_t::kinds());
    let valid_first = varint_field(3, 9);
    for wire in failing_kinds_wires() {
        for prefix in [&[][..], &valid_first[..]] {
            let wire = [prefix, &wire[..]].concat();
            for (u, t) in unrolled.iter().zip(&table) {
                assert_same_merge(&opts, u, t, &wire);
            }
        }
    }
    // The truncated message member into a string, the case a message member
    // that is installed before it decodes gets wrong.
    let text = crate::tc4u::Kinds {
        v: Some(crate::tc4u::kinds::V::S("abc".into())),
        ..Default::default()
    };
    let mut merged = text.clone();
    assert!(merged.merge_from_slice(&[0x8a, 0x01]).is_err());
    assert_eq!(merged, text, "unrolled code keeps the string");
    let mut merged = crate::tc4t::Kinds::decode_from_slice(&text.encode_to_vec()).unwrap();
    assert!(merged.merge_from_slice(&[0x8a, 0x01]).is_err());
    assert_eq!(merged.v, Some(crate::tc4t::kinds::V::S("abc".into())));
}

#[test]
fn a_message_member_that_fails_in_a_message_with_two_oneofs_agrees() {
    let opts = buffa::DecodeOptions::new();
    let wires: Vec<Vec<u8>> = vec![
        tag(4, 2),
        [tag(4, 2), vec![0x05, 0x08]].concat(),
        [tag(4, 2), vec![0x03, 0x08, 0x05, 0x10]].concat(),
        [tag(7, 2), vec![0x05, 0x01]].concat(),
        [tag(2, 0), vec![0x80]].concat(),
        [varint_field(2, 1), tag(5, 2), vec![0x05, b'a']].concat(),
        [tag(9, 0), vec![0x80]].concat(),
    ];
    for wire in wires {
        for (u, t) in oneofs_u::interleaved().iter().zip(&oneofs_t::interleaved()) {
            assert_same_merge(&opts, u, t, &wire);
        }
    }
}

#[test]
fn the_message_limits_leave_the_message_as_unrolled_code_does() {
    // Too deep, from a message that has a member set and from one that does
    // not, at the limit and one either side of it.
    let deep = |depth: usize| {
        let mut wire = varint_field(1, 1);
        for _ in 0..depth {
            wire = length_delimited_field(2, &wire);
        }
        wire
    };
    let start_u = |left: bool| crate::tc4u::Tree {
        node: left.then(|| crate::tc4u::tree::Node::Name("abc".into())),
        ..Default::default()
    };
    let start_t = |left: bool| crate::tc4t::Tree {
        node: left.then(|| crate::tc4t::tree::Node::Name("abc".into())),
        ..Default::default()
    };
    for limit in [1, 3, 10] {
        let opts = buffa::DecodeOptions::new().with_recursion_limit(limit);
        for depth in (limit as usize - 1)..=(limit as usize + 2) {
            for left in [false, true] {
                assert_same_merge(&opts, &start_u(left), &start_t(left), &deep(depth));
            }
        }
    }
    let opts = buffa::DecodeOptions::new().with_recursion_limit(3);
    let mut tree = start_t(true);
    assert_eq!(
        opts.merge_from_slice(&mut tree, &deep(6)),
        Err(DecodeError::RecursionLimitExceeded)
    );
    // And a message member that is larger than a message can be, or larger
    // than the size limit.
    let too_large = [tag(2, 2), vec![0x80, 0x80, 0x80, 0x80, 0x08]].concat();
    let small = buffa::DecodeOptions::new().with_max_message_size(4);
    for opts in [buffa::DecodeOptions::new(), small] {
        for wire in [&too_large, &deep(3)] {
            for left in [false, true] {
                assert_same_merge(&opts, &start_u(left), &start_t(left), wire);
            }
        }
    }
    let mut tree = start_t(true);
    assert_eq!(
        tree.merge_from_slice(&too_large),
        Err(DecodeError::MessageTooLarge)
    );
    assert_eq!(
        tree.node,
        Some(crate::tc4t::tree::Node::Name("abc".into())),
        "the oneof keeps the member that was set"
    );
}

#[test]
fn a_thousand_levels_of_recursion_through_a_oneof_is_the_same_error() {
    let mut wire = varint_field(1, 1);
    for _ in 0..1000 {
        wire = length_delimited_field(2, &wire);
    }
    assert_same_decode::<crate::tc4u::Tree, crate::tc4t::Tree>(&wire, true);
    assert_eq!(
        <crate::tc4t::Tree as Message>::decode_from_slice(&wire),
        Err(DecodeError::RecursionLimitExceeded)
    );
    // The same through the other message and the member that holds it.
    let pair = |inner: &[u8]| length_delimited_field(3, &length_delimited_field(1, inner));
    let mut wire = varint_field(1, 1);
    for _ in 0..1000 {
        wire = pair(&wire);
    }
    assert_same_decode::<crate::tc4u::Tree, crate::tc4t::Tree>(&wire, true);
    assert_eq!(
        <crate::tc4t::Tree as Message>::decode_from_slice(&wire),
        Err(DecodeError::RecursionLimitExceeded)
    );
}

#[test]
fn merging_into_a_message_that_holds_a_member_agrees() {
    let opts = buffa::DecodeOptions::new();
    let start = || {
        (
            crate::tc4u::Kinds {
                v: Some(crate::tc4u::kinds::V::M(Box::new(oneofs_u::leaf(1, "a")))),
                ..Default::default()
            },
            crate::tc4t::Kinds {
                v: Some(crate::tc4t::kinds::V::M(Box::new(oneofs_t::leaf(1, "a")))),
                ..Default::default()
            },
        )
    };
    for wire in oneof_wires() {
        let (unrolled, table) = start();
        assert_same_merge(&opts, &unrolled, &table, &wire);
    }
}

#[test]
fn a_closed_enum_member_the_enum_does_not_know_goes_to_the_unknown_fields() {
    use crate::tc2t::closed_oneof::Pick;
    // n = 5, then shade = 7 (Color has no 7), then a known shade, then n again.
    let unknown = [varint_field(2, 5), varint_field(1, 7)].concat();
    let decoded = <crate::tc2t::ClosedOneof as Message>::decode_from_slice(&unknown).unwrap();
    assert_eq!(
        decoded.pick,
        Some(Pick::N(5)),
        "the unknown value is not a member"
    );
    assert_eq!(
        decoded.encode_to_vec(),
        [varint_field(2, 5), varint_field(1, 7)].concat()
    );
    let known = [unknown.clone(), varint_field(1, 2)].concat();
    assert_eq!(
        <crate::tc2t::ClosedOneof as Message>::decode_from_slice(&known)
            .unwrap()
            .pick,
        Some(Pick::Shade(crate::tc2t::Color::GREEN))
    );
    for wire in [
        unknown,
        known,
        varint_field(1, 7),
        [varint_field(1, 2), varint_field(3, 1)].concat(),
        [
            length_delimited_field(4, &varint_field(1, 3)),
            length_delimited_field(4, &varint_field(1, 4)),
            varint_field(5, 6),
        ]
        .concat(),
        [varint_field(2, 5), length_delimited_field(3, &[0xff])].concat(),
    ] {
        assert_same_decode::<crate::tc2u::ClosedOneof, crate::tc2t::ClosedOneof>(&wire, true);
        assert_same_chained::<crate::tc2u::ClosedOneof, crate::tc2t::ClosedOneof>(&wire);
    }
    let sample = |shade| crate::tc2t::ClosedOneof {
        pick: Some(Pick::Shade(shade)),
        tail: Some(1),
        ..Default::default()
    };
    let wire = sample(crate::tc2t::Color::BLUE).encode_to_vec();
    assert_same_on_corrupt_input::<crate::tc2u::ClosedOneof, crate::tc2t::ClosedOneof>(&wire, true);
}

#[test]
fn a_table_with_a_prefix_and_inline_oneof_members_agrees() {
    // `tc4x` has prefixed type names and no unknown fields, and stores the
    // message members of `Kinds`, `Interleaved`, `Sparse` and `Outer` inline.
    fn same<U: Message + Debug, X: Message + Debug>(wire: &[u8]) {
        assert_eq!(outcome::<U>(wire), outcome::<X>(wire), "{wire:02x?}");
    }
    for kinds in oneofs_u::kinds() {
        same::<crate::tc4u::Kinds, crate::tc4x::RpcKinds>(&kinds.encode_to_vec());
    }
    for msg in oneofs_u::interleaved() {
        same::<crate::tc4u::Interleaved, crate::tc4x::RpcInterleaved>(&msg.encode_to_vec());
    }
    for msg in oneofs_u::sparse() {
        same::<crate::tc4u::Sparse, crate::tc4x::RpcSparse>(&msg.encode_to_vec());
    }
    for msg in oneofs_u::outer() {
        same::<crate::tc4u::Outer, crate::tc4x::RpcOuter>(&msg.encode_to_vec());
    }
    same::<crate::tc4u::Tree, crate::tc4x::RpcTree>(&oneofs_u::tree().encode_to_vec());
    // A message member decoded twice merges into the inline value.
    let wire = oneof_wires()[MESSAGE_MERGES_INTO_ITSELF].clone();
    same::<crate::tc4u::Kinds, crate::tc4x::RpcKinds>(&wire);
    let decoded = <crate::tc4x::RpcKinds as Message>::decode_from_slice(&wire).unwrap();
    assert_eq!(decoded.encode_to_vec(), kinds_from(&wire).encode_to_vec());
}

#[test]
fn a_member_that_fails_to_decode_in_an_inline_layout_leaves_the_message_as_unrolled_code_does() {
    // `tc4x` stores the message member of `Kinds` inline, where a failed
    // merge into a new default member must leave the old member in place too.
    let opts = buffa::DecodeOptions::new();
    let valid_first = varint_field(3, 9);
    for u in oneofs_u::kinds() {
        let x = <crate::tc4x::RpcKinds as Message>::decode_from_slice(&u.encode_to_vec()).unwrap();
        for wire in failing_kinds_wires() {
            for prefix in [&[][..], &valid_first[..]] {
                assert_same_merge(&opts, &u, &x, &[prefix, &wire[..]].concat());
            }
        }
    }
}

/// A `Twins` for each member and one with none, in the module `$m`.
macro_rules! twins_samples {
    ($m:ident) => {{
        use crate::$m::{twins::Pick, Color, Leaf, Twins};
        use buffa::EnumValue;
        let leaf = |id, label: &str| {
            Box::new(Leaf {
                id,
                label: label.into(),
                ..Default::default()
            })
        };
        [
            None,
            Some(Pick::A(leaf(1, "a"))),
            Some(Pick::B(leaf(2, "b"))),
            Some(Pick::B(Box::default())),
            Some(Pick::C(EnumValue::from(Color::RED))),
            Some(Pick::D(EnumValue::from(Color::GREEN))),
            Some(Pick::D(EnumValue::from(9))),
            Some(Pick::N(4)),
        ]
        .into_iter()
        .map(|pick| Twins {
            pick,
            ..Default::default()
        })
        .collect::<Vec<_>>()
    }};
}

#[test]
fn members_that_share_a_message_or_enum_type_agree() {
    let opts = buffa::DecodeOptions::new();
    let (unrolled, table) = (twins_samples!(tc4u), twins_samples!(tc4t));
    let leaf = |id: u64| varint_field(1, id);
    let wires = [
        // `a`, then `b`, replaces it, and `b` again merges into itself.
        [
            length_delimited_field(1, &leaf(1)),
            length_delimited_field(2, &leaf(2)),
            length_delimited_field(2, &length_delimited_field(2, b"x")),
        ]
        .concat(),
        [varint_field(3, 1), varint_field(4, 2), varint_field(3, 9)].concat(),
        // Cut short members of each of the shared types.
        [
            length_delimited_field(1, &leaf(1)),
            tag(2, 2),
            vec![0x05, 0x08],
        ]
        .concat(),
        [varint_field(3, 1), tag(4, 0), vec![0x80]].concat(),
    ];
    for (u, t) in unrolled.iter().zip(&table) {
        let wire = assert_same_codec(u, t);
        assert_same_chained::<crate::tc4u::Twins, crate::tc4t::Twins>(&wire);
        assert_same_on_corrupt_input::<crate::tc4u::Twins, crate::tc4t::Twins>(&wire, true);
        // `tc4x` stores the members inline, in a table with prefixed names.
        let x = <crate::tc4x::RpcTwins as Message>::decode_from_slice(&wire).unwrap();
        assert_eq!(x.encode_to_vec(), wire);
        for wire in &wires {
            assert_same_merge(&opts, u, t, wire);
            assert_same_merge(&opts, u, &x, wire);
        }
    }
    for wire in &wires {
        assert_same_decode::<crate::tc4u::Twins, crate::tc4t::Twins>(wire, false);
    }
}

/// A `WideOneof` for each member of its oneof and one with none, in the module
/// `$m`.
macro_rules! wide_oneof_samples {
    ($m:ident) => {{
        use crate::$m::{wide_oneof::Pick, Leaf, WideColor, WideOneof};
        use buffa::EnumValue;
        [
            None,
            Some(Pick::A(7)),
            Some(Pick::B("wide".into())),
            Some(Pick::C(Box::new(Leaf {
                x: 3,
                ..Default::default()
            }))),
            Some(Pick::D(EnumValue::from(WideColor::WIDE_RED))),
        ]
        .into_iter()
        .map(|pick| WideOneof {
            f1: 1,
            f254: 9,
            pick,
            ..Default::default()
        })
        .collect::<Vec<_>>()
    }};
}

#[test]
fn a_oneof_after_254_fields_in_a_wide_message_agrees() {
    let opts = buffa::DecodeOptions::new();
    let (unrolled, table) = (wide_oneof_samples!(wideu), wide_oneof_samples!(widet));
    for (u, t) in unrolled.iter().zip(&table) {
        let wire = assert_same_codec(u, t);
        assert_same_chained::<crate::wideu::WideOneof, crate::widet::WideOneof>(&wire);
        assert_same_on_corrupt_input::<crate::wideu::WideOneof, crate::widet::WideOneof>(
            &wire, true,
        );
        // Each member replaces the one that is set, and one that is cut short
        // leaves it.
        for wire in [
            [varint_field(255, 1), length_delimited_field(256, b"s")].concat(),
            [
                length_delimited_field(257, &varint_field(1, 2)),
                length_delimited_field(257, &varint_field(1, 3)),
            ]
            .concat(),
            [varint_field(258, 1), tag(257, 2), vec![0x05, 0x08]].concat(),
            [varint_field(1, 5), tag(256, 2), vec![0x02, b'a']].concat(),
        ] {
            assert_same_merge(&opts, u, t, &wire);
        }
    }
}

// ---------------------------------------------------------------------------
// Oneofs: a custom pointer, names, and a closed enum without unknown fields
// ---------------------------------------------------------------------------

macro_rules! pointer_samples {
    ($name:ident, $m:ident) => {
        mod $name {
            use crate::box_type::CustomBox;
            use crate::$m::{
                held::Pick,
                names::{MyChoice, Type},
                Held, Leaf, Names,
            };
            use buffa::MessageField;

            pub fn leaf(id: i32, label: &str) -> Leaf {
                Leaf {
                    id,
                    label: label.into(),
                    ..Default::default()
                }
            }

            fn boxed<T>(value: T) -> CustomBox<T> {
                CustomBox(Box::new(value))
            }

            pub fn held() -> Vec<Held> {
                let held = |pick| Held {
                    pick,
                    single: MessageField::some(leaf(9, "single")),
                    ..Default::default()
                };
                let bare = |pick| Held {
                    pick,
                    ..Default::default()
                };
                let nested = bare(Some(Pick::Again(boxed(bare(Some(Pick::Leaf(boxed(
                    leaf(2, "deep"),
                ))))))));
                vec![
                    held(None),
                    held(Some(Pick::N(0))),
                    held(Some(Pick::S("s".into()))),
                    held(Some(Pick::Leaf(boxed(Leaf::default())))),
                    held(Some(Pick::Leaf(boxed(leaf(1, "a"))))),
                    held(Some(Pick::Again(boxed(nested)))),
                ]
            }

            /// Every combination of members of the three oneofs of `Names`,
            /// including none.
            pub fn names() -> Vec<Names> {
                let types = || {
                    [
                        None,
                        Some(Type::Third(3)),
                        Some(Type::First("f".into())),
                        Some(Type::Second(boxed(leaf(2, "second")))),
                    ]
                };
                let matches = || {
                    [
                        None,
                        Some(crate::$m::names::Match::MatchNum(0)),
                        Some(crate::$m::names::Match::MatchText("t".into())),
                    ]
                };
                let choices = || {
                    [
                        None,
                        Some(MyChoice::FooBar(8)),
                        Some(MyChoice::BazQux("b".into())),
                        Some(MyChoice::TheLeaf(boxed(leaf(6, "the")))),
                    ]
                };
                let mut out = Vec::new();
                for r#type in types() {
                    for r#match in matches() {
                        for my_choice in choices() {
                            out.push(Names {
                                r#type: r#type.clone(),
                                r#match: r#match.clone(),
                                my_choice,
                                ..Default::default()
                            });
                        }
                    }
                }
                out
            }
        }
    };
}

pointer_samples!(pointers_u, tc5u);
pointer_samples!(pointers_t, tc5t);

#[test]
fn a_custom_pointer_for_oneof_message_members_agrees() {
    let (unrolled, table) = (pointers_u::held(), pointers_t::held());
    for (u, t) in unrolled.iter().zip(&table) {
        let wire = assert_same_codec(u, t);
        assert_same_chained::<crate::tc5u::Held, crate::tc5t::Held>(&wire);
        assert_same_on_corrupt_input::<crate::tc5u::Held, crate::tc5t::Held>(&wire, true);
    }
    let leaf =
        |id: u64, label: &[u8]| [varint_field(1, id), length_delimited_field(2, label)].concat();
    let opts = buffa::DecodeOptions::new();
    let wires = [
        // A member merges into itself, and another replaces it.
        [
            length_delimited_field(2, &leaf(4, b"")),
            length_delimited_field(2, &length_delimited_field(2, b"x")),
        ]
        .concat(),
        [
            length_delimited_field(2, &leaf(4, b"x")),
            varint_field(1, 1),
            length_delimited_field(2, &varint_field(1, 2)),
        ]
        .concat(),
        [
            varint_field(1, 1),
            length_delimited_field(3, &length_delimited_field(2, &leaf(3, b"y"))),
            length_delimited_field(3, &varint_field(1, 8)),
        ]
        .concat(),
        // And what fails, part of the way through and after a member is set.
        tag(2, 2),
        [tag(2, 2), vec![0x05, 0x08]].concat(),
        [tag(3, 2), vec![0x04, 0x1a, 0x02, 0x08, 0x01]].concat(),
        [varint_field(1, 1), tag(2, 2), vec![0x03, 0x08, 0x05, 0x10]].concat(),
    ];
    for wire in &wires {
        assert_same_decode::<crate::tc5u::Held, crate::tc5t::Held>(wire, true);
        for (u, t) in unrolled.iter().zip(&table) {
            assert_same_merge(&opts, u, t, wire);
        }
    }
}

#[test]
fn a_custom_pointer_for_oneof_message_members_agrees_in_text() {
    // The text decoder builds a oneof message member's custom pointer with
    // `ProtoBox::new`, under both codecs.
    for (u, t) in pointers_u::held().iter().zip(&pointers_t::held()) {
        let text = buffa::text::encode_to_string(u);
        assert_eq!(text, buffa::text::encode_to_string(t));
        let du: crate::tc5u::Held = buffa::text::decode_from_str(&text).unwrap();
        let dt: crate::tc5t::Held = buffa::text::decode_from_str(&text).unwrap();
        assert_eq!(&du, u);
        assert_eq!(&dt, t);
    }
}

#[test]
fn oneofs_named_like_keywords_with_members_out_of_number_order_agree() {
    let (unrolled, table) = (pointers_u::names(), pointers_t::names());
    assert_eq!(table.len(), 48);
    for (u, t) in unrolled.iter().zip(&table) {
        let wire = assert_same_codec(u, t);
        assert_same_chained::<crate::tc5u::Names, crate::tc5t::Names>(&wire);
    }
    // Each oneof is written where its lowest member number is, whichever of
    // its members is set: `type` at 1, `match` at 4, `myChoice` at 6, so
    // `third` (3) comes first, and then `matchNum` (5) and `fooBar` (8).
    let msg = table
        .iter()
        .find(|m| {
            use crate::tc5t::names::{Match, MyChoice, Type};
            matches!(m.r#type, Some(Type::Third(3)))
                && matches!(m.r#match, Some(Match::MatchNum(0)))
                && matches!(m.my_choice, Some(MyChoice::FooBar(8)))
        })
        .unwrap();
    let in_order = [varint_field(3, 3), varint_field(5, 0), varint_field(8, 8)];
    assert_eq!(msg.encode_to_vec(), in_order.concat());
    // Decoding does not depend on that order.
    let reversed = [
        in_order[2].clone(),
        in_order[1].clone(),
        in_order[0].clone(),
    ]
    .concat();
    assert_eq!(
        <crate::tc5t::Names as Message>::decode_from_slice(&reversed).unwrap(),
        *msg
    );
    assert_same_decode::<crate::tc5u::Names, crate::tc5t::Names>(&reversed, false);
    // The last member of a oneof to arrive wins, from any of its numbers.
    for wire in [
        [varint_field(3, 3), length_delimited_field(1, b"f")].concat(),
        [length_delimited_field(1, b"f"), varint_field(3, 3)].concat(),
        [
            length_delimited_field(2, &varint_field(1, 2)),
            varint_field(3, 3),
            length_delimited_field(2, &length_delimited_field(2, b"l")),
        ]
        .concat(),
        [
            varint_field(8, 8),
            length_delimited_field(7, b"b"),
            varint_field(4, 1),
        ]
        .concat(),
    ] {
        assert_same_decode::<crate::tc5u::Names, crate::tc5t::Names>(&wire, false);
        assert_same_chained::<crate::tc5u::Names, crate::tc5t::Names>(&wire);
    }
    let wire = msg.encode_to_vec();
    assert_same_on_corrupt_input::<crate::tc5u::Names, crate::tc5t::Names>(&wire, false);
}

#[test]
fn a_closed_enum_member_the_enum_lacks_is_dropped_when_nothing_keeps_unknown_fields() {
    use crate::tc6t::{closed::Pick, Color};
    // n = 5, then shade = 7 (Color has no 7): the member stays, and the number
    // is not kept.
    let wire = [varint_field(2, 5), varint_field(1, 7)].concat();
    let decoded = <crate::tc6t::Closed as Message>::decode_from_slice(&wire).unwrap();
    assert_eq!(decoded.pick, Some(Pick::N(5)));
    assert_eq!(decoded.encode_to_vec(), varint_field(2, 5));
    // With nothing set, it stays unset.
    let decoded = <crate::tc6t::Closed as Message>::decode_from_slice(&varint_field(1, 7)).unwrap();
    assert_eq!(decoded, crate::tc6t::Closed::default());
    // A number it has replaces the member.
    let wire = [varint_field(2, 5), varint_field(1, 2)].concat();
    assert_eq!(
        <crate::tc6t::Closed as Message>::decode_from_slice(&wire)
            .unwrap()
            .pick,
        Some(Pick::Shade(Color::GREEN))
    );
    let inner = |id: u64| length_delimited_field(4, &varint_field(1, id));
    let opts = buffa::DecodeOptions::new();
    let starts = |pick: Option<crate::tc6u::closed::Pick>, t: Option<Pick>| {
        (
            crate::tc6u::Closed {
                pick,
                ..Default::default()
            },
            crate::tc6t::Closed {
                pick: t,
                ..Default::default()
            },
        )
    };
    let states = [
        starts(None, None),
        starts(
            Some(crate::tc6u::closed::Pick::Shade(crate::tc6u::Color::BLUE)),
            Some(Pick::Shade(Color::BLUE)),
        ),
        starts(
            Some(crate::tc6u::closed::Pick::S("abc".into())),
            Some(Pick::S("abc".into())),
        ),
    ];
    for wire in [
        varint_field(1, 7),
        varint_field(1, 0),
        varint_field(1, u64::MAX),
        [varint_field(1, 3), varint_field(1, 9)].concat(),
        [varint_field(1, 9), varint_field(1, 3)].concat(),
        [varint_field(2, 1), varint_field(1, 4), varint_field(5, 6)].concat(),
        [inner(1), varint_field(1, 7), inner(2)].concat(),
        [tag(1, 0), vec![0x80]].concat(),
        [tag(1, 2), vec![0x00]].concat(),
    ] {
        assert_same_decode::<crate::tc6u::Closed, crate::tc6t::Closed>(&wire, true);
        assert_same_chained::<crate::tc6u::Closed, crate::tc6t::Closed>(&wire);
        for (u, t) in &states {
            assert_same_merge(&opts, u, t, &wire);
        }
    }
    let sample = crate::tc6t::Closed {
        pick: Some(Pick::Shade(Color::BLUE)),
        tail: Some(1),
    };
    let wire = sample.encode_to_vec();
    assert_same_on_corrupt_input::<crate::tc6u::Closed, crate::tc6t::Closed>(&wire, true);
}
