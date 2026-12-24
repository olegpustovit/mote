//! HTTP/1.1 behind a proxy. One task per connection; an idle connection holds no buffer.
use crate::{json, log::{self, F}, rt::{self, Io, give_buf, take_buf}};
use std::{cell::RefCell, future::{Future, poll_fn}, io, os::fd::IntoRawFd, pin::Pin, rc::Rc, task::Poll, time::Instant};

pub struct Req<'a> { pub method: &'a str, pub path: &'a str, pub query: &'a str, pub body: &'a [u8], head: &'a [u8] }
impl<'a> Req<'a> {
    pub fn header(&self, name: &str) -> Option<&'a str> {
        self.head.split(|b| *b == b'\n').skip(1).find_map(|l| { let (k, v) = l.split_at_checked(l.iter().position(|b| *b == b':')?)?; k.eq_ignore_ascii_case(name.as_bytes()).then(|| std::str::from_utf8(&v[1..]).ok().map(str::trim)).flatten() })
    }
}
pub type Stream = Pin<Box<dyn Future<Output = io::Result<()>>>>;
pub enum Body { /** What the handler wrote to `Ctx::out`. */ Out, Static(&'static [u8]), /** Runs after the head is sent and the request buffers are returned. */ Stream(Stream) }
pub struct Reply { pub status: u16, pub ctype: &'static str, /** Raw header lines, each ending in CRLF. */ pub extra: &'static str, pub body: Body }
pub struct Ctx {
    pub out: Vec<u8>,
    /// Runtime response header lines, each ending in CRLF. Prefer using Self::header.
    pub head: Vec<u8>,
    fd: i32,
}
impl Ctx {
    pub fn stream(&self) -> Out { Out(self.fd) }
    /// Adds one header line to this response.
    pub fn header(&mut self, name: &str, value: &str) {
        if !token(name.as_bytes()) || value.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0)) {
            log::event("error", "invalid response header", &[]);
            return;
        }
        self.head.extend_from_slice(name.as_bytes());
        self.head.extend_from_slice(b": ");
        self.head.extend_from_slice(value.as_bytes());
        self.head.extend_from_slice(b"\r\n");
    }
}
fn token(s: &[u8]) -> bool {
    !s.is_empty() && s.iter().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(b))
}
/// The client side of a streaming reply. Valid inside the `Body::Stream` future, which the connection owns.
pub struct Out(i32);
impl Out {
    pub async fn send(&self, d: &[u8]) -> io::Result<()> {
        if d.is_empty() { return Ok(()) }
        let mut b = take_buf();
        hex(&mut b, d.len()); b.extend_from_slice(b"\r\n"); b.extend_from_slice(d); b.extend_from_slice(b"\r\n");
        let r = rt::write_fd(self.0, &b, &[]).await; give_buf(b); r
    }
    pub fn closed(&self) -> bool { let mut b = 0u8; let n = unsafe { libc::recv(self.0, (&raw mut b).cast(), 1, libc::MSG_PEEK | libc::MSG_DONTWAIT) }; n == 0 || n < 0 && io::Error::last_os_error().kind() != io::ErrorKind::WouldBlock }
    pub(crate) fn watch(&self) { rt::watch(self.0) }
}
fn hex(b: &mut Vec<u8>, n: usize) { let mut i = (usize::BITS - n.leading_zeros()).div_ceil(4).max(1); while i > 0 { i -= 1; b.push(b"0123456789abcdef"[n >> (i * 4) & 15]) } }

const HEAD: usize = 16 << 10;
const BODY: usize = 1 << 20;
const MAX: usize = 4096;

pub async fn serve<H: AsyncFn(&Req<'_>, &mut Ctx) -> Reply>(addr: &str, h: &'static H) -> io::Result<()> {
    let l = std::net::TcpListener::bind(addr)?; l.set_nonblocking(true)?;
    let l = Io::new(l.into_raw_fd())?;
    listen(l, move |fd, b| request(fd, b, h)).await
}

