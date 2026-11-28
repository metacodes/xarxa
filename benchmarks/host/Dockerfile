FROM rust:1.100-bookworm@sha256:75d26c23c24cc6ea1cdabf0714a6bff8fd7bf3248716043fd7ae86dac7f41b94
RUN apt-get update && apt-get install -y --no-install-recommends iproute2 libclang-dev python3 && rm -rf /var/lib/apt/lists/*
