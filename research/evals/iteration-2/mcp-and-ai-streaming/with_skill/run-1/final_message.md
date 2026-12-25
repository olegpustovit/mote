The service is built and working. `./build.sh` in `/work/app` leaves a static 2.5 MB executable at `app/dist/server`, with the UI inside.

**Footprint**
- **Idle memory:** 176 KB of private memory after traffic, or 232 KB after an HTTPS call. Total resident memory is about 2 MB, mostly the program file itself.
- **Build time:** 9–12 s for a clean release build, about 1.4 s to rebuild after an edit.
- **Stack:** it uses mote (one thread, no Tokio). A first build needs network access to fetch it from GitHub. I turned link-time optimisation off: it doubled the clean build time to save about 30 KB.

**What I checked**
- The 11 tests pass, along with lints and the size and rebuild budgets.
- Against a slow fake provider, text arrived token by token, and closing the browser stopped the provider call. When I deliberately broke that, its test failed.
- I used the UI in Firefox and the two tools through the official MCP SDK client.
- History survived a restart, the app recovered after its database connections were killed, and SIGTERM stopped it cleanly.

**Not tested:** a real AI provider. HTTPS was only checked against `example.com`, which correctly came back as a 502, so no answer has been streamed over TLS. Try one real question when you deploy.

**Before you deploy**
- **Set `UPSTREAM_MODEL`** if your provider requires a model name, as OpenAI does. You didn't list it, so I added it as optional; without it those providers will refuse and you'll see 502.
- **The page, `/api/ask` and `/api/history` have no sign-in.** Anyone who can reach them can spend your tokens and read your history. Only `/mcp` needs a token.
- **Your proxy must pass the `Host` header through**, or the browser's questions are refused as coming from another site.
- **The database connection is unencrypted**, so PostgreSQL needs to be on the same machine or a private network.

**Choices I made**
- An answer is saved only if the provider finishes it with `[DONE]`. If it breaks off, or you press Stop, the stream ends without `[DONE]` and nothing is saved.
- On SIGTERM, an answer still streaming gets about 4 seconds, then is cut off.
- History returns the newest 100, and a question can be up to 32 KB.
- Errors are JSON, except those the engine rejects before the app sees them, such as a body over 1 MB (an empty 413).

Settings and the command to connect Claude Code to `/mcp` are in `app/README.md`. If you change the UI, run `mote ui` before `build.sh`, because the build uses the saved copy of the page.
