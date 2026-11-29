"""Build and run the in-process matrix, and summarize the samples.

    python3 benchmarks/inproc/run.py build <work> <bin>
    python3 benchmarks/inproc/run.py run <bin> <out.jsonl> [--read-ns N --empty-ns N --write-ns N]
    python3 benchmarks/inproc/run.py summary <out.jsonl> [...]

Goodput is payload delivered to the receiver per wall-clock second of the
client's loop. The per-call delays stand in for the system calls a TAP
adapter makes. Each sample starts a fresh process.
"""
import argparse
from itertools import product
import json
import os
from pathlib import Path
import shutil
import statistics
import subprocess

STACKS = ["xarxa", "smoltcp", "lwip"]
WORKLOADS = [f"{p}-{d}-{f}" for p, d, f in product(("tcp", "udp"), ("rx", "tx"), ("ipv4", "ipv6"))]


def build(work, dest, stacks, workloads):
    dest.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ)
    if shutil.which("xcrun"):
        sdk = subprocess.run(["xcrun", "--show-sdk-path"], capture_output=True, text=True, check=True).stdout.strip()
        env.setdefault("BINDGEN_EXTRA_CLANG_ARGS", f"-isysroot {sdk}")
        env.setdefault("LIBCLANG_PATH", "/Library/Developer/CommandLineTools/usr/lib")
    for stack, workload in product(stacks, workloads):
        protocol, direction, family = workload.split("-")
        features = f"stack-{stack},bench-{protocol}-{direction},bench-{family},bounded-rx"
        subprocess.run(["cargo", "build", "--locked", "--release", "--features", features], cwd=work, env=env, check=True)
        shutil.copy2(work / "target/release/xarxa-host-bench", dest / f"{stack}-{workload}")


def sample(binary, env):
    out = subprocess.run([binary], capture_output=True, text=True, env=env, timeout=600, check=True).stdout
    fields = {}
    for line in out.splitlines():
        name, *values = line.split()
        fields[name] = [int(v) for v in values]
    delivered, micros, _, tx_full = fields["sample"]
    reads, empty, writes, full, retransmits = fields["calls"]
    return dict(mbps=delivered * 8 / micros, bytes=delivered, micros=micros, reads=reads, empty_reads=empty,
                writes=writes, full_writes=full, tx_full=tx_full, peer_retransmits=retransmits)


def run(bins, out, stacks, workloads, repetitions, costs):
    env = dict(os.environ, INPROC_READ_NS=str(costs[0]), INPROC_EMPTY_NS=str(costs[1]), INPROC_WRITE_NS=str(costs[2]))
    with out.open("x") as f:
        for rep, workload in product(range(repetitions), workloads):
            order = stacks[rep % len(stacks):] + stacks[:rep % len(stacks)]
            for stack in order:
                row = dict(stack=stack, workload=workload, rep=rep, read_ns=costs[0], empty_ns=costs[1],
                           write_ns=costs[2], **sample(bins / f"{stack}-{workload}", env))
                print(json.dumps(row), file=f, flush=True)
                print(f"{workload:13} {stack:8} {row['mbps']:10.1f} Mbit/s")


def summary(paths, lead="xarxa"):
    rows = [json.loads(line) for path in paths for line in path.read_text().splitlines()]
    groups = {}
    for row in rows:
        key = (row["read_ns"], row["empty_ns"], row["write_ns"], row["workload"], row["stack"])
        groups.setdefault(key, []).append(row)
    costs = sorted({k[:3] for k in groups})
    for cost in costs:
        print(f"\nper-call delay read/empty/write = {cost[0]}/{cost[1]}/{cost[2]} ns; median Mbit/s (calls per MB)")
        present = {k[4] for k in groups if k[:3] == cost}
        stacks = sorted(present, key=lambda s: (STACKS.index(s) if s in STACKS else -1, s))
        print(f"{'workload':14}" + "".join(f"{s:>30}" for s in stacks) + f"{'lead':>9}")
        for workload in WORKLOADS:
            cells, medians = [], {}
            for stack in stacks:
                group = groups.get((*cost, workload, stack))
                if not group:
                    cells.append(f"{'-':>30}")
                    continue
                medians[stack] = statistics.median(r["mbps"] for r in group)
                mb = sum(r["bytes"] for r in group) / 1e6
                calls = "/".join(f"{sum(r[c] for r in group) / mb:.0f}" for c in ("reads", "empty_reads", "writes"))
                cells.append(f"{medians[stack]:>14.1f} ({calls:>12})")
            if not medians:
                continue
            peers = [v for s, v in medians.items() if s in ("smoltcp", "lwip")]
            lead_cell = f"{(medians[lead] / max(peers) - 1) * 100:+8.2f}%" if lead in medians and peers else ""
            print(f"{workload:14}" + "".join(cells) + lead_cell)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)
    b = sub.add_parser("build")
    b.add_argument("work", type=Path)
    b.add_argument("bin", type=Path)
    r = sub.add_parser("run")
    r.add_argument("bin", type=Path)
    r.add_argument("out", type=Path)
    r.add_argument("--repetitions", type=int, default=3)
    for name in ("read", "empty", "write"):
        r.add_argument(f"--{name}-ns", type=int, default=0)
    s = sub.add_parser("summary")
    s.add_argument("files", type=Path, nargs="+")
    s.add_argument("--lead", default="xarxa", help="stack whose lead over smoltcp and lwIP is shown")
    for p in (b, r):
        p.add_argument("--stacks", nargs="+", default=STACKS)
        p.add_argument("--workloads", nargs="+", default=WORKLOADS)
    args = parser.parse_args()
    if args.command == "build":
        build(args.work.resolve(), args.bin.resolve(), args.stacks, args.workloads)
    elif args.command == "run":
        run(args.bin.resolve(), args.out, args.stacks, args.workloads, args.repetitions,
            (args.read_ns, args.empty_ns, args.write_ns))
    else:
        summary(args.files, args.lead)
