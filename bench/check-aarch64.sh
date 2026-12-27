#!/usr/bin/env bash
# Use a Rust toolchain with the aarch64 musl target and a C sysroot with musl headers.
set -euo pipefail
cd "$(dirname "$0")/.."
sysroot=$(realpath "${1:?pass an aarch64 musl C sysroot}")
machine=${MOTE_MACHINE:-$HOME/.cache/mote-work/machine}
target=aarch64-unknown-linux-musl
qemu=${QEMU_AARCH64:-qemu-aarch64-static}
export CC_aarch64_unknown_linux_musl=${CC_aarch64_unknown_linux_musl:-clang}
export AR_aarch64_unknown_linux_musl=${AR_aarch64_unknown_linux_musl:-ar}
export CFLAGS_aarch64_unknown_linux_musl="--sysroot=$sysroot"
export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-6}
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_RUSTFLAGS='-C linker-flavor=ld.lld -C link-self-contained=yes -C relocation-model=static -C target-feature=+crt-static'

uptime
rustc --version
"$machine" build cargo build --locked --target "$target" --release -p notes -p mote-cli
"$machine" build cargo build --locked --target "$target" --release -p mote-files --example files
out=${CARGO_TARGET_DIR:-target}/$target/release
file "$out/notes" "$out/mote" "$out/examples/files"
if ! command -v "$qemu" >/dev/null; then
    echo "Missing $qemu. The ABI probe and workspace execution need QEMU user mode." >&2
    exit 2
fi
"$qemu" "$out/mote" --help
status=0
"$machine" build python3 bench/check-linux-abi.py "$sysroot" --qemu "$qemu" || status=$?
: "${MOTE_DB:?set MOTE_DB to a dedicated test database}"
# cargo t invokes test executables directly. This checks binfmt before running the suite.
"$out/mote" --help >/dev/null
"$machine" build cargo t --workspace --target="$target" "${@:2}" || status=$?
uptime
exit "$status"
