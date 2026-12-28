//! The decode-time budget on memory materialized by repeated length-delimited
//! elements (`DecodeOptions::with_element_memory_limit`).
//!
//! These fields cost far more decoded than encoded: an empty element is two
//! wire bytes and materializes `size_of::<Element>()` in the `Vec` it lands in.
//! The tests below pin the ratio for each element kind, that the budget is
//! shared across the whole decode rather than per field, and that packed
//! scalars are deliberately not charged. The eager view and lazy view
//! families are covered too: the lazy path charges at both the record site
//! and the deferred access, and replays per subtree rather than sharing.

use crate::lazyviews::{Holder, Payload};
use crate::proto2::Proto2Message;
use crate::proto3sem::RepeatedPacking;
use buffa::{DecodeError, DecodeOptions, Message, DEFAULT_ELEMENT_MEMORY_LIMIT};

/// `n` empty elements of the length-delimited field `field_number`: two bytes
/// each, a tag and a zero length.
fn empty_elements(field_number: u8, n: usize) -> Vec<u8> {
    let tag = (field_number << 3) | 2; // LengthDelimited
    let mut wire = Vec::with_capacity(n * 2);
    for _ in 0..n {
        wire.push(tag);
        wire.push(0x00);
    }
    wire
}

/// The amplification the budget exists to bound: an empty repeated message
/// element is 2 wire bytes and a whole `Payload` in memory.
#[test]
fn empty_repeated_message_elements_cost_far_more_decoded_than_encoded() {
    let n = 1000;
    let wire = empty_elements(2, n); // Holder.items
    let decoded = DecodeOptions::new()
        .with_element_memory_limit(usize::MAX)
        .decode_from_slice::<Holder>(&wire)
        .unwrap();

    assert_eq!(decoded.items.len(), n);
    let owned = n * core::mem::size_of::<Payload>();
    assert!(
        owned > wire.len() * 50,
        "expected a large wire->owned ratio, got {owned} bytes from {} wire bytes",
        wire.len()
    );
}

/// The default budget rejects a payload that would materialize more than it
/// allows, rather than letting the allocation happen and reporting nothing.
#[test]
fn default_budget_rejects_an_amplifying_payload() {
    // Enough empty elements to exceed the default several times over.
    let n = 4 * DEFAULT_ELEMENT_MEMORY_LIMIT / core::mem::size_of::<Payload>();
    let wire = empty_elements(2, n);
    assert_eq!(
        Holder::decode(&mut wire.as_slice()).unwrap_err(),
        DecodeError::ElementMemoryLimitExceeded
    );
}

/// The budget is an upper bound, not a target: an ordinary message decodes
/// untouched under the default.
#[test]
fn default_budget_admits_an_ordinary_message() {
    let msg = Holder {
        items: vec![Payload::default(); 32],
        ..Default::default()
    };
    let wire = msg.encode_to_vec();
    assert_eq!(
        Holder::decode(&mut wire.as_slice()).unwrap().items.len(),
        32
    );
}

/// Raising the budget is the escape hatch for trusted input that legitimately
/// decodes into more.
#[test]
fn a_raised_budget_admits_what_the_default_rejects() {
    let n = 4 * DEFAULT_ELEMENT_MEMORY_LIMIT / core::mem::size_of::<Payload>();
    let wire = empty_elements(2, n);
    let decoded = DecodeOptions::new()
        .with_element_memory_limit(usize::MAX)
        .decode_from_slice::<Holder>(&wire)
        .unwrap();
    assert_eq!(decoded.items.len(), n);
}

/// The budget is one pool for the whole decode, not an allowance per field:
/// elements charged by one field leave less for the next. A per-field budget
/// would bound nothing in aggregate.
#[test]
fn the_budget_is_shared_across_fields_not_per_field() {
    // Two elements of Payload fit in a budget of exactly two.
    let two = 2 * core::mem::size_of::<Payload>();
    let wire = empty_elements(2, 2);
    assert!(DecodeOptions::new()
        .with_element_memory_limit(two)
        .decode_from_slice::<Holder>(&wire)
        .is_ok());

    // A third does not, on the same budget.
    let wire = empty_elements(2, 3);
    assert_eq!(
        DecodeOptions::new()
            .with_element_memory_limit(two)
            .decode_from_slice::<Holder>(&wire)
            .unwrap_err(),
        DecodeError::ElementMemoryLimitExceeded
    );
}

