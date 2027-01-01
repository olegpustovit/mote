# mote

`mote docs api mote` lists every public item. The engine provides an epoll loop per thread, an HTTP/1.1 server and client, JSON, logging and settings. Linux only. Run the server behind a reverse proxy that handles TLS.

```toml
mote = { git = "https://github.com/olegpustovit/mote", tag = "v0.7.3" }
```

## Serve an app

Load settings with `conf::load("APP_", ..)`. Bind the listener before reporting ready, then call `http::serve_on` in `rt::run`. Match `(r.method, r.path)`. Paths and queries are still percent-escaped. `r.body` holds the request bytes. Return a `Reply` with `Body::Static`, `Body::Out` (bytes in `c.out`) or `Body::Stream`. For a streaming reply, move `c.stream()` into a `Body::Stream` future and await each `Out::send`. Return when the client goes away or the runtime drains. See `mote docs mote streams`. For larger bodies use `upload::serve_on` with a limit for each route. An unfinished upload closes its connection if you reply early.

Read an object with `json::object`, checking fields, sizes and ranges. Strings without escapes borrow from the body. Write to `c.out` with `json::str` and `json::num`. Add punctuation and literals as bytes. Read `mote docs mote json` for a complete example.

## State and work

Keep durable state in PostgreSQL. Broadcast invalidations with a static `Topic` within the process or a PostgreSQL `Feed` per channel per loop across app copies. Reload from PostgreSQL on each event and reconnect. Topics keep only the latest value. A Feed sends an initial hint after LISTEN and another after reconnect. Treat either as a signal to read the current view.

For transient messages that must arrive in order, use `rt::Broadcast<T>`: `let ring = rt::Broadcast::new(96.try_into().unwrap(), 448 * 1024);`. Save `let mut cursor = ring.seq();` for each reader; `ring.publish(message, bytes)` inserts once and shares the message across readers. `ring.try_next(&mut cursor)` reads immediately; `ring.next(&mut cursor, &out).await` also waits and ends on disconnect or drain. Lag reports `Lagged { missed }` and advances the cursor to just before the oldest retained message. Reload durable state, retry from the oldest retained message, or disconnect as appropriate. The ring bounds retained entries and their supplied cost, not memory held by readers after they take an `Arc`.

Blocking work stops all requests on its loop. Use `rt::blocking` for CPU-heavy work. Release a `RefCell` borrow or a `Mutex` guard before `.await`. If you opt in to several loops, move shared limits, pending steps and state out of `thread_local!` and into a static `Mutex`. `serve_on` stays on one loop. Read `mote docs mote cores` before using `serve_loops`.

## Shutdown and secrets

On SIGTERM or SIGINT the server drains accepted work, stops accepting and closes idle connections. Requests in progress and holders of `rt::live()` have up to four seconds by default. Call `rt::shutdown_grace(30)` before `rt::run` to change this for the whole group. `rt::stop()` requests the same shutdown. A request racing the closure of an idle connection can be lost. Retry on a new connection only if safe. An unsized stream defaults to `Cache-Control: no-store` unless the handler sets its own policy with `Ctx::header` or `Reply::extra`. A stream ends when its future returns or the connection is lost. `Topic::next` returns `None` when the browser leaves or draining begins. A custom stream must stop waiting when draining starts. `rt::spawn` alone gives no shutdown guarantee. Put work that must survive a restart in a PostgreSQL job in the same transaction as the write.

Request logs include the path, without the query. Use `log::paths` before serving to redact secrets or omit the path. Prefer a fragment redeemed via a POST body. Keep secrets out of app and proxy logs. Request lines may be lost at the end of a killed process. Use `log::event` for immediate events without credential fields. The optional `scrub` feature wipes reused request, reply and database buffers. It does not wipe streamed uploads, response headers, strings you own or memory left behind by growing buffers.

For upstream calls, the `server` section has deadlines, response limits and disconnect handling.

<!-- section: signatures | Look up HTTP, upload, client, JSON, runtime and settings types. -->
## Signatures

