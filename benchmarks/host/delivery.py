"""Count delivery of a finite paced UDP train inside the receiver's measured window."""
import argparse
import json
from pathlib import Path
import socket
import sys
import tempfile
import time

from run import ip, run


PACKETS = 65536
RATE_BPS = 100_000_000


def send_train(family, result):
    ipv4 = family == "ipv4"
    with socket.socket(socket.AF_INET if ipv4 else socket.AF_INET6, socket.SOCK_DGRAM) as udp:
        udp.bind(("192.168.2.2" if ipv4 else "fd00::2", 4324))
        with socket.socket(socket.AF_UNIX) as ready:
            ready.bind("/tmp/xarxa-perf.sock")
            payload, dest = udp.recvfrom(1500)
            # All original clients warm up for five seconds. Leave a second
            # before starting the train and several seconds after it to drain.
            time.sleep(6)
            # Ethernet header, FCS, preamble, interframe gap, IP and UDP.
            wire = len(payload) + 14 + 4 + 8 + 12 + (20 if ipv4 else 40) + 8
            start = time.monotonic_ns()
            for sent in range(PACKETS):
                due = start + sent * wire * 8 * 1_000_000_000 // RATE_BPS
                ahead = due - time.monotonic_ns()
                if ahead > 1_000_000:
                    time.sleep(ahead / 1_000_000_000)
                if udp.sendto(payload, dest) != len(payload):
                    raise RuntimeError("Incomplete datagram")
            result.write_text(json.dumps(dict(offered_packets=PACKETS, payload_bytes=len(payload),
                                              send_ns=time.monotonic_ns() - start)))
            # The client continues renewing its subscription until its normal
            # measurement window ends. Keep the port open for those renewals.
            while True:
                udp.recvfrom(1500)


def measure(args):
    ip("link", "set", "lo", "up")
    stacks = ("xarxa", "smoltcp", "lwip")
    with tempfile.TemporaryDirectory() as scratch, args.results.open("x", buffering=1) as out:
        sender = Path(scratch) / "sender.json"
        for rep in range(7):
            for i, family in enumerate(("ipv4", "ipv6")):
                for offset in range(3):
                    stack = stacks[(i + rep + offset) % 3]
                    sender.unlink(missing_ok=True)
                    command = [sys.executable, __file__, "peer", family, sender]
                    sample = run(args.bin, (stack, "udp", "rx", family), rep + 1, args.client_cpu,
                                 args.peer_cpu, bounded=True, peer_command=command)
                    counts = json.loads(sender.read_text())
                    packets, remainder = divmod(sample["delivered_bytes"], counts["payload_bytes"])
                    if remainder or packets > PACKETS:
                        raise ValueError(f"Invalid receiver byte count for {stack} {family}")
                    print(json.dumps(dict(stack=stack, family=family, repetition=rep+1,
                                          delivered_packets=packets, **counts)), file=out)


if __name__ == "__main__":
    if sys.argv[1:2] == ["peer"]:
        send_train(sys.argv[2], Path(sys.argv[3]))
    else:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("bin", type=Path, help="workloads built with --bounded-rx")
        parser.add_argument("results", type=Path)
        parser.add_argument("--client-cpu", type=int, default=0)
        parser.add_argument("--peer-cpu", type=int, default=1)
        measure(parser.parse_args())
