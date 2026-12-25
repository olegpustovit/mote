The service is built and working. `app/build.sh` produces `app/dist/server`, a 3.7 MB static binary with the UI inside.

| | |
|---|---|
| Idle memory | about 2.3 MB; 3.5 MB right after 500 answers (100 at a time), then about 2.9 MB |
| Clean release build | 14 s on this 24-core machine, about 30–50 s limited to two jobs (crates already downloaded) |
| Rebuild after a small change | about 3 s |

**What I checked**
- **Tests:** unit, UI and end-to-end tests pass, with the end-to-end ones run against the release binary and real PostgreSQL. They cover streaming without buffering, cancelling the provider request when the browser leaves, 502s, MCP, database reconnection, an HTTPS provider and SIGTERM.
- **Browser:** in headless Chromium the answer appeared piece by piece, and both Stop and closing the tab cancelled the provider request.
- **MCP:** both official TypeScript clients worked, including the newest protocol version (2026-07-28).
- **Not checked:** I had no real AI provider or key, so answers came from a fake one. Try one real question before relying on it.

**Before you deploy**
1. **Put a login in front of `/` and `/api/*`.** You didn't ask for authentication, so there is none: anyone who can reach them can spend your tokens and read your history. `/mcp` is protected by `MCP_TOKEN`.
2. **Set `UPSTREAM_MODEL` if your provider needs a model name** (OpenAI does). This is a variable I added; without it no `model` is sent, and you would get a 502 with the provider's reason in the log.

**Choices I made that you might change**
- `/api/history` returns everything, with no paging.
- PostgreSQL connections are unencrypted, which suits a local database; `sslmode=require` will not connect.
- If the database is down when an answer finishes, you still get the answer, but it isn't saved.
- TLS to the provider uses `ring`, which builds quickly but has no post-quantum key exchange.

To connect Claude Code:
```
claude mcp add --transport http ask https://your.host/mcp --header "Authorization: Bearer $MCP_TOKEN"
```

`app/README.md` covers the settings, how to run the tests and what the reverse proxy needs to do.

Sources for the MCP protocol: [2026-07-28 changelog](https://modelcontextprotocol.io/specification/2026-07-28/changelog.md), [Streamable HTTP transport](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http.md)
