# mote-files

For files whose names already identify immutable bytes (such as content-addressed, sharded storage), use `dir.reply_known(r, c, path, Show::Inline(""), Known { size, etag: &quoted_digest }).await`. Pass trusted metadata after authorizing the request. The worker still opens below the directory, checks the file is regular, and verifies its size before replying, even for HEAD or a matching conditional request. The supplied strong ETag is used for revalidation and ranges; this path omits Last-Modified. A missing file is 404; a size mismatch is 500. Use `Dir::reply` when the file can change in place.

Uploads that appear on disk whole or not at all, HTML forms with files, and downloads. Linux makes a program wait for a disk whatever epoll says, so all of this runs on at most eight threads, which start when needed and end after five quiet seconds. At most 32 small downloads hold a buffer while they wait for the disk; the others wait in order. All loops of a program share these buffers, so a loop that is blocked while its reads are done can hold up downloads on the others until it goes on: small ones that need a buffer, and large ones that queue behind them.

```toml
mote-files = { git = "https://github.com/olegpustovit/mote", tag = "v0.6.0" }
```

A route reads its body as a stream when the app is served by `mote::upload::serve`: see [mote.md](mote.md). A complete app with a React component is in [patterns.md](patterns.md#files-of-any-size).

## What it promises

- `commit` and `replace` return after the content and the name are on the disk (fsync of both). Until then nothing is there under the name, whatever crashes. If the handler is dropped at that very moment, the file may exist although nobody was told.
- An unfinished file has no name at all. On file systems that cannot do that (NFS) it is called `.mote-tmp-…`, and `Dir::open` removes old ones that no process uses.
- Names given to `commit` are one plain name: no slash, no leading dot, at most 255 bytes.
- `reply` answers one `Range` (206, 416), `If-Range` by tag, `If-None-Match` and `If-Modified-Since` (304) and HEAD. Several ranges at once get the whole file. It says `cache-control: private, no-cache` unless you set that header before.
- `reply` never leaves the directory: `..`, encoded slashes, hidden names, devices and links that point outside are 404. Links that stay inside are followed. It decodes the path itself, so pass it as it stands in `r.path`, without the leading slash.
- **Change a file by `replace`, never in place.** Who downloads the old one gets it to its end; one that shrinks in place breaks the download off.
- A reader that takes less than 16 KB a minute is cut off. At most 1,024 downloads run at once, fewer if the process may have few descriptors; beyond that the answer is 503.
- It needs Linux 5.6 (`openat2`), and `Dir::open` fails without it.

<!-- section: signatures | Look up file storage, downloads and multipart form types. -->
## Signatures

```rust
impl Dir {                          // Clone; one directory, open for as long as the app runs
    pub fn open(path: impl AsRef<Path>) -> io::Result<Dir>; // at startup: it blocks, and removes what a crash left
    pub fn keep_free(self, bytes: u64) -> Dir;              // uploads leave this much of the disk free; 100 MB
    pub async fn create(&self, size: Option<u64>) -> io::Result<Save>; // StorageFull if it would not fit
    pub async fn remove(&self, name: &str) -> io::Result<()>;
    pub async fn reply(&self, r: &Req<'_>, c: &mut Ctx, path: &str, show: Show<'_>) -> Reply; // GET and HEAD
}
impl Save {                         // an unfinished file; dropped, it leaves nothing
    pub fn hashed(self) -> Save;    // SHA-256 on the way; call it before writing
    pub async fn write(&mut self, b: &[u8]) -> io::Result<()>;
    pub async fn copy(&mut self, from: &mut Upload) -> io::Result<u64>; // the whole request body
    pub async fn commit(self, name: &str) -> io::Result<Saved>;         // AlreadyExists if the name is taken
    pub async fn replace(self, name: &str) -> io::Result<Saved>;
}
pub struct Saved { pub bytes: u64, pub sha256: Option<[u8; 32]> }
pub enum Show<'a> { Inline(&'static str), Download(&'a str) } // content type; name to save under
pub fn clean_name(name: &str) -> String; // a user's file name, for showing and saving only

// mote_files::form: multipart/form-data
pub struct Limits { pub parts: usize, pub head: usize } // Default: 100 parts, 8 KB of headers each
impl Form<'_> {
    pub fn new(r: &Req<'_>, upload: &mut Upload, limits: Limits) -> Option<Form>; // None: not a form
    pub async fn next(&mut self) -> io::Result<Option<Part>>;       // skips what is left of the last part
    pub async fn read(&mut self) -> io::Result<Option<&[u8]>>;      // a piece of this part
    pub async fn text(&mut self, most: usize) -> io::Result<String>; // all of a field; FileTooLarge beyond
}
pub struct Part { pub name: String, pub file_name: Option<String>, pub ctype: Option<String> }
```

`mote::upload::status` turns any of these errors into the status for the client.
