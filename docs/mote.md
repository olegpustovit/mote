# mote

`mote docs api mote` lists every public item. The engine provides an epoll loop per thread, an HTTP/1.1 server and client, JSON, logging and settings. Linux only. Run the server behind a reverse proxy that handles TLS.

```toml
mote = { git = "https://github.com/olegpustovit/mote", tag = "v0.4.1" }
```

## Signatures

```rust
// mote::rt
pub fn run(main: impl Future<Output = ()> + 'static) -> io::Result<()>; // until SIGTERM or SIGINT
// Opts in to more than one loop before run (default 1, at most 64).
pub fn loops(most: usize);
pub fn running() -> usize;          // loops running now
pub fn spawn(f: impl Future<Output = ()> + 'static);
pub async fn sleep(d: Duration);
pub async fn timeout<T>(d: Duration, f: impl Future<Output = T>) -> io::Result<T>; // drops f after d: TimedOut
pub async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> io::Result<T>; // 16 at a time
pub fn stop();                     // request shutdown of the calling loop's group
pub fn draining() -> bool;          // shutdown has begun
pub fn live() -> Live;              // while held, shutdown waits (4 s at most)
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
}
pub struct Ctx { pub out: Vec<u8>, pub head: Vec<u8>, pub upload: Upload, .. }
impl Ctx {
    pub fn header(&mut self, name: &str, value: &str); // adds a response header
    pub fn peer(&self) -> Option<IpAddr>;              // the other end: the proxy. For the visitor see mote-auth
    pub fn stream(&self) -> Out;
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

## What the server does and refuses

- A request the engine refuses (400, 408, 411, 413, 431, 503) never reaches the handler; the reply has that status and an empty body.
- `r.path` and `r.query` are as the client sent them: percent-escapes are not decoded.
- A handler that panics loses its connection without a reply, and `task panicked` is logged. The app goes on.
- On SIGTERM or SIGINT the server answers the connections already waiting in the listener's queue, stops accepting and closes idle connections; requests under way and holders of `rt::live()` have 4 s; `Topic::next` returns None, so streams end; then `rt::run` returns. A task from `rt::spawn` that holds no `live` guard is dropped where it waits.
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
- With `upload::serve` each route chooses its limit from the head of the request, and chunked bodies are accepted, in one strict form. A body taken as a stream has no fixed total time: it must bring 16 KB in each 20 s spent waiting for the client. `Expect: 100-continue` is answered when the handler first reads. A reply sent before the body was read to its end closes the connection. More than `at_once` streamed bodies get 503. At shutdown a body has three seconds to arrive. `relay` ends as soon as the service answers or closes, also while the client is slow, and as soon as the client leaves; `c.upload.error()` is None when it was the service. A body taken whole counts towards the 32 MB, so a route that takes more than that needs a higher `memory::limit`; a streamed one does not, and holds up to 64 KB at a time.
- `HEAD` gets the headers without the body.
- A client has left when it ends its side of the connection. That drops a `Body::Stream`, and a future inside `while_connected`; what else it sends, such as a pipelined request, does not. Caddy and nginx close their connection to the app as soon as the browser closes its own or ends its sending side, never send the next request early, and do not close while the browser waits. A script that sends a request and then ends its sending side (`nc -N`) counts as gone. nginx reports nothing with `proxy_ignore_client_abort on`.
- A reply from another service may be silent for 60 s before its head and 120 s between two pieces, and has no other limit: a service that sends a byte a minute holds the call for ever. Put `rt::timeout` around the whole call and `Response::limit` on the reply unless it is a stream that you hand on.
- After DNS lookup, `client::dial` tries the addresses in resolver order, giving each an equal share of five seconds in 100 ms ticks, with at least one tick per address. If all fail, it returns the last attempt's error. Rounding and the one-tick minimum can take the total past five seconds with many addresses. Use `rt::timeout` to bound the whole call, including DNS.
- Running sleeps and timeouts are kept in a sorted list. Starting and dropping one costs up to 0.2 µs among 100 others, under 1 µs among 1,000 and up to 14 µs among 10,000. One that is dropped leaves nothing behind.
- There is no router: match on `(r.method, r.path)`; take an id with `r.path.strip_prefix("/api/items/")`. `r.query` is the text after `?`.
- `json::object` reads one object and refuses anything else (None, also when `f` returns false). Numbers arrive as text, `Val::Num(n)` then `n.parse()`; a nested object or array as `Val::Raw`, to pass to `object` or `array` again; a repeated name is passed each time. Nesting beyond 128 levels is refused. To write, `json::str` and `json::num`; `null`, `true` and the punctuation are bytes you append.
- `conf::load("APP_", ..)` reads `APP_<NAME>`; with `""` it reads names as they are (`DATABASE_URL`, `PORT`). An empty value counts as unset, and the error lists everything that is wrong at once.

## Using several cores

Apps start with one loop by default. To opt in to more, follow these steps.

1. Move limits, pending steps and shared state from `thread_local!` into a `static NAME: Mutex<T>`. Use `LazyLock` if initialization needs to run code. Release the lock before `.await`.
2. Set the maximum number of loops before `rt::run`. Apps with a PostgreSQL pool call `mote_pg::loops(n)`. Other apps call `mote::rt::loops(n)`.
3. Pass the bound listener to `http::serve_loops` or `upload::serve_loops`. The handler must be `Sync`. Its futures stay on their loop once started.

`serve_on` serves on one loop regardless of `rt::loops`, even when the runtime also has job workers.

On a machine busy with other processes, extra loops may start or stay open longer than the load needs. Their memory is freed when the machine is calmer.

## Rules

- An app that handles credentials can turn on the feature `scrub`: the engine then wipes its request, reply and database buffers when it is done with them. It does not reach what a growing buffer leaves behind, headers set with `Ctx::header`, streamed uploads, the contents of files sent with `mote-files` or your own strings.
- A blocking call stops every request on its loop. With one loop, it stops every user. Send CPU-heavy work to `rt::blocking`. It runs up to 16 calls at a time across the process and queues the rest in order; one whose future is dropped before its turn never runs. The last thread waits 250 ms for more, so calls that follow each other share it; wipe secrets inside the call, because its stack stays that long.
- Never hold a `RefCell` borrow across an `.await` or a call into user code.
- Broadcast with a static `Topic`, or use PostgreSQL notifications and one `Feed` per loop across app copies. Keep durable state in PostgreSQL.
- Each request under way takes as much memory as the largest route, a small read too, because all routes are one future. Up to 8 of these are kept for the next requests: above 4 KB until a second passes without work, smaller ones until the last connection closes. So put the `.await` of a rare branch with much state in a box: `Box::pin(ask_ai(r, c)).await`. That is one allocation for each such request and none for the others. `mote check` names futures above 4 KB (`future-size-threshold` in clippy.toml) with file and line. It does not see what the outermost handler itself holds across an `.await`, such as a large array.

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