```rust
// mote::rt
pub fn run(main: impl Future<Output = ()> + 'static) -> io::Result<()>; // until SIGTERM or SIGINT
// Opts in to more than one loop before run (default 1, at most 64).
pub fn loops(most: usize);
pub fn running() -> usize;          // loops running now, a new one shortly before it takes connections
pub fn current() -> u32;            // task ID, same loop only
pub fn wake(id: u32);               // same loop only
pub fn spawn(f: impl Future<Output = ()> + 'static);
pub async fn sleep(d: Duration);
pub async fn timeout<T>(d: Duration, f: impl Future<Output = T>) -> io::Result<T>; // drops f after d: TimedOut
pub async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> io::Result<T>; // 16 at a time
pub fn shutdown_grace(seconds: u32); // before run; 1–60 s, default 4 s
pub fn stop();                     // request shutdown of the calling loop's group
pub fn draining() -> bool;          // shutdown has begun
pub fn live() -> Live;              // while held, shutdown waits (default 4 s)
impl Topic {                        // process-wide latest value
    pub const fn new() -> Self;
    pub fn publish(&self, m: &[u8]);
    pub fn seq(&self) -> u64;
    pub async fn next(&self, seen: &mut u64, out: &http::Out) -> Option<Arc<[u8]>>;
}
impl Io {                           // a non-blocking socket
    pub async fn connect(a: SocketAddr) -> io::Result<Io>;
    pub async fn read(&self, b: &mut Vec<u8>, secs: u32) -> io::Result<usize>; // appends; 0 is closed
    pub async fn write(&self, a: &[u8], b: &[u8]) -> io::Result<()>;
    pub fn connect_unix(path: &Path) -> io::Result<Io>;
}

// mote::test
pub fn address() -> SocketAddr;     // process-specific loopback address and a free port

// mote::http
pub async fn serve<H: AsyncFn(&Req<'_>, &mut Ctx) -> Reply>(addr: &str, h: &'static H) -> io::Result<()>;
pub async fn serve_with_limits<H: ..>(addr: &str, limits: Limits, h: &'static H) -> io::Result<()>;
pub async fn serve_on<H: AsyncFn(&Req<'_>, &mut Ctx) -> Reply>(listener: std::net::TcpListener, limits: Limits, h: &'static H) -> io::Result<()>;
pub async fn serve_loops<H: AsyncFn(&Req<'_>, &mut Ctx) -> Reply + Sync>(listener: std::net::TcpListener, limits: Limits, h: &'static H) -> io::Result<()>;
pub struct Limits { pub body_bytes: usize, pub request_time: Duration } // Default: 1 MB, 10 s
pub struct Req<'a> { pub method: &'a str, pub path: &'a str, pub query: &'a str, pub body: &'a [u8], .. }
impl<'a> Req<'a> {
    pub fn header(&self, name: &str) -> Option<&'a str>;                                   // the first of that name
    pub fn headers(&self, name: &str) -> impl DoubleEndedIterator<Item = &'a [u8]>;        // all of them
    pub fn fields(&self) -> impl Iterator<Item = (&'a [u8], &'a [u8])>;                    // every header line
}
pub struct Ctx { pub out: Vec<u8>, pub head: Vec<u8>, pub upload: Upload, .. }
impl Ctx {
    pub fn header(&mut self, name: &str, value: &str); // adds a response header
    pub fn peer(&self) -> Option<IpAddr>;              // the other end: the proxy. For the visitor see mote-auth
    pub fn stream(&self) -> Out;
    pub fn stream_to_completion(&mut self) -> Out; // started stream keeps running if the client leaves
    pub fn stream_sized(&self, length: u64) -> Out;    // states the length; the connection is kept
    pub async fn while_connected<T>(&self, f: impl Future<Output = T>) -> Option<T>; // None: the client left
}
impl Out {                          // only inside the Body::Stream future
    pub async fn send(&self, d: &[u8]) -> io::Result<()>; // one chunk
    pub fn closed(&self) -> bool;
}
pub struct Reply { pub status: u16, pub ctype: &'static str, pub extra: &'static str, pub body: Body }
pub enum Body { Out, Static(&'static [u8]), Stream(Stream) } // Out: what is in Ctx::out
pub type Stream = Pin<Box<dyn Future<Output = io::Result<()>>>>;

// mote::upload: bodies read piece by piece, for routes that choose it. Needs the feature "upload", which mote-files turns on
pub async fn serve<H: ..>(addr: &str, limits: Limits, take: fn(&Req<'_>) -> Take, h: &'static H) -> io::Result<()>;
pub async fn serve_on<H: AsyncFn(&Req<'_>, &mut Ctx) -> Reply>(listener: std::net::TcpListener, limits: Limits, take: fn(&Req<'_>) -> Take, h: &'static H) -> io::Result<()>;
pub async fn serve_loops<H: AsyncFn(&Req<'_>, &mut Ctx) -> Reply + Sync>(listener: std::net::TcpListener, limits: Limits, take: fn(&Req<'_>) -> Take, h: &'static H) -> io::Result<()>;
pub enum Take { Whole(usize), Stream(u64) } // as Req::body, or by Ctx::upload; at most so many bytes
pub struct Limits { pub request_time: Duration, pub at_once: usize, pub pace: (u64, Duration) } // 10 s, 256, 16 KB per 20 s
impl Upload {                       // Ctx::upload
    pub fn len(&self) -> Option<u64>;                                 // None: chunked
    pub async fn next(&mut self) -> io::Result<Option<&[u8]>>;        // None: complete
    pub async fn read(&mut self, b: &mut Vec<u8>) -> io::Result<usize>; // appends to spare room; 0: complete
    pub fn error(&self) -> Option<io::Error>;                         // why reading failed, if it did
}
pub fn status(e: &io::Error) -> u16;                                  // 400, 408, 409, 413, 503, 507, else 500
pub async fn relay<W: Wire>(w: W, head: &[u8], upload: &mut Upload) -> io::Result<Response<W>>; // to another service
pub fn hand_back<W: Wire + 'static>(c: &Ctx, from: Response<W>) -> Stream; // its reply as a Body::Stream
// mote::memory
pub fn limit(bytes: usize); // for all request bodies and unsent replies together; 32 MB unless set

// mote::client
pub async fn dial(host: &str, port: u16) -> io::Result<Io>;
pub async fn send<W: Wire>(w: W, req: &[u8]) -> io::Result<Response<W>>; // W: Io or mote_tls::Tls
pub async fn send_with_head_limit<W: Wire>(w: W, req: &[u8], bytes: usize) -> io::Result<Response<W>>; // lower the 64 KiB total for all response heads, including 1xx
pub async fn send_with<W: Wire>(w: W, head: &[u8], body: &[u8]) -> io::Result<Response<W>>; // a large body, not copied
pub struct Response<W> { pub status: u16, .. }
impl<W: Wire> Response<W> {
    pub fn header(&self, name: &str) -> Option<&str>;        // the first of that name, in any case
    pub fn length(&self) -> Option<u64>;                     // of the rest of the body, if known
    pub fn limit(self, bytes: u64) -> Self;                  // a longer body is an error, FileTooLarge
    pub async fn next(&mut self) -> io::Result<Option<&[u8]>>;
}

// mote::hash
pub fn sha256(input: &[u8]) -> [u8; 32];
pub fn hmac_sha256(key: &[u8], input: &[u8]) -> [u8; 32];
impl Sha256 { pub fn update(&mut self, b: &[u8]); pub fn finish(self) -> [u8; 32]; } // Default

// mote::json
pub fn str(out: &mut Vec<u8>, s: &[u8]);             // quoted and escaped
pub fn num(out: &mut Vec<u8>, n: i64, width: usize); // zero-padded to width
pub fn rfc3339(out: &mut Vec<u8>, unix_micros: i64);
pub fn object<'a>(body: &'a [u8], f: impl FnMut(&str, Val<'a>) -> bool) -> Option<()>;
pub fn array<'a>(body: &'a [u8], f: impl FnMut(Val<'a>) -> bool) -> Option<()>; // elements
pub enum Val<'a> { Str(Cow<'a, str>), Num(&'a str), Bool(bool), Null, Raw(&'a str) } // Raw: nested

// mote::log
pub fn event(level: &str, msg: &str, fields: &[(&str, F)]); // one JSON line on stderr
pub enum F<'a> { S(&'a str), N(i64) }

// mote::conf
pub fn load<T>(prefix: &str, f: impl FnOnce(&mut Env) -> T) -> Result<T, Error>; // prefix "": names as they are
pub fn load_from<T>(prefix: &str, get: &dyn Fn(&str) -> Option<OsString>, f: impl FnOnce(&mut Env) -> T) -> Result<T, Error>;
impl Env<'_> {                                                  // empty counts as unset
    pub fn text(&mut self, name: &str) -> &'static str;          // required
    pub fn text_or(&mut self, name: &str, default: &'static str) -> &'static str;
    pub fn opt(&mut self, name: &str) -> Option<&'static str>;
    pub fn secret(&mut self, name: &str) -> Secret;             // .expose() to read it
    pub fn secret_opt(&mut self, name: &str) -> Option<Secret>;
    pub fn parse<T: FromStr + Default>(&mut self, name: &str) -> T;
    pub fn parse_or<T: FromStr>(&mut self, name: &str, default: T) -> T;
    pub fn fail(&mut self, name: &str, why: &str);
}

// mote::count, with the "count" feature: counts every heap allocation, for budgets
pub fn allocations() -> u64;
pub fn bytes() -> u64;                                               // allocated and not freed yet: rising in a quiet app, it is a leak
```

