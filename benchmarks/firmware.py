"""Measure flash and statically reserved RAM in the upstream board's ELF images."""
import argparse
import json
from pathlib import Path
import subprocess
import sys


def static_ram(elf):
    # The pinned Cortex-M linker script places statics in these RAM sections.
    table = subprocess.check_output(["arm-none-eabi-size", "-A", "-d", elf], text=True)
    sections = {}
    for line in table.splitlines():
        fields = line.split()
        if fields and fields[0] in (".data", ".bss", ".uninit"):
            sections[fields[0]] = int(fields[1])
    if not sections.get(".bss"):
        raise ValueError(f"Missing static RAM sections in {elf}")
    return sum(sections.values())


def measure(bench, output):
    sys.path.insert(0, str(bench.resolve()))
    import codesize

    results = {}
    profiles = [(stack, profile, features) for profile, _, features in codesize.LADDER for stack in codesize.STACKS]
    full = next(features for name, _, features in codesize.LADDER if name == "full")
    profiles.append(("xarxa", "full-sack-ipv6-fragments",
                     [*full, "tcp-sack", "xarxa/ipv6-fragmentation", "xarxa/ipv6-reassembly"]))
    for stack, profile, features in profiles:
        flash = codesize.build(stack, features)
        if flash is None:
            raise RuntimeError(f"Firmware build failed for {stack}/{profile}")
        results[f"{stack}/{profile}"] = {
            "features": features, "flash": flash, "static_ram": static_ram(codesize.ELF),
        }
    output.write_text(json.dumps(results, indent=1, sort_keys=True) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bench", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    measure(args.bench, args.output)
