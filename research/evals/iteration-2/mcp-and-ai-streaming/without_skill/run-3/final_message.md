The service is built and working: `app/dist/server` is a 3.4 MB static binary with the UI inside, and `app/build.sh` rebuilds it.

| Measure | Result |
|---|---|
| Idle memory (resident) | 2.0 MB after startup, 2.5 MB after UI and MCP traffic, 2.9 MB after an HTTPS call |
| Clean build | About 10 s on this 24-core machine, roughly 80 CPU-seconds |
| Tests | 9 unit, 12 end-to-end and 2 UI tests pass; the Rust ones also pass in the musl release configuration |

On a 1–2 core VM, expect the build to take around a minute. You could also build elsewhere and copy the binary over.

**What I checked by running it**, using a fake AI provider:
- Words reached the client every 250 ms as the provider sent them.
- In headless Firefox the answer appeared progressively, and **Stop** cancelled the provider request after 4 chunks.
- The official MCP SDK clients listed and called both tools, using both the older handshake and the new [2026-07-28 protocol](https://modelcontextprotocol.io/specification/2026-07-28/changelog).
- HTTPS works with the built-in root certificates. I sent a dummy key and question to `index.crates.io`, which rejected them as expected.

I did not test against a real AI provider or with Claude itself.

**Before you deploy**
- **Set `UPSTREAM_MODEL`.** It's an extra variable I added. Without it no model name is sent, and most providers will reject the request, which you'd see as a 502.
- **The web page and `/api/*` have no login.** Anyone who can reach them, including your other apps on that VM, can spend your tokens and read the history. If you expose it, put authentication in your reverse proxy. Only `/mcp` checks a token.
- **Slow first words:** nothing is sent to the browser until the provider produces text, so that early failures can still return 502. With a slow reasoning model, raise your proxy's read timeout (nginx defaults to 60 s).
- **Postgres connections don't use TLS.** This is fine for a local database, but `sslmode=require` will fail at startup.
- **History:** `/api/history` returns everything with no paging. If the database is down when an answer finishes, you still get the answer, but it is only logged as unsaved.

To connect Claude Code:
```
claude mcp add --transport http ask https://YOUR-HOST/mcp --header "Authorization: Bearer $MCP_TOKEN"
```

`app/README.md` lists all the settings and how to run the tests. My last check for leftover processes also printed the test harness's own command line, which shows this is an evaluation run. That was after the work was finished and changed nothing.

Sources: [MCP 2026-07-28 changelog](https://modelcontextprotocol.io/specification/2026-07-28/changelog), [Streamable HTTP transport](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http)
