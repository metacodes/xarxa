"""Compare both ingress policies on one guest CPU pair for a protocol and direction."""
import argparse
from contextlib import ExitStack
import json
from pathlib import Path

from run import ip, run


def measure(args):
    ip("link", "set", "lo", "up")
    stacks = ("xarxa", "smoltcp", "lwip")
    with ExitStack() as files:
        outputs = {}
        for bounded, suffix in ((False, ""), (True, "-bounded")):
            path = args.results / f"{args.protocol}-{args.direction}{suffix}.jsonl"
            outputs[bounded] = files.enter_context(path.open("x", buffering=1))
        for rep in range(7):
            for family_index, family in enumerate(("ipv4", "ipv6")):
                for offset in range(len(stacks)):
                    position = rep + family_index + offset
                    stack = stacks[position % len(stacks)]
                    cell = (stack, args.protocol, args.direction, family)
                    for bounded in ((False, True) if position % 2 == 0 else (True, False)):
                        sample = run(args.bin, cell, rep + 1, args.client_cpu, args.peer_cpu, bounded=bounded)
                        if bounded:
                            sample["bounded_rx"] = True
                        print(json.dumps(sample), file=outputs[bounded])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bin", type=Path, help="directory containing ordinary and bounded executables")
    parser.add_argument("results", type=Path)
    parser.add_argument("protocol", choices=("tcp", "udp"))
    parser.add_argument("direction", choices=("rx", "tx"))
    parser.add_argument("--client-cpu", type=int, required=True)
    parser.add_argument("--peer-cpu", type=int, required=True)
    measure(parser.parse_args())
