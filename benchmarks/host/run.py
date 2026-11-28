"""Run the matrix in a private Linux network namespace with two dedicated CPUs."""
import argparse
import fcntl
from itertools import product
import json
import os
from pathlib import Path
import resource
import struct
import subprocess
import time


def ip(*args):
    subprocess.run(["ip", *args], check=True)


def run(bin_dir, cell, repetition, cpu, peer_cpu, gso=False, bounded=False, peer_command=None, udp_rate=None,
        tap_stats=False):
    stack, protocol, direction, family = cell
    with open("/dev/net/tun", "r+b", buffering=0) as tap:
        # TUNSETIFF copies the full 40-byte Linux AArch64 struct ifreq.
        request = struct.pack("16sH22x", b"bench0", 0x5002 if gso else 0x1002)
        fcntl.ioctl(tap, 0x400454ca, request)
        if gso:
            fcntl.ioctl(tap, 0x400454d0, 0)  # TUNSETOFFLOAD: no partial checksums on RX.
        os.set_blocking(tap.fileno(), False)
        ip("link", "set", "bench0", "up")
        ip("addr", "add", "192.168.2.2/24", "dev", "bench0")
        ip("-6", "addr", "add", "fd00::2/64", "dev", "bench0", "nodad")
        counter = Path("/tmp/xarxa-perf.sock")
        counter.unlink(missing_ok=True)
        command = ["taskset", "-c", str(peer_cpu), *(peer_command or [bin_dir / "perf-server"])]
        environment = None if udp_rate is None else {**os.environ, "UDP_RATE_BPS": str(udp_rate)}
        peer = subprocess.Popen(command, env=environment)
        try:
            for _ in range(200):
                if peer.poll() is not None:
                    raise RuntimeError(f"Peer exited with {peer.returncode}")
                if counter.exists():
                    break
                time.sleep(0.01)
            else:
                raise TimeoutError("Peer did not create its readiness socket")
            before = resource.getrusage(resource.RUSAGE_CHILDREN)
            suffix = "-gso" if gso else "-bounded" if bounded else ""
            client = subprocess.run(["taskset", "-c", str(cpu), bin_dir / ("-".join(cell) + suffix)],
                                    stdin=tap, capture_output=True, text=True, timeout=60)
            after = resource.getrusage(resource.RUSAGE_CHILDREN)
            if client.returncode:
                raise RuntimeError(client.stderr)
            tag, delivered, micros, offered, full = client.stdout.strip().split()
            if tag != "sample" or int(delivered) <= 0:
                raise ValueError(f"Invalid sample {client.stdout!r}: {client.stderr}")
            sample = dict(repetition=repetition, stack=stack, protocol=protocol, direction=direction, family=family,
                          delivered_bytes=int(delivered), elapsed_us=int(micros), app_bytes=int(offered),
                          tx_full=int(full), user_s=after.ru_utime-before.ru_utime, system_s=after.ru_stime-before.ru_stime)
            if tap_stats:
                # Fresh netdev per sample. These kernel counts cover warm-up as well as measurement.
                stats = Path("/sys/class/net/bench0/statistics")
                sample["tap"] = {name: int((stats / name).read_text()) for name in
                                 ("tx_packets", "tx_dropped", "rx_packets", "rx_dropped")}
            return sample
        finally:
            peer.terminate()
            peer.wait()
            counter.unlink(missing_ok=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bin", type=Path)
    parser.add_argument("results", type=Path)
    parser.add_argument("--repetitions", type=int, help="default: seven for the matrix, one for the GSO check")
    parser.add_argument("--client-cpu", type=int, default=4)
    parser.add_argument("--peer-cpu", type=int, default=5)
    workloads = list(product(("tcp", "udp"), ("rx", "tx"), ("ipv4", "ipv6")))
    parser.add_argument("--workload", choices=["-".join(w) for w in workloads],
                        help="run a single workload on all three stacks")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--gso-smoke", action="store_true", help="exercise TCPv4 and TCPv6 GSO on the Linux receiver")
    mode.add_argument("--bounded-rx", action="store_true", help="use the binaries built with --bounded-rx")
    mode.add_argument("--tcp-tx-offload", action="store_true",
                      help="compare TCP upload with native segmentation offload where supported")
    parser.add_argument("--udp-rx-rate", type=int, metavar="BIT/S",
                        help="run only UDP receive at the specified upstream wire rate")
    parser.add_argument("--tap-stats", action="store_true", help="also read the fresh TAP's kernel packet counters")
    args = parser.parse_args()
    repetitions = args.repetitions if args.repetitions is not None else (1 if args.gso_smoke else 7)
    if repetitions < 1:
        parser.error("--repetitions must be positive")
    if args.udp_rx_rate is not None and (args.udp_rx_rate <= 0 or args.gso_smoke or args.tcp_tx_offload):
        parser.error("--udp-rx-rate requires a positive rate and a UDP workload")
    if args.workload and (args.gso_smoke or (args.udp_rx_rate and not args.workload.startswith("udp-rx-"))
                          or (args.tcp_tx_offload and not args.workload.startswith("tcp-tx-"))):
        parser.error("--workload does not match the selected comparison")
    ip("link", "set", "lo", "up")
    stacks = ["xarxa", "smoltcp", "lwip"]
    with args.results.open("x", buffering=1) as results:
        if args.gso_smoke:
            for rep, family in product(range(1, repetitions + 1), ("ipv4", "ipv6")):
                sample = run(args.bin, ("xarxa", "tcp", "tx", family), rep, args.client_cpu, args.peer_cpu,
                             gso=True, tap_stats=args.tap_stats)
                print(json.dumps(dict(sample, gso=True)), file=results)
            raise SystemExit(0)
        for rep in range(repetitions):
            for slot, workload in enumerate(workloads):
                if args.workload and "-".join(workload) != args.workload:
                    continue
                if args.udp_rx_rate and workload[:2] != ("udp", "rx"):
                    continue
                if args.tcp_tx_offload and workload[:2] != ("tcp", "tx"):
                    continue
                for offset in range(len(stacks)):
                    cell = (stacks[(rep+slot+offset) % len(stacks)], *workload)
                    gso = args.tcp_tx_offload and cell[0] == "xarxa"
                    sample = run(args.bin, cell, rep+1, args.client_cpu, args.peer_cpu,
                                 gso=gso, bounded=args.bounded_rx, udp_rate=args.udp_rx_rate, tap_stats=args.tap_stats)
                    if args.tcp_tx_offload:
                        sample.update(native_offload=True, gso=gso)
                    if args.udp_rx_rate:
                        sample["udp_rate_bps"] = args.udp_rx_rate
                    if args.bounded_rx:
                        sample["bounded_rx"] = True
                    print(json.dumps(sample), file=results)
                    print(f"{' '.join(cell)} {8 * sample['delivered_bytes'] / sample['elapsed_us']:.3f} Mbit/s", flush=True)
