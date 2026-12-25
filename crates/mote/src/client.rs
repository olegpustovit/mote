//! Outbound HTTP/1.1 with a streaming response body. TLS lives in `mote-tls`, so only apps that need it compile it.
use crate::{head, rt::{self, Io}};
use std::{future::poll_fn, io, pin::pin, task::Poll, net::{SocketAddr, ToSocketAddrs}};

pub trait Wire {
    fn read(&mut self, b: &mut Vec<u8>, secs: u32) -> impl Future<Output = io::Result<usize>>;
    fn write(&mut self, b: &[u8]) -> impl Future<Output = io::Result<()>>;
    /// As `write`, but false as soon as the other side has said something or closed, if this kind of connection can tell.
    fn write_unless_answered(&mut self, b: &[u8]) -> impl Future<Output = io::Result<bool>> { async { self.write(b).await.map(|()| true) } }
    /// Waits until the other side has said something or closed, and takes none of it. Never ends if this kind of connection
    /// cannot tell. It may be dropped at any time.
    fn answered(&mut self) -> impl Future<Output = ()> { std::future::pending() }
}
impl Wire for Io { async fn read(&mut self, b: &mut Vec<u8>, secs: u32) -> io::Result<usize> { Io::read(self, b, secs).await } async fn write(&mut self, b: &[u8]) -> io::Result<()> { Io::write(self, b, &[]).await }
    async fn write_unless_answered(&mut self, b: &[u8]) -> io::Result<bool> {
        let mut write = pin!(Io::write(self, b, &[]));
        poll_fn(|cx| if matches!(self.peek(), Err(e) if e.kind() == io::ErrorKind::WouldBlock) { write.as_mut().poll(cx).map_ok(|()| true) } else { Poll::Ready(Ok(false)) }).await
    }
    async fn answered(&mut self) { self.heard().await }
}

pub async fn dial(host: &str, port: u16) -> io::Result<Io> {
    let a: SocketAddr = if let Ok(ip) = host.parse::<std::net::IpAddr>() { (ip, port).into() } else { let h = host.to_owned(); rt::blocking(move || (h.as_str(), port).to_socket_addrs().map(|mut a| a.next())).await??.ok_or(io::ErrorKind::NotFound)? };
    Io::connect(a).await
}
/// What is left of the body. Chunk(0) stands before a size line, and Crlf after a chunk's data.
enum Left { Len(usize), Chunk(usize), Crlf, Eof, Done }
/// The buffer keeps the head at its start, then what has arrived of the body, which is read up to `at`.
pub struct Response<W> { pub status: u16, w: W, b: Vec<u8>, head: usize, at: usize, left: Left, room: u64 }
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

/// Sends a complete request (head and body) and reads the response head, passing over interim (1xx) ones.
pub async fn send<W: Wire>(mut w: W, req: &[u8]) -> io::Result<Response<W>> {
    w.write(req).await?;
    let mut b = rt::take_buf();
    let mut from = 0;
    loop {
        match response_head(&b[from..b.len().min(HEAD)]) {
            Ok((at, 100 | 102..200, _)) => { from += at; continue }
            Ok((head, status, left)) => {
                b.drain(..from);
                return Ok(Response { status, w, b, head, at: head, left: if req.starts_with(b"HEAD ") { Left::Done } else { left }, room: u64::MAX });
            }
            Err(head::Error::Partial) if b.len() < HEAD => {},
            Err(_) => { rt::give_buf(b); return Err(bad()); }
        }
        match w.read(&mut b, 60).await {
            Ok(1..) => {},
            other => { rt::give_buf(b); return Err(other.err().unwrap_or_else(|| io::ErrorKind::UnexpectedEof.into())); }
        }
    }
}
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
                        continue;
                    }
                    if have > 1024 { return Err(bad()) }
                    if !self.more().await? { return Err(io::ErrorKind::UnexpectedEof.into()) }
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
impl<W> Drop for Response<W> { fn drop(&mut self) { rt::give_buf(std::mem::take(&mut self.b)) } }

#[cfg(test)]
mod hostile;
#[cfg(test)]
mod tests {
    use super::*;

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
