"""Stage the pinned upstream benchmarks beside a snapshot of the local stack."""
import argparse
import hashlib
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tempfile
import urllib.request

HERE = Path(__file__).resolve().parent
BENCH = "97d172909a8e29d6b5c267c4e31ecff28dc43d16"
HAL = "4a76653f40b7c745d967d3f4cc0cc0d06b9e8210"
PAC = "stm32-data-c4bec50293a31ad80084f76cce851caf5f16e38d"
UNITRAIT = "bb96601b3d293fa27d1ca2891f6ea148e534e433"


def snapshot(root, stack):
    stack.mkdir(exist_ok=True)
    for name in ("src", "xarxa-driver", "examples", "tests"):
        shutil.copytree(root / name, stack / name, dirs_exist_ok=True)
    for name in ("Cargo.toml", "Cargo.lock", "build.rs", "README.md", "LICENSE-0BSD.txt"):
        shutil.copy2(root / name, stack / name)


def fetch(repo, ref, dest, digest):
    with tempfile.TemporaryDirectory(dir=dest.parent) as scratch:
        work = Path(scratch)
        archive = work / "source.tar.gz"
        url = f"https://codeload.github.com/embassy-rs/{repo}/tar.gz/{ref}"
        with urllib.request.urlopen(url) as source, archive.open("wb") as out:
            shutil.copyfileobj(source, out)
        with archive.open("rb") as stream:
            if hashlib.file_digest(stream, "sha256").hexdigest() != digest:
                raise ValueError(f"Unexpected archive for {repo} at {ref}")
        with tarfile.open(archive) as source:
            name = source.next().name.split("/")[0]
            source.extractall(work, filter="data")
        (work / name).rename(dest)


def prepare(stage):
    stage.mkdir(parents=True, exist_ok=True)
    if any(stage.iterdir()):
        raise ValueError("Choose an empty staging directory")
    stack = stage / "stack"
    snapshot(HERE.parent, stack)
    bench = stack / "bench"
    fetch("xarxa-bench", BENCH, bench, "a8e36e7b2ad7ef78ebfc1da332a8cd52483bb9f10219676c925f408fdcddebe2")
    fetch("embassy", HAL, stage / "embassy", "cd9015a1b9f67bc09bbd3225289481120f6ead60df903a81c9e12d539c70f8e8")
    fetch("stm32-data-generated", PAC, stage / "pac", "bdf9e4c53d5300f47acadb94fe6285ae16a163fcc97796494e6ed43745d5a0fd")
    fetch("unitrait", UNITRAIT, stage / "unitrait", "c2c75265baea91538d336c68a510553a9d58f38b6edccf0e5f00f01abe9a6b88")
    # Use the same local driver in the HAL and stack. Retain the exact source
    # revisions above without making Cargo fetch the full PAC repository.
    for manifest in (stage / "embassy").glob("*/Cargo.toml"):
        text = manifest.read_text()
        for crate, repo, dest in (("unitrait", "unitrait", "unitrait/unitrait"),
                                  ("stm32-metapac", "stm32-data-generated", "pac/stm32-metapac"),
                                  ("xarxa-driver", "xarxa", "stack/xarxa-driver"), ("xarxa", "xarxa", "stack")):
            text = re.sub(rf'(?m)^{crate} = \{{ git = "https://github.com/embassy-rs/{repo}", (?:rev|tag) = "[^"]+"',
                          f'{crate} = {{ path = "../../{dest}"', text)
        manifest.write_text(text)
    subprocess.run(["git", "apply", "--whitespace=nowarn", HERE / "xarxa-bench.patch"], cwd=bench, check=True)
    shutil.copy2(HERE / "board.lock", bench / "Cargo.lock")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("stage", type=Path)
    args = parser.parse_args()
    prepare(args.stage.resolve())
