//! HTTP/1.1 behind a proxy. One task per connection; an idle connection holds no buffer.
use std::{cell::{Cell, OnceCell}, future::{Future, poll_fn}, io, marker::PhantomData, net::IpAddr, os::fd::{AsRawFd, BorrowedFd, OwnedFd}, pin::{Pin, pin}, rc::Rc, sync::Arc, task::Poll, time::{Duration, Instant}};
#[path = "http_loops.rs"]
pub(crate) mod parallel;

use crate::{head, json, log::{self, F}, memory::{self, HURRY, Held}, rt::{self, Io, give_buf, take_buf}, sys};
#[cfg(feature = "upload")]
use crate::upload::Upload;

/// A request. `path` starts with `/` and, like `query` (what follows `?`), is as it was sent: percent-escapes are
/// not decoded. `body` is whole; see [`Limits`].
pub struct Req<'a> { pub method: &'a str, pub path: &'a str, pub query: &'a str, pub body: &'a [u8], pub(crate) head: &'a [u8] }
impl<'a> Req<'a> {
    /// A view of this request with the collected body. The original headers are unchanged.
    pub fn with_body<'b>(&'b self, body: &'b [u8]) -> Req<'b> { Req { body, ..*self } }
    /// The first header line of that name, in any case.
    pub fn header(&self, name: &str) -> Option<&'a str> { head::find(self.head, name) }
    /// The values of all header lines of that name, first to last. Proxies may add a line instead of appending to one.
    pub fn headers(&self, name: &str) -> impl DoubleEndedIterator<Item = &'a [u8]> { head::all(self.head, name) }
    /// The name and value of every header line, as they were sent, first to last. For a layer that hands the whole head on.
    pub fn fields(&self) -> impl Iterator<Item = head::Field<'a>> { head::fields(self.head) }
}
pub type Stream = Pin<Box<dyn Future<Output = io::Result<()>>>>;
pub enum Body { /** What the handler wrote to `Ctx::out`. */ Out, Static(&'static [u8]), /** Runs after the head is sent and the request buffers are returned. */ Stream(Stream) }
/// What a handler answers. The engine writes `content-type`, the length and `connection`; other headers go in
/// `extra` or through [`Ctx::header`].
pub struct Reply { pub status: u16, /** Empty omits Content-Type. */ pub ctype: &'static str, /** Raw header lines, each ending in CRLF. */ pub extra: &'static str, pub body: Body }
pub struct Ctx {
    pub out: Vec<u8>,
    /// Runtime response header lines, each ending in CRLF. Prefer using Self::header.
    pub head: Vec<u8>,
    /// The request body, for a route that takes it as a stream (see mote::upload). Empty for all others.
    #[cfg(feature = "upload")]
    pub upload: Upload,
    fd: i32,
    pub(crate) stream: Cell<u32>,
    chunked: bool,
    quiet: bool,
    finish_stream: bool,
    /// What is still to be sent of a stream whose length the head states.
    pub(crate) left: OnceCell<Rc<Cell<u64>>>,
}
impl Ctx {
    pub(crate) fn new(fd: i32, v11: bool) -> Self {
        Ctx { out: take_buf(), head: Vec::new(), #[cfg(feature = "upload")] upload: Upload::none(fd), fd, stream: Cell::new(0), chunked: v11, quiet: false, finish_stream: false, left: OnceCell::new() }
    }
    /// Omits this reply's request line for statuses below 400.
    pub fn quiet(&mut self) { self.quiet = true; }
    /// The client side of the `Body::Stream` this handler is about to return.
    pub fn stream(&self) -> Out {
        if self.stream.get() == 0 { self.stream.set(rt::stream_id()) }
        Out { fd: self.fd, id: self.stream.get(), chunked: self.chunked, left: self.left.get().cloned(), _local: PhantomData }
    }
    /// As `stream`, but a started stream runs to completion even if the client leaves.
    /// For work that must finish; writes to the stream still fail after disconnect.
    pub fn stream_to_completion(&mut self) -> Out {
        self.finish_stream = true;
        self.stream()
    }
    /// As `stream`, for a body of exactly `length` bytes, which the client learns first. A stream that ends early
    /// closes the connection, so that the client can tell. After a whole one the connection serves the next request.
    pub fn stream_sized(&self, length: u64) -> Out {
        self.left.get_or_init(|| Rc::new(Cell::new(length)));
        Out { chunked: false, ..self.stream() }
    }
    /// Runs `f` while the client stays. As soon as it leaves, `f` is dropped and this returns None.
    /// Leaving is the end of what the client sends: it closed, or closed only its sending side. Further input is not.
    /// Inside `Body::Stream` this is not needed, because the engine drops the whole stream then.
    pub async fn while_connected<T>(&self, f: impl Future<Output = T>) -> Option<T> {
        let mut f = pin!(f);
        poll_fn(|cx| {
            rt::watch(self.fd);
            if rt::disconnected(self.fd) { return Poll::Ready(None) }
            f.as_mut().poll(cx).map(Some)
        }).await
    }
    /// The other end of the connection, which is the proxy's address if there is one. None once it is gone.
    pub fn peer(&self) -> Option<IpAddr> { rt::peer(self.fd) }
    /// Adds one header line to this response. The engine alone writes the ones that frame it.
    pub fn header(&mut self, name: &str, value: &str) {
        let framing = ["content-length", "transfer-encoding", "connection"].iter().any(|n| name.eq_ignore_ascii_case(n));
        if framing || !head::token(name.as_bytes()) || !head::value(value.as_bytes()) {
            log::event("error", "invalid response header", &[]);
            return;
        }
        self.head.extend_from_slice(name.as_bytes());
        self.head.extend_from_slice(b": ");
        self.head.extend_from_slice(value.as_bytes());
        self.head.extend_from_slice(b"\r\n");
    }
}
/// The client side of a streaming reply. It works while the `Body::Stream` future runs, which the connection owns.
/// Before and after that every call fails: the descriptor may belong to another connection by then.
pub struct Out { fd: i32, id: u32, chunked: bool, left: Option<Rc<Cell<u64>>>, _local: PhantomData<*const ()> }
impl Out {
    /// Sends one piece. Only one send can be under way, and one that was dropped before it finished ends the stream.
    pub async fn send(&self, d: &[u8]) -> io::Result<()> {
        if d.is_empty() { return Ok(()) }
        if !rt::stream_busy(self.fd, self.id, true) { return Err(io::ErrorKind::NotConnected.into()) }
        // Beyond the stated length it would be read as the next reply. The stream stays busy, so it ends here.
        self.count(d.len())?;
        let mut b = take_buf();
        if self.chunked { hex(&mut b, d.len()); b.extend_from_slice(b"\r\n"); b.extend_from_slice(d); b.extend_from_slice(b"\r\n"); } else { b.extend_from_slice(d) }
        let r = {
            let mut write = pin!(send(self.fd, &b, &[], b.len()));
            poll_fn(|cx| if rt::stream_open(self.fd, self.id) { write.as_mut().poll(cx) } else { Poll::Ready(Err(io::ErrorKind::NotConnected.into())) }).await
        };
        give_buf(b);
        if r.is_ok() { rt::stream_busy(self.fd, self.id, false); }
        r
    }
    fn count(&self, n: usize) -> io::Result<()> {
        if let Some(left) = &self.left { left.set(left.get().checked_sub(n as u64).ok_or(io::ErrorKind::InvalidInput)?) }
        Ok(())
    }
    /// Sends all of a sized stream by calling `step`, which writes to a duplicate of the socket and says how much.
    /// `WouldBlock` waits for room; a reader slower than `pace` ends the stream. For mote-files.
    #[doc(hidden)]
    pub async fn send_by(&self, pace: (u64, Duration), mut step: impl AsyncFnMut() -> io::Result<usize>) -> io::Result<()> {
        let left = self.left.as_ref().ok_or(io::ErrorKind::InvalidInput)?;
        if !rt::stream_busy(self.fd, self.id, true) { return Err(io::ErrorKind::NotConnected.into()) }
        let (mut sent, mut seen) = (0, 0);
        // One timer per window, not per wait for room.
        let mut window = pin!(rt::sleep(pace.1));
        while left.get() > 0 {
            // The connection's task watches the socket while its stream runs.
            if poll_fn(|cx| if rt::writable(self.fd) { Poll::Ready(false) } else { window.as_mut().poll(cx).map(|()| true) }).await {
                let taken = sent - rt::unsent(self.fd).min(sent);
                if taken.saturating_sub(seen) < pace.0 { return Err(io::ErrorKind::TimedOut.into()) }
                seen = taken;
                window.set(rt::sleep(pace.1));
                continue;
            }
            match step().await {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => { self.count(n)?; sent += n as u64; }
                // Room was reported and is not there: the kernel is short of memory.
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => rt::sleep(Duration::from_millis(1)).await,
                Err(e) => return Err(e),
            }
        }
        rt::stream_busy(self.fd, self.id, false);
        Ok(())
    }
    /// A second descriptor of the socket for `send_by`, whose steps run on other threads and may outlast this stream.
    #[doc(hidden)]
    pub fn duplicate(&self) -> io::Result<OwnedFd> {
        if !rt::stream_open(self.fd, self.id) { return Err(io::ErrorKind::NotConnected.into()) }
        rt::buffer(self.fd, sys::SO_SNDBUF, 256 << 10);
        // SAFETY: the stream is open, so its connection still owns the descriptor.
        unsafe { BorrowedFd::borrow_raw(self.fd) }.try_clone_to_owned()
    }
    /// Whether the client has left or the stream is over.
    pub fn closed(&self) -> bool { !rt::stream_open(self.fd, self.id) || match rt::peek(self.fd) { Ok(n) => n == 0, Err(e) => e.kind() != io::ErrorKind::WouldBlock } }
    pub(crate) fn watch(&self) { if rt::stream_open(self.fd, self.id) { rt::watch(self.fd) } }
}
fn hex(b: &mut Vec<u8>, n: usize) { let mut i = (usize::BITS - n.leading_zeros()).div_ceil(4).max(1); while i > 0 { i -= 1; b.push(b"0123456789abcdef"[n >> (i * 4) & 15]) } }

pub(crate) const HEAD: usize = 16 << 10;
const BODY: usize = 1 << 20;
/// Connections in all. The last RESERVE of them get one reply, no stream and little time, so that health checks
/// are answered while everything else is taken.
const MAX: usize = 4096;
const RESERVE: usize = 64;
pub(crate) const RESERVE_TIME: Duration = Duration::from_millis(if cfg!(test) { 30 } else { 1000 });
// Even if handshakes keep completing, shutdown closes the listener after a bounded batch.
pub(crate) const DRAIN_ACCEPTS: usize = 1024;
const DRAIN_BYTES: usize = 64 << 10;
const DRAIN_TIME: Duration = Duration::from_secs(1);

/// Limits for a single listener. The request clock starts when its first bytes are read.
#[derive(Clone, Copy)]
pub struct Limits { pub body_bytes: usize, pub request_time: Duration }
impl Default for Limits {
    fn default() -> Self { Self { body_bytes: BODY, request_time: Duration::from_secs(10) } }
}

/// Serves `h` on `addr` until shutdown: one task per connection, a request at a time on each. A handler that panics
/// loses its connection without a reply, and the others go on. Requests the engine refuses (400, 408, 411, 413, 431,
/// 503) never reach `h` and have an empty body.
pub async fn serve<H: AsyncFn(&Req<'_>, &mut Ctx) -> Reply>(addr: &str, h: &'static H) -> io::Result<()> {
    serve_with_limits(addr, Limits::default(), h).await
}

/// [`serve`] with other limits on a request.
pub async fn serve_with_limits<H: AsyncFn(&Req<'_>, &mut Ctx) -> Reply>(addr: &str, limits: Limits, h: &'static H) -> io::Result<()> {
    serve_on(std::net::TcpListener::bind(addr)?, limits, h).await
}

/// [`serve_with_limits`] on a listener the app has bound: bind, then say it is ready, then serve. A
/// taken port is then an error before anything was promised, and a client that read the line can
/// connect. Serves on one loop regardless of [rt::loops].
pub async fn serve_on<H: AsyncFn(&Req<'_>, &mut Ctx) -> Reply>(listener: std::net::TcpListener, limits: Limits, h: &'static H) -> io::Result<()> {
    prepare(&listener, limits)?;
    listen::<false, _>(Io::new(listener.into())?, move |fd, b, last| request(fd, b, last, limits, h)).await
}

/// Like [serve_on], with up to the number of loops configured by [rt::loops], which also says when a second one starts.
/// The handler is shared across loops. Each request future stays on the loop that starts it.
pub async fn serve_loops<H: AsyncFn(&Req<'_>, &mut Ctx) -> Reply + Sync>(listener: std::net::TcpListener, limits: Limits, h: &'static H) -> io::Result<()> {
    prepare(&listener, limits)?;
    let request = move |fd, b, last| request(fd, b, last, limits, h);
    if let Some(engine) = rt::engine() {
        return (engine.serve)(listener, dispatch(request)).await
    }
    listen::<true, _>(Io::new(listener.into())?, request).await
}
fn prepare(listener: &std::net::TcpListener, limits: Limits) -> io::Result<()> {
    if Instant::now().checked_add(limits.request_time).is_none() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "request time limit is too large"));
    }
    memory::at_least(limits.body_bytes.saturating_mul(2));
    listener.set_nonblocking(true)
}

