#![cfg(all(feature = "raw-ip", feature = "medium-ip"))]

#[path = "../src/test_device.rs"]
mod test_device;

use test_device::TestDevice;
use xarxa::iface::Medium;
use xarxa::raw::RawMode;
use xarxa::time::Instant;
use xarxa::wire::{HardwareAddress, IpCidr, IpProtocol};
use xarxa::{Stack, StaticPool};

/// Forward an application-defined IP protocol to a second driver. The caller
/// changes the destination. Every other byte, including options, stays intact.
fn forward(addrs: [IpCidr; 2], input: &[u8], expected: &[u8], rewrite: impl FnOnce(&mut [u8])) {
    let mut stack = Stack::new(Box::leak(Box::new(StaticPool::<1500, 8>::new())), 1);
    let ports = addrs.map(|addr| {
        let port = TestDevice::new(Medium::Ip).with_tx_headroom(0);
        let iface = port.install(&mut stack, HardwareAddress::Ip);
        stack.iface(iface).add_ip_addr(addr).unwrap();
        port
    });
    let socket = stack.add_raw_socket().unwrap();
    stack
        .raw_socket(socket)
        .bind(RawMode::Ip {
            version: None,
            protocol: Some(IpProtocol(253)),
        })
        .unwrap();

    ports[0].rx.borrow_mut().push_back(input.to_vec());
    stack.poll(Instant::ZERO);
    let mut socket = stack.raw_socket(socket);
    let mut buf = socket.recv().unwrap();
    let start = ports[0].rx_ptr.get();
    assert_eq!(buf.as_ptr(), start);
    assert_eq!(&buf[..], input);
    rewrite(&mut buf);
    socket.send_buf(buf).unwrap();
    assert!(ports[0].tx.borrow().is_empty());
    assert_eq!(ports[1].tx_ptr.get(), start);
    assert_eq!(&ports[1].tx.borrow()[..], &[expected]);
}

#[cfg(feature = "ipv4")]
#[test]
fn ipv4_options_across_interfaces() {
    use xarxa::wire::{Ipv4Addr, Ipv4Packet};
    let first = Ipv4Addr::new(192, 0, 2, 1);
    let second = Ipv4Addr::new(198, 51, 100, 1);
    let remote = Ipv4Addr::new(198, 51, 100, 2);
    // IHL=6, a non-default DS field, ID, DF, TTL and a Router Alert option.
    let mut packet = [
        0x46, 0x2e, 0, 28, 0x21, 0x43, 0x40, 0, 37, 253, 0, 0, 192, 0, 2, 2, 192, 0, 2, 1, 148, 4, 0, 0, 1, 2, 3, 4,
    ];
    Ipv4Packet::new_unchecked(&mut packet[..]).fill_checksum();
    let rewrite = |buf: &mut [u8]| {
        let mut ip = Ipv4Packet::new_unchecked(buf);
        ip.set_dst_addr(remote);
        ip.fill_checksum();
    };
    let mut expected = packet;
    rewrite(&mut expected);
    forward(
        [IpCidr::new(first.into(), 24), IpCidr::new(second.into(), 24)],
        &packet,
        &expected,
        rewrite,
    );
}

#[cfg(feature = "ipv6")]
#[test]
fn ipv6_flow_label_and_hop_options_across_interfaces() {
    use xarxa::wire::Ipv6Addr;
    let first = Ipv6Addr::new(0x2001, 0xdb8, 1, 0, 0, 0, 0, 1);
    let second = Ipv6Addr::new(0x2001, 0xdb8, 2, 0, 0, 0, 0, 1);
    let remote = Ipv6Addr::new(0x2001, 0xdb8, 2, 0, 0, 0, 0, 2);
    let mut packet = [0u8; 52];
    packet[..8].copy_from_slice(&[0x62, 0xea, 0xbc, 0xde, 0, 12, 0, 37]);
    packet[8..24].copy_from_slice(&Ipv6Addr::new(0x2001, 0xdb8, 1, 0, 0, 0, 0, 2).octets());
    packet[24..40].copy_from_slice(&first.octets());
    // Hop-by-Hop Options, then four bytes of the experimental protocol.
    packet[40..].copy_from_slice(&[253, 0, 1, 4, 0, 0, 0, 0, 1, 2, 3, 4]);
    let rewrite = |buf: &mut [u8]| buf[24..40].copy_from_slice(&remote.octets());
    let mut expected = packet;
    rewrite(&mut expected);
    forward(
        [IpCidr::new(first.into(), 64), IpCidr::new(second.into(), 64)],
        &packet,
        &expected,
        rewrite,
    );
}
