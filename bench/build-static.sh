#!/bin/bash
# build-static.sh [cargo args]: static notes release, using Rust's bundled musl and lld.
# MOTE_SMALL_STD=1 rebuilds std without backtrace symbolization. Unwinding stays enabled.
# MOTE_STATIC_LAYOUT=ro places the TLS template and immutable tables in read-only pages.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p bench/out "$HOME/.cache/mote-registry"
export MOTE_STATIC_TARGET="${MOTE_STATIC_TARGET:-x86_64-unknown-linux-musl}"
export RUSTFLAGS="${MOTE_RUSTFLAGS:--C linker=rust-lld -C linker-flavor=ld.lld -C link-self-contained=yes -C relocation-model=static -C target-feature=+crt-static}"
export MOTE_SMALL_STD="${MOTE_SMALL_STD:-0}"
case "${MOTE_STATIC_LAYOUT:-default}" in
    default) ;;
    ro)
        if [[ -n "${MOTE_RUSTFLAGS:-}" ]]; then echo 'The ro layout needs the default static linker flags.' >&2; exit 2; fi
        RUSTFLAGS+=' -C link-arg=-T -C link-arg=/w/bench/static-ro.ld'
        ;;
    *) echo "unsupported static layout: $MOTE_STATIC_LAYOUT" >&2; exit 2 ;;
esac
case "$MOTE_STATIC_TARGET" in
    x86_64-unknown-linux-musl) out=bench/out/notes ;;
    aarch64-unknown-linux-musl) out=bench/out/notes-aarch64 ;;
    *) echo "unsupported static target: $MOTE_STATIC_TARGET" >&2; exit 2 ;;
esac
podman run --rm --platform linux/amd64 -v "$PWD:/w:z" -v "$HOME/.cache/mote-registry:/usr/local/cargo/registry:z" -w /w \
    -e RUSTFLAGS -e MOTE_STATIC_TARGET -e MOTE_SMALL_STD "${MOTE_RUST_IMAGE:-docker.io/library/rust:1-alpine}" \
    sh -ec '
        rustup target add "$MOTE_STATIC_TARGET"
        target_dir=target/musl
        if [ "$MOTE_SMALL_STD" = 1 ]; then
            rustup component add rust-src
            export RUSTC_BOOTSTRAP=1
            target_dir=target/musl-small-std
            set -- -Z build-std=std,panic_unwind -Z build-std-features=backtrace-trace-only,panic-unwind,llvm-libunwind,optimize_for_size "$@"
        fi
        cargo build -q --release -p notes --target "$MOTE_STATIC_TARGET" --target-dir "$target_dir" "$@"
    ' sh "$@"
target_dir=target/musl
if [[ $MOTE_SMALL_STD == 1 ]]; then target_dir=target/musl-small-std; fi
cp "$target_dir/$MOTE_STATIC_TARGET/release/notes" "$out"
ls -l "$out"
