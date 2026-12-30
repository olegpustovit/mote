# Time from a Rust edit to the first response

This experiment starts at `4b026c5`. It uses Rust 1.100.1 on Fedora x86-64, six Cargo jobs, dev builds with incremental compilation and no LTO, and the repository's existing debug setting of zero. It uses a starter from `mote new` and the repository's Notes app with its default features. Both apps use PostgreSQL on loopback and start with their current migrations already applied. The request to `/healthz` must return the new body before the timer stops.

The timing lane records the measurements and keeps the original build and runtime settings. The changes with measured trade-offs are described below.

## Where the time goes

The direct command saves a change to the health handler, runs `cargo build --offline` (with `-p notes` for Notes), and starts the binary. Separate clocks around rustc and the linker capture their wall time. The compiler front end is estimated from rustc in a warm `cargo check` with the same edit. Code generation and compiler work outside linking are estimated using the difference between the build and check compiler times. The estimate includes work such as saving the incremental cache. Cargo's remaining time includes startup, manifest and fingerprint checks, planning and moving the artifact into place. A fresh no-op build gives a check on that estimate. No nightly compiler or bootstrap flags were used.

The full `mote dev` run additionally includes the wait for the next poll, 30 ms of debounce, the CLI's child process polling, and stopping the old app. Back-to-back edits tend to land just after a scan. A second run spreads edits across the polling interval. The starter's `mote dev` run includes Vite and embeds its built UI. Notes already has built assets checked in.

Medians of 10, in milliseconds. The starter in this table embeds its built UI.

| Phase | Starter | Notes |
| --- | ---: | ---: |
| Cargo outside rustc | 16.65 | 27.05 |
| No-op Cargo build, for comparison | 15.68 | 19.60 |
| rustc front end, estimated from `cargo check` | 53.48 | 52.74 |
| Code generation and remaining compiler work, estimated | 36.79 | 47.92 |
| Linker driver and link | 102.71 | 34.23 |
| Separate strip process | 0 | 0 |
| Direct Cargo build | 208.28 | 161.71 |
| Process launch to HTTP response | 6.44 | 11.27 |
| Direct edit to HTTP response | 214.61 | 178.78 |
| `mote dev` edit to HTTP response, saves spread across the poll | 321.62 | 275.49 |
| `mote dev` restart after detection and debounce | 232.50 | 173.00 |

A separate run marked the database phases in the same process, on an already migrated database. The pinned control spent 3.70 ms connecting and 4.59 ms checking migrations in the starter. Notes spent 3.08 ms connecting and 2.90 ms checking migrations. Those app processes returned their first response in 11.24 and 8.21 ms, respectively. A fresh process still connects and verifies checksums after every restart.

The measurements are separate medians where indicated. Individual rows need not sum to the end-to-end median. The single traced Cargo builds used `--timings` and `strace -f -e execve` to confirm the commands. The trace overhead is excluded from the timing comparisons. Stable rustc does not accept `-Z self-profile`.

## One change at a time

### Linker and debug information

Fedora's standalone starter links through `cc` and GNU `ld.bfd`. The workspace already uses `cc -fuse-ld=lld` for Notes. In the first starter matrix, with the template's small placeholder UI, the BFD-to-LLD change cut the median link from 103.86 to 31.89 ms and the direct edit to first reply from 223.61 to 163.98 ms. The dev ELF grew from 2,120,952 to 2,189,488 bytes. For Notes, forcing BFD took 113.22 ms to link and made the ELF 67,848 bytes smaller than the stock LLD link. Its first reply took 246.55 ms against 162.90 ms with the workspace setting. The faster linker is a choice for the build lane to consider alongside the larger ELF.

Limiting LLD to one or four threads gave 34.10 and 32.13 ms in the starter, around its 31.89 ms default. Notes gave 37.48 and 30.30 ms, around its 29.88 ms workspace default. The explicit `--strip-debug` flag left the ELF size unchanged. With debug information enabled for a diagnostic build, the LLD medians were 59.28 ms in the starter and 60.63 ms in Notes. The executables grew to about 20 MB apiece, and rustc also did more work before linking. The stock dev build already sets debug to zero.

The LLD traces put all output writing at 3.59 ms for the starter and 3.97 ms for Notes. Input loading took 24.13 and 7.40 ms in those traced links. The `libstd.rlib` load events took 0.18 and 0.03 ms. The linker trace does not attribute output writing or archive member processing to individual libraries. The traces show no separate strip process, and the linker spent less than 0.3 ms in its strip-sections step. These are individual diagnostic traces, with instrumentation on, so they describe the work rather than supplying a second end-to-end timing comparison.

A second starter experiment used the cached official Rust 1.100.1 musl toolchain with the built UI. Its default link took 263.5 ms for the full incremental Cargo build. Explicit `rust-lld` took 181.5 ms, and adding `--threads=1` took 160.5 ms. The two bundled modes produced the same 2,556,848-byte ELF, 71,456 bytes above the default link. These results are specific to this toolchain, target and dev profile. The first container attempt used a clock without nanosecond support and those rows are marked discarded. The rerun used a monotonic clock.

### App code, generated code and build scripts

