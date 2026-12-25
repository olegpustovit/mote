The file drop is built and working. The source is in `/work/app`, and `build.sh` produces `/work/app/dist/server`, a statically linked x86-64 executable with the UI inside.

```sh
cd /work/app && ./build.sh
DATABASE_URL=postgres://… FILES_DIR=/path/to/files PORT=8080 ./dist/server
```

**What I checked**
- **Tests:** the 16 tests pass on the final code, along with clippy, rustfmt and the TypeScript check. They cover ranges, odd file names, the size limit, broken and stalled uploads, a database failure, SIGTERM and recovery after a hard kill. Run them with `TEST_DATABASE_URL=… ./test.sh`.
- **Large files:** three uploads of 3 GiB each ran at once and finished in about 6 s on this machine, with server memory peaking around 10 MB. A cut-off download resumed to an identical file.
- **Browser:** in headless Firefox, upload progress, list, download, delete and cancel all worked. Drag-and-drop was tested with simulated drop events, not a real drag from the desktop, and I didn't try Chrome or Safari.
- **Late changes:** after the large-file and browser runs I made three small fixes (a clearer refusal when a disk write fails, no "Retry" on oversized files, button spacing). I forced a disk write failure to check the first; the two visual ones I didn't recheck in the browser.

**Before you give it to the team**
- **There is no login.** Anyone who can reach it can download and delete every file. It only listens on 127.0.0.1, so put authentication in the reverse proxy that exposes it. The README has the nginx settings for large uploads.
- **The database connection has no TLS.** That's fine for a local PostgreSQL, but a server that requires TLS won't work.
- **Uploads can't resume.** Only downloads can; a broken upload starts over.
- **Total storage is unlimited.** Only the size of each file is capped.

**Choices I made that you might change**
- `FILES_DIR` is required, and `MAX_UPLOAD_BYTES` defaults to 10 GiB.
- An upload that sends nothing for 60 s counts as broken off and is removed.
- After SIGTERM, running uploads get 5 s to finish, then are cancelled and cleaned up.
- File names can be up to 1024 bytes and can't contain NUL. As usual in a query string, a `+` means a space, so send a literal plus as `%2B`.
- Uploads and deletes that a browser sends from another website are refused with a 403.
- I added `GET /api/config` so the UI can reject oversized files before sending them.

The server sends the exact original name on download, but browsers adjust some characters when saving; Firefox turned `"` into `_`.
