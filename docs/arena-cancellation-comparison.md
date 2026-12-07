# Eager cancellation: implementation and retained comparison

The matching service now uses the standard-library-only arena book in
[`engine/src/book.rs`](../engine/src/book.rs). The former lazy implementation is
frozen in [`engine/benches/support/lazy_book.rs`](../engine/benches/support/lazy_book.rs)
and compiled only by the comparison benchmark. There is one production book.

## Modules and interfaces

| Module | Owns | Interface exercised by its tests |
| --- | --- | --- |
| [`arena.rs`](../engine/src/arena.rs) | Occupied/vacant slots, free-list reuse, value lifetime | Insert, get/mutate, remove |
| [`indexed_queue.rs`](../engine/src/indexed_queue.rs) | Multiple FIFO queues sharing an arena; owner identity and all links | Append, front/get/mutate, arbitrary remove, empty check |
| [`book.rs`](../engine/src/book.rs) | Price maps, crossing rules, fills, quantities, order IDs | Place, cancel, order lookup, best prices, active order copies |

Queue descriptors live at price levels like collection values. Entry handles are
opaque; the book never reads head/tail, neighbouring indices, vacant slots, or the
free-list head. Empty price levels remain the book's responsibility. The storage
interface is concrete/generic over its payload, not a trait-object framework.

A queue identity stored with each node rejects removal through a different queue
in the same storage. Descriptors and handles belong to their originating storage;
drain a descriptor before discarding it. Queue descriptors cannot be cloned.
Indices use a nonzero internal representation so optional links need no separate
null discriminant; the book does not depend on that layout.

The arena keeps an embedded free list. Releasing a slot does not allocate another
free-list entry. Partial fills remain at the queue head; residual takers append at
the tail. Arena growth may allocate/copy and retains peak capacity. Queue unlinking
is constant neighbour work, but cancellation still includes expected hash work
and O(log P) price-tree lookup/removal. This is not a hard real-time allocator.

No raw pointers, unsafe code, arena dependency, or per-order reference-counted
ownership are used. Plain handles are not generation checked: they expire on
removal, and after reuse could identify another occupant. They stay inside the
book/storage implementation; API clients use monotonically assigned order IDs.
Revisit generation checking before exposing handles or caching them externally.

## Separate correctness tests

Arena tests use strings and drop-counted values, independently of orders:

- Insert, mutable access, removal, vacant lookup, and double removal.
- Repeated and fragmented slot reuse before growth; live values survive growth.
- Removed/replaced/remaining values are each dropped exactly once.

Queue tests use integers/strings, independently of matching:

- Empty/single-entry queues, append, mutable access, drain, and refill.
- Head/middle/tail removal preserves every survivor's FIFO order before a new tail.
- Every removal permutation of four entries, followed by clean refill.
- Queue isolation and foreign-queue removal rejection.
- Fragmented reuse and growth while another queue remains live.
- 10,000 deterministic mixed operations across three queues compared to independent
  vector models, with link and arena invariants checked after every operation.

The arena free-list and queue-link diagnostics are compiled only for tests. They
are neither called by matching nor exposed through `OrderBook`.

Book tests retain price/time priority, maker execution price, partial-fill and
cancellation semantics, residual quantities, empty-level cleanup, stale external
order-ID behavior, invalid inputs, maximum numeric values, ID exhaustion, and
trade-buffer isolation. Its 16,000-command comparison checks trades and active
orders against an independent vector model; it makes no assertions about slots,
capacity, or free lists.

The matching-service test checks command/event ordering, correlation IDs, FIFO
after partial cancellation, and invalid input. The system smoke test checks HTTP,
protobuf/TCP, RabbitMQ, persistence, SSE, and progress using the same book.

Run storage and domain suites separately:

```sh
cargo test -p engine arena::tests
cargo test -p engine indexed_queue::tests
cargo test -p engine --test order_book
```

## Retained benchmarks

`orderbook_benchmark` measures normal insertion, full/partial fills, a five-level
walk, and cancellation on the production book.

`arena_comparison` keeps 22 cases (11 per implementation):

- Next match behind 0, 1,000, or 10,000 cancelled same-price orders.
- Next match across 10,000 cancelled price levels.
- Cancel 10,000 orders at one price or across distinct prices.
- Cancel those orders and match one live order, timing the entire sequence.
- One-maker matching in a 2,000-order book.
- 10,000 insert/cancel cycles, either emptying the level each time or keeping a
  live anchor so the level stays open.

All helpers are monomorphized, not trait objects. `iter_batched_ref` with
`BatchSize::PerIteration` excludes setup and final book destruction. Cancellation
is outside the timer for next-match cases, and inside it for cancellation/lifecycle
cases. The cancelled-node destruction *inside lazy matching* is intentionally
measured. Both books receive identical commands and start without reservations.

This compares complete implementations, not unlinking alone. Arena ownership and
avoiding allocation for fully executed takers also affect normal matching. Read
next-match and total-lifecycle results together: work can move to cancellation
without vanishing. Empty-every-cycle churn can be slower because eager removal
recreates the price level each time; the live-anchor control exposes that workload
sensitivity. Storage reuses peak capacity; no RSS/allocator-byte saving is claimed.

## Current measurements

See [BENCHMARKS.md](../BENCHMARKS.md) and its linked current CSV for the recorded
machine, estimates, confidence intervals, and commands. The older exploratory
samplers, sweep plots, and duplicate reports were removed after the migration;
the focused comparison retains the evidence needed to revisit the decision.

## Further reading

- [Rust collection complexity and layout trade-offs](https://doc.rust-lang.org/std/collections/index.html).
- [Vec storage/reallocation guarantees](https://doc.rust-lang.org/std/vec/struct.Vec.html#guarantees).
- [Generational arena's stale-handle / ABA explanation](https://docs.rs/generational-arena/latest/generational_arena/#what-why).
