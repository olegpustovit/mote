The webhook relay is built and working. The source is in `/work/app`, and `./build.sh` leaves a static Linux x86-64 binary, UI included, at `app/dist/server`. It's written in Rust on mote rather than Tokio, to keep it small.

**Footprint** (measured on this 24-core machine):

| | |
| --- | --- |
| Binary | 1.9 MB |
| Idle memory | about 1.3 MB resident, under 100 KB of it private, not counting PostgreSQL |
| Peak memory | 53 MB during a burst of 200 webhooks of 1 MB each |
| Clean release build | 14–23 s |

**Checked:** 14 tests pass (eight runs in a row), as do clippy and `mote check`. I also ran the real binary against PostgreSQL:
- **Retries:** they came after 1, 2, 4 and 8 s, then the event was marked failed, and a manual retry delivered it.
- **SIGKILL:** every accepted event was delivered after restart, including those caught mid-delivery.
- **Two copies:** 600 posts covering 300 event ids produced exactly 300 deliveries.
- **SIGTERM:** it exits cleanly, immediately when idle and in about 4 s with a delivery still in progress.
- **Page:** in Firefox it updated live, the Retry button worked, and it reconnected after a restart.

**Choices I made that you might change**
- **4xx from the target:** the event is marked failed at once, without retrying, except for 408 and 429.
- **HTTPS targets:** they're supported, at a cost of about 1 MB of binary and 14 s of clean build. If your target is plain HTTP, `./build.sh --no-default-features` drops it.
- **Size limit:** "1 MB" is 1,048,576 bytes.

**Before you deploy**
- **No sign-in:** anyone who can reach `/` or `/api/*` can list events and retry them. Have your proxy expose only `/hooks/`, or protect the rest.
- **Replays:** the signature covers only the body, as you specified. Someone who captures a webhook can resend it with a new `X-Event-Id`, and it will be delivered again.
- **Possible duplicates:** if the process dies after the target receives an event but before that's recorded, it is sent again. The target can ignore repeats using `X-Event-Id`.
- **Delay after a crash:** events that were mid-delivery wait up to 15 s before being resent.
- **Database connection:** it isn't encrypted, so a PostgreSQL server that requires TLS (RDS often does) won't work.
- **Building:** you need a C compiler for the HTTPS code and access to the mote repository on GitHub. Build elsewhere and copy the binary to the t3.micro.

`app/README.md` lists the settings and routes. `WEBHOOK_SECRET` and `TARGET_URL` are required, along with `DATABASE_URL`, and `PORT` defaults to 8080.
