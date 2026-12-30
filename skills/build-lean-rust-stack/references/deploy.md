# Deploy a mote app

`mote build` makes one static file with the UI inside, so a release needs no image, no runtime and no files beside it. Any Linux host that starts a process works, behind a proxy that handles TLS. Never build on the server.

1. Check that `target` in `mote.toml` is the server's architecture, run `mote check`, then `mote build --shipping` (an app from before 0.5.0 without a `[profile.shipping]`: `mote build`). The file is in `dist/`. If the release has a migration, run it as `mote check --previous <commit that is deployed>`.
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

- **A rollback does not undo a migration**, and needs no new build if every migration since the old binary starts with `-- mote:rollback-safe`. See below.
- **Startup is a few milliseconds**, but a long migration counts against the host's start limit. Run a slow backfill as a job after the start.
- **Stopping**: on SIGTERM the app finishes requests in hand for up to 4 seconds. Browsers reconnect their event stream by themselves. Jobs in hand are picked up again when their lease ends.
- **Memory limit**: 16 MB is generous for an app that takes no large bodies whole. Watch it for a day before lowering it.
- **PostgreSQL costs more than the app**, 2 MB or so per open connection. So an app closes all its connections, the one for live updates included, after 10 quiet seconds with nobody watching; the first request after that waits about 6 ms longer. Where that matters, set `APP_DB_IDLE_SECS=0` and connections stay open. Leave `APP_DB_MAX` at 2 until requests are seen waiting.
- **Logs** are JSON lines on standard error.
- **Backups**: set one up before the app holds data that matters, and restore it once to see that it works.

## Releases with a migration

Mark every migration that only adds: tables, views, indexes that are not unique, columns that are nullable or have a default, enum values. Put `-- mote:rollback-safe` above its first statement and run `mote sql --check --previous <deployed commit>`, which fails on what would break the previous binary and says what it is (`mote docs cli` lists what it cannot see). A wrong mark in a migration that commit already has is only a note: the file cannot be edited. Rolling back is then starting the previous binary, which needs that binary to be kept and to be built with a mote that knows the mark. The first release on such a mote carries no migration.

These cannot be marked: dropping or renaming anything; changing a type, `NOT NULL`, a default, a view or a function; a new `NOT NULL` column without a default; a new unique constraint, check or foreign key over columns that exist; a trigger or row security on an existing table. Release them in two steps:

1. A release with no such migration, whose code already works without what will go (or writes what the new constraint will require). Migrations that only add may come with it, marked. Roll back freely.
2. When it has proved itself, a release with only the unmarked migration. If it must be undone, it is only the schema that is in the way: no build older than this release starts, so fix forward. Should you have to, build the old code with the new migration file added, and test that build.

A release is done when you opened the public address, used the feature and looked at the logs, not when the command returned.
