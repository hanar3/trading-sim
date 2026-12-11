# Trading Engine

A Rust-based trading engine built around a price-time priority order book, with a TCP command interface and asynchronous event-driven persistence.

The project explores the architecture and engineering challenges behind a trading system: order matching, efficient data structures, inter-service communication, event distribution, and persistence.

## Try the trading workspace

```sh
npm ci
npm run dev -- --seed
```

Open [the local workspace](http://127.0.0.1:5173). This starts all services with an
isolated database/queue and seeds actual simulated liquidity through the API.
Add `--archive` to enable group commit (up to 16 queued commands, no collection
delay) with a fresh archive inside the session directory:

```sh
npm run dev -- --seed --archive
```

After stopping an archived session, use the exact resume command printed at
startup, e.g. `npm run dev -- --resume .local/web-SESSION_ID`. This reuses its
archive, database and queue, skips seeding, and prints the replayed command sequence.
See [dev session resume](LOCAL_RUN.md#resuming-an-archived-dev-session).

Omit `--seed` for a fresh empty book. Requires Node 24, Rust 1.92+, protoc, and Docker.

![Trading workspace](docs/trading-workspace.jpg)

Order tracking adds only a correlation ID echoed in the existing acceptance event;
matching does not build UI snapshots. A gateway-side projection reads the
existing persisted event log and shares snapshots over SSE at up to 10 Hz. Browser
count and slow rendering do not add snapshot work or locks to the matching thread.
See [the frontend guide](web/README.md) for the data path, consistency boundaries,
and commands for running individual services.

## Architecture

The monorepo contains three Rust services and a React browser client:

```mermaid
flowchart TD
    A[React Browser Client] -->|HTTP commands| B[API Gateway]
    B -->|TCP + Protobuf| C[Matching Engine]
    C -->|Events| D[RabbitMQ]
    D --> E[Message Persistor]
    E --> F[(SQLite WAL)]
    F -->|Incremental read model| B
    B -->|SSE snapshots| A
```

### Components

| Component | Responsibility | Technologies |
|---|---|---|
| `web` | Limit order entry, live depth, open orders, and recent fills | React, TanStack Query, shadcn/ui, Vite |
| `api-gateway` | Forwards commands and serves an independent persisted-event market projection | Actix Web, Tokio, SQLx, SSE |
| `engine` | Maintains the order book, processes orders, and publishes events | Rust, Tokio, RabbitMQ |
| `message-persistor` | Consumes events and persists trading data | RabbitMQ, SQLx, SQLite |

### Communication

The API gateway communicates with the matching engine over TCP using Protocol Buffers.

Messages are length-prefixed, allowing the receiver to determine message boundaries over the TCP stream.

The matching engine publishes events to RabbitMQ. A separate consumer processes those events and persists them to SQLite, keeping database operations outside the matching path.

## Order Book

The matching engine implements a price-time priority order book.

Orders are organized by price level, with FIFO ordering within each level:

- `BTreeMap` maintains ordered price levels.
- Each price level holds an opaque FIFO queue descriptor.
- `LinkedQueues<Order>` owns shared queue storage, arbitrary unlinking, and FIFO links.
- A reusable `Arena<T>` underneath it owns occupied/vacant slots and the free list.
- `HashMap` maps order IDs to opaque entry handles for direct lookup.

Buy orders are matched against the lowest available ask, while sell orders are matched against the highest available bid.

Cancellation immediately repairs queue links, removes empty price levels, and
returns the slot to the free list. No cancelled entries are left for a future
matching call to traverse. Queue unlinking is constant work; price-tree lookup and
empty-level removal remain O(log P). The arena retains peak capacity for reuse.

Slot indices and neighbour links stay inside the storage modules. The book uses
opaque handles; API clients use monotonically assigned order IDs and receive order
copies. Introducing external/cached storage handles would require revisiting
stale-handle protection.

When an incoming limit order crosses the spread, the engine consumes available liquidity according to price priority and then time priority. Any remaining quantity is added to the corresponding side of the book.

### Supported operations

- Place limit orders
- Cancel open limit orders
- Match incoming orders against existing liquidity
- Generate order acceptance, cancellation, and trade events

## Event-Driven Persistence

The matching engine emits events rather than directly interacting with the database.

Currently, the event flow includes:

- `OrderAccepted`
- `OrderCancelled`
- `TradeOccurred`

Events are serialized using Protocol Buffers and published to RabbitMQ.

The message persistor consumes these events and stores the corresponding records in SQLite.

This separation keeps persistence concerns independent of the matching engine.

## Correctness and reliability

The matching loop has one writer on a dedicated thread. Tests cover price priority,
FIFO, maker-price execution, partial fills, quantity conservation, and cancellation
at every queue position on both sides. A deterministic 16,000-command workload is
checked against a separate vector-based reference model. Independent arena and
queue tests cover slot reuse, non-trading payloads, every removal order of a
four-entry queue, queue isolation, fragmented reuse, growth, and link/free-list
invariants. Book tests focus on trading behavior and price-level cleanup.

- Invalid sides, zero values, unsupported pairs, and values outside the supported
  signed 64-bit range are rejected before matching. The gateway limits currency
  symbols to 32 bytes so generated commands fit the TCP frame limit.
- TCP commands use a four-byte big-endian length prefix, capped at 4 KiB.
  Malformed frames close their connection rather than panicking.
- Engine command and event queues each hold at most 1,024 messages; the gateway
  holds at most 10,000 commands and returns `503` when its queue is full.
- Both AMQP services declare the durable queue. Events have UUID message IDs,
  persistent delivery mode, mandatory routing, and publisher confirms.
- The persistor commits each event receipt and its database change together.
  Redelivery with the same ID and bytes is a no-op; conflicting reuse is rejected.
- SQLite stores execution price and correct maker/taker IDs using checked `i64`
  conversions. Cancellation sets an explicit flag on the accepted-order record.

These are bounded, specific guarantees. The book and pending commands/events are
in memory. There is no durable command journal, book replay, or automatic engine
recovery. See [LOCAL_RUN.md](LOCAL_RUN.md) for the restart boundary and limitations.

## Performance

The Criterion suite measures no-match insertion, one-order matching, walking five
price levels, partial fills, and cancellation. The normal-operation fixtures have 1,000 bid levels
and 1,000 ask levels. A compact comparison target keeps the former lazy book only
as a benchmark fixture and covers cancellation debt, total lifecycle work, and churn. `iter_batched_ref` excludes fixture creation and book
destruction from the timed operation.

```sh
cargo bench -p engine
```

See [BENCHMARKS.md](BENCHMARKS.md) for the environment, results, and methodology.
These are in-process order-book measurements; they do not measure HTTP, TCP,
RabbitMQ, or SQLite latency. Earlier README figures included book destruction
and are not comparable to the current benchmark methodology.

## Technology Stack

- **Frontend:** React, TypeScript, TanStack Query, shadcn/ui, Tailwind CSS
- **Language:** Rust
- **Async runtime:** Tokio
- **HTTP:** Actix Web
- **Serialization:** Protocol Buffers
- **Messaging:** RabbitMQ
- **Persistence:** SQLite, SQLx
- **Benchmarking:** Criterion.rs

## Current Scope and Future Work

This is an experimental project intended to explore trading-system architecture and order-book implementation. It is not a production trading platform.

Potential improvements include:

- Market order support
- Order modification
- Expanded matching-engine test coverage
- Durable command journaling and deterministic book replay
- Dead-letter handling and operational metrics
- Improved benchmark coverage and performance analysis
- Market data distribution and candle generation
- Correlated engine rejection events and durable command acknowledgments
- Multi-engine deployment and service discovery

## Order book design
```mermaid
flowchart TB
    OB["OrderBook"] --> BIDS["Bids: BTreeMap"]
    OB --> ASKS["Asks: BTreeMap"]
    OB --> INDEX["HashMap: OrderId → opaque handle"]
    OB --> QUEUES["LinkedQueues: FIFO operations"]
    QUEUES --> ARENA["Arena: occupied / vacant slots"]
    BIDS --> BIDLEVEL["Price level: head / tail"]
    ASKS --> ASKLEVEL["Price level: head / tail"]
    BIDLEVEL --> BIDQ["Slot links preserve buy FIFO"]
    ASKLEVEL --> ASKQ["Slot links preserve sell FIFO"]
    BIDQ -.-> ARENA
    ASKQ -.-> ARENA
    INDEX -.-> ARENA
    ARENA --> FREE["Free-list head"]
    FREE --> VACANT["Vacant slot → next free slot"]
    VACANT -.-> ARENA
```

The order book maintains separate bid and ask sides, each organized by price. The book owns price maps, crossing rules, quantities, and order-ID lookup. It
calls a separate indexed-queue interface to append, inspect the front, update a
value, or remove an entry. That module owns all neighbour/head/tail changes; its
arena owns slot allocation and reuse. Neither links nor allocator diagnostics are
part of the book interface.

```mermaid
flowchart TD
    START["Incoming limit order"] --> BEST["Get best opposing price level"]
    BEST --> CHECK{"Does price cross?"}

    CHECK -->|No| REST["Add remaining quantity to book"]
    CHECK -->|Yes| FIFO["Get oldest order at price level"]

    FIFO --> FILL["Execute trade"]
    FILL --> REMAIN{"Incoming order filled?"}

    REMAIN -->|Yes| DONE["Matching complete"]
    REMAIN -->|No| EMPTY{"Price level empty?"}

    EMPTY -->|No| FIFO
    EMPTY -->|Yes| BEST

    REST --> DONE
```
    
## Running the Project

Prerequisites: Rust 1.92+, `protoc`, and Docker Desktop/Engine. On macOS, install
`protoc` with `brew install protobuf`.

```sh
cargo build --workspace --locked
cargo test --workspace --locked
docker compose up -d
python3 scripts/smoke_test.py
```

The automated demo creates an isolated queue and temporary database, runs all
three services on available ports, and verifies a limit trade, cancellation,
large integer values, malformed-input isolation, duplicate-event handling, and a
persistor restart. It cleans up its processes, queue, and database afterward.

For interactive startup, HTTP examples, and database upgrade notes, see
[LOCAL_RUN.md](LOCAL_RUN.md). The persistor automatically creates and migrates a
fresh database; compilation requires no database or `DATABASE_URL`.

CI runs formatting, tests, Clippy, the end-to-end demo with RabbitMQ, and benchmark
compilation. Market orders and order modification remain unsupported.

### Configurable command archiving

The engine can persist book commands with `aerolith-archive` and restore its book
before accepting connections. Archiving defaults to off. Enable it with
`APP_APPLICATION__ARCHIVE__ENABLED=true` and set
`APP_APPLICATION__ARCHIVE__DIRECTORY` to an absolute archive directory.
See [configuration, replay and recovery limits](docs/command-journal.md).
