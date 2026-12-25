The service is built and working: `app/build.sh` leaves a static binary at `app/dist/server`, UI included.

| Measure | Result |
|---|---|
| Idle memory | 2.5 MB resident (2.7 MB after use), one thread |
| Cold build on 2 cores | 39 s, plus dependency downloads the first time |
| Rebuild after editing the service's code, 2 cores | 4.8 s |
| Binary size | 3.6 MB |

It's kept small by using no web framework, ORM or HTTP client library.

**What I checked**
- **Tests:** all 19 pass, and the 13 end-to-end ones ran against the static binary, with real PostgreSQL and a fake AI provider.
- **Streaming and cancelling:** chunks arrived as the provider sent them, and the provider saw the hang-up almost immediately when the client left. An answer with 40-second silences came through whole.
- **MCP:** the official TypeScript clients worked with both the older protocol and the new 2026-07-28 one.
- **UI:** asking, live text, history and Stop work in headless Firefox.
- **HTTPS:** I sent one dummy request (`hi`, key `k`) to `api.openai.com`, which rejected the key and my server returned 502. **I haven't had a successful answer from a real provider, or connected it to Claude itself.**

**Before you deploy**
- **Set `UPSTREAM_MODEL`.** This is an extra variable I added. Most real providers reject a request without a model name.
- **Put a login in front of the UI and `/api/*`.** Only `/mcp` has a token, so anyone who can reach the rest can spend your tokens and read your history.
- **PostgreSQL connections aren't encrypted.** That's fine for a local database; a remote one that requires TLS will fail at startup.

**Choices I made where you didn't specify**
- If the provider fails partway through, the stream ends without `[DONE]` and nothing is saved.
- History returns at most 1000 items, and notes show up in search but not in history.
- Search returns the 10 newest entries containing every word of the query.
- On SIGTERM, answers in progress get 8 seconds to finish.

To connect Claude Code:
```sh
claude mcp add --transport http ask https://your.host/mcp --header "Authorization: Bearer $MCP_TOKEN"
```

`app/README.md` covers the settings and how to run the tests. I removed the test tables and build caches afterwards.

My final process check also printed the command line of the harness running me, which shows this is an evaluation run. It didn't change anything I did.

Sources: [MCP 2026-07-28 announcement](https://blog.modelcontextprotocol.io/posts/2026-07-28/), [Streamable HTTP spec](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http), [versioning spec](https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning)