/// How many descriptors this process may have, after the server raised its own limit.
#[doc(hidden)]
pub fn descriptors() -> usize { rt::descriptors(MAX as u64 * 3 / 2) as usize }
/// The other descriptors are for databases, upstreams and files.
fn most() -> usize { MAX.min((descriptors() / 4 * 3).max(1)) }

pub(crate) async fn listen<const MANAGED: bool, F>(l: Io, request: impl Fn(i32, Vec<u8>, bool) -> F + 'static) -> io::Result<()>
where F: Future<Output = Next> + 'static {
    let _listen = rt::live();
    let request = Rc::new(request);
    let max = most();
    let mut accepted = 0;
    let mut left = DRAIN_ACCEPTS;
    while let Some(fd) = rt::accept(l.fd(), || {
        left > 0 && Rc::strong_count(&request) <= max && { left -= 1; true }
    }).await {
        let fd = match fd {
            Ok(fd) => fd,
            Err(_) => { accept_pause().await; continue }
        };
        // Over the limit the descriptor is dropped, which closes it.
        let open = Rc::strong_count(&request) - 1;
        if open < max {
            rt::nodelay(fd.as_raw_fd());
            if let Ok(io) = Io::new(fd) { rt::spawn(conn::<_, MANAGED>(io, request.clone(), open >= max - RESERVE.min(max / 8), rt::live())); }
        }
        accepted += 1;
        if accepted == 32 && !rt::draining() {
            // Keep draining the edge-triggered listener, but let active connections run too.
            accepted = 0;
            let mut first = true;
            poll_fn(|cx| if std::mem::take(&mut first) {
                cx.waker().wake_by_ref();
                Poll::Pending
            } else { Poll::Ready(()) }).await;
        }
    }
    Ok(())
}

