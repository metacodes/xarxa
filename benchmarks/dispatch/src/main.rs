//! Measure delivery to one of many bound UDP sockets through Stack::poll.
use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant as HostInstant;
use xarxa::driver::{Capabilities, Driver, DriverBuf, HardwareAddress, Medium, RxWanted};
use xarxa::time::Instant;
use xarxa::wire::{
    IPV4_HEADER_LEN, IpCidr, IpProtocol, Ipv4Addr, Ipv4Packet, ListenSocketAddr, UDP_HEADER_LEN, UdpPacket,
};
use xarxa::{Stack, StaticPool};

const LOCAL: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
const PEER: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 2);
const PAYLOAD_LEN: usize = 32;
const FRAME_LEN: usize = IPV4_HEADER_LEN + UDP_HEADER_LEN + PAYLOAD_LEN;
const BASE_PORT: u16 = 2000;

struct Source {
    port: Rc<Cell<Option<u16>>>,
    buffer: Option<DriverBuf>,
    frame: [u8; FRAME_LEN],
}

impl Source {
    fn new(port: Rc<Cell<Option<u16>>>) -> Self {
        let mut frame = [0; FRAME_LEN];
        let mut ip = Ipv4Packet::new_unchecked(&mut frame[..]);
        ip.set_version(4);
        ip.set_header_len(IPV4_HEADER_LEN as u8);
        ip.set_total_len(FRAME_LEN as u16);
        ip.set_next_header(IpProtocol::Udp);
        ip.set_hop_limit(64);
        ip.set_src_addr(PEER);
        ip.set_dst_addr(LOCAL);
        ip.fill_checksum();
        let mut udp = UdpPacket::new_unchecked(ip.payload_mut());
        udp.set_src_port(42);
        udp.set_len((UDP_HEADER_LEN + PAYLOAD_LEN) as u16);
        udp.payload_mut().fill(0x5a);
        Self {
            port,
            buffer: None,
            frame,
        }
    }
}

impl Driver for Source {
    fn capabilities(&self) -> Capabilities {
        let mut caps = Capabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = 1500;
        caps
    }

    fn hardware_address(&self) -> HardwareAddress {
        HardwareAddress::Ip
    }

    fn rx_wanted(&mut self) -> RxWanted {
        RxWanted {
            count: usize::from(self.buffer.is_none()),
            starved: self.buffer.is_none(),
        }
    }

    fn rx_give(&mut self, buf: DriverBuf) {
        self.buffer = Some(buf);
    }

    fn receive(&mut self) -> Option<DriverBuf> {
        let port = self.port.take()?;
        let mut buf = self.buffer.take().expect("driver has a receive buffer");
        buf.set_len(FRAME_LEN);
        buf.copy_from_slice(&self.frame);
        UdpPacket::new_unchecked(&mut buf[IPV4_HEADER_LEN..]).set_dst_port(port);
        Some(buf)
    }

    fn can_transmit(&mut self) -> bool {
        true
    }
    fn transmit(&mut self, _: DriverBuf) -> Result<(), DriverBuf> {
        panic!("unexpected egress")
    }
}

fn main() {
    let count: u16 = std::env::args().nth(1).expect("socket count").parse().unwrap();
    assert!(count > 0 && count <= u16::MAX - BASE_PORT);
    let port = Rc::new(Cell::new(None));
    let mut source = Source::new(port.clone());
    let pool = Box::leak(Box::new(StaticPool::<1500, 8>::new()));
    let mut stack = Stack::new(pool, 0);
    let iface = stack.add_iface_borrowed(&mut source).unwrap();
    stack.iface(iface).add_ip_addr(IpCidr::new(LOCAL.into(), 24)).unwrap();
    let sockets: Vec<_> = (0..count)
        .map(|i| {
            let handle = stack.add_udp_socket().unwrap();
            stack
                .udp_socket(handle)
                .bind(BASE_PORT + i, ListenSocketAddr::UNSPECIFIED)
                .unwrap();
            handle
        })
        .collect();

    let mut state = 17u32;
    let mut received = 0;
    let mut deliver = |n: u32| {
        for _ in 0..n {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            let index = ((u64::from(state) * u64::from(count)) >> 32) as u16;
            port.set(Some(BASE_PORT + index));
            stack.poll(Instant::from_millis(received / 1000));
            received += 1;
            let packet = stack.udp_socket(sockets[usize::from(index)]).recv().unwrap();
            assert_eq!(packet.len(), PAYLOAD_LEN);
            std::hint::black_box(packet.payload());
        }
    };
    deliver(10_000);
    let packets = 100_000;
    let start = HostInstant::now();
    deliver(packets);
    let ns = start.elapsed().as_nanos();
    println!("{count},{packets},{ns}");
}
