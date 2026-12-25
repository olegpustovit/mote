The service is built and in `/work/app`. `build.sh` leaves a static 2.3 MB `dist/server` with the UI inside. **One engine bug affects HTTPS**, so read that part before production.

I built it on your `mote` engine, as the project's skill directs, so there's no Tokio or axum.

```sh
cd /work/app && ./build.sh
DATABASE_URL=... PORT=8080 UPSTREAM_URL=... UPSTREAM_KEY=... MCP_TOKEN=... ./dist/server
```

**Footprint**
- **Idle memory:** about 140 KB private (1.3 MB resident) over plain HTTP. It was 260 KB just after an HTTPS call.
- **Build time:** a clean build takes 11–16 s here and about 20 s on one CPU. A rebuild after a change takes about 3 s on one or two CPUs. I turned off link-time optimisation for this, which adds about 0.2 MB to the binary.

**What I checked**
- All 10 tests, format, clippy, SQL and the size and rebuild budgets pass. I measured memory and allocations by hand, to stay on your ports.
- With the real binary and a fake provider, answers arrived piece by piece, and leaving mid-answer stopped the provider request.
- The UI works in headless Firefox, including Stop and the provider error.
- `/mcp` works with the official MCP SDK client.
- HTTPS reached OpenAI with a fake key and returned 502. **I had no real key, so no successful answer over HTTPS has been tested.**

**Before production**
- **HTTPS bug:** if a provider or gateway sends large (16 KB) TLS records, the answer can be cut off or become a 502. Small records, like normal token streaming, passed my tests. I reproduced it and tested a fix, saved in `engine-issues/`. I did not apply it, because the project's rule is to fix engine faults in `mote` itself. If you'd rather not wait for a release, I can patch it into this app.
- **No sign-in on `/api/ask` and `/api/history`:** anyone who can reach them can spend your tokens and read your history. Put your proxy's authentication in front, and have it pass the `Host` header through.
- **Model:** requests send `gpt-4o-mini` unless you set `UPSTREAM_MODEL`.
- **Hostnames:** the engine tries only the first address a name resolves to, so use `127.0.0.1` rather than `localhost`.

**Choices I made for you**
- History returns the newest 100 entries.
- MCP notes show up in `search_history` but not in `/api/history`.
- On shutdown, an answer still streaming gets 4 s, then is dropped unsaved.
- Errors are JSON, except those the engine rejects itself (such as a body over 1 MB), which are empty.
- `build.sh` needs a C compiler and, on first build, access to GitHub for `mote`. It uses the prebuilt UI, so run `mote ui` after editing `ui/`.

**A mistake I made:** a startup test with a wrong password connected anyway, to the shared `postgres` database, and created three empty tables there. I confirmed they were mine and dropped them. That also means your development PostgreSQL accepts any password. I cleared my test data from your development database too.
