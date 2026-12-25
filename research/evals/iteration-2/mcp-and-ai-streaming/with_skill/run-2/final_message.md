The service is built and working: `app/build.sh` produces `app/dist/server`, a 2.8 MB static x86-64 executable with the UI inside. It runs on `mote`, your own engine, instead of Tokio.

| Measured here | |
| --- | --- |
| Idle memory, HTTPS provider | 2.5 MB resident, of which 240 KB is private dirty |
| Idle memory, HTTP provider | 1.7 MB resident, 150 KB private dirty |
| Clean release build (24 cores) | 8–11 s |
| Rebuild after a code change | about 1.5 s |

I traded binary size for build time: no link-time optimisation makes the file about 0.8 MB bigger but rebuilds several times faster.

**Checked:** the 13 tests and `mote check` pass. Against a fake provider, the real binary streamed piece by piece, cancelled the provider request when the client left, answered 502 on a refusal, and exited cleanly on SIGTERM. In headless Firefox, asking, streaming, Stop and history after a reload all worked.

**Not checked:** I had no real AI provider or Claude client. MCP was tested with `curl` and the tests. Over HTTPS I confirmed the connection and certificate checks against public test hosts, but never a successful streamed answer, so try one question with your provider first.

**Before you deploy**
- **There is no sign-in on the page, `/api/ask` or `/api/history`.** Anyone who can reach them can spend your tokens and read your history, so put a password on them at your proxy. `/mcp` requires your token.
- Set `UPSTREAM_MODEL` if your provider needs a model name (OpenAI does). I added this optional variable.
- With nginx, pass the `Host` header through, or asking from the page returns 403.
- PostgreSQL must be on the same host or a private network, because the connection has no TLS.
- Building needs git access to the `mote` repository.

**Choices I made for you**
- History returns the newest 100 answers.
- Notes show up in `search_history` but not in the history list.
- An answer that is cut off gets no `[DONE]` and is not saved.
- On SIGTERM, answers still streaming get 4 seconds to finish, then are dropped.
- Errors are JSON, except those the engine rejects before my code runs (such as a body over 1 MB), which have an empty body.

Settings and the command to connect Claude are in `app/README.md`.
