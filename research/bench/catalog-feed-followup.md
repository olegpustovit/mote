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
