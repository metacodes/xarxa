"""Adapt the pinned board workloads and peer for a Linux TAP device."""
import argparse
from pathlib import Path
import re
import shutil

HERE = Path(__file__).resolve().parent


def prepare(bench, out):
    out.mkdir(parents=True, exist_ok=True)
    src = out / "src"
    src.mkdir(exist_ok=True)
    for name in ("main.rs", "eth.rs"):
        shutil.copyfile(HERE / name, src / name)
    main = (bench / "src/main.rs").read_text()
    (src / "addresses.rs").write_text("\n".join(re.findall(
        r"^pub const (?:MAC_ADDR|IP_ADDR|IP_PREFIX_LEN|IPV6_ADDR|IPV6_PREFIX_LEN|GATEWAY):[^\n]+", main, re.M
    )) + "\n")
    for name in ("bench.rs", "bench_xarxa.rs", "bench_smoltcp.rs", "bench_lwip.rs"):
        text = (bench / "src" / name).read_text()
        text = text.replace("use defmt::info;", "use std::eprintln as info;")
        text = text.replace("use embassy_time::", "use crate::clock::")
        text = text.replace("defmt::warn!", "eprintln!").replace("defmt::", "")
        text = text.replace("{=[u8]:02x}", "{:02x?}")
        text = text.replace("Ethernet::lwip_input(self.dev, self.netif)", """{
                #[cfg(feature = "bounded-rx")]
                host_input_bounded(self.netif, ETH_RX as u32);
                #[cfg(not(feature = "bounded-rx"))]
                host_input(self.netif);
            }""")
        text = text.replace("Some(Ethernet::<ETH_TX, ETH_RX>::netif_init)", "Some(host_netif_init)")
        text = text.replace("cortex_m::asm::bkpt();", "std::process::exit(0);")
        if name == "bench_xarxa.rs":
            text = text.replace("use crate::eth::Ethernet;", """#[cfg(not(feature = "gso"))]
use crate::eth::Ethernet;
#[cfg(feature = "gso")]
type Device = xarxa::driver_impls::TunTapDriver;
#[cfg(not(feature = "gso"))]
type Device = Ethernet<ETH_TX, ETH_RX>;
const FRAME_SIZE: usize = if cfg!(feature = "gso") { 16384 } else { 1514 };""").replace("run(device: Ethernet<ETH_TX, ETH_RX>)", "run(device: Device)").replace("StaticPool<1514, 64, 4>", "StaticPool<FRAME_SIZE, 64, 4>")
            text = text.replace("stack.poll(now());", "poll(stack);")
            text += """
fn poll(stack: &mut Stack) {
    #[cfg(feature = "bounded-rx")]
    stack.poll_with_budget(now(), core::num::NonZeroUsize::new(ETH_RX).unwrap());
    #[cfg(not(feature = "bounded-rx"))]
    stack.poll(now());
}
"""
        if name == "bench_smoltcp.rs":
            text = text.replace("        self.iface.poll(now(),", """        #[cfg(feature = "bounded-rx")]
        { self.device.rx_left = ETH_RX; }
        self.iface.poll(now(),""")
        if name == "bench.rs":
            text = text.replace("    window_tx_full: u32,", "    peer_start: u64,\n    window_tx_full: u32,")
            text = text.replace("            window_tx_full: stats::", "            peer_start: 0,\n            window_tx_full: stats::")
            text = text.replace("                self.total_bytes = 0;", """                self.total_bytes = 0;
                if cfg!(any(feature = "bench-tcp-tx", feature = "bench-udp-tx")) {
                    self.peer_start = crate::peer_bytes();
                }""")
            text = text.replace("            stop();", """            let delivered = if cfg!(any(feature = "bench-tcp-tx", feature = "bench-udp-tx")) {
                crate::peer_bytes() - self.peer_start
            } else { self.total_bytes };
            println!("sample {} {} {} {}", delivered, total_us, self.total_bytes, tx_full);
            stop();""")
            text = text.replace("bytes: u64, micros: u64", "bytes: u64, micros: u128")
            text = text.replace("bytes * 8 * 1_000_000 / micros / 1000", "(u128::from(bytes) * 8 * 1_000_000 / micros / 1000) as u64")
            text = text.replace("SECS * 1_000_000", "SECS as u128 * 1_000_000")
        (src / name).write_text(text)
    # Retain the benchmark's feature forwarding, buffer limits, and exact
    # protocol versions. Only its board and logging dependencies disappear.
    board = (bench / "Cargo.toml").read_text()
    features = board[board.index("[features]"):board.index("[dependencies]")]
    xarxa_features = '"xarxa/tx-scatter-gather"'
    # A tree that has zero-copy TCP receive keeps a window's worth of segments,
    # as deep as the UDP receive queue the workloads configure.
    if "tcp-rx-zero-copy = " in (bench.parent / "Cargo.toml").read_text():
        xarxa_features += ', "xarxa/tcp-rx-zero-copy", "xarxa/tcp-rx-buf-count-32"'
    features = features.replace('stack-xarxa = ["dep:xarxa"]',
                                f'stack-xarxa = ["dep:xarxa", "dep:static_cell", {xarxa_features}]')
    features += '\ngso = ["stack-xarxa", "xarxa/std", "xarxa/tcp-segmentation-offload"]\n'
    features += 'bounded-rx = []\n'
    deps = board[board.index("[dependencies]"):board.index("embassy-stm32 =")]
    deps = deps.replace('path = ".."', 'path = "../../stack"').replace('static_cell = "2.1"', 'static_cell = { version = "2.1", optional = true }')
    deps = deps.replace('features = ["defmt"]', 'features = []').replace('    "defmt",\n', '')
    (out / "Cargo.toml").write_text('[package]\nname = "xarxa-host-bench"\nversion = "0.1.0"\nedition = "2024"\n[workspace]\nexclude = ["perf-server"]\n'
        + features + deps + '\n[profile.release]\nopt-level = 3\nlto = "fat"\ncodegen-units = 1\n')
    shutil.copy2(HERE / "Cargo.lock", out / "Cargo.lock")
    port = out / "lwip-sys"
    shutil.copytree(bench / "lwip-sys", port, dirs_exist_ok=True)
    arch = port / "port/arch/cc.h"
    arch.write_text("#include <sys/types.h>\n" + arch.read_text())
    opts = port / "port/lwipopts.h"
    opts.write_text(opts.read_text().replace("#define MEM_ALIGNMENT 4", "#define MEM_ALIGNMENT 8"))
    with (port / "port/lwip_port.c").open("a") as f:
        f.write((HERE / "tap.c").read_text())
    with (port / "port/wrapper.h").open("a") as f:
        f.write("\nerr_t host_netif_init(struct netif *);\nvoid host_input(struct netif *);\n")
        f.write("void host_input_bounded(struct netif *, unsigned);\n")
    peer = out / "perf-server"
    shutil.copytree(bench / "perf-server", peer, dirs_exist_ok=True)
    p = peer / "src/main.rs"
    text = p.read_text().replace("fn main() {", """static TCP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static UDP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
use std::sync::atomic::Ordering::Relaxed;
fn main() {
    let counters = std::os::unix::net::UnixListener::bind("/tmp/xarxa-perf.sock").unwrap();
    spawn(move || for stream in counters.incoming() {
        let mut stream = stream.unwrap();
        stream.write_all(&TCP.load(Relaxed).to_le_bytes()).unwrap();
        stream.write_all(&UDP.load(Relaxed).to_le_bytes()).unwrap();
    });""")
    text = text.replace('info!("rx: failed to read from socket; err = {:?}", e);\n            return;\n        }',
        'info!("rx: failed to read from socket; err = {:?}", e);\n            return;\n        }\n        TCP.fetch_add(buf.len() as u64, Relaxed);', 1)
    text = text.replace("                match &mut flow {", "                UDP.fetch_add(n as u64, Relaxed);\n                match &mut flow {")
    p.write_text(text)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("board", type=Path)
    parser.add_argument("out", type=Path)
    args = parser.parse_args()
    prepare(args.board.resolve(), args.out.resolve())
