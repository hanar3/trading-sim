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
        archive: Default::default(),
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
    worker.join().unwrap().unwrap();
    assert_eq!(
        accepted,
        vec![(1, 10), (2, 5), (3, 4), (4, 2), (5, 7), (6, 1)]
    );
    assert_eq!(cancelled, vec![1]);
    assert_eq!(trades, vec![(1, 3, 101, 4), (2, 5, 101, 5), (4, 5, 101, 2)]);
}

fn archived_config(directory: &std::path::Path) -> ApplicationSettings {
    ApplicationSettings {
        archive: engine::configuration::ArchiveSettings {
            enabled: true,
            directory: directory.into(),
            ..Default::default()
        },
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
    }
}
fn place(side: i32, quantity: u64) -> Payload {
    Payload::PlaceLimitOrder(PlaceLimitOrder {
        user_id: 1,
        client_order_id: "correlation".into(),
        side,
        price: 100,
        quantity,
        base_currency: "BTC".into(),
        quote_currency: "USD".into(),
    })
}
fn session(config: ApplicationSettings, input: Vec<Payload>) -> std::io::Result<Vec<Payload>> {
    let (tx, rx) = tokio::sync::mpsc::channel(32);
    let (events, mut output) = tokio::sync::mpsc::channel(32);
    for command in input {
        tx.blocking_send(command).unwrap();
    }
    drop(tx);
    matching_engine_loop(rx, events, config)?;
    let mut result = Vec::new();
    while let Some(event) = output.blocking_recv() {
        result.push(event);
    }
    Ok(result)
}
struct ArchiveDir(std::path::PathBuf);
impl ArchiveDir {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("engine-archive-{}", uuid::Uuid::new_v4())))
    }
}
impl Drop for ArchiveDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn archived_engine_restores_fifo_quantities_cancellations_and_ids_without_old_events() {
    let path = ArchiveDir::new();
    session(
        archived_config(&path.0),
        vec![
            place(1, 10),
            place(1, 5),
            place(2, 4),
            Payload::CancelOrder(CancelOrder { order_id: 1 }),
            place(1, 2),
        ],
    )
    .unwrap();
    // Startup does not republish accepted orders or fills.
    assert!(
        session(archived_config(&path.0), vec![])
            .unwrap()
            .is_empty()
    );
    let events = session(archived_config(&path.0), vec![place(2, 6)]).unwrap();
    assert_eq!(events.len(), 3);
    assert!(
        matches!(&events[0], Payload::OrderAccepted(o) if o.order_id == 5 && o.client_order_id == "correlation")
    );
    assert!(
        matches!(&events[1], Payload::TradeOccurred(t) if t.maker_order_id == 2 && t.quantity == 5)
    );
    assert!(
        matches!(&events[2], Payload::TradeOccurred(t) if t.maker_order_id == 4 && t.quantity == 1)
    );
    let events = session(archived_config(&path.0), vec![place(2, 1)]).unwrap();
    assert!(matches!(&events[0], Payload::OrderAccepted(o) if o.order_id == 6));
    assert!(
        matches!(&events[1], Payload::TradeOccurred(t) if t.maker_order_id == 4 && t.quantity == 1)
    );
}
#[test]
fn disabled_archive_does_not_create_directory_and_starts_empty() {
    let path = ArchiveDir::new();
    for _ in 0..2 {
        let mut config = archived_config(&path.0);
        config.archive.enabled = false;
        let events = session(config, vec![place(1, 1)]).unwrap();
        assert!(matches!(&events[0], Payload::OrderAccepted(o) if o.order_id == 1));
    }
    assert!(!path.0.exists());
}
#[test]
fn wrong_market_or_scaling_and_locked_archive_prevent_startup() {
    use engine::matching_engine::EngineBook;
    let path = ArchiveDir::new();
    session(archived_config(&path.0), vec![place(1, 1)]).unwrap();
    let mut wrong = archived_config(&path.0);
    wrong.quote_currency.name = "EUR".into();
    assert!(EngineBook::open(&wrong).is_err());
    let mut wrong = archived_config(&path.0);
    wrong.base_currency.scaling_factor = 2;
    assert!(EngineBook::open(&wrong).is_err());
    let owner = EngineBook::open(&archived_config(&path.0)).unwrap();
    assert!(EngineBook::open(&archived_config(&path.0)).is_err());
    drop(owner);
    assert!(EngineBook::open(&archived_config(&path.0)).is_ok());
}
#[test]
fn committed_order_survives_event_receiver_failure() {
    let path = ArchiveDir::new();
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    tx.blocking_send(place(1, 3)).unwrap();
    drop(tx);
    let (events, output) = tokio::sync::mpsc::channel(1);
    drop(output);
    assert!(matching_engine_loop(rx, events, archived_config(&path.0)).is_err());
    let events = session(archived_config(&path.0), vec![place(2, 3)]).unwrap();
    assert!(matches!(&events[0], Payload::OrderAccepted(o) if o.order_id == 2));
    assert!(
        matches!(&events[1], Payload::TradeOccurred(t) if t.maker_order_id == 1 && t.quantity == 3)
    );
}

