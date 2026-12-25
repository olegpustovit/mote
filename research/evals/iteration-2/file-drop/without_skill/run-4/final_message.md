The file drop is built and working. The source is in `/work/app`, and `./build.sh` produces `app/dist/server`, a static 3 MB executable with the UI inside.

**What I checked**
- **Tests:** `./test.sh` passes (type check, lint, unit tests, and 11 tests that run the real server). A build from a clean copy of the source also works.
- **Large files:** three 3 GB uploads at once took 7.5 s on this machine, with matching SHA-256s and peak memory of 25 MB. A download cut off partway resumed to an identical file.
- **Failures:** a killed upload, a stalled one, an over-limit one, a server killed mid-upload and a database outage during an upload all ended with nothing left over. After a server kill the cleanup happens at the next start, and after a database outage once the database is back.
- **UI:** in headless Firefox, drag and drop (simulated events), progress, cancel, download and delete worked with no console errors. After that run I hid the "Retry" button for too-large files, and didn't recheck that in the browser.
- **Not tested:** a full disk, and running behind a reverse proxy.

**Before your team uses it**
- **There is no login.** Anyone who can reach it can download and delete everything. It only listens on 127.0.0.1, so put it behind a proxy that signs people in.
- **The proxy needs settings for big files.** For nginx that is `client_max_body_size 0; proxy_request_buffering off;`.
- **The database connection has no TLS.** A PostgreSQL server that requires TLS will refuse it. If yours does, I can add it.
- **Total storage is unlimited.** `MAX_UPLOAD_BYTES` caps each file, not the whole folder.

**Choices I made that you might change**
- `MAX_UPLOAD_BYTES` defaults to 10 GiB if unset.
- An upload that sends nothing for 60 s is dropped.
- On SIGTERM, running transfers get 5 s before being cut, so shutdown takes about 6 s; when idle it stops at once.
- File names can be up to 1024 bytes, and the only character refused is the zero byte.
- A `+` in `?name=` means a space, as in web forms; a real plus is sent as `%2B`.
- I added `GET /api/config` so the UI can refuse an oversized file before sending it.

The settings and API are described in `app/README.md`.