<!-- section: server | Check framing, deadlines, logging, proxy behavior and resource limits. -->
## What the server does and refuses

- A request the engine refuses (400, 408, 411, 413, 431, 503) never reaches the handler; the reply has that status and an empty body.
- `r.path` and `r.query` are as the client sent them: percent-escapes are not decoded.
- A handler that panics loses its connection without a reply, and `task panicked` is logged. The app goes on.
- On SIGTERM or SIGINT the server answers the connections already waiting in the listener's queue, stops accepting and closes idle connections; requests under way and holders of `rt::live()` have 4 s by default; `Topic::next` returns None, so streams end; then `rt::run` returns. A task from `rt::spawn` that holds no `live` guard is dropped where it waits.
- A request that a client sends in the instant its idle connection closes can be lost at a stop, as with any HTTP/1.1 server. A client or proxy may repeat it on a new connection if that is safe.
- Call `rt::stop()` from any running loop to request the same group shutdown as SIGTERM. `rt::draining()` becomes true on a later turn.
- Request logs include the path, status and time by default. The path excludes the query string, as it did in v0.3.2. The lines of requests handled in the same turn of the runtime share one write, at the end of the turn; `log::event` writes at once, after the requests before it. A process that is killed can lose the request lines of its last turn, so log what must not be lost, such as the fact that a token was issued, with `log::event` before the reply. Nothing waits for the reader of standard error: while it is stuck, lines are dropped, and the first one that fits again is `log lines dropped` with their number.
- Call `log::paths(f)` once before serving to replace request paths in the engine's logs on every loop. It passes the path without the query to `f` and omits the field if `f` returns an empty string. With a mapper installed the engine logs the file, line and column of panics and the error kind for cut-short replies, since the text of either could quote the request target. App calls to `log::event` keep their own fields.
- For reset or invite links with a secret in the path, install a path mapper before serving. Use a URL fragment or request body for the secret where possible. A page can read the fragment and submit the secret in a POST body.

  ```rust
  mote::log::paths(|path| {
      if path.starts_with("/reset/") { "/reset/:token" }
      else if path.starts_with("/invite/") { "/invite/:token" }
      else { path }
  });
  ```
