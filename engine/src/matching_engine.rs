use crate::{
    book::OrderBook,
    configuration::ApplicationSettings,
    journal::{Command, JournaledBook},
    messages::trading::{OrderAccepted, OrderCancelled, TradeOccurred, wire_message::Payload},
};

/// Prepared before binding the listener; archive errors prevent startup.
pub struct EngineBook {
    memory: Option<OrderBook>,
    journal: Option<JournaledBook>,
}
impl EngineBook {
    pub fn open(config: &ApplicationSettings) -> std::io::Result<Self> {
        if !config.archive.enabled {
            return Ok(Self {
                memory: Some(OrderBook::new()),
                journal: None,
            });
        }
        if !(1..=crate::journal::MAX_GROUP).contains(&config.archive.max_batch_size)
            || config.archive.max_batch_delay_us > 10_000
        {
            return Err(std::io::Error::other(
                "archive batch size must be 1..=16 and delay <= 10000 us",
            ));
        }
        if config.archive.directory.as_os_str().is_empty() {
            return Err(std::io::Error::other(
                "archive.directory is required when archiving is enabled",
            ));
        }
        let identity = format!(
            "TSMARK01\n{:?}\n{}\n{:?}\n{}\n",
            config.base_currency.name,
            config.base_currency.scaling_factor,
            config.quote_currency.name,
            config.quote_currency.scaling_factor
        );
        let journal =
            JournaledBook::open_for_market(&config.archive.directory, identity.as_bytes())?;
        log::info!(
            "restored archive at command sequence {}",
            journal.sequence()
        );
        Ok(Self {
            memory: None,
            journal: Some(journal),
        })
    }
    fn book_mut(&mut self) -> &mut OrderBook {
        if let Some(journal) = &mut self.journal {
            journal.book_mut()
        } else {
            self.memory.as_mut().expect("memory book")
        }
    }
    fn commit(&mut self, batch: &[Payload], config: &ApplicationSettings) -> std::io::Result<()> {
        if let Some(journal) = &mut self.journal {
            if batch.len() == 1 {
                if let Some(command) = normalized(&batch[0], config) {
                    journal.record(command)?;
                }
            } else {
                let commands: Vec<_> = batch.iter().filter_map(|p| normalized(p, config)).collect();
                journal.record_group(&commands)?;
            }
        }
        Ok(())
    }
    fn close(self) -> std::io::Result<()> {
        if let Some(journal) = self.journal {
            journal.close()?;
        }
        Ok(())
    }
}

pub fn matching_engine_loop(
    command_rx: tokio::sync::mpsc::Receiver<Payload>,
    event_tx: tokio::sync::mpsc::Sender<Payload>,
    config: ApplicationSettings,
) -> std::io::Result<()> {
    let book = EngineBook::open(&config)?;
    run_matching_engine(command_rx, event_tx, config, book)
}

pub fn run_matching_engine(
    mut command_rx: tokio::sync::mpsc::Receiver<Payload>,
    event_tx: tokio::sync::mpsc::Sender<Payload>,
    config: ApplicationSettings,
    mut book: EngineBook,
) -> std::io::Result<()> {
    let max = if config.archive.enabled {
        config.archive.max_batch_size
    } else {
        1
    };
    let collector = if max > 1 && config.archive.max_batch_delay_us > 0 {
        Some(
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()?,
        )
    } else {
        None
    };
    let mut batch = Vec::with_capacity(max);
    log::info!("matching engine started, ready to receive commands");
    while let Some(first) = command_rx.blocking_recv() {
        batch.push(first);
        if let Some(runtime) = &collector {
            runtime.block_on(collect_group(
                &mut command_rx,
                &mut batch,
                max,
                std::time::Duration::from_micros(config.archive.max_batch_delay_us),
            ));
        }
        if max > 1 && collector.is_none() {
            while batch.len() < max {
                match command_rx.try_recv() {
                    Ok(command) => batch.push(command),
                    Err(_) => break,
                }
            }
        }
        book.commit(&batch, &config)?;
        for command in batch.drain(..) {
            apply_command(command, &mut book, &event_tx, &config)?;
        }
    }
    book.close()
}

fn normalized(payload: &Payload, config: &ApplicationSettings) -> Option<Command> {
    match payload {
        Payload::PlaceLimitOrder(o)
            if o.base_currency == config.base_currency.name
                && o.quote_currency == config.quote_currency.name =>
        {
            Some(Command::Place {
                side: crate::messages::trading::Side::try_from(o.side).ok()?,
                price: o.price,
                quantity: o.quantity,
            })
        }
        Payload::CancelOrder(o) => Some(Command::Cancel {
            order_id: o.order_id,
        }),
        _ => None,
    }
}
async fn collect_group(
    rx: &mut tokio::sync::mpsc::Receiver<Payload>,
    batch: &mut Vec<Payload>,
    max: usize,
    delay: std::time::Duration,
) {
    let deadline = tokio::time::Instant::now() + delay;
    while batch.len() < max {
        match rx.try_recv() {
            Ok(command) => batch.push(command),
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => break,
            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                if delay.is_zero() {
                    break;
                }
                match tokio::time::timeout_at(deadline, rx.recv()).await {
                    Ok(Some(command)) => batch.push(command),
                    _ => break,
                }
            }
        }
    }
}
fn apply_command(
    command: Payload,
    book: &mut EngineBook,
    event_tx: &tokio::sync::mpsc::Sender<Payload>,
    config: &ApplicationSettings,
) -> std::io::Result<()> {
    log::info!("Matching engine received event {:?}", command);

    match command {
        Payload::PlaceLimitOrder(order) => {
            if order.base_currency != config.base_currency.name
                || order.quote_currency != config.quote_currency.name
            {
                log::warn!("rejected unsupported currency pair");
                return Ok(());
            }
            let Ok(side) = crate::messages::trading::Side::try_from(order.side) else {
                log::warn!("rejected invalid side");
                return Ok(());
            };
            let (order_id, trades) =
                match book
                    .book_mut()
                    .add_limit_order(side, order.price, order.quantity)
                {
                    Ok(result) => result,
                    Err(reason) => {
                        log::warn!("rejected limit order: {reason}");
                        return Ok(());
                    }
                };

            if event_tx
                .blocking_send(Payload::OrderAccepted(OrderAccepted {
                    order_id,
                    client_order_id: order.client_order_id,
                    user_id: order.user_id,
                    side: order.side,
                    price: order.price,
                    quantity: order.quantity,
                    base_currency: config.base_currency.name.clone(),
                    quote_currency: config.quote_currency.name.clone(),
                }))
                .is_err()
            {
                return Err(std::io::Error::other("event receiver closed"));
            }

            for trade in trades {
                if event_tx
                    .blocking_send(Payload::TradeOccurred(TradeOccurred {
                        taker_order_id: trade.taker_order_id,
                        maker_order_id: trade.maker_order_id,
                        price: trade.price,
                        quantity: trade.quantity,
                    }))
                    .is_err()
                {
                    return Err(std::io::Error::other("event receiver closed"));
                }
            }
        }
        Payload::CancelOrder(request) => match book.book_mut().cancel_order(request.order_id) {
            Ok(_) => {
                if event_tx
                    .blocking_send(Payload::OrderCancelled(OrderCancelled {
                        order_id: request.order_id,
                    }))
                    .is_err()
                {
                    return Err(std::io::Error::other("event receiver closed"));
                }
            }
            Err(err) => {
                log::error!("failed to cancel order {}: {}", request.order_id, err);
                // send an error event upstream?
            }
        },

        _ => {
            // This will only handle input messages
        }
    };
    Ok(())
}
