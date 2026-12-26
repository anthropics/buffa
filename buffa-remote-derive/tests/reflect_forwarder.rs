//! Optional reflection impls for list and map newtypes, over remotes that
//! `buffa-descriptor` has no reflection impl for.

use buffa_descriptor::reflect::{MapKey, MapKeyRef, ReflectList, ReflectMap, ValueRef};
use buffa_remote_derive::{MapStorage, ProtoList};

#[derive(Clone, PartialEq, Debug, ProtoList)]
#[buffa(remote = smallvec::SmallVec<[T; 4]>, reflect)]
struct List<T>(smallvec::SmallVec<[T; 4]>);

impl<T> Default for List<T> {
    fn default() -> Self {
        Self(smallvec::SmallVec::new())
    }
}

#[derive(Clone, PartialEq, Debug, MapStorage)]
#[buffa(remote = indexmap::IndexMap<K, V>)]
// `cfg(test)` holds in an integration test, so this is the `cfg_attr`
// spelling of the key.
#[cfg_attr(test, buffa(reflect))]
struct Map<K: core::hash::Hash + Eq, V> {
    inner: indexmap::IndexMap<K, V>,
}

impl<K: core::hash::Hash + Eq, V> FromIterator<(K, V)> for Map<K, V> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        Self {
            inner: indexmap::IndexMap::from_iter(iter),
        }
    }
}

/// What a caller can observe of a list through `ReflectList`.
fn observe_list(list: &dyn ReflectList) -> Vec<String> {
    let mut seen = vec![format!("len={} empty={}", list.len(), list.is_empty())];
    for index in 0..=list.len() {
        seen.push(format!("[{index}]={:?}", list.get(index)));
    }
    list.for_each(&mut |value| seen.push(format!("{value:?}")));
    seen
}

/// What a caller can observe of a map through `ReflectMap`. Entries are
/// sorted, because the trait leaves the order open.
fn observe_map(map: &dyn ReflectMap, probes: &[MapKey]) -> Vec<String> {
    let mut seen = Vec::new();
    map.for_each(&mut |key, value| seen.push(format!("{key:?}={value:?}")));
    seen.sort();
    seen.push(format!("len={} empty={}", map.len(), map.is_empty()));
    for probe in probes {
        seen.push(format!("get({probe:?})={:?}", map.get(probe)));
        if let MapKeyRef::String(key) = probe.as_ref() {
            seen.push(format!("get_str({key:?})={:?}", map.get_str(key)));
        }
    }
    seen
}

#[test]
fn list_matches_vec() {
    for items in [vec![], vec![7], vec![7, 11, 13, 17, 19]] {
        let list: List<i32> = items.iter().copied().collect();
        assert_eq!(observe_list(&list), observe_list(&items));
    }
    let names = vec![String::from("a"), String::from("b")];
    let list = List::from(names.clone());
    assert!(matches!(list.get(1), Some(ValueRef::String("b"))));
    assert!(ReflectList::get(&list, 2).is_none());
    assert_eq!(observe_list(&list), observe_list(&names));
}

#[test]
fn string_keyed_map_matches_btree_map() {
    let probes = [
        MapKey::String("a".into()),
        MapKey::String("missing".into()),
        // A key of another type never matches.
        MapKey::I32(1),
    ];
    for entries in [
        vec![],
        vec![
            (String::from("b"), 2),
            (String::from("a"), 1),
            (String::from("c"), 3),
        ],
    ] {
        let map: Map<String, i32> = entries.iter().cloned().collect();
        let builtin: std::collections::BTreeMap<String, i32> = entries.into_iter().collect();
        assert_eq!(observe_map(&map, &probes), observe_map(&builtin, &probes));
    }
}

#[test]
fn integer_keyed_map_matches_btree_map() {
    let probes = [MapKey::I64(-5), MapKey::I64(5), MapKey::I32(-5)];
    let entries = [(-5i64, String::from("x")), (9, String::from("y"))];
    let map: Map<i64, String> = entries.iter().cloned().collect();
    let builtin: std::collections::BTreeMap<i64, String> = entries.into_iter().collect();
    assert_eq!(observe_map(&map, &probes), observe_map(&builtin, &probes));
    assert!(matches!(
        ReflectMap::get(&map, &MapKey::I64(-5)),
        Some(ValueRef::String("x"))
    ));
    // `get_str` on a map that is not string-keyed finds nothing.
    assert!(map.get_str("-5").is_none());
}

#[test]
fn reflect_bounds_do_not_restrict_binary_storage() {
    #[derive(Clone, PartialEq, Debug)]
    struct BinaryOnly;
    // These compile although the element and value have no `ReflectElement`.
    let _: List<BinaryOnly> = List::default();
    let _: Map<String, BinaryOnly> = Map::from_iter([]);
}

/// The std prelude is out of scope in this module, as it is in a `#![no_std]`
/// crate: the expansions compile only if they name `Option`, `Some` and the
/// rest by absolute path.
#[no_implicit_prelude]
mod no_prelude {
    use ::core::clone::Clone;
    use ::core::cmp::PartialEq;
    use ::core::default::Default;
    use ::core::fmt::Debug;

    #[derive(Clone, PartialEq, Default, Debug, ::buffa_remote_derive::ProtoList)]
    #[buffa(remote = ::std::vec::Vec<T>, reflect)]
    pub struct List<T>(pub ::std::vec::Vec<T>);

    #[derive(Clone, PartialEq, Default, Debug, ::buffa_remote_derive::MapStorage)]
    #[buffa(remote = ::std::collections::BTreeMap<K, V>, reflect)]
    pub struct Map<K: ::core::cmp::Ord, V>(pub ::std::collections::BTreeMap<K, V>);
}

#[test]
fn expansions_do_not_rely_on_the_std_prelude() {
    let items = vec![1u32, 2];
    assert_eq!(
        observe_list(&no_prelude::List(items.clone())),
        observe_list(&items)
    );
    let builtin = std::collections::BTreeMap::from([(true, 1.5f64)]);
    let probes = [MapKey::Bool(true), MapKey::Bool(false)];
    assert_eq!(
        observe_map(&no_prelude::Map(builtin.clone()), &probes),
        observe_map(&builtin, &probes)
    );
}
