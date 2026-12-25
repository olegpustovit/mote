The service is built: `app/dist/server` is a 3.7 MB static executable with the UI inside, and I ran it and checked it works.

| Measure | Result |
|---|---|
| Idle memory | 2.4 MB resident; 2.6 MB after 60 simultaneous questions |
| Clean release build | 11 s on this 24-core machine, about 73 s of CPU time (crates already downloaded), so expect much longer if you build on the VM |

**What I checked**
- **Tests:** 7 unit, 10 end-to-end and 2 UI tests pass, and clippy is clean (`app/test.sh` runs it all).
- **Streaming:** text arrives piece by piece. Pressing Stop or closing the tab in Firefox hangs up on the provider, before or during the answer.
- **HTTPS:** a call to OpenAI's real endpoint with a fake key was rejected there and came back as a 502. A full successful HTTPS stream was tested only against a local fake provider.
- **MCP:** the official TypeScript clients could add and search notes, using both the older handshake and the current [2026-07-28 protocol](https://modelcontextprotocol.io/specification/2026-07-28/changelog). I didn't connect Claude itself.

**Before you deploy**
1. **Set `UPSTREAM_MODEL`.** This is a variable I added. OpenAI and most hosted providers reject requests without a model, so every question would return 502.
2. **The UI, `/api/ask` and `/api/history` have no login**, since you didn't ask for one. Anyone who can reach them can spend your tokens and read your history, so add a login in your reverse proxy if it's public. `/mcp` does require your token.
3. **The database connection is unencrypted.** That's fine for Postgres on the same VM; `sslmode=require` is refused at startup.

**Choices I made that you might change**
- `/api/history` returns only the newest 200 answers, to keep memory low.
- Notes show up in `search_history` but not in `/api/history`.
- If the provider fails partway through an answer, the connection drops without `[DONE]` and nothing is saved.
- To build faster, TLS uses `ring`, which rustls now marks as deprecated because it lacks post-quantum key exchange.

`app/README.md` lists the settings and the command for adding the server to Claude. `build.sh` needs bun, cargo, a C compiler and network access to fetch dependencies.
