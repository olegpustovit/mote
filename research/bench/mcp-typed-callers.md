# Typed MCP callers and optional catalogs

Linux x86-64, stock bundled musl/lld for the stripped release of Notes (the existing tools-only app). The same baseline probe (commit 2653681, with the original 23b07d5 engine) and candidate (19b3596) ran in A/B/B/A order, restricted to the same two CPUs on the shared lab server. Each run started five fresh Notes processes and sampled smaps_rollup after readiness but before sending any HTTP request. The 90-tool probe ran five 10,000-request samples per method per run on one warmed keep-alive connection. The request time and allocation count surround Server::handle, not the client or kernel I/O. Reported latencies are medians of batch means.

| Measure | Before | After |
| --- | ---: | ---: |
| Notes static release | 988,552 B | 991,944 B |
| Notes idle private clean (mostly executable pages) | 820 KiB | 884 KiB |
| Notes idle private dirty / anonymous | 64 KiB (64–68) | 68 KiB (68–72) |
| tools/list allocations per request | 6 | 6 |
| tools/list time | 9.055 µs (8.742–10.225) | 9.189 µs (8.568–10.802) |
| tools/call allocations per request | 18 | 15 |
| tools/call time | 2.653 µs (2.477–4.058) | 2.490 µs (2.368–2.985) |

The stripped binary grew by 3,392 bytes (0.34%); it remains under the 1,020,000-byte budget. That is the shared auth and dispatch path, not the optional catalog dispatcher, nested validator, or image writer: none of those implementations is linked in the Notes ELF. There is still a small catalog slot and an indirect optional content slot in the common types. Text/rodata grew 3,444 bytes in the unstripped size report; .data was unchanged and .bss shrank 3,424 bytes. Private clean includes file-backed pages: the 64 KiB rise exceeds the executable growth and is consistent with the shifted read-only and executable segment layout affecting read-ahead. We did not isolate the kernel's read-ahead contribution. Private dirty rose by one 4 KiB page in the paired run; the standalone trials varied by a page. List time moved by 0.13 µs within its spread; the busy lab makes a small throughput change inconclusive. The call removes a second parse of the same top-level arguments object.

Raw paired runs: [A1](20270101T152620Z-2653681-mcp-ab-A1.txt), [B1](20270101T152639Z-19b3596-mcp-ab-B1.txt), [B2](20270101T152649Z-19b3596-mcp-ab-B2.txt), [A2](20270101T152657Z-2653681-mcp-ab-A2.txt). [ELF inspection](20270101T152717Z-19b3596-mcp-elf.txt). Reproduce on the lab host with a dedicated database and two unused ports: set MOTE_DB and MOTE_PORT, then run bench/mcp/run.sh.

Other raw runs: [probe compile failure](20270101T150450Z-685ca24-mcp.txt), [first baseline](20270101T150525Z-2653681-mcp.txt), [first candidate](20270101T151556Z-25c4bd0-mcp.txt), [image/frame isolation trial](20270101T151809Z-0c23465-mcp-trial.txt), [synchronous dispatch](20270101T151930Z-ff07bd6-mcp.txt), [reverted list loop experiment](20270101T152549Z-9e854f4-mcp-list-trial.txt). Verification: [final workspace, all-features MCP, strict Clippy and official SDK](20270101T153000Z-69e32da-mcp-checks.txt); [first successful workspace retry](20270101T152528Z-bce6dc7-mcp-checks.txt); [earlier host /tmp quota failure](20270101T152510Z-bce6dc7-mcp-checks.txt).