- Call `c.quiet()` in a handler to omit its request line when the reply status is below 400. Errors are still logged.
- At most 4,096 connections, and at most three quarters of the descriptors the process may open; it raises its own soft limit (`ulimit -n`). The last 64 connections get one second to send one request and no stream, so health checks are answered while live clients hold the rest. A request head is at most 16 KB and 48 fields (431), a body 1 MB (413), and the whole request must arrive within 10 s; `serve_with_limits` changes the last two. A chunked request body is refused (411), as is any framing a proxy could read differently, and an HTTP/1.1 request without `Host` (400).
- Request bodies and replies that the client has not taken yet share 32 MB in all connections together; `memory::limit` changes that, and it is never less than two of the largest bodies. A request that does not fit gets 503 with `Retry-After`, and a client whose reply does not fit has one second to take it. Buffers of 8 KB or less are not counted, so small requests go on: at worst 4,096 connections hold another 32 MB in those. What a handler allocates itself is not counted.
- With `upload::serve` each route chooses its limit from the head of the request, and chunked bodies are accepted, in one strict form. A body taken as a stream has no fixed total time: it must bring 16 KB in each 20 s spent waiting for the client. `Expect: 100-continue` is answered when the handler first reads. A reply sent before the body was read to its end closes the connection. More than `at_once` streamed bodies get 503. At shutdown a body has until one second before the grace period ends (three seconds by default). `relay` ends as soon as the service answers or closes, also while the client is slow, and as soon as the client leaves; `c.upload.error()` is None when it was the service. A body taken whole counts towards the 32 MB, so a route that takes more than that needs a higher `memory::limit`; a streamed one does not, and holds up to 64 KB at a time.
- `HEAD` gets the headers without the body.
- A client has left when it ends its side of the connection. That drops a `Body::Stream` (unless started with `Ctx::stream_to_completion`), and a future inside `while_connected`; what else it sends, such as a pipelined request, does not. Caddy and nginx close their connection to the app as soon as the browser closes its own or ends its sending side, never send the next request early, and do not close while the browser waits. A script that sends a request and then ends its sending side (`nc -N`) counts as gone. nginx reports nothing with `proxy_ignore_client_abort on`.
- A reply from another service may be silent for 60 s before its head and 120 s between two pieces, and has no other limit: a service that sends a byte a minute holds the call for ever. Put `rt::timeout` around the whole call and `Response::limit` on the reply unless it is a stream that you hand on.
- After DNS lookup, `client::dial` tries the addresses in resolver order, giving each an equal share of five seconds in 100 ms ticks, with at least one tick per address. If all fail, it returns the last attempt's error. Rounding and the one-tick minimum can take the total past five seconds with many addresses. Use `rt::timeout` to bound the whole call, including DNS.

With `Take::Stream`, check authentication or other head-only policy first. Then `let body = c.upload.collect(max_bytes).await?;` collects the remaining bytes as a slice and charges large allocations to the shared request budget until the result is dropped. To send the bytes to a blocking worker without copying, use `let bytes = body.take_bytes();` on a mutable result. Keep the emptied `body` on its loop until the worker finishes, even if the client leaves. Dropping the wait does not stop a running worker. Pass `&r.with_body(&body)` to a whole-body handler without copying the bytes. This keeps the original headers, including the original transfer framing. It refuses an oversized declared length before reading or sending 100 Continue; a body that exceeds the limit is 413, and an exhausted shared budget is 503 (via `upload::status`).

With mote's `client-pool` feature, keep a `client::Pool<Io>` (or `client::Pool<mote_tls::Tls>`) in app state, one per origin and dial policy. Send one complete HTTP/1.1 request with `Host` and a length for a body; leave out `Connection: close` to allow reuse.

```rust
let mut response = pool.send(request, async || client::dial(host, port).await).await?.limit(8192);
while let Some(bytes) = response.next().await? { consume(bytes); }
response.recycle();
```

Only one connection remains idle for up to five seconds. Concurrent misses dial their own sockets; an unfinished, failed, or nonpersistent response closes instead. The closure runs only on a miss, including a peer already gone before sending. Errors after a write is attempted are returned without replay: not getting a response does not prove that the server did not handle the request.

