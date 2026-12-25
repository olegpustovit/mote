The file drop is built and working. The source is in `/work/app`, and `/work/app/build.sh` produces `/work/app/dist/server`, a 2.4 MB static x86-64 executable with the UI inside.

**What I checked**
- **Test suite:** `test.sh` passed from a clean tree, including lint, type check, unit tests, and 12 tests that run the real server against PostgreSQL. Those cover broken and stalled uploads, SIGTERM and SIGKILL during an upload, ranges, the size limit, awkward file names and a database failure.
- **Large files:** three 3 GiB uploads at once took 7 s on this machine, peak memory was under 10 MB, and the checksums matched. A download cut off at 1 GB resumed to an identical file.
- **Browser:** in headless Firefox, drop, file picker, progress, download and delete all worked. The drop was simulated in the page, so try one real drag from your desktop. I didn't test Chrome or Safari.

**Before your team uses it**
- **There is no login.** Anyone who can reach it can download and delete everything. It listens only on 127.0.0.1, so put a reverse proxy with authentication and TLS in front.
- **Proxy settings:** nginx rejects anything over 1 MB by default. The settings you need are in `README.md`.
- **Interrupted uploads start over.** Downloads can resume, but a 5 GB upload that drops has to be sent again.
- **Database connection:** it doesn't support TLS to PostgreSQL. If your database requires it, that needs adding.

**Choices I made where you didn't specify**
- `FILES_DIR` is required, and `MAX_UPLOAD_BYTES` defaults to 10 GiB.
- An upload that sends nothing for 60 s counts as broken off and is removed.
- On SIGTERM, transfers get 5 s to finish. Then unfinished uploads are removed with a 503 and downloads are cut off.
- In `?name=`, a `+` means a space, so send `%2B` for a real plus.
- Browsers may change some characters when saving: Firefox turned `"` into `_`. The server still sends the exact original name.
- I added `GET /api/config`, so the UI can refuse an oversized file before sending it.

The full-disk response (507) is the one path I didn't test.