// Drain wakes the accept task even when it was backing off after an accept error.
pub(crate) async fn accept_pause() {
    let mut pause = std::pin::pin!(rt::sleep(Duration::from_millis(20)));
    poll_fn(|cx| if rt::draining() { Poll::Ready(()) } else { pause.as_mut().poll(cx) }).await
}

/// Serves one connection that is open already.
#[cfg(test)]
pub(crate) fn attach<F: Future<Output = Next> + 'static>(io: Io, request: impl Fn(i32, Vec<u8>, bool) -> F + 'static) {
    rt::spawn(conn::<_, false>(io, Rc::new(request), false, rt::live()));
}

pub(crate) enum Next { Close, Request(Vec<u8>), Stream(Box<Running>) }
/// A reply under way. After it the connection goes on with `rest` if there is one, and with `linger` hears out an upload.
pub(crate) struct Running { pub run: Stream, pub id: u32, pub chunked: bool, pub left: Option<Rc<Cell<u64>>>, pub rest: Option<Vec<u8>>, pub linger: bool, pub finish: bool }

// Only serve_loops can use the engine's connection ownership and handover.
struct ClientSocket<const MANAGED: bool>(Io);
impl<const MANAGED: bool> Drop for ClientSocket<MANAGED> {
    fn drop(&mut self) {
        if MANAGED && let Some(engine) = rt::engine() { (engine.close_http)(self.0.fd()) }
    }
}
impl<const MANAGED: bool> ClientSocket<MANAGED> {
    async fn idle(&self, b: &mut Vec<u8>, secs: u32, last: bool) -> io::Result<usize> {
        let engine = if MANAGED { rt::engine() } else { None };
        let mut first = true;
        // Check on every poll because this read may still be pending when the first worker starts.
        poll_fn(|_| {
            let fd = self.0.fd();
            if let Some(engine) = engine && rt::shared() { (engine.read_idle)(fd, last, secs, &mut first, b) }
            else { rt::poll_idle(fd, b, secs, &mut first) }
        }).await
    }
}
pub(crate) type ServeFuture = Pin<Box<dyn Future<Output = io::Result<()>>>>;
pub(crate) type LocalDispatch = dyn Fn(Io, bool) -> u32;
pub(crate) type Dispatch = dyn Fn() -> Box<LocalDispatch> + Send + Sync;
pub(crate) fn dispatch<F, R>(request: R) -> Arc<Dispatch>
where F: Future<Output = Next> + 'static, R: Fn(i32, Vec<u8>, bool) -> F + Copy + Send + Sync + 'static {
    Arc::new(move || {
        let request = Rc::new(request);
        Box::new(move |socket, last| rt::spawn_id(conn::<_, true>(socket, request.clone(), last, rt::live())))
    })
}

