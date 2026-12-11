# Order-book benchmarks

The production book uses eager cancellation with reusable arena slots. Two Criterion
targets are retained: normal operations, and a focused comparison with the frozen
lazy baseline (benchmark-only code).

## Run

```sh
cargo bench -p engine --bench orderbook_benchmark --locked
cargo bench -p engine --bench arena_comparison --locked -- --save-baseline arena-current
python3 scripts/summarize_arena_bench.py > /tmp/arena-comparison.csv
```

Criterion writes HTML to `target/criterion/report/index.html` and estimates under
`target/criterion/<scenario>/<baseline>/`. Set `ARENA_FIRST=1` on the comparison
command to reverse implementation order. Use a new baseline name for a fresh run,
and pass the same `--baseline` name to the exporter. Dependencies and protoc are
needed; RabbitMQ, SQLite services, and the frontend are not.

## What is measured

Normal-operation fixtures contain 1,000 bid levels (9999 down to 9000) and 1,000 ask
levels (10001 up to 11000), each with one order of quantity 10:

| Scenario | Timed operation |
| --- | --- |
| No match | Buy 10 at 9000; append to an existing bid level |
| Full match | Buy 10 at 10001; consume one resting ask |
| Walk the book | Buy 50 at 10005; consume five ask levels |
| Partial fill | Buy 5 at 10001; leave 5 on the resting ask |
| Cancellation | Cancel resting order 1 and reclaim its slot/empty price level |

`iter_batched_ref` excludes fixture creation and book destruction. Inputs are
black-boxed and books mutate in place. Fixtures are recently constructed; no
cold-cache behavior is claimed. Normal Criterion defaults are 100 samples, a 3 s
warmup, and 5 s target measurement per case. The comparison uses 20 samples, a
500 ms warmup, and 1 s target measurement over 22 cases.

The comparison covers cancelled prefixes, cancelled price levels, cancellation
itself, directly timed cancel-plus-match lifecycles, a normal full match, and churn
with/without a live anchor. See the [design, tests, and benchmark guide](docs/arena-cancellation-comparison.md)
for exact boundaries and why cancellation can cost more while matching spikes
shrink. The legacy implementation is never linked into the matching service.

## Recorded comparison

Recorded December 5, 2026: Apple M4, 10 logical CPUs, 24 GiB; macOS 26.5
(25F71), aarch64-apple-darwin; rustc 1.92.0 (`ded5c06cf`, LLVM 21.1.3), Criterion
0.5.1, optimized Cargo bench profile. Commands above were run with `--offline` and
already fetched dependencies. The comparison ran lazy-first, then arena; normal
benchmarks ran afterward. Tests/build jobs were not run alongside timed suites.

| Timed operation | Lazy (µs) | Production arena (µs) |
| --- | ---: | ---: |
| Match after 10,000 same-price cancellations | 100.540 | 0.044 |
| Match across 10,000 cancelled price levels | 496.542 | 0.050 |
| Cancel 10,000 at a surviving price | 310.282 | 273.845 |
| Cancel 10,000 distinct price levels | 264.491 | 510.309 |
| Cancel then match, same price | 408.067 | 271.407 |
| Cancel then match, distinct prices | 758.131 | 511.733 |
| One-maker full match | 0.139 | 0.047 |
| 10,000 insert/cancel cycles, emptying level | 388.265 | 291.146 |
| 10,000 insert/cancel cycles, live anchor | 376.426 | 221.035 |

[Current comparison CSV](benchmarks/2026-12-05-arena-comparison.csv) retains all 22
point estimates and 95% estimate confidence intervals. The [curated pre-migration
comparison](benchmarks/2026-12-04-arena-comparison.csv) keeps the same cases from the
original experiment, including its reversed-order pass and anchored-churn control.
Only those important historical cases were retained, not all intermediate sweeps.
Moving the frozen baseline into the benchmark crate changes its compilation
context; do not interpret differences between the two dates as a controlled
regression/improvement in the algorithms.

The important finding is elimination of deferred cleanup. Total lifecycle cost
and cancellation itself must also be inspected: arena cancellation at distinct
prices costs more upfront in this run. Historical runs also included slower
empty-level churn; current timings differ. These are workload- and environment-
dependent results, not a claim that eager cancellation always wins.

Normal production-book estimates, nanoseconds:

| Operation | Point estimate | Criterion 95% interval |
| --- | ---: | ---: |
| No match | 34.551 | 34.193–34.986 |
| Full match | 49.257 | 48.685–49.930 |
| Five-level walk | 218.142 | 217.171–219.225 |
| Partial fill | 23.627 | 23.214–24.190 |
| Cancellation | 68.463 | 68.087–68.968 |

Results are local in-process estimates, not production p95/p99 latency or
HTTP-to-database throughput. Estimate confidence intervals are not latency
percentiles. CPU frequency, cache state, allocator behavior, and background apps
were not controlled; repeat on a quiet machine before drawing conclusions.
No allocation profiling or RSS comparison was performed.