Each variant changed one thing. The Notes UI variant moved the existing byte arrays to a library crate. The starter variant put its existing generated queries, types and migration includes in a library crate. The runtime variant kept `rt::run`'s public signature and moved loop setup from its generic wrapper into a shared function that takes the existing boxed future.

| Variant | Warm Cargo build, ms | Direct edit to reply, ms | Dev ELF change |
| --- | ---: | ---: | ---: |
| Notes UI library | 163.16 → 160.03 | 173.08 → 172.41 | +160 B |
| Starter generated-query library | 211.23 → 205.44 | 219.83 → 212.43 | +768 B |
| Shared runtime setup in Notes | 160.72 → 154.79 | 172.28 → 164.29 | +16 B |

With empty target directories, the ten-pair clean build medians were 1,416.47 → 1,405.97 ms for the Notes UI library, 1,521.69 → 1,507.57 ms for the starter query library, and 1,413.11 → 1,408.05 ms for shared runtime setup in Notes.

The library splits each added a crate. The small timing improvements came with larger dev ELFs, so these changes stayed in the experiment. The PostgreSQL client's generic query wrapper already shares the protocol state machine across row callbacks.

Neither default app build runs a Rust build script. The CLI has a build script to embed engine sources for `mote docs api`, which is outside an app-only rebuild. The starter consumes already generated `src/db.rs` and embedded UI assets. Notes uses handwritten queries. A Rust-only change already bypasses SQL generation in `mote dev`. When explicitly run on unchanged SQL, the starter took 206.47 ms for `mote sql --check` and 206.87 ms for `mote sql`. Both describe queries against PostgreSQL and format the generated code. The generator already skips rewriting an identical file, and the explicit check still validates the SQL.

### Watcher and startup

Changing the watcher interval from 100 to 40 ms took Notes from 275.49 to 236.20 ms from save to the new response. The idle watcher went from 9.99 to 23.98 voluntary context switches per second. The shorter interval was left out.

The migration candidate sends the lock and ledger preparation in one PostgreSQL round trip for both migration and adoption. They still run in a transaction with read-committed snapshots, and still take the lock before touching the ledger. The later check or adoption uses the same table as before.

| Startup check | Starter before → after, ms | Notes before → after, ms |
| --- | ---: | ---: |
| Loopback, process to response, first run | 7.68 → 10.85 | 11.68 → 11.36 |
| Loopback, process to response, pinned rerun | 11.24 → 10.04 | 8.21 → 9.79 |
| Delayed database, process to response | 39.01 → 34.21 | 39.28 → 34.85 |
| Delayed database, migration phase | 27.17 → 22.94 | 27.24 → 23.21 |

The local process measurements changed direction on the rerun, including time spent connecting before the new SQL. Repeating migration on the same connection in Notes moved the median from 1.639 to 1.629 ms. A loopback relay that delayed each direction by 2 ms made the removed round trip observable. Each app completed the migration phase sooner in all ten delayed pairs. The instrumented dev ELF shrank by 2,496 bytes for the starter and 904 for Notes, with `.text` down 928 and 784 bytes and `.rodata` and `.bss` unchanged.

In the native x86-64 glibc release build at `opt-level=3`, the Notes ELF went from 731,856 to 731,152 bytes. The text section went from 520,384 to 519,760 bytes, and `.rodata` went from 95,610 to 95,594 bytes. The 12,000-request samples rounded to 7,408 user instructions per health check and 15,058 per read in both builds.

The first idle pair had 576 → 640 KiB of private clean memory and 730 → 798 KiB PSS. Two of three additional idle pairs, launched through the same path, had equal memory. The third showed 48 KiB more private clean memory, and its dirty difference was one stack page. With address randomization disabled, both idle pairs had 576 KiB private clean, 132 KiB private dirty and 727 KiB PSS in both builds.

With address randomization enabled again, 64 alternating launches of each binary had the same median memory at readiness. Mean private clean memory went from 593.06 to 600.56 KiB, and mean PSS went from 762.39 to 769.69 KiB. Median private dirty memory was 148 KiB in both. The executable's read-execute mapping reached 512 KiB of private clean in 2 of 64 baseline starts and 10 of 64 candidate starts. The evidence points to extra file-backed pages under some native layouts.

The startup improvement and the native memory increase are a trade-off. The migration patch is saved at `0104f23` on `lane/edit-time-migration-candidate`. The main timing lane does not apply the patch.

## Verification

The migration candidate passed all 356 cases in `cargo t --workspace`, both warnings-as-errors Clippy runs, and the full torture suite with static x86-64 musl Notes. The existing migration tests cover waiting on the lock with repeatable-read defaults, concurrent adoption and waiting for the history to become visible. The full native glibc run failed its live-client memory recovery check. A separate run through that check on the unchanged native baseline failed it as well. The static build passed it.

## Evidence

Raw samples, including discarded runs, are in `research/bench/*-4b026c5-edit-time-*.txt`. Measurements held the exclusive slot in the shared machine queue for up to 60 seconds. Each log records uptime, conntrack occupancy and observed foreign load. The load estimate conservatively includes the local PostgreSQL process. Runs with more than two other cores busy, conntrack above 80%, or an observed `foreign-test` process were discarded. Setup compiles and tests used the queue's build slot. No profiles changed.
