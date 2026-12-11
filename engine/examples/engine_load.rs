//! Real engine load test: TCP ingress through RabbitMQ egress. See BENCHMARKS.md.
use engine::messages::trading::{
    CancelOrder, OrderAccepted, OrderCancelled, PlaceLimitOrder, TradeOccurred, WireMessage,
    wire_message::Payload,
};
use futures_lite::StreamExt;
use lapin::{Connection, ConnectionProperties, options::*, types::FieldTable};
use prost::Message;
use std::{
    collections::VecDeque,
    error::Error,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tokio::{io::AsyncWriteExt, net::TcpStream};
type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;
struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
struct Directory(PathBuf);
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
struct Work {
    frame: Vec<u8>,
    expected: Vec<Payload>,
}
fn workload(cycles: usize) -> Vec<Work> {
    let mut work = Vec::with_capacity(cycles * 5);
    let mut id = 0;
    for _ in 0..cycles {
        let maker = id + 1;
        for (step, side, quantity) in [(0, 1, 10), (1, 2, 4), (2, 2, 6), (3, 1, 7)] {
            id += 1;
            let request = PlaceLimitOrder {
                user_id: 1,
                client_order_id: format!("load-{id}"),
                side,
                price: 100,
                quantity,
                base_currency: "BTC".into(),
                quote_currency: "USD".into(),
            };
            let mut expected = vec![Payload::OrderAccepted(OrderAccepted {
                order_id: id,
                user_id: request.user_id,
                client_order_id: request.client_order_id.clone(),
                side,
                price: 100,
                quantity,
                base_currency: request.base_currency.clone(),
                quote_currency: request.quote_currency.clone(),
            })];
            if step == 1 || step == 2 {
                expected.push(Payload::TradeOccurred(TradeOccurred {
                    maker_order_id: maker,
                    taker_order_id: id,
                    price: 100,
                    quantity,
                }));
            }
            work.push(framed(Payload::PlaceLimitOrder(request), expected));
        }
        work.push(framed(
            Payload::CancelOrder(CancelOrder { order_id: id }),
            vec![Payload::OrderCancelled(OrderCancelled { order_id: id })],
        ));
    }
    work
}
fn framed(command: Payload, expected: Vec<Payload>) -> Work {
    let bytes = WireMessage {
        payload: Some(command),
    }
    .encode_to_vec();
    let mut frame = (bytes.len() as u32).to_be_bytes().to_vec();
    frame.extend_from_slice(&bytes);
    Work { frame, expected }
}
struct Pending {
    index: usize,
    event: usize,
    sent: Instant,
}
async fn phase(
    stream: &mut TcpStream,
    consumer: &mut lapin::Consumer,
    work: &[Work],
    window: usize,
) -> Result<(f64, Vec<u64>)> {
    let mut pending = VecDeque::<Pending>::new();
    let mut next = 0;
    let mut latencies = Vec::with_capacity(work.len());
    let start = Instant::now();
    while latencies.len() < work.len() {
        while next < work.len() && pending.len() < window {
            let sent = Instant::now();
            stream.write_all(&work[next].frame).await?;
            pending.push_back(Pending {
                index: next,
                event: 0,
                sent,
            });
            next += 1;
        }
        let delivery = tokio::time::timeout(Duration::from_secs(30), consumer.next())
            .await?
            .ok_or("event stream closed")??;
        let payload = WireMessage::decode(delivery.data.as_slice())?
            .payload
            .ok_or("missing event")?;
        let first = pending.front_mut().ok_or("unexpected event")?;
        if payload != work[first.index].expected[first.event] {
            return Err(
                format!("unexpected output for command {}: {payload:?}", first.index).into(),
            );
        }
        first.event += 1;
        if first.event == work[first.index].expected.len() {
            latencies.push(first.sent.elapsed().as_nanos() as u64);
            pending.pop_front();
        }
    }
    Ok((start.elapsed().as_secs_f64(), latencies))
}
fn percentile(sorted: &[u64], p: f64) -> f64 {
    sorted[((sorted.len() as f64 * p).ceil() as usize).saturating_sub(1)] as f64 / 1000.0
}
async fn run(
    binary: &str,
    mode: &str,
    window: usize,
    repeat: usize,
    cycles: usize,
    warmup: usize,
) -> Result<()> {
    let enabled = mode != "off";
    let directory =
        Directory(std::env::temp_dir().join(format!("engine-load-{}", uuid::Uuid::new_v4())));
    std::fs::create_dir(&directory.0)?;
    let queue = format!("engine-load-{}", uuid::Uuid::new_v4());
    let connection = Connection::connect(
        "amqp://admin:pass@127.0.0.1:5672/%2f",
        ConnectionProperties::default(),
    )
    .await?;
    let channel = connection.create_channel().await?;
    channel
        .queue_declare(
            &queue,
            QueueDeclareOptions {
                durable: true,
                ..Default::default()
            },
            FieldTable::default(),
        )
        .await?;
    // no_ack keeps consumer acknowledgement batching out of the measured path.
    let mut consumer = channel
        .basic_consume(
            &queue,
            "load",
            BasicConsumeOptions {
                no_ack: true,
                ..Default::default()
            },
            FieldTable::default(),
        )
        .await?;
    let result: Result<()> = async {
        let socket = std::net::TcpListener::bind("127.0.0.1:0")?;
        let port = socket.local_addr()?.port();
        drop(socket);
        let log = std::fs::File::create(directory.0.join("engine.log"))?;
        let mut server = Server(
            Command::new(binary)
                .env("APP_ENVIRONMENT", "local")
                .env("APP_APPLICATION__HOST", "127.0.0.1")
                .env("APP_APPLICATION__PORT", port.to_string())
                .env("APP_APPLICATION__ARCHIVE__ENABLED", enabled.to_string())
                .env(
                    "APP_APPLICATION__ARCHIVE__MAX_BATCH_SIZE",
                    if mode.starts_with("group") { "16" } else { "1" },
                )
                .env(
                    "APP_APPLICATION__ARCHIVE__MAX_BATCH_DELAY_US",
                    if mode == "group16_200us" { "200" } else { "0" },
                )
                .env(
                    "APP_APPLICATION__ARCHIVE__DIRECTORY",
                    directory.0.join("archive"),
                )
                .env("APP_AMQP__HOST", "127.0.0.1")
                .env("APP_AMQP__PORT", "5672")
                .env("APP_AMQP__USERNAME", "admin")
                .env("APP_AMQP__PASSWORD", "pass")
                .env("APP_APPLICATION__BASE_CURRENCY__NAME", "BTC")
                .env("APP_APPLICATION__BASE_CURRENCY__SCALING_FACTOR", "8")
                .env("APP_APPLICATION__QUOTE_CURRENCY__NAME", "USD")
                .env("APP_APPLICATION__QUOTE_CURRENCY__SCALING_FACTOR", "2")
                .env_remove("RUST_LOG")
                .env("APP_AMQP__CHANNEL", &queue)
                .env("APP_AMQP__CONSUMER_TAG", &queue)
                .stdout(Stdio::null())
                .stderr(Stdio::from(log))
                .spawn()?,
        );
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut stream = loop {
            if let Some(status) = server.0.try_wait()? {
                return Err(format!(
                    "engine exited {status}: {}",
                    std::fs::read_to_string(directory.0.join("engine.log"))?
                )
                .into());
            }
            if let Ok(stream) = TcpStream::connect(("127.0.0.1", port)).await {
                break stream;
            }
            if Instant::now() >= deadline {
                return Err("engine startup timeout".into());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        stream.set_nodelay(true)?;
        let work = workload(warmup + cycles);
        phase(&mut stream, &mut consumer, &work[..warmup * 5], window).await?;
        let (seconds, mut latency) =
            phase(&mut stream, &mut consumer, &work[warmup * 5..], window).await?;
        let mean = latency.iter().map(|&n| n as f64).sum::<f64>() / latency.len() as f64 / 1000.0;
        latency.sort_unstable();
        println!(
            "{},{window},{repeat},{},{seconds:.6},{:.2},{mean:.3},{:.3},{:.3},{:.3},{:.3}",
            mode,
            latency.len(),
            latency.len() as f64 / seconds,
            percentile(&latency, 0.5),
            percentile(&latency, 0.95),
            percentile(&latency, 0.99),
            *latency.last().unwrap() as f64 / 1000.0
        );
        Ok(())
    }
    .await;
    // Always delete this run's isolated queue, including on workload failure.
    let cleanup = channel
        .queue_delete(&queue, QueueDeleteOptions::default())
        .await;
    if let Err(error) = &result {
        eprintln!("{error}");
    }
    cleanup?;
    result
}
#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().collect();
    let binary = args
        .get(1)
        .map(String::as_str)
        .unwrap_or("target/release/engine");
    let cycles: usize = args.get(2).map(|s| s.parse()).transpose()?.unwrap_or(400);
    let repeats: usize = args.get(3).map(|s| s.parse()).transpose()?.unwrap_or(3);
    if cycles == 0 || repeats == 0 {
        return Err("cycles and repeats must be positive".into());
    }
    println!(
        "archive,window,repeat,commands,seconds,commands_per_second,mean_us,p50_us,p95_us,p99_us,max_us"
    );
    let group = args.get(4).is_some_and(|s| s == "group");
    for window in [1, 32] {
        for repeat in 1..=repeats {
            let mut modes = if group {
                vec!["off", "on", "group16_0us", "group16_200us"]
            } else {
                vec!["off", "on"]
            };
            let length = modes.len();
            modes.rotate_left((repeat - 1) % length);
            for mode in modes {
                run(binary, mode, window, repeat, cycles, 40).await?;
            }
        }
    }
    Ok(())
}
