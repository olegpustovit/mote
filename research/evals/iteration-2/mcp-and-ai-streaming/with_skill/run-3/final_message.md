The service is in `/work/app`, and `./build.sh` leaves a static x86-64 binary at `app/dist/server` with the UI inside. It has everything you listed, built on your mote engine.

| Measured | |
| --- | --- |
| Idle private memory | about 150–190 KB (RSS under 2.1 MB) |
| After 200 concurrent answers | 548 KB, back to 188 KB within 13 s |
| Clean release build | 7–10 s, depending on machine load |
| Rebuild after an edit | about 2 s |
| Binary | 2.3 MB |
| Database connections | at most 2, none after 10 s idle |

**What I checked:** `mote check` passes, including 11 tests. I also ran the real binary:
- **Streaming:** pieces arrived 300 ms apart, as the fake provider sent them.
- **Cancel:** closing the request, pressing **Stop** or leaving the page aborted the provider call.
- **MCP:** the official SDK client used both tools, and a wrong token was refused.
- **UI and shutdown:** the page worked in headless Firefox, and SIGTERM stopped the app cleanly, even mid-answer (after a 4 s grace).

I had no real AI provider. Over HTTPS I only confirmed that a real host is reached (its 405 became your 502) and that a self-signed certificate is refused.

**Before you deploy**
- **Set `UPSTREAM_MODEL` for OpenAI and most hosted providers.** You didn't list it, but they reject requests without a model.
- **The page and `/api/*` have no sign-in**, so anyone who can reach them through your proxy can spend your tokens.
- **Give the app its own database**, because it creates its tables at startup.

**Choices I made**
- A provider failure after text has started ends the stream without `[DONE]`, and nothing is saved.
- History returns the newest 100; `?offset=100` gets older ones.
- I turned off link-time optimisation: builds are over twice as fast, for about 25 KB more idle memory and a 0.4 MB larger binary.
- I left the idle-memory budget out of `mote check`, which would start the app on a random port without your provider settings. I measured memory by hand instead.

**Limits**
- If the database is still down when an answer finishes, you get the answer, but it is only logged as `answer not saved`.
- A request body over 1 MB gets a 413 with an empty body, not JSON, because mote rejects it before the app sees it.
- **For the mote repository:** `client::dial` tries only the first address a name resolves to. Here `localhost` resolved to `::1` first, so an IPv4-only provider was unreachable. Use `127.0.0.1` in `UPSTREAM_URL`.

`build.sh` needs the `mote` command and a C compiler (for TLS). [`app/README.md`](app/README.md) lists all the settings and how to connect Claude.
