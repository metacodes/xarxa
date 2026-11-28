"""Print receiver goodput for a complete benchmark matrix in Mbit/s."""
import argparse
from collections import defaultdict
import csv
from itertools import product
import json
from pathlib import Path
from statistics import median
import sys


STACKS = ("xarxa", "smoltcp", "lwip")
WORKLOADS = tuple(product(("tcp", "udp"), ("rx", "tx"), ("ipv4", "ipv6")))


def read_matrix(path, repetitions=7, *, workloads=WORKLOADS, udp_rate=None, native_offload=False):
    expected = set(product(range(1, repetitions + 1), STACKS, workloads))
    cells = defaultdict(list)
    budgets = set()
    for line in path.read_text().splitlines():
        sample = json.loads(line)
        stack = sample["stack"]
        workload = tuple(sample[key] for key in ("protocol", "direction", "family"))
        key = (sample["repetition"], stack, workload)
        if key not in expected:
            raise ValueError(f"Duplicate or unexpected sample: {key}")
        if (sample.get("gso", False) != (native_offload and stack == "xarxa")
                or sample.get("native_offload", False) != native_offload
                or sample.get("udp_rate_bps") != udp_rate):
            raise ValueError(f"Unexpected offload mode or offered rate: {key}")
        budgets.add(sample.get("bounded_rx", False))
        expected.remove(key)
        size, duration = sample["delivered_bytes"], sample["elapsed_us"]
        if size <= 0 or duration < 15_000_000:
            raise ValueError(f"Incomplete sample: {key}")
        cells[stack, workload].append(8 * size / duration)
    if len(budgets) > 1:
        raise ValueError("Mixed ingress budgets in one matrix")
    if expected:
        raise ValueError(f"Missing {len(expected)} samples")
    return cells


def report(cells, workloads=WORKLOADS):
    print("| Workload | Xarxa | smoltcp | lwIP |")
    print("| --- | ---: | ---: | ---: |")
    for protocol, direction, family in workloads:
        name = f"{protocol.upper()} {direction.upper()} IPv{family[-1]}"
        row = []
        for stack in STACKS:
            values = cells[stack, (protocol, direction, family)]
            row.append(f"{median(values):,.2f} ({min(values):,.2f}–{max(values):,.2f})")
        print("| " + " | ".join([name, *row]) + " |")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("results", type=Path, nargs="+")
    parser.add_argument("--repetitions", type=int, default=7)
    parser.add_argument("--workload", choices=["-".join(w) for w in WORKLOADS])
    parser.add_argument("--csv", action="store_true", help="write machine-readable rates in Mbit/s")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--udp-rx-rate", type=int, help="summarize the UDP receive rate comparison")
    mode.add_argument("--tcp-tx-offload", action="store_true", help="summarize the native offload comparison")
    args = parser.parse_args()
    workloads = WORKLOADS
    if args.udp_rx_rate is not None:
        workloads = tuple(w for w in WORKLOADS if w[:2] == ("udp", "rx"))
    if args.tcp_tx_offload:
        workloads = tuple(w for w in WORKLOADS if w[:2] == ("tcp", "tx"))
    if args.workload:
        workloads = tuple(w for w in workloads if "-".join(w) == args.workload)
        if not workloads:
            parser.error("--workload does not match the selected comparison")
    if args.csv:
        writer = csv.writer(sys.stdout, lineterminator="\n")
        writer.writerow(("matrix", "protocol", "direction", "family", "stack", "runs",
                         "min_mbit_s", "median_mbit_s", "max_mbit_s"))
    for path in args.results:
        cells = read_matrix(path, args.repetitions, workloads=workloads, udp_rate=args.udp_rx_rate,
                            native_offload=args.tcp_tx_offload)
        if args.csv:
            for workload in workloads:
                for stack in STACKS:
                    rates = cells[stack, workload]
                    writer.writerow((path.stem, *workload, stack, len(rates),
                                     *(f"{f(rates):.6f}" for f in (min, median, max))))
        else:
            if len(args.results) > 1:
                print(path.name)
            report(cells, workloads)
