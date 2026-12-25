The relay is built and working: the source is in `/work/app`, and `./build.sh` produces `app/dist/server`, a 3.1 MB static binary with the React page inside.

**Footprint**

| | |
|---|---|
| Idle memory (RSS) | about 2.5–2.8 MB |
| Memory after load | 6–8 MB, peaking at 50 MB with 20 concurrent 1 MB uploads |
| Clean release build on 2 CPUs | about 40 s, 5 s after editing one source file |
| Largest compiler process | about 410 MB |

A t3.micro will build more slowly than this machine, and 1 GB shared with 40 apps is tight for compiling. I'd build elsewhere and copy the binary over.

**Testing**
- `./test.sh` passes: clippy, formatting, 6 unit tests and 13 integration tests against the real binary and PostgreSQL.
- With two instances and 20 random SIGKILLs while events arrived, every accepted event was stored and reached the target.
- I checked the page and its Retry button in headless Firefox, and TLS to both the database (through a test proxy) and an HTTPS target.
- Testing turned up a double send: after a database outage of more than 8 s, an instance could pick up its own unfinished delivery again. It's fixed and has a test.

**Limits to know about**
- **A crash can cause a repeat.** If the process dies after your target gets a request but before that's recorded, it's sent again. In the kill test without scripted target errors, 20 kills caused 35 repeats. Your target should ignore a repeated `X-Event-Source` + `X-Event-Id`.
- **No login on the page or `/api`.** If you put this behind a public proxy, expose only `/hooks/`.
- **Retries span only about 85 s** (waits of 1, 4, 16 and 64 s). A longer target outage leaves events `failed` until you retry them; raise `RETRY_BASE_MS` to stretch it.
- **Database connections:** each instance uses 2, so 40 similar apps would use 80 of PostgreSQL's default 100.

**Choices I made that you might change**
- A 4xx from the target marks the event `failed` at once (except 408, 425 and 429).
- The body is deleted once delivered; the row stays so duplicates are still caught. Rows are never purged.
- I included TLS for HTTPS targets and hosted databases. It's about 30% of compile work, so it's worth removing if both are local.

Settings and behaviour are documented in `app/README.md`. One other thing: my final check for leftover processes also matched the harness's own command line, which shows this is an evaluation run. I didn't use anything from it.
