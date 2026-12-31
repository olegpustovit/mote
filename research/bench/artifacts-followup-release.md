# Artifacts follow-up release check

Baseline v0.6.0 (`2325688`); implementation through `2ca2a76`. This is a correctness pass, **not an unqualified performance pass**. Build and throughput trials ran on a busy shared machine; the published baseline also missed several absolute limits. These samples do not isolate source-level regressions. See the [catalog and Feed report](catalog-feed-followup.md) for the opt-in measurements.

## Local development linking

These are medians of eight alternating pairs in isolated copies, outside the Mote workspace's Cargo config (which already selects lld). Cold Cargo targets and a warm registry for the clean column; the edit touches `src/main.rs`. Same host, compiler, sources, target flags and six Cargo jobs. The comparison toggles the existing app-only wrapper used by `mote dev`, rather than setting global Rust flags. [Raw output](20261231T132350Z-2325688-llvm-alternating.txt).

| App | Clean stock → lld | Edit stock → lld |
| --- | ---: | ---: |
| Fresh no-UI starter | 1,966 → 1,783 ms | 181 → 94 ms |
| Artifacts d276994 | 14,118 → 11,050 ms | 1,093 → 537 ms |
| Artifacts 801c6f8 | 11,920 → 12,361 ms | 904 → 561 ms |

An isolated `mote dev` trace showed the server rustc invocation get `-fuse-ld=lld` and the driver execute `ld.lld`. The trace harness originally stopped at the availability probe; the next trace harness also misidentified the hashed output name, but retained the actual app-link execs. See the [extracted proof](20261231T132333Z-2325688-dev-link-exec.txt). Final `mote check` reported 392 ms stock / 308 ms lld on the starter and passed its budgets. A target warmed by both test and build reused crates when switching commands; the first switch did compile a feature variant, not a full rebuild from changed compiler flags. Release and shipping ELF files from the same app source were byte-identical with old and final CLI. [Switch test](20261231T133039Z-2ca2a76-cache-and-binary.txt), [exact CLI check and hashes](20261231T133306Z-2ca2a76-cli-check.txt).

## Notes release comparison

| Budget sample | v0.6.0 | Final |
| --- | ---: | ---: |
| Static Notes with UI, stock musl | 983,912 B | 982,952 B |
| Unreclaimable idle per app (40 apps, default layout) | 157.1 KiB | 162.3 KiB |
| Private dirty per held HTTP connection (500) | 0.256 KiB | 0.248 KiB |
| Private dirty per live-update client (1,000) | 0.872 KiB | 0.876 KiB |
| Allocations per single read / list | 0 / 0 | 0 / 0 |
| Clean dev build | 3.119 s | 3.157 s |
| Dev edit rebuild, median | 161 ms | 508 ms |
| Normal/build crates including Notes | 4 | 4 |
| Clean static production builds (two) | 7.177–12.379 s | 6.922–15.926 s |
| Production edit to correct reply, median | 589 ms | 423 ms |
| Health / single-read / list, first matched DB pair (req/s) | 143,227 / 66,155 / 20,865 | 225,613 / 74,142 / 21,789 |

Density uses cgroup Anonymous + kernel + sockets divided by 40, not the read-only static layout budget. Both live processes held 924 KiB; the baseline changed by one page. Production timings include Podman invocation and verify the edited row limit in the first successful HTTP reply. Build-time samples overlapped other qualification work and competing load; neither clean-dev result qualified, and the slower sampled dev rebuild must not be hidden. Each throughput run reset Notes to the same 200 rows and vacuumed/analyzed in a separate statement. The first pair missed the list and single-read floors on both revisions. In the reverse-order repeat, baseline health/single/list was 171,909 / 87,649 / 44,139 req/s and final was 131,051 / 26,435 / 16,356 req/s. Baseline missed health and final missed all three in that pair; this is a reason to run the floors again before release, not to infer the source of the variance. [Baseline repeat](20261231T133508Z-2325688-followup-speed-repeat.txt), [final repeat](20261231T133418Z-2ca2a76-followup-speed-repeat.txt).

Raw logs: [baseline density](20261231T133056Z-2325688-followup-density.txt), [final density](20261231T133227Z-2ca2a76-followup-density.txt); [baseline speed](20261231T133109Z-2325688-followup-speed.txt), [final speed](20261231T133240Z-2ca2a76-followup-speed.txt); [baseline live](20261231T133202Z-2325688-followup-live.txt), [final live](20261231T133333Z-2ca2a76-followup-live.txt); [baseline count](20261231T133200Z-2325688-followup-count.txt), [final count](20261231T133330Z-2ca2a76-followup-count.txt); [baseline dev build](20261231T133114Z-2325688-followup-build-time.txt), [final dev build](20261231T133148Z-2ca2a76-followup-build-time.txt); [baseline production](20261231T133125Z-2325688-followup-build-prod.txt), [final production](20261231T133205Z-2ca2a76-followup-build-prod.txt); [static size](20261231T132941Z-2ca2a76-static-size.txt).

Final correctness: 388 default and 394 all-feature cases passed, both strict Clippy passes, the slow database-backed new-app check, and all 112 torture checks. The warm default run took 1.75 s. [Checks](20261231T132937Z-2ca2a76-release-checks.txt), [torture](20261231T133015Z-2ca2a76-torture.txt).
