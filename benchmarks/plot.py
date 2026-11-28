"""Plot the measured Linux goodput ranges and the firmware section sizes."""
import argparse
import csv
import json
from pathlib import Path
from statistics import median

import matplotlib
matplotlib.use("svg")
from matplotlib import pyplot as plt
from matplotlib.lines import Line2D
from matplotlib.patches import Patch

from host.summary import STACKS, read_matrix


LABELS = ("Xarxa", "smoltcp", "lwIP")
COLORS = ("#256aa2", "#bc502c", "#30805d")
matplotlib.rcParams.update({"svg.fonttype": "none", "svg.hashsalt": "xarxa-benchmarks",
                            "axes.spines.top": False, "axes.spines.right": False,
                            "axes.spines.left": False, "font.size": 10})


def rates_panel(ax, cells, protocol, direction, title, *, paced=False):
    scale = 1 if paced else 1000
    ax.set_title(title, loc="left")
    ax.set_xlabel("Mbit/s  ·  paced sender" if paced else "Gbit/s")
    ax.set_yticks([1, 0], ["IPv4", "IPv6"])
    ax.set_ylim(-0.48, 1.48)
    ax.grid(axis="x", alpha=0.2)
    ax.tick_params(axis="y", length=0)
    for group, family in enumerate(("ipv4", "ipv6")):
        for i, (stack, color) in enumerate(zip(STACKS, COLORS)):
            rates = [n / scale for n in cells[stack, (protocol, direction, family)]]
            y = 1 - group + (1 - i) * 0.21
            ax.hlines(y, min(rates), max(rates), color=color, linewidth=2)
            ax.plot(median(rates), y, "o", color=color, markersize=7)
    if not paced:
        ax.set_xlim(left=0)


def range_legend(fig, title="Dot = median     Line = minimum to maximum across seven runs"):
    handles = [Line2D([], [], marker="o", color=c, label=n) for c, n in zip(COLORS, LABELS)]
    fig.legend(handles=handles, loc="outside lower center", ncol=3, frameon=False, title=title)


def throughput(results, name, title):
    cells = read_matrix(results / f"{name}.jsonl")
    fig, axes = plt.subplots(2, 2, figsize=(10, 6.4), layout="constrained")
    fig.suptitle(title, fontsize=17, fontweight="bold")
    for ax, (proto, direction) in zip(axes.flat, (("tcp", "rx"), ("tcp", "tx"), ("udp", "rx"), ("udp", "tx"))):
        label = f"{proto.upper()} {'receive' if direction == 'rx' else 'transmit'}"
        rates_panel(ax, cells, proto, direction, label, paced=(proto, direction) == ("udp", "rx"))
    range_legend(fig)
    fig.savefig(results / f"{name}.svg", metadata={"Date": None})
    plt.close(fig)


def extended_links(results):
    fig, axes = plt.subplots(1, 2, figsize=(10, 3.8), layout="constrained")
    fig.suptitle("Linux TAP  ·  faster links and native offload", fontsize=17, fontweight="bold")
    for ax, name, proto, direction, title, options in (
        (axes[0], "udp-rx-10g", "udp", "rx", "UDP receive  ·  10 Gbit/s sender target", {"udp_rate": 10_000_000_000}),
        (axes[1], "tcp-offload", "tcp", "tx", "TCP transmit  ·  native GSO where available", {"native_offload": True}),
    ):
        workloads = [(proto, direction, family) for family in ("ipv4", "ipv6")]
        cells = read_matrix(results / f"{name}.jsonl", workloads=workloads, **options)
        rates_panel(ax, cells, proto, direction, title)
    range_legend(fig)
    fig.savefig(results / "extended.svg", metadata={"Date": None})
    plt.close(fig)


def footprint(results):
    rows = json.loads((results / "firmware.json").read_text())
    fig, axes = plt.subplots(1, 2, figsize=(10, 4.5), layout="constrained")
    fig.suptitle("STM32F429  ·  whole-image footprint", fontsize=17, fontweight="bold")
    profiles = ("bare", "tcp", "client", "full")
    for ax, (field, title) in zip(axes, (("flash", "Flash"), ("static_ram", "Static RAM"))):
        ax.set_title(title, loc="left")
        ax.set_xlabel("KiB")
        ax.set_yticks(range(4), ["IPv4 + UDP", "+ TCP", "+ Client services", "+ IPv6 and raw IP"])
        ax.set_axisbelow(True)
        ax.grid(axis="x", alpha=0.2)
        ax.tick_params(axis="y", length=0)
        for i, (stack, color) in enumerate(zip(STACKS, COLORS)):
            sizes = [rows[f"{stack}/{profile}"][field] / 1024 for profile in profiles]
            ax.barh([j + (i - 1) * 0.23 for j in range(4)], sizes, height=0.20, color=color)
        ax.invert_yaxis()
    fig.legend(handles=[Patch(facecolor=c, label=n) for c, n in zip(COLORS, LABELS)],
               loc="outside lower center", ncol=3, frameon=False)
    fig.savefig(results / "footprint.svg", metadata={"Date": None})
    plt.close(fig)


def host_footprint(results):
    with (results / "host-size.csv").open() as source:
        rows = [row for row in csv.DictReader(source) if row["mode"] == "unlimited"]
    fig, axes = plt.subplots(1, 2, figsize=(10, 4), layout="constrained")
    fig.suptitle("Linux TAP  ·  executable footprint", fontsize=17, fontweight="bold")
    for ax, title, sections in zip(axes, ("Code and initialized data", "Static RAM"),
                                   (("text", "data"), ("data", "bss"))):
        ax.set_title(title, loc="left")
        ax.set_xlabel("KiB")
        ax.set_yticks([1, 0], ["TCP", "UDP"])
        ax.tick_params(axis="y", length=0)
        ax.set_ylim(-0.48, 1.48)
        ax.grid(axis="x", alpha=0.2)
        for group, protocol in enumerate(("tcp", "udp")):
            for i, (stack, color) in enumerate(zip(STACKS, COLORS)):
                sizes = [sum(int(row[s]) for s in sections) / 1024 for row in rows
                         if row["protocol"] == protocol and row["stack"] == stack]
                if len(sizes) != 4:
                    raise ValueError(f"Expected four executable sizes for {protocol}/{stack}")
                y = 1 - group + (1 - i) * 0.21
                ax.hlines(y, min(sizes), max(sizes), linewidth=2, color=color)
                ax.plot(median(sizes), y, "o", color=color)
        ax.set_xlim(left=0)
    range_legend(fig, "Dot = median     Line = range across IPv4/IPv6 receive and transmit executables")
    fig.savefig(results / "host-footprint.svg", metadata={"Date": None})
    plt.close(fig)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("results", nargs="?", type=Path, default=Path(__file__).parent / "results")
    args = parser.parse_args()
    throughput(args.results, "throughput", "Linux TAP  ·  concurrent workloads, unlimited ingress")
    throughput(args.results, "throughput-bounded", "Linux TAP  ·  concurrent workloads, 24 frames per poll")
    if (args.results / "throughput-isolated.jsonl").exists():
        throughput(args.results, "throughput-isolated", "Linux TAP  ·  one workload at a time, 24 frames per poll")
    footprint(args.results)
    if (args.results / "host-size.csv").exists():
        host_footprint(args.results)
    if any((args.results / f).exists() for f in ("udp-rx-10g.jsonl", "tcp-offload.jsonl")):
        extended_links(args.results)
