# Wide MCP arguments and shared handlers

The existing tools-only Notes probe was run A/B/B/A on the same Linux x86-64 lab host with CPU affinity to 8,10. A was ebd77fc and B was 38f607f. The Notes binary is stripped static musl/lld. The private memory samples are from five fresh processes per run, after readiness and before requests. The 90-tool timings are medians of batch means around Server::handle, five warmed 10,000-request batches per method and run.

| Measure | Before | After |
| --- | ---: | ---: |
| Notes static release | 995,144 B | 1,002,952 B |
| Notes idle private clean | 888 KiB | 896 KiB |
| Notes idle private dirty / anonymous | 64 KiB (64–68) | 64 KiB (64–68) |
| 90-tool list allocations/request | 6 | 6 |
| 90-tool list time/request | 8.897 µs (8.584–10.682) | 8.627 µs (8.370–9.380) |
| 90-tool call allocations/request | 15 | 15 |
| 90-tool call time/request | 2.478 µs (2.010–3.895) | 2.400 µs (2.308–2.780) |

Keeping the fast path for small objects and sorting larger ones added 7,808 bytes (0.78%) to the tools-only executable, still under the 1,020,000-byte budget. There are no new small-request allocations or dirty idle pages. The timings overlap on a busy host. [A1](20270101T160356Z-ebd77fc-mcp-wide-A1.txt), [B1](20270101T160416Z-38f607f-mcp-wide-B1.txt), [B2](20270101T160433Z-38f607f-mcp-wide-B2.txt), [A2](20270101T160441Z-ebd77fc-mcp-wide-A2.txt).

An additional loopback probe used the release profile, Server::new_nested, a 16 MiB HTTP body limit, and descending key names with 110-byte string values. It timed complete POSTs over one keep-alive connection (five requests per case) and checked the result or duplicate error. Medians in milliseconds:

| Members | Top-level (ms) | Nested (ms) | Escaped duplicate (ms) |
| ---: | ---: | ---: | ---: |
| 25,000 | 20.04 | 18.58 | 16.33 |
| 50,000 | 33.93 | 49.89 | 32.78 |
| 100,000 | 78.57 | 98.53 | 69.74 |

The 100,000-member requests were 12,500,085–12,500,107 bytes. Means and medians are not a latency guarantee: large accepted requests still take tens of milliseconds to parse and validate on the serving loop. Keep the listener's body limit close to what the app needs. The small-object path scans at most 64 earlier keys; larger objects sort once per parse and use adjacent comparisons for duplicate detection and binary search for keyed lookups.

[HTTP samples](20270101T160606Z-38f607f-mcp-wide-http.txt); scratch probe setup failed before measuring on [first](20270101T160541Z-38f607f-mcp-wide-http.txt), [second](20270101T160549Z-38f607f-mcp-wide-http.txt), and [third](20270101T160558Z-38f607f-mcp-wide-http.txt) attempts. [Workspace, MCP, Clippy, and SDK checks](20270101T160627Z-4ef422c-mcp-wide-checks.txt).
