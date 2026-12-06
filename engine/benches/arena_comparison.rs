//! Focused regression comparison. Only this target compiles the frozen lazy book.
#[path = "support/lazy_book.rs"]
mod lazy_book;
use criterion::{BatchSize, BenchmarkId, Criterion, black_box, criterion_group, criterion_main};
use engine::{book::OrderBook, messages::trading::Side};
use std::time::Duration;

trait Book: Default {
    fn add(&mut self, side: Side, price: u64, quantity: u64) -> usize;
    fn cancel(&mut self, id: u64);
}
impl Book for OrderBook {
    fn add(&mut self, side: Side, price: u64, quantity: u64) -> usize {
        self.add_limit_order(side, price, quantity).unwrap().1.len()
    }
    fn cancel(&mut self, id: u64) {
        self.cancel_order(id).unwrap();
    }
}
impl Book for lazy_book::OrderBook {
    fn add(&mut self, side: Side, price: u64, quantity: u64) -> usize {
        self.add_limit_order(side, price, quantity).unwrap().1.len()
    }
    fn cancel(&mut self, id: u64) {
        self.cancel_order(id).unwrap();
    }
}
fn prefix<B: Book>(count: usize, distinct: bool, cancel: bool) -> B {
    let mut book = B::default();
    for i in 0..count {
        book.add(Side::Sell, 100 + if distinct { i as u64 } else { 0 }, 1);
    }
    book.add(Side::Sell, 100 + if distinct { count as u64 } else { 0 }, 1);
    if cancel {
        for id in 1..=count as u64 {
            book.cancel(id);
        }
    }
    book
}
fn run<B: Book>(c: &mut Criterion, implementation: &str) {
    let mut group = c.benchmark_group("arena_compare/prefix");
    for count in [0, 1000, 10000] {
        group.bench_with_input(BenchmarkId::new(implementation, count), &count, |b, &n| {
            b.iter_batched_ref(
                || prefix::<B>(n, false, true),
                |book| black_box(book.add(Side::Buy, black_box(100), black_box(1))),
                BatchSize::PerIteration,
            );
        });
    }
    group.finish();
    let mut group = c.benchmark_group("arena_compare/empty_levels");
    group.bench_function(BenchmarkId::new(implementation, 10000), |b| {
        b.iter_batched_ref(
            || prefix::<B>(10000, true, true),
            |book| black_box(book.add(Side::Buy, black_box(10100), black_box(1))),
            BatchSize::PerIteration,
        );
    });
    group.finish();
    for distinct in [false, true] {
        let scenario = if distinct {
            "cancel_distinct_levels"
        } else {
            "cancel_same_level"
        };
        let mut group = c.benchmark_group(format!("arena_compare/{scenario}"));
        group.bench_function(BenchmarkId::new(implementation, 10000), |b| {
            b.iter_batched_ref(
                || prefix::<B>(10000, distinct, false),
                |book| {
                    for id in 1..=10000 {
                        book.cancel(black_box(id));
                    }
                },
                BatchSize::PerIteration,
            );
        });
        group.finish();
        let scenario = if distinct {
            "cancel_then_match_levels_lifecycle"
        } else {
            "cancel_then_match_lifecycle"
        };
        let mut group = c.benchmark_group(format!("arena_compare/{scenario}"));
        group.bench_function(implementation, |b| {
            b.iter_batched_ref(
                || prefix::<B>(10000, distinct, false),
                |book| {
                    for id in 1..=10000 {
                        book.cancel(black_box(id));
                    }
                    black_box(book.add(
                        Side::Buy,
                        black_box(if distinct { 10100 } else { 100 }),
                        black_box(1),
                    ))
                },
                BatchSize::PerIteration,
            );
        });
        group.finish();
    }
    let mut group = c.benchmark_group("arena_compare/full_match");
    group.bench_function(implementation, |b| {
        b.iter_batched_ref(
            || {
                let mut book = B::default();
                for i in 0..1000 {
                    book.add(Side::Buy, 9999 - i, 10);
                    book.add(Side::Sell, 10001 + i, 10);
                }
                book
            },
            |book| black_box(book.add(Side::Buy, black_box(10001), black_box(10))),
            BatchSize::PerIteration,
        );
    });
    group.finish();
    for anchor in [false, true] {
        let scenario = if anchor {
            "churn_with_live_anchor"
        } else {
            "churn_without_matching"
        };
        let mut group = c.benchmark_group(format!("arena_compare/{scenario}"));
        group.bench_function(implementation, |b| {
            b.iter_batched_ref(
                || {
                    let mut book = B::default();
                    if anchor {
                        book.add(Side::Sell, 100, 1);
                    }
                    book
                },
                |book| {
                    let start = if anchor { 2 } else { 1 };
                    for id in start..start + 10000 {
                        book.add(Side::Sell, black_box(100), black_box(1));
                        book.cancel(black_box(id));
                    }
                },
                BatchSize::PerIteration,
            );
        });
        group.finish();
    }
}
fn comparison(c: &mut Criterion) {
    if std::env::var_os("ARENA_FIRST").is_some() {
        run::<OrderBook>(c, "arena");
        run::<lazy_book::OrderBook>(c, "lazy");
    } else {
        run::<lazy_book::OrderBook>(c, "lazy");
        run::<OrderBook>(c, "arena");
    }
}
criterion_group! {
    name = benches;
    config = Criterion::default().sample_size(20).warm_up_time(Duration::from_millis(500)).measurement_time(Duration::from_secs(1));
    targets = comparison
}
criterion_main!(benches);
