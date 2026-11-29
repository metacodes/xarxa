# In-process comparison

This harness runs the upstream workloads for Xarxa, smoltcp and lwIP in one process on any host, macOS included. It needs neither a Linux VM nor a TAP device. It uses the same `bench*.rs` loops and adapter as [the Linux TAP benchmark](../host), with the 24-frame ingress budget. Two changes replace the operating system:

- The TAP file descriptor becomes a pair of single-producer, single-consumer frame rings in memory ([faketap.rs](faketap.rs)). Each adapter call still copies the frame, like `read(2)` and `writev(2)`.
- The Linux kernel and `perf-server` become a minimal peer on a second thread ([peer.rs](peer.rs)). It answers ARP and neighbor solicitations and acknowledges every second TCP segment, like Linux. It fills the advertised window with full-sized segments and floods UDP downloads without pacing.

The rate counts payload delivered to the receiver per second of the client's loop. `run.py` also counts adapter reads, reads that found no frame, and writes per megabyte of payload. On a TAP each of these is a system call.

Without per-call delays the result measures the stack's own CPU work. With `--read-ns`, `--empty-ns` and `--write-ns`, each adapter call first runs a fixed loop of three iterations per nanosecond, about that long on the M1 Max used here. A loop that reads the clock would round each delay to the clock's 41.67 ns tick on macOS, and one calibrated per process would carry that process's clock speed into every delay, so the loop count is fixed. This approximates the system call costs of the real TAP benchmark. The values used below are estimates from the Linux profiles in [../results/tcp-profile.txt](../results/tcp-profile.txt): 450 ns per frame read, 300 ns per read that finds nothing, 1,200 ns per full-sized write and 800 ns per ACK-sized write.

```sh
stage=$(mktemp -d)
python3 benchmarks/inproc/prepare.py "$stage"                  # --root <checkout> snapshots another tree
python3 benchmarks/inproc/run.py build "$stage/inproc/work" "$stage/bin"
python3 benchmarks/inproc/run.py run "$stage/bin" "$stage/cpu.jsonl"
python3 benchmarks/inproc/run.py run "$stage/bin" "$stage/tap-tx.jsonl" --workloads tcp-tx-ipv4 tcp-tx-ipv6 udp-tx-ipv4 udp-tx-ipv6 \
    --read-ns 450 --empty-ns 300 --write-ns 1200
python3 benchmarks/inproc/run.py run "$stage/bin" "$stage/tap-rx.jsonl" --workloads tcp-rx-ipv4 tcp-rx-ipv6 udp-rx-ipv4 udp-rx-ipv6 \
    --read-ns 450 --empty-ns 300 --write-ns 800
python3 benchmarks/inproc/run.py summary "$stage"/*.jsonl
```

On macOS, lwIP's bindings need libclang. `run.py build` points bindgen at the Command Line Tools copy.

The harness does not model kernel scheduling, interrupt coalescing or the cost of crossing into the kernel beyond the fixed delays. A non-zero count of reads that find nothing, without per-call delays, means the client sometimes waited for the peer. When that count is high, the result measures the peer. Use the Linux TAP benchmark for absolute numbers.

## Results

Apple M1 Max, macOS guest, rustc 1.100.1, the host benchmark's release profile, 24-frame ingress budget. Xarxa is built with `tx-scatter-gather`, like the upstream benchmark, and with `tcp-rx-zero-copy` keeping up to 32 segments per socket. Two seconds of warm-up and five of measurement per sample, with rotating stack order. The tables give median goodput in Mbit/s. "Xarxa 31e1e4d" is the tree before the changes below, built with the same harness. [Raw samples](../results/inproc)

The VM ran faster in this session than in earlier ones on the same host, for every stack: the old tree gained 21–26% without delays and 14–17% with them. Compare columns within one table, not with numbers from other runs.

Stack CPU only, no per-call delays, five samples per cell:

| Workload | Xarxa | Xarxa 31e1e4d | smoltcp | lwIP | Xarxa vs fastest peer |
| --- | ---: | ---: | ---: | ---: | ---: |
| TCP RX IPv4 | 91,378 | 66,790 | 49,282 | 75,602 | +20.9% |
| TCP RX IPv6 | 88,383 | 63,105 | 47,579 | 66,402 | +33.1% |
| TCP TX IPv4 | 67,138 | 53,435 | 36,680 | 55,393 | +21.2% |
| TCP TX IPv6 | 68,637 | 56,504 | 34,538 | 52,784 | +30.0% |
| UDP RX IPv4 | 118,959 | 83,444 | 59,251 | 124,389 | -4.4% |
| UDP RX IPv6 | 117,831 | 85,106 | 56,450 | 120,176 | -2.0% |
| UDP TX IPv4 | 98,689 | 73,395 | 44,857 | 78,206 | +26.2% |
| UDP TX IPv6 | 99,839 | 68,898 | 43,640 | 73,387 | +36.0% |