If the operation is safe even if the server handles it twice, use `Pool::send_repeatable` with a reusable async dialer. It retries once on a fresh connection after a reused connection closes or resets while reading with no response bytes. After a failed write it reads the head before deciding, so a refusal is not hidden. It does not retry timeouts, interim or partial replies, rejected requests, or failures on the fresh connection. Put the same overall timeout around both attempts.
- Running sleeps and timeouts are kept in a sorted list. Starting and dropping one costs up to 0.2 µs among 100 others, under 1 µs among 1,000 and up to 14 µs among 10,000. One that is dropped leaves nothing behind.
- There is no router: match on `(r.method, r.path)`; take an id with `r.path.strip_prefix("/api/items/")`. `r.query` is the text after `?`.
- `json::object` reads one object and refuses anything else (None, also when `f` returns false). Numbers arrive as text, `Val::Num(n)` then `n.parse()`; a nested object or array as `Val::Raw`, to pass to `object` or `array` again; a repeated name is passed each time. Nesting beyond 128 levels is refused. To write, `json::str` and `json::num`; `null`, `true` and the punctuation are bytes you append.
- `conf::load("APP_", ..)` reads `APP_<NAME>`; with `""` it reads names as they are (`DATABASE_URL`, `PORT`). An empty value counts as unset, and the error lists everything that is wrong at once.

<!-- section: cores | Opt in to more HTTP loops and share state safely. -->
## Using several cores

Apps start with one loop by default. To opt in to more, follow these steps.

1. Move limits, pending steps and shared state from `thread_local!` into a `static NAME: Mutex<T>`. Use `LazyLock` if initialization needs to run code. Release the lock before `.await`.
2. Set the maximum number of loops before `rt::run`. Apps with a PostgreSQL pool call `mote_pg::loops(n)`. Other apps call `mote::rt::loops(n)`.
3. Pass the bound listener to `http::serve_loops` or `upload::serve_loops`. The handler must be `Sync`. Its futures stay on their loop once started.

`serve_on` serves on one loop regardless of `rt::loops`, even when the runtime also has job workers.

A handler that holds the only loop for 3 ms or longer does not start a second loop the first time. When it happens again within three seconds, it does. So does a tenth of a second of work without a rest. Long waits for a CPU that other processes hold count as neither.

Once several loops run on a machine busy with other processes, more may start or stay open longer than the load needs. Their memory is freed when the machine is calmer.

<!-- section: rules | Tune request futures, the blocking pool and buffer scrubbing. -->
## Rules

- An app that handles credentials can turn on the feature `scrub`: the engine then wipes its request, reply and database buffers when it is done with them. It does not reach what a growing buffer leaves behind, headers set with `Ctx::header`, streamed uploads, the contents of files sent with `mote-files` or your own strings.
- A blocking call stops every request on its loop. With one loop, it stops every user. Send CPU-heavy work to `rt::blocking`. It runs up to 16 calls at a time across the process and queues the rest in order; one whose future is dropped before its turn never runs. The last thread waits 250 ms for more, so calls that follow each other share it; wipe secrets inside the call, because its stack stays that long.
- Never hold a `RefCell` borrow across an `.await` or a call into user code.
- Broadcast with a static `Topic`, or use PostgreSQL notifications and one `Feed` per loop across app copies. Keep durable state in PostgreSQL.
- Each request under way takes as much memory as the largest route, a small read too, because all routes are one future. Up to 8 of these are kept for the next requests: above 4 KB until a second passes without work, smaller ones until the last connection closes. So put the `.await` of a rare branch with much state in a box: `Box::pin(ask_ai(r, c)).await`. That is one allocation for each such request and none for the others. `mote check` names futures above 4 KB (`future-size-threshold` in clippy.toml) with file and line. It does not see what the outermost handler itself holds across an `.await`, such as a large array.

<!-- section: json | Read validated strings from a request and write them into a reply. -->
## Borrow and escape JSON strings

`json::object` gives `Val::Str(Cow<'_, str>)`. An ordinary string can borrow from the request bytes. A string with escapes is decoded into owned text. Returning `false` from the callback refuses the object. This example rejects unknown and repeated fields. Append to `c.out` and reply with `Body::Out` in a route.

<!-- file: examples/json_strings.rs -->
```rust
//! Read one string and write it into a JSON reply without interpolating it.
use mote::json::{self, Val};
use std::borrow::Cow;

fn read_name(body: &[u8]) -> Option<Cow<'_, str>> {
    let mut name = None;
    json::object(body, |key, value| {
        if let ("name", Val::Str(text)) = (key, value)
            && name.is_none() && !text.is_empty() && text.len() <= 80 && !text.contains('\0')
        {
            name = Some(text);
            return true;
        }
        false // Reject repeated, unknown or invalid fields.
    })?;
    name
}

fn write_name(out: &mut Vec<u8>, name: &str) {
    out.extend_from_slice(br#"{"name":"#);
    json::str(out, name.as_bytes());
    out.push(b'}');
}

#[test]
fn borrowed_and_escaped_strings() {
    assert!(matches!(read_name(br#"{"name":"Ada"}"#), Some(Cow::Borrowed("Ada"))));
    let input = br#"{"name":"Ada\n\"B\""}"#;
    let name = read_name(input).unwrap();
    assert!(matches!(&name, Cow::Owned(s) if s == "Ada\n\"B\""));
    let mut out = Vec::new();
    write_name(&mut out, &name);
    assert_eq!(out, input);
    assert_eq!(read_name(br#"{"name":"a","name":"b"}"#), None);
}
```

