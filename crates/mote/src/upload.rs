//! Request bodies read piece by piece, for routes that choose it. Nothing is taken from the socket before the handler
//! asks, so a client is never faster than the app. `http::serve` uses none of this.
use crate::{client::{self, Response, Wire}, head, http::{self, Ctx, Next, Parsed, Reply, Req}, log::{self, F}, memory::{self, Held}, rt::{self, Io, PIECE, give_buf}, sys};
use std::{future::poll_fn, io::{self, ErrorKind}, pin::pin, task::Poll, time::{Duration, Instant}};

/// How a route takes its body, decided from the head alone.
pub enum Take { /** In memory, up to this many bytes, as `Req::body`. */ Whole(usize), /** Through `Ctx::upload`, up to this many bytes. */ Stream(u64) }

#[derive(Clone, Copy)]
pub struct Limits {
    /// For the head, and for a body taken whole.
    pub request_time: Duration,
    /// Streamed bodies at one time, in this process. One more is refused with 503.
    pub at_once: usize,
    /// A streamed body must bring this many bytes in each such time spent waiting for the client. Time the app takes does not count.
    pub pace: (u64, Duration),
}
impl Default for Limits {
    fn default() -> Self { Self { request_time: Duration::from_secs(10), at_once: 256, pace: (16 << 10, Duration::from_secs(20)) } }
}

const LINGER_BYTES: usize = 64 << 20;
const LINGER_TIME: Duration = Duration::from_secs(5);
/// Left alone, the kernel lets the buffer of a fast sender grow to many megabytes.
const RECEIVE: i32 = 128 << 10;
/// Extension bytes and trailers beyond any real use. Extensions may also grow with the data, because some clients sign each chunk.
const EXTRA: u64 = 4096;

/// The request body of a route that takes it as a stream. Empty on every other route.
pub struct Upload { body: Option<Box<Body>>, /** The client. */ fd: i32, /** `relay` found that the client had left. */ gone: bool }
struct Body { fd: i32, left: Left, /** Came with the head: first of the body, then of the next request. */ early: Vec<u8>, at: usize, expect: bool, limit: u64, got: u64, pace: Pace, piece: Vec<u8>, slot: Option<rt::TransferSlot> }
enum Left { Length(u64), Chunks(Chunks), Done, Failed(ErrorKind) }
enum Pace { By(Instant), Each { bytes: u64, time: Duration, got: u64, waited: Duration } }

/// A collected upload, charged to the memory budget until dropped. It must stay on the collecting loop.
pub struct Collected { bytes: Vec<u8>, _held: Held }
impl Collected {
    /// Leave the reservation here and move out the bytes. Keep this guard on the loop
    /// until the bytes are freed. Cancelling a blocking wait does not stop its worker.
    pub fn take_bytes(&mut self) -> Vec<u8> { std::mem::take(&mut self.bytes) }
}
impl std::ops::Deref for Collected { type Target = [u8]; fn deref(&self) -> &[u8] { &self.bytes } }

impl Upload {
    pub(crate) fn none(fd: i32) -> Self { Upload { body: None, fd, gone: false } }
    /// The length the client stated. None for a chunked body.
    pub fn len(&self) -> Option<u64> { self.body.as_ref().map_or(Some(0), |b| match b.left { Left::Length(n) => Some(b.got + n), Left::Done => Some(b.got), _ => None }) }
    pub fn is_empty(&self) -> bool { self.len() == Some(0) }
    /// Why reading failed, if it did. It tells a failed upload from a failed service in `relay`.
    pub fn error(&self) -> Option<io::Error> {
        if self.gone { return Some(ErrorKind::ConnectionReset.into()) }
        match self.body.as_ref()?.left { Left::Failed(kind) => Some(kind.into()), _ => None }
    }
    /// Appends what has arrived, as far as `b` has spare room (64 KB are made if it has none). 0 means the body is
    /// complete. While it waits for the client, an empty `b` holds no memory.
    pub async fn read(&mut self, b: &mut Vec<u8>) -> io::Result<usize> {
        match &mut self.body { Some(body) => body.read(b).await, None => Ok(0) }
    }
    /// Collects the remaining body up to the application limit. Call after checks that use only the
    /// request head. A fixed length above the limit is refused before reading or sending 100 Continue.
    /// A shared memory refusal returns OutOfMemory; exhaustion of the route limit returns FileTooLarge.
    pub async fn collect(&mut self, limit: usize) -> io::Result<Collected> {
        let mut result = Collected { bytes: Vec::new(), _held: Held::default() };
        let Some(body) = &mut self.body else { return Ok(result) };
        let left = match body.left { Left::Length(n) => Some(n), Left::Done => Some(0), _ => None };
        if left.is_some_and(|n| n > limit as u64) { return Err(ErrorKind::FileTooLarge.into()) }
        if left.is_none() { body.limit = body.limit.min(body.got.saturating_add(limit as u64)); }
        while let Some(piece) = self.next().await? {
            let needed = result.bytes.len().checked_add(piece.len()).filter(|&n| n <= limit).ok_or(ErrorKind::FileTooLarge)?;
            if needed > result.bytes.capacity() {
                let size = result.bytes.capacity().saturating_mul(2).max(needed).min(limit);
                if !result._held.set(size) { return Err(ErrorKind::OutOfMemory.into()) }
                result.bytes.try_reserve_exact(size - result.bytes.len()).map_err(|_| ErrorKind::OutOfMemory)?;
            }
            result.bytes.extend_from_slice(piece);
        }
        Ok(result)
    }