/// Repeated `string` amplifies by the same route — an empty element is two wire
/// bytes and a `String` — so it is charged too.
#[test]
fn repeated_string_elements_are_charged() {
    let wire = empty_elements(3, 64); // Proto2Message.items
    let budget = 2 * core::mem::size_of::<String>();
    assert_eq!(
        DecodeOptions::new()
            .with_element_memory_limit(budget)
            .decode_from_slice::<Proto2Message>(&wire)
            .unwrap_err(),
        DecodeError::ElementMemoryLimitExceeded
    );
    // The same payload decodes when the budget covers it.
    assert!(DecodeOptions::new()
        .with_element_memory_limit(usize::MAX)
        .decode_from_slice::<Proto2Message>(&wire)
        .is_ok());
}

/// Packed scalars are deliberately not charged by the generated decoders.
///
/// The reflective `DynamicMessage` codec does charge them — it stores each
/// element as a `Value` rather than a native scalar — so this is a statement
/// about generated code, not about the library. See
/// `reflective_packed_scalars_are_charged_element_memory` in
/// `buffa-descriptor/tests/dynamic_e2e.rs`. Their worst case is a 1-byte
/// varint becoming a 4-byte `i32`, which is not an amplification vector, and
/// charging them would reject the columnar payloads that carry millions of
/// elements by design.
#[test]
fn packed_scalars_are_not_charged_by_generated_decoders() {
    use buffa::encoding::encode_varint;

    // 4096 packed int32 elements, one wire byte each.
    let payload = vec![0x01u8; 4096];
    let mut wire = Vec::new();
    wire.push(0x0a); // RepeatedPacking.ints, LengthDelimited
    encode_varint(payload.len() as u64, &mut wire);
    wire.extend_from_slice(&payload);

    // A budget of zero would reject any charged element; packed decodes anyway.
    let decoded = DecodeOptions::new()
        .with_element_memory_limit(0)
        .decode_from_slice::<RepeatedPacking>(&wire)
        .expect("packed scalars are not charged against the element budget");
    assert_eq!(decoded.ints.len(), 4096);
}

/// A context built without a budget attached — what `DecodeContext::new` gives
/// older generated code — charges nothing, so the addition cannot change the
/// behaviour of code that has not been regenerated.
#[test]
fn a_context_without_a_budget_charges_nothing() {
    use buffa::{DecodeContext, RECURSION_LIMIT};
    use core::cell::Cell;

    let wire = empty_elements(2, 1000);
    let limit = Cell::new(buffa::DEFAULT_UNKNOWN_FIELD_LIMIT);
    let mut msg = Holder::default();
    msg.merge(
        &mut wire.as_slice(),
        DecodeContext::new(RECURSION_LIMIT, &limit),
    )
    .expect("no budget attached means no charge");
    assert_eq!(msg.items.len(), 1000);
}

/// A map entry amplifies exactly as a repeated element does: a message value
/// omitted from the wire still materializes a whole value in the map, and a few
/// bytes of key buy a distinct slot. `map<string, Message>` is the most common
/// length-delimited container in protobuf, so leaving it uncharged would make
/// the budget a formality.
#[test]
fn map_entries_are_charged() {
    use crate::basic::{Address, Inventory};
    use buffa::encoding::{encode_varint, Tag, WireType};

    // Inventory.locations = map<string, Address>, field 2. Each entry carries a
    // distinct key and no value field at all, so the value is a default Address.
    let n = 2000;
    let mut wire = Vec::new();
    for i in 0..n {
        let mut entry = Vec::new();
        Tag::new(1, WireType::LengthDelimited).encode(&mut entry);
        buffa::types::encode_string(&format!("{i:05}"), &mut entry);
        Tag::new(2, WireType::LengthDelimited).encode(&mut wire);
        encode_varint(entry.len() as u64, &mut wire);
        wire.extend_from_slice(&entry);
    }

    let per_entry = core::mem::size_of::<String>() + core::mem::size_of::<Address>();
    assert_eq!(
        DecodeOptions::new()
            .with_element_memory_limit(4 * per_entry)
            .decode_from_slice::<Inventory>(&wire)
            .unwrap_err(),
        DecodeError::ElementMemoryLimitExceeded,
        "a map budget of four entries must reject {n}"
    );

    // And the same payload decodes when the budget covers it.
    let decoded = DecodeOptions::new()
        .with_element_memory_limit(usize::MAX)
        .decode_from_slice::<Inventory>(&wire)
        .unwrap();
    assert_eq!(decoded.locations.len(), n);
}

