# Command journal backed by aerolith-archive

Run without RabbitMQ:

```sh
cargo run -p engine --example journal_demo -- /tmp/trading-sim-aerolith-demo
```

The path is an archive directory, not a file. The example writes two buys, a sell
that fills both in FIFO order, a cancellation, and a resting sell. It closes,
reopens, and verifies restored orders. Subsequent runs restore without repeating
the commands. Use a fresh path for a fresh demonstration.

## Real engine configuration

Archiving defaults to **disabled**. Configure `engine/configuration/base.yml`:

```yaml
application:
  archive:
    enabled: true
    directory: /absolute/path/to/engine-archive
```

Or start the real server with environment overrides:

```sh
APP_APPLICATION__ARCHIVE__ENABLED=true \
APP_APPLICATION__ARCHIVE__DIRECTORY=/tmp/trading-engine-archive \
cargo run -p engine
```

Relative paths resolve against the server's working directory. Use an absolute
path when launching from different directories. An empty path is rejected when
enabled. When disabled, no archive is opened or created; the book starts empty,
with no encoding, checksum or disk I/O on its command path.

When enabled, startup opens and replays the archive **before binding TCP**. It
checks a first recording event containing a versioned market identity (currency
names and scaling factors). A mismatched market, a demo archive with no identity,
a locked directory, or recovery error prevents startup. Use a fresh directory
when first enabling server archiving; demo recordings cannot be adopted silently.

Aerolith 0.1.0 can report `DirectoryBusy` for up to 10 seconds after an abrupt
exit because it honors the previous owner's heartbeat. Wait for that lease to
expire before restarting; the engine fails startup rather than overriding ownership.

Commands with unsupported pairs or invalid wire sides are rejected before reaching
the book journal. Validly decoded place/cancel commands, including business
rejections, are durably recorded before applying them. Live events keep their
existing metadata and ordering. An archive write error stops the engine process
without emitting acceptance/fill events for that command. Normal command-channel
closure closes the archive; abrupt termination uses Aerolith recovery on restart.

Disabling archiving starts a new ephemeral book; commands processed while disabled
are not present when an older archive is re-enabled. Switching modes does not merge
histories. Treat this as a startup setting, not a live switch, and keep downstream
data consistent with the chosen book history.

### Recovery boundary

Startup replay restores matching state and order-ID counters, **not external event
delivery**. It does not republish historical accepts/fills/cancellations. A crash
between a durable command and RabbitMQ confirmation can leave the restored engine
ahead of the persistor/gateway. This feature is not an exactly-once output recovery
protocol; an outbox or sequenced output reconciliation is still needed for that.
Retries are not automatically deduplicated by client_order_id.

## Responsibilities

`aerolith-archive` 0.1.0 embedded `ArchiveStorage` owns catalog management,
segmented recordings, frame alignment, CRC32, directory ownership, and recording
recovery. No Media Driver or separate archive service is required. The wrapper
uses one recording (stream ID 44) per directory, rejects extra recordings, and
extends that recording after replay on restart.

`JournaledBook` retains application concerns: normalized protobuf book commands,
command sequence, matching semantics version, and deterministic replay through
`OrderBook`. Each command event contains (server recordings begin with a separate market-identity event):

```text
8 bytes: TSJRNL02 (application format and matching semantics version)
8 bytes: command sequence, little-endian, starting at 1
remaining bytes: protobuf WireMessage (place or cancel)
```

Aerolith supplies storage framing and checksums. The application envelope validates
its own version and contiguous sequence before applying a replayed command.
Rejected business commands are also recorded; they do not consume order IDs.
The wrapper records side, price, quantity and cancellation ID, not gateway
metadata, account state, currency settings or client correlation IDs.

## Durability and lifecycle

Both catalog and segment sync use `DataAndMetadata`. The wrapper waits for
`append_event` to succeed before mutating the book. Append failure poisons the
wrapper; reopen before further commands. A failed call can have an uncertain
commit outcome; retries are not idempotent. `close()` explicitly closes the archive
and reports storage errors. Reopening after an unclean drop delegates pending
recording recovery to Aerolith. Optional checksum-tail repair is disabled: this
wrapper does not silently opt into discarding a checksum-invalid final frame.

Replay rebuilds state without publishing external events. Book benchmarks still
measure the in-memory book. This integration does not add
snapshots, compression, retention, replication, or reliable recovered-event
publication. Those remain separate application decisions.

## Compatibility

Old `TSJRNL01` single-file journals are not accepted or automatically migrated.
Keep them and choose a new archive directory. Changing application matching rules
requires an explicit version/migration decision even if Aerolith's storage format
is unchanged. The dependency currently supports Unix (Linux/macOS).