With the per-call delays above, three samples per cell:

| Workload | Xarxa | Xarxa 31e1e4d | smoltcp | lwIP | Xarxa vs fastest peer |
| --- | ---: | ---: | ---: | ---: | ---: |
| TCP RX IPv4 | 16,456 | 15,417 | 14,340 | 11,707 | +14.8% |
| TCP RX IPv6 | 16,278 | 15,375 | 14,257 | 11,372 | +14.2% |
| TCP TX IPv4 | 7,062 | 6,875 | 6,459 | 6,886 | +2.6% |
| TCP TX IPv6 | 7,076 | 6,872 | 6,377 | 6,832 | +3.6% |
| UDP RX IPv4 | 21,093 | 19,833 | 17,895 | 21,390 | -1.4% |
| UDP RX IPv6 | 20,863 | 19,637 | 17,847 | 20,942 | -0.4% |
| UDP TX IPv4 | 8,613 | 8,314 | 7,559 | 8,412 | +2.4% |
| UDP TX IPv6 | 8,471 | 8,132 | 7,535 | 8,250 | +2.7% |

Without delays, the first one or two samples of a workload ran slower for every stack while the host raised its clock, so that table takes the median of five. With fixed loop counts, three runs of one binary under the delays differ by under 1% for most cells and by up to 2%.

Six changes produced these gains:

- **Pool slot reuse.** The static pool started each scan at the most recently claimed slot, so it cycled through all 64 slots, about 97 KB here. Every received frame landed in a buffer that had left the L1 cache. The pool now hands out the lowest free slot, so the slots in use stay as few as the frames in flight. Allocation and release cost the same as before: 5.9–10.2 ns per buffer in `benchmarks/dispatch --example pool`, against 6.7–9.9 ns. This change accounts for most of the UDP receive gain.
- **AArch64 checksum.** 32 independent lanes over 64-byte blocks halve the time for a 1,460-byte payload, from 45 to 20 ns. Other targets keep their implementation.
- **IPv4 header checksum.** Every received packet verifies it and every sent one fills it in. A 20-byte header is now five 32-bit words summed inline, instead of a call to the general checksum. Alternating runs gave +1.9% on UDP RX IPv4 and +2.3% on TCP RX IPv4 without delays. Headers with options take the general path.
- **IPv6 prefix match.** Routing asks whether the destination is on one of the interface's prefixes for every UDP datagram it sends. The IPv6 check built two masked 16-byte arrays byte by byte, 22.7% of the client's CPU in IPv6 UDP transmit. It is now one 128-bit comparison, 2.1%.
- **Zero-copy TCP receive** (feature `tcp-rx-zero-copy`). An in-order segment of 512 octets or more that arrives while the receive buffer is empty stays in its packet buffer until the application reads it, instead of being copied into the ring. Other segments are copied as before, and so is every segment when the pool has no spare buffer. Alternating runs gave +9.3% on TCP RX IPv4 without delays and +3.4% with them.
- **TCP header prediction.** An in-order data segment on an established connection with nothing in flight, no out-of-order data, no timer running and an unchanged window skips the general segment processing. On top of zero-copy receive, alternating runs gave +2.3% on TCP RX IPv4 without delays and +1.4% with them.

TCP RX IPv4 without delays trailed lwIP before zero-copy receive and now leads it. lwIP still writes 342 ACKs per MB to Xarxa's 63, and each of those is a system call on a TAP.

One workload is behind lwIP in both runs:

- **UDP RX.** 4.4% (IPv4) and 2.0% (IPv6) behind without delays, 1.4% and 0.4% with them: a few nanoseconds per datagram. Alternating runs of IPv4 variants, in a later session, show that the stack's per-datagram work does not explain the gap without delays. Verifying the checksum a second time, about 20 ns more per datagram, cost 16.7% without delays and 2.9% with them, so both runs see added work. Removed work, in variants built only to measure:

  | Variant | Without delays | With delays |
  | --- | ---: | ---: |
  | NEON checksum, 4 ns faster for 1,460 bytes | -1.1% | +0.4% |
  | No pool checks, neighbor refresh, own-source check or raw-socket lookup | -1.9% | +1.25% |
  | Only the pool checks removed | not run | +0.5% |
  | Each datagram counted and freed during the poll, like lwIP's callback | -1.2% | +0.6% |

  Without delays, noise is about 2%, and Xarxa and lwIP both sometimes find the ring empty. That run is limited by the peer thread and the copy across cores more than by either stack. With delays, the variants together are worth about as much as the gap, but each needs `unsafe`, drops a check the stack needs, or needs a callback API Xarxa does not have, so none is kept. Before these changes, Xarxa led lwIP on the 10 Gbit/s Linux TAP UDP receive test while it trailed in this model, so the model may favor lwIP here.
