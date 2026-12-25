The webhook relay is in `/work/app` and works. `./build.sh` leaves a 2.0 MB static binary at `app/dist/server` with the page inside. It needs `DATABASE_URL`, `PORT`, `WEBHOOK_SECRET` and `TARGET_URL`. To keep it small I built it on mote, using the skill in your folder, instead of Tokio, axum and sqlx.

**Footprint, measured here**

| | |
| --- | --- |
| Memory when idle after start | 1.2 MB resident (184 kB private) |
| After a burst of 2,000 webhooks | 1.7 MB |
| Right after many 1 MB webhooks | about 5.7 MB |
| Cold release build | about 18 s |
| `mote check` rebuild after touching `main.rs` | 0.12 s |

About once a minute it checks its queue, which opens up to two PostgreSQL connections for about 10 s.

**What I checked**
- All 15 tests pass, including the slow ones (five attempts, then failed; killed during a delivery).
- Retries came after 1, 2, 4 and 8 s.
- After a `SIGKILL` with 40 accepted events, all 40 arrived. Eight that were mid-delivery arrived twice.
- Two copies on one database delivered each event once. When I killed one mid-delivery, the other finished the job 60 s later.
- The page updated live and Retry worked in headless Firefox.
- `SIGTERM`, a database outage and an HTTPS target behaved correctly.

**Before you deploy**
- **No login:** anyone who can reach the page or `/api` can list and retry events. Have your proxy expose only `/hooks/`.
- **Database without TLS:** a PostgreSQL server that requires TLS won't work, and recent Amazon RDS versions require it by default. Keep the database on the same host, or change that setting.
- **Possible repeats:** if the process dies after your target got an event but before that was saved, it's sent again. No relay can fully prevent this, so make the target tolerate it.
- **Replays:** your signature covers the body but not `X-Event-Id`, so a captured request can be resent under a new ID.

**Choices I made for you**
- **Target errors:** 3xx and most 4xx responses mark the event failed at once, without retries. 408, 425 and 429 are retried.
- **Manual retry:** it gets five fresh attempts, and `attempts` keeps the running total.
- **Limits:** 1 MB means 1,048,576 bytes, the list returns at most 1,000 events, and source names allow only letters, digits and `. _ ~ -`.
- **Headers:** the target also gets `Content-Type` and `X-Hook-Source`, because two sources can use the same event ID.
- **Error bodies:** errors are JSON, except those the engine rejects before my code runs (malformed or too-slow requests, or too many large uploads at once). Those have the right status and an empty body.
- **HTTPS targets:** supporting them doubles the binary (0.98 MB without) and adds about 11 s to a cold build. If your target is always plain HTTP, it's easy to remove.

The README in `app/` covers setup, the API and these limits.
