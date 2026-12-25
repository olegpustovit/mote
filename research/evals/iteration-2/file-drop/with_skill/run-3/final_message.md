The file drop is built and working. The source is in `/work/app`, and `./build.sh` leaves a 1.1 MB static executable at `app/dist/server` with the UI inside. Besides `DATABASE_URL` and `PORT`, it needs `FILES_DIR`, and `MAX_UPLOAD_BYTES` defaults to 10 GiB.

**What I checked**
- **Tests:** format, clippy, the SQL check and 11 tests pass, and the tests passed 25 runs in a row.
- **Large files:** three 3 GB files uploaded at once arrived with matching checksums, in 15–22 s over localhost, with the server using about 1 MB of memory.
- **Failures:** a cut download resumed to an identical file, over-limit uploads got a 413, and a killed upload left nothing behind.
- **SIGTERM:** with transfers running, the server stopped in about 4 s. The unfinished upload got a 503 and left nothing.
- **Browser:** in headless Firefox, drag and drop (simulated events), progress, download and delete worked, and an HTML file downloaded instead of opening.

**Before your team uses it**
- **There is no sign-in.** Anyone who can reach it can download and delete everything, so put it behind a proxy that authenticates. The README has the settings nginx needs for large uploads.
- **Not every error is JSON.** A malformed request, headers over 16 KB or more than 256 simultaneous uploads get the right status with an empty body. The web server library does that before my code runs.
- **Some 413s may not arrive.** A script that sends an oversized file without waiting for the server's go-ahead may see a dropped connection instead. The web page checks the size first.
- **Uploads can't resume.** A broken one starts again from the beginning; only downloads continue.

**Choices I made**
- **Framework:** it runs on `mote`, a small single-threaded Rust engine, not the usual Tokio and axum. Building it needs access to that GitHub repository.
- **Names:** a `+` in `?name=` means a space, so send a real plus as `%2B`. Names are limited to 1024 bytes. The server sends the exact original name back, though browsers may adjust it when saving (Firefox saved `100%.csv` as `100_.csv`).
- **Extras:** I added `GET /api/config` so the page knows the size limit, and writes coming from other websites are refused with a 403.
