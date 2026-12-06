use engine::{
    configuration::{ApplicationSettings, CurrencySettings},
    matching_engine::matching_engine_loop,
    messages::trading::{CancelOrder, PlaceLimitOrder, wire_message::Payload},
};
use std::time::Duration;

#[tokio::test]
async fn service_emits_correlated_events_with_fifo_after_partial_cancel_and_reuse() {
    let (commands, receiver) = tokio::sync::mpsc::channel(32);
    let (events, mut received) = tokio::sync::mpsc::channel(32);
    let config = ApplicationSettings {
        host: "127.0.0.1".into(),
        port: 4000,
        base_currency: CurrencySettings {
            name: "BTC".into(),
            scaling_factor: 8,
        },
        quote_currency: CurrencySettings {
            name: "USD".into(),
            scaling_factor: 2,
        },
    };
    let worker = std::thread::spawn(move || matching_engine_loop(receiver, events, config));
    let place = |user, side, price, quantity| {
        Payload::PlaceLimitOrder(PlaceLimitOrder {
            client_order_id: format!("request-{user}"),
            user_id: user,
            side,
            price,
            quantity,
            base_currency: "BTC".into(),
            quote_currency: "USD".into(),
        })
    };
    for command in [
        place(1, 1, 101, 10),
        place(2, 1, 101, 5),
        place(3, 2, 101, 4),
        Payload::CancelOrder(CancelOrder { order_id: 1 }),
        place(4, 1, 101, 2),
        place(5, 2, 101, 7),
        Payload::CancelOrder(CancelOrder { order_id: 2 }), // Already filled: no spurious cancellation.
        place(99, 99, 101, 1), // Invalid side must not kill matching or consume an order ID.
        place(6, 1, 99, 1),
    ] {
        commands.send(command).await.unwrap();
    }
    drop(commands);
    let mut accepted = Vec::new();
    let mut trades = Vec::new();
    let mut cancelled = Vec::new();
    let mut accepted_before_trade = std::collections::HashSet::new();
    while let Some(event) = tokio::time::timeout(Duration::from_secs(5), received.recv())
        .await
        .unwrap()
    {
        match event {
            Payload::OrderAccepted(order) => {
                assert_eq!(order.client_order_id, format!("request-{}", order.user_id));
                accepted_before_trade.insert(order.order_id);
                accepted.push((order.order_id, order.quantity));
            }
            Payload::TradeOccurred(trade) => {
                assert!(accepted_before_trade.contains(&trade.maker_order_id));
                assert!(accepted_before_trade.contains(&trade.taker_order_id));
                trades.push((
                    trade.maker_order_id,
                    trade.taker_order_id,
                    trade.price,
                    trade.quantity,
                ));
            }
            Payload::OrderCancelled(order) => cancelled.push(order.order_id),
            _ => panic!("unexpected engine event"),
        }
    }
    worker.join().unwrap();
    assert_eq!(
        accepted,
        vec![(1, 10), (2, 5), (3, 4), (4, 2), (5, 7), (6, 1)]
    );
    assert_eq!(cancelled, vec![1]);
    assert_eq!(trades, vec![(1, 3, 101, 4), (2, 5, 101, 5), (4, 5, 101, 2)]);
}