<!-- section: runtime | Wait for local work and finish bounded cleanup during shutdown. -->
## Wake tasks and drain the runtime

`rt::current()` identifies the running task on its own loop. Use `rt::wake(id)` only on that loop, and only while the original task still owns that ID. A waiter in a reusable primitive must unregister on completion or cancellation. For a cross-thread wake, clone the polling context's `Waker`.

`rt::spawn` runs a future on the current loop. It can hold local state such as `Rc`. Use `rt::live()` to give short in-flight cleanup the configured grace period during shutdown, and `rt::draining()` to stop starting new work. Shutdown wakes pending runtime tasks. `rt::stop()` requests shutdown of the group on a later turn. A guard cannot make unfinished work durable. Persist jobs that must survive a restart.

A request can wake a background future directly, without PostgreSQL. On one loop, record the worker ID and wake it after updating local state. With several loops, keep a cloned `Waker` from its poll context in synchronized state, update the pending flag and take the waker under the same lock, then wake it after releasing the lock. A wake is only a hint to check for work; persist accepted jobs separately.

A running `rt::blocking` closure does not stop the event loop, and the runtime does not join that thread at shutdown. Dropping its future stops waiting, not the closure or a subprocess it started. Give subprocesses their own deadline, kill and reap them on cancellation, and do not expect dropping `Command` or `Child` to stop a child. Shutdown can finish after four seconds even when a child is still running unless the app or its supervisor cleans it up.

<!-- file: examples/runtime.rs -->
```rust
//! Wake one local waiter, then give cleanup time during shutdown.
use mote::rt;
use std::{cell::Cell, future::poll_fn, rc::Rc, task::Poll};

#[test]
fn local_wake_and_shutdown() {
    let cleaned = Rc::new(Cell::new(false));
    let done = cleaned.clone();
    rt::run(async move {
        let ready = Rc::new(Cell::new(false));
        let signal = ready.clone();
        let waiting = rt::current();
        rt::spawn(async move {
            signal.set(true);
            rt::wake(waiting); // This task and the waiter are on the same loop.
        });
        poll_fn(|_| if ready.get() { Poll::Ready(()) } else { Poll::Pending }).await;

        let guard = rt::live(); // Acquire before spawning so shutdown counts this task.
        rt::spawn(async move {
            let _guard = guard;
            poll_fn(|_| if rt::draining() { Poll::Ready(()) } else { Poll::Pending }).await;
            done.set(true);
        });
        rt::stop(); // draining() becomes true on a later turn.
    }).unwrap();
    assert!(cleaned.get());
}
```

<!-- section: tasks | Wait on shared values, cancel, limit and join tasks, and run child processes. -->
## Tasks together and child processes

Turn on the feature `task` for values to wait on, cancellation, a semaphore and tasks with a result. `process` adds child processes and includes `task`.

```rust
// mote::task, all usable across loops and from rt::blocking, except that a task runs on the loop that spawned it
impl<T> State<T> {
    pub const fn new(value: T) -> Self;
    pub fn read<R>(&self, f: impl FnOnce(&T) -> R) -> R;
    pub fn change<R>(&self, f: impl FnOnce(&mut T) -> R) -> R;                // then everyone waiting looks again
    pub async fn wait<R>(&self, f: impl FnMut(&mut T) -> Option<R>) -> R;     // until f returns something
}
impl Cancel { pub fn new() -> Self; pub fn child(&self) -> Self; pub fn cancel(&self); pub fn is_cancelled(&self) -> bool; pub async fn cancelled(&self); pub async fn run<T>(&self, f: impl Future<Output = T>) -> Option<T>; }
impl Semaphore { pub const fn new(free: usize) -> Self; pub async fn acquire(self: &Arc<Self>) -> Permit; pub fn try_acquire(self: &Arc<Self>) -> Option<Permit>; pub fn free(&self) -> usize; }
pub fn spawn<T: 'static>(f: impl Future<Output = T> + 'static) -> Join<T>;    // dropping Join leaves it running
impl<T> Join<T> { pub fn abort(&self); pub fn is_finished(&self) -> bool; pub async fn join(self) -> Result<T, Lost>; } // Lost::Aborted, Lost::Panicked
pub async fn first<A, B>(a: impl Future<Output = A>, b: impl Future<Output = B>) -> Either<A, B>; // drops the other
pub async fn both<A, B>(a: impl Future<Output = A>, b: impl Future<Output = B>) -> (A, B);

// mote::process
pub async fn output(c: Command, input: &[u8], most: usize) -> io::Result<(ExitStatus, Vec<u8>, Vec<u8>)>;
pub fn spawn(c: Command, pipes: Pipes) -> io::Result<Child>;                  // Pipes { stdin, stdout, stderr }: which ones the app keeps
pub fn unblock(c: &mut Command) -> &mut Command;                              // for a command you start yourself
impl Child { pub stdin: Option<Io>, pub stdout: Option<Io>, pub stderr: Option<Io>; pub fn id(&self) -> u32; pub async fn wait(&mut self) -> io::Result<ExitStatus>; pub fn kill(&mut self) -> io::Result<()>; }
```

