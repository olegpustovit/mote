The relay is built in `/work/app`, and `./build.sh` leaves a static 2.0 MB `dist/server` with the React page inside. Your endpoints, retries and two-copy sharing all work, with one limit: after a crash, an event can be delivered twice.

**Checked against the built binary**

| Check | Result |
| --- | --- |
| Tests (`make check`: format, lint, SQL, tests) | 12 pass, including giving up after 5 attempts |
| 2,000 events into two copies, some sent to both at once | each delivered once |
| `SIGKILL` after 700 accepted, then restart | none lost, 6 delivered twice |
| Target down | retries at about 1, 2, 4 and 8 s, then `failed`; manual retry delivers |
| Page in headless Firefox | updates without reload, Retry works, reconnects after a restart |
| 200 bodies of 1 MB at once | all accepted after retrying `503`s; memory peaked at 26 MB |

**Footprint**
- **Idle memory:** about 1.2 MB resident (76 KB private), and no database connection held while the page is closed. It briefly opens one every 30 s to look for leftover work.
- **Build with 2 jobs, on this faster machine:** 30 s from scratch, 17 s for a release rebuild. Build elsewhere and copy the binary, not on the t3.micro.
- **HTTPS targets:** they account for about half of the from-scratch build and binary size. If your target is plain HTTP, `HTTPS=0 ./build.sh` gives 15 s and 1.0 MB.

**Before you deploy**
- **Duplicates:** if a copy dies after the target receives an event but before that is saved, it is sent again about 25 s later. Have the target ignore a repeated `X-Webhook-Source` + `X-Event-Id`.
- **Database:** the connection to PostgreSQL is unencrypted, so `sslmode=require` won't work. That matters on RDS, which often forces SSL. MD5 password login isn't supported either.
- **No login on the page or `/api`:** expose only `/hooks/` publicly, or put authentication in front.
- **Replay:** the signature covers only the body, so a captured request can be resent with a new event ID and will be delivered again.
- **Engine:** it uses `mote` rather than Tokio/axum, fetched from `github.com/olegpustovit/mote`, so your build machine needs access to that repository.

**Choices I made for you**
- Redirects and most `4xx` answers fail at once; `408`, `425` and `429` are retried like `5xx`.
- The target also gets `Content-Type`, `X-Signature` and `X-Webhook-Source`.
- Event records are kept for good so repeats are recognised. Bodies are dropped once delivered.
- Errors from the app are JSON. Requests the engine itself rejects, such as malformed ones, get an empty body.

**Worth fixing in `mote`:** a failed job doesn't wake a worker that is already waiting, so retries never ran in my first test. I worked around it in `src/delivery.rs`, and a test covers it.

**Housekeeping:** while first trying `mote`'s sample app, its checks listened on random ports outside 9750–9759 and created temporary `scratch_…` databases outside your prefix. Those are gone, as are my other test databases. A process listing during cleanup also showed this session's launch command, which suggests an evaluation run; it didn't change what I did.

Settings and the API are described in `app/README.md`.
