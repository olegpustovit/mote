# Artifacts lane: changes and paired measurements

The baseline is 3d5ffda; implementation commits end at 4488622. These measurements are on the development machine with other builds present, not isolated qualification. The raw runs are the adjacent UTC-stamped logs. The intermediate commits' runs are kept as well. Clean builds had a warm registry. Production used the container's stock x86-64 musl standard library and bundled LLD; the Python harness times a fresh `podman run` per edit, unlike the already-running container of the v0.5 profile trial. It verifies the first list reply contains the newly compiled row limit. The attempted cpuset controller was not available; those failed invocations are retained.

## Feature probes

- **TLS reuse** ([three repetitions per mode](20261231T113039Z-6876960-tls-reuse.txt)): 500 sequential loopback POSTs used 500 connections without reuse and 1 with it. Median client CPU for the batch went from 880 ms to 34 ms; median elapsed time went from 1,310 ms to 58 ms. Retained live client heap grew by 11,268 B and median Private_Dirty grew by 20 KiB beyond the one-shot run. This was the debug, counted client, a rustls config shared across handshakes in both modes, and a local OpenSSL-backed Python server, not a production ID workload. The pool frees its idle connection after five seconds, or when the pool is dropped. It never replays requests after a write attempt.
- **Files** ([baseline](20261231T112947Z-3d5ffda-files-alloc.txt), [after](20261231T114634Z-4488622-files-alloc.txt)): a warmed sharded 4 KiB inline file read used 15 allocations before, 7 through the optimized ordinary API, and 5 through the trusted-metadata API. Attachment serving went from 19 to 11. Counts are for the isolated file route, not the Artifacts DB/authorization work. Reaching zero would need additional disk-worker and response-allocation work; filesystem operations still run off-loop.

## Build and verification notes

The first 6ce5c0b torture invocation failed because the allocation probe instrumented that snapshot's example while torture was building it without `count`; its untouched lane rerun passed. The first implementation of the broadcast shared Topic's internal registration machinery, which grew default Notes. 64f0ab0 instead leaves Topic's implementation intact and uses it as a wake-only signal from the optional ring. The 64f0ab0 default binary is 32 B over baseline, not the intermediate +1,216 B. The first MCP split also grew default Notes; 4488622 restores the original non-streamed route and leaves the final binary at the same size as 64f0ab0. No default dependency was added.

## Notes budgets

| Metric | Baseline (3d5ffda) | Final (4488622) |
| --- | ---: | ---: |
| Allocations per single read / list | 0 / 0 | 0 / 0 |
| Clean dev build | 1.442–1.469 s in late repeats | 1.729–1.826 s |
| Dev app edit (median of 5 edits in each run) | 95–102 ms in late repeats | 103–110 ms |
| Normal/build crates including Notes | 4 | 4 |
| Idle per app, 40 apps, read-only static layout | 161.6 KiB | 146.3 KiB |
| Private dirty per held HTTP connection (500) | 0.248–0.304 KiB | 0.272–0.320 KiB |
| Private dirty per live-update client (1,000) | 0.868 KiB | 0.872 KiB |
| Health / single-read / list, matched fresh DB (req/s) | 238,369 / 101,488 / 58,306 | 235,403 / 99,488 / 56,423 |
| Static Notes with UI, stock musl | 983,880 B | 983,912 B |
| Clean static production build (two runs) | 5.735–5.986 s | 6.108–6.332 s |
| Production edit to first correct response (median of five) | 290 ms | 295 ms |
| Warm workspace tests (wall time, twice) | 1.63–1.64 s | 1.73–1.75 s |

For allocations see the paired notes-alloc runs. For dev builds compare the two 3d5ffda 114044/114050 files with the two 4488622 build-time files. The high-load first baseline is kept, not used to characterize build times. The final dev and production builds had higher concurrent load; remeasure on a quiet machine before concluding that timing moved. The final static image is within the ceiling but not byte-identical to baseline. The compile-time opt-ins for TLS pooling and MCP collection add no default dependency or per-connection state.

Verification: 4488622 passed [the full torture run](20261231T114233.310971440Z-4488622-torture.txt), both warm workspace runs, all-feature tests and all-feature Clippy. The expected compile error refusing the test CA feature under the release profile is in the 3db85a9 feature-test log; that TLS code did not change subsequently.

The 0.004 KiB live difference is one page in the idle process baseline; held processes were both 920 KiB. Read-only density divides measured cgroup anon + kernel + sock by 40 from the idle row (same script, no attempt to subtract a separate scope helper). The final density sample ran amid a rising machine load.

The throughput floor passed for all three routes in the fresh-table pair ([baseline](20261231T114911Z-3d5ffda-speed.txt), [final](20261231T114819Z-4488622-speed.txt)). The seed command's first combined INSERT/VACUUM attempt failed in each run, but both runs then separately truncated, inserted the same fixtures, and vacuumed/analyzed the table before the speed script. The earlier speed runs reused the torture database with churn; list throughput missed the floor on both baseline and candidate in that setup. The fresh-table pair still ran at uneven load and does not establish that the percentage differences are caused by the patch. Waiting memory is the difference of Private_Dirty rows divided by 500, with the fresh-table pair at 0.248 / 0.272 KiB. Some sampled performance metrics are higher than baseline and the clean-build budgets were not consistently met. Do not treat these runs as a clean no-regression qualification.
