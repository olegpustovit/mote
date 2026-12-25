//! HTTP/1.1 behind a proxy. One task per connection; an idle connection holds no buffer.
use crate::{head, json, log::{self, F}, memory::{self, HURRY, Held}, rt::{self, Io, give_buf, take_buf}};
use std::{cell::{Cell, RefCell}, future::{Future, poll_fn}, io, marker::PhantomData, os::fd::AsRawFd, pin::{Pin, pin}, rc::Rc, task::Poll, time::{Duration, Instant}};

pub struct Req<'a> { pub method: &'a str, pub path: &'a str, pub query: &'a str, pub body: &'a [u8], head: &'a [u8] }
impl<'a> Req<'a> {
    pub fn header(&self, name: &str) -> Option<&'a str> { head::find(self.head, name) }
}
pub type Stream = Pin<Box<dyn Future<Output = io::Result<()>>>>;
pub enum Body { /** What the handler wrote to `Ctx::out`. */ Out, Static(&'static [u8]), /** Runs after the head is sent and the request buffers are returned. */ Stream(Stream) }
pub struct Reply { pub status: u16, pub ctype: &'static str, /** Raw header lines, each ending in CRLF. */ pub extra: &'static str, pub body: Body }
pub struct Ctx {
    pub out: Vec<u8>,
    /// Runtime response header lines, each ending in CRLF. Prefer using Self::header.
    pub head: Vec<u8>,
    fd: i32,
    stream: Cell<u32>,
    chunked: bool,
}
impl Ctx {
    /// The client side of the `Body::Stream` this handler is about to return.
    pub fn stream(&self) -> Out {
        if self.stream.get() == 0 { self.stream.set(rt::stream_id()) }
        Out { fd: self.fd, id: self.stream.get(), chunked: self.chunked, _local: PhantomData }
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
pub struct Out { fd: i32, id: u32, chunked: bool, _local: PhantomData<*const ()> }
impl Out {
    /// Sends one piece. Only one send can be under way, and one that was dropped before it finished ends the stream.
    pub async fn send(&self, d: &[u8]) -> io::Result<()> {
        if d.is_empty() { return Ok(()) }
        if !rt::stream_busy(self.fd, self.id, true) { return Err(io::ErrorKind::NotConnected.into()) }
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
    pub fn closed(&self) -> bool { !rt::stream_open(self.fd, self.id) || match rt::peek(self.fd) { Ok(n) => n == 0, Err(e) => e.kind() != io::ErrorKind::WouldBlock } }
    pub(crate) fn watch(&self) { if rt::stream_open(self.fd, self.id) { rt::watch(self.fd) } }
}
fn hex(b: &mut Vec<u8>, n: usize) { let mut i = (usize::BITS - n.leading_zeros()).div_ceil(4).max(1); while i > 0 { i -= 1; b.push(b"0123456789abcdef"[n >> (i * 4) & 15]) } }

const HEAD: usize = 16 << 10;
const BODY: usize = 1 << 20;
/// Connections in all. The last RESERVE of them get one reply, no stream and little time, so that health checks
/// are answered while everything else is taken.
const MAX: usize = 4096;
const RESERVE: usize = 64;
const RESERVE_TIME: Duration = Duration::from_millis(if cfg!(test) { 30 } else { 1000 });
const DRAIN_BYTES: usize = 64 << 10;
const DRAIN_TIME: Duration = Duration::from_secs(1);

/// Limits for a single listener. The request clock starts when its first bytes are read.
#[derive(Clone, Copy)]
pub struct Limits { pub body_bytes: usize, pub request_time: Duration }
impl Default for Limits {
    fn default() -> Self { Self { body_bytes: BODY, request_time: Duration::from_secs(10) } }
}

pub async fn serve<H: AsyncFn(&Req<'_>, &mut Ctx) -> Reply>(addr: &str, h: &'static H) -> io::Result<()> {
    serve_with_limits(addr, Limits::default(), h).await
}

pub async fn serve_with_limits<H: AsyncFn(&Req<'_>, &mut Ctx) -> Reply>(addr: &str, limits: Limits, h: &'static H) -> io::Result<()> {
    if Instant::now().checked_add(limits.request_time).is_none() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "request time limit is too large"));
    }
    memory::at_least(limits.body_bytes.saturating_mul(2));
    let l = std::net::TcpListener::bind(addr)?; l.set_nonblocking(true)?;
    let l = Io::new(l.into())?;
    // The other descriptors are for databases, upstreams and files.
    let max = MAX.min((rt::descriptors(MAX as u64 * 3 / 2) as usize / 4 * 3).max(1));
    listen(l, max, move |fd, b, last| request(fd, b, last, limits, h)).await
}

async fn listen<F>(l: Io, max: usize, request: impl Fn(i32, Vec<u8>, bool) -> F + 'static) -> io::Result<()>
where F: Future<Output = Next> + 'static {
    let work = Rc::new(Work { request, spare: RefCell::default() });
    let mut accepted = 0;
    while !rt::draining() {
        let fd = match rt::accept(l.fd()).await {
            Ok(fd) => fd,
            Err(e) if e.kind() == io::ErrorKind::ConnectionAborted && rt::draining() => break,
            Err(_) => { rt::sleep(std::time::Duration::from_millis(20)).await; continue }
        };
        // Over the limit the descriptor is dropped, which closes it.
        let open = Rc::strong_count(&work) - 1;
        if open < max {
            rt::nodelay(fd.as_raw_fd());
            if let Ok(io) = Io::new(fd) { rt::spawn(conn(io, work.clone(), open >= max - RESERVE.min(max / 8), rt::live())); }
        }
        accepted += 1;
        if accepted == 32 {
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

struct Work<H, F> {
    request: H,
    spare: RefCell<Vec<Pin<Box<Option<F>>>>>,
}

enum Next { Close, Request(Vec<u8>), Stream { run: Stream, id: u32, chunked: bool } }

async fn conn<F>(io: Io, work: Rc<Work<impl Fn(i32, Vec<u8>, bool) -> F, F>>, last: bool, _live: rt::Live)
where F: Future<Output = Next> {
    let mut b = Vec::new();
    let mut timeout = if last { 1 } else { 3 };
    loop {
        if b.is_empty() && !matches!(io.read_idle(&mut b, timeout).await, Ok(1..)) {
            give_buf(b);
            break;
        }
        timeout = 75;
        let mut slot = work.spare.borrow_mut().pop().unwrap_or_else(|| Box::pin(None));
        slot.as_mut().set(Some((work.request)(io.fd(), b, last)));
        let next = poll_fn(|cx| {
            // SAFETY: the Some payload is never moved while pinned. Pin::set drops it in place.
            unsafe { slot.as_mut().map_unchecked_mut(|f| f.as_mut().unwrap()) }.poll(cx)
        }).await;
        slot.as_mut().set(None);
        {
            let mut spare = work.spare.borrow_mut();
            if spare.len() < 8 { spare.push(slot) }
        }
        match next {
            Next::Close => break,
            Next::Request(rest) => b = rest,
            Next::Stream { run: mut stream, id, chunked } => {
                let fd = io.fd();
                rt::open_stream(fd, id);
                let result = poll_fn(|cx| {
                    rt::watch(fd);
                    if rt::disconnected(fd) { return Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into())) }
                    stream.as_mut().poll(cx)
                }).await;
                // A send cut short left part of a chunk behind, so nothing can follow it.
                let whole = rt::stream_busy(fd, id, true);
                rt::open_stream(fd, 0);
                if result.is_ok() && whole && chunked { let _ = io.write(b"0\r\n\r\n", &[]).await; }
                break;
            }
        }
    }
    if Rc::strong_count(&work) == 2 { *work.spare.borrow_mut() = Vec::new(); }
}

struct Parts { head: usize, len: usize, keep: bool, v11: bool, expect: bool, m: usize, t: usize }
enum Parsed { Partial, Bad(i64), Done(Parts) }
fn parse_head(b: &[u8], body_limit: usize) -> Parsed {
    match request_head(&b[..b.len().min(HEAD)], body_limit) {
        Ok(result) => result,
        Err(head::Error::Partial) if b.len() < HEAD => Parsed::Partial,
        Err(head::Error::Partial | head::Error::Fields) => Parsed::Bad(431),
        Err(head::Error::Syntax) => Parsed::Bad(400),
    }
}

fn request_head(b: &[u8], body_limit: usize) -> Result<Parsed, head::Error> {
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
        if name.eq_ignore_ascii_case(b"transfer-encoding") { transfer = true; }
        if name.eq_ignore_ascii_case(b"content-length") {
            if length.is_some() { return Err(head::Error::Syntax) }
            length = Some(head::decimal(value)?);
        }
        if name.eq_ignore_ascii_case(b"host") && std::mem::replace(&mut host, true) { return Err(head::Error::Syntax) }
        if name.eq_ignore_ascii_case(b"expect") && value.eq_ignore_ascii_case(b"100-continue") { expect = v11 }
        if name.eq_ignore_ascii_case(b"connection") && value.split(|&b| b == b',').any(|v| head::ows(v).eq_ignore_ascii_case(b"close")) { keep = false }
    }
    if transfer { return Ok(Parsed::Bad(411)) }
    let head = b.len() - rest.len();
    let Some(len) = length.unwrap_or(Some(0)).filter(|&n| n <= body_limit).and_then(|n| head.checked_add(n)) else { return Ok(Parsed::Bad(413)) };
    if v11 && !host { return Err(head::Error::Syntax) }
    Ok(Parsed::Done(Parts { head, len, keep, v11, expect, m: method.len(), t: target.len() }))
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
    let mut cx = Ctx { out: take_buf(), head: Vec::new(), fd, stream: Cell::new(0), chunked: p.v11 };
    let target = std::str::from_utf8(&b[p.m + 1..p.m + 1 + p.t]).unwrap();
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let req = Req { method: std::str::from_utf8(&b[..p.m]).unwrap_or(""), path, query, body: &b[p.head..p.len], head: &b[..p.head] };
    let mut rep = h(&req, &mut cx).await;
    if last && matches!(rep.body, Body::Stream(_)) { rep = Reply { status: 503, ctype: "text/plain", extra: "retry-after: 5\r\n", body: Body::Static(b"too many connections") } }
    let keep = p.keep && !last && !matches!(rep.body, Body::Stream(_)) && !rt::draining();
    let rep = respond(fd, &req, &cx, t, keep, rep).await;
    let id = cx.stream.get();
    give_buf(cx.out);
    match rep {
        Ok(Some(run)) => { give_buf(b); Next::Stream { run, id, chunked: p.v11 } }
        Ok(_) if keep => {
            b.drain(..p.len);
            if b.is_empty() { give_buf(b); b = Vec::new(); }
            Next::Request(b)
        }
        _ => { give_buf(b); Next::Close }
    }
}

/// Writes a reply, of which `kept` bytes stay in memory until the client has taken them.
async fn send(fd: i32, a: &[u8], b: &[u8], kept: usize) -> io::Result<()> {
    let mut held = Held::default();
    if held.set(kept) { rt::write_fd(fd, a, b).await } else { rt::write_in(fd, a, b, Instant::now() + HURRY).await }
}

async fn reject(fd: i32, status: i64) -> Next {
    let mut o = take_buf();
    o.extend_from_slice(b"HTTP/1.1 "); json::num(&mut o, status, 3);
    o.extend_from_slice(b" x\r\ncontent-length: 0\r\nconnection: close\r\n");
    if status == 503 { o.extend_from_slice(b"retry-after: 1\r\n") }
    o.extend_from_slice(b"\r\n");
    let sent = rt::write_fd(fd, &o, &[]).await;
    give_buf(o);
    if sent.is_ok() { rt::drain_input(fd, DRAIN_BYTES, Instant::now() + DRAIN_TIME).await; }
    Next::Close
}

/// Sends the head and a complete body. A stream is returned to be run, unless this reply has no body.
async fn respond(fd: i32, req: &Req<'_>, cx: &Ctx, t: Instant, keep: bool, mut rep: Reply) -> io::Result<Option<Stream>> {
    if !(200..600).contains(&rep.status) {
        log::event("error", "invalid response status", &[("status", F::N(rep.status.into()))]);
        rep = Reply { status: 500, ctype: "text/plain", extra: "", body: Body::Static(b"") };
    }
    // A proxy expects no body here and would take one for the next reply.
    let empty = matches!(rep.status, 204 | 304);
    let mut o = take_buf();
    o.extend_from_slice(b"HTTP/1.1 "); json::num(&mut o, rep.status.into(), 3);
    o.extend_from_slice(b" x\r\ncontent-type: "); o.extend_from_slice(rep.ctype.as_bytes());
    let body: &[u8] = match &rep.body { _ if empty => &[], Body::Out => &cx.out, Body::Static(s) => s, Body::Stream(_) => &[] };
    if matches!(rep.body, Body::Stream(_)) {
        // HTTP/1.0 has no chunks: there the end of the connection ends the body.
        if cx.chunked && !empty { o.extend_from_slice(b"\r\ntransfer-encoding: chunked") }
        o.extend_from_slice(b"\r\ncache-control: no-store\r\n")
    } else if empty { o.extend_from_slice(b"\r\n") } else { o.extend_from_slice(b"\r\ncontent-length: "); json::num(&mut o, body.len() as i64, 1); o.extend_from_slice(b"\r\n") }
    o.extend_from_slice(rep.extra.as_bytes());
    o.extend_from_slice(&cx.head);
    if !keep { o.extend_from_slice(b"connection: close\r\n") }
    o.extend_from_slice(b"\r\n");
    log::event("info", "request", &[("method", F::S(req.method)), ("path", F::S(req.path)), ("status", F::N(rep.status.into())), ("us", F::N(t.elapsed().as_micros() as i64))]);
    let sent = send(fd, &o, if req.method == "HEAD" { &[] } else { body }, cx.out.len()).await;
    give_buf(o);
    sent.map(|()| match rep.body { Body::Stream(s) if !empty && req.method != "HEAD" => Some(s), _ => None })
}

#[cfg(test)]
impl Ctx { fn test() -> Self { Ctx { out: Vec::new(), head: Vec::new(), fd: -1, stream: Cell::new(0), chunked: true } } }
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
