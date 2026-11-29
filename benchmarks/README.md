# Comparing Xarxa, smoltcp and lwIP

The firmware builds and Linux workloads use the same pinned version of the [upstream benchmark](https://github.com/embassy-rs/xarxa-bench/tree/97d172909a8e29d6b5c267c4e31ecff28dc43d16), smoltcp 0.13.1 and lwIP 2.2.1. The board adapter supplies owned buffers to the receive descriptors and releases each transmitted buffer when the DMA descriptor returns. The host adapter uses a Linux TAP device and the upstream TCP and UDP application loops.

The Xarxa source includes the roadmap changes on top of commit `ea72bb335dec9793fd430d2177a69dcf4aca7469`. The Linux and firmware figures below were measured at commit `31e1e4d`. The pool slot reuse, AArch64 checksum, IPv4 header checksum, IPv6 prefix match, zero-copy TCP receive and TCP header prediction changes after it have so far been measured only in process, on macOS: [in-process comparison](inproc/README.md). `sh benchmarks/host/rerun.sh` repeats the single-workload Linux matrix and the 10 Gbit/s UDP receive check. Locked rebuilds reproduced the measured Linux executables byte for byte. [Ordinary TAP binary digests](results/binaries.sha256) · [Bounded ingress binary digests](results/binaries-bounded.sha256)

## Firmware memory

Whole-image flash bytes for the STM32F429, including the Ethernet driver, runtime and application. The upstream size probe sums allocated ELF sections with file contents. Zero-initialized RAM is excluded. The four rows are cumulative. All three stacks use their closest matching protocol features. Xarxa and smoltcp build without an allocator. lwIP uses its configured static memory arena. [Feature lists and byte counts](results/firmware.json)

| Configuration | Xarxa | smoltcp | lwIP |
| --- | ---: | ---: | ---: |
| IPv4 and UDP | 16,808 | 16,836 | 16,956 |
| Add TCP, listener and Reno | 27,520 | 29,464 | 29,764 |
| Add DHCP, DNS, ping and IPv4 reassembly | 36,316 | 43,376 | 38,648 |
| Add IPv6, SLAAC, mDNS, multicast, IPv4 fragmentation and raw IP | 57,080 | 71,996 | 58,624 |

The UDP-only image has the smallest lead, 28 bytes over smoltcp. The full image saves 14,916 bytes against smoltcp and 1,544 bytes against lwIP. These values apply to the specified toolchain, features and linker settings.

The same ELFs reserve the following bytes of static RAM in `.data`, `.bss` and `.uninit`. These counts include the configured packet pools, DMA buffers, socket storage in statics and runtime globals. Local variables, call frames and interrupt stack usage require additional RAM. The workload fixes the buffer counts for each stack.

| Configuration | Xarxa | smoltcp | lwIP |
| --- | ---: | ---: | ---: |
| IPv4 and UDP | 26,056 | 19,280 | 74,024 |
| Add TCP, listener and Reno | 30,152 | 25,424 | 76,256 |
| Add DHCP, DNS, ping and IPv4 reassembly | 30,152 | 25,728 | 77,752 |
| Add IPv6, SLAAC, mDNS, multicast, IPv4 fragmentation and raw IP | 30,152 | 31,208 | 80,740 |

In the UDP-only image the 16 configured payload slots alone occupy 24,224 bytes, more than smoltcp's entire 19,280-byte static RAM reservation. The TCP profiles also reserve four 1,024-byte ring buffers for two sockets. The full profile is the first in this ladder where Xarxa reserves less static RAM than both peers. Applications choose their pool capacity to suit the number of frames that must coexist.

Enabling TCP SACK and IPv6 fragmentation and reassembly on top of Xarxa's full configuration brings its flash to 62,684 bytes, an increase of 5,604 bytes. The ELF reserves 30,152 bytes of static RAM. The stack object is a local variable in this probe. The Cortex-M compiler reports 3,352 bytes for `Stack` in the common full build and 3,800 bytes with those options, an additional 448 bytes. To inspect that layout, use `cargo rustc` in place of the corresponding `cargo build` command printed by the memory probe and append `-- -Zprint-type-sizes`.

![Flash and static RAM for the four firmware configurations](results/footprint.svg)

### Linux executable size

GNU `size -B` on the actual Linux benchmark executables gives the smallest `text + data` for Xarxa in each of the 16 matched comparisons (eight workloads and two ingress policies). For ordinary TCP/IPv4 upload the totals are 351,564 bytes for Xarxa, 369,379 for smoltcp and 379,370 for lwIP. These counts include the host application and Rust runtime. The same binaries reserve 137,520, 37,088 and 110,896 bytes of BSS respectively. The chart includes both data and BSS in static RAM. Process stacks and heap allocations consume additional memory. The host Xarxa application reserves a 64-frame pool, larger than the 16-frame firmware size probe. [All ELF section sizes in bytes](results/host-size.csv)

![Linux benchmark code and static RAM ranges](results/host-footprint.svg)

## Linux throughput

Each workload runs for five seconds of warm-up and fifteen seconds of measurement. TX and RX are relative to the stack under test. The rate counts payload bytes delivered to the receiver. For TX, the upstream peer exposes its cumulative byte count over a local Unix socket. For RX, the stack's application counts bytes read. The raw samples also record application byte counts and client CPU time including warm-up. The `tx_full` diagnostic counts TAP write backpressure for the Rust adapters. The lwIP adapter returns backpressure through its C callback and leaves this diagnostic at zero.

Tests ran on Linux 7.0.12-linuxkit (AArch64) in a 10-vCPU Docker VM with 7.75 GiB of memory on an Apple M1 Max with 64 GiB. CPU affinity refers to guest CPUs. The builds used rustc 1.100.0 and GCC 12.2. The host application's Rust release profile uses optimization level 3, fat LTO and one codegen unit. The network used a 1500-byte IP MTU, software checksums and TCP Reno. Both matrices use ordinary TAP frames, 1,514-byte Xarxa buffers and a 32 KiB TCP window. Xarxa enables `tx-scatter-gather` to write a borrowed payload with its headers. smoltcp writes the frame built in its transmit token. lwIP writes the pbuf chain supplied by its network interface. The first matrix drains ingress until the driver runs dry. In the second, each stack processes up to 24 frames per application poll, the upstream RX descriptor count. Xarxa uses `Stack::poll_with_budget`, smoltcp's TAP device limits its receive tokens, and lwIP's TAP input loop limits its reads.

Each protocol and direction used one private network namespace and one guest CPU pair for both ingress policies. UDP receive used CPUs 0 and 1, TCP receive 2 and 3, TCP transmit 4 and 5, and UDP transmit 6 and 7. The four groups ran concurrently. Within each group the runner rotates the stack order and alternates which policy runs first. Each sample starts a fresh peer, client and TAP. Compare the three stacks on the same workload. The groups and faster-link tests share the VM and host. The upstream UDP download source paces traffic for a 100 Mbit/s Ethernet link by default. Leave `UDP_RATE_BPS` unset to reproduce the main measurements. After Ethernet and protocol overhead this allows about 95.71 Mbit/s of IPv4 payload or 94.41 Mbit/s of IPv6 payload. The other workloads use the capacity of the virtual link.

### One workload at a time

The complete matrix was also run with only one client and its peer active on the VM, after the other comparisons, builds and diagnostics finished. The client used CPU 4, the peer used CPU 5 and all three stacks used the 24-frame ingress budget. Xarxa led both TCP receive workloads and both UDP transmit workloads in each of the seven rounds. The fastest peer was smoltcp for TCP receive and lwIP for UDP transmit. The table gives median (minimum–maximum) application goodput in Mbit/s over seven runs. [All 168 single-workload measurements](results/throughput-isolated.jsonl)

| Workload | Xarxa | smoltcp | lwIP |
| --- | ---: | ---: | ---: |
| TCP RX IPv4 | 9,013.86 (8,813.19–9,117.83) | 8,673.62 (8,407.15–8,697.74) | 6,975.41 (6,718.42–7,284.34) |
| TCP RX IPv6 | 8,981.19 (8,964.40–9,011.72) | 8,596.29 (8,450.98–8,643.14) | 6,741.30 (6,295.27–7,179.17) |
| TCP TX IPv4 | 5,535.35 (5,528.72–5,548.49) | 4,836.56 (4,789.85–4,856.43) | 5,537.79 (5,456.52–5,557.02) |
| TCP TX IPv6 | 5,499.85 (5,394.06–5,545.11) | 4,759.35 (4,730.27–4,803.23) | 5,505.51 (5,433.40–5,513.35) |
| UDP RX IPv4 | 95.71 (95.70–95.71) | 95.71 (95.71–95.72) | 95.71 (95.70–95.71) |
| UDP RX IPv6 | 94.41 (94.40–94.41) | 94.41 (94.41–94.41) | 94.41 (94.41–94.41) |
| UDP TX IPv4 | 9,336.67 (9,005.84–9,436.08) | 6,053.26 (5,992.84–6,069.85) | 6,961.98 (6,856.37–6,997.58) |
| UDP TX IPv6 | 9,115.44 (8,822.15–9,306.77) | 5,806.91 (5,611.09–5,845.01) | 6,756.69 (6,724.91–6,821.28) |

For ordinary TCP transmit, lwIP's medians were higher by 0.044% on IPv4 and 0.103% on IPv6. Xarxa was faster in three of the seven paired rounds in each family. For paced UDP receive, smoltcp led Xarxa by 0.000734 Mbit/s on IPv4 and 0.003098 Mbit/s on IPv6. Those differences amount to roughly one and four full datagrams over a 15-second measurement window. The fixed-count delivery experiment below measured all three stacks receiving every datagram.

![One workload at a time on Linux TAP](results/throughput-isolated.svg)

### Concurrent workloads with unlimited ingress

Receiver goodput in Mbit/s. Each cell gives the median of seven samples and the observed minimum and maximum. [All 168 measurements](results/throughput.jsonl)

| Workload | Xarxa | smoltcp | lwIP |
| --- | ---: | ---: | ---: |
| TCP RX IPv4 | 5,475.79 (3,550.49–7,417.26) | 6,158.78 (4,878.73–7,168.43) | 5,769.04 (4,246.78–6,145.09) |
| TCP RX IPv6 | 6,309.96 (4,647.18–8,722.09) | 6,226.06 (4,592.38–7,040.76) | 5,227.51 (4,290.22–5,845.88) |
| TCP TX IPv4 | 3,850.82 (1,916.85–4,899.97) | 3,294.68 (2,988.02–4,176.75) | 3,631.78 (2,801.68–4,817.56) |
| TCP TX IPv6 | 3,835.20 (3,299.33–5,731.65) | 3,388.30 (2,885.80–4,141.74) | 3,669.88 (2,896.24–4,770.72) |
| UDP RX IPv4 | 95.44 (94.19–95.67) | 95.40 (94.90–95.71) | 95.71 (95.65–95.72) |
| UDP RX IPv6 | 94.19 (94.11–94.40) | 94.16 (93.78–94.37) | 94.40 (94.39–94.41) |
| UDP TX IPv4 | 5,199.90 (3,017.20–7,881.16) | 4,277.13 (3,292.20–4,979.51) | 4,736.06 (3,554.63–5,874.65) |
| UDP TX IPv6 | 5,742.41 (4,731.97–7,369.51) | 3,976.50 (2,909.39–4,742.57) | 4,782.66 (2,104.26–5,878.21) |

![Linux TAP goodput with unlimited ingress](results/throughput.svg)

### Concurrent workloads with a 24-frame ingress budget

Receiver goodput in Mbit/s. Each cell gives the median of seven samples and the observed minimum and maximum. [All 168 measurements](results/throughput-bounded.jsonl)

| Workload | Xarxa | smoltcp | lwIP |
| --- | ---: | ---: | ---: |
| TCP RX IPv4 | 6,258.94 (3,562.12–7,399.16) | 6,416.07 (4,794.87–7,369.78) | 5,466.45 (4,492.71–6,292.98) |
| TCP RX IPv6 | 6,031.35 (4,432.10–8,390.20) | 6,206.41 (4,475.35–7,042.85) | 5,269.49 (4,362.51–6,604.09) |
| TCP TX IPv4 | 3,574.30 (2,004.37–4,970.06) | 3,771.29 (2,940.14–4,123.78) | 3,651.85 (3,010.94–4,776.73) |
| TCP TX IPv6 | 3,991.93 (3,377.93–5,594.80) | 3,279.88 (2,843.72–4,096.03) | 3,700.17 (3,313.81–4,887.34) |
| UDP RX IPv4 | 95.71 (95.69–95.71) | 95.71 (95.69–95.71) | 95.71 (95.70–95.71) |
| UDP RX IPv6 | 94.41 (94.40–94.41) | 94.41 (94.40–94.42) | 94.41 (94.40–94.43) |
| UDP TX IPv4 | 5,955.35 (2,860.59–7,706.58) | 4,073.22 (3,330.82–4,905.41) | 4,909.51 (2,989.76–5,942.88) |
| UDP TX IPv6 | 6,030.19 (4,446.69–7,459.65) | 4,086.50 (3,096.43–4,818.76) | 4,942.91 (3,196.94–5,908.88) |

![Linux TAP goodput with 24-frame ingress budget](results/throughput-bounded.svg)

Under these concurrent workloads, Xarxa led five of eight unlimited-ingress medians. With bounded ingress it led three and tied lwIP on IPv6 UDP receive. smoltcp led both TCP receive workloads and IPv4 TCP transmit in the bounded run. With either ingress policy, Xarxa had the highest UDP transmit median in both address families. Host CI builds ran during part of the concurrent campaign. [All medians and ranges in CSV](results/summary.csv)

### Where time and packets went

The static packet pool scans occupancy flags starting at a hint. Updating that hint only when a buffer was freed meant a burst of allocations repeatedly scanned the same occupied slots. Updating the existing hint on a successful claim also skips that prefix. The slot flags still decide ownership. In a Linux allocation and release benchmark, bursts of 1, 8, 24 and 48 buffers cost 11.0, 11.0, 26.8 and 53.4 ns per packet before the change, and 11.0, 6.7, 6.7 and 6.7 ns afterward. Each point is the median of five alternating runs. There is no additional pool storage. A separate seven-pair bounded UDP/IPv6 receive comparison gave 8.490 and 8.530 Gbit/s on the same guest CPU pair. The three-pair TCP/IPv4 transmit medians were 5.496 and 5.504 Gbit/s. Run `cargo run --release --locked --manifest-path benchmarks/dispatch/Cargo.toml --example pool` to measure pool bursts. [Allocation samples](results/pool.csv) · [Paired throughput samples](results/pool-throughput.jsonl) · [Earlier unlimited matrix](results/pre-pool/throughput.jsonl) · [Earlier bounded matrix](results/pre-pool/throughput-bounded.jsonl)

A pair of short Linux gprofng profiles of IPv4 TCP on an earlier optimization build each recorded 0.199 CPU seconds. During receive, TAP reads and writes accounted for 76.88% of the samples and the checksum for 8.54%. During transmit, TAP reads and vectored writes accounted for 75.88% and the checksum for 7.54%. These samples locate costs in the client. [Function profiles and profiled binary digests](results/tcp-profile.txt)

Xarxa now sums payload bytes in independent lanes on AArch64 and uses a scatter/gather write for drivers that accept borrowed slices. The TCP ring can supply two slices across a wrap. In an alternating three-run IPv4 TCP upload experiment, the median rose from 4.61 Gbit/s with a contiguous frame (`perf-v3`) to 5.35 Gbit/s with scatter/gather (`scatter-bin`). Both used one system call per transmitted frame and computed software checksums. The `bin` rows are lwIP. [Transmit experiment](results/scatter.jsonl) · [Earlier seven-run matrix](results/before/throughput.jsonl)

A further TCP transmit experiment passed the segment header length into the emitter and skipped option processing for a 20-byte TCP header. On the same guest CPU pair, seven alternating trials per family gave 5.547 Gbit/s for the measured build and 5.454 for the experiment on IPv4. IPv6 gave 5.484 and 5.445 Gbit/s. The pairwise results changed direction across trials. The measured build retains the original emitter. Each sample identifies its binary by SHA-256. [All 28 samples](results/tcp-options-ab.jsonl) · [Experimental source diff](results/tcp-options-ab.patch)

The paced UDP source can deliver bursts after a scheduling delay. An unlimited poll can fill the UDP socket's 32-entry queue before the application gets control again. In three instrumented IPv4 runs, the queue rejected 75, 842 and 34 datagrams. With a 24-frame budget the counts were zero in all three runs. These counters cover both warm-up and measurement. [Queue counters](results/udp-queue-drops.jsonl)

To check delivery independently of where the measurement interval cuts the continuous stream, a second peer sent exactly 65,536 full-sized datagrams at the same 100 Mbit/s wire rate and allowed the receiver to drain. Each of the three stacks delivered all 917,504 datagrams across seven runs per IP family with bounded ingress. The finite train measures delivery at the offered rate. The continuous workload above measures received payload per unit time. [All 42 finite trains](results/delivery.jsonl)

A separate Linux TCP GSO check uses 16,384-byte Xarxa pool buffers, the same IP MTU and a TAP with a ten-byte virtio network header. Two runs per address family on guest CPUs 2 and 3 delivered 14.62–14.87 GB each to the TCP peer (7.80–7.93 Gbit/s). [GSO samples](results/gso.jsonl)

### Faster links and native offload

Two seven-run comparisons exercise the upstream workloads beyond the 100 Mbit/s UDP source and software-only TCP transmit. For UDP, the original peer targets 10 Gbit/s of wire traffic on CPUs 8 and 9. All three receivers use a 24-frame budget. The rate below counts bytes delivered to the application. Scheduling and the sender's capacity affect how closely it follows its target. For TCP, the client and peer use the same CPUs after the faster-link UDP comparison finishes. Xarxa enables its native TCP segmentation feature on a virtio-header TAP with 16,384-byte pool slots. The smoltcp and lwIP adapters send normal frames on ordinary TAP. All three use a 1500-byte IP MTU and the same TCP window. The 64-slot Xarxa host pool reserves an extra 951,680 bytes of payload capacity in the offload build. A single write can then submit several segments. [UDP samples](results/udp-rx-10g.jsonl) · [TCP samples](results/tcp-offload.jsonl)

Median application goodput in Gbit/s.

| Workload | Xarxa | smoltcp | lwIP |
| --- | ---: | ---: | ---: |
| UDP RX IPv4 | 9.327 | 8.969 | 9.059 |
| UDP RX IPv6 | 7.411 | 7.602 | 7.537 |
| TCP TX IPv4 | 6.668 | 3.319 | 3.876 |
| TCP TX IPv6 | 6.353 | 3.241 | 4.299 |

![UDP receive with a faster sender and TCP upload with native offload](results/extended.svg)

A further seven runs per stack with only the IPv6 UDP workload active on CPUs 4 and 5 delivered 8.478 Gbit/s for Xarxa, 8.370 for smoltcp and 8.354 for lwIP. The sender target and ingress budget match the faster-link UDP comparison. [Single-workload UDP samples](results/isolated-udp6.jsonl)

In two further 10 Gbit/s UDP trials per stack and family on CPUs 6 and 7, the fresh TAP reported 13.82–14.13 million transmitted packets per IPv6 run and 664–22,439 kernel transmit drops. For IPv4 it reported 16.15–16.22 million transmitted packets. From the kernel’s perspective this is traffic headed to the userspace receiver. These whole-run counts include warm-up. Repeat the faster-link UDP run with `--tap-stats --repetitions 2` to record the counters. [Kernel packet counters](results/tap-counters.jsonl)

### Before the pool change

On the build preceding the pool optimization, after the comparison matrices and diagnostic runs ended, two close comparisons were repeated, one at a time, on guest CPUs 4 and 5. Each used the same executables, seven trials per stack, rotating stack order, five seconds of warm-up and fifteen seconds of measurement. The TCP case used normal frames, software checksums and unlimited ingress. The UDP case used the faster sender and 24-frame budget. These additional medians are reported separately from the main matrices. [TCP samples](results/pre-pool/isolated-tcp4.jsonl) · [UDP samples](results/pre-pool/isolated-udp6.jsonl)

| Workload (Gbit/s) | Xarxa | smoltcp | lwIP |
| --- | ---: | ---: | ---: |
| TCP TX IPv4, unlimited ingress | 5.526 | 4.814 | 5.452 |
| UDP RX IPv6, 10 Gbit/s target | 8.510 | 8.529 | 8.480 |

A third isolated run used the upstream 100 Mbit/s source, the same 24-frame budget and IPv6. The medians were 94.408653 Mbit/s for Xarxa, 94.410202 for smoltcp and 94.408653 for lwIP. Use `--bounded-rx --workload udp-rx-ipv6` without a rate override to repeat it. [Paced UDP samples](results/pre-pool/isolated-paced6.jsonl)

To repeat, add `--workload tcp-tx-ipv4` to the ordinary run. Once it finishes, run the bounded client with `--udp-rx-rate 10000000000 --workload udp-rx-ipv6` on the same CPUs. Pass the corresponding workload flags to `summary.py` to inspect either file.

## Socket count

This additional Xarxa benchmark binds distinct UDP ports on a bare-IP interface, injects one IPv4 packet through the driver for each `Stack::poll`, then receives it from the selected socket. Both builds enable `alloc`. Destination ports follow the same deterministic sequence. Each process warms up for 10,000 packets and times the next 100,000, including the driver, IP processing and socket receive. The figures are median nanoseconds per delivered packet over seven alternating runs on one Linux ARM64 CPU. [Benchmark source](dispatch/src/main.rs) · [Raw timings](results/dispatch.csv)

| UDP sockets | Linear scan | Hash index |
| ---: | ---: | ---: |
| 1 | 62.7 | 549.7 |
| 64 | 119.3 | 561.7 |
| 1,024 | 680.2 | 589.3 |
| 4,096 | 3,298.3 | 594.1 |

The linear scan is cheaper for the small tables. At 4,096 sockets the hash index delivers packets about 5.6 times faster. Lookup checks a bounded set of binding keys. Other work such as polling TCP timers can still depend on the number of open sockets.

```sh
cargo run --release --locked --manifest-path benchmarks/dispatch/Cargo.toml -- 4096
cargo run --release --locked --manifest-path benchmarks/dispatch/Cargo.toml --features indexed -- 4096
```

## Reproduction

From the repository root, use Python 3.12 or later to create a fresh staging directory. The script verifies archive digests, applies the benchmark adapter and copies a snapshot of the current stack. Choose a location outside the checkout. The board dependency lock and separate host lock pin the Cargo dependencies.

```sh
stage=$(mktemp -d)
python3 benchmarks/prepare.py "$stage"
```

### Firmware

Install Rust nightly-2026-11-26 with rust-src, Arm GNU Toolchain 14.3.Rel1 and libclang. Set `PATH` so `arm-none-eabi-gcc` is available. The memory probe rebuilds each firmware using the upstream feature ladder, then reads flash and static RAM from that build's ELF. The optional upstream chart command uses the same flash measurement.

```sh
RUSTUP_TOOLCHAIN=nightly-2026-11-26 python3 benchmarks/firmware.py "$stage/stack/bench" "$stage/firmware.json"
(cd "$stage/stack/bench" && RUSTUP_TOOLCHAIN=nightly-2026-11-26 python3 codesize.py --rerun)
```

The same staged board crate builds the actual throughput firmware. Its upstream README describes the STM32F429 Ethernet setup and the peer. The board throughput charts in the project README come from the published upstream run. This comparison cross-compiled the board firmware and measured throughput on Linux.

### Linux TAP

Build the workloads and peer first. The benchmark container requires Docker with Linux ARM64 support. Its network namespace owns the TAP. The runner needs two available CPU IDs, /dev/net/tun and NET_ADMIN inside that namespace. Set the CPU IDs to match the machine when reproducing elsewhere.

```sh
scripts="$PWD/benchmarks/host"
python3 "$scripts/prepare.py" "$stage/stack/bench" "$stage/host/work"
docker build --platform linux/arm64 -t xarxa-benchmark:local "$scripts"
docker run --rm --platform linux/arm64 \
    -v "$stage:/work" -v "$scripts:/scripts:ro" -e CARGO_HOME=/work/host/cargo \
    xarxa-benchmark:local python3 /scripts/build.py /work/host/work /work/host/bin
docker run --rm --platform linux/arm64 --network none --cpuset-cpus=4,5 \
    --cap-add NET_ADMIN --device /dev/net/tun \
    -v "$stage/host:/data" -v "$scripts:/scripts:ro" \
    xarxa-benchmark:local python3 /scripts/run.py /data/bin /data/throughput.jsonl
python3 "$scripts/summary.py" "$stage/host/throughput.jsonl"
```

For the paired campaign, build the ordinary and `--bounded-rx` clients into the same directory. Create `$stage/host/paired`. Start four containers as above with the CPU sets and arguments below. On a smaller VM the same groups can run sequentially on one CPU pair. For example, the TCP receive container runs `python3 /scripts/paired.py /data/bin /data/paired tcp rx --client-cpu 2 --peer-cpu 3`. After they finish, concatenate the four ordinary files into `throughput.jsonl` and the four `-bounded.jsonl` files into `throughput-bounded.jsonl`. The summary and plotting commands check that every stack, family, direction and repetition occurs exactly once. To reproduce the host ELF table, run `python3 /scripts/size.py /data/bin` inside the build container with the binaries mounted at that path.

| Protocol | Direction | Client CPU | Peer CPU |
| --- | --- | ---: | ---: |
| UDP | RX | 0 | 1 |
| TCP | RX | 2 | 3 |
| TCP | TX | 4 | 5 |
| UDP | TX | 6 | 7 |

To run a full bounded matrix one workload at a time, build with `--bounded-rx`, give the container CPUs 4 and 5 and run `python3 /scripts/run.py /data/bin /data/throughput-isolated.jsonl --bounded-rx`. To repeat the finite UDP train, give the container CPUs 0 and 1 and run `python3 /scripts/delivery.py /data/bin /data/delivery.jsonl` against the bounded binaries. Each JSONL output is created exclusively to preserve earlier runs.

To check GSO separately, repeat the build with `--gso-smoke` and the run with `--gso-smoke --repetitions 2 --client-cpu 2 --peer-cpu 3`, using the corresponding CPU set and a fresh result file.

For the faster-link UDP comparison, point the runner at the bounded binaries and add `--bounded-rx --udp-rx-rate 10000000000 --client-cpu 8 --peer-cpu 9`. Save this as `udp-rx-10g.jsonl`. For the native TCP offload comparison, build ordinary and GSO executables into the same directory and run with `--tcp-tx-offload --client-cpu 8 --peer-cpu 9`. Save this as `tcp-offload.jsonl`. The matching `--udp-rx-rate` and `--tcp-tx-offload` flags on `summary.py` validate and summarize those comparisons.

To render the charts, put the two paired throughput JSONL files and `firmware.json` in one directory. Include `throughput-isolated.jsonl` for the single-workload chart, the two additional comparison files to render the faster-link chart, and `host-size.csv` to render the Linux executable footprint. Run `python3 benchmarks/plot.py <directory>` with Matplotlib installed. To export the main medians and ranges, use `python3 benchmarks/host/summary.py --csv <directory>/throughput.jsonl <directory>/throughput-bounded.jsonl <directory>/throughput-isolated.jsonl`.
