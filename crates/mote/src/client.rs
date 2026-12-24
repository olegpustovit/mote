//! Outbound HTTP/1.1 with a streaming response body. TLS lives in `mote-tls`, so only apps that need it compile it.
use crate::rt::{self, Io};
use std::{io, net::{SocketAddr, ToSocketAddrs}};

pub trait Wire { fn read(&mut self, b: &mut Vec<u8>, secs: u32) -> impl Future<Output = io::Result<usize>>; fn write(&mut self, b: &[u8]) -> impl Future<Output = io::Result<()>>; }
impl Wire for Io { async fn read(&mut self, b: &mut Vec<u8>, secs: u32) -> io::Result<usize> { Io::read(self, b, secs).await } async fn write(&mut self, b: &[u8]) -> io::Result<()> { Io::write(self, b, &[]).await } }

pub async fn dial(host: &str, port: u16) -> io::Result<Io> {
    let a: SocketAddr = if let Ok(ip) = host.parse::<std::net::IpAddr>() { (ip, port).into() } else { let h = host.to_owned(); rt::blocking(move || (h.as_str(), port).to_socket_addrs().map(|mut a| a.next())).await??.ok_or(io::ErrorKind::NotFound)? };
    Io::connect(a).await
}
enum Left { Len(usize), Chunk(usize), Eof, Done }
pub struct Response<W> { pub status: u16, w: W, b: Vec<u8>, at: usize, left: Left }
fn bad() -> io::Error { io::Error::new(io::ErrorKind::InvalidData, "malformed upstream response") }

/// Sends a complete request (head and body) and reads the response head.
pub async fn send<W: Wire>(mut w: W, req: &[u8]) -> io::Result<Response<W>> {
    w.write(req).await?;
    let mut b = rt::take_buf();
    loop {
        let mut hs = [httparse::EMPTY_HEADER; 64];
        let mut r = httparse::Response::new(&mut hs);
        if let httparse::Status::Complete(at) = r.parse(&b).map_err(|_| bad())? {
            let mut left = Left::Eof;
            for h in r.headers.iter() {
                if h.name.eq_ignore_ascii_case("transfer-encoding") && h.value.eq_ignore_ascii_case(b"chunked") { left = Left::Chunk(0); break }
                if h.name.eq_ignore_ascii_case("content-length") { left = Left::Len(std::str::from_utf8(h.value).ok().and_then(|v| v.parse().ok()).ok_or_else(bad)?) }
            }
            let status = r.code.unwrap_or(0);
            return Ok(Response { status, w, b, at, left });
        }
        if b.len() > 64 << 10 { return Err(bad()) }
        if w.read(&mut b, 60).await? == 0 { return Err(io::ErrorKind::UnexpectedEof.into()) }
    }
}
impl<W: Wire> Response<W> {
    async fn more(&mut self) -> io::Result<bool> { if self.at == self.b.len() { self.b.clear(); self.at = 0 } Ok(self.w.read(&mut self.b, 120).await? > 0) }
    /// The next piece of the body as it arrives, or None at the end.
    pub async fn next(&mut self) -> io::Result<Option<&[u8]>> {
        loop {
            let have = self.b.len() - self.at;
            let n = match &mut self.left {
                Left::Done | Left::Len(0) => return Ok(None),
                Left::Eof if have > 0 => have,
                Left::Len(l) if have > 0 => { let n = have.min(*l); *l -= n; n }
                Left::Chunk(l) if *l > 0 && have > 0 => { let n = have.min(*l); *l -= n; if *l == 0 { *l = 0 } n }
                Left::Chunk(0) => {
                    // Skip the CRLF that ends the previous chunk, then read the size line.
                    let s = &self.b[self.at..]; let skip = if s.starts_with(b"\r\n") { 2 } else { 0 };
                    if let Some(e) = s[skip..].windows(2).position(|w| w == b"\r\n") {
                        let line = std::str::from_utf8(&s[skip..skip + e]).map_err(|_| bad())?;
                        let n = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16).map_err(|_| bad())?;
                        self.at += skip + e + 2;
                        self.left = if n == 0 { Left::Done } else { Left::Chunk(n) };
                        continue;
                    }
                    if have > 1024 { return Err(bad()) }
                    if !self.more().await? { return Err(io::ErrorKind::UnexpectedEof.into()) }
                    continue;
                }
                left => { let eof = matches!(left, Left::Eof); if self.more().await? { continue } return if eof { Ok(None) } else { Err(io::ErrorKind::UnexpectedEof.into()) } }
            };
            self.at += n;
            return Ok(Some(&self.b[self.at - n..self.at]));
        }
    }
}
impl<W> Drop for Response<W> { fn drop(&mut self) { rt::give_buf(std::mem::take(&mut self.b)) } }
