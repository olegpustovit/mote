//! One idle HTTP/1.1 connection for one origin and dial policy.
use super::{Left, Response, Wire, head, receive, rt, send};
use crate::http::{self, Parsed};
use std::{cell::{Cell, RefCell}, io, rc::Rc, time::{Duration, Instant}};

/// One idle connection, reusable by concurrent local tasks (a miss opens another connection).
/// Create one per origin and dial/TLS policy; do not share it between different authorities.
pub struct Pool<W>(Rc<Idle<W>>);
/// A response tied to the pool that sent its request. Dropping it closes the connection.
pub struct Pooled<'a, W> { pool: &'a Pool<W>, response: Response<Slot<W>>, failed: bool, pub status: u16 }
struct Slot<W>(Option<W>);
impl<W: Wire> Wire for Slot<W> {
    async fn read(&mut self, b: &mut Vec<u8>, secs: u32) -> io::Result<usize> { self.0.as_mut().unwrap().read(b, secs).await }
    async fn write(&mut self, b: &[u8]) -> io::Result<()> { self.0.as_mut().unwrap().write(b).await }
}
impl<W: Wire + 'static> Pooled<'_, W> {
    pub fn limit(mut self, bytes: u64) -> Self { self.response = self.response.limit(bytes); self }
    pub fn header(&self, name: &str) -> Option<&str> { self.response.header(name) }
    pub fn length(&self) -> Option<u64> { self.response.length() }
    pub async fn next(&mut self) -> io::Result<Option<&[u8]>> {
        let part = self.response.next().await;
        self.failed |= part.is_err();
        part
    }
    /// Returns the connection only when this response was completely read and is reusable.
    pub fn recycle(self) { if !self.failed { self.pool.recycle(self.response); } }
}
struct Idle<W> {
    wire: RefCell<Option<(Instant, W)>>,
    reaping: Cell<bool>,
}
const IDLE: Duration = Duration::from_secs(5);

impl<W: Wire + 'static> Default for Pool<W> {
    fn default() -> Self { Self::new() }
}
impl<W: Wire + 'static> Pool<W> {
    pub fn new() -> Self { Self(Rc::new(Idle { wire: RefCell::new(None), reaping: Cell::new(false) })) }

    /// Sends exactly one complete, sized HTTP/1.1 request (no CONNECT, upgrade or chunked upload).
    /// A closed socket found before sending is a cache miss. An error after a write is attempted is
    /// returned without replay: the server may have acted even when it did not send a reply.
    pub async fn send(&self, req: &[u8], dial: impl AsyncFnOnce() -> io::Result<W>) -> io::Result<Pooled<'_, W>> {
        let keep = request_keep(req)?;
        let wire = match self.take() { Some(w) => w, None => dial().await? };
        Ok(self.finish(send(Slot(Some(wire)), req).await?, keep))
    }

    /// Like [`Self::send`], for a request the caller knows is safe to repeat (even if handled twice).
    /// If a reused connection closes or resets while reading the response head with no response
    /// bytes, try once on a freshly dialed connection. Even after a failed write, read the head
    /// first so a refusal is not hidden. Never retry a timeout, a partial response, or a failure
    /// on a fresh connection. Bound the entire call, including the dial, with the caller's deadline.
    pub async fn send_repeatable(&self, req: &[u8], dial: impl AsyncFn() -> io::Result<W>) -> io::Result<Pooled<'_, W>> {
        let keep = request_keep(req)?;
        if let Some(wire) = self.take() {
            let mut retry = false;
            let mut wire = Slot(Some(wire));
            // A failed write can mean the server sent a refusal before reading the whole body.
            let wrote = match wire.write(req).await {
                Ok(()) => true,
                Err(e) if e.kind() == io::ErrorKind::TimedOut => return Err(e),
                Err(_) => false,
            };
            let res = receive(wire, req, |e| {
                retry = matches!(e.kind(), io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted);
            }).await;
            if !retry { return Ok(self.finish(res?, keep && wrote)) }
        }
        Ok(self.finish(send(Slot(Some(dial().await?)), req).await?, keep))
    }

    fn take(&self) -> Option<W> {
        let old = self.0.wire.borrow_mut().take();
        match old {
            Some((until, mut w)) if until > Instant::now() => w.idle().then_some(w),
            _ => None,
        }
    }

    fn finish(&self, mut response: Response<Slot<W>>, keep: bool) -> Pooled<'_, W> {
        let status = response.status;
        response.reuse = keep && persistent(&response.b[..response.head], status);
        Pooled { pool: self, response, failed: false, status }
    }

    fn recycle(&self, mut response: Response<Slot<W>>) {
        if !response.reuse || !matches!(response.left, Left::Done | Left::Len(0)) || response.at != response.b.len() { return }
        let mut wire = response.w.0.take().unwrap();
        if !wire.idle() { return }
        let old = self.0.wire.replace(Some((Instant::now() + IDLE, wire)));
        drop(old);
        if self.0.reaping.replace(true) { return }
        let weak = Rc::downgrade(&self.0);
        rt::spawn(async move {
            let mut end = Instant::now() + IDLE;
            loop {
                rt::sleep(end.saturating_duration_since(Instant::now())).await;
                let Some(pool) = weak.upgrade() else { return };
                match pool.expire(Instant::now()) {
                    Some(until) => end = until,
                    None => return,
                }
            }
        });
    }
}

