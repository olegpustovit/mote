The service is done and in `/work/app`. `./build.sh` leaves a static 2.3 MB executable at `app/dist/server` with the UI inside. It's built on mote, a single-threaded Rust engine, instead of Tokio and axum, to keep it small.

| Measure | Result |
| --- | --- |
| Idle memory (private) | about 128 KB (1.5 MB resident); 188 KB after HTTPS calls |
| Clean release build | 8 s, with crates already downloaded |
| Rebuild after an edit | 1.4 s |

I turned link-time optimisation off: it saved 400 KB of binary but more than doubled the clean build.

**Checked**
- All 15 tests pass, and clippy is clean.
- Against a fake provider, the answer arrived piece by piece, leaving the page closed the upstream call, and provider failures returned 502.
- The official MCP client SDK could use both tools and was refused with a wrong token.
- In headless Firefox, the **Stop** button was sending the question a second time, which you would have paid for. I fixed it and retested.

**Not checked:** a real AI provider, streaming over HTTPS (only the TLS connection and certificate checks), and Claude itself as the MCP client.

**Before you deploy**
- **Set `UPSTREAM_MODEL`.** You didn't list it, but most providers reject a request without a model.
- **Add a login at your proxy.** As specified, `/api/ask` and `/api/history` are open, so anyone who reaches them can spend your tokens and read your history.
- **Keep PostgreSQL local or on a private network**, because the connection is unencrypted. Give this app its own database.
- **Restarts cut long answers.** Answers still running 4 s after SIGTERM are dropped and not saved.
- **Building needs** access to the mote repository on GitHub and a C compiler (`clang`, `musl-gcc` or `gcc`) for TLS.

**Choices I made for you:** notes are searchable but don't appear in `/api/history`. An answer that breaks off ends without `[DONE]` and isn't saved. A few errors rejected by the engine itself, such as a body over 1 MB, have an empty body rather than JSON.

`mote sql` rejects database names over 40 characters and yours here is 50, so I generated the query code with a temporary patched copy of the tool. That limit is worth fixing in mote. The settings and test commands are in `app/README.md`.
