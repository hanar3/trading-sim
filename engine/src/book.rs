//! Price-time priority matching. Linked FIFO storage owns allocation, queue links,
//! and slot reuse; the book owns prices, crossing rules, fills, and order IDs.
use crate::{
    indexed_queue::{Handle, LinkedQueues, Queue},
    messages::trading::Side,
};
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

#[derive(Debug)]
pub struct OrderBook {
    orders: LinkedQueues<Order>,
    by_id: HashMap<u64, Handle>,
    bids: BTreeMap<u64, Queue<Order>>,
    asks: BTreeMap<u64, Queue<Order>>,
    next_id: u64,
    trades: Vec<Trade>,
}
impl Default for OrderBook {
    fn default() -> Self {
        Self::new()
    }
}
impl OrderBook {
    pub fn new() -> Self {
        Self {
            orders: LinkedQueues::default(),
            by_id: HashMap::new(),
            bids: BTreeMap::new(),
            asks: BTreeMap::new(),
            next_id: 1,
            trades: Vec::with_capacity(32),
        }
    }
    fn append(&mut self, id: u64, side: Side, price: u64, quantity: u64) {
        let levels = if side == Side::Buy {
            &mut self.bids
        } else {
            &mut self.asks
        };
        let queue = levels.entry(price).or_default();
        let handle = self.orders.push_back(
            queue,
            Order {
                id,
                side,
                price,
                quantity,
            },
        );
        self.by_id.insert(id, handle);
    }
    fn remove_resting(&mut self, handle: Handle, order: Order) {
        let levels = if order.side == Side::Buy {
            &mut self.bids
        } else {
            &mut self.asks
        };
        let queue = levels.get_mut(&order.price).expect("missing price level");
        self.orders
            .remove(queue, handle)
            .expect("missing resting order");
        if queue.is_empty() {
            levels.remove(&order.price);
        }
        self.by_id.remove(&order.id);
    }
    pub fn cancel_order(&mut self, id: u64) -> Result<(), &'static str> {
        let handle = *self.by_id.get(&id).ok_or("Order not found")?;
        let order = *self.orders.get(handle).expect("missing indexed order");
        self.remove_resting(handle, order);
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
            let Some((&maker_price, queue)) = best else {
                break;
            };
            if (side == Side::Buy && price < maker_price)
                || (side == Side::Sell && price > maker_price)
            {
                break;
            }
            let (handle, maker) = self.orders.front(queue).expect("empty price level");
            let maker = *maker;
            let filled = remaining.min(maker.quantity);
            self.trades.push(Trade {
                maker_order_id: maker.id,
                taker_order_id: id,
                price: maker.price,
                quantity: filled,
            });
            remaining -= filled;
            if filled == maker.quantity {
                self.remove_resting(handle, maker);
            } else {
                self.orders.get_mut(handle).expect("missing maker").quantity -= filled;
            }
        }
        // Only unfilled quantity becomes a resting order.
        if remaining > 0 {
            self.append(id, side, price, remaining);
        }
        Ok((id, &self.trades))
    }
    pub fn order(&self, id: u64) -> Option<Order> {
        self.by_id
            .get(&id)
            .map(|&handle| *self.orders.get(handle).expect("missing indexed order"))
    }
    pub fn best_bid(&self) -> Option<u64> {
        self.bids.last_key_value().map(|(&price, _)| price)
    }
    pub fn best_ask(&self) -> Option<u64> {
        self.asks.first_key_value().map(|(&price, _)| price)
    }
    pub fn active_orders(&self) -> impl Iterator<Item = Order> + '_ {
        self.by_id
            .values()
            .map(|&handle| *self.orders.get(handle).expect("missing indexed order"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exhaustion_rejects_without_consuming_or_mutating_orders() {
        let mut book = OrderBook::new();
        book.next_id = i64::MAX as u64;
        assert_eq!(
            book.add_limit_order(Side::Buy, 100, 1).unwrap().0,
            i64::MAX as u64
        );
        let before: Vec<_> = book.active_orders().collect();
        assert!(book.add_limit_order(Side::Buy, 100, 1).is_err());
        assert_eq!(book.active_orders().collect::<Vec<_>>(), before);
        assert_eq!(book.best_bid(), Some(100));
    }
}