    /// The next piece, or None when the body is complete.
    pub async fn next(&mut self) -> io::Result<Option<&[u8]>> {
        let Some(body) = &mut self.body else { return Ok(None) };
        let mut piece = std::mem::take(&mut body.piece);
        piece.clear();
        let n = body.read(&mut piece).await?;
        body.piece = piece;
        Ok((n > 0).then_some(&body.piece[..]))
    }
}

impl Body {
    async fn read(&mut self, b: &mut Vec<u8>) -> io::Result<usize> {
        match self.left { Left::Done => return Ok(0), Left::Failed(kind) => return Err(kind.into()), _ => {} }
        // Also stands when this future is dropped half way through the interim reply.
        if std::mem::take(&mut self.expect) && self.at == self.early.len() {
            let left = std::mem::replace(&mut self.left, Left::Failed(ErrorKind::BrokenPipe));
            rt::write_fd(self.fd, b"HTTP/1.1 100 Continue\r\n\r\n", &[]).await?;
            self.left = left;
        }
        let from = b.len();
        loop {
            let r = self.some(b).await.and_then(|n| if n == 0 { Err(ErrorKind::UnexpectedEof.into()) } else { self.accept(b, from) });
            if let Err(e) = r { b.truncate(from); self.left = Left::Failed(e.kind()); return Err(e) }
            if matches!(self.left, Left::Done) { self.slot = None; self.piece = Vec::new() }
            if b.len() > from || matches!(self.left, Left::Done) { return Ok(b.len() - from) }
        }
    }
    /// Raw bytes, framing included.
    async fn some(&mut self, b: &mut Vec<u8>) -> io::Result<usize> {
        let most = if let Left::Length(n) = self.left { n } else { u64::MAX };
        if self.at < self.early.len() {
            if b.capacity() == b.len() { b.reserve_exact(PIECE) }
            let n = (self.early.len() - self.at).min(b.capacity() - b.len()).min(usize::try_from(most).unwrap_or(usize::MAX));
            b.extend_from_slice(&self.early[self.at..self.at + n]);
            self.at += n;
            return Ok(n);
        }
        (self.early, self.at) = (Vec::new(), 0);
        let most = usize::try_from(most).unwrap_or(usize::MAX);
        loop {
            let start = Instant::now();
            let mut at = match &self.pace { Pace::By(at) => *at, Pace::Each { time, waited, .. } => start + time.saturating_sub(*waited) };
            let stop = rt::last_moment();
            if let Some(stop) = stop { if start >= stop { return Err(ErrorKind::ConnectionAborted.into()) } at = at.min(stop) }
            let r = {
                let mut read = pin!(rt::read_most(self.fd, b, most, at));
                // Shutdown wakes every task, and shortens a wait that began before it.
                poll_fn(|cx| if stop.is_none() && rt::draining() { Poll::Ready(Err(ErrorKind::Interrupted.into())) } else { read.as_mut().poll(cx) }).await
            };
            if let Pace::Each { bytes, got, waited, time: _ } = &mut self.pace {
                *waited += start.elapsed();
                *got += *r.as_ref().unwrap_or(&0) as u64;
                if *got >= *bytes { (*got, *waited) = (0, Duration::ZERO) }
            }
            match r {
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::TimedOut && stop.is_some_and(|s| Instant::now() >= s) => return Err(ErrorKind::ConnectionAborted.into()),
                r => return r,
            }
        }
    }
    /// Leaves only data in `b[from..]`. What follows the body goes back to `early`.
    fn accept(&mut self, b: &mut Vec<u8>, from: usize) -> io::Result<()> {
        match &mut self.left {
            Left::Length(n) => {
                *n -= (b.len() - from) as u64;
                if *n == 0 { self.left = Left::Done }
            }
            Left::Chunks(c) => {
                let (data, used) = c.decode(&mut b[from..], self.limit)?;
                if c.at == At::End {
                    // These bytes came out of `early` and are still there, unless the socket was read, which empties it.
                    let over = b.len() - from - used;
                    if self.early.is_empty() { self.early = b[from + used..].to_vec() } else { self.at -= over }
                    self.left = Left::Done;
                }
                b.truncate(from + data);
            }
            _ => {}
        }
        self.got += (b.len() - from) as u64;
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum At { Size, Extension, SizeLf, Data, DataCr, DataLf, Trailer, End }
/// RFC 9112 chunks, without what readers are known to disagree on: no bare CR or LF, no space around the size.
struct Chunks { at: At, size: u64, digits: u8, extra: u64, got: u64, trailer: Vec<u8> }
impl Chunks {
    fn new() -> Self { Self { at: At::Size, size: 0, digits: 0, extra: 0, got: 0, trailer: Vec::new() } }
    /// Moves the data together at the start of `b`. Returns the ends of the data and of what was read.
    fn decode(&mut self, b: &mut [u8], limit: u64) -> io::Result<(usize, usize)> {
        const BAD: ErrorKind = ErrorKind::InvalidData;
        let (mut r, mut w) = (0, 0);
        while r < b.len() && self.at != At::End {
            if self.at == At::Data {
                let n = usize::try_from(self.size).unwrap_or(usize::MAX).min(b.len() - r);
                if r != w { b.copy_within(r..r + n, w) }
                (r, w) = (r + n, w + n);
                (self.size, self.got) = (self.size - n as u64, self.got + n as u64);
                if self.size == 0 { self.at = At::DataCr }
                continue;
            }
            let c = b[r];
            r += 1;
            self.at = match (self.at, c) {
                (At::Size, b'0'..=b'9' | b'a'..=b'f' | b'A'..=b'F') if self.digits < 16 => {
                    self.digits += 1;
                    self.size = self.size << 4 | u64::from((c as char).to_digit(16).unwrap_or(0));
                    At::Size
                }
                (At::Size, b'\r') if self.digits > 0 => At::SizeLf,
                (At::Size, b';') if self.digits > 0 => At::Extension,
                (At::Extension, b'\r') => At::SizeLf,
                (At::Extension, _) if head::value(&[c]) && self.extra <= EXTRA + self.got => { self.extra += 1; At::Extension }
                (At::SizeLf, b'\n') => {
                    self.digits = 0;
                    if self.size > limit - self.got { return Err(ErrorKind::FileTooLarge.into()) }
                    if self.size == 0 { At::Trailer } else { At::Data }
                }
                (At::DataCr, b'\r') => At::DataLf,
                (At::DataLf, b'\n') => At::Size,
                (At::Trailer, _) if self.trailer.len() < EXTRA as usize => {
                    self.trailer.push(c);
                    if self.trailer == b"\r\n" || self.trailer.ends_with(b"\r\n\r\n") { trailer(&self.trailer).map_err(|_| BAD)?; At::End } else { At::Trailer }
                }
                _ => return Err(BAD.into()),
            };
        }
        Ok((w, r))
    }
}
/// Trailers are checked and dropped. One that would change the framing is an attack.
fn trailer(mut b: &[u8]) -> Result<(), head::Error> {
    let mut left = 16;
    while let Some((name, _)) = head::field(&mut b, &mut left)? {
        if ["content-length", "transfer-encoding", "host"].iter().any(|n| name.eq_ignore_ascii_case(n.as_bytes())) { return Err(head::Error::Syntax) }
    }
    if b.is_empty() { Ok(()) } else { Err(head::Error::Syntax) }
}

/// The status that tells a client why its upload failed. The connection closes after any reply to an unfinished body.
pub fn status(e: &io::Error) -> u16 {
    match e.kind() {
        ErrorKind::InvalidData | ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset | ErrorKind::BrokenPipe => 400,
        ErrorKind::TimedOut => 408,
        ErrorKind::AlreadyExists => 409,
        ErrorKind::FileTooLarge => 413,
        ErrorKind::ConnectionAborted | ErrorKind::OutOfMemory => 503,
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded => 507,
        _ => 500,
    }
}

/// As `http::serve`, with `take` choosing for each request, from its head, how the body is read. Its `Req` has no body yet.
/// Chunked bodies are accepted on every route.
pub async fn serve<H: AsyncFn(&Req<'_>, &mut Ctx) -> Reply>(addr: &str, limits: Limits, take: fn(&Req<'_>) -> Take, h: &'static H) -> io::Result<()> {
    serve_on(std::net::TcpListener::bind(addr)?, limits, take, h).await
}

/// Serves uploads on the supplied listener, on one loop regardless of [rt::loops].
pub async fn serve_on<H: AsyncFn(&Req<'_>, &mut Ctx) -> Reply>(listener: std::net::TcpListener, limits: Limits, take: fn(&Req<'_>) -> Take, h: &'static H) -> io::Result<()> {
    let limits = prepare(&listener, limits)?;
    http::listen::<false, _>(Io::new(listener.into())?, move |fd, b, last| request(fd, b, last, limits, take, h)).await
}

