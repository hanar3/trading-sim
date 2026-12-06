use engine::{
    book::{OrderBook, Trade},
    messages::trading::Side,
};

type Fill = (u64, u64, u64, u64);
fn fills(trades: &[Trade]) -> Vec<Fill> {
    trades
        .iter()
        .map(|t| (t.maker_order_id, t.taker_order_id, t.price, t.quantity))
        .collect()
}
fn state(book: &OrderBook) -> Vec<(u64, i32, u64, u64)> {
    let mut orders: Vec<_> = book
        .active_orders()
        .map(|o| (o.id, o.side as i32, o.price, o.quantity))
        .collect();
    orders.sort_unstable();
    orders
}

#[test]
fn every_cancel_position_and_reused_tail_preserves_fifo_on_both_sides() {
    for side in [Side::Buy, Side::Sell] {
        for position in 0..3 {
            let mut book = OrderBook::new();
            let ids: Vec<_> = (0..3)
                .map(|_| book.add_limit_order(side, 100, 5).unwrap().0)
                .collect();
            let cancelled = ids[position];
            book.cancel_order(cancelled).unwrap();
            book.validate().unwrap();
            let (replacement, _) = book.add_limit_order(side, 100, 5).unwrap();
            assert_eq!(book.storage_stats().slots, 3);
            assert!(book.cancel_order(cancelled).is_err()); // Old ID cannot access reused storage.
            let opposite = if side == Side::Buy {
                Side::Sell
            } else {
                Side::Buy
            };
            let (_, trades) = book.add_limit_order(opposite, 100, 15).unwrap();
            let expected: Vec<_> = ids
                .into_iter()
                .filter(|id| *id != cancelled)
                .chain([replacement])
                .collect();
            assert_eq!(
                trades.iter().map(|t| t.maker_order_id).collect::<Vec<_>>(),
                expected
            );
            assert_eq!(book.storage_stats().active_orders, 0);
            assert_eq!(book.storage_stats().free_slots, 3);
            book.validate().unwrap();
        }
    }
}

#[test]
fn churn_reuses_one_slot_across_prices_and_sides_without_growing_history() {
    let mut book = OrderBook::new();
    for i in 0..10_000 {
        let side = if i % 2 == 0 { Side::Buy } else { Side::Sell };
        let (id, _) = book.add_limit_order(side, 100 + i, 3).unwrap();
        book.cancel_order(id).unwrap();
        book.validate().unwrap();
    }
    assert_eq!(book.storage_stats().slots, 1);
    assert_eq!(book.storage_stats().free_slots, 1);
    assert_eq!(book.storage_stats().active_orders, 0);
}

#[test]
fn partial_fill_keeps_fifo_and_filled_slots_are_reused() {
    let mut book = OrderBook::new();
    let (first, _) = book.add_limit_order(Side::Sell, 100, 10).unwrap();
    let (second, _) = book.add_limit_order(Side::Sell, 100, 5).unwrap();
    let (_, trades) = book.add_limit_order(Side::Buy, 101, 4).unwrap();
    assert_eq!(fills(trades), vec![(first, 3, 100, 4)]);
    // An immediately filled taker does not allocate an arena slot.
    assert_eq!(book.storage_stats().slots, 2);
    let (_, trades) = book.add_limit_order(Side::Buy, 101, 8).unwrap();
    assert_eq!(fills(trades), vec![(first, 4, 100, 6), (second, 4, 100, 2)]);
    let (third, _) = book.add_limit_order(Side::Sell, 100, 2).unwrap();
    assert_eq!(book.storage_stats().slots, 2);
    let (_, trades) = book.add_limit_order(Side::Buy, 101, 8).unwrap();
    assert_eq!(
        trades
            .iter()
            .map(|t| (t.maker_order_id, t.quantity))
            .collect::<Vec<_>>(),
        vec![(second, 3), (third, 2)]
    );
    assert_eq!(state(&book), vec![(6, Side::Buy as i32, 101, 3)]);
    book.validate().unwrap();
}

#[test]
fn invalid_orders_leave_ids_and_storage_unchanged() {
    let mut book = OrderBook::new();
    for (side, price, quantity) in [
        (Side::Unspecified, 100, 1),
        (Side::Buy, 0, 1),
        (Side::Sell, 100, 0),
        (Side::Buy, u64::MAX, 1),
        (Side::Sell, 100, u64::MAX),
    ] {
        assert!(book.add_limit_order(side, price, quantity).is_err());
        assert_eq!(book.storage_stats().slots, 0);
    }
    assert_eq!(book.add_limit_order(Side::Buy, 100, 1).unwrap().0, 1);
    book.validate().unwrap();
}