/// The budget is one pool for the whole decode *tree*, not per message: a
/// nested message's elements draw from the same allowance as its parent's.
/// Without this, nesting would multiply the ceiling without limit.
#[test]
fn the_budget_is_shared_across_nesting() {
    use crate::lazyviews::{Holder, Payload};

    // A Holder whose items each carry their own repeated field: the inner
    // elements must draw from the same pool as the outer ones.
    let inner = Payload {
        pairs: vec![Default::default(); 8],
        ..Default::default()
    };
    let msg = Holder {
        items: vec![inner; 8],
        ..Default::default()
    };
    let wire = msg.encode_to_vec();

    // Enough for the 8 outer elements alone, but not for the 64 inner ones too.
    let outer_only = 8 * core::mem::size_of::<Payload>();
    assert_eq!(
        DecodeOptions::new()
            .with_element_memory_limit(outer_only)
            .decode_from_slice::<Holder>(&wire)
            .unwrap_err(),
        DecodeError::ElementMemoryLimitExceeded,
        "nested elements must draw from the parent's budget"
    );

    assert!(DecodeOptions::new()
        .with_element_memory_limit(usize::MAX)
        .decode_from_slice::<Holder>(&wire)
        .is_ok());
}

/// Views materialize a `Vec` of borrowed elements just as owned decoding
/// materializes a `Vec` of owned ones, so the view path is charged too.
#[test]
fn view_repeated_elements_are_charged() {
    use crate::lazyviews::__buffa::view::HolderView;

    let wire = empty_elements(2, 1000);
    assert_eq!(
        DecodeOptions::new()
            .with_element_memory_limit(64)
            .decode_view::<HolderView<'_>>(&wire)
            .unwrap_err(),
        DecodeError::ElementMemoryLimitExceeded
    );
    assert!(DecodeOptions::new()
        .with_element_memory_limit(usize::MAX)
        .decode_view::<HolderView<'_>>(&wire)
        .is_ok());
}

/// Enough `Holder.items` elements to exceed the default budget four times
/// over. Field 2 is `repeated Payload`, so the view arm charges at least
/// `size_of::<PayloadView>()` per element — the element type, not the
/// container.
fn over_budget_view_elements() -> Vec<u8> {
    use crate::lazyviews::__buffa::view::PayloadView;
    let n = 4 * DEFAULT_ELEMENT_MEMORY_LIMIT / core::mem::size_of::<PayloadView<'_>>();
    empty_elements(2, n)
}

/// The bare `decode_view` entry point applies the same default budget the
/// bare owned `decode` does.
///
/// `DecodeOptions::decode_view` attaches the budget explicitly, so testing
/// only through it cannot tell whether the default path attaches one at all —
/// which is how 0.9.0 and 0.9.1 shipped generated `decode_view` without one.
/// The assertion that matters is the symmetry: identical bytes, identical
/// verdict, whichever decoder reads them.
#[test]
fn the_default_view_entry_point_charges_element_memory() {
    use crate::lazyviews::__buffa::view::HolderView;
    use buffa::MessageView;

    let wire = over_budget_view_elements();

    assert_eq!(
        HolderView::decode_view(&wire).unwrap_err(),
        DecodeError::ElementMemoryLimitExceeded,
        "the default view path must not accept what the default owned path rejects"
    );
    assert_eq!(
        Holder::decode(&mut wire.as_slice()).unwrap_err(),
        DecodeError::ElementMemoryLimitExceeded
    );
}

/// `OwnedView::decode` and `HasMessageView::decode_view` both route through
/// the generated `decode_view`, so they inherit the budget rather than
/// needing their own.
#[test]
fn the_view_wrappers_inherit_the_default_budget() {
    use crate::lazyviews::__buffa::view::HolderView;
    use crate::lazyviews::Holder as HolderMsg;
    use buffa::view::OwnedView;
    use buffa::HasMessageView;

    let wire = over_budget_view_elements();

    assert_eq!(
        OwnedView::<HolderView<'_>>::decode(buffa::bytes::Bytes::from(wire.clone())).unwrap_err(),
        DecodeError::ElementMemoryLimitExceeded
    );
    assert_eq!(
        <HolderMsg as HasMessageView>::decode_view(&wire).unwrap_err(),
        DecodeError::ElementMemoryLimitExceeded
    );
}

/// Converting a view does not charge, so decoding it charges for its owned
/// elements. A view that decodes within the budget also converts within it.
#[test]
fn view_decodes_only_if_owned_elements_fit_budget() {
    use crate::lazyviews::__buffa::view::HolderView;
    use buffa::MessageView;

    let n = DEFAULT_ELEMENT_MEMORY_LIMIT / core::mem::size_of::<Payload>();
    let wire = empty_elements(2, n); // Holder.items
    let view = HolderView::decode_view(&wire).unwrap();
    assert_eq!(view.to_owned_message().unwrap().items.len(), n);

    let wire = empty_elements(2, n + 1);
    assert_eq!(
        HolderView::decode_view(&wire).unwrap_err(),
        DecodeError::ElementMemoryLimitExceeded
    );
}