/// Like [serve_on], with up to the number of loops configured by [rt::loops], which also says when a second one starts.
/// The handler is shared across loops. Each request future stays on the loop that starts it.
pub async fn serve_loops<H: AsyncFn(&Req<'_>, &mut Ctx) -> Reply + Sync>(listener: std::net::TcpListener, limits: Limits, take: fn(&Req<'_>) -> Take, h: &'static H) -> io::Result<()> {
    let limits = prepare(&listener, limits)?;
    let request = move |fd, b, last| request(fd, b, last, limits, take, h);
    if let Some(engine) = rt::engine() {
        return (engine.serve)(listener, http::dispatch(request)).await
    }
    http::listen::<true, _>(Io::new(listener.into())?, request).await
}
fn prepare(listener: &std::net::TcpListener, limits: Limits) -> io::Result<Limits> {
    if [limits.request_time, limits.pace.1].iter().any(|t| Instant::now().checked_add(*t).is_none()) {
        return Err(io::Error::new(ErrorKind::InvalidInput, "a time limit is too large"));
    }
    listener.set_nonblocking(true)?;
    Ok(Limits { at_once: limits.at_once.min(http::descriptors() / 16), ..limits })
}

async fn request<H: AsyncFn(&Req<'_>, &mut Ctx) -> Reply>(fd: i32, mut b: Vec<u8>, last: bool, limits: Limits, take: fn(&Req<'_>) -> Take, h: &'static H) -> Next {
    let end = Instant::now() + if last { limits.request_time.min(http::RESERVE_TIME) } else { limits.request_time };
    let p = loop {
        match http::parse(&b, usize::MAX, true) {
            Parsed::Done(p) => break p,
            Parsed::Bad(status) => { give_buf(b); return http::reject(fd, status).await }
            Parsed::Partial => {}
        }
        match rt::read_until(fd, &mut b, end).await {
            Ok(1..) => {}
            Err(e) if e.kind() == ErrorKind::TimedOut => { give_buf(b); return http::reject(fd, 408).await }
            _ => { give_buf(b); return Next::Close }
        }
    };
    let t = Instant::now();
    let length = (p.len - p.head) as u64;
    let early = b.split_off(p.head);
    let mut body = Body {
        fd, at: 0, expect: p.expect, limit: 0, got: 0, pace: Pace::By(end), piece: Vec::new(), slot: None,
        left: if p.chunked { Left::Chunks(Chunks::new()) } else if length > 0 { Left::Length(length) } else { Left::Done }, early,
    };
    let (mut whole, mut held) = (Vec::new(), Held::default());
    let mut refused = None;
    match take(&p.req(&b, &[])) {
        Take::Whole(most) => {
            body.limit = most as u64;
            memory::at_least(most.saturating_mul(2));
            if length > body.limit { refused = Some(413) }
            // Most requests have no body, and then there is nothing to make room for.
            while refused.is_none() && !matches!(body.left, Left::Done) {
                if whole.capacity() == whole.len() { whole.reserve(4096) }
                match body.read(&mut whole).await { Ok(0) => break, Ok(_) => if !held.set(whole.len()) { refused = Some(503) }, Err(e) => refused = Some(status(&e)) }
            }
        }
        Take::Stream(most) => {
            body.limit = most;
            if length > most { refused = Some(413) }
            else if !matches!(body.left, Left::Done) {
                body.slot = rt::Transfer::Upload.take(if last { 0 } else { limits.at_once });
                if body.slot.is_none() { refused = Some(503) }
                body.pace = Pace::Each { bytes: limits.pace.0, time: limits.pace.1, got: 0, waited: Duration::ZERO };
                rt::buffer(fd, sys::SO_RCVBUF, RECEIVE);
            }
        }
    }
    if let Some(status) = refused {
        log::event("info", "request refused", log::path_fields(&mut [("path", F::S("")), ("status", F::N(status.into()))], p.req(&b, &[]).path));
        give_buf(b);
        drop((whole, held));
        if http::refuse(fd, status.into()).await { linger(fd, last).await }
        return Next::Close;
    }
    let empty = matches!(body.left, Left::Done) && body.early.is_empty();
    let mut cx = Ctx::new(fd, p.v11);
    cx.upload.body = (!empty).then(|| Box::new(body));
    let req = p.req(&b, &whole);
    let rep = http::no_stream(last, h(&req, &mut cx).await);
    // Frees any unfinished upload's slot and the last piece before a long reply.
    let (done, rest) = match cx.upload.body.take() {
        Some(mut body) => { body.early.drain(..body.at); (matches!(body.left, Left::Done), body.early) }
        None => (true, Vec::new()),
    };
    let keep = done && p.keep && !last && cx.reusable(&rep) && !rt::draining();
    let sent = http::respond(fd, &req, &cx, t, keep, rep).await;
    give_buf(whole);
    give_buf(b);
    if !done && matches!(sent, Ok(None)) { linger(fd, last).await }
    cx.next(sent, keep.then_some(rest), !done)
}

