//! A minimal peer in place of the Linux kernel and `perf-server`.
//!
//! It answers ARP and neighbor solicitations, accepts one TCP connection on the
//! upload or download port, and handles UDP subscription and discard. As a TCP
//! receiver it acknowledges every second segment, like Linux. As a sender it
//! fills the advertised window with full segments and goes back to the first
//! unacknowledged byte after three duplicate ACKs or 5 ms without progress.
//! UDP downloads are not paced. The peer keeps a few frames of the receive
//! ring free for its control replies.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use crate::bench::{SERVER_V4, SERVER_V6, TCP_DOWNLOAD_PORT, TCP_UPLOAD_PORT, UDP_DOWNLOAD_PORT, UDP_UPLOAD_PORT};
use crate::faketap::{FRAME, HEADERS_END, PAYLOAD, TO_CLIENT, TO_PEER};

pub static TCP_BYTES: AtomicU64 = AtomicU64::new(0);
pub static UDP_BYTES: AtomicU64 = AtomicU64::new(0);
pub static RETRANSMITS: AtomicU64 = AtomicU64::new(0);

const PEER_MAC: [u8; 6] = [2, 0, 0, 0, 0, 2];
const CLIENT_MAC: [u8; 6] = crate::MAC_ADDR;
const ISS: u32 = 0x1000_0000;
const CONTROL_ROOM: usize = 8;
const ACK_DELAY: Duration = Duration::from_micros(200);
const RTO: Duration = Duration::from_millis(5);

const SYN: u8 = 0x02;
const RST: u8 = 0x04;
const ACK: u8 = 0x10;
const FIN: u8 = 0x01;

