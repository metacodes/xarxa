"""Build the upstream peer and one executable per stack and workload."""
import argparse
from itertools import product
from pathlib import Path
import shutil
import subprocess
import tempfile


def install_binary(source, dest):
    # A smoke run may still have the previous peer open.
    with tempfile.TemporaryDirectory(dir=dest.parent) as scratch:
        staged = Path(scratch) / dest.name
        shutil.copy2(source, staged)
        staged.replace(dest)


def build(work, dest, stacks, gso, bounded=False):
    dest.mkdir(parents=True, exist_ok=True)
    target = dest.parent / "build"
    for stack, protocol, direction, family in product(stacks, ("tcp", "udp"), ("rx", "tx"), ("ipv4", "ipv6")):
        if gso and (stack, protocol, direction) != ("xarxa", "tcp", "tx"):
            continue
        features = f"stack-{stack},bench-{protocol}-{direction},bench-{family}"
        if gso:
            features += ",gso"
        if bounded:
            features += ",bounded-rx"
        subprocess.run(["cargo", "build", "--locked", "--release", "--target-dir", target, "--features", features],
                       cwd=work, check=True)
        suffix = "-gso" if gso else "-bounded" if bounded else ""
        install_binary(target / "release/xarxa-host-bench", dest / (f"{stack}-{protocol}-{direction}-{family}" + suffix))
    subprocess.run(["cargo", "build", "--locked", "--release", "--manifest-path", work / "perf-server/Cargo.toml",
                    "--target-dir", target], cwd=work / "perf-server", check=True)
    install_binary(target / "release/perf-server", dest / "perf-server")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("work", type=Path)
    parser.add_argument("dest", type=Path)
    parser.add_argument("--stacks", nargs="+", default=["xarxa", "smoltcp", "lwip"])
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--gso-smoke", action="store_true")
    mode.add_argument("--bounded-rx", action="store_true", help="limit all stacks to one RX descriptor ring per poll")
    args = parser.parse_args()
    build(args.work.resolve(), args.dest.resolve(), args.stacks, args.gso_smoke, args.bounded_rx)