async fn conn<F, const MANAGED: bool>(io: Io, request: Rc<impl Fn(i32, Vec<u8>, bool) -> F>, last: bool, _live: rt::Live)
where F: Future<Output = Next> + 'static {
    let socket = ClientSocket::<MANAGED>(io);
    if rt::draining() && !rt::first_bytes(socket.0.fd()).await { return }
    let mut b = Vec::new();
    let mut timeout = if last { 1 } else { 3 };
    loop {
        if b.is_empty() {
            if !matches!(socket.idle(&mut b, timeout, last).await, Ok(1..)) {
                give_buf(b);
                break;
            }
        } else if rt::turn_elapsed() >= Duration::from_millis(1) {
            // Buffered input can keep a task ready without making a socket read.
            let mut first = true;
            poll_fn(|_| if std::mem::take(&mut first) { rt::wake(rt::current()); Poll::Pending } else { Poll::Ready(()) }).await;
        }
        timeout = 75;
        let mut slot = rt::take_slot();
        slot.as_mut().set(Some(request(socket.0.fd(), b, last)));
        let next = poll_fn(|cx| {
            // SAFETY: the Some payload is never moved while pinned. Pin::set drops it in place.
            unsafe { slot.as_mut().map_unchecked_mut(|f| f.as_mut().unwrap()) }.poll(cx)
        }).await;
        rt::give_slot(slot);
        match next {
            Next::Close => break,
            Next::Request(rest) => b = rest,
            Next::Stream(running) => {
                // Free the handoff box before the stream can wait.
                let running = { let boxed = running; *boxed };
                let Running { run: mut stream, id, chunked, left, rest, linger, finish } = running;
                let fd = socket.0.fd();
                rt::open_stream(fd, id);
                let result = poll_fn(|cx| {
                    rt::watch(fd);
                    if rt::disconnected(fd) {
                        if !finish { return Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into())) }
                        rt::open_stream(fd, 0); // Invalidate Out, but keep polling the write.
                    }
                    stream.as_mut().poll(cx)
                }).await;
                // A send cut short left part of a chunk behind, so nothing can follow it.
                let whole = rt::stream_busy(fd, id, true);
                rt::open_stream(fd, 0);
                drop(stream);
                // The client only sees a reply cut short. Its own leaving is no fault.
                if let (Err(e), Some(_), false) = (&result, &left, rt::disconnected(fd)) { log::cut_short(e) }
                let whole = whole && result.is_ok();
                if left.is_none() && whole && chunked { let _ = socket.0.write(b"0\r\n\r\n", &[]).await; }
                #[cfg(feature = "upload")]
                if linger && !rt::disconnected(fd) { crate::upload::linger(fd, false).await }
                match rest { Some(rest) if whole && left.is_some_and(|l| l.get() == 0) && !rt::draining() => b = rest, _ => break }
            }
        }
    }
    if Rc::strong_count(&request) == 2 { rt::drop_slots() }
}

