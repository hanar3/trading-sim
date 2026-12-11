# Local development

## React trading workspace

With Node 24 installed, run `npm ci` and `npm run dev -- --seed` from the root.
Open http://127.0.0.1:5173. This starts the Rust services, RabbitMQ, and React with
fresh session data and real simulated liquidity. Omit `--seed` for an empty book.
See [web/README.md](web/README.md) for details.

## Setup and checks

Install Rust 1.92 or newer, Protocol Buffers (`brew install protobuf` on macOS),
Python 3, and Docker Desktop/Engine. Start Docker, then run from the repository root:

```sh
cargo build --workspace --locked
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
docker compose up -d
python3 scripts/smoke_test.py
```

The demo uses local RabbitMQ at port 5672 with `admin` / `pass`, and its management
API at port 15672 for duplicate-event replay and cleanup. Wait for RabbitMQ to
finish starting before invoking it. It uses unique queue names, temporary SQLite
files, and available ports, leaving existing development data alone.

## Interactive services

Use a fresh database and a new queue for each engine session. From the repository
root, set these values in **each** of three terminals, then run one service per terminal:

```sh
export APP_AMQP__CHANNEL=orders-demo-1
export APP_DATABASE__FILE="$PWD/message-persistor/demo-1.sqlite"
# Terminal 1:
cargo run --locked -p engine
# Terminal 2:
cargo run --locked -p message-persistor
# Terminal 3:
cargo run --locked -p api-gateway
```

Configuration is loaded relative to each crate, so all commands can run from the
repository root. The explicit absolute database path above avoids dependence on
working directory. The persistor creates the file and applies versioned migrations.
Both AMQP services create the queue. No SQLx CLI or compile-time database is needed.
To only initialize/migrate a database, run `./init_db.sh`; it honors
`APP_DATABASE__FILE` and otherwise uses `message-persistor/db.sqlite`.

Use the same absolute `APP_DATABASE__FILE` for gateway and persistor: the gateway
reads committed events to reconstruct and stream the order book. WAL mode allows
its read-only connection to coexist with persistence writes.

The gateway defaults to 127.0.0.1:3000 and the engine to 127.0.0.1:4000. Override
`APP_APPLICATION__PORT` per process and `APP_ENGINE__PORT` on the gateway when
needed. The engine supports its configured pair only (BTC/USD by default).

## Place and match limit orders

```sh
curl --fail -i http://127.0.0.1:3000/orders \
  -H 'Content-Type: application/json' \
  -d '{"user_id":1,"side":2,"price":10000,"quantity":100000,"base_currency":"BTC","quote_currency":"USD"}'
curl --fail -i http://127.0.0.1:3000/orders \
  -H 'Content-Type: application/json' \
  -d '{"user_id":2,"side":1,"price":10000,"quantity":100000,"base_currency":"BTC","quote_currency":"USD"}'
```

Side 1 is buy; side 2 is sell. With the configured integer scales these represent
0.001 BTC at USD 100.00 per BTC. On a fresh engine, sell order 1 is maker and buy
order 2 is taker. Both return `202 Accepted`, acknowledging only gateway enqueueing.
Matching acceptance and persistence must be checked in logs and SQLite.

To cancel a resting order, first place it at a non-crossing price, then send its
engine-assigned ID (visible in engine logs):

```sh
curl --fail -i -X DELETE http://127.0.0.1:3000/orders \
  -H 'Content-Type: application/json' -d '{"order_id":3}'
```

The persistor retains the original accepted quantity and price. `orders.cancelled`
records cancellation; `trades` records fills and their execution prices. The orders
table is an acceptance ledger, not a live remaining-quantity order book.

## Failure and restart boundaries

- Engine state and queued commands/events are volatile. HTTP `202` does not imply
  matching, durable acceptance, or execution. There are no correlated rejection
  responses or order-status endpoint yet. Unknown currency pairs are rejected by
  the engine after gateway enqueueing.
- Order IDs restart at 1 with a fresh engine. Start each engine session with a new
  database **and** queue, as the automated demo does. Restarting the persistor alone
  is supported; restarting the engine against previous session data is not.
- Publisher failure stops the engine to avoid continuing silently without event
  delivery. Buffered events can still be lost. Confirms do not replace a durable
  engine journal; automatic reconnect/replay is not implemented.
- The persistor retries transient database failures on the current event to
  preserve ordering. Permanent invalid events are logged and negatively acknowledged
  without requeueing. There is no dead-letter queue yet.
- Each event must have a nonempty AMQP message ID. Legacy events without IDs are
  rejected. Event receipts are retained indefinitely for deduplication.
