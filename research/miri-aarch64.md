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

## Linux and shutdown results on 11b4cef

The three release artifacts linked statically for AArch64 musl. The CLI ran under QEMU user mode 11.1.3, and all
130 ABI comparisons passed. The native workspace run passed 300 cases. Clippy passed both with default features and
with all features, for all workspace targets.

The default QEMU workspace run passed 285 of 300 cases. The other 15 hit the runner's two-second limit. All 15
passed in the extended run with `T_SLOW=1`. That run also enabled 27 ignored cases, of which 17 passed. The remaining
10 were CLI fixture failures due to missing nightly `rustfmt` or an unset `APP_DATABASE_URL`. No system packages were installed.

The original growth test sent its second request after shutdown could already have begun. On the reproduced QEMU
resets the warm socket had zero bytes queued at drain and 35 at close. The test now queues both requests before the
signal and still checks both responses. It passed five focused QEMU runs and one focused native run.

The unmodified native drain path took 3.7–4.6 µs from the actual `recv` returning `EAGAIN` to entering `close`. One
native run used the cached empty result and took 2.5 µs from that result to `close`. The QEMU resets used the cache and
had a 1.60–2.42 ms interval on intact trace samples. A separate probe forced a real `recv` on the idle socket during
drain. That measured 6.4–7.8 µs on native and 1.43–5.71 ms under QEMU. The measurements include test probe overhead.

The connection returns from the idle poll, releases its buffer and request slots as applicable, updates the HTTP
lane, and removes its epoll watch before closing. There is no intervening yield in that path. The cached result can
predate the close by the time since the last epoll wait. The original QEMU resets had no data at drain, but that
cache cannot establish that the socket was still empty at drain in general. The core lane owns the runtime fix.

Raw logs in `research/bench` record the before/after signal test, the scratch-only tracing patches and the qualification
runs.

- [Native workspace and Clippy](bench/20261227T180539Z-11b4cef-native.txt)
- [AArch64 artifacts, ABI and workspace](bench/20261227T174750Z-11b4cef-aarch64.txt)
- [Shutdown trace and timing](bench/20261227T174908Z-11b4cef-drain.txt)

## Miri scope and limitations

- The runtime, HTTP and PostgreSQL pool transfer tests exercise the production transfer paths with an in-process
  socket pair. The disk ownership test joins its worker and verifies that the waiting task is woken and gets its buffer
  back. The focused run also covers the waker vtable, cross-loop topic publication, timer cancellation and log tail
  retirement. The raw seed log records each run and any flag changes.
- The 45 PostgreSQL cases marked `EXCLUDED` require a real database, including jobs and pool integration. The eight
  mote-auth integration cases require a real database or HTTP/process fixtures. The report names each case.
- The four ignored log cases require real pipe back-pressure, short writes or pipe sizing. The ignored runtime cases
  cover TCP peer addresses, worker pool races through idle retirement, TCP half-close or reset, timed TCP reads, and
  TCP urgent data. The ignored `Topic` case needs socket disconnect readiness. Runtime-group tests behind
  `cfg(not(miri))` use signalfd and OS threads. The native multicore HTTP suites use TCP, real epoll, signals, process
  exit or descriptor pressure. The table lists the modules compiled out of Miri's inventory.
- Unsupported calls are recorded with each test name and the operation that blocked it. The virtual Unix socket
  pair cannot handle all peek, socket option and shutdown operations. File creation and real-time clocks require a
  separate run without Miri isolation. The file suite then hits an unimplemented openat2 or getrlimit. The four TLS
  cases stop in ring's native CPU initialization before they exercise TLS.
- The original leak reports are retained. The narrowly scoped retry allows the process-lifetime configuration
  string, intentionally leaked invalid MCP catalog inputs and detached disk pool workers. The joined disk case still
  runs with full leak checking.

| Native-only module | Cases | Kernel dependency |
| --- | ---: | --- |
| `http_loop_tests.rs` | 5 | TCP listeners and real epoll, including injected poll failures and signals |
| `http_loop_review.rs` | 10 | TCP readiness, growth and shutdown signals, and descriptor exhaustion |
| `http_loop_load_tests.rs` | 8 | Real parallel TCP traffic and timing across worker loops |
| `rt_groups.rs` native `tests` | 5 | Real runtime startup and teardown, threads and signalfd |

Raw output names each discovered test and its observed outcome. The 237 discovered cases yielded 95 passes without
relaxing Miri's defaults. The initial result was 58 unsupported, 53 excluded for external fixtures, 10 ignored by
existing test attributes, 15 interpreter timeouts and six deliberate lifetime reports. Longer cases restarted
singly outside the machine queue at nice 19 on one CPU. The focused eight-seed runs used the preceding `fcac6e3`
base with the four new ownership tests. The full matrix used `11b4cef` with the tests replayed on top.

After the isolation and lifetime retries, the result by crate was as follows. The five `openat2` cases are counted as
unsupported even though the earlier driver printed an assertion failure after the syscall returned `ENOSYS`.

| Crate | Passed | Unsupported | Timed out | Excluded or ignored | Assertion failed |
| --- | ---: | ---: | ---: | ---: | ---: |
| mote | 60 | 21 | 6 | 10 | 1 |
| mote-pg | 7 | 12 | 3 | 45 | 0 |
| mote-files | 12 | 6 | 5 | 0 | 0 |
| mote-auth | 17 | 0 | 2 | 8 | 0 |
| mote-mcp | 17 | 0 | 1 | 0 | 0 |
| mote-tls | 0 | 4 | 0 | 0 | 0 |
| **Total** | **113** | **43** | **17** | **63** | **1** |

All 15 original timeouts reached the 120-second limit when run one at a time. Two of those were parser tests first
stopped at 45 seconds and then confirmed at 120. Two more cases reached the 36-second limit in the
isolation-disabled retry.

Miri reported no undefined behavior. The remaining assertion was in
`http::hostile::work_for_a_client_that_left_is_dropped`. With isolation disabled, the 20 ms timer expired before the
test checked that the handler still held its guards. The log shows the handler returned a successful response before
that assertion. The same test passed in the native workspace run.

- [Miri matrix and retries](bench/20261227T180102Z-11b4cef-miri.txt)
- [Threaded tests, eight seeds each](bench/20261227T174450Z-fcac6e3-miri-seeds.txt)
