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
