# Miri and Linux AArch64 qualification

Run the checks from the candidate checkout. They use tools from the environment and leave the app manifests unchanged.
The recorded toolchain is nightly 2026-12-27. Use an isolated Rustup home if the system Rust installation is managed by
the distribution.

```sh
rustup toolchain install nightly-2026-12-27 --profile minimal --component miri,rust-src --target aarch64-unknown-linux-musl
export RUSTUP_TOOLCHAIN=nightly-2026-12-27
export CARGO_BUILD_JOBS=6
python3 -u bench/check-miri.py --jobs 3 --seconds 120
python3 -u bench/check-miri.py --jobs 3 --seconds 120 --retry PATH_TO_PREVIOUS_MIRI_LOG
```

The driver gets its inventory from `cargo miri test` with all features for mote, mote-pg, mote-files, mote-auth,
mote-mcp and mote-tls. It starts each test separately to preserve results if a foreign call aborts interpretation.
Inventory and regular cases have a 45-second shared-slot limit and a three-second teardown allowance. The caller must
leave the driver outside the queue so that it can release each slot. A long case restarts alone outside the queue at
nice 19 on one CPU. Use `--cpu` to choose that CPU. A per-case result can be pass, excluded, ignored, unsupported,
timeout, or fail. The retry mode only relaxes isolation for tests that report an isolated operation, or leak checking
for the startup string, deliberately leaked catalog fixtures and detached disk workers. It preserves the original reports.

The focused threaded runs use `MIRIFLAGS=-Zmiri-many-seeds=0..8`. Run each filter separately with a bounded
`machine build timeout --kill-after=3s 45s cargo miri test --locked -p PACKAGE --lib -- FILTER`. The filters are
`ownership_tests` in mote and mote-pg, `borrowed_waker_crosses_threads_and_clone_outlives_runtime`,
`two_loops_share_updates`, `a_cancelled_wait_leaves_no_deadline_behind`, and
`retired_writers_report_their_last_losses_through_the_survivor` in mote. The last uses `-Zmiri-disable-isolation`
for the wall clock. In mote-files, `a_joined_worker_returns_the_buffer_and_wakes_the_caller` keeps leak checking on.
The remaining `pool::tests` keep workers past the end of the test process and also run with `-Zmiri-ignore-leaks`.

For AArch64, use a C sysroot with musl headers. These were extracted from the existing cross-builder image. The Rust
toolchain supplies the static musl linker and libraries. Set `MOTE_DB` to an existing dedicated PostgreSQL test
database. The script builds notes, the files example and the CLI, runs the CLI with QEMU and checks the Rust ABI values
against C compile-time assertions. The workspace runner invokes its test binaries directly, so QEMU binfmt must also
be enabled to run that suite with the stock runner.

```sh
MOTE_DB=lane_miri bash bench/check-aarch64.sh PATH_TO_MUSL_SYSROOT
```

The ABI check prints the size, alignment and offsets from the actual Rust definitions and checks each system constant
against the C header. The additional open and fcntl flags and `stat` layout come from the Rust libc crate used by
mote-files. AArch64 has a 16-byte `epoll_event` aligned to 8, with data at offset 8. The x86-64 definition stays packed
with a size of 12 and data at offset 4.