/// After a reply that came before the end of the upload: closing at once would reset the connection, and the client
/// or proxy, still sending, could lose the reply.
pub(crate) async fn linger(fd: i32, hurry: bool) {
    rt::buffer(fd, sys::SO_RCVBUF, RECEIVE);
    let time = if hurry || rt::draining() { Duration::from_millis(500) } else { LINGER_TIME };
    rt::drain_input(fd, LINGER_BYTES, time).await;
}

/// Sends an upload on to an HTTP service as it arrives, and reads the head of the reply. `head` is the request line and
/// the header lines, each ending in CRLF, without the ones that frame the body and without the empty line.
/// A service that answers early or dies is heard at once, also while the client is slow. The rest of the upload is then unread.
/// If the client leaves, the call ends. In both cases `Upload::error` tells whose fault it was.
pub async fn relay<W: Wire>(mut w: W, head: &[u8], upload: &mut Upload) -> io::Result<Response<W>> {
    let length = upload.len();
    let mut o = head.to_vec();
    o.extend_from_slice(match length { Some(n) => format!("content-length: {n}\r\n\r\n"), None => "transfer-encoding: chunked\r\n\r\n".into() }.as_bytes());
    let mut going = w.write_unless_answered(&o).await;
    drop(o);
    while matches!(going, Ok(true)) {
        // The client may take its time, and the service may refuse or die meanwhile.
        let piece = {
            let (mut piece, mut answered) = (pin!(upload.next()), pin!(w.answered()));
            poll_fn(|cx| match piece.as_mut().poll(cx) { Poll::Ready(p) => Poll::Ready(Some(p)), Poll::Pending => answered.as_mut().poll(cx).map(|()| None) }).await
        };
        let Some(piece) = piece else { break };
        let Some(piece) = piece? else {
            if length.is_none() { going = w.write_unless_answered(b"0\r\n\r\n").await; }
            break;
        };
        if length.is_none() { going = w.write_unless_answered(format!("{:x}\r\n", piece.len()).as_bytes()).await; }
        if matches!(going, Ok(true)) { going = w.write_unless_answered(piece).await; }
        if length.is_none() && matches!(going, Ok(true)) { going = w.write_unless_answered(b"\r\n").await; }
    }
    // A service that refused may have closed already. What it said before that can still be read.
    let mut reply = pin!(client::send(w, b""));
    // Nobody waits for the answer once the client has left.
    let reply = poll_fn(|cx| {
        rt::watch(upload.fd);
        if rt::disconnected(upload.fd) { return Poll::Ready(None) }
        reply.as_mut().poll(cx).map(Some)
    }).await;
    let Some(reply) = reply else { upload.gone = true; return Err(ErrorKind::ConnectionReset.into()) };
    match (reply, going) { (Err(_), Err(e)) => Err(e), (r, _) => r }
}

/// The stream that hands on what is left of an upstream reply, for `Body::Stream`. The length is passed on if it is known.
pub fn hand_back<W: Wire + 'static>(c: &Ctx, mut from: Response<W>) -> http::Stream {
    let out = match from.length() { Some(n) => c.stream_sized(n), None => c.stream() };
    Box::pin(async move {
        while let Some(piece) = from.next().await? { out.send(piece).await? }
        Ok(())
    })
}

#[cfg(test)]
mod tests;
