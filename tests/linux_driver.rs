#![cfg(all(target_os = "linux", feature = "std", feature = "medium-ethernet"))]

use std::io::ErrorKind;
use xarxa::driver::Driver;
use xarxa::driver_impls::{RawSocketDriver, TunTapDriver};
use xarxa::wire::{EthernetAddress, HardwareAddress};

const ADDRESS: HardwareAddress = HardwareAddress::Ethernet(EthernetAddress([2, 0, 0, 0, 0, 1]));

#[cfg(feature = "tx-scatter-gather")]
#[test]
fn a_vectored_write_delivers_one_record() {
    use std::fs::File;
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixDatagram;
    let (tx, rx) = UnixDatagram::pair().unwrap();
    let mut driver = TunTapDriver::from_file(File::from(OwnedFd::from(tx)), ADDRESS, 1514).unwrap();
    assert!(driver.capabilities().tx_scatter_gather);
    assert!(driver.transmit_vectored(b"head", [b"first", b"second"], Default::default()));
    let mut bytes = [0; 32];
    let n = rx.recv(&mut bytes).unwrap();
    assert_eq!(&bytes[..n], b"headfirstsecond");
}

#[test]
fn invalid_names_are_rejected_before_opening_a_device() {
    let long = "x".repeat(libc::IF_NAMESIZE);
    for name in [long.as_str(), "tap\0suffix"] {
        assert_eq!(
            TunTapDriver::new(name, ADDRESS).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
        assert_eq!(
            RawSocketDriver::new(name, ADDRESS).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
    }
}

#[test]
#[ignore = "requires /dev/net/tun, CAP_NET_ADMIN and CAP_NET_RAW in a private network namespace"]
fn named_tap_and_packet_socket_report_the_same_mtu() {
    let tap = TunTapDriver::new("xarxa-ioctl", ADDRESS).unwrap();
    let raw = RawSocketDriver::new("xarxa-ioctl", ADDRESS).unwrap();
    assert_eq!(tap.capabilities().max_transmission_unit, 1514);
    assert_eq!(raw.capabilities().max_transmission_unit, 1514);
}
