#!/bin/bash
# build-static.sh [cargo args]: static x86-64 release of apps/notes in a container -> bench/out/notes
set -euo pipefail; cd "$(dirname "$0")/.."; mkdir -p bench/out "$HOME/.cache/mote-registry"
podman run --rm -v "$PWD:/w:Z" -v "$HOME/.cache/mote-registry:/usr/local/cargo/registry:z" -w /w \
  -e RUSTFLAGS="${MOTE_RUSTFLAGS:--C relocation-model=static -C target-feature=+crt-static}" docker.io/library/rust:1-alpine \
  sh -c "apk add -q musl-dev && cargo build -q --release -p notes $* --target x86_64-unknown-linux-musl --target-dir target/musl"
cp target/musl/x86_64-unknown-linux-musl/release/notes bench/out/notes; ls -l bench/out/notes