#[test]
fn mixed_commands_agree_with_independent_vector_model() {
    #[derive(Clone)]
    struct Resting {
        id: u64,
        side: Side,
        price: u64,
        quantity: u64,
    }
    for seed in 1u64..=16 {
        let mut random = seed;
        let mut next = || {
            random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
            random >> 32
        };
        let mut arena = OrderBook::new();
        let mut model: Vec<Resting> = Vec::new();
        let mut next_id = 1;
        for _ in 0..1000 {
            if next() % 3 == 0 && !model.is_empty() {
                let index = next() as usize % model.len();
                let id = model.remove(index).id;
                arena.cancel_order(id).unwrap();
                assert!(arena.cancel_order(id).is_err());
            } else {
                let side = if next() % 2 == 0 {
                    Side::Buy
                } else {
                    Side::Sell
                };
                let price = 90 + next() % 21;
                let quantity = 1 + next() % 20;
                let mut remaining = quantity;
                let mut expected = Vec::new();
                while remaining > 0 {
                    let best = model
                        .iter()
                        .enumerate()
                        .filter(|(_, o)| {
                            o.side != side
                                && if side == Side::Buy {
                                    o.price <= price
                                } else {
                                    o.price >= price
                                }
                        })
                        .min_by_key(|(_, o)| {
                            (
                                if side == Side::Buy {
                                    o.price
                                } else {
                                    u64::MAX - o.price
                                },
                                o.id,
                            )
                        })
                        .map(|(i, _)| i);
                    let Some(index) = best else { break };
                    let maker = &mut model[index];
                    let filled = remaining.min(maker.quantity);
                    expected.push((maker.id, next_id, maker.price, filled));
                    remaining -= filled;
                    maker.quantity -= filled;
                    if maker.quantity == 0 {
                        model.remove(index);
                    }
                }
                let (id, trades) = arena.add_limit_order(side, price, quantity).unwrap();
                assert_eq!(id, next_id);
                assert_eq!(fills(trades), expected);
                if remaining > 0 {
                    model.push(Resting {
                        id,
                        side,
                        price,
                        quantity: remaining,
                    });
                }
                next_id += 1;
            }
            arena.validate().unwrap();
            let mut expected: Vec<_> = model
                .iter()
                .map(|o| (o.id, o.side as i32, o.price, o.quantity))
                .collect();
            expected.sort_unstable();
            assert_eq!(state(&arena), expected);
        }
    }
}

#[test]
fn vector_growth_and_fragmented_reuse_preserve_link_order() {
    let mut book = OrderBook::new();
    let mut expected = Vec::new();
    for _ in 0..256 {
        expected.push(book.add_limit_order(Side::Sell, 100, 1).unwrap().0);
    }
    let slots = book.storage_stats().slots;
    let capacity = book.storage_stats().capacity;
    for &id in expected.iter().step_by(2) {
        book.cancel_order(id).unwrap();
    }
    book.validate().unwrap();
    expected.retain(|id| id % 2 == 0);
    for _ in 0..128 {
        expected.push(book.add_limit_order(Side::Sell, 100, 1).unwrap().0);
        book.validate().unwrap();
    }
    assert_eq!(book.storage_stats().slots, slots);
    assert_eq!(book.storage_stats().capacity, capacity);
    let (_, trades) = book.add_limit_order(Side::Buy, 100, 256).unwrap();
    assert_eq!(
        trades.iter().map(|t| t.maker_order_id).collect::<Vec<_>>(),
        expected
    );
    book.validate().unwrap();
}

#[test]
fn empty_book_queries_and_absent_cancellation_leave_storage_unchanged() {
    let mut book = OrderBook::new();
    assert_eq!(book.best_bid(), None);
    assert_eq!(book.best_ask(), None);
    assert!(book.order(1).is_none());
    let before = book.storage_stats();
    assert!(book.cancel_order(1).is_err());
    assert_eq!(book.storage_stats(), before);
    book.validate().unwrap();
}

#[test]
fn cancelling_the_only_order_removes_its_level_but_preserves_the_other_side() {
    let mut book = OrderBook::new();
    let (bid, _) = book.add_limit_order(Side::Buy, 99, 3).unwrap();
    let (ask, _) = book.add_limit_order(Side::Sell, 101, 4).unwrap();
    book.cancel_order(ask).unwrap();
    assert_eq!(book.best_ask(), None);
    assert_eq!(book.best_bid(), Some(99));
    assert_eq!(book.order(bid).unwrap().quantity, 3);
    assert!(book.order(ask).is_none());
    book.validate().unwrap();
    book.cancel_order(bid).unwrap();
    assert_eq!(book.best_bid(), None);
    assert_eq!(book.storage_stats().free_slots, 2);
    book.validate().unwrap();
}