impl<W> Idle<W> {
    fn expire(&self, now: Instant) -> Option<Instant> {
        let next = self.wire.borrow().as_ref().map(|(until, _)| *until);
        if next.is_some_and(|until| until > now) { return next }
        self.reaping.set(false);
        let gone = self.wire.borrow_mut().take();
        drop(gone);
        None
    }
}

fn request_keep(req: &[u8]) -> io::Result<bool> {
    let Parsed::Done(p) = http::parse(req, usize::MAX, false) else { return Err(invalid()) };
    if !p.v11 || p.expect || p.len != req.len() || req.starts_with(b"CONNECT ") || !ordinary(&req[..p.head]) { return Err(invalid()) }
    Ok(p.keep)
}

fn invalid() -> io::Error { io::Error::new(io::ErrorKind::InvalidInput, "expected one complete, sized HTTP/1.1 request") }
fn ordinary(h: &[u8]) -> bool {
    head::all(h, "upgrade").next().is_none() && !head::all(h, "connection").flat_map(|v| v.split(|&b| b == b','))
        .map(head::ows).any(|v| !v.eq_ignore_ascii_case(b"close") && !v.eq_ignore_ascii_case(b"keep-alive"))
}
pub(super) fn persistent(h: &[u8], status: u16) -> bool {
    (200..600).contains(&status) && h.starts_with(b"HTTP/1.1 ") && ordinary(h)
        && (status != 204 || (head::all(h, "content-length").next().is_none() && head::all(h, "transfer-encoding").next().is_none()))
        && !head::all(h, "connection").flat_map(|v| v.split(|&b| b == b','))
        .any(|v| head::ows(v).eq_ignore_ascii_case(b"close"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    const POST: &[u8] = b"POST / HTTP/1.1\r\nHost: example\r\nContent-Length: 1\r\n\r\nx";
    const OK: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
    struct Script { closed: Rc<Cell<bool>>, writes: Rc<Cell<usize>>, replies: VecDeque<&'static [&'static [u8]]>, input: &'static [&'static [u8]] }
    impl Wire for Script {
        async fn read(&mut self, b: &mut Vec<u8>, _: u32) -> io::Result<usize> {
            let Some((next, rest)) = self.input.split_first() else { return Ok(0) };
            self.input = rest;
            b.extend_from_slice(next);
            Ok(next.len())
        }
        async fn write(&mut self, _: &[u8]) -> io::Result<()> {
            self.writes.set(self.writes.get() + 1);
            self.input = self.replies.pop_front().unwrap_or_default();
            Ok(())
        }
        fn idle(&mut self) -> bool { !self.closed.get() && self.input.is_empty() }
    }
    fn script(closed: Rc<Cell<bool>>, writes: Rc<Cell<usize>>, replies: Vec<&'static [&'static [u8]]>) -> Script {
        Script { closed, writes, replies: replies.into(), input: &[] }
    }
    async fn drain<W: Wire + 'static>(r: &mut Pooled<'_, W>) -> io::Result<Vec<u8>> {
        let mut got = Vec::new();
        while let Some(part) = r.next().await? { got.extend_from_slice(part); }
        Ok(got)
    }

    #[test]
    fn reuses_after_split_trailers_but_never_replays_a_post_after_writing() {
        const CHUNKS: &[&[u8]] = &[b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nah\r\n0\r\nX-Test: yes\r", b"\n\r", b"\n"];
        crate::fuzz::block_on(|| async {
            let pool = Pool::new();
            let writes = Rc::new(Cell::new(0));
            let mut r = pool.send(POST, async || Ok(script(Rc::default(), writes.clone(), vec![CHUNKS, &[OK]]))).await.unwrap();
            assert_eq!(drain(&mut r).await.unwrap(), b"ah");
            r.recycle();
            let mut r = pool.send(POST, async || panic!("lost reusable socket")).await.unwrap();
            assert_eq!(drain(&mut r).await.unwrap(), b"ok");
            r.recycle();
            assert!(matches!(pool.send(POST, async || panic!("replayed POST")).await, Err(e) if e.kind() == io::ErrorKind::UnexpectedEof));
            assert_eq!(writes.get(), 3);
        });
    }

    #[test]
    fn a_stale_or_timed_out_socket_is_discarded_before_writing() {
        crate::fuzz::block_on(|| async {
            let pool = Pool::new();
            let closed = Rc::new(Cell::new(false));
            let writes = Rc::new(Cell::new(0));
            let mut r = pool.send(POST, async || Ok(script(closed.clone(), writes.clone(), vec![&[OK]]))).await.unwrap();
            drain(&mut r).await.unwrap();
            r.recycle();
            closed.set(true);
            let mut r = pool.send(POST, async || Ok(script(Rc::default(), Rc::default(), vec![&[OK]]))).await.unwrap();
            assert_eq!(writes.get(), 1);
            drain(&mut r).await.unwrap();
            r.recycle();
            let until = pool.0.expire(Instant::now()).unwrap();
            assert!(pool.0.expire(until).is_none());
            assert!(pool.0.wire.borrow().is_none());
        });
    }

    #[test]
    fn repeatable_request_uses_one_fresh_connection_after_no_response() {
        crate::fuzz::block_on(|| async {
            let pool = Pool::new();
            let writes = Rc::new(Cell::new(0));
            let mut first = pool.send(POST, async || Ok(script(Rc::default(), writes.clone(), vec![&[OK]]))).await.unwrap();
            drain(&mut first).await.unwrap();
            first.recycle();
            let dials = Cell::new(0);
            let mut answer = pool.send_repeatable(POST, async || {
                dials.set(dials.get() + 1);
                Ok(script(Rc::default(), writes.clone(), vec![&[OK]]))
            }).await.unwrap();
            assert_eq!(drain(&mut answer).await.unwrap(), b"ok");
            answer.recycle();
            assert_eq!((writes.get(), dials.get()), (3, 1));
            let failed = pool.send_repeatable(POST, async || {
                dials.set(dials.get() + 1);
                Ok(script(Rc::default(), writes.clone(), vec![]))
            }).await;
            assert!(matches!(failed, Err(e) if e.kind() == io::ErrorKind::UnexpectedEof));
            assert_eq!((writes.get(), dials.get()), (5, 2));
        });
    }

    #[test]
    fn repeatable_request_checks_for_refusal_or_close_after_failed_write() {
        struct FailedWrite(Script, bool);
        impl Wire for FailedWrite {
            async fn read(&mut self, b: &mut Vec<u8>, secs: u32) -> io::Result<usize> {
                if self.1 && self.0.writes.get() == 2 { return Err(io::ErrorKind::TimedOut.into()) }
                self.0.read(b, secs).await
            }
            async fn write(&mut self, req: &[u8]) -> io::Result<()> {
                self.0.write(req).await?;
                if self.0.writes.get() > 1 { return Err(io::ErrorKind::BrokenPipe.into()) }
                Ok(())
            }
            fn idle(&mut self) -> bool { self.0.idle() }
        }
        crate::fuzz::block_on(|| async {
            const NO: &[&[u8]] = &[b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n"];
            for (chunks, timeout, expected, dialed) in [
                (NO, false, Ok(403), 0), (&[][..], false, Ok(200), 1),
                (&[][..], true, Err(io::ErrorKind::TimedOut), 0),
            ] {
                let pool = Pool::new();
                let writes = Rc::new(Cell::new(0));
                let mut first = pool.send(POST, async || Ok(FailedWrite(script(Rc::default(), writes.clone(), vec![&[OK], chunks]), timeout))).await.unwrap();
                drain(&mut first).await.unwrap();
                first.recycle();
                let dials = Cell::new(0);
                let result = pool.send_repeatable(POST, async || {
                    dials.set(dials.get() + 1);
                    Ok(FailedWrite(script(Rc::default(), Rc::default(), vec![&[OK]]), false))
                }).await;
                assert_eq!(result.map(|r| { let status = r.status; r.recycle(); status }).map_err(|e| e.kind()), expected);
                assert!(pool.0.wire.borrow().is_none());
                assert_eq!((writes.get(), dials.get()), (2, dialed));
            }
        });
    }

    #[test]
    fn repeatable_request_returns_a_write_timeout_without_reading_or_retrying() {
        struct Timeout(Script);
        impl Wire for Timeout {
            async fn read(&mut self, b: &mut Vec<u8>, secs: u32) -> io::Result<usize> {
                assert_eq!(self.0.writes.get(), 1, "read after a timed-out write");
                self.0.read(b, secs).await
            }
            async fn write(&mut self, req: &[u8]) -> io::Result<()> {
                self.0.write(req).await?;
                if self.0.writes.get() > 1 { return Err(io::ErrorKind::TimedOut.into()) }
                Ok(())
            }
            fn idle(&mut self) -> bool { self.0.idle() }
        }
        crate::fuzz::block_on(|| async {
            let pool = Pool::new();
            let mut first = pool.send(POST, async || Ok(Timeout(script(Rc::default(), Rc::default(), vec![&[OK]])))).await.unwrap();
            drain(&mut first).await.unwrap();
            first.recycle();
            let result = pool.send_repeatable(POST, async || panic!("dial after a timed-out write")).await;
            assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::TimedOut));
        });
    }

    #[test]
    fn repeatable_request_never_retries_after_response_bytes() {
        crate::fuzz::block_on(|| async {
            type Case = (&'static [&'static [u8]], Result<u16, io::ErrorKind>);
            const CASES: &[Case] = &[
                (&[b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n"], Ok(403)),
                (&[b"HTTP/1.1 403"], Err(io::ErrorKind::UnexpectedEof)),
                (&[b"HTTP/1.1 103 Early Hints\r\n\r\n"], Err(io::ErrorKind::UnexpectedEof)),
                (&[b"not HTTP\r\n\r\n"], Err(io::ErrorKind::InvalidData)),
            ];
            for &(chunks, expected) in CASES {
                let pool = Pool::new();
                let mut first = pool.send(POST, async || Ok(script(Rc::default(), Rc::default(), vec![&[OK], chunks]))).await.unwrap();
                drain(&mut first).await.unwrap();
                first.recycle();
                let result = pool.send_repeatable(POST, async || panic!("replayed after a response")).await;
                assert_eq!(result.map(|r| r.status).map_err(|e| e.kind()), expected);
            }
        });
    }

    #[test]
    fn never_reuses_abandoned_ambiguous_or_close_delimited_replies() {
        crate::fuzz::block_on(|| async {
            let pool = Pool::new();
            let mut r = pool.send(POST, async || Ok(script(Rc::default(), Rc::default(), vec![&[OK]]))).await.unwrap().limit(1);
            assert!(drain(&mut r).await.is_err());
            r.recycle();
            const REPLIES: &[&[&[u8]]] = &[
                &[b"HTTP/1.0 200 OK\r\nContent-Length: 0\r\n\r\n"],
                &[b"HTTP/1.1 200 OK\r\nConnection: keep-alive\r\nConnection: CLOSE\r\nContent-Length: 0\r\n\r\n"],
                &[b"HTTP/1.1 200 OK\r\n\r\nok"],
                &[b"HTTP/1.1 101 Switching Protocols\r\nConnection: upgrade\r\nUpgrade: other\r\n\r\n"],
                &[b"HTTP/1.1 204 No Content\r\nContent-Length: 1\r\n\r\n"],
                &[b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nok"],
                &[b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n"],
                &[b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\nContent-Length: 9\r\n\r\n"],
            ];
            for &pieces in REPLIES {
                let mut r = pool.send(POST, async || Ok(script(Rc::default(), Rc::default(), vec![pieces]))).await.unwrap();
                let _ = drain(&mut r).await;
                r.recycle();
                assert!(pool.0.wire.borrow().is_none(), "{pieces:?}");
            }
            for req in [b"GET / HTTP/1.1\r\nHost: x\r\n\r\nextra".as_slice(), b"GET / HTTP/1.1\r\nHost: x\r\nConnection: upgrade\r\n\r\n", b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 2\r\n\r\nx"] {
                assert!(matches!(pool.send(req, async || panic!("invalid request dialed")).await, Err(e) if e.kind() == io::ErrorKind::InvalidInput));
            }
        });
    }
}
