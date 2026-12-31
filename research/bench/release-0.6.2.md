# Mote 0.6.2 release qualification

Version commit: 8e7d692. Baseline: f01ae64 (0.6.1 and fetched origin/dev); no intervening upstream changes. No tag or push from this checkout.

## Correctness

400 default and 406 all-feature workspace tests passed on repeat, both strict Clippy passes, the DB-backed slow new-app check and all 112 torture checks passed. The initial all-feature run timed out in the OAuth across replicas test; the repeat passed without a change. [Initial checks](20261231T184103Z-8e7d692-062-checks.txt) · [Passing repeat](20261231T184103Z-8e7d692-062-checks-repeat.txt) · [Torture](20261231T184103Z-8e7d692-062-torture.txt).

## Notes, 0.6.1 → 0.6.2

| Metric | Baseline | Candidate |
| --- | ---: | ---: |
| Default static musl size | 983,048 B | 987,240 B |
| Clean dev build, median of four | 1,633.5 ms | 1,540.0 ms |
| Edit rebuild, median of twenty | 100 ms | 100 ms |
| Same-linker instrumented edit, median of eight | 128.026 ms | 130.539 ms |
| Same-linker instrumented edit, median user instructions | 444.328 M | 445.675 M |
| Clean native release build, median of four | 4,233.5 ms | 3,853.0 ms |
| Idle Anonymous at 10 s, median of four | 80 KiB | 80 KiB |
| Read and list allocations per request | 0 | 0 |
| Read-only layout, 40 apps, first series at 10 s, median per app | 144.95 KiB | 167.40 KiB |
| Read-only layout, 40 apps, reversed repeat at 20 s, median per app | 144.85 KiB | 144.65 KiB |

The static binary grew 4,192 B with the new cancellation path, but remains below the 1,020,000 B budget. The instrumented rebuild had overlapping wall-time ranges and 0.3033% more instructions; the clean-build series showed unchanged median edit time. The clean dev target remains unmet on both sides. The 10 s density increase did not persist at 20 s; the strict no-regression gate at the default settling time is not established. The signed differences are reported rather than treating budget headroom or a longer settle as a pass at the original measurement point. The raw size, rebuild and idle results refer to the exact version commit, not the pre-bump build.

[Static](20261231T184103Z-8e7d692-062-static.txt) · [Clean/rebuild](20261231T184103Z-8e7d692-062-clean.txt) · [Instrumented rebuild](20261231T184103Z-8e7d692-062-dev.txt) · [Memory/allocations](20261231T184103Z-8e7d692-062-memory.txt) · [10 s density](20261231T184103Z-8e7d692-062-density-ro.txt) · [20 s density](20261231T184103Z-8e7d692-062-density-ro-repeat.txt). An initial clean-build harness attempt read the wrong tracked-file index; it was rerun with a separate exact index for each commit. [Failed attempt](20261231T184103Z-8e7d692-062-clean-harness-failure.txt).

Eight alternating static-server pairs measured median instructions/request changes of −0.0002% health, +0.0081% single read, +0.0043% list, +0.1803% write, and −0.4123% non-streaming MCP list. Writes varied more than reads (paired spread −0.73% to +5.23%, paired median +0.49%); no single cause was isolated. Quiet throughput was not measured. [Ordinary routes](20261231T184103Z-8e7d692-062-server.txt) · [MCP route](20261231T184103Z-8e7d692-062-mcp.txt).
