//! Outbound HTTP/1.1 with a streaming response body. TLS lives in `mote-tls`, so only apps that need it compile it.
use crate::{head, rt::{self, Io}};
use std::{future::poll_fn, io, net::{SocketAddr, ToSocketAddrs}, pin::pin, task::Poll};
#[cfg(feature = "client-pool")]
mod pool;
#[cfg(feature = "client-pool")]
pub use pool::{Pool, Pooled};

pub trait Wire {
    fn read(&mut self, b: &mut Vec<u8>, secs: u32) -> impl Future<Output = io::Result<usize>>;
    fn write(&mut self, b: &[u8]) -> impl Future<Output = io::Result<()>>;
    /// Send the transport's final notification before dropping the wire. A plain socket needs none.
    fn shutdown(&mut self) -> impl Future<Output = io::Result<()>> { std::future::ready(Ok(())) }
    /// As `write`, but false as soon as the other side has said something or closed, if this kind of connection can tell.
    fn write_unless_answered(&mut self, b: &[u8]) -> impl Future<Output = io::Result<bool>> { async { self.write(b).await.map(|()| true) } }
    /// Waits until the other side has said something or closed, and takes none of it. Never ends if this kind of connection
    /// cannot tell. It may be dropped at any time.
    fn answered(&mut self) -> impl Future<Output = ()> { std::future::pending() }
    /// True only when this connection is open and has no unread input, as far as can be checked without waiting.
    /// The peer may still close afterwards; this is never proof that a failed request can be replayed.
    fn idle(&mut self) -> bool { false }
}
impl Wire for Io { async fn read(&mut self, b: &mut Vec<u8>, secs: u32) -> io::Result<usize> { Io::read(self, b, secs).await } async fn write(&mut self, b: &[u8]) -> io::Result<()> { Io::write(self, b, &[]).await }
    async fn write_unless_answered(&mut self, b: &[u8]) -> io::Result<bool> {
        let mut write = pin!(Io::write(self, b, &[]));
        poll_fn(|cx| if matches!(self.peek(), Err(e) if e.kind() == io::ErrorKind::WouldBlock) { write.as_mut().poll(cx).map_ok(|()| true) } else { Poll::Ready(Ok(false)) }).await
    }
    async fn answered(&mut self) { self.heard().await }
    fn idle(&mut self) -> bool { matches!(self.peek(), Err(e) if e.kind() == io::ErrorKind::WouldBlock) }
}

/// Tries the resolved addresses in order. Each gets an equal share of five seconds after lookup,
/// measured in 100 ms ticks, with at least one tick per address.
/// Rounding and the one-tick minimum can take the total past five seconds with many addresses.
/// If none connects, returns the last attempt's error. Use [rt::timeout] to bound the whole call, including DNS.
pub async fn dial(host: &str, port: u16) -> io::Result<Io> {
    let addresses = match host.parse::<std::net::IpAddr>() {
        Ok(ip) => vec![SocketAddr::new(ip, port)].into_iter(),
        Err(_) => {
            let host = host.to_owned();
            rt::blocking(move || (host.as_str(), port).to_socket_addrs()).await??
        }
    };
    dial_addresses(addresses, 50).await
}

