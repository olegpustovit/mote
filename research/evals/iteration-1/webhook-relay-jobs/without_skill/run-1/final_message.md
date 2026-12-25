The relay is built and working: source in `app/`, and `app/build.sh` produces `app/dist/server`, a 3 MB static executable with the React page inside. It also needs `WEBHOOK_SECRET` and `TARGET_URL` set, alongside `DATABASE_URL` and `PORT`.

**Footprint**

| | |
|---|---|
| Idle RAM | 2.2 MB fresh, about 2.4 MB after bursts of 1 MB bodies |
| Peak RAM | about 90 MB with 40 uploads of 1 MB at once |
| Idle CPU | too low to register over 60 s |
| Database connections | one per copy |
| Clean release build | 31 s on 2 cores; the largest compiler process used about 405 MB |

With ~40 apps on a 1 GB box, I'd build elsewhere and copy the binary over.

**Testing**

The 12 tests (2 unit, 10 end-to-end) passed three times in a row against `dist/server`. They cover SIGKILL and restart, two copies receiving the same events, retries and SIGTERM. I also checked the page in headless Firefox, including live updates and the Retry button. For HTTPS I posted a dummy `{}` to `example.com`, which refused it with a 405. That shows the TLS connection works, though I haven't seen a successful HTTPS delivery.

**Check these before deploying**

- **Database TLS is not supported.** If your database is on RDS with SSL forced (the default from PostgreSQL 15), the relay will fail at startup. Tell me if that's your setup and I'll add it.
- **A target outage of more than about 15 s marks events `failed`.** That follows from 5 attempts with delays of 1, 2, 4 and 8 s. Raise `RETRY_BASE_MS` to ride out redeploys; values under 2000 keep the first retry within 2 seconds.
- **A crash can cause a repeat delivery.** If the relay is killed after the target receives an event but before that is recorded, it sends it again. Your target should ignore repeats of the same source and event id.
- **`/api` and the page have no login.** It only listens on 127.0.0.1, so have your reverse proxy expose just `/hooks/`.

**Choices I made where you didn't say**

- A 4xx or redirect from the target marks the event `failed` at once, except 408 and 429, which are retried.
- "1 MB" means 1,048,576 bytes.
- The target also gets the original `Content-Type` and an `X-Webhook-Source` header, so equal ids from different sources can be told apart.
- Event bodies are erased once delivered. The rows are kept so duplicates stay rejected, so the table grows slowly; `app/README.md` shows how to prune it.
