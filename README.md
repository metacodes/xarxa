# xarxa

[![docs.rs](https://docs.rs/xarxa/badge.svg)](https://docs.rs/xarxa)
[![crates.io](https://img.shields.io/crates/v/xarxa.svg)](https://crates.io/crates/xarxa)
[![crates.io](https://img.shields.io/matrix/xarxa:matrix.org)](https://matrix.to/#/#xarxa:matrix.org)

> *Xarxa (pronounced "sharsha"): "Network" in Catalan*

_xarxa_ is a standalone network stack designed for embedded, real-time systems.

It can work without `std` and without `alloc`.

The design goals are the following, in order of decreasing priority:

- No `unsafe`. _xarxa_ is exposed to the network and does complex packet parsing and manipulation. We want the guarantee that there is no memory safety vulnerabilities.
- Well suited for small embedded systems. This means low RAM usage, small code size.
- High performance
- Scales up to larger systems with faster links, more sockets, larger buffers.

The protocol stack and wire parsers use safe Rust. The crate denies `unsafe_code` by default. The buffer and fixed-slot storage implementations and the host OS drivers contain the low-level exceptions.

## _xarxa_ vs _smoltcp_

_xarxa_ is a rewrite/refactor of _smoltcp_ aiming to address some design shortcomings that I felt were holding _smoltcp_ back. (where "I" is Dario Nieuwenhuis ([@dirbaio](https://github.com/Dirbaio)), _smoltcp_ maintainer since 2020 until starting this project). 

_xarxa_ is basically a "port" of _smoltcp_ to the new design. Many parts are not affected and are ported mostly unmodified (e.g TCP, wire), others look more different (e.g. the main Stack) but are a 1:1 port of the original logic wherever possible.

There's two main design decisions where _xarxa_ differs:

### Memory management

_smoltcp_ manages buffers in the following way:

- The device implementation owns a buffer pool where it stores Ethernet frames that are being received/sent.
- The device hands out *borrows* of them to the network stack via the `TxToken`/`RxToken` traits.
- All socket kinds (TCP, UDP, ICMP, raw) own one RX and one TX ring buffer.
- The network stack copies between the device buffers and the socket buffers.

This has a few implications:
- Zero-copy is impossible. You *must* do one copy between device and socket buffers.
- Multi-interface is very hard to implement. (_smoltcp_ is currently single-interface).
  - `TxToken`/`RxToken` make the `Device` trait not `dyn`-compatible.
  - The "receive gives you a `TxToken` to send the reply" trick doesn't work anymore because the reply to a packet may need to go out *another* interface.
- It's very memory-inefficient.
  - You need to pay at least 2x MTU (1500*2 = 3kb) of RAM for each UDP/raw socket you create. This is why _smoltcp_ implements DNS and DHCP sockets as dedicated `DnsSocket` and `DhcpSocket` types instead of building them on top of UDP and raw sockets. This is not very elegant.
  - For multi-interface you need dedicated pools per interface.

Instead, _xarxa_ uses a packet pool. It passes owned handles around, so any part of the stack (device, sockets, everything else) can easily own packets. This unlocks many improvements:
- Multi-interface becomes trivial.
- Zero-copy is now possible. An interface writes a received packet into a buffer, which then goes through dispatch, gets queued in a socket, and then gets handed to the user. Same for egress.
- It allows fixing "structurally unfixable" bugs like the [tx queue clog](https://github.com/smoltcp-rs/smoltcp/issues/594) when sending to multiple IPs from a single socket.

### "Repr" structs

_smoltcp_ defines plain old Rust structs such as `IpRepr`, `UdpRepr`. At ingress, it reads the packet wire bytes and deserializes it into reprs. At egress, the reprs are serialized to bytes. The entire core works with these repr structs.

_xarxa_ makes the core work with the packet bytes directly instead. Why?

- It's faster. Serializing and deserializing is work that doesn't add value. It just loads from RAM in one format and writes in another format. The compiler is not good at optimizing it out.
- Smaller code size, for the same reason.
- Allows for actually-raw raw sockets. _smoltcp_ raw sockets [drop fields from the IP header](https://github.com/smoltcp-rs/smoltcp/issues/1095) because packets get deserialized and reserialized. The repr structs are intentionally incomplete, they don't contain fields that the stack doesn't look at. Adding them would hurt code size and perf. I've attempted refactors to avoid this reserialization in the past but they ended up too invasive and ugly since you basically need to add a way to thread raw bytes through the whole stack.

The TCP socket reads the fields it needs into its internal segment representation. Raw sockets receive the original IP header, options and payload. When the stack also consumes the protocol, the raw socket receives its own copy. For a protocol handled by the application alone, the same pool buffer can pass from the receiving driver through the raw socket to another interface. [IPv4 and IPv6 forwarding tests](tests/raw_buffer.rs)

## Benchmarks

The local benchmarks use the upstream application's TCP and UDP workloads on Linux TAP and the upstream feature ladder for STM32F429 firmware. This tree produced the smallest firmware at all four common feature levels. The full image occupies 57,080 bytes of flash with Xarxa, 71,996 with smoltcp and 58,624 with lwIP. Static RAM depends on the configured packet pool and socket counts. [Measurements, binary sizes and reproduction](benchmarks/README.md)

With one Linux TAP workload at a time, Xarxa led both peers on TCP receive and UDP transmit for IPv4 and IPv6 in all seven rounds. TCP receive reached 9.01 and 8.98 Gbit/s, and UDP transmit reached 9.34 and 9.12 Gbit/s. On ordinary TCP transmit the medians were 0.044% and 0.103% below lwIP. All three stacks delivered every datagram in the fixed-count, 100 Mbit/s UDP receive test. [Single-workload measurements](benchmarks/results/throughput-isolated.jsonl) · [Fixed-count delivery](benchmarks/results/delivery.jsonl)

Under concurrent Linux TAP workloads, Xarxa had the highest UDP transmit median in both IP families with both ingress policies. With a 24-frame ingress budget it delivered 5.96 and 6.03 Gbit/s, versus 4.91 and 4.94 Gbit/s for the fastest peer. smoltcp led TCP receive in that bounded run. [Linux medians and ranges](benchmarks/results/summary.csv) · [Unlimited-ingress chart](benchmarks/results/throughput.svg) · [Faster links and TCP offload](benchmarks/results/extended.svg)

![Single-workload Linux TAP receiver goodput](benchmarks/results/throughput-isolated.svg)
![STM32F429 firmware flash and static RAM](benchmarks/results/footprint.svg)

The original authors also measured throughput on an STM32F429 board. In that published run, Xarxa led six workloads and tied lwIP on both paced UDP receive workloads. The figures above were measured at commit `31e1e4d`. The later pool, checksum, routing and TCP receive changes are measured [in process](benchmarks/inproc/README.md) so far. [Published board throughput chart](https://raw.githubusercontent.com/embassy-rs/xarxa-bench/97d172909a8e29d6b5c267c4e31ecff28dc43d16/bench-throughput.svg) · [Published board data](https://github.com/embassy-rs/xarxa-bench/blob/97d172909a8e29d6b5c267c4e31ecff28dc43d16/bench-results.json) · [Upstream benchmark source](https://github.com/embassy-rs/xarxa-bench/tree/97d172909a8e29d6b5c267c4e31ecff28dc43d16)

## Features

- Multiple interface support
  - Add/remove interfaces dynamically to the network stack.
  - Each interface has its own configuration (like IP addresses)
  - A route table chooses which interface to use on egress.
  - Mixing mediums in is supported.
  - The driver reports its hardware address and link state to the stack. Routing skips down links. DHCP and SLAAC restart when a link comes back up.
  - AnyIP accepts additional unicast prefixes routed via an address assigned to the receiving interface. Enable it per interface with `set_any_ip` (feature `any-ip`).
- Ethernet interface medium (feature `medium-ethernet`)
  - Does IPv4 ARP, IPv6 NDISC.
  - Neighbor cache with expiry, renewal on use.
  - The network stack buffers egress packets pending network resolution. Unreachable neighbors don't [clog sockets](https://github.com/smoltcp-rs/smoltcp/issues/594).
- Pure IP interface medium (feature `medium-ip`)
- IEEE 802.15.4 interface medium (feature `medium-ieee802154`)
  - 6LoWPAN header compression: IPHC for the IPv6 header, NHC for UDP and extension headers, done in place in the packet buffer.
  - Address contexts for decompression.
  - NDISC over 802.15.4, link-local address from the extended address.
  - 6LoWPAN fragmentation (feature `sixlowpan-fragmentation`) 
  - 6LoWPAN reassembly (feature `sixlowpan-reassembly`)
- IPv4 (feature `ipv4`)
  - DHCP client (feature `dhcpv4`)
    - Raw access to all lease options by option number. (feature `dhcpv4-options`)
    - Sends the stack's hostname to the server, if set. (feature `hostname`)
  - DHCP server (feature `dhcpv4-server`)
    - Turned on per interface, hands out leases from a configured pool with gateway and DNS options.
    - API to inspect and remove leases.
  - Fragmentation (feature `ipv4-fragmentation`)
  - Reassembly (feature `ipv4-reassembly`)
- IPv6 (feature `ipv6`)
  - Link-local address automatically derived from the MAC address (EUI-64).
  - Duplicate address detection for link-local, manual, and SLAAC addresses (feature `ipv6-dad`). Enable it per interface with `set_dad_enabled` and inspect `IfaceAddr::state` for conflicts.
  - Recursive DNS servers from router advertisements, with per-interface lifetimes (feature `rdnss`). `DnsClient::new_rdnss` uses the advertising link for DNS queries.
  - Source fragmentation and destination reassembly (features `ipv6-fragmentation` and `ipv6-reassembly`). Reassembly uses the packet pool and a bounded set of slots, scoped to each arriving interface.
  - SLAAC: addresses and default routes from router advertisements, with lifetimes. (feature `slaac`)
- ICMP
  - Automatically replies to pings. (feature `icmp-ping-reply`)
  - Incoming ICMP errors are routed to the socket that caused them. (feature `icmp-errors`)
- UDP sockets (feature `udp`)
  - **zero-copy** on both TX and RX
  - Supports all binding modes Linux supports, including unconnected (receives from any IP) and connected sockets (receives from one fixed remote IP+port).
- Raw sockets
  - **zero-copy** on both TX and RX
  - Ethernet-layer raw sockets transmit/receive raw Ethernet frames. No routing. (feature `raw-ethernet`)
  - IP-layer raw sockets transmit/receive raw IP packets. The stack handles routing same as other socket types. (feature `raw-ip`)
  - IP headers are byte-copied instead of parsed+re-emitted, so all fields and options are kept, even those unsupported by _xarxa_.
- TCP sockets (feature `tcp`)
  - Full TCP implementation
  - TCP listeners implement an accept queue. Buffers are not allocated until you `accept()` a connection. (feature `tcp-listener`)
  - Window scaling
  - Receiver silly window syndrome (SWS) avoidance
  - Configurable keepalive.
  - RTT estimation automatically tunes retransmission timeout
  - Compile time selection of CUBIC, Reno or no congestion control.
  - Nagle's algorithm (defaults to enabled, can be turned off)
  - Delayed ACK (defaults to enabled, can be turned off)
  - Zero-window probes
  - TCP Timestamps (feature `tcp-timestamps`)
  - TCP segmentation offload (feature `tcp-segmentation-offload`) for drivers with a per-family segmentation limit. Linux TUN/TAP supports TCPv4 and TCPv6 GSO with a virtio header.
  - TCP SACK with a bounded sender scoreboard and selective fast retransmission (feature `tcp-sack`)
  - Header prediction: an in-order data segment on a connection with nothing else in progress skips the general segment processing.
  - **zero-copy** RX (feature `tcp-rx-zero-copy`): an in-order segment of 512 octets or more that arrives while nothing is waiting in the receive buffer stays in its packet buffer until the application reads it, up to `tcp-rx-buf-count-N` segments per socket (8 by default). Everything else is copied into the receive buffer. TX copies once, into the send buffer that keeps the data for retransmission; with `tx-scatter-gather` frames are sent from that buffer without another copy.
- DNS client (feature `dns`)
  - Multiple servers, retransmission with backoff.
  - Multicast DNS for `.local` names (feature `mdns`)
- IP multicast (feature `multicast`)
  - Join and leave multicast groups per interface.
  - IGMPv1/IGMPv2 (IPv4) and MLDv2 (IPv6): membership is reported on join and leave, and in response to router queries.
  - The IPv6 solicited-node groups of the interface's addresses are joined automatically.
  - The multicast hardware addresses the stack listens on are reported to the driver, for devices that filter multicast in hardware.
- Bind sockets to an interface, like Linux's `SO_BINDTODEVICE`. (feature `iface-bind`)
- Packet metadata
  - Support for hardware timestamping on both RX and TX. Allows implementing protocols like PTP, NTP. (feature `packetmeta-timestamp`)
  - Opaque ID for correlating packets through the stack. (feature `packetmeta-id`)
- Checksum offload: interfaces report which checksums they can validate/calculate and the stack skips them.
- Scatter/gather transmit (feature `tx-scatter-gather`). Synchronous drivers can send a TCP segment from the socket's ring buffer, or a UDP datagram from an application slice. The stack generates the headers and software checksums. Linux TUN/TAP uses one vectored write per frame.
- Bounded ingress. `Stack::poll_with_budget` limits the number of frames processed per interface before returning to the application. Timers and egress run on every poll.
- Optional hash-based socket lookup (feature `socket-hashmap`, requires `alloc`). Ingress looks up a bounded set of exact and wildcard bindings. Socket handles and binding precedence are the same as with the fixed-storage tables.
- Socket I/O from multiple application threads (feature `threaded`, requires `std`). One network thread owns the stack and drivers. Each shared socket has bounded queues and wakes the network thread when it has work.

## License

_xarxa_ is distributed under the terms of 0-clause BSD license.

See [LICENSE-0BSD](LICENSE-0BSD.txt) for details.
