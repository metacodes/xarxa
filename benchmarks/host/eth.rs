//! Linux TAP adapter. The runner passes the open, nonblocking TAP as stdin.
#[cfg(not(feature = "stack-lwip"))]
use std::fs::File;
#[cfg(not(feature = "stack-lwip"))]
use std::io::{self, Read, Write};
#[cfg(not(feature = "stack-lwip"))]
use std::os::fd::AsFd;

pub mod stats {
    pub static TX_FULL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
}

pub struct Ethernet<const TX: usize, const RX: usize> {
    #[cfg(not(feature = "stack-lwip"))]
    tap: File,
    #[cfg(feature = "stack-xarxa")]
    buffer: Option<xarxa::driver::DriverBuf>,
    #[cfg(feature = "stack-smoltcp")]
    rx: [u8; 1514],
    #[cfg(feature = "stack-smoltcp")]
    tx: [u8; 1514],
    #[cfg(all(feature = "stack-smoltcp", feature = "bounded-rx"))]
    pub rx_left: usize,
}

impl<const TX: usize, const RX: usize> Ethernet<TX, RX> {
    pub fn new() -> Self {
        Self {
            #[cfg(not(feature = "stack-lwip"))]
            tap: File::from(io::stdin().as_fd().try_clone_to_owned().unwrap()),
            #[cfg(feature = "stack-xarxa")]
            buffer: None,
            #[cfg(feature = "stack-smoltcp")]
            rx: [0; 1514],
            #[cfg(feature = "stack-smoltcp")]
            tx: [0; 1514],
            #[cfg(all(feature = "stack-smoltcp", feature = "bounded-rx"))]
            rx_left: RX,
        }
    }
}

#[cfg(not(feature = "stack-lwip"))]
fn read(tap: &mut File, buffer: &mut [u8]) -> Option<usize> {
    match tap.read(buffer) {
        Ok(len) => Some(len),
        Err(err) if err.kind() == io::ErrorKind::WouldBlock => None,
        Err(err) => panic!("TAP read: {err}"),
    }
}

#[cfg(not(feature = "stack-lwip"))]
fn write(tap: &mut File, buffer: &[u8]) -> bool {
    match tap.write(buffer) {
        Ok(len) => {
            assert_eq!(len, buffer.len());
            true
        }
        Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
            stats::TX_FULL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            false
        }
        Err(err) => panic!("TAP write: {err}"),
    }
}

#[cfg(feature = "stack-xarxa")]
mod xarxa_device {
    use super::*;
    use xarxa::driver::*;
    impl<const TX: usize, const RX: usize> Driver for Ethernet<TX, RX> {
        fn capabilities(&self) -> Capabilities {
            let mut caps = Capabilities::default();
            caps.medium = Medium::Ethernet;
            caps.max_transmission_unit = 1514;
            caps.tx_scatter_gather = true;
            caps
        }
        fn hardware_address(&self) -> HardwareAddress {
            HardwareAddress::Ethernet(crate::MAC_ADDR)
        }
        fn rx_wanted(&mut self) -> RxWanted {
            RxWanted {
                count: usize::from(self.buffer.is_none()),
                starved: self.buffer.is_none(),
            }
        }
        fn rx_give(&mut self, mut buf: DriverBuf) {
            buf.set_len(1514);
            self.buffer = Some(buf);
        }
        fn receive(&mut self) -> Option<DriverBuf> {
            let len = read(&mut self.tap, self.buffer.as_mut()?)?;
            let mut buf = self.buffer.take().unwrap();
            buf.set_len(len);
            Some(buf)
        }
        fn can_transmit(&mut self) -> bool {
            true
        }
        fn transmit(&mut self, buf: DriverBuf) -> Result<(), DriverBuf> {
            if write(&mut self.tap, &buf) { Ok(()) } else { Err(buf) }
        }
        fn transmit_vectored(&mut self, header: &[u8], payload: [&[u8]; 2], _: PacketMeta) -> bool {
            use std::io::IoSlice;
            let slices = [IoSlice::new(header), IoSlice::new(payload[0]), IoSlice::new(payload[1])];
            let count = if payload[1].is_empty() { 2 } else { 3 };
            match self.tap.write_vectored(&slices[..count]) {
                Ok(n) => {
                    assert_eq!(n, header.len() + payload[0].len() + payload[1].len());
                    true
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    stats::TX_FULL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    false
                }
                Err(err) => panic!("TAP writev: {err}"),
            }
        }
    }
}

#[cfg(feature = "stack-smoltcp")]
mod smol_device {
    use super::*;
    use smoltcp::phy::*;
    use smoltcp::time::Instant;
    pub struct Rx<'a>(&'a [u8]);
    impl RxToken for Rx<'_> {
        fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
            f(self.0)
        }
    }
    pub struct Tx<'a>(&'a mut File, &'a mut [u8]);
    impl TxToken for Tx<'_> {
        fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
            let buf = &mut self.1[..len];
            let result = f(buf);
            write(self.0, buf);
            result
        }
    }
    impl<const TX: usize, const RX: usize> Device for Ethernet<TX, RX> {
        type RxToken<'a> = Rx<'a>;
        type TxToken<'a> = Tx<'a>;
        fn receive(&mut self, _: Instant) -> Option<(Rx<'_>, Tx<'_>)> {
            #[cfg(feature = "bounded-rx")]
            {
                self.rx_left = self.rx_left.checked_sub(1)?;
            }
            let len = read(&mut self.tap, &mut self.rx)?;
            Some((Rx(&self.rx[..len]), Tx(&mut self.tap, &mut self.tx)))
        }
        fn transmit(&mut self, _: Instant) -> Option<Tx<'_>> {
            Some(Tx(&mut self.tap, &mut self.tx))
        }
        fn capabilities(&self) -> DeviceCapabilities {
            let mut caps = DeviceCapabilities::default();
            caps.medium = Medium::Ethernet;
            caps.max_transmission_unit = 1514;
            caps.max_burst_size = Some(RX);
            caps
        }
    }
}