pub(crate) struct Parts { pub head: usize, pub len: usize, pub keep: bool, pub v11: bool, pub expect: bool, pub chunked: bool, m: usize, t: usize }
impl Parts {
    /// The request these parts were found in.
    pub(crate) fn req<'a>(&self, b: &'a [u8], body: &'a [u8]) -> Req<'a> {
        let target = std::str::from_utf8(&b[self.m + 1..self.m + 1 + self.t]).unwrap();
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        Req { method: std::str::from_utf8(&b[..self.m]).unwrap_or(""), path, query, body, head: &b[..self.head] }
    }
}
pub(crate) enum Parsed { Partial, Bad(i64), Done(Parts) }
fn parse_head(b: &[u8], body_limit: usize) -> Parsed { parse(b, body_limit, false) }
/// With `chunks` a chunked body is accepted too, and nothing but exactly that one coding.
pub(crate) fn parse(b: &[u8], body_limit: usize, chunks: bool) -> Parsed {
    match request_head(&b[..b.len().min(HEAD)], body_limit, chunks) {
        Ok(result) => result,
        Err(head::Error::Partial) if b.len() < HEAD => Parsed::Partial,
        Err(head::Error::Partial | head::Error::Fields) => Parsed::Bad(431),
        Err(head::Error::Syntax) => Parsed::Bad(400),
    }
}

fn request_head(b: &[u8], body_limit: usize, chunks: bool) -> Result<Parsed, head::Error> {
    let mut rest = b;
    let line = head::line(&mut rest)?;
    let mut words = line.splitn(3, |&b| b == b' ');
    let method = words.next().unwrap_or_default();
    let target = words.next().ok_or(head::Error::Syntax)?;
    if !method.first().is_some_and(u8::is_ascii_uppercase) || !head::token(method)
        || target.is_empty() || !target.iter().all(|&b| b > b' ' && b != 127)
        || std::str::from_utf8(target).is_err() { return Err(head::Error::Syntax) }
    let v11 = head::version(words.next().ok_or(head::Error::Syntax)?)?;
    let mut keep = v11;
    // Behind a proxy a target is a path. The other forms and a fragment are read differently by different proxies.
    if target[0] != b'/' && (method, target) != (b"OPTIONS", b"*") || target.contains(&b'#') { return Err(head::Error::Syntax) }
    let (mut length, mut transfer, mut host, mut expect, mut left) = (None, false, false, false, 48);
    while let Some((name, value)) = head::field(&mut rest, &mut left)? {
        if name.eq_ignore_ascii_case(b"transfer-encoding") {
            if chunks && (transfer || !v11 || !value.eq_ignore_ascii_case(b"chunked")) { return Err(head::Error::Syntax) }
            transfer = true;
        }
        if name.eq_ignore_ascii_case(b"content-length") {
            if length.is_some() { return Err(head::Error::Syntax) }
            length = Some(head::decimal(value)?);
        }
        if name.eq_ignore_ascii_case(b"host") && std::mem::replace(&mut host, true) { return Err(head::Error::Syntax) }
        if name.eq_ignore_ascii_case(b"expect") && value.eq_ignore_ascii_case(b"100-continue") { expect = v11 }
        if name.eq_ignore_ascii_case(b"connection") && value.split(|&b| b == b',').any(|v| head::ows(v).eq_ignore_ascii_case(b"close")) { keep = false }
    }
    if transfer && !chunks { return Ok(Parsed::Bad(411)) }
    if transfer && length.is_some() { return Err(head::Error::Syntax) }
    let head = b.len() - rest.len();
    let Some(len) = length.unwrap_or(Some(0)).filter(|&n| n <= body_limit).and_then(|n| head.checked_add(n)) else { return Ok(Parsed::Bad(413)) };
    if v11 && !host { return Err(head::Error::Syntax) }
    Ok(Parsed::Done(Parts { head, len, keep, v11, expect, chunked: transfer, m: method.len(), t: target.len() }))
}

