The file drop is built and working in `/work/app`. `./build.sh` leaves a 1 MB static executable at `dist/server` with the UI inside. It's written on mote (a small Rust engine) rather than Tokio/axum.

```sh
DATABASE_URL=postgres://… PORT=8080 FILES_DIR=/var/lib/filedrop MAX_UPLOAD_BYTES=10737418240 dist/server
```

**Checked**
- The 14 tests pass, as do format, clippy and the SQL check.
- Three 3 GB uploads at once finished in 17 s with matching SHA-256 sums, and the server stayed around 1 MB of memory.
- A download broken off and resumed with `curl -C -` was byte-identical.
- Killed clients, over-limit uploads, SIGTERM and SIGKILL mid-upload left no partial file in the list or on disk.
- In Chromium and Firefox, drag and drop, progress, download and delete work; a 3 GB file went through the Firefox UI.

**Before your team uses it**
- **There is no sign-in.** Anyone who can reach it can download and delete everything. Put it behind a proxy with authentication; `README.md` has a Caddy example.
- **PostgreSQL has no TLS here.** It needs to be local or on a private network, and a URL with `sslmode=` is rejected at startup.
- **A broken upload starts again from zero.** Only downloads resume.
- **Some errors aren't JSON.** Malformed requests, request headers over 16 KB (including an enormous name) and more than 256 simultaneous uploads get a status with an empty body from the engine.
- **One upload tops out around 230 MB/s** on this machine. That's faster than gigabit, but not 10 GbE.

**Choices I made for you**
- `MAX_UPLOAD_BYTES` defaults to 10 GiB and `FILES_DIR` to `files`; names are limited to 1024 bytes.
- In `?name=`, `+` means a space, so a literal plus must be sent as `%2B`.
- Browser writes from other websites get a 403.
- The list updates live when a colleague adds or deletes a file.

`build.sh` downloads mote from GitHub, so a build machine needs access to it. I raised the project's binary size budget from 1024 to 1152 KB to fit the UI. A full disk (507) and dropping a folder weren't tried against the real server, and neither was running behind a proxy.