async fn listen<F>(l: Io, request: impl Fn(i32, Vec<u8>) -> F + 'static) -> io::Result<()>
where F: Future<Output = Next> + 'static {
    let work = Rc::new(Work { request, spare: RefCell::default() });
    let mut accepted = 0;
    while !rt::draining() {
        let fd = match rt::accept(l.fd()).await {
            Ok(fd) => fd,
            Err(e) if e.kind() == io::ErrorKind::ConnectionAborted && rt::draining() => break,
            Err(_) => { rt::sleep(std::time::Duration::from_millis(20)).await; continue }
        };
        if Rc::strong_count(&work) > MAX {
            // SAFETY: accept returned a new descriptor; no Io owns it yet.
            unsafe { libc::close(fd) };
        } else {
            rt::nodelay(fd);
            if let Ok(io) = Io::new(fd) { rt::spawn(conn(io, work.clone(), rt::live())); }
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

enum Next { Close, Request(Vec<u8>), Stream(Stream) }

async fn conn<F>(io: Io, work: Rc<Work<impl Fn(i32, Vec<u8>) -> F, F>>, _live: rt::Live)
where F: Future<Output = Next> {
    let mut b = Vec::new();
    let mut timeout = 3;
    loop {
        if b.is_empty() && !matches!(io.read_idle(&mut b, timeout).await, Ok(1..)) {
            give_buf(b);
            break;
        }
        timeout = 75;
        let mut slot = work.spare.borrow_mut().pop().unwrap_or_else(|| Box::pin(None));
        slot.as_mut().set(Some((work.request)(io.fd(), b)));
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
            Next::Stream(mut stream) => {
                let fd = io.fd();
                let result = poll_fn(|cx| {
                    rt::watch(fd);
                    if rt::disconnected(fd) { return Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into())) }
                    stream.as_mut().poll(cx)
                }).await;
                if result.is_ok() { let _ = io.write(b"0\r\n\r\n", &[]).await; }
                break;
            }
        }
    }
    if Rc::strong_count(&work) == 2 { *work.spare.borrow_mut() = Vec::new(); }
}

struct Parts { head: usize, len: usize, keep: bool, m: usize, t: usize }
enum Parsed { Partial, Bad(i64), Done(Parts) }
fn parse(b: &[u8]) -> Parsed {
    let mut hs = [httparse::EMPTY_HEADER; 48];
    let mut r = httparse::Request::new(&mut hs);
    let head = match r.parse(b) { Ok(httparse::Status::Complete(n)) => n, Ok(_) if b.len() < HEAD => return Parsed::Partial, Ok(_) => return Parsed::Bad(431), Err(_) => return Parsed::Bad(400) };
    if head > HEAD { return Parsed::Bad(431) }
    let (mut cl, mut keep) = (None, r.version == Some(1));
    for x in r.headers.iter() {
        // One framing only: anything a proxy and this parser could read differently is refused.
        if x.name.eq_ignore_ascii_case("transfer-encoding") { return Parsed::Bad(411) }
        if x.name.eq_ignore_ascii_case("content-length") { if cl.is_some() || x.value.is_empty() || !x.value.iter().all(u8::is_ascii_digit) { return Parsed::Bad(400) } cl = std::str::from_utf8(x.value).ok().and_then(|v| v.parse::<usize>().ok()); if cl.is_none_or(|n| n > BODY) { return Parsed::Bad(413) } }
        if x.name.eq_ignore_ascii_case("connection") && x.value.split(|b| *b == b',').any(|v| v.trim_ascii().eq_ignore_ascii_case(b"close")) { keep = false }
    }
    let len = head + cl.unwrap_or(0);
    if b.len() < len { return Parsed::Partial }
    // Require canonical line endings and a single space between request-line fields.
    let line = b[..head].split(|x| *x == b'\n').next().unwrap_or_default();
    if !b[0].is_ascii_uppercase()
        || line.len() != r.method.unwrap().len() + r.path.unwrap().len() + 11
        || b[..head].iter().enumerate().any(|(i, x)| match x {
            b'\r' => b.get(i + 1) != Some(&b'\n'),
            b'\n' => i == 0 || b[i - 1] != b'\r',
            _ => false,
        }) { return Parsed::Bad(400) }
    Parsed::Done(Parts { head, len, keep, m: r.method.map_or(0, str::len), t: r.path.map_or(0, str::len) })
}