fn dial_addresses(mut addresses: std::vec::IntoIter<SocketAddr>, ticks: u32) -> impl Future<Output = io::Result<Io>> {
    let count = u32::try_from(addresses.len().max(1)).unwrap_or(u32::MAX);
    let ticks = (ticks / count).max(1);
    let (mut socket, mut last, mut first) = (None::<Io>, None, true);
    poll_fn(move |_| loop {
        if let Some(io) = &socket {
            match io.poll_connect(ticks, &mut first) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Ok(())) => return Poll::Ready(Ok(socket.take().unwrap())),
                Poll::Ready(Err(e)) => { last = Some(e); socket.take(); }
            }
        }
        let Some(addr) = addresses.next() else {
            return Poll::Ready(Err(last.take().unwrap_or_else(|| io::ErrorKind::NotFound.into())));
        };
        match Io::start_connect(addr) {
            Ok(io) => { socket = Some(io); first = true; }
            Err(e) => last = Some(e),
        }
    })
}
/// What is left of the body. Chunk(0) stands before a size line, and Crlf after a chunk's data.
enum Left { Len(usize), Chunk(usize), Crlf, #[cfg(feature = "client-pool")] Trailers, Eof, Done }
/// The buffer keeps the head at its start, then what has arrived of the body, which is read up to `at`.
pub struct Response<W> { pub status: u16, w: W, b: Vec<u8>, head: usize, at: usize, left: Left, room: u64, #[cfg(feature = "client-pool")] reuse: bool }
fn bad() -> io::Error { io::Error::new(io::ErrorKind::InvalidData, "malformed upstream response") }

const HEAD: usize = 64 << 10;

fn response_head(b: &[u8]) -> Result<(usize, u16, Left), head::Error> {
    let mut rest = b;
    let line = head::line(&mut rest)?;
    let mut words = line.splitn(3, |&b| b == b' ');
    let v11 = head::version(words.next().unwrap_or_default())?;
    let code = words.next().ok_or(head::Error::Syntax)?;
    if code.len() != 3 || !head::value(words.next().unwrap_or_default()) { return Err(head::Error::Syntax) }
    let status = head::decimal(code)?.ok_or(head::Error::Syntax)? as u16;
    let (mut length, mut chunked, mut left) = (None, false, 64);
    while let Some((name, value)) = head::field(&mut rest, &mut left)? {
        if name.eq_ignore_ascii_case(b"transfer-encoding") {
            if chunked || !value.eq_ignore_ascii_case(b"chunked") { return Err(head::Error::Syntax) }
            chunked = true;
        }
        if name.eq_ignore_ascii_case(b"content-length") {
            if length.is_some() { return Err(head::Error::Syntax) }
            length = Some(head::decimal(value)?.ok_or(head::Error::Syntax)?);
        }
    }
    if chunked && (length.is_some() || !v11) { return Err(head::Error::Syntax) }
    let left = if matches!(status, 204 | 304) { Left::Done } else if chunked { Left::Chunk(0) } else { length.map_or(Left::Eof, Left::Len) };
    Ok((b.len() - rest.len(), status, left))
}

// Expand the head loop in place; ordinary send does not carry a second async frame.
macro_rules! receive_head {
    ($w:ident, $req:ident, $limit:expr, $failure:expr) => {{
        let mut b = rt::take_buf();
        let mut from = 0;
        loop {
            match response_head(&b[from..b.len().min($limit)]) {
                Ok((at, 100 | 102..200, _)) => { from += at; continue }
                Ok((head, status, left)) => {
                    b.drain(..from);
                    return Ok(Response { status, w: $w, b, head, at: head, left: if $req.starts_with(b"HEAD ") { Left::Done } else { left }, room: u64::MAX, #[cfg(feature = "client-pool")] reuse: false });
                }
                Err(head::Error::Partial) if b.len() < $limit => {},
                Err(_) => { rt::give_buf(b); return Err(bad()); }
            }
            match $w.read(&mut b, 60).await {
                Ok(1..) => {},
                other => { let empty = b.is_empty(); rt::give_buf(b); return Err($failure(other.err().unwrap_or_else(|| io::ErrorKind::UnexpectedEof.into()), empty)); }
            }
        }
    }};
}

/// Sends a complete request (head and body) and reads the response head, passing over interim (1xx) ones.
pub async fn send<W: Wire>(mut w: W, req: &[u8]) -> io::Result<Response<W>> {
    w.write(req).await?;
    receive_head!(w, req, HEAD, |error, _empty| error)
}

/// Like [send], with a smaller combined limit on status lines and headers, including interim
/// responses and their terminating empty lines. The usual 64 KiB ceiling still applies.
pub async fn send_with_head_limit<W: Wire>(mut w: W, req: &[u8], bytes: usize) -> io::Result<Response<W>> {
    let limit = bytes.min(HEAD);
    w.write(req).await?;
    receive_head!(w, req, limit, |error, _empty| error)
}

/// As [`send`], with the body apart from the head, so that a large one need not be copied. The answer may come before all
/// of it was sent, and the rest then stays unsent.
pub async fn send_with<W: Wire>(mut w: W, head: &[u8], body: &[u8]) -> io::Result<Response<W>> {
    w.write(head).await?;
    for piece in body.chunks(rt::PIECE) { if !w.write_unless_answered(piece).await? { break } }
    receive_head!(w, head, HEAD, |error, _empty| error)
}

#[cfg(feature = "client-pool")]
async fn receive<W: Wire>(mut w: W, req: &[u8], no_response: impl FnOnce(&io::Error)) -> io::Result<Response<W>> {
    receive_head!(w, req, HEAD, |error, empty| {
        if empty { no_response(&error); }
        error
    })
}
impl<W> Drop for Response<W> { fn drop(&mut self) { rt::give_buf(std::mem::take(&mut self.b)) } }
impl<W: Wire> Response<W> {
    /// How much of the body is still to come, if the head said so.
    pub fn length(&self) -> Option<u64> { match self.left { Left::Len(n) => Some(n as u64), Left::Done => Some(0), _ => None } }
    /// Takes at most this many bytes of the body. More is an error of kind `FileTooLarge`, before any of it is read if the
    /// head says so. For the time a whole call may take see `rt::timeout`.
    pub fn limit(mut self, bytes: u64) -> Self { self.room = bytes; self }
    /// The first header line of that name, in any case.
    pub fn header(&self, name: &str) -> Option<&str> { head::find(&self.b[..self.head], name) }
    async fn more(&mut self) -> io::Result<bool> { self.b.drain(self.head..self.at); self.at = self.head; Ok(self.w.read(&mut self.b, 120).await? > 0) }
    /// The next piece of the body as it arrives, or None at the end.
    pub async fn next(&mut self) -> io::Result<Option<&[u8]>> {
        if matches!(self.left, Left::Len(n) if n as u64 > self.room) { return Err(io::ErrorKind::FileTooLarge.into()) }
        loop {
            let have = self.b.len() - self.at;
            let n = match &mut self.left {
                Left::Done | Left::Len(0) => return Ok(None),
                Left::Eof if have > 0 => have,
                Left::Len(l) if have > 0 => { let n = have.min(*l); *l -= n; n }
                Left::Chunk(l) if *l > 0 && have > 0 => { let n = have.min(*l); *l -= n; if *l == 0 { self.left = Left::Crlf } n }
                Left::Chunk(0) => {
                    let mut s = &self.b[self.at..];
                    if s.contains(&b'\n') {
                        let line = head::line(&mut s).map_err(|_| bad())?;
                        let size = head::ows(line.split(|&b| b == b';').next().unwrap_or_default());
                        if !size.first().is_some_and(u8::is_ascii_hexdigit) || !head::value(line) { return Err(bad()) }
                        let n = std::str::from_utf8(size).ok().and_then(|n| usize::from_str_radix(n, 16).ok()).ok_or_else(bad)?;
                        self.at = self.b.len() - s.len();
                        self.left = if n == 0 { Left::Done } else { Left::Chunk(n) };
                        #[cfg(feature = "client-pool")]
                        if n == 0 && self.reuse { self.left = Left::Trailers; }
                        continue;
                    }
                    if have > 1024 { return Err(bad()) }
                    if !self.more().await? { return Err(io::ErrorKind::UnexpectedEof.into()) }
                    continue;
                }
                #[cfg(feature = "client-pool")]
                Left::Trailers => {
                    // Keep the entire bounded footer until its empty line, then discard it with the response.
                    let mut rest = &self.b[self.at..self.at + have.min(HEAD)];
                    let mut fields = 64;
                    loop {
                        match head::field(&mut rest, &mut fields) {
                            Ok(None) => { self.at += have.min(HEAD) - rest.len(); self.left = Left::Done; break }
                            Ok(Some((name, _))) if ![b"content-length".as_slice(), b"transfer-encoding", b"connection"].iter().any(|k| name.eq_ignore_ascii_case(k)) => {},
                            Err(head::Error::Partial) if have < HEAD => {
                                if !self.more().await? { return Err(io::ErrorKind::UnexpectedEof.into()) }
                                break
                            }
                            _ => return Err(bad()),
                        }
                    }
                    continue;
                }
                Left::Crlf if have >= 2 => {
                    if !self.b[self.at..].starts_with(b"\r\n") { return Err(bad()) }
                    self.at += 2;
                    self.left = Left::Chunk(0);
                    continue;
                }
                left => { let eof = matches!(left, Left::Eof); if self.more().await? { continue } return if eof { Ok(None) } else { Err(io::ErrorKind::UnexpectedEof.into()) } }
            };
            self.at += n;
            let Some(room) = self.room.checked_sub(n as u64) else { self.room = 0; return Err(io::ErrorKind::FileTooLarge.into()) };
            self.room = room;
            return Ok(Some(&self.b[self.at - n..self.at]));
        }
    }
}

#[cfg(test)]
mod hostile;
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg_attr(miri, ignore)]
    fn dial_goes_past_a_refusal_or_a_silent_address() {
        use std::{net::TcpListener, os::fd::AsRawFd};
        unsafe extern "C" { fn listen(socket: i32, backlog: i32) -> i32; }
        crate::fuzz::block_on(|| async {
            let refuses = crate::test::address();
            let good = TcpListener::bind(crate::test::address()).unwrap();
            let silent = TcpListener::bind(crate::test::address()).unwrap();
            // SAFETY: this live TCP listener can have its accept queue shrunk to one socket.
            assert_eq!(unsafe { listen(silent.as_raw_fd(), 0) }, 0);
            let silent_at = silent.local_addr().unwrap();
            let good_at = good.local_addr().unwrap();
            let _fill = Io::connect(silent_at).await.unwrap();
            assert!(dial_addresses(vec![silent_at].into_iter(), 1).await.is_err_and(|e| e.kind() == io::ErrorKind::TimedOut));
            for first in [refuses, silent_at] {
                dial_addresses(vec![first, good_at].into_iter(), 4).await.unwrap();
            }
            assert!(dial_addresses(vec![silent_at, refuses].into_iter(), 4).await.is_err_and(|e| e.kind() == io::ErrorKind::ConnectionRefused));
            let started = std::time::Instant::now();
            let mut many = vec![refuses; 51];
            many[..2].copy_from_slice(&[silent_at, good_at]);
            dial_addresses(many.into_iter(), 50).await.unwrap();
            assert!(started.elapsed() >= std::time::Duration::from_millis(100));
        });
    }

    #[test]
    #[ignore = "waits out several five-second dials"]
    fn a_dropped_or_late_dial_leaves_nothing_open() {
        use std::{net::TcpListener, os::fd::AsRawFd, time::Duration};
        unsafe extern "C" { fn listen(socket: i32, backlog: i32) -> i32; }
        let sockets = || std::fs::read_dir("/proc/self/fd").unwrap().filter(|f| f.as_ref().is_ok_and(|f| std::fs::read_link(f.path()).is_ok_and(|l| l.to_string_lossy().starts_with("socket:")))).count();
        crate::fuzz::block_on(move || async move {
            let silent = TcpListener::bind(crate::test::address()).unwrap();
            // SAFETY: this live TCP listener can have its accept queue shrunk to one socket.
            assert_eq!(unsafe { listen(silent.as_raw_fd(), 0) }, 0);
            let at = silent.local_addr().unwrap();
            let _fill = Io::connect(at).await.unwrap();
            let before = sockets();
            for ms in [1, 30, 55, 90] {
                assert!(rt::timeout(Duration::from_millis(ms), dial_addresses(vec![at; 3].into_iter(), 3)).await.is_err());
                assert_eq!(sockets(), before, "after {ms} ms");
            }
            let start = std::time::Instant::now();
            assert!(dial_addresses(vec![at; 5].into_iter(), 5).await.is_err());
            assert!(start.elapsed() >= Duration::from_millis(400) && start.elapsed() < Duration::from_millis(1100), "{:?}", start.elapsed());
            assert_eq!(sockets(), before);
            // The last of many still gets its turn, and the whole takes about its five seconds.
            let open = TcpListener::bind(crate::test::address()).unwrap();
            for n in [2, 9, 33] {
                let start = std::time::Instant::now();
                let last = open.local_addr().unwrap();
                let socket = dial_addresses(vec![at; n].into_iter().chain([last]).collect::<Vec<_>>().into_iter(), 50).await;
                eprintln!("{n} silent addresses first: {:?} after {:?}", socket.as_ref().map(|_| ()), start.elapsed());
                assert!(socket.is_ok());
            }
            assert_eq!(sockets(), before + 1);
        });
    }

    #[test]
    fn bounds_upstream_framing() {
        let wire = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n";
        assert!(matches!(response_head(wire), Ok((at, 200, Left::Chunk(0))) if at == wire.len() - 5));
        for fields in [
            "Content-Length: 0\r\nContent-Length: 0\r\n",
            "Content-Length: 0\r\nTransfer-Encoding: chunked\r\n",
            "Transfer-Encoding: gzip\r\n",
            "X: a\r\n b\r\n",
        ] {
            assert!(matches!(response_head(format!("HTTP/1.1 200 OK\r\n{fields}\r\n").as_bytes()), Err(head::Error::Syntax)));
        }
    }
}
