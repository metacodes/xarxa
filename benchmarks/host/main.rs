//! Entry point for the upstream workloads on a Linux TAP device.
#![allow(dead_code)]

mod bench;
mod eth;
use std::sync::LazyLock;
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

/// The peer counts bytes after reading them from the socket. Take snapshots
/// at the same two boundaries as the meter for transmissions to the peer.
fn peer_bytes() -> u64 {
    use std::io::Read;
    let mut stream = std::os::unix::net::UnixStream::connect("/tmp/xarxa-perf.sock").unwrap();
    let mut bytes = [0; 16];
    stream.read_exact(&mut bytes).unwrap();
    let index = if cfg!(feature = "bench-tcp-tx") { 0 } else { 8 };
    u64::from_le_bytes(bytes[index..index + 8].try_into().unwrap())
}

include!("addresses.rs");

#[cfg(not(feature = "gso"))]
fn main() {
    bench::run(eth::Ethernet::new());
}

#[cfg(feature = "gso")]
fn main() {
    use std::os::fd::AsFd;
    use xarxa::wire::{EthernetAddress, HardwareAddress};
    let file = std::io::stdin().as_fd().try_clone_to_owned().unwrap().into();
    let addr = HardwareAddress::Ethernet(EthernetAddress(MAC_ADDR));
    let device = xarxa::driver_impls::TunTapDriver::from_file_with_vnet_header(file, addr, 1514).unwrap();
    bench::run(device);
}
