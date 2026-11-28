#![cfg(all(
    feature = "tx-scatter-gather",
    feature = "medium-ip",
    any(feature = "udp", feature = "tcp-listener"),
    not(feature = "packet-log")
))]

#[path = "../src/test_device.rs"]
mod test_device;

use test_device::TestDevice;
use xarxa::iface::Medium;
use xarxa::wire::{HardwareAddress, IpAddr, IpCidr};
use xarxa::{Stack, StaticPool};

fn node(local: IpCidr, scatter: bool) -> (Stack<'static>, TestDevice) {
    let mut stack = Stack::new(Box::leak(Box::new(StaticPool::<1500, 8>::new())), 17);
    let mut dev = TestDevice::new(Medium::Ip).with_mtu(1280).with_tx_headroom(0);
    dev.scatter = scatter;
    let iface = dev.install(&mut stack, HardwareAddress::Ip);
    stack.iface(iface).add_ip_addr(local).unwrap();
    (stack, dev)
}

fn endpoints() -> impl Iterator<Item = (IpCidr, IpAddr)> {
    [
        #[cfg(feature = "ipv4")]
        (IpCidr::new(IpAddr::v4(192, 0, 2, 1), 24), IpAddr::v4(192, 0, 2, 2)),
        #[cfg(feature = "ipv6")]
        (
            IpCidr::new(IpAddr::v6(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1), 64),
            IpAddr::v6(0x2001, 0xdb8, 0, 0, 0, 0, 0, 2),
        ),
    ]
    .into_iter()
}

#[cfg(feature = "udp")]
#[test]
fn udp_emits_the_same_frame_and_metadata_after_backpressure() {
    use xarxa::udp::{SendError, UdpMetadata};
    use xarxa::wire::SocketAddr;

    for (local, remote) in endpoints() {
        let send = |scatter| {
            let (mut stack, dev) = node(local, scatter);
            let h = stack.add_udp_socket().unwrap();
            let mut socket = stack.udp_socket(h);
            let dst = SocketAddr::new(remote, 8001);
            socket.bind(8000, dst).unwrap();
            let mut meta = UdpMetadata::from(dst);
            meta.local_addr = Some(local.address());
            #[cfg(feature = "packetmeta-id")]
            {
                meta.meta.id = 55;
            }
            for data in [&[][..], &[1][..], &[0xfa, 0x1a, 1, 2, 3][..], &[0x51; 1201][..]] {
                if scatter {
                    dev.refuse_vectored.set(true);
                    let n = dev.tx.borrow().len();
                    assert_eq!(socket.send_slice(data, meta), Err(SendError::DeviceBusy));
                    assert_eq!(dev.tx.borrow().len(), n);
                    dev.refuse_vectored.set(false);
                }
                socket.send_slice(data, meta).unwrap();
            }
            assert_eq!(dev.slices.borrow().len(), if scatter { 4 } else { 0 });
            #[cfg(feature = "packetmeta-id")]
            assert_eq!(dev.tx_meta.borrow().as_slice(), &[meta.meta; 4]);
            dev
        };
        assert_eq!(*send(true).tx.borrow(), *send(false).tx.borrow());
    }
}

#[cfg(feature = "udp")]
#[test]
fn udp_encodes_a_computed_zero_checksum_as_all_ones() {
    use xarxa::wire::SocketAddr;

    for (local, remote) in endpoints() {
        let (mut stack, dev) = node(local, true);
        let h = stack.add_udp_socket().unwrap();
        let mut socket = stack.udp_socket(h);
        let dst = SocketAddr::new(remote, 8001);
        socket.bind(8000, dst).unwrap();
        socket.send_slice(&[0, 0], dst).unwrap();
        // Adding this word to the payload makes the one's-complement sum
        // all ones, whose complement is zero.
        let frame = dev.tx.borrow_mut().pop().unwrap();
        let pos = frame.len() - 4;
        socket.send_slice(&frame[pos..pos + 2], dst).unwrap();
        assert_eq!(&dev.tx.borrow()[0][pos..pos + 2], &[0xff, 0xff]);
        assert_eq!(dev.slices.borrow().len(), 2);
    }
}