#[test]
fn removing_price_levels_preserves_best_price_and_other_queues() {
    for (side, opposite, prices) in [
        (Side::Buy, Side::Sell, [102, 101, 100]),
        (Side::Sell, Side::Buy, [100, 101, 102]),
    ] {
        let mut book = OrderBook::new();
        let ids: Vec<_> = prices
            .iter()
            .map(|&price| book.add_limit_order(side, price, 2).unwrap().0)
            .collect();
        book.cancel_order(ids[2]).unwrap(); // A non-best level must not affect the best.
        let best = if side == Side::Buy {
            book.best_bid()
        } else {
            book.best_ask()
        };
        assert_eq!(best, Some(prices[0]));
        book.cancel_order(ids[0]).unwrap();
        let best = if side == Side::Buy {
            book.best_bid()
        } else {
            book.best_ask()
        };
        assert_eq!(best, Some(prices[1]));
        let (_, trades) = book.add_limit_order(opposite, prices[1], 2).unwrap();
        assert_eq!(trades[0].maker_order_id, ids[1]);
        assert_eq!(trades[0].price, prices[1]);
        assert_eq!(book.best_bid(), None);
        assert_eq!(book.best_ask(), None);
        book.validate().unwrap();
    }
}

#[test]
fn best_price_then_fifo_execute_at_maker_price_on_both_sides() {
    for (maker_side, taker_side, worse, better, limit) in [
        (Side::Sell, Side::Buy, 102, 101, 103),
        (Side::Buy, Side::Sell, 101, 102, 100),
    ] {
        let mut book = OrderBook::new();
        let (first, _) = book.add_limit_order(maker_side, worse, 3).unwrap();
        let (second, _) = book.add_limit_order(maker_side, better, 4).unwrap();
        let (third, _) = book.add_limit_order(maker_side, better, 5).unwrap();
        let (taker, trades) = book.add_limit_order(taker_side, limit, 12).unwrap();
        assert_eq!(
            fills(trades),
            vec![
                (second, taker, better, 4),
                (third, taker, better, 5),
                (first, taker, worse, 3)
            ]
        );
        assert_eq!(book.active_orders().count(), 0);
        book.validate().unwrap();
    }
}

#[test]
fn partially_filled_then_cancelled_head_never_executes_its_remaining_quantity() {
    for (side, opposite) in [(Side::Buy, Side::Sell), (Side::Sell, Side::Buy)] {
        let mut book = OrderBook::new();
        let (head, _) = book.add_limit_order(side, 100, 10).unwrap();
        let (older_survivor, _) = book.add_limit_order(side, 100, 3).unwrap();
        book.add_limit_order(opposite, 100, 4).unwrap();
        assert_eq!(book.order(head).unwrap().quantity, 6);
        book.cancel_order(head).unwrap();
        let (replacement, _) = book.add_limit_order(side, 100, 2).unwrap();
        let (taker, trades) = book.add_limit_order(opposite, 100, 8).unwrap();
        assert_eq!(
            fills(trades),
            vec![
                (older_survivor, taker, 100, 3),
                (replacement, taker, 100, 2)
            ]
        );
        assert_eq!(book.order(taker).unwrap().quantity, 3);
        assert!(book.order(head).is_none());
        assert_eq!(book.storage_stats().slots, 2);
        book.validate().unwrap();
    }
}

#[test]
fn every_removal_order_can_empty_and_refill_the_same_queue() {
    for side in [Side::Buy, Side::Sell] {
        for a in 0..4 {
            for b in 0..4 {
                for c in 0..4 {
                    for d in 0..4 {
                        let mut positions = [a, b, c, d];
                        positions.sort_unstable();
                        if positions != [0, 1, 2, 3] {
                            continue;
                        }
                        let mut book = OrderBook::new();
                        let ids: Vec<_> = (0..4)
                            .map(|_| book.add_limit_order(side, 100, 1).unwrap().0)
                            .collect();
                        for (removed, position) in [a, b, c, d].into_iter().enumerate() {
                            book.cancel_order(ids[position]).unwrap();
                            assert!(book.order(ids[position]).is_none());
                            assert_eq!(book.active_orders().count(), 3 - removed);
                            book.validate().unwrap();
                        }
                        let capacity = book.storage_stats().capacity;
                        let fresh: Vec<_> = (0..4)
                            .map(|_| book.add_limit_order(side, 100, 1).unwrap().0)
                            .collect();
                        assert_eq!(book.storage_stats().capacity, capacity);
                        assert_eq!(book.storage_stats().slots, 4);
                        let opposite = if side == Side::Buy {
                            Side::Sell
                        } else {
                            Side::Buy
                        };
                        let (_, trades) = book.add_limit_order(opposite, 100, 4).unwrap();
                        assert_eq!(
                            trades.iter().map(|t| t.maker_order_id).collect::<Vec<_>>(),
                            fresh
                        );
                        book.validate().unwrap();
                    }
                }
            }
        }
    }
}

