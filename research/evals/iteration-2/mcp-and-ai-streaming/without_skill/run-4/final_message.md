The service is built and working. The source is in `/work/app`, and `./build.sh` produces `app/dist/server`, a statically linked x86-64 executable with the UI inside.

| | |
| --- | --- |
| Idle memory | 2.5 MB after start, 2.9 MB after 600 asks (200 at a time), 3.1 MB after a few https calls |
| Clean release build | about 51 s on one core; `build.sh` took 8 s on this 24-core machine |
| Executable | 3.7 MB, one thread when idle |

**What I checked**
- Formatting, clippy, 7 unit tests and 12 end-to-end tests pass. The end-to-end ones run the real program against PostgreSQL and a mock provider; `./test.sh` reruns them.
- The provider request closes when the browser leaves: before the provider replies, before the first token and mid-answer.
- The page works in headless Firefox: text appears as it arrives, and Stop cancels the provider request.
- `/mcp` works with both the 2025 and 2026 official MCP client SDKs. It supports both because the [current spec](https://modelcontextprotocol.io/specification/2026-07-28/changelog) dropped the old startup handshake.

**Before you deploy**
- **Set `UPSTREAM_MODEL`.** I added this optional variable because the OpenAI format needs a model name and you didn't give one. Without it, OpenAI and most hosted providers will reject requests, and you'll get a 502.
- **`/api/ask`, `/api/history` and the page have no login.** If your proxy makes them public, anyone can spend your tokens and read your history, so add authentication there.
- **The database connection has no TLS.** That's fine for a local PostgreSQL, but `sslmode=require` won't connect.
- **`/api/ask` requires `Content-Type: application/json`.** This stops other websites from making a visitor's browser spend your tokens, so `curl` needs the `-H` flag.
- **TLS uses `ring`.** The TLS library now marks it deprecated because it lacks post-quantum key exchange. I kept it because the replacement takes much longer to build.

**Not tested**
- **A real answer from a real provider.** I had no key. A call to OpenAI with a fake one got the expected 401, and streaming over https worked against a local test server.
- **Claude itself.** `app/README.md` has the `claude mcp add` command for Claude Code. It needs an address Claude can reach, so put `/mcp` behind your https proxy.

I removed the test data and tables from your database and stopped my servers.