async fn request<H: AsyncFn(&Req<'_>, &mut Ctx) -> Reply>(fd: i32, mut b: Vec<u8>, h: &'static H) -> Next {
    let p = loop {
        match parse(&b) {
            Parsed::Done(p) => break p,
            Parsed::Partial => if !matches!(rt::read_fd(fd, &mut b, 10).await, Ok(1..)) {
                give_buf(b);
                return Next::Close;
            },
            Parsed::Bad(st) => {
                give_buf(b);
                let mut o = take_buf();
                o.extend_from_slice(b"HTTP/1.1 "); json::num(&mut o, st, 3);
                o.extend_from_slice(b" x\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
                let _ = rt::write_fd(fd, &o, &[]).await;
                give_buf(o);
                return Next::Close;
            }
        }
    };
    let t = Instant::now();
    let mut cx = Ctx { out: take_buf(), head: Vec::new(), fd };
    let target = std::str::from_utf8(&b[p.m + 1..p.m + 1 + p.t]).unwrap();
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let req = Req { method: std::str::from_utf8(&b[..p.m]).unwrap_or(""), path, query, body: &b[p.head..p.len], head: &b[..p.head] };
    let rep = h(&req, &mut cx).await;
    let keep = p.keep && !matches!(rep.body, Body::Stream(_)) && !rt::draining();
    let rep = respond(fd, &req, &cx, t, keep, rep).await;
    give_buf(cx.out);
    match rep {
        Ok(Body::Stream(s)) if req.method != "HEAD" => { give_buf(b); Next::Stream(s) }
        Ok(_) if keep => {
            b.drain(..p.len);
            if b.is_empty() { give_buf(b); b = Vec::new(); }
            Next::Request(b)
        }
        _ => { give_buf(b); Next::Close }
    }
}

async fn respond(fd: i32, req: &Req<'_>, cx: &Ctx, t: Instant, keep: bool, rep: Reply) -> io::Result<Body> {
    let mut o = take_buf();
    o.extend_from_slice(b"HTTP/1.1 "); json::num(&mut o, rep.status.into(), 3);
    o.extend_from_slice(b" x\r\ncontent-type: "); o.extend_from_slice(rep.ctype.as_bytes());
    let body: &[u8] = match &rep.body { Body::Out => &cx.out, Body::Static(s) => s, Body::Stream(_) => &[] };
    if matches!(rep.body, Body::Stream(_)) { o.extend_from_slice(b"\r\ntransfer-encoding: chunked\r\ncache-control: no-store\r\n") } else { o.extend_from_slice(b"\r\ncontent-length: "); json::num(&mut o, body.len() as i64, 1); o.extend_from_slice(b"\r\n") }
    o.extend_from_slice(rep.extra.as_bytes());
    o.extend_from_slice(&cx.head);
    if !keep { o.extend_from_slice(b"connection: close\r\n") }
    o.extend_from_slice(b"\r\n");
    log::event("info", "request", &[("method", F::S(req.method)), ("path", F::S(req.path)), ("status", F::N(rep.status.into())), ("us", F::N(t.elapsed().as_micros() as i64))]);
    let sent = rt::write_fd(fd, &o, if req.method == "HEAD" { &[] } else { body }).await;
    give_buf(o);
    sent.map(|()| rep.body)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(matches!(parse(b"GET / HTTP/1.1\r\nContent-Length: 0\r\nContent-Length: 0\r\n\r\n"), Parsed::Bad(400)));
        assert!(matches!(parse(b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n"), Parsed::Bad(411)));
        let mut b = b"GET / HTTP/1.1\r\nHost: ".to_vec();
        b.resize(HEAD, b'a');
        b.extend_from_slice(b"\r\n\r\n");
        assert!(matches!(parse(&b), Parsed::Bad(431)));
    }

    #[test]
    fn runtime_headers_skip_entire_invalid_line() {
        let mut cx = Ctx { out: Vec::new(), head: Vec::new(), fd: -1 };
        assert_eq!(cx.head.capacity(), 0);
        cx.header("Set-Cookie", "sid=abc; HttpOnly");
        cx.header("Bad\nName", "ignored");
        cx.header("Location", "/ok\r\nLocation: /other");
        cx.header("Location", "/ok\0");
        cx.header("Location", "/ok");
        assert_eq!(cx.head, b"Set-Cookie: sid=abc; HttpOnly\r\nLocation: /ok\r\n");
    }
}