Earlier README timings included destruction of the entire 2,000-order book in the
timed closure. They are not comparable and are not evidence of a matching speedup.

## Storage module extraction — December 6, 2026

A short local before/after check compared the integrated arena book with the
extracted `Arena<T>` and `LinkedQueues<T>` modules. Both use eager cancellation.
Criterion used 20 samples, 0.3-second warmup and 1-second measurement per case;
setup and final destruction remain outside the timer.

| Operation | Before (ns) | After (ns) | Change |
| --- | ---: | ---: | ---: |
| No match | 36.64 | 33.90 | −7.5% |
| Full match | 53.85 | 63.25 | +17.4% |
| Five-level walk | 229.94 | 237.05 | +3.1% |
| Partial fill | 23.60 | 24.39 | +3.3% |
| Cancellation | 70.56 | 71.76 | +1.7% |

[Estimates and confidence intervals](benchmarks/2026-12-06-storage-extraction.csv).
The extraction improves encapsulation; this check does not establish a universal
performance improvement. Single-maker full matching was about 9.4 ns slower in
this run. Small helper inlining was explored before the final measurement, so
these are development measurements rather than an unbiased statistical study.
Longer repeated runs would be needed to characterize the differences reliably.
The earlier lazy-versus-arena CSV predates this extraction.

## Real engine with command archiving — December 11, 2026

Environment: Apple M4, 24 GiB RAM, macOS 26.5 (25F71), aarch64;
rustc 1.92.0, optimized release profile; Aerolith Archive 0.1.0 and local
Docker RabbitMQ 3.13.7 (`rabbitmq:3-management`, image ID
`sha256:e582c0bc7766f3342496d8485efb5a1df782b5ce3886ad017e2eaae442311f69`).
Archives and logs were on the host APFS filesystem under the OS temporary
directory, not a RAM disk. No builds or other benchmark jobs ran during collection.

`engine/examples/engine_load.rs` launches the real optimized engine binary and
compares archive off/on through TCP input and RabbitMQ output. It does not call
`OrderBook` or the matching loop directly. The gateway, SQLite persistor and UI
are excluded. RabbitMQ must be running locally with the repository's default
admin/pass credentials and ports. No other service consumes the isolated queues.

Reproduce from the repository root:

```sh
docker compose up -d
cargo build -p engine --release --bin engine --example engine_load --locked
target/release/examples/engine_load target/release/engine 400 3 > /tmp/engine-archive-throughput.csv
```

Arguments are engine binary path, measured five-command cycles per run, and
repetitions. The defaults are the values above. Each run creates a new server,
archive directory and durable RabbitMQ queue and removes them afterward. A
200-command warmup precedes 2,000 measured commands. Startup, archive creation,
workload preparation, warmup and shutdown are outside the measured interval.
Runs execute sequentially, with mode order reversed in the second repetition.
Normal per-command engine INFO logging remains enabled and goes to a temporary
file in both modes. TCP_NODELAY is enabled on the load generator connection.

Each cycle performs these commands, at price 100:

1. Buy 10 (rests).
2. Sell 4 (partially fills the buy).
3. Sell 6 (fully fills the remainder).
4. Buy 7 (rests).
5. Cancel that last buy.

Thus 80% are new orders and 20% cancellations, generating seven events per five
commands. The book returns to empty every cycle: this is a small-book workload,
not a deep-book capacity test. Every output payload, order ID, quantity and fill
is checked against the expected result, including during warmup. Both modes run
the same commands. Archive-on uses the existing CRC32 and `DataAndMetadata` sync
policies and completes each append before matching; no batching is added.

Two closed-loop concurrency levels are measured: one outstanding command, and a
maximum of 32. A slot becomes available when all expected events for that command
arrive. Latency runs from immediately before the TCP write to receipt/decoding of
the command's final event at the benchmark RabbitMQ consumer. It includes socket
I/O, engine queues, matching, event construction, broker delivery, and archive
encoding/checksum/sync when enabled. It excludes time waiting for a free admission
slot. The benchmark consumer uses automatic acknowledgements (`no_ack`); the real
engine still publishes persistent messages and waits for publisher confirms. The
consumer can observe an event before the publisher receives its confirm: these
latencies measure delivery, not an independent guarantee of durable commit.

Throughput is completed commands divided by measured wall time, including initial
pipeline fill and final drain. New orders/sec is 0.8 times commands/sec for this
mix. Percentiles use nearest-rank observed samples, not Criterion estimate
confidence intervals. A full HTTP-to-database measurement would have a different
boundary. Closed-loop results do not characterize overload or an open-loop SLA;
with 32 outstanding requests, queueing is deliberately included in latency.

Results below are medians of three per-run values, including medians of the
per-run latency percentiles (not pooled percentiles):

| Outstanding commands | Archive | Commands/sec | p50 (ms) | p95 (ms) | p99 (ms) |
| --- | --- | ---: | ---: | ---: | ---: |
| 1 | off | 4,020 | 0.199 | 0.375 | 0.408 |
| 1 | on | 195 | 5.059 | 6.819 | 8.305 |
| 32 | off | 4,220 | 7.549 | 8.184 | 8.819 |
| 32 | on | 261 | 122.516 | 130.522 | 135.478 |