#[test]
fn exhausted_free_list_can_grow_without_invalidating_reused_queue_links() {
    let mut book = OrderBook::new();
    let old: Vec<_> = (0..128)
        .map(|_| book.add_limit_order(Side::Sell, 100, 1).unwrap().0)
        .collect();
    for &id in old.iter().step_by(2) {
        book.cancel_order(id).unwrap();
    }
    let mut expected: Vec<_> = old.into_iter().filter(|id| id % 2 == 0).collect();
    // Exhaust the free list, then append enough nodes to force vector growth.
    for _ in 0..256 {
        expected.push(book.add_limit_order(Side::Sell, 100, 1).unwrap().0);
        book.validate().unwrap();
    }
    let (_, trades) = book.add_limit_order(Side::Buy, 100, 320).unwrap();
    assert_eq!(
        trades.iter().map(|t| t.maker_order_id).collect::<Vec<_>>(),
        expected
    );
    assert_eq!(book.storage_stats().active_orders, 0);
    book.validate().unwrap();
}

#[test]
fn subsequent_orders_do_not_repeat_previous_fills_and_non_crossing_orders_rest() {
    let mut book = OrderBook::new();
    let (ask, _) = book.add_limit_order(Side::Sell, 100, 10).unwrap();
    assert_eq!(book.add_limit_order(Side::Buy, 100, 4).unwrap().1.len(), 1);
    let (bid, trades) = book.add_limit_order(Side::Buy, 99, 2).unwrap();
    assert!(trades.is_empty());
    assert_eq!(book.order(bid).unwrap().quantity, 2);
    assert_eq!(book.best_bid(), Some(99));
    assert_eq!(book.best_ask(), Some(100));
    let (_, trades) = book.add_limit_order(Side::Buy, 100, 6).unwrap();
    assert_eq!(trades.len(), 1);
    assert_eq!((trades[0].maker_order_id, trades[0].quantity), (ask, 6));
    assert!(book.order(ask).is_none());
    book.validate().unwrap();
}

#[test]
fn filled_order_ids_cannot_cancel_another_occupant_of_reused_storage() {
    let mut book = OrderBook::new();
    let (old, _) = book.add_limit_order(Side::Sell, 100, 1).unwrap();
    book.add_limit_order(Side::Buy, 100, 1).unwrap();
    let (fresh, _) = book.add_limit_order(Side::Buy, 90, 7).unwrap();
    assert_eq!(book.storage_stats().slots, 1);
    assert!(book.cancel_order(old).is_err());
    assert_eq!(book.order(fresh).unwrap().quantity, 7);
    assert!(book.order(old).is_none());
    book.validate().unwrap();
}

#[test]
fn maximum_supported_price_and_quantity_match_without_overflow() {
    let mut book = OrderBook::new();
    let max = i64::MAX as u64;
    let (maker, _) = book.add_limit_order(Side::Sell, max, max).unwrap();
    let (taker, trades) = book.add_limit_order(Side::Buy, max, max).unwrap();
    assert_eq!(fills(trades), vec![(maker, taker, max, max)]);
    assert_eq!(book.storage_stats().active_orders, 0);
    book.validate().unwrap();
}

#[test]
fn production_book_reclaims_cancelled_storage_without_waiting_for_a_match() {
    let mut book = OrderBook::new();
    for price in 100..200 {
        let (id, _) = book.add_limit_order(Side::Sell, price, 1).unwrap();
        book.cancel_order(id).unwrap();
        assert!(book.best_ask().is_none());
    }
    assert_eq!(book.storage_stats().slots, 1);
    assert_eq!(book.storage_stats().active_orders, 0);
    assert_eq!(book.storage_stats().free_slots, 1);
    book.validate().unwrap();
}
