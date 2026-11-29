//! Entry point for the upstream workloads on an in-memory TAP and peer.
#![allow(dead_code)]

mod bench;
mod eth;
mod faketap;
mod peer;
use std::sync::LazyLock;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;

static START: LazyLock<Instant> = LazyLock::new(Instant::now);
fn now_micros() -> i64 {
    START.elapsed().as_micros() as i64
}

mod clock {
    pub use std::time::Duration;

    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    pub struct Instant(Duration);
    impl Instant {
        pub fn now() -> Self {
            Self(Duration::from_micros(super::now_micros() as u64))
        }
        pub fn from_ticks(ticks: u64) -> Self {
            Self(Duration::from_micros(ticks))
        }
    }
    impl std::ops::Sub for Instant {
        type Output = Duration;
        fn sub(self, other: Self) -> Duration {
            self.0 - other.0
        }
    }
    impl std::ops::Add<Duration> for Instant {
        type Output = Self;
        fn add(self, duration: Duration) -> Self {
            Self(self.0 + duration)
        }
    }
}

fn peer_bytes() -> u64 {
    if cfg!(feature = "bench-tcp-tx") { &peer::TCP_BYTES } else { &peer::UDP_BYTES }.load(Relaxed)
}

fn counters() -> [u64; 5] {
    use faketap::*;
    [&READS, &EMPTY_READS, &WRITES, &FULL_WRITES, &peer::RETRANSMITS].map(|c| c.load(Relaxed))
}

static MARK: std::sync::Mutex<[u64; 5]> = std::sync::Mutex::new([0; 5]);

/// Called when the measured window starts.
fn mark() {
    *MARK.lock().unwrap() = counters();
}

/// Called when the measured window ends, after the `sample` line.
fn finish() -> ! {
    let start = *MARK.lock().unwrap();
    let end = counters();
    let [reads, empty, writes, full, retransmits] = std::array::from_fn(|i| end[i] - start[i]);
    println!("calls {reads} {empty} {writes} {full} {retransmits}");
    std::process::exit(0)
}

include!("addresses.rs");

fn main() {
    peer::spawn();
    bench::run(eth::Ethernet::new());
}