#[test]
fn grouped_commands_preserve_events_and_replay_across_policy_changes() {
    let baseline = ArchiveDir::new();
    let grouped = ArchiveDir::new();
    let mut commands = vec![
        place(1, 10),
        place(2, 4),
        place(2, 6),
        place(1, 5),
        Payload::CancelOrder(CancelOrder { order_id: 4 }),
        place(0, 1),
        place(1, 0),
    ];
    for _ in 0..20 {
        commands.push(place(1, 1));
    }
    let expected = session(archived_config(&baseline.0), commands.clone()).unwrap();
    let mut config = archived_config(&grouped.0);
    config.archive.max_batch_size = 16;
    config.archive.max_batch_delay_us = 0;
    assert_eq!(session(config, commands).unwrap(), expected);
    // Switch back to per-command sync in the same recording and consume FIFO liquidity.
    assert_eq!(
        session(archived_config(&grouped.0), vec![place(2, 20)]).unwrap(),
        session(archived_config(&baseline.0), vec![place(2, 20)]).unwrap()
    );
}
#[test]
fn group_commits_later_commands_before_first_event_delivery_failure() {
    let path = ArchiveDir::new();
    let mut config = archived_config(&path.0);
    config.archive.max_batch_size = 16;
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    tx.blocking_send(place(1, 3)).unwrap();
    tx.blocking_send(place(1, 7)).unwrap();
    drop(tx);
    let (events, output) = tokio::sync::mpsc::channel(1);
    drop(output);
    assert!(matching_engine_loop(rx, events, config).is_err());
    let events = session(archived_config(&path.0), vec![place(2, 10)]).unwrap();
    assert!(matches!(&events[0], Payload::OrderAccepted(o) if o.order_id == 3));
    assert!(
        matches!(&events[1], Payload::TradeOccurred(t) if t.maker_order_id == 1 && t.quantity == 3)
    );
    assert!(
        matches!(&events[2], Payload::TradeOccurred(t) if t.maker_order_id == 2 && t.quantity == 7)
    );
}
#[test]
fn low_traffic_group_flushes_without_waiting_for_full_batch() {
    let path = ArchiveDir::new();
    let mut config = archived_config(&path.0);
    config.archive.max_batch_size = 16;
    config.archive.max_batch_delay_us = 500;
    let (tx, rx) = tokio::sync::mpsc::channel(2);
    let (events, mut output) = tokio::sync::mpsc::channel(2);
    let worker = std::thread::spawn(move || matching_engine_loop(rx, events, config));
    tx.blocking_send(place(1, 1)).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let event = runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), output.recv())
            .await
            .unwrap()
            .unwrap()
    });
    assert!(matches!(event, Payload::OrderAccepted(o) if o.order_id == 1));
    drop(tx);
    worker.join().unwrap().unwrap();
}
#[test]
fn invalid_group_configuration_is_rejected() {
    let path = ArchiveDir::new();
    for size in [0, 17] {
        let mut config = archived_config(&path.0);
        config.archive.max_batch_size = size;
        assert!(engine::matching_engine::EngineBook::open(&config).is_err());
    }
    let mut config = archived_config(&path.0);
    config.archive.max_batch_delay_us = 10_001;
    assert!(engine::matching_engine::EngineBook::open(&config).is_err());
    assert!(!path.0.exists());
}