/// `last`: this request is the connection's last one, because connections are nearly used up.
async fn request<H: AsyncFn(&Req<'_>, &mut Ctx) -> Reply>(fd: i32, mut b: Vec<u8>, last: bool, mut limits: Limits, h: &'static H) -> Next {
    if last { limits.request_time = limits.request_time.min(RESERVE_TIME) }
    let mut at = None;
    let mut parts = None;
    let mut held = Held::default();
    let p = loop {
        match parts.take().map_or_else(|| parse_head(&b, limits.body_bytes), Parsed::Done) {
            Parsed::Done(p) if b.len() >= p.len => break p,
            Parsed::Done(mut p) => {
                if std::mem::take(&mut p.expect) && b.len() == p.head && rt::write_fd(fd, b"HTTP/1.1 100 Continue\r\n\r\n", &[]).await.is_err() { give_buf(b); return Next::Close }
                parts = Some(p);
            }
            Parsed::Partial => {},
            Parsed::Bad(st) => {
                give_buf(b);
                return reject(fd, st).await;
            }
        }
        let Some(at) = *at.get_or_insert_with(|| Instant::now().checked_add(limits.request_time)) else { return Next::Close };
        match rt::read_until(fd, &mut b, at).await {
            Ok(1..) => if !held.set(b.len()) {
                held.set(0);
                give_buf(b);
                return reject(fd, 503).await;
            },
            Err(e) if e.kind() == io::ErrorKind::TimedOut => {
                give_buf(b);
                return reject(fd, 408).await;
            }
            _ => { give_buf(b); return Next::Close; }
        }
    };
    let t = Instant::now();
    let mut cx = Ctx::new(fd, p.v11);
    let req = p.req(&b, &b[p.head..p.len]);
    let rep = no_stream(last, h(&req, &mut cx).await);
    let keep = p.keep && !last && cx.reusable(&rep) && !rt::draining();
    let rep = respond(fd, &req, &cx, t, keep, rep).await;
    let rest = keep.then(|| { b.drain(..p.len); std::mem::take(&mut b) });
    give_buf(b);
    cx.next(rep, rest, false)
}
/// Nothing that may take long on one of the last connections.
pub(crate) fn no_stream(last: bool, rep: Reply) -> Reply {
    if last && matches!(rep.body, Body::Stream(_)) { Reply { status: 503, ctype: "text/plain", extra: "retry-after: 5\r\n", body: Body::Static(b"too many connections") } } else { rep }
}
impl Ctx {
    /// Whether the client can tell where this reply ends without the end of the connection.
    pub(crate) fn reusable(&self, rep: &Reply) -> bool { !matches!(rep.body, Body::Stream(_)) || self.left.get().is_some() }
    /// What the connection does after `respond`. `rest` is what came after this request, if the connection is kept.
    pub(crate) fn next(self, sent: io::Result<Option<Stream>>, rest: Option<Vec<u8>>, linger: bool) -> Next {
        give_buf(self.out);
        let rest = rest.map(|b| if b.is_empty() { give_buf(b); Vec::new() } else { b });
        match (sent, rest) {
            (Ok(Some(run)), rest) => Next::Stream(Box::new(Running { run, id: self.stream.get(), chunked: self.chunked, left: self.left.into_inner(), rest, linger, finish: self.finish_stream })),
            (Ok(None), Some(rest)) => Next::Request(rest),
            _ => Next::Close,
        }
    }
}

pub(crate) async fn reject(fd: i32, status: i64) -> Next {
    if refuse(fd, status).await { rt::drain_input(fd, DRAIN_BYTES, DRAIN_TIME).await; }
    Next::Close
}
/// Writes a reply, of which `kept` bytes stay in memory until the client has taken them.
async fn send(fd: i32, a: &[u8], b: &[u8], kept: usize) -> io::Result<()> {
    let mut held = Held::default();
    if held.set(kept) { rt::write_fd(fd, a, b).await } else { rt::write_in(fd, a, b, Instant::now() + HURRY).await }
}

/// Sends a reply that ends the connection. False if the client is gone.
pub(crate) async fn refuse(fd: i32, status: i64) -> bool {
    let mut o = take_buf();
    o.extend_from_slice(b"HTTP/1.1 "); json::num(&mut o, status, 3);
    o.extend_from_slice(b" x\r\ncontent-length: 0\r\nconnection: close\r\n");
    if status == 503 { o.extend_from_slice(b"retry-after: 1\r\n") }
    o.extend_from_slice(b"\r\n");
    let sent = rt::write_fd(fd, &o, &[]).await;
    give_buf(o);
    sent.is_ok()
}

