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
fn cancellation_at_every_position_preserves_fifo_on_both_sides() {
    for side in [Side::Buy, Side::Sell] {
        for position in 0..3 {
            let mut book = OrderBook::new();
            let ids: Vec<_> = (0..3)
                .map(|_| book.add_limit_order(side, 100, 5).unwrap().0)
                .collect();
            let cancelled = ids[position];
            book.cancel_order(cancelled).unwrap();
            let (replacement, _) = book.add_limit_order(side, 100, 5).unwrap();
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
        }
    }
}

#[test]
fn partial_fills_preserve_fifo_and_rest_only_unfilled_quantity() {
    let mut book = OrderBook::new();
    let (first, _) = book.add_limit_order(Side::Sell, 100, 10).unwrap();
    let (second, _) = book.add_limit_order(Side::Sell, 100, 5).unwrap();
    let (_, trades) = book.add_limit_order(Side::Buy, 101, 4).unwrap();
    assert_eq!(fills(trades), vec![(first, 3, 100, 4)]);
    let (_, trades) = book.add_limit_order(Side::Buy, 101, 8).unwrap();
    assert_eq!(fills(trades), vec![(first, 4, 100, 6), (second, 4, 100, 2)]);
    let (third, _) = book.add_limit_order(Side::Sell, 100, 2).unwrap();
    let (_, trades) = book.add_limit_order(Side::Buy, 101, 8).unwrap();
    assert_eq!(
        trades
            .iter()
            .map(|t| (t.maker_order_id, t.quantity))
            .collect::<Vec<_>>(),
        vec![(second, 3), (third, 2)]
    );
    assert_eq!(state(&book), vec![(6, Side::Buy as i32, 101, 3)]);
}

#[test]
fn invalid_orders_leave_ids_and_orders_unchanged() {
    let mut book = OrderBook::new();
    for (side, price, quantity) in [
        (Side::Unspecified, 100, 1),
        (Side::Buy, 0, 1),
        (Side::Sell, 100, 0),
        (Side::Buy, u64::MAX, 1),
        (Side::Sell, 100, u64::MAX),
    ] {
        assert!(book.add_limit_order(side, price, quantity).is_err());
        assert_eq!(book.active_orders().count(), 0);
    }
    assert_eq!(book.add_limit_order(Side::Buy, 100, 1).unwrap().0, 1);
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
        let mut book = OrderBook::new();
        let mut model: Vec<Resting> = Vec::new();
        let mut next_id = 1;
        for _ in 0..1000 {
            if next() % 3 == 0 && !model.is_empty() {
                let index = next() as usize % model.len();
                let id = model.remove(index).id;
                book.cancel_order(id).unwrap();
                assert!(book.cancel_order(id).is_err());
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
                let (id, trades) = book.add_limit_order(side, price, quantity).unwrap();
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
            let mut expected: Vec<_> = model
                .iter()
                .map(|o| (o.id, o.side as i32, o.price, o.quantity))
                .collect();
            expected.sort_unstable();
            assert_eq!(state(&book), expected);
        }
    }
}

#[test]
fn empty_book_queries_and_absent_cancellation_leave_book_empty() {
    let mut book = OrderBook::new();
    assert_eq!(book.best_bid(), None);
    assert_eq!(book.best_ask(), None);
    assert!(book.order(1).is_none());
    assert!(book.cancel_order(1).is_err());
    assert_eq!(book.active_orders().count(), 0);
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
    book.cancel_order(bid).unwrap();
    assert_eq!(book.best_bid(), None);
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
    }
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
}

#[test]
fn filled_order_ids_cannot_cancel_a_later_order() {
    let mut book = OrderBook::new();
    let (old, _) = book.add_limit_order(Side::Sell, 100, 1).unwrap();
    book.add_limit_order(Side::Buy, 100, 1).unwrap();
    let (fresh, _) = book.add_limit_order(Side::Buy, 90, 7).unwrap();
    assert!(book.cancel_order(old).is_err());
    assert_eq!(book.order(fresh).unwrap().quantity, 7);
    assert!(book.order(old).is_none());
}

#[test]
fn maximum_supported_price_and_quantity_match_without_overflow() {
    let mut book = OrderBook::new();
    let max = i64::MAX as u64;
    let (maker, _) = book.add_limit_order(Side::Sell, max, max).unwrap();
    let (taker, trades) = book.add_limit_order(Side::Buy, max, max).unwrap();
    assert_eq!(fills(trades), vec![(maker, taker, max, max)]);
}
