"""Print GNU size's section counts for the ordinary and bounded Linux clients."""
import argparse
import csv
from itertools import product
from pathlib import Path
import subprocess
import sys


def report(directory):
    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(("mode", "stack", "protocol", "direction", "family", "text", "data", "bss"))
    for mode, suffix in (("unlimited", ""), ("bounded", "-bounded")):
        for cell in product(("lwip", "smoltcp", "xarxa"), ("tcp", "udp"), ("rx", "tx"), ("ipv4", "ipv6")):
            binary = directory / ("-".join(cell) + suffix)
            output = subprocess.check_output(["size", "-B", binary], text=True)
            sections = output.splitlines()[-1].split()[:3]
            writer.writerow((mode, *cell, *map(int, sections)))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bin", type=Path)
    report(parser.parse_args().bin)
