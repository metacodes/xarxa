#!/bin/sh
# Rerun the single-workload Linux TAP matrix (README "One workload at a time")
# and the 10 Gbit/s UDP receive check for the current tree.
#
# Needs Python 3.12+ and Docker with Linux ARM64 support, on a host with at
# least six CPUs. Run from the repository root:
#
#     sh benchmarks/host/rerun.sh [stage-dir]
#
# Results land in <stage>/host/*.jsonl, and the summaries are printed.
set -eu

stage=${1:-$(mktemp -d)}
scripts="$PWD/benchmarks/host"
image=xarxa-benchmark:local

python3 benchmarks/prepare.py "$stage"
python3 "$scripts/prepare.py" "$stage/stack/bench" "$stage/host/work"
docker build --platform linux/arm64 -t "$image" "$scripts"
docker run --rm --platform linux/arm64 \
    -v "$stage:/work" -v "$scripts:/scripts:ro" -e CARGO_HOME=/work/host/cargo \
    "$image" python3 /scripts/build.py /work/host/work /work/host/bin --bounded-rx

run() {
    docker run --rm --platform linux/arm64 --network none --cpuset-cpus=4,5 \
        --cap-add NET_ADMIN --device /dev/net/tun \
        -v "$stage/host:/data" -v "$scripts:/scripts:ro" \
        "$image" python3 /scripts/run.py /data/bin "$@"
}
run /data/throughput-isolated.jsonl --bounded-rx
run /data/isolated-udp6.jsonl --bounded-rx --udp-rx-rate 10000000000 --workload udp-rx-ipv6

python3 "$scripts/summary.py" "$stage/host/throughput-isolated.jsonl"
python3 "$scripts/summary.py" --udp-rx-rate 10000000000 --workload udp-rx-ipv6 "$stage/host/isolated-udp6.jsonl"
echo "results in $stage/host"
