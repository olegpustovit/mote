The file drop is built and working. The source is in `/work/app`, and `/work/app/build.sh` produces `/work/app/dist/server`, a static 1 MB executable with the UI inside.

```sh
DATABASE_URL=postgres://… FILES_DIR=/var/lib/filedrop PORT=8080 /work/app/dist/server
```

`MAX_UPLOAD_BYTES` is optional and defaults to 10 GiB.

**What I checked**
- **Tests:** 11 pass, 15 runs in a row, and formatting and lint are clean.
- **Large files:** three 3 GB uploads at once took 19 s with matching SHA-256, and the server used about 1 MB of memory. A download cut off partway resumed to an identical file.
- **Failures:** a killed client, SIGTERM or `kill -9` mid-upload, a full disk and a lost database connection left no file behind and nothing in the list.
- **Browser (headless Firefox):** drag and drop, progress, cancel, the size limit, download and delete all worked.

**Before your team uses it**
- **There is no sign-in.** Anyone who can reach it can download and delete everything. It listens only on 127.0.0.1, so share it through a proxy that adds HTTPS and authentication. The `README.md` has the settings nginx needs.
- **PostgreSQL:** it needs version 18 or newer, and the connection to it is not encrypted, so keep the database on the same host or a private network.
- **Dependency:** it is built on `mote`, a small Rust web engine fetched from GitHub rather than crates.io, so whoever builds it needs access to that repository.

**Where it may differ from what you expect**
- **Not every error is JSON.** The app's own errors are, but requests the engine rejects before the app sees them get a status with an empty body. These are malformed requests, oversized headers, header timeouts and more than 256 request bodies at once.
- **Uploads don't resume.** A broken upload starts again from zero; only downloads continue.
- **Upload speed** is about 200 MB/s per file, limited by computing the hash. That is faster than a gigabit network.
- **Early refusals:** if the size limit or a full disk stops an upload partway, a browser may report a broken connection instead of the reason. The page checks the size before sending, which avoids the common case.
- **File names:** a `+` in `?name=` means a space, so send `%2B` for a real plus. The server sends the exact original name, but browsers may change some characters when saving (Firefox turned `"` and `%` into `_`).

I also added two things you didn't ask for: the list refreshes every 5 seconds so colleagues' uploads appear, and `GET /api/limits` lets the page refuse oversized files up front.
