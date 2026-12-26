#!/bin/bash
# Build each revision as the same static musl ELF and compare sized symbols.
# Usage: flock -o ~/.cache/mote-bench.lock bash bench/size-history.sh REF [REF...]
# Put comma-separated refs in MOTE_SIZE_COUNTS to build their counted binaries as well.
set -euo pipefail
cd "$(dirname "$0")/.."
(( $# > 0 )) || { echo 'pass one or more revisions' >&2; exit 2; }
export MOTE_SIZE_COUNTS="${MOTE_SIZE_COUNTS:-}"
mkdir -p target/size/history
for ref in "$@"; do
    code=$(git rev-parse --verify "$ref^{commit}")
    mkdir -p "target/size/history/$ref"
    git archive "$code" Cargo.toml Cargo.lock .cargo apps crates bench/load | tar -xf - -C "target/size/history/$ref"
done
export RUSTFLAGS='-C linker=rust-lld -C linker-flavor=ld.lld -C link-self-contained=yes -C relocation-model=static -C target-feature=+crt-static -C link-arg=-T -C link-arg=/w/bench/static-ro.ld'
podman run --rm --platform linux/amd64 --security-opt label=disable -v "$PWD:/w" -v "$HOME/.cache/mote-registry:/usr/local/cargo/registry" -w /w -e RUSTFLAGS -e MOTE_SIZE_COUNTS "${MOTE_RUST_IMAGE:-docker.io/library/rust:1-alpine}" sh -ec '
    rustup component add rust-src
    rustc --version
    export RUSTC_BOOTSTRAP=1 CARGO_BUILD_JOBS=8
    for ref; do
        echo "building $ref"
        cd "/w/target/size/history/$ref"
        set -- -q --release -p notes -j8 --target x86_64-unknown-linux-musl --target-dir /w/target/size/history-target -Z build-std=std,panic_unwind -Z build-std-features=backtrace-trace-only,panic-unwind,llvm-libunwind,optimize_for_size
        cargo build "$@"
        cp /w/target/size/history-target/x86_64-unknown-linux-musl/release/notes notes.release
        cargo rustc "$@" -- -Cstrip=none -Clink-arg=-Map=notes.map
        cp /w/target/size/history-target/x86_64-unknown-linux-musl/release/notes notes.symbols
        case ",$MOTE_SIZE_COUNTS," in
            *",$ref,"*)
                cargo build "$@" --features count
                cp /w/target/size/history-target/x86_64-unknown-linux-musl/release/notes notes.count
                ;;
        esac
    done
' sh "$@"
symbols=()
for ref in "$@"; do
    dir=target/size/history/$ref
    printf '%s %s\n' "$ref" "$(git rev-parse --short "$ref")"
    wc -c "$dir/notes.release" "$dir/apps/notes/dist/assets/app-1a2b3c4d.js.br"
    size -A "$dir/notes.release"
    symbols+=("$dir/notes.symbols")
done
python3 bench/size-map.py "${symbols[@]}"
