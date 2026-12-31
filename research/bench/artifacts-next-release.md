# Artifacts follow-up against Mote 0.6.1

Baseline f01ae64; candidate 8b95b71. The three code commits are a6c85bd (release a streamed upload slot on completion), 988ce71 (cancel a non-streaming MCP call on disconnect), and 8b95b71 (opt-in job lease renewal). No version, tag, or remote changed.

## Notes comparison

| Measurement | 0.6.1 | Candidate |
| --- | ---: | ---: |
| Clean dev build, median of 4 | 1,572.5 ms | 1,537.0 ms |
| App edit, median of 20 in clean-build series | 102.5 ms | 103.0 ms |
| Same-linker app edit, median of 8 | 121.180 ms | 118.468 ms |
| Same-linker app edit, median instructions | 444.258 M | 445.725 M |
| Clean native release build, median of 4 | 3,966 ms | 3,808 ms |
| Compiled packages for default Notes | 4 | 4 |
| Default static musl binary, bytes | 983,048 | 987,432 |
| Idle Anonymous after traffic and 10 s, median of 4 | 78 KiB | 70 KiB |
| Single read and list, allocations per request | 0 | 0 |

Wall-clock build ranges overlap; the clean dev budget is missed on both sides on this host. Same-linker rebuild instructions rose 0.3304%. The static binary grew by 4,384 B with cancellation enabled in Notes' MCP handler, and is still under the Notes size budget. Allocation counts came from four 10,000-read samples per endpoint per commit. The static build's one clean trial per side is retained separately and is not a matched production build-time result.

[Clean builds](20261231T152238Z-8b95b71-next-clean.txt) · [Paired rebuilds](20261231T152238Z-8b95b71-next-dev.txt) · [Static builds](20261231T152238Z-8b95b71-next-static.txt) · [Idle and allocation samples](20261231T152238Z-8b95b71-next-memory.txt).

### Server instructions per request

Pinned static server, eight alternating pairs per path. Values are changes in median userspace instructions/request, not throughput. Writes had a wider paired spread (−1.835% to +1.218%, paired median −0.397%); no cause was isolated. Shared load was too high to use the timings as a quiet throughput qualification.

| Path | Median change |
| --- | ---: |
| Health | −0.0002% |
| Single read | +0.0005% |
| List | +0.0031% |
| Write | +0.1702% |
| Non-streaming MCP list_notes | −0.4218% |

[Ordinary routes](20261231T152238Z-8b95b71-next-server.txt) · [MCP route](20261231T152238Z-8b95b71-next-mcp.txt).

## Correctness

400 default and 406 all-feature workspace cases passed, both strict Clippy passes, and the slow PostgreSQL-backed new-app check passed. [Raw output](20261231T152238Z-8b95b71-next-checks.txt).

All 112 torture checks passed. [Raw output](20261231T152238Z-8b95b71-next-torture.txt).

The default-layout 40-app cgroup idle totals were 6,104 and 6,892 KiB for 0.6.1, and 6,572 and 6,648 KiB for the candidate. The two paired changes had opposite signs. [Raw output](20261231T152238Z-8b95b71-next-density.txt).