[Raw results](benchmarks/2026-12-11-engine-archive-throughput.csv) retain each
run's duration, throughput, mean, p50, p95, p99 and maximum. There are 6,000
measured commands per mode/window, 24,000 total plus 2,400 warmup commands.

Per-command durable archiving reduced observed throughput by 95.1% at window 1
and 93.8% at window 32 (about 20.6× and 16.2× slower, respectively). At window 1,
median latency increased from 0.199 ms to 5.059 ms. These compare complete modes,
including encoding, CRC and storage; no isolated syscall profiling was performed.
The pipeline improves archived throughput to about 261 commands/sec but median
latency reaches about 123 ms because commands wait behind earlier writes.

The archive-off ceiling also includes the real engine's serial RabbitMQ publisher
confirm path, so this is not an in-memory matching capacity measurement. These
results cannot be compared directly with the nanosecond book microbenchmarks.
They measure the current synchronous durability policy; group commit would be a
different policy/implementation requiring its own benchmark and correctness work.

This is a short local comparison, not a production capacity or latency SLA. The
load generator, engine and Docker broker share the host, and CPU affinity, frequency,
background activity, SSD cache, and thermal state are uncontrolled. `sync_all` is
the configured OS/filesystem synchronization primitive, not an independently
verified hardware power-loss guarantee. No power-loss or long-duration overload
test was performed.

## Group-commit comparison — December 11, 2026

The same real-engine load runner can compare four policies:

```sh
cargo build -p engine --release --bin engine --example engine_load --locked
target/release/examples/engine_load target/release/engine 400 3 group > /tmp/engine-group-commit.csv
```

CSV `archive` labels are `off`, `on` (per-command sync), `group16_0us` (drain up
to 16 queued commands without waiting), and `group16_200us` (up to 16 with a
200 µs collection deadline). The per-command mode is explicitly pinned to size
1, so inherited batch settings cannot change its behavior. Defaults remain the
previous off/on comparison if the final `group` argument is omitted.

All boundaries, workload, validation, warmup, logging, synchronization strength,
host and broker settings match the real-engine benchmark above. The runner
rotates mode order between repetitions. New runs use fresh archives; results
compare all modes in this run rather than treating the earlier CSV as a control.
No build/test work runs concurrently with the timed collection. Each of the
eight mode/window combinations gets three runs of 2,000 measured commands plus
200 warmup commands per run (48,000 measured commands total).

Group mode does not merely acknowledge writes before syncing: the entire group
is durably appended before matching any command in it. Groups use one Aerolith
frame, with application-envelope overhead; a single-command group retains the
old record format. At window 1 there is no opportunity to amortize writes. The
positive-delay policy can add latency under light traffic, including timer
rounding/scheduling. At window 32, commands can share synchronization work.

Medians of three per-run values (including median per-run percentiles):

| Outstanding | Archive policy | Commands/sec | p50 (ms) | p95 (ms) | p99 (ms) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | off | 3,990 | 0.201 | 0.378 | 0.405 |
| 1 | on | 181 | 5.443 | 7.272 | 8.393 |
| 1 | group16_0us | 191 | 5.133 | 6.960 | 8.102 |
| 1 | group16_200us | 140 | 7.075 | 9.121 | 10.142 |
| 32 | off | 4,390 | 7.332 | 7.745 | 8.289 |
| 32 | on | 271 | 119.439 | 129.483 | 131.623 |
| 32 | group16_0us | 5,183 | 6.029 | 6.774 | 9.498 |
| 32 | group16_200us | 4,869 | 6.119 | 8.355 | 9.238 |

[Per-run CSV](benchmarks/2026-12-11-engine-group-commit.csv). At window 1, immediate
draining still writes one command at a time: the similar results provide no
evidence of an amortization benefit. The positive-delay policy worsens latency
and throughput under that workload. Timer resolution and scheduling mean a
200 µs collection setting does not imply only 200 µs of added observed latency.

At window 32, group commit removes most of the per-command sync bottleneck.
Immediate draining improved median throughput 19.1× over per-command sync,
with p50 latency 95.0% lower and p99 92.8% lower at window 32. The 200 µs
policy improved throughput 18.0× but added no benefit over immediate draining
in this run.

Actual group sizes and syscall counts were not instrumented; the policy is a
maximum of 16, not a claim that every group contained 16 commands. Rates also
depend on the serial publisher-confirm path. Grouped throughput in this run
exceeded the archive-off reference; batching changes event burst timing and the
whole pipeline is being measured. This is not evidence that durable writes are
inherently faster than memory, and no isolated broker/scheduler profiling was
performed. Treat the modes as whole-server policies for this workload.

The immediate-drain policy offers the useful tradeoff demonstrated here: share
writes when commands are queued, without deliberately waiting for more commands
at low traffic. Per-command sync remains the default. Existing power-loss,
external event recovery, closed-loop load and local-machine limitations apply.