#[cfg(all(feature = "udp", feature = "medium-ethernet"))]
#[test]
fn ethernet_parks_unresolved_frames_and_honors_checksum_offload() {
    use xarxa::time::Instant;
    use xarxa::wire::{EthernetAddress, SocketAddr};

    for (local, remote) in endpoints() {
        let emit = |scatter| {
            let mut stack = Stack::new(Box::leak(Box::new(StaticPool::<1500, 8>::new())), 3);
            let mut dev = TestDevice::new(Medium::Ethernet).with_tx_headroom(0);
            dev.scatter = scatter;
            dev.checksum.udp.tx = true;
            dev.checksum.ipv4.tx = true;
            let mac = |i| HardwareAddress::Ethernet(EthernetAddress([2, 0, 0, 0, 0, i]));
            let iface = dev.install(&mut stack, mac(1));
            stack.iface(iface).add_ip_addr(local).unwrap();
            let h = stack.add_udp_socket().unwrap();
            let dst = SocketAddr::new(remote, 8001);
            stack.udp_socket(h).bind(8000, dst).unwrap();
            stack.udp_socket(h).send_slice(b"payload", dst).unwrap();
            assert!(dev.slices.borrow().is_empty());
            // Resolving the neighbor releases the parked owned packet. The
            // following send may borrow the application slice directly.
            stack
                .neighbor_cache_mut()
                .insert(iface, remote, mac(2), Instant::from_secs(60))
                .unwrap();
            stack.poll(Instant::ZERO);
            stack.udp_socket(h).send_slice(b"payload", dst).unwrap();
            let frames = dev.tx.borrow();
            let last = frames.last().unwrap();
            assert_eq!(&last[..6], &[2, 0, 0, 0, 0, 2]);
            assert!(frames[..frames.len() - 1].contains(last));
            let pos = last.len() - 7 - 2;
            assert_eq!(&last[pos..pos + 2], &[0, 0]);
            assert_eq!(dev.slices.borrow().len(), usize::from(scatter));
            last.clone()
        };
        assert_eq!(emit(true), emit(false));
    }
}

#[cfg(all(feature = "tcp", feature = "tcp-listener"))]
#[test]
fn tcp_retries_a_wrapped_send_and_matches_the_owned_frames() {
    use xarxa::tcp::State;
    use xarxa::time::Instant;

    for (local, remote) in endpoints() {
        let transfer = |scatter| {
            let (mut client, tx) = node(local, scatter);
            let (mut server, rx) = node(IpCidr::new(remote, local.prefix_len()), false);
            let listener = server.add_tcp_listener().unwrap();
            server.tcp_listener(listener).listen(8000).unwrap();
            let a = client
                .add_tcp_socket_with_bufs(vec![0; 128].leak(), vec![0; 2049].leak())
                .unwrap();
            let b = server
                .add_tcp_socket_with_bufs(vec![0; 1500].leak(), vec![0; 128].leak())
                .unwrap();
            client.tcp_socket(a).connect((remote, 8000), 8001).unwrap();
            let payload: Vec<u8> = (0..11000).map(|i| (i % 251) as u8).collect();
            let mut sent = 0;
            let mut received = Vec::new();
            let mut frames = Vec::new();
            for tick in 0..1000 {
                let now = Instant::from_millis(tick);
                if client.tcp_socket(a).state() == State::Established && sent < payload.len() {
                    let mut socket = client.tcp_socket(a);
                    socket.set_nagle_enabled(false);
                    sent += socket.send_slice(&payload[sent..]).unwrap();
                }
                // Refuse after can_transmit() on the vectored path. The
                // reference device refuses the same poll at can_transmit().
                let busy = !received.is_empty() && tick % 7 == 2;
                tx.room.set(Some(if busy && !scatter { 0 } else { 1 }));
                tx.refuse_vectored.set(busy && scatter);
                client.poll(now);
                for frame in tx.tx.borrow_mut().drain(..) {
                    frames.push(frame.clone());
                    rx.rx.borrow_mut().push_back(frame);
                }
                server.poll(now);
                if let Some(token) = server.tcp_listener(listener).accept() {
                    server.tcp_socket(b).accept(token).unwrap();
                    server.tcp_socket(b).set_ack_delay(None);
                }
                let mut buf = [0; 379];
                if server.tcp_socket(b).can_recv() {
                    let n = server.tcp_socket(b).recv_slice(&mut buf).unwrap();
                    received.extend_from_slice(&buf[..n]);
                }
                tx.rx.borrow_mut().extend(rx.tx.borrow_mut().drain(..));
                if received.len() == payload.len() {
                    break;
                }
            }
            assert_eq!(received, payload);
            if scatter {
                assert!(
                    tx.slices
                        .borrow()
                        .iter()
                        .any(|[first, second]| first % 2 == 1 && *second > 0)
                );
            }
            frames
        };
        let vectored = transfer(true);
        let owned = transfer(false);
        assert_eq!(vectored.len(), owned.len());
        for (a, b) in vectored.iter().zip(&owned) {
            assert_eq!(a, b);
        }
    }
}