/// Sends the head and a complete body. A stream is returned to be run, unless this reply has no body.
pub(crate) async fn respond(fd: i32, req: &Req<'_>, cx: &Ctx, t: Instant, keep: bool, mut rep: Reply) -> io::Result<Option<Stream>> {
    if !(200..600).contains(&rep.status) {
        log::event("error", "invalid response status", &[("status", F::N(rep.status.into()))]);
        rep = Reply { status: 500, ctype: "text/plain", extra: "", body: Body::Static(b"") };
    }
    // A proxy expects no body here and would take one for the next reply.
    let empty = matches!(rep.status, 204 | 304);
    let mut o = take_buf();
    let mut line = *b"HTTP/1.1 000 x";
    let status = rep.status;
    line[9] += (status / 100) as u8;
    line[10] += (status / 10 % 10) as u8;
    line[11] += (status % 10) as u8;
    o.extend_from_slice(&line);
    if !rep.ctype.is_empty() {
        o.extend_from_slice(b"\r\ncontent-type: ");
        o.extend_from_slice(rep.ctype.as_bytes());
    }
    let body: &[u8] = match &rep.body { _ if empty => &[], Body::Out => &cx.out, Body::Static(s) => s, Body::Stream(_) => &[] };
    let stream = matches!(rep.body, Body::Stream(_));
    let length = if stream { cx.left.get().map(|l| l.get()) } else { Some(body.len() as u64) };
    if empty { o.extend_from_slice(b"\r\n") }
    else if let Some(n) = length { o.extend_from_slice(b"\r\ncontent-length: "); json::num(&mut o, n as i64, 1); o.extend_from_slice(b"\r\n") }
    else {
        // HTTP/1.0 has no chunks: there the end of the connection ends the body.
        if cx.chunked { o.extend_from_slice(b"\r\ntransfer-encoding: chunked") }
        if head::all(rep.extra.as_bytes(), "cache-control").next().is_none() && head::all(&cx.head, "cache-control").next().is_none() {
            o.extend_from_slice(b"\r\ncache-control: no-store")
        }
        o.extend_from_slice(b"\r\n")
    }
    o.extend_from_slice(rep.extra.as_bytes());
    o.extend_from_slice(&cx.head);
    if !keep { o.extend_from_slice(b"connection: close\r\n") }
    o.extend_from_slice(b"\r\n");
    if !cx.quiet || rep.status >= 400 {
        let mut fields = [("path", F::S("")), ("method", F::S(req.method)), ("status", F::N(rep.status.into())), ("us", F::N(t.elapsed().as_micros() as i64))];
        log::later("info", "request", log::path_fields(&mut fields, req.path));
    }
    let sent = send(fd, &o, if req.method == "HEAD" { &[] } else { body }, cx.out.len()).await;
    give_buf(o);
    sent.map(|()| match rep.body { Body::Stream(s) if !empty && req.method != "HEAD" => Some(s), _ => None })
}

#[cfg(test)]
impl Ctx { fn test() -> Self { Ctx { out: Vec::new(), head: Vec::new(), #[cfg(feature = "upload")] upload: Upload::none(-1), fd: -1, stream: Cell::new(0), chunked: true, quiet: false, finish_stream: false, left: OnceCell::new() } } }
#[cfg(test)]
mod hostile;
#[cfg(test)]
mod tests {
    use super::*;

    fn parse(b: &[u8]) -> Parsed {
        match parse_head(b, BODY) {
            Parsed::Done(p) if b.len() < p.len => Parsed::Partial,
            other => other,
        }
    }

    #[test]
    fn parses_body_and_preserves_pipeline() {
        let first = b"POST /notes?q=1 HTTP/1.1\r\nHost: local\r\nContent-Length: 3\r\n\r\none";
        for n in 0..first.len() { assert!(matches!(parse(&first[..n]), Parsed::Partial)); }
        let mut b = first.to_vec();
        b.extend_from_slice(b"GET / HTTP/1.1\r\nHost: local\r\n\r\n");
        let Parsed::Done(p) = parse(&b) else { panic!("expected a complete request") };
        assert_eq!(&b[p.head..p.len], b"one");
        assert_eq!(p.len, first.len());
        let empty = p.req(&b, &[]);
        let collected = empty.with_body(&b[p.head..p.len]);
        assert_eq!((collected.header("host"), collected.query, collected.body), (Some("local"), "q=1", b"one".as_slice()));
        assert!(empty.body.is_empty());
        assert!(empty.fields().eq([(b"Host".as_slice(), b"local".as_slice()), (b"Content-Length", b"3")]));
        assert!(p.keep);
    }