fn server_v6() -> [u8; 16] {
    let mut out = [0; 16];
    for (pair, word) in out.chunks_exact_mut(2).zip(SERVER_V6) {
        pair.copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn be16(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn sum(data: &[u8]) -> u32 {
    let (words, tail) = data.as_chunks::<2>();
    let mut acc: u32 = words.iter().map(|w| u32::from(u16::from_be_bytes(*w))).sum();
    if let [byte] = tail {
        acc += u32::from(*byte) << 8;
    }
    acc
}

fn fold(mut acc: u32) -> u16 {
    while acc >> 16 != 0 {
        acc = (acc & 0xffff) + (acc >> 16);
    }
    acc as u16
}

/// The sum of `len` payload bytes of `PAYLOAD` (0x5a).
fn payload_sum(len: usize) -> u32 {
    (len / 2) as u32 * 0x5a5a + if len % 2 == 1 { 0x5a00 } else { 0 }
}

#[derive(Clone, Copy)]
struct Flow {
    v6: bool,
    client: [u8; 16],
    client_port: u16,
    server_port: u16,
}

impl Flow {
    fn ip_len(&self) -> usize {
        if self.v6 { 40 } else { 20 }
    }

    /// Write an IP packet to the client: `build` writes the transport header
    /// and returns its length and the number of 0x5a payload bytes after it.
    fn send(
        &self,
        protocol: u8,
        hop_limit: u8,
        csum_at: usize,
        build: impl FnOnce(&mut [u8]) -> (usize, usize),
    ) -> bool {
        TO_CLIENT.push(|f| {
            f[..6].copy_from_slice(&CLIENT_MAC);
            f[6..12].copy_from_slice(&PEER_MAC);
            f[12..14].copy_from_slice(&if self.v6 { 0x86ddu16 } else { 0x0800 }.to_be_bytes());
            let ip_len = self.ip_len();
            let (head, l4) = f[14..].split_at_mut(ip_len);
            let (header, payload) = build(l4);
            let len = header + payload;
            // Bytes past `HEADERS_END` still hold the payload pattern.
            l4[header..len.min(HEADERS_END - 14 - ip_len).max(header)].fill(PAYLOAD);
            let mut acc = sum(&l4[..header]) + payload_sum(payload) + u32::from(protocol) + len as u32;
            if self.v6 {
                head[..4].copy_from_slice(&[0x60, 0, 0, 0]);
                head[4..6].copy_from_slice(&(len as u16).to_be_bytes());
                head[6] = protocol;
                head[7] = hop_limit;
                head[8..24].copy_from_slice(&server_v6());
                head[24..40].copy_from_slice(&self.client);
                acc += sum(&head[8..40]);
            } else {
                head.copy_from_slice(&[
                    0x45, 0, 0, 0, 0, 0, 0x40, 0, hop_limit, protocol, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                ]);
                head[2..4].copy_from_slice(&((ip_len + len) as u16).to_be_bytes());
                head[12..16].copy_from_slice(&SERVER_V4);
                head[16..20].copy_from_slice(&self.client[..4]);
                let ip_sum = !fold(sum(head));
                head[10..12].copy_from_slice(&ip_sum.to_be_bytes());
                acc += sum(&head[12..20]);
            }
            let mut csum = !fold(acc);
            if protocol == 17 && csum == 0 {
                csum = 0xffff;
            }
            l4[csum_at..csum_at + 2].copy_from_slice(&csum.to_be_bytes());
            14 + ip_len + len
        })
    }
}

struct Tcp {
    flow: Flow,
    rcv_nxt: u32,
    snd_una: u32,
    snd_nxt: u32,
    wnd: u32,
    mss: usize,
    established: bool,
    unacked: u32,
    ack_at: Option<Instant>,
    dup_acks: u32,
    progress_at: Instant,
}

impl Tcp {
    fn segment(&self, seq: u32, flags: u8, payload: usize, mss_option: Option<u16>) -> bool {
        self.flow.send(6, 64, 16, |l4| {
            let header = if mss_option.is_some() { 24 } else { 20 };
            l4[..2].copy_from_slice(&self.flow.server_port.to_be_bytes());
            l4[2..4].copy_from_slice(&self.flow.client_port.to_be_bytes());
            l4[4..8].copy_from_slice(&seq.to_be_bytes());
            l4[8..12].copy_from_slice(&self.rcv_nxt.to_be_bytes());
            l4[12] = (header as u8 / 4) << 4;
            l4[13] = flags;
            l4[14..16].copy_from_slice(&u16::MAX.to_be_bytes());
            l4[16..20].fill(0);
            if let Some(mss) = mss_option {
                l4[20..22].copy_from_slice(&[2, 4]);
                l4[22..24].copy_from_slice(&mss.to_be_bytes());
            }
            (header, payload)
        })
    }

    fn ack(&mut self) {
        while !self.segment(self.snd_nxt, ACK, 0, None) {}
        self.unacked = 0;
        self.ack_at = None;
    }
}

struct Udp {
    flow: Flow,
    size: usize,
}

#[derive(Default)]
struct Peer {
    tcp: Option<Tcp>,
    udp: Option<Udp>,
}

pub fn spawn() {
    std::thread::spawn(|| Peer::default().run());
}

impl Peer {
    fn run(mut self) -> ! {
        loop {
            while TO_PEER.pop(|frame| self.frame(frame)).is_some() {}
            let now = Instant::now();
            if let Some(tcp) = &mut self.tcp {
                if tcp.ack_at.is_some_and(|at| now >= at) {
                    tcp.ack();
                }
                if tcp.snd_una != tcp.snd_nxt && now - tcp.progress_at > RTO {
                    tcp.snd_nxt = tcp.snd_una;
                    tcp.progress_at = now;
                    RETRANSMITS.fetch_add(1, Relaxed);
                }
            }
            self.pump();
            std::hint::spin_loop();
        }
    }

    fn pump(&mut self) {
        if let Some(tcp) = &mut self.tcp
            && tcp.established
            && tcp.flow.server_port == TCP_DOWNLOAD_PORT
        {
            while tcp.snd_nxt.wrapping_sub(tcp.snd_una) as usize + tcp.mss <= tcp.wnd as usize
                && TO_CLIENT.room() > CONTROL_ROOM
                && tcp.segment(tcp.snd_nxt, ACK, tcp.mss, None)
            {
                tcp.snd_nxt = tcp.snd_nxt.wrapping_add(tcp.mss as u32);
            }
        }
        if let Some(udp) = &self.udp {
            while TO_CLIENT.room() > CONTROL_ROOM
                && udp.flow.send(17, 64, 6, |l4| {
                    l4[..2].copy_from_slice(&udp.flow.server_port.to_be_bytes());
                    l4[2..4].copy_from_slice(&udp.flow.client_port.to_be_bytes());
                    l4[4..6].copy_from_slice(&((8 + udp.size) as u16).to_be_bytes());
                    l4[6..8].fill(0);
                    (8, udp.size)
                })
            {}
        }
    }

    fn frame(&mut self, f: &[u8]) {
        if f.len() < 14 || (f[..6] != PEER_MAC && f[0] & 1 == 0) {
            return;
        }
        let ip = &f[14..];
        match be16(&f[12..]) {
            0x0806 if ip.len() >= 28 && be16(&ip[6..]) == 1 && ip[24..28] == SERVER_V4 => {
                while !TO_CLIENT.push(|out| {
                    out[..6].copy_from_slice(&f[6..12]);
                    out[6..12].copy_from_slice(&PEER_MAC);
                    out[12..14].copy_from_slice(&[0x08, 0x06]);
                    out[14..22].copy_from_slice(&[0, 1, 8, 0, 6, 4, 0, 2]);
                    out[22..28].copy_from_slice(&PEER_MAC);
                    out[28..32].copy_from_slice(&SERVER_V4);
                    out[32..42].copy_from_slice(&ip[8..18]);
                    42
                }) {}
            }
            0x0800 if ip.len() >= 20 && ip[16..20] == SERVER_V4 => {
                let ihl = usize::from(ip[0] & 15) * 4;
                let total = usize::from(be16(&ip[2..]));
                let mut client = [0; 16];
                client[..4].copy_from_slice(&ip[12..16]);
                self.transport(
                    Flow {
                        v6: false,
                        client,
                        client_port: 0,
                        server_port: 0,
                    },
                    ip[9],
                    &ip[ihl..total],
                );
            }
            0x86dd if ip.len() >= 40 => {
                let len = usize::from(be16(&ip[4..]));
                let l4 = &ip[40..40 + len];
                let client: [u8; 16] = ip[8..24].try_into().unwrap();
                let flow = Flow {
                    v6: true,
                    client,
                    client_port: 0,
                    server_port: 0,
                };
                if ip[6] == 58 && l4.len() >= 24 && l4[0] == 135 && l4[8..24] == server_v6() && client != [0; 16] {
                    while !flow.send(58, 255, 2, |out| {
                        out[..8].copy_from_slice(&[136, 0, 0, 0, 0x60, 0, 0, 0]);
                        out[8..24].copy_from_slice(&server_v6());
                        out[24..26].copy_from_slice(&[2, 1]);
                        out[26..32].copy_from_slice(&PEER_MAC);
                        (32, 0)
                    }) {}
                } else if ip[24..40] == server_v6() {
                    self.transport(flow, ip[6], l4);
                }
            }
            _ => {}
        }
    }

    fn transport(&mut self, mut flow: Flow, protocol: u8, l4: &[u8]) {
        flow.client_port = be16(l4);
        flow.server_port = be16(&l4[2..]);
        match protocol {
            6 => self.tcp(flow, l4),
            17 => {
                let payload = &l4[8..usize::from(be16(&l4[4..]))];
                if flow.server_port == UDP_UPLOAD_PORT {
                    UDP_BYTES.fetch_add(payload.len() as u64, Relaxed);
                } else if flow.server_port == UDP_DOWNLOAD_PORT {
                    self.udp = Some(Udp {
                        flow,
                        size: payload.len(),
                    });
                }
            }
            _ => {}
        }
    }

    fn tcp(&mut self, flow: Flow, l4: &[u8]) {
        let (seq, ack, flags, wnd) = (be32(&l4[4..]), be32(&l4[8..]), l4[13], u32::from(be16(&l4[14..])));
        let offset = usize::from(l4[12] >> 4) * 4;
        let payload = &l4[offset..];
        if flags & RST != 0 {
            self.tcp = None;
            return;
        }
        if flags & SYN != 0 && flags & ACK == 0 {
            if flow.server_port != TCP_UPLOAD_PORT && flow.server_port != TCP_DOWNLOAD_PORT {
                return;
            }
            let ours = 1500 - flow.ip_len() - 20;
            let mut mss = 536;
            let mut options = &l4[20..offset];
            while let [kind, rest @ ..] = options {
                match kind {
                    0 => break,
                    1 => options = rest,
                    _ => {
                        let len = usize::from(rest[0]).max(2);
                        if *kind == 2 {
                            mss = usize::from(be16(&rest[1..]));
                        }
                        options = &options[len..];
                    }
                }
            }
            let tcp = Tcp {
                flow,
                rcv_nxt: seq.wrapping_add(1),
                snd_una: ISS,
                snd_nxt: ISS.wrapping_add(1),
                wnd,
                mss: mss.min(ours),
                established: false,
                unacked: 0,
                ack_at: None,
                dup_acks: 0,
                progress_at: Instant::now(),
            };
            while !tcp.segment(ISS, SYN | ACK, 0, Some(ours as u16)) {}
            self.tcp = Some(tcp);
            return;
        }
        let Some(tcp) = &mut self.tcp else { return };
        if tcp.flow.client_port != flow.client_port || tcp.flow.server_port != flow.server_port {
            return;
        }
        if flags & ACK != 0 {
            let advance = ack.wrapping_sub(tcp.snd_una) as i32;
            let in_flight = tcp.snd_nxt.wrapping_sub(tcp.snd_una) as i32;
            if advance > 0 && advance <= in_flight {
                tcp.snd_una = ack;
                tcp.dup_acks = 0;
                tcp.progress_at = Instant::now();
            } else if advance == 0 && in_flight > 0 && payload.is_empty() && wnd == tcp.wnd {
                tcp.dup_acks += 1;
                if tcp.dup_acks == 3 {
                    tcp.snd_nxt = tcp.snd_una;
                    RETRANSMITS.fetch_add(1, Relaxed);
                }
            }
            tcp.wnd = wnd;
            if !tcp.established && ack == ISS.wrapping_add(1) {
                tcp.established = true;
                tcp.snd_una = ack;
            }
        }
        if !payload.is_empty() {
            if seq == tcp.rcv_nxt {
                tcp.rcv_nxt = tcp.rcv_nxt.wrapping_add(payload.len() as u32);
                TCP_BYTES.fetch_add(payload.len() as u64, Relaxed);
                tcp.unacked += 1;
                if tcp.unacked >= 2 {
                    tcp.ack();
                } else if tcp.ack_at.is_none() {
                    tcp.ack_at = Some(Instant::now() + ACK_DELAY);
                }
            } else {
                tcp.ack();
            }
        }
        if flags & FIN != 0 {
            tcp.rcv_nxt = tcp.rcv_nxt.wrapping_add(1);
            tcp.ack();
        }
    }
}

const _: () = assert!(FRAME == 1514);
