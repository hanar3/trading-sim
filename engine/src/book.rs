//! Price-time priority book with eager cancellation and reusable indexed slots.
//! Slot indices are private; callers always resolve monotonically assigned IDs.
//! Vacant slots embed the free-list link, so releasing a slot needs no new allocation.
use crate::messages::trading::Side;
use std::collections::{BTreeMap, HashMap};

/// A copy of a currently resting order; it contains no arena handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Order {
    pub id: u64,
    pub side: Side,
    pub price: u64,
    pub quantity: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trade {
    pub taker_order_id: u64,
    pub maker_order_id: u64,
    pub quantity: u64,
    pub price: u64,
}

type Index = usize;
#[derive(Clone, Copy, Debug)]
struct Node {
    id: u64,
    side: Side,
    price: u64,
    quantity: u64,
    prev: Option<Index>,
    next: Option<Index>,
}
#[derive(Debug)]
enum Slot {
    Occupied(Node),
    Vacant { next_free: Option<Index> },
}
#[derive(Default, Debug)]
struct Level {
    head: Option<Index>,
    tail: Option<Index>,
}

#[derive(Debug)]
pub struct OrderBook {
    slots: Vec<Slot>,
    free_head: Option<Index>,
    by_id: HashMap<u64, Index>,
    bids: BTreeMap<u64, Level>,
    asks: BTreeMap<u64, Level>,
    next_id: u64,
    trades: Vec<Trade>,
}
#[derive(Debug, PartialEq, Eq)]
pub struct StorageStats {
    pub slots: usize,
    pub capacity: usize,
    pub active_orders: usize,
    pub free_slots: usize,
}
impl Default for OrderBook {
    fn default() -> Self {
        Self::new()
    }
}
impl OrderBook {
    pub fn new() -> Self {
        Self {
            slots: Vec::new(),
            free_head: None,
            by_id: HashMap::new(),
            bids: BTreeMap::new(),
            asks: BTreeMap::new(),
            next_id: 1,
            trades: Vec::with_capacity(32),
        }
    }
    fn node(&self, index: Index) -> &Node {
        match &self.slots[index] {
            Slot::Occupied(node) => node,
            Slot::Vacant { .. } => panic!("internal link references a free slot"),
        }
    }
    fn node_mut(&mut self, index: Index) -> &mut Node {
        match &mut self.slots[index] {
            Slot::Occupied(node) => node,
            Slot::Vacant { .. } => panic!("internal link references a free slot"),
        }
    }
    fn allocate(&mut self, node: Node) -> Index {
        if let Some(index) = self.free_head {
            let Slot::Vacant { next_free } = self.slots[index] else {
                panic!("occupied free-list head")
            };
            self.free_head = next_free;
            self.slots[index] = Slot::Occupied(node);
            index
        } else {
            let index = self.slots.len();
            self.slots.push(Slot::Occupied(node));
            index
        }
    }
    fn append(&mut self, id: u64, side: Side, price: u64, quantity: u64) {
        let levels = if side == Side::Buy {
            &self.bids
        } else {
            &self.asks
        };
        let prev = levels.get(&price).and_then(|level| level.tail);
        let index = self.allocate(Node {
            id,
            side,
            price,
            quantity,
            prev,
            next: None,
        });
        if let Some(prev) = prev {
            self.node_mut(prev).next = Some(index);
        }
        let levels = if side == Side::Buy {
            &mut self.bids
        } else {
            &mut self.asks
        };
        let level = levels.entry(price).or_default();
        if level.head.is_none() {
            level.head = Some(index);
        }
        level.tail = Some(index);
        self.by_id.insert(id, index);
    }
    /// Caller has copied the live node. Repair every link/index before slot reuse.
    fn unlink(&mut self, index: Index, node: Node) {
        if let Some(prev) = node.prev {
            self.node_mut(prev).next = node.next;
        }
        if let Some(next) = node.next {
            self.node_mut(next).prev = node.prev;
        }
        let levels = if node.side == Side::Buy {
            &mut self.bids
        } else {
            &mut self.asks
        };
        let level = levels
            .get_mut(&node.price)
            .expect("missing live price level");
        if node.prev.is_none() {
            level.head = node.next;
        }
        if node.next.is_none() {
            level.tail = node.prev;
        }
        if level.head.is_none() {
            levels.remove(&node.price);
        }
        self.by_id.remove(&node.id);
        self.slots[index] = Slot::Vacant {
            next_free: self.free_head,
        };
        self.free_head = Some(index);
    }
    pub fn cancel_order(&mut self, id: u64) -> Result<(), &'static str> {
        let index = *self.by_id.get(&id).ok_or("Order not found")?;
        let node = *self.node(index);
        self.unlink(index, node);
        Ok(())
    }
    pub fn add_limit_order(
        &mut self,
        side: Side,
        price: u64,
        quantity: u64,
    ) -> Result<(u64, &Vec<Trade>), &'static str> {
        if side == Side::Unspecified {
            return Err("side must be buy or sell");
        }
        if price == 0 || quantity == 0 || price > i64::MAX as u64 || quantity > i64::MAX as u64 {
            return Err("price and quantity must be positive signed 64-bit integers");
        }
        if self.next_id > i64::MAX as u64 {
            return Err("order ID range exhausted");
        }
        let id = self.next_id;
        self.next_id += 1;
        let mut remaining = quantity;
        self.trades.clear();
        while remaining > 0 {
            let best = if side == Side::Buy {
                self.asks.first_key_value()
            } else {
                self.bids.last_key_value()
            };
            let Some((&maker_price, level)) = best else {
                break;
            };
            if (side == Side::Buy && price < maker_price)
                || (side == Side::Sell && price > maker_price)
            {
                break;
            }
            let index = level.head.expect("empty price level");
            let maker = *self.node(index);
            let filled = remaining.min(maker.quantity);
            self.trades.push(Trade {
                maker_order_id: maker.id,
                taker_order_id: id,
                price: maker.price,
                quantity: filled,
            });
            remaining -= filled;
            if filled == maker.quantity {
                self.unlink(index, maker);
            } else {
                self.node_mut(index).quantity -= filled;
            }
        }
        // Fully executed takers never consume a slot. Residuals append by links,
        // independent of the numerical position of a reused slot.
        if remaining > 0 {
            self.append(id, side, price, remaining);
        }
        Ok((id, &self.trades))
    }
    /// Current order state, resolved by ID rather than a reusable slot handle.
    pub fn order(&self, id: u64) -> Option<Order> {
        self.by_id.get(&id).map(|&index| self.snapshot(index))
    }
    pub fn best_bid(&self) -> Option<u64> {
        self.bids.last_key_value().map(|(&price, _)| price)
    }
    pub fn best_ask(&self) -> Option<u64> {
        self.asks.first_key_value().map(|(&price, _)| price)
    }
    fn snapshot(&self, index: Index) -> Order {
        let node = self.node(index);
        Order {
            id: node.id,
            side: node.side,
            price: node.price,
            quantity: node.quantity,
        }
    }
    pub fn active_orders(&self) -> impl Iterator<Item = Order> + '_ {
        self.by_id.values().map(|&index| self.snapshot(index))
    }
    pub fn storage_stats(&self) -> StorageStats {
        StorageStats {
            slots: self.slots.len(),
            capacity: self.slots.capacity(),
            active_orders: self.by_id.len(),
            free_slots: self.slots.len() - self.by_id.len(),
        }
    }
    /// Expensive diagnostic for tests; never called on the matching hot path.
    pub fn validate(&self) -> Result<(), &'static str> {
        let mut seen = vec![false; self.slots.len()];
        let mut live = 0;
        for (side, levels) in [(Side::Buy, &self.bids), (Side::Sell, &self.asks)] {
            for (&price, level) in levels {
                if level.head.is_none() || level.tail.is_none() {
                    return Err("empty level retained");
                }
                let mut previous = None;
                let mut current = level.head;
                while let Some(index) = current {
                    if index >= seen.len() || seen[index] {
                        return Err("invalid link or cycle");
                    }
                    seen[index] = true;
                    let Slot::Occupied(node) = &self.slots[index] else {
                        return Err("linked vacant slot");
                    };
                    if node.prev != previous
                        || node.side != side
                        || node.price != price
                        || node.quantity == 0
                        || self.by_id.get(&node.id) != Some(&index)
                    {
                        return Err("node/index/level mismatch");
                    }
                    live += 1;
                    previous = Some(index);
                    current = node.next;
                }
                if previous != level.tail {
                    return Err("incorrect tail");
                }
            }
        }
        if live != self.by_id.len() {
            return Err("unlinked live order");
        }
        let mut free = self.free_head;
        while let Some(index) = free {
            if index >= seen.len() || seen[index] {
                return Err("invalid free list or cycle");
            }
            seen[index] = true;
            let Slot::Vacant { next_free } = self.slots[index] else {
                return Err("occupied free slot");
            };
            free = next_free;
        }
        if seen.iter().any(|seen| !seen) {
            return Err("unreachable slot");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exhaustion_rejects_without_consuming_or_mutating_slots() {
        let mut book = OrderBook::new();
        book.next_id = i64::MAX as u64;
        let (id, _) = book.add_limit_order(Side::Buy, 100, 1).unwrap();
        assert_eq!(id, i64::MAX as u64);
        let before = book.storage_stats();
        assert!(book.add_limit_order(Side::Buy, 100, 1).is_err());
        assert_eq!(book.storage_stats(), before);
        book.validate().unwrap();
    }
}
