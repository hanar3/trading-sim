//! Internal reusable-slot storage. Indices belong to one arena, are not versioned,
//! and must not be retained after removal. They are never exposed to API clients.
use std::{mem, num::NonZeroUsize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub(crate) struct Index(NonZeroUsize);
impl Index {
    fn new(offset: usize) -> Self {
        Self(NonZeroUsize::new(offset.checked_add(1).expect("arena capacity exhausted")).unwrap())
    }
    fn offset(self) -> usize {
        self.0.get() - 1
    }
}
#[derive(Debug)]
enum Slot<T> {
    Occupied(T),
    Vacant { next_free: Option<Index> },
}
#[derive(Debug)]
pub(crate) struct Arena<T> {
    slots: Vec<Slot<T>>,
    free_head: Option<Index>,
}
impl<T> Default for Arena<T> {
    fn default() -> Self {
        Self {
            slots: Vec::new(),
            free_head: None,
        }
    }
}
impl<T> Arena<T> {
    #[inline]
    pub(crate) fn insert(&mut self, value: T) -> Index {
        if let Some(index) = self.free_head {
            let Slot::Vacant { next_free } = self.slots[index.offset()] else {
                panic!("occupied free-list head")
            };
            self.free_head = next_free;
            self.slots[index.offset()] = Slot::Occupied(value);
            index
        } else {
            let index = Index::new(self.slots.len());
            self.slots.push(Slot::Occupied(value));
            index
        }
    }
    #[inline]
    pub(crate) fn get(&self, index: Index) -> Option<&T> {
        match self.slots.get(index.offset())? {
            Slot::Occupied(value) => Some(value),
            Slot::Vacant { .. } => None,
        }
    }
    #[inline]
    pub(crate) fn get_mut(&mut self, index: Index) -> Option<&mut T> {
        match self.slots.get_mut(index.offset())? {
            Slot::Occupied(value) => Some(value),
            Slot::Vacant { .. } => None,
        }
    }
    pub(crate) fn remove(&mut self, index: Index) -> Option<T> {
        self.get(index)?;
        let slot = mem::replace(
            &mut self.slots[index.offset()],
            Slot::Vacant {
                next_free: self.free_head,
            },
        );
        self.free_head = Some(index);
        let Slot::Occupied(value) = slot else {
            unreachable!()
        };
        Some(value)
    }
    #[cfg(test)]
    pub(crate) fn iter(&self) -> impl Iterator<Item = (Index, &T)> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(offset, slot)| match slot {
                Slot::Occupied(value) => Some((Index::new(offset), value)),
                Slot::Vacant { .. } => None,
            })
    }
    #[cfg(test)]
    pub(crate) fn storage(&self) -> (usize, usize) {
        (self.slots.len(), self.slots.capacity())
    }
    #[cfg(test)]
    pub(crate) fn validate(&self) {
        let mut free = self.free_head;
        let mut seen = std::collections::HashSet::new();
        while let Some(index) = free {
            assert!(seen.insert(index), "free-list cycle");
            let Some(Slot::Vacant { next_free }) = self.slots.get(index.offset()) else {
                panic!("invalid free slot")
            };
            free = *next_free;
        }
        assert_eq!(
            seen.len() + self.iter().count(),
            self.slots.len(),
            "unreachable slot"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    #[test]
    fn insert_mutate_remove_and_reuse_preserve_other_values() {
        let mut arena = Arena::default();
        let a = arena.insert(String::from("Ana"));
        let b = arena.insert(String::from("Bruno"));
        arena.get_mut(a).unwrap().push('!');
        assert_eq!(arena.remove(b).as_deref(), Some("Bruno"));
        assert!(arena.get(b).is_none());
        assert!(arena.remove(b).is_none());
        let c = arena.insert(String::from("Carla"));
        assert_eq!(c, b); // Explicitly unversioned slot reuse.
        assert_eq!(arena.get(a).map(String::as_str), Some("Ana!"));
        assert_eq!(arena.get(c).map(String::as_str), Some("Carla"));
        assert_eq!(arena.storage().0, 2);
        arena.validate();
    }
    #[test]
    fn fragmented_free_list_is_exhausted_before_growing() {
        let mut arena = Arena::default();
        let keys: Vec<_> = (0..256).map(|i| arena.insert(i)).collect();
        for &key in keys.iter().step_by(2) {
            arena.remove(key).unwrap();
        }
        let before = arena.storage();
        for value in 0..128 {
            arena.insert(1000 + value);
            arena.validate();
        }
        assert_eq!(arena.storage(), before);
        arena.insert(9999);
        assert_eq!(arena.storage().0, 257);
        for (i, &key) in keys.iter().enumerate().filter(|(i, _)| i % 2 == 1) {
            assert_eq!(arena.get(key), Some(&i));
        }
        arena.validate();
    }
    #[test]
    fn repeated_reuse_never_grows_with_historical_insertions() {
        let mut arena = Arena::default();
        for value in 0..10000 {
            let key = arena.insert(value);
            assert_eq!(arena.remove(key), Some(value));
        }
        assert_eq!(arena.storage().0, 1);
        arena.validate();
    }
    #[test]
    fn removed_and_remaining_values_are_each_dropped_exactly_once() {
        struct Value(Rc<Cell<usize>>);
        impl Drop for Value {
            fn drop(&mut self) {
                self.0.set(self.0.get() + 1);
            }
        }
        let count = Rc::new(Cell::new(0));
        {
            let mut arena = Arena::default();
            let a = arena.insert(Value(count.clone()));
            arena.insert(Value(count.clone()));
            let removed = arena.remove(a).unwrap();
            assert_eq!(count.get(), 0);
            drop(removed);
            assert_eq!(count.get(), 1);
            assert!(arena.remove(a).is_none());
            arena.insert(Value(count.clone()));
        }
        assert_eq!(count.get(), 3);
    }
}
