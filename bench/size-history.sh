#!/bin/bash
# Build each revision as the same static musl ELF and compare sized symbols.
# Usage: flock -o ~/.cache/mote-bench.lock bash bench/size-history.sh REF [REF...]
# Put comma-separated refs in MOTE_SIZE_COUNTS to build their counted binaries as well.
set -euo pipefail
cd "$(dirname "$0")/.."
(( $# > 0 )) || { echo 'pass one or more revisions' >&2; exit 2; }
mkdir -p target/size/history
export snapshots=$(mktemp -d target/size/sources.XXXXXX)
trap 'rm -rf -- "$snapshots"' EXIT
export MOTE_SIZE_COUNTS="${MOTE_SIZE_COUNTS:-}"
for ref in "$@"; do
    code=$(git rev-parse --verify "$ref^{commit}")
    mkdir -p "$snapshots/$ref" "target/size/history/$ref"
    git archive "$code" Cargo.toml Cargo.lock .cargo apps crates bench/load | tar -xf - -C "$snapshots/$ref"
done
export RUSTFLAGS='-C linker=rust-lld -C linker-flavor=ld.lld -C link-self-contained=yes -C relocation-model=static -C target-feature=+crt-static -C link-arg=-T -C link-arg=/w/bench/static-ro.ld'
podman run --rm --platform linux/amd64 --security-opt label=disable -v "$PWD:/w" -v "$HOME/.cache/mote-registry:/usr/local/cargo/registry" -w /w -e RUSTFLAGS -e MOTE_SIZE_COUNTS -e snapshots "${MOTE_RUST_IMAGE:-docker.io/library/rust:1-alpine}" sh -ec '
    rustup component add rust-src
    rustc --version
    export RUSTC_BOOTSTRAP=1 CARGO_BUILD_JOBS=8
    triple=x86_64-unknown-linux-musl
    target=/w/target/size/history-target
    for ref; do
        echo "building $ref"
        cd "/w/$snapshots/$ref"
        results="/w/target/size/history/$ref"
        # Git archives retain old mtimes. A shared cache otherwise treats moved workspace crates as fresh.
        set -- -p notes
        for crate in mote mote-pg mote-mcp mote-auth mote-files mote-tls; do
            if [ -f "crates/$crate/Cargo.toml" ]; then set -- "$@" -p "$crate"; fi
        done
        cargo clean --release --target "$triple" --target-dir "$target" "$@"
        set -- --release -p notes -j8 --target "$triple" --target-dir "$target" -Z build-std=std,panic_unwind -Z build-std-features=backtrace-trace-only,panic-unwind,llvm-libunwind,optimize_for_size
        cargo build "$@"
        cp "$target/$triple/release/notes" "$results/notes.release"
        rm -f -- "$results/notes.map"
        cargo rustc "$@" -- -Cstrip=none "-Clink-arg=-Map=$results/notes.map"
        test -s "$results/notes.map"
        cp "$target/$triple/release/notes" "$results/notes.symbols"
        case ",$MOTE_SIZE_COUNTS," in
            *",$ref,"*)
                cargo build "$@" --features count
                cp "$target/$triple/release/notes" "$results/notes.count"
                ;;
        esac
    done
' sh "$@"
symbols=()
for ref in "$@"; do
    dir=target/size/history/$ref
    printf '%s %s\n' "$ref" "$(git rev-parse --short "$ref^{commit}")"
    wc -c "$dir/notes.release"
    wc -c "$snapshots/$ref/apps/notes/dist/assets/app-1a2b3c4d.js.br"
    sha256sum "$dir/notes.release"
    size -A "$dir/notes.release"
    symbols+=("$dir/notes.symbols")
done
python3 bench/size-map.py "${symbols[@]}"