Start children here and not with `Command` alone: the loop blocks SIGTERM and SIGINT for its own shutdown, and a child started otherwise inherits that and cannot be asked to stop. In `rt::blocking`, where you start one yourself, call `unblock` on the command first. Dropping a `Child`, or a timeout around `output`, kills the process. One that runs as another user, such as `sudo`, may refuse that; it is then collected when it ends, and the loop does not wait. Its streams are sockets, so a program that opens `/dev/stdout` by name fails.

<!-- file: examples/tasks_together.rs -->
```rust
//! Tasks that wait for one another, and a child process.
use mote::{process, rt, task::{self, Cancel, Either, Semaphore, State}};
use std::{collections::VecDeque, process::Command, sync::Arc, time::Duration};

/// Doubles what comes through a queue with room for two, until told to stop.
async fn worker(queue: Arc<State<VecDeque<u32>>>, stop: Cancel) -> u32 {
    let mut sum = 0;
    while let Some(n) = stop.run(queue.wait(VecDeque::pop_front)).await {
        sum += 2 * n;
    }
    sum
}

#[test]
fn example() {
    rt::run(async {
        let (queue, stop) = (Arc::new(State::new(VecDeque::new())), Cancel::new());
        let worker = task::spawn(worker(queue.clone(), stop.child()));
        for n in 1..=4 {
            // Waits for room, and wakes the worker once it has put something in.
            queue.wait(|q| (q.len() < 2).then(|| q.push_back(n))).await;
        }
        queue.wait(|q| q.is_empty().then_some(())).await;
        stop.cancel();
        assert_eq!(worker.join().await, Ok(20));

        // One at a time. The permit goes back when it is dropped.
        let turns = Arc::new(Semaphore::new(1));
        let permit = turns.acquire().await;
        assert!(turns.try_acquire().is_none());
        drop(permit);

        let slow = rt::sleep(Duration::from_secs(60));
        assert!(matches!(task::first(async { 1 }, slow).await, Either::A(1)));

        // The timeout kills the process if it takes too long.
        let sort = process::output(Command::new("sort"), b"b\na\n", 1 << 20);
        let (status, out, _errors) = rt::timeout(Duration::from_secs(1), sort).await.unwrap().unwrap();
        assert!(status.success() && out == b"a\nb\n");
        rt::stop();
    })
    .unwrap();
}
```

<!-- section: streams | Send stream pieces, detect disconnect and end cleanly at shutdown. -->
## HTTP streams

Return `Body::Stream`. Its future owns the `Out` from `c.stream()` and runs after the response head has been sent. `Out::send` waits for room. Send one piece at a time and propagate errors. Cancelling an unfinished send ends the stream. `Out::closed` reports a gone client or ended stream. The stream future can be dropped on disconnect. Before starting the response, use `Ctx::while_connected` if waiting for upstream work.

`Out::watch` is internal. `Topic::next` uses it while waiting and returns `None` on disconnect or drain. For other waits, recheck `rt::draining()` when polled and return so the engine can end the reply. A normal return allows the engine to finish the chunked body. The test waits for one byte, requests shutdown, and checks that the body ends. For a PostgreSQL-backed event stream, read `mote docs mote-pg live`.

<!-- file: examples/streams.rs -->
```rust
//! An HTTP stream finishes when the runtime drains.
#[test]
fn a_topic_stream_finishes_at_shutdown() {
    use mote::{client, http::{self, Body, Reply}, rt::{self, Topic}};
    use std::{cell::Cell, net::TcpListener, rc::Rc};
    static CHANGES: Topic = Topic::new();
    let at = mote::test::address();
    let listener = TcpListener::bind(at).unwrap();
    let ended = Rc::new(Cell::new(false));
    let observed = ended.clone();
    rt::run(async move {
        rt::spawn(async move {
            http::serve_on(listener, Default::default(), &async |_, c| {
                let out = c.stream();
                Reply { status: 200, ctype: "text/plain", extra: "", body: Body::Stream(Box::pin(async move {
                    out.send(b"!").await?;
                    let mut seen = CHANGES.seq();
                    assert!(CHANGES.next(&mut seen, &out).await.is_none());
                    Ok(())
                })) }
            }).await.unwrap();
        });
        let io = client::dial(&at.ip().to_string(), at.port()).await.unwrap();
        let mut reply = client::send(io, b"GET / HTTP/1.1\r\nhost: localhost\r\n\r\n").await.unwrap();
        assert_eq!(reply.next().await.unwrap().unwrap(), b"!");
        let _guard = rt::live();
        rt::stop();
        observed.set(matches!(reply.next().await, Ok(None)));
    }).unwrap();
    assert!(ended.get());
}
```

