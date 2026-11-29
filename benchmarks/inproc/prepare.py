"""Stage the upstream workloads against an in-memory TAP and a minimal peer.

Only the pinned xarxa-bench archive is fetched. The stack snapshot comes from
`--root`, so two checkouts can be compared with the same harness.
"""
import argparse
import hashlib
import importlib.util
import io
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import urllib.request

HERE = Path(__file__).resolve().parent


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


board = load("board_prepare", HERE.parent / "prepare.py")
host = load("host_prepare", HERE.parent / "host/prepare.py")


def replace(path, old, new):
    text = path.read_text()
    if old not in text:
        raise ValueError(f"{old!r} not found in {path}")
    path.write_text(text.replace(old, new))


def fetch(dest):
    """`board.fetch` for Python versions without `hashlib.file_digest`."""
    url = f"https://codeload.github.com/embassy-rs/xarxa-bench/tar.gz/{board.BENCH}"
    with urllib.request.urlopen(url) as source:
        data = source.read()
    if hashlib.sha256(data).hexdigest() != "a8e36e7b2ad7ef78ebfc1da332a8cd52483bb9f10219676c925f408fdcddebe2":
        raise ValueError("Unexpected xarxa-bench archive")
    with tempfile.TemporaryDirectory(dir=dest.parent) as scratch:
        with tarfile.open(fileobj=io.BytesIO(data)) as archive:
            members = archive.getmembers()
            if any(m.name.startswith("/") or ".." in Path(m.name).parts or m.issym() or m.islnk() for m in members):
                raise ValueError("Unsafe path in archive")
            archive.extractall(scratch, members)
        (Path(scratch) / members[0].name.split("/")[0]).rename(dest)


def prepare(root, stage, warmup, measure):
    stage.mkdir(parents=True, exist_ok=True)
    if any(stage.iterdir()):
        raise ValueError("Choose an empty staging directory")
    stack = stage / "stack"
    board.snapshot(root, stack)
    bench = stack / "bench"
    fetch(bench)
    subprocess.run(["git", "apply", "--whitespace=nowarn", HERE.parent / "xarxa-bench.patch"], cwd=bench, check=True)

    work = stage / "inproc/work"
    host.prepare(bench, work)
    src = work / "src"
    for name in ("main.rs", "faketap.rs", "peer.rs"):
        shutil.copyfile(HERE / name, src / name)
    replace(src / "eth.rs", "use std::fs::File;", "use crate::faketap::File;")
    replace(src / "eth.rs", "File::from(io::stdin().as_fd().try_clone_to_owned().unwrap())", "File")
    replace(src / "bench.rs", "pub const WARMUP_SECS: u64 = 5;", f"pub const WARMUP_SECS: u64 = {warmup};")
    replace(src / "bench.rs", "pub const MEASURE_SECS: u64 = 15;", f"pub const MEASURE_SECS: u64 = {measure};")
    replace(src / "bench.rs", "self.measure_start = Some(now);", "self.measure_start = Some(now);\n                crate::mark();")
    replace(src / "bench.rs", "std::process::exit(0);", "crate::finish();")
    port = work / "lwip-sys/port/lwip_port.c"
    replace(port, "#include <unistd.h>", "#include <unistd.h>\nssize_t faketap_read(void *, size_t);\n"
            "ssize_t faketap_writev(const struct iovec *, int);")
    replace(port, "read(STDIN_FILENO, ", "faketap_read(")
    replace(port, "writev(STDIN_FILENO, ", "faketap_writev(")
    text = port.read_text().replace("errno == EAGAIN", "n == -1")
    port.write_text(text)
    # The board's lock covers the same crates.
    shutil.copy2(HERE.parent / "host/Cargo.lock", work / "Cargo.lock")
    return work


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("stage", type=Path)
    parser.add_argument("--root", type=Path, default=HERE.parent.parent, help="stack checkout to snapshot")
    parser.add_argument("--warmup", type=int, default=2)
    parser.add_argument("--measure", type=int, default=5)
    args = parser.parse_args()
    print(prepare(args.root.resolve(), args.stage.resolve(), args.warmup, args.measure))
