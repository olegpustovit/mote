# Deploy a mote app

`mote build` makes one static file with the UI inside, so a release needs no image, no runtime and no files beside it. Any Linux host that starts a process works, behind a proxy that handles TLS. Never build on the server.

1. Check that `target` in `mote.toml` is the server's architecture, run `mote check`, then `mote build`. The file is in `dist/`.
2. Create a database and a role of its own for the app.
3. Give it its settings, start it and check `/healthz`. Migrations run at startup, under a lock.

## Through Aquifer

Aquifer's MCP server is the only deploy path for an app it manages. Do not use SSH or a script.

1. Call its `guide` before the first change and follow it: it comes from the running server and wins over this page. If the tools are missing, ask the person to connect the server.
2. Pack the file as an uncompressed tar with the executable at its root. Call `deploy` with the app, the full commit SHA, and the archive's size and SHA-256.
3. Run the returned upload command. It contains a token: never log, commit or share it.
4. Poll `deploy_status` until it succeeds or fails, then check `app_status` and the public address.

Aquifer sets `PORT` and `DATA_DIR`, while a new mote app reads `APP_LISTEN`. Change the app's settings to read `PORT` and listen on `127.0.0.1:<PORT>` (`mote docs cli`, settings), and keep uploaded files under `DATA_DIR`. Secrets such as the database URL are kept in Aquifer, never in the repository.

## What to know

- **A rollback does not undo a migration.** The old binary refuses a database that has a migration it does not know. So release a schema change in two steps: first a version whose migration only adds, then, when it has proved itself, one that removes what is no longer used. To go back past a migration, ship a new build of the old code that includes the migration file.
- **Startup is a few milliseconds**, but a long migration counts against the host's start limit. Run a slow backfill as a job after the start.
- **Stopping**: on SIGTERM the app finishes requests in hand for up to 4 seconds. Browsers reconnect their event stream by themselves. Jobs in hand are picked up again when their lease ends.
- **Memory limit**: 16 MB is generous for an app that takes no large bodies whole. Watch it for a day before lowering it.
- **PostgreSQL costs more than the app**, 2 MB or so per open connection. So an app closes all its connections, the one for live updates included, after 10 quiet seconds with nobody watching; the first request after that waits about 6 ms longer. Where that matters, set `APP_DB_IDLE_SECS=0` and connections stay open. Leave `APP_DB_MAX` at 2 until requests are seen waiting.
- **Logs** are JSON lines on standard error.
- **Backups**: set one up before the app holds data that matters, and restore it once to see that it works.

A release is done when you opened the public address, used the feature and looked at the logs, not when the command returned.