## Verification

```sh
cargo test -p engine --test journal
```

Integration tests check FIFO/partial fills/cancellation/rejections, restored IDs,
matching outcomes across repeated restarts, and exclusive writer ownership.
Storage framing and recovery algorithms live in Aerolith rather than duplicated
byte-layout tests here.

For full HTTP/TCP/RabbitMQ/SQLite verification, build the workspace and run:

```sh
python3 scripts/smoke_test.py
python3 scripts/smoke_test.py --archive
```

The archived variant uses a temporary directory, kills/restarts the engine, and
checks that a pre-restart resting order fills afterward. The service-level Rust
tests separately check replay emits no old events, FIFO and ID continuity, disabled
mode isolation, configuration mismatches, and an event-receiver failure after commit.
Synchronous disk durability adds latency; existing book timings do not describe
archived server throughput.

## Measured server cost

The [real-engine archive benchmark](../BENCHMARKS.md#real-engine-with-command-archiving--december-11-2026)
measures TCP-to-RabbitMQ delivery with archiving enabled and disabled, including
observed latency percentiles and throughput. It also provides a reusable load
runner; the in-memory book microbenchmarks exclude these costs.

## Group commit

Per-command sync remains the default (`max_batch_size: 1`). To enable groups:

```yaml
application:
  archive:
    enabled: true
    directory: /absolute/path/to/engine-archive
    max_batch_size: 16
    max_batch_delay_us: 200
```

Environment overrides are `APP_APPLICATION__ARCHIVE__MAX_BATCH_SIZE=16` and
`APP_APPLICATION__ARCHIVE__MAX_BATCH_DELAY_US=200`. Sizes must be 1–16 and delays
0–10,000 microseconds. Archive-disabled mode ignores these settings. Size 1 skips
collection entirely; size >1 with delay 0 only drains commands already queued,
without waiting or creating a timer runtime. A positive delay waits from the first
received command until the group is full, the collection deadline expires, or
senders close. Timer resolution and scheduling can exceed the requested delay;
this is a collection policy, not an end-to-end latency guarantee.

The matching thread owns batching. It filters unsupported pairs/invalid wire
sides as before, encodes the remaining group into one Aerolith event, waits for
the durable append, and only then applies commands and emits events in original
order. Matching is not performed speculatively. The reusable collection vector
is bounded by the configured size. Channel closure flushes a partial group;
write failure stops processing before applying any command in that group.

Aerolith 0.1.0 has no explicit batched append/flush API. The application therefore
uses a bounded group envelope that fits a single embedded frame:

```text
8 bytes: TSJGRP01
8 bytes: first command sequence (little-endian)
4 bytes: command count (2–16)
repeated: 4-byte protobuf length, then protobuf command bytes
```

A one-command group uses the original `TSJRNL02` envelope. CRC32 protects the
entire Aerolith frame, including all commands. Normally there is one synchronized
data append per group; term/segment rollover may require additional storage
operations. Replay validates the entire group envelope before applying commands.
New code reads mixed single/group recordings and permits switching policies on
restart. Older binaries that only know `TSJRNL02` cannot replay grouped records.

A group is a durability unit, not an all-or-nothing business transaction: rejected
orders do not roll back other commands. After a successful group append, **all**
commands in it are committed, even if the process crashes while applying or
publishing the first command. Replay applies all of them. The external output
reconciliation gap described above still applies and can cover a whole group.
Corrupt/torn frames follow Aerolith recovery rules; checksum-tail repair remains
disabled. This implementation does not claim new power-loss atomicity guarantees.

Group integration tests cover policy changes in one archive, exact event/FIFO
behavior, invalid/rejected commands, partial groups, idle connections, and
committed later commands surviving failure of the first event delivery. Journal
unit tests cover malformed group envelopes and the maximum supported values.

The [group-commit benchmark](../BENCHMARKS.md#group-commit-comparison--december-11-2026)
compares both collection policies against per-command sync and archive-off on the
real TCP-to-RabbitMQ path. For this workload, size 16 with **delay 0** gave the
useful balance: sharing sync work with a pipeline without adding an idle wait.
Per-command sync remains the default; select this policy explicitly to try it.

## Dev-session replay walkthrough

`npm run dev -- --seed --archive` prints a resume command. Stop the workspace,
then run `npm run dev -- --resume` with that session ID or directory. The launcher
reuses the archive, database and queue, skips reseeding, preserves logs, and prints
the restored engine command sequence. See [the complete walkthrough](../LOCAL_RUN.md#resuming-an-archived-dev-session).
