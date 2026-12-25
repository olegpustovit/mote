The relay is built and working, in `/work/app`. `build.sh` produces a 3.7 MB static binary at `app/dist/server` with the UI inside.

**Footprint**
- **Memory:** 2.8 MB resident when idle, about 5–8 MB after 2,000 small events plus 60 of 1 MiB.
- **Idle load:** no measurable CPU in the relay over 30 s. It does send Postgres two small queries a second per instance.
- **Compile time:** a clean `build.sh` took about 9 s on this 24-core machine (64 CPU-seconds). A t3.micro will be much slower, though I haven't measured it there.

**What I checked**
- 12 tests pass (10 end-to-end against real Postgres), twice in a row after the last change. They cover SIGKILL and restart, two instances on one database, a dropped database connection, retries and the size limit.
- I drove the UI in headless Firefox: live updates and the Retry button work.
- HTTPS delivery and TLS to Postgres work. To check HTTPS I sent a dummy event to `https://example.com`.

**Choices you might want to change**
- **Delivery is at least once.** Repeat sends and a second instance don't cause duplicates. If the process dies after your target received an event but before that was saved, it is sent again, so the target should ignore an `X-Event-Id` it has already handled.
- **Retries span only about 15 s** (waits of 1, 2, 4 and 8 s). A longer target outage leaves events `failed` until you retry them by hand. `RETRY_BASE_MS` stretches this, but above 2000 the first retry is no longer within 2 seconds.
- **Most 4xx responses fail at once**, without retrying; 408 and 429 are retried.
- **Recovery takes about 5 s.** A surviving or restarted instance waits that long before taking over a dead one's events, so a brief database disconnect doesn't cause double sends.

**Before you deploy**
- **The UI and `/api` have no authentication.** Expose only `/hooks/` through your reverse proxy.
- Nothing is ever deleted, so the table grows with every event body.
- Postgres TLS is encrypted but the certificate isn't verified, and a transaction-mode pooler such as PgBouncer would break the two-instance protection.

**One mistake on my side:** while testing a wrong database password, I found this Postgres accepted it, so the relay started and created its tables in the shared `postgres` database. I confirmed they were empty and from that one run, then dropped them. My test databases and test tables are cleaned up too.

The README in `app/` has the settings, routes and how to run the tests.