/// The owned elements already exist, so `from_owned` does not limit them.
#[test]
fn from_owned_accepts_message_over_budget() {
    use crate::lazyviews::__buffa::view::HolderView;

    let n = DEFAULT_ELEMENT_MEMORY_LIMIT / core::mem::size_of::<Payload>() + 1;
    let message = Holder {
        items: vec![Payload::default(); n],
        ..Default::default()
    };
    let view = buffa::OwnedView::<HolderView<'static>>::from_owned(&message).unwrap();
    assert_eq!(view.reborrow().items.len(), n);
}

/// Every kind of element is charged at its owned size, in the representation
/// that the field is configured with.
#[test]
fn view_elements_are_charged_at_their_owned_size() {
    use crate::basic::{__buffa::view::InventoryView, Address};
    use crate::basic_bytes::__buffa::view::BytesContextsView;
    use crate::lazyviews::__buffa::view::HolderView;
    use crate::proto2::__buffa::view::{Proto2MessageView, WithGroupsView};
    use buffa::{DecodeContext, MessageView, RECURSION_LIMIT};
    use core::{cell::Cell, mem::size_of};

    fn charge<'a, V: MessageView<'a>>(wire: &'a [u8]) -> usize {
        let (unknown_fields, budget) = (Cell::new(0), Cell::new(usize::MAX));
        let ctx = DecodeContext::new(RECURSION_LIMIT, &unknown_fields);
        V::decode_view_with_ctx(wire, ctx.with_element_memory(&budget)).unwrap();
        usize::MAX - budget.get()
    }

    // One empty element each: of a message, group, string and bytes field,
    // and of a `map<string, Address>`.
    assert_eq!(charge::<HolderView>(&[0x12, 0]), size_of::<Payload>());
    assert_eq!(
        charge::<WithGroupsView>(&[0x23, 0x24]),
        size_of::<crate::proto2::with_groups::Item>()
    );
    assert_eq!(charge::<Proto2MessageView>(&[0x1A, 0]), size_of::<String>());
    assert_eq!(
        charge::<BytesContextsView>(&[0x1A, 0]),
        size_of::<buffa::bytes::Bytes>()
    );
    assert_eq!(
        charge::<InventoryView>(&[0x12, 0]),
        size_of::<String>() + size_of::<Address>()
    );
}

/// A message that its parent stores behind a pointer is charged when decoding
/// allocates it. An inline one is already part of its parent's size.
#[test]
fn boxed_messages_are_charged() {
    use crate::lazyviews::__buffa::view::{NodeView, PayloadView};
    use crate::lazyviews::{Node, Pair};
    use buffa::{DecodeContext, MessageView, RECURSION_LIMIT};
    use core::{cell::Cell, mem::size_of};

    #[track_caller]
    fn assert_charge<'a, V: MessageView<'a>>(wire: &'a [u8], expected: usize) {
        let (unknown_fields, budget) = (Cell::new(0), Cell::new(usize::MAX));
        let ctx = DecodeContext::new(RECURSION_LIMIT, &unknown_fields).with_element_memory(&budget);
        V::Owned::default().merge(&mut &wire[..], ctx).unwrap();
        assert_eq!(usize::MAX - budget.replace(usize::MAX), expected, "owned");
        V::decode_view_with_ctx(wire, ctx).unwrap();
        assert_eq!(usize::MAX - budget.get(), expected, "view");
    }

    // `Payload.pair_kind`, a oneof member. The second one merges into the first.
    assert_charge::<PayloadView>(&[0x32, 0, 0x32, 0], size_of::<Pair>());
    // `Node.child`, which is recursive.
    assert_charge::<NodeView>(&[0x12, 0, 0x12, 0], size_of::<Node>());
    // `Payload.pair`, which is inline.
    assert_charge::<PayloadView>(&[0x1A, 0], 0);
}

/// Recording a deferred element is charged, not free.
///
/// Lazy decode stores byte ranges instead of materializing elements, but the
/// `Vec` of ranges is real memory spent at decode time whatever the elements
/// cost later on access.
#[test]
fn the_lazy_entry_point_charges_recorded_elements() {
    use crate::lazyviews::__buffa::lazy_view::HolderLazyView;
    use buffa::LazyMessageView;

    // One recorded element costs a pointer-and-length slot per 2 wire bytes.
    let per_element = core::mem::size_of::<&[u8]>();
    let n = 4 * DEFAULT_ELEMENT_MEMORY_LIMIT / per_element;
    let wire = empty_elements(2, n);

    assert_eq!(
        HolderLazyView::decode_lazy(&wire).unwrap_err(),
        DecodeError::ElementMemoryLimitExceeded,
        "recording {n} deferred elements must be charged, not free"
    );

    // A ceiling, not a wall.
    let small = empty_elements(2, 64);
    assert_eq!(
        HolderLazyView::decode_lazy(&small)
            .expect("an ordinary lazy view decodes")
            .items
            .len(),
        64
    );
}