- Cancellation unlinks orders and removes empty price levels immediately. Slots
  are reused; arena capacity is retained for future orders rather than shrinking.
- Per-message channels and frame sizes are bounded. Connection count and connection
  lifetime are not yet bounded; this is a local experimental service.

## Existing databases

Versioned databases created with SQLx migrations upgrade automatically. Historical
trades receive a NULL execution price because it was never recorded. Previously
swapped maker/taker records are preserved; this migration does not infer repairs.

The database created manually during the initial investigation has no SQLx
migration history. Keep it as a historical snapshot and select a new database for
current runs. Do not run migrations blindly over an unversioned existing schema.
The demo always uses a fresh temporary database.

Stop services with Ctrl-C. Stop RabbitMQ with `docker compose stop` when finished.
The SQLite files and benchmark output are ignored by Git.

## Archiving in the dev workspace

```sh
npm run dev -- --seed --archive
```

`--archive` enables durable group commit with up to 16 already-queued commands and
no collection delay. It places a fresh archive at `.local/web-<session-id>/archive`
alongside that session's database and logs, and prints the path at startup. Session
data is retained after stopping; launches without `--resume` get a new directory. The
flag overrides inherited archive settings for the engine so an older archive is
never reused accidentally. It also works without `--seed`. Without `--archive`,
the dev script preserves the existing environment/configuration behavior (archiving
is disabled by default).

## Resuming an archived dev session

1. Start a session with `npm run dev -- --seed --archive`.
2. Wait until the workspace is live and place orders as desired.
3. Stop the workspace with Ctrl-C.
4. Run the exact `npm run dev -- --resume web-...` command printed at startup.

You can supply the session ID, a project-relative directory, or its absolute path:

```sh
# Replace SESSION_ID with the UUID from the printed session path.
npm run dev -- --resume web-SESSION_ID
npm run dev -- --resume .local/web-SESSION_ID
```

Resume automatically enables group commit (16 queued commands, zero collection
wait), reuses the same SQLite database and RabbitMQ queue, and appends to existing
logs with startup separators. It requires an existing archived dev session directly
inside this project's `.local` directory; missing files, non-archived sessions and
paths outside that directory are rejected. `--seed` is ignored with a message on
resume so the previous orders are not duplicated. The launcher starts the engine
and waits for it to acquire archive ownership and finish replay before starting
persistor/gateway consumers, so a busy archive does not start duplicate consumers.

Resume waits 10 seconds for Aerolith 0.1.0's previous heartbeat lease to expire.
An active owner's archive is never forcibly unlocked. Stop the original workspace
before resuming. Keep its archive, database and queue together; do not combine
files from different sessions. New launches without `--resume` remain isolated.

The terminal reports `Archive replay complete: restored command sequence N.`
To verify matching recovery (rather than just the UI's database replay), place a
resting order, stop, resume, then submit an opposing order that matches it. Its
remaining quantity, original order ID and FIFO position come from engine replay;
the new order gets the next ID. The gateway restores the UI from persisted events.

Resuming does not add exactly-once event recovery: a crash between a durable
command and external event persistence can still require reconciliation. Prefer
stopping after submitted orders have appeared in the live UI when demonstrating
replay. The existing [recovery boundary](docs/command-journal.md#recovery-boundary)
still applies.

## Optional engine archiving

Archiving is disabled by default. To keep the matching book across engine restarts:

```sh
APP_APPLICATION__ARCHIVE__ENABLED=true \
APP_APPLICATION__ARCHIVE__DIRECTORY=/tmp/trading-engine-archive \
cargo run -p engine
```

Use a fresh directory when enabling this for the first time. The engine checks
currency names/scaling and restores the book before opening its TCP listener.
After an abrupt termination, allow Aerolith's 10-second ownership heartbeat to
expire before restarting. A clean startup failure leaves the listener closed.

These are startup settings. Disabling archiving starts an empty ephemeral book;
re-enabling resumes the selected archive, excluding commands processed while off.
Keep the persistor/gateway history consistent with that choice. Book replay does
not resend historical output events, so crash recovery can still require external
event reconciliation. See [journal recovery limits](docs/command-journal.md).

The end-to-end archive check uses a temporary directory and restarts the engine:

```sh
python3 scripts/smoke_test.py --archive
```

For optional group commit, also set
`APP_APPLICATION__ARCHIVE__MAX_BATCH_SIZE=16` and
`APP_APPLICATION__ARCHIVE__MAX_BATCH_DELAY_US=200`. Use delay `0` to drain only
already-queued commands. Per-command sync remains the default (batch size `1`).
All grouped commands become durable before matching or event emission. See the
[journal group-commit details](docs/command-journal.md#group-commit) for replay
compatibility and recovery behavior.