<!-- section: example | Copy a complete HTTP server, settings and outbound client test. -->
## Example

<!-- file: examples/mote.rs -->
```rust
//! A server with a JSON route and live updates, settings, logging, and the streaming client.
use mote::{
    client, conf,
    http::{self, Body, Ctx, Reply, Req},
    json::{self, Val},
    log::{self, F},
    rt::{self, Topic},
};
use std::{rc::Rc, time::Duration};

static NEWS: Topic = Topic::new();

fn reply(status: u16, ctype: &'static str, body: Body) -> Reply {
    Reply { status, ctype, extra: "", body }
}

async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply {
    match (r.method, r.path) {
        ("GET", "/healthz") => reply(200, "text/plain", Body::Static(b"ok")),
        ("POST", "/api/greet") => greet(r, c),
        ("GET", "/api/news") => news(c),
        _ => reply(404, "text/plain", Body::Static(b"not found")),
    }
}

/// Reads a flat JSON object and writes the answer into the reused reply buffer.
fn greet(r: &Req<'_>, c: &mut Ctx) -> Reply {
    let mut name = None;
    let valid = json::object(r.body, |key, value| {
        if let ("name", Val::Str(s)) = (key, value) {
            name = Some(s);
        }
        true // false refuses the whole body
    });
    let (Some(()), Some(name)) = (valid, name) else {
        return reply(400, "application/json", Body::Static(br#"{"error":"name"}"#));
    };
    NEWS.publish(name.as_bytes());
    c.out.extend_from_slice(br#"{"hello":"#);
    json::str(&mut c.out, name.as_bytes());
    c.out.push(b'}');
    reply(200, "application/json", Body::Out)
}

/// Server-sent events: the newest name after each greeting. A slow client skips to the latest.
fn news(c: &Ctx) -> Reply {
    let out = c.stream();
    let mut seen = NEWS.seq();
    let stream = Body::Stream(Box::pin(async move {
        out.send(b": ready\n\n").await?;
        // None when the client leaves or the app is stopping.
        while let Some(name) = NEWS.next(&mut seen, &out).await {
            let mut event = b"data: ".to_vec();
            json::str(&mut event, &name);
            event.extend_from_slice(b"\n\n");
            out.send(&event).await?;
        }
        Ok(())
    }));
    reply(200, "text/event-stream", stream)
}

/// An outbound request. The body arrives piece by piece, which is how AI answers are relayed.
/// One read may take a minute or two, so the caller chooses how long all of it may take, and how large it may be.
async fn fetch(at: std::net::SocketAddr, request: &str) -> std::io::Result<(u16, String)> {
    rt::timeout(Duration::from_secs(20), exchange(at, request)).await?
}

async fn exchange(at: std::net::SocketAddr, request: &str) -> std::io::Result<(u16, String)> {
    let io = client::dial(&at.ip().to_string(), at.port()).await?;
    let mut response = client::send(io, request.as_bytes()).await?.limit(1 << 20);
    let mut body = Vec::new();
    while let Some(piece) = response.next().await? {
        body.extend_from_slice(piece);
    }
    Ok((response.status, String::from_utf8_lossy(&body).into_owned()))
}

#[test]
fn example() {
    // As an app's main does it, except that the address is this test's alone.
    let at = mote::test::address();
    let listen = conf::load_from("APP_", &|_| Some(at.to_string().into()), |env| {
        env.text_or("LISTEN", "127.0.0.1:8080")
    })
    .unwrap();

    let answer = Rc::new(std::cell::RefCell::new(None));
    let got = answer.clone();
    rt::run(async move {
        rt::spawn(async move {
            if let Err(e) = http::serve(listen, &route).await {
                log::event("error", "fatal", &[("error", F::S(&e.to_string()))]);
            }
        });
        let post = "POST /api/greet HTTP/1.1\r\nhost: x\r\ncontent-length: 14\r\n\r\n{\"name\":\"Ada\"}";
        let result = loop {
            match fetch(at, post).await {
                // The server task has not started listening yet.
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => rt::sleep(Duration::from_millis(1)).await,
                result => break result,
            }
        };
        *got.borrow_mut() = Some(result);
        // SAFETY: rt::run blocks SIGTERM on this thread and takes it as the order to stop.
        unsafe { libc::raise(libc::SIGTERM) };
    })
    .unwrap();

    let (status, body) = answer.borrow_mut().take().unwrap().unwrap();
    assert_eq!((status, body.as_str()), (200, r#"{"hello":"Ada"}"#));
}
```
