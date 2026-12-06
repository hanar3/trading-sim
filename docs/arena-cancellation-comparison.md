# Eager cancellation: implementation and retained comparison

The matching service now uses the standard-library-only arena book in
[`engine/src/book.rs`](../engine/src/book.rs). The former lazy implementation is
frozen in [`engine/benches/support/lazy_book.rs`](../engine/benches/support/lazy_book.rs)
and compiled only by the comparison benchmark. There is one production book.

## Structure and safety

- A shared `Vec<Slot>` stores occupied orders or a vacant slot's next-free index.
- Each price level has a head and tail; orders carry previous/next indices.
- The order-ID hash index resolves the current slot on each public operation.
- Cancellation and maker completion repair every neighbour/level/index reference
  before returning the slot to the free list. Empty price levels are removed.
- Partial fills stay at the head. A residual taker appends at the tail; a fully
  executed taker never allocates a slot. Reused slot numbers do not determine FIFO.
- Integer indices survive vector reallocation because insertion does not shift
  existing slots. Growth can still allocate/copy; capacity is retained for reuse.

No raw pointers, unsafe code, arena dependency, or per-order `Rc<RefCell<_>>` is
used in production. Unlinking itself is constant neighbour work, but full
cancellation includes expected hash operations and O(log P) price-tree work.
This does not claim fixed-capacity or hard real-time operation.

Slot indices remain private. Public lookups return order copies, not reusable
handles. Plain indices require all links/indexes to be repaired before reuse;
there is no generation check to detect an arbitrary stale slot. Add generations
before exposing handles or retaining them in external caches.

## Tests worth keeping

The public book suite exercises:

| Behavior | What protects it |
| --- | --- |
| Empty queue / sole-order removal | Best prices, lookup, storage state, invariant check |
| Append and FIFO on both sides | Exact maker IDs and execution sequence |
| Head, middle, tail, and all four-order removal permutations | Surviving queue order and clean refill |
| Best and non-best price-level removal | Correct next price and preserved opposite side |
| Partial fill, partial-fill cancellation, full maker removal | Exact quantities, prices, residuals, and next FIFO maker |
| Free-list reuse across sides/prices | 10,000 churn cycles reuse one slot |
| Fragmented reuse, free-list exhaustion, vector growth | No unnecessary capacity growth while vacancies exist; subsequent FIFO remains valid |
| Old cancelled/filled IDs | Cannot cancel a new occupant after reuse |
| Invalid input / ID exhaustion / numeric boundaries | No unintended state/ID changes; maximum supported values match |
| Trade-buffer reuse | No previous fills leak into subsequent orders |
| Mixed trading operations | 16,000 deterministic commands compared with an independent vector model |

`validate()` checks live/free slot coverage, cycles, reciprocal links, head/tail,
price/side membership, positive quantities, and ID-index consistency. Tests call
it after operations; matching never pays for this diagnostic.

The service-level test feeds actual commands into `matching_engine_loop` and checks
acceptance-before-trade ordering, correlation IDs, cancellation, partial fills,
FIFO after reuse, and continued operation after invalid input. The system smoke
test additionally checks HTTP, protobuf/TCP, RabbitMQ, persistence, SSE, and progress.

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