    #[test]
    fn rejects_unclear_framing_and_bounds_the_head() {
        assert!(matches!(parse(b"GET / HTTP/1.1\nHost: local\n\n"), Parsed::Bad(400)));
        assert!(matches!(parse(b"GET / HTTP/1.1\r\nHost: a\r\nContent-Length: 0\r\nContent-Length: 0\r\n\r\n"), Parsed::Bad(400)));
        assert!(matches!(parse(b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n"), Parsed::Bad(411)));
        let mut b = b"GET / HTTP/1.1\r\nHost: ".to_vec();
        b.resize(HEAD, b'a');
        b.extend_from_slice(b"\r\n\r\n");
        assert!(matches!(parse(&b), Parsed::Bad(431)));
    }

    #[test]
    fn refuses_ambiguous_request_heads() {
        let cases: &[(&[u8], i64)] = &[
            (b"\r\nGET / HTTP/1.1\r\n\r\n", 400),
            (b"GET  / HTTP/1.1\r\n\r\n", 400),
            (b"GET /\tHTTP/1.1\r\n\r\n", 400),
            (b"GET / HTTP/1.1 \r\n\r\n", 400),
            (b"GET /\xff HTTP/1.1\r\n\r\n", 400),
            (b"GET / HTTP/2.0\r\n\r\n", 400),
            (b"GET / HTTP/1.1\r\nx: a\nb: c\r\n\r\n", 400),
            (b"GET / HTTP/1.1\r\nx: a\rb: c\r\n\r\n", 400),
            (b"GET / HTTP/1.1\r\nx: a\x00b\r\n\r\n", 400),
            (b"GET / HTTP/1.1\r\nx: a\r\n b\r\n\r\n", 400),
            (b"POST / HTTP/1.1\r\nContent-Length : 1\r\n\r\n", 400),
            (b"POST / HTTP/1.1\r\nContent-Length: +1\r\n\r\n", 400),
            (b"POST / HTTP/1.1\r\nContent-Length: 1, 1\r\n\r\n", 400),
            (b"POST / HTTP/1.1\r\nContent-Length: 0\r\ncOnTeNt-LeNgTh: 0\r\n\r\n", 400),
            (b"POST / HTTP/1.1\r\nContent-Length: 1\r\nTransfer-Encoding: chunked\r\n\r\n", 411),
            (b"POST / HTTP/1.1\r\nContent-Length: 99999999999999999999999\r\n\r\n", 413),
        ];
        for &(wire, status) in cases {
            // With a Host, because a missing one would be a reason too.
            let wire = &[&wire[..wire.len() - 2], b"Host: a\r\n\r\n"].concat();
            assert!(matches!(parse(wire), Parsed::Bad(actual) if actual == status), "{wire:?}");
        }
        let mut excess = b"GET / HTTP/1.1\r\nHost: a\r\n".to_vec();
        for _ in 0..48 { excess.extend_from_slice(b"x: a\r\n"); }
        excess.extend_from_slice(b"\r\n");
        assert!(matches!(parse(&excess), Parsed::Bad(431)));
    }

    #[test]
    fn accepted_requests_match_httparse() {
        let mut seed = 0x8d1c_92b7u32;
        let mut random = || { seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5; seed as usize };
        for _ in 0..512 {
            let version = random() % 2;
            let body = random() % 64;
            let mut wire = format!("POST /{:x}?id={:x} HTTP/1.{version}\r\nHost: local\r\nContent-Length:\t{body} \r\n", random(), random()).into_bytes();
            for _ in 0..random() % 12 {
                wire.extend_from_slice(format!("X-{:x}: {:x}\t \r\n", random(), random()).as_bytes());
            }
            wire.extend_from_slice(b"\r\n");
            let end = wire.len();
            wire.resize(end + body, b'x');
            let Parsed::Done(known) = parse(&wire) else { panic!("valid generated request rejected") };
            assert_eq!((known.head, known.len, known.keep), (end, end + body, version == 1));
            for _ in 0..16 {
                let mut mutated = wire.clone();
                let at = random() % end;
                mutated[at] = random() as u8;
                let Parsed::Done(parsed) = parse(&mutated) else { continue };
                let mut headers = [httparse::EMPTY_HEADER; 48];
                let mut other = httparse::Request::new(&mut headers);
                assert_eq!(other.parse(&mutated), Ok(httparse::Status::Complete(parsed.head)));
                assert_eq!(other.method.unwrap().as_bytes(), &mutated[..parsed.m]);
                assert_eq!(other.path.unwrap().as_bytes(), &mutated[parsed.m + 1..parsed.m + 1 + parsed.t]);
                let length = other.headers.iter().find(|h| h.name.eq_ignore_ascii_case("content-length"));
                let length: usize = length.map_or(0, |h| std::str::from_utf8(h.value).unwrap().parse().unwrap());
                assert_eq!(parsed.len, parsed.head + length);
            }
        }
    }

    #[test]
    fn runtime_headers_skip_entire_invalid_line() {
        let mut cx = Ctx::test();
        assert_eq!(cx.head.capacity(), 0);
        cx.header("Set-Cookie", "sid=abc; HttpOnly");
        cx.header("Bad\nName", "ignored");
        cx.header("Location", "/ok\r\nLocation: /other");
        cx.header("Location", "/ok\0");
        cx.header("Location", "/ok");
        assert_eq!(cx.head, b"Set-Cookie: sid=abc; HttpOnly\r\nLocation: /ok\r\n");
    }
}
