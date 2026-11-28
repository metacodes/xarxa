//! Cost per packet when a consumer keeps an entire burst before releasing it.
use std::hint::black_box;
use std::time::Instant;
use xarxa::{Pool, StaticPool};

static POOL: StaticPool<1514, 64, 4> = StaticPool::new();

fn main() {
    const ITERATIONS: usize = 100_000;
    for burst in [1, 8, 24, 48] {
        let mut held = Vec::with_capacity(burst);
        let start = Instant::now();
        for _ in 0..ITERATIONS {
            for _ in 0..burst {
                assert!(black_box(&POOL).has_free(2));
                held.push(black_box(&POOL).alloc().unwrap());
            }
            held.clear();
        }
        let ns = start.elapsed().as_nanos() as f64 / (ITERATIONS * burst) as f64;
        println!("{burst},{ns}");
    }
}
