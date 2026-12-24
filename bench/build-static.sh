#!/bin/bash
# build-static.sh [cargo args]: static notes release, using Rust's bundled musl and lld.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p bench/out "$HOME/.cache/mote-registry"
export MOTE_STATIC_TARGET="${MOTE_STATIC_TARGET:-x86_64-unknown-linux-musl}"
export RUSTFLAGS="${MOTE_RUSTFLAGS:--C linker=rust-lld -C linker-flavor=ld.lld -C link-self-contained=yes -C relocation-model=static -C target-feature=+crt-static}"
case "$MOTE_STATIC_TARGET" in
    x86_64-unknown-linux-musl) out=bench/out/notes ;;
    aarch64-unknown-linux-musl) out=bench/out/notes-aarch64 ;;
    *) echo "unsupported static target: $MOTE_STATIC_TARGET" >&2; exit 2 ;;
esac
podman run --rm --platform linux/amd64 -v "$PWD:/w:z" -v "$HOME/.cache/mote-registry:/usr/local/cargo/registry:z" -w /w \
    -e RUSTFLAGS -e MOTE_STATIC_TARGET "${MOTE_RUST_IMAGE:-docker.io/library/rust:1-alpine}" \
    sh -ec 'rustup target add "$MOTE_STATIC_TARGET"; cargo build -q --release -p notes --target "$MOTE_STATIC_TARGET" --target-dir target/musl "$@"' sh "$@"
cp "target/musl/$MOTE_STATIC_TARGET/release/notes" "$out"
ls -l "$out"
