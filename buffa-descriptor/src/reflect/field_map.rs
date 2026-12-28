//! The field storage of a [`DynamicMessage`](super::DynamicMessage).

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::iter::FusedIterator;
use core::mem;

use super::value::Value;

/// The most fields kept in a `Vec`. It bounds what one write has to shift, so
/// no order of fields takes quadratic time.
const MAX_SMALL: usize = 32;

/// Field values, ordered by field number.
///
/// A `BTreeMap` allocates room for eleven entries with its first one, and most
/// messages set only a few fields. So this starts as a sorted `Vec`.
#[derive(Clone)]
pub(super) enum FieldMap {
    Small(Vec<(u32, Value)>),
    // Boxed so that `Value`, whose size the element memory limit charges, does
    // not grow.
    #[allow(clippy::box_collection)]
    Large(Box<BTreeMap<u32, Value>>),
}

fn search(entries: &[(u32, Value)], number: &u32) -> Result<usize, usize> {
    entries.binary_search_by(|(n, _)| n.cmp(number))
}

impl FieldMap {
    pub(super) const fn new() -> Self {
        Self::Small(Vec::new())
    }

    pub(super) fn len(&self) -> usize {
        match self {
            Self::Small(entries) => entries.len(),
            Self::Large(map) => map.len(),
        }
    }

    pub(super) fn get(&self, number: &u32) -> Option<&Value> {
        match self {
            Self::Small(entries) => search(entries, number).ok().map(|at| &entries[at].1),
            Self::Large(map) => map.get(number),
        }
    }

    pub(super) fn get_mut(&mut self, number: &u32) -> Option<&mut Value> {
        match self {
            Self::Small(entries) => search(entries, number).ok().map(|at| &mut entries[at].1),
            Self::Large(map) => map.get_mut(number),
        }
    }

    pub(super) fn get_or_insert_with(
        &mut self,
        number: u32,
        make: impl FnOnce() -> Value,
    ) -> &mut Value {
        if let Self::Small(entries) = self {
            if entries.len() == MAX_SMALL && search(entries, &number).is_err() {
                *self = Self::Large(Box::new(mem::take(entries).into_iter().collect()));
            }
        }
        match self {
            Self::Small(entries) => {
                let at = search(entries, &number).unwrap_or_else(|at| {
                    if entries.len() == entries.capacity() {
                        // `Vec` would start at four entries and then double.
                        entries.reserve_exact(entries.len().clamp(1, 4));
                    }
                    entries.insert(at, (number, make()));
                    at
                });
                &mut entries[at].1
            }
            Self::Large(map) => map.entry(number).or_insert_with(make),
        }
    }

    pub(super) fn insert(&mut self, number: u32, value: Value) {
        *self.get_or_insert_with(number, || Value::Bool(false)) = value;
    }

    pub(super) fn remove(&mut self, number: &u32) -> Option<Value> {
        match self {
            Self::Small(entries) => search(entries, number).ok().map(|at| entries.remove(at).1),
            Self::Large(map) => map.remove(number),
        }
    }

    pub(super) fn iter(
        &self,
    ) -> impl Clone + DoubleEndedIterator<Item = (&u32, &Value)> + FusedIterator {
        match self {
            Self::Small(entries) => Iter::Small(entries.iter().map(|(n, v)| (n, v))),
            Self::Large(map) => Iter::Large(map.iter()),
        }
    }

    pub(super) fn values_mut(&mut self) -> impl Iterator<Item = &mut Value> {
        match self {
            Self::Small(entries) => Iter::Small(entries.iter_mut().map(|(_, v)| v)),
            Self::Large(map) => Iter::Large(map.values_mut()),
        }
    }
}

impl PartialEq for FieldMap {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

#[derive(Clone)]
enum Iter<S, L> {
    Small(S),
    Large(L),
}

impl<S: Iterator, L: Iterator<Item = S::Item>> Iterator for Iter<S, L> {
    type Item = S::Item;

    fn next(&mut self) -> Option<S::Item> {
        match self {
            Self::Small(iter) => iter.next(),
            Self::Large(iter) => iter.next(),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            Self::Small(iter) => iter.size_hint(),
            Self::Large(iter) => iter.size_hint(),
        }
    }
}

impl<S: DoubleEndedIterator, L: DoubleEndedIterator<Item = S::Item>> DoubleEndedIterator
    for Iter<S, L>
{
    fn next_back(&mut self) -> Option<S::Item> {
        match self {
            Self::Small(iter) => iter.next_back(),
            Self::Large(iter) => iter.next_back(),
        }
    }
}

impl<S: FusedIterator, L: FusedIterator<Item = S::Item>> FusedIterator for Iter<S, L> {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn behaves_like_a_btree_map() {
        for numbers in [3, MAX_SMALL as u32, 100] {
            let (mut map, mut model) = (FieldMap::new(), BTreeMap::new());
            let mut state = 1u32;
            for step in 0..1000 {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let number = (state >> 8) % numbers;
                let make = || Value::I32(step);
                match state >> 30 {
                    0 => assert_eq!(map.remove(&number), model.remove(&number)),
                    1 => assert_eq!(
                        map.get_or_insert_with(number, make),
                        model.entry(number).or_insert_with(make)
                    ),
                    _ => {
                        map.insert(number, make());
                        model.insert(number, make());
                    }
                }
                assert_eq!(map.len(), model.len());
                assert_eq!(map.get(&number), model.get(&number));
                assert_eq!(map.get_mut(&number), model.get_mut(&number));
                assert!(map.iter().eq(model.iter()));
                assert!(map.iter().rev().eq(model.iter().rev()));
                assert!(map.values_mut().eq(model.values_mut()));
            }
            assert_eq!(matches!(map, FieldMap::Large(_)), numbers == 100);
            assert!(map == FieldMap::Large(Box::new(model)));
        }
    }

    #[test]
    fn one_field_takes_one_slot() {
        let mut map = FieldMap::new();
        map.insert(1, Value::I32(1));
        assert!(matches!(&map, FieldMap::Small(entries) if entries.capacity() == 1));
        assert_eq!(
            mem::size_of_val(&map),
            mem::size_of::<BTreeMap<u32, Value>>()
        );
    }
}