/// A configured element budget reaches the lazy family, in both directions.
#[test]
fn a_configured_element_budget_reaches_the_lazy_family() {
    use crate::lazyviews::__buffa::lazy_view::HolderLazyView;

    let wire = empty_elements(2, 1000);
    assert_eq!(
        DecodeOptions::new()
            .with_element_memory_limit(64)
            .decode_lazy_view::<HolderLazyView<'_>>(&wire)
            .unwrap_err(),
        DecodeError::ElementMemoryLimitExceeded
    );
    assert!(DecodeOptions::new()
        .with_element_memory_limit(usize::MAX)
        .decode_lazy_view::<HolderLazyView<'_>>(&wire)
        .is_ok());
}

/// A deferred subtree is charged against the budget recorded at its fragment
/// site, so an access cannot materialize more than was left when the bytes
/// were set aside.
///
/// This is the half a lazy view actually defers, and it is reached through a
/// context rebuilt at access time rather than the one the decode ran under —
/// so it needs its own coverage, not just the top-level scan's.
#[test]
fn a_deferred_subtree_is_charged_when_it_is_accessed() {
    use crate::lazyviews::__buffa::lazy_view::HolderLazyView;
    use buffa::LazyMessageView;

    // Holder.payload (field 1) is a lazy message whose own `pairs` (field 4)
    // is a lazy repeated field. The outer decode only records the payload's
    // bytes; the elements are recorded when the payload is accessed.
    const N: usize = 200_000;
    let inner = empty_elements(4, N);
    let mut wire = vec![0x0Au8];
    buffa::encoding::encode_varint(inner.len() as u64, &mut wire);
    wire.extend_from_slice(&inner);

    // Cheap: one recorded fragment, nothing materialized.
    let holder = HolderLazyView::decode_lazy(&wire).expect("the outer view is cheap");

    // The budget recorded at the fragment site has to reach here.
    let budget_elements = DEFAULT_ELEMENT_MEMORY_LIMIT / core::mem::size_of::<&[u8]>();
    assert!(
        N < budget_elements,
        "the closing default-budget assertion needs {N} elements to fit under \
         DEFAULT_ELEMENT_MEMORY_LIMIT ({budget_elements} slots); lower N"
    );

    // With a budget far below what the subtree records, the access must fail
    // rather than materialize.
    let tight = DecodeOptions::new()
        .with_element_memory_limit(64)
        .decode_lazy_view::<HolderLazyView<'_>>(&wire)
        .expect("recording one fragment is within any budget");
    assert_eq!(
        tight.payload.get().unwrap_err(),
        DecodeError::ElementMemoryLimitExceeded,
        "a deferred subtree must be charged against the recorded budget"
    );

    // And the default still lets an ordinary access through.
    assert!(holder.payload.get().is_ok());
}

/// A *singular* lazy message field repeated on the wire retains one byte
/// range per occurrence, because the lazy path defers the merge the eager
/// decoder does in place. That retained `Vec` is an amplification the eager
/// path does not have, so it is charged like a repeated element.
#[test]
fn repeated_occurrences_of_a_singular_lazy_field_are_charged() {
    use crate::lazyviews::__buffa::lazy_view::HolderLazyView;
    use buffa::LazyMessageView;

    // Field 1 is `Payload payload` — singular, and lazy. Two bytes per
    // occurrence, one retained `&[u8]` slot each.
    let per_fragment = core::mem::size_of::<&[u8]>();
    let n = 4 * DEFAULT_ELEMENT_MEMORY_LIMIT / per_fragment;
    let wire = empty_elements(1, n);

    assert_eq!(
        HolderLazyView::decode_lazy(&wire).unwrap_err(),
        DecodeError::ElementMemoryLimitExceeded,
        "retaining {n} fragments of a singular field must be charged"
    );

    // Merging a handful of occurrences is ordinary protobuf and still works.
    let few = empty_elements(1, 4);
    assert!(HolderLazyView::decode_lazy(&few)
        .expect("a few fragments merge normally")
        .payload
        .get()
        .is_ok());
}
