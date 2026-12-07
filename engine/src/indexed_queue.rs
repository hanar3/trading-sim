//! Multiple FIFO queues sharing one reusable arena. Queue descriptors contain no
//! public links. Descriptors and handles must stay with their originating storage;
//! handles expire on removal, and a descriptor must be drained before discarding.
use crate::arena::{Arena, Index};
use std::marker::PhantomData;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub(crate) struct Handle(Index);
#[derive(Debug)]
pub(crate) struct Queue<T> {
    id: u64,
    head: Option<Index>,
    tail: Option<Index>,
    marker: PhantomData<fn() -> T>,
}
impl<T> Default for Queue<T> {
    fn default() -> Self {
        Self {
            id: 0,
            head: None,
            tail: None,
            marker: PhantomData,
        }
    }
}
impl<T> Queue<T> {
    pub(crate) fn is_empty(&self) -> bool {
        self.head.is_none()
    }
}
#[derive(Debug)]
struct Node<T> {
    value: T,
    owner: u64,
    prev: Option<Index>,
    next: Option<Index>,
}
#[derive(Debug)]
pub(crate) struct LinkedQueues<T> {
    arena: Arena<Node<T>>,
    next_queue_id: u64,
}
impl<T> Default for LinkedQueues<T> {
    fn default() -> Self {
        Self {
            arena: Arena::default(),
            next_queue_id: 0,
        }
    }
}
impl<T> LinkedQueues<T> {
    #[inline]
    pub(crate) fn push_back(&mut self, queue: &mut Queue<T>, value: T) -> Handle {
        if queue.id == 0 {
            self.next_queue_id = self
                .next_queue_id
                .checked_add(1)
                .expect("queue identity exhausted");
            queue.id = self.next_queue_id;
        }
        let index = self.arena.insert(Node {
            value,
            owner: queue.id,
            prev: queue.tail,
            next: None,
        });
        if let Some(tail) = queue.tail {
            self.arena.get_mut(tail).expect("missing tail").next = Some(index);
        } else {
            queue.head = Some(index);
        }
        queue.tail = Some(index);
        Handle(index)
    }
    #[inline]
    pub(crate) fn front(&self, queue: &Queue<T>) -> Option<(Handle, &T)> {
        let index = queue.head?;
        let node = self.arena.get(index)?;
        debug_assert_eq!(node.owner, queue.id);
        Some((Handle(index), &node.value))
    }
    #[inline]
    pub(crate) fn get(&self, handle: Handle) -> Option<&T> {
        self.arena.get(handle.0).map(|node| &node.value)
    }
    #[inline]
    pub(crate) fn get_mut(&mut self, handle: Handle) -> Option<&mut T> {
        self.arena.get_mut(handle.0).map(|node| &mut node.value)
    }
    pub(crate) fn remove(&mut self, queue: &mut Queue<T>, handle: Handle) -> Option<T> {
        let node = self.arena.get(handle.0)?;
        if node.owner != queue.id {
            return None;
        }
        let (prev, next) = (node.prev, node.next);
        if let Some(prev) = prev {
            self.arena.get_mut(prev).expect("missing predecessor").next = next;
        } else {
            debug_assert_eq!(queue.head, Some(handle.0));
            queue.head = next;
        }
        if let Some(next) = next {
            self.arena.get_mut(next).expect("missing successor").prev = prev;
        } else {
            debug_assert_eq!(queue.tail, Some(handle.0));
            queue.tail = prev;
        }
        Some(
            self.arena
                .remove(handle.0)
                .expect("missing live node")
                .value,
        )
    }
    #[cfg(test)]
    fn validate(&self, queues: &[&Queue<T>]) {
        use std::collections::HashSet;
        self.arena.validate();
        let mut seen = HashSet::new();
        for queue in queues {
            assert_eq!(queue.head.is_none(), queue.tail.is_none());
            let mut previous = None;
            let mut current = queue.head;
            while let Some(index) = current {
                assert!(seen.insert(index), "cycle or shared node");
                let node = self.arena.get(index).expect("linked vacant slot");
                assert_eq!(node.owner, queue.id);
                assert_eq!(node.prev, previous);
                previous = Some(index);
                current = node.next;
            }
            assert_eq!(previous, queue.tail);
        }
        assert_eq!(
            seen.len(),
            self.arena.iter().count(),
            "unreachable live node"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn drain<T>(storage: &mut LinkedQueues<T>, queue: &mut Queue<T>) -> Vec<T> {
        let mut values = Vec::new();
        while let Some((handle, _)) = storage.front(queue) {
            values.push(storage.remove(queue, handle).unwrap());
        }
        values
    }
    #[test]
    fn empty_single_append_mutate_remove_and_refill() {
        let mut storage = LinkedQueues::default();
        let mut queue = Queue::default();
        assert!(queue.is_empty());
        assert!(storage.front(&queue).is_none());
        let handle = storage.push_back(&mut queue, String::from("Ana"));
        storage.get_mut(handle).unwrap().push('!');
        assert_eq!(storage.front(&queue).unwrap().1, "Ana!");
        assert_eq!(storage.remove(&mut queue, handle).as_deref(), Some("Ana!"));
        assert!(storage.get(handle).is_none());
        assert!(storage.remove(&mut queue, handle).is_none());
        assert!(queue.is_empty());
        storage.validate(&[&queue]);
        storage.push_back(&mut queue, String::from("Bruno"));
        assert_eq!(drain(&mut storage, &mut queue), vec!["Bruno"]);
        storage.validate(&[&queue]);
    }
    #[test]
    fn every_removal_order_preserves_survivors_and_refill_fifo() {
        for a in 0..4 {
            for b in 0..4 {
                for c in 0..4 {
                    for d in 0..4 {
                        let mut permutation = [a, b, c, d];
                        permutation.sort_unstable();
                        if permutation != [0, 1, 2, 3] {
                            continue;
                        }
                        let mut storage = LinkedQueues::default();
                        let mut queue = Queue::default();
                        let handles: Vec<_> =
                            (0..4).map(|v| storage.push_back(&mut queue, v)).collect();
                        let mut expected = vec![0, 1, 2, 3];
                        for removed in [a, b, c, d] {
                            assert_eq!(storage.remove(&mut queue, handles[removed]), Some(removed));
                            expected.retain(|&v| v != removed);
                            assert_eq!(
                                storage.front(&queue).map(|(_, v)| *v),
                                expected.first().copied()
                            );
                            storage.validate(&[&queue]);
                        }
                        for value in 10..14 {
                            storage.push_back(&mut queue, value);
                        }
                        assert_eq!(drain(&mut storage, &mut queue), vec![10, 11, 12, 13]);
                        storage.validate(&[&queue]);
                    }
                }
            }
        }
    }
    #[test]
    fn removal_at_each_position_preserves_survivors_before_new_tail() {
        for position in 0..5 {
            let mut storage = LinkedQueues::default();
            let mut queue = Queue::default();
            let handles: Vec<_> = (0..5).map(|v| storage.push_back(&mut queue, v)).collect();
            assert_eq!(
                storage.remove(&mut queue, handles[position]),
                Some(position)
            );
            storage.push_back(&mut queue, 5);
            storage.validate(&[&queue]);
            let expected: Vec<_> = (0..5).filter(|&v| v != position).chain([5]).collect();
            assert_eq!(drain(&mut storage, &mut queue), expected);
            storage.validate(&[&queue]);
        }
    }
    #[test]
    fn queues_are_isolated_and_can_reuse_each_others_vacant_storage() {
        let mut storage = LinkedQueues::default();
        let mut a = Queue::default();
        let mut b = Queue::default();
        let first = storage.push_back(&mut a, 1);
        let second = storage.push_back(&mut a, 2);
        let third = storage.push_back(&mut b, 3);
        assert_eq!(storage.remove(&mut b, first), None);
        assert_eq!(storage.remove(&mut a, third), None);
        assert_eq!(storage.remove(&mut a, second), Some(2));
        storage.push_back(&mut b, 4);
        storage.validate(&[&a, &b]);
        assert_eq!(drain(&mut storage, &mut a), vec![1]);
        assert_eq!(drain(&mut storage, &mut b), vec![3, 4]);
        storage.validate(&[&a, &b]);
    }
    #[test]
    fn fragmented_reuse_then_growth_preserves_fifo_and_other_queue() {
        let mut storage = LinkedQueues::default();
        let mut a = Queue::default();
        let mut b = Queue::default();
        let anchor = storage.push_back(&mut b, 9999);
        let handles: Vec<_> = (0..256).map(|v| storage.push_back(&mut a, v)).collect();
        for &handle in handles.iter().step_by(2) {
            storage.remove(&mut a, handle).unwrap();
        }
        for value in 1000..1128 {
            storage.push_back(&mut a, value);
        }
        for value in 1128..1400 {
            storage.push_back(&mut a, value);
        }
        let expected: Vec<_> = (0..256).filter(|v| v % 2 == 1).chain(1000..1400).collect();
        storage.validate(&[&a, &b]);
        assert_eq!(drain(&mut storage, &mut a), expected);
        assert_eq!(storage.get(anchor), Some(&9999));
        assert_eq!(drain(&mut storage, &mut b), vec![9999]);
        storage.validate(&[&a, &b]);
    }
    #[test]
    fn deterministic_queue_churn_matches_independent_vectors() {
        let mut storage = LinkedQueues::default();
        let mut queues: [Queue<usize>; 3] = std::array::from_fn(|_| Queue::default());
        let mut models: [Vec<(Handle, usize)>; 3] = std::array::from_fn(|_| Vec::new());
        let mut random = 17u64;
        let mut next = || {
            random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
            random >> 32
        };
        for value in 0..10000 {
            let q = next() as usize % 3;
            if next() % 3 == 0 && !models[q].is_empty() {
                let at = next() as usize % models[q].len();
                let (handle, expected) = models[q].remove(at);
                assert_eq!(storage.remove(&mut queues[q], handle), Some(expected));
            } else {
                let handle = storage.push_back(&mut queues[q], value);
                models[q].push((handle, value));
            }
            for i in 0..3 {
                assert_eq!(
                    storage.front(&queues[i]).map(|(_, v)| *v),
                    models[i].first().map(|(_, v)| *v)
                );
            }
            storage.validate(&[&queues[0], &queues[1], &queues[2]]);
        }
        for i in 0..3 {
            assert_eq!(
                drain(&mut storage, &mut queues[i]),
                models[i].iter().map(|(_, v)| *v).collect::<Vec<_>>()
            );
        }
        storage.validate(&[&queues[0], &queues[1], &queues[2]]);
    }
}
