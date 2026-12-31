# Static MCP catalog and keyed Feed follow-up

Compared with v0.6.0 (`2325688`), using the stock x86-64 musl toolchain and default release profile. The catalog probe serves one tool and optionally 40 generated Markdown skills of 10,000 bytes each; headings differ and the text has quotes and newlines. Measured `Anonymous` in `/proc/<pid>/smaps_rollup` immediately after bind, before serving requests. Allocation instrumentation brackets `Server::handle`, including RPC parsing and reply construction but not HTTP transport; each five-read group reuses one connection. See [first run](20261231T125040Z-2325688-catalog.txt) (the driver interleaved request logs and allocation counters) and [repeat](20261231T125053Z-2325688-catalog-repeat.txt).

| Probe | v0.6.0 | Static-slice catalog |
| --- | ---: | ---: |
| Catalog idle Anonymous (six samples) | 624–628 KiB | 52–56 KiB |
| Tools-only idle Anonymous (six samples) | 48–52 KiB | 48–52 KiB |
| Tool-only executable | 653,152 B | 652,960 B |
| Catalog executable | 1,070,176 B | 1,071,488 B |
| First skill read, allocation/reallocation calls | 10 | 10 |
| Subsequent skill reads, allocation/reallocation calls | 8 | 8 |

The catalog binary grows 1,312 bytes to write JSON on demand; the tools-only executable does not grow. Escaping is now paid per read, and is not included in an idle measurement. Notes was byte-for-byte identical in these builds.

With keyed Feed off, Notes stayed at 983,912 bytes; both baseline and final measured 76–80 KiB of idle Anonymous in eight alternating starts. The binaries have different hashes after the mote-pg source change, not different sizes. Enabling feed-keys in Notes built a 990,280-byte binary that measured 72–76 KiB at idle; Notes does not itself subscribe to a Feed. [Raw runs](20261231T131010Z-2325688-notes-feed.txt).

The keyed fan-out microbenchmark measures just the scan and dirty-bit updates, not PostgreSQL delivery, waking real sleeping tasks, or querying the database. At 1,000 subscriptions the median of five 20,000-dispatch batches was 2.80 µs for one exact match, 2.78 µs for no matches, and 1.20 µs for an empty payload that marks all keys. [Raw output](20261231T125333Z-81c81dd-key-fanout.txt).

The full static torture repeat passed after raising only the harness descriptor ceiling and pointing the files fixture at the existing user cgroup session. The initial correctly configured static run missed the upload/health-check timing limit under competing load. [Passing repeat](20261231T131337Z-0824582-torture.txt), [earlier static run](20261231T130947Z-81c81dd-torture-static.txt).
