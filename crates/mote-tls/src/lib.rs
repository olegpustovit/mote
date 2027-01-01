//! TLS for outbound calls: rustls driven over the engine's sockets.
mod sealed;
pub use sealed::{open, seal};

#[cfg(all(feature = "test-ca", not(debug_assertions)))]
compile_error!("mote-tls test-ca is unavailable without debug assertions; use it only as a dev-dependency");

use mote::{client::{Wire, dial}, rt::Io};
use rustls::{ClientConfig, ClientConnection, RootCertStore};
use std::{future::{Future, poll_fn}, io::{self, Read, Write}, pin::pin, sync::{Arc, OnceLock}, task::Poll};
static CONF: OnceLock<Arc<ClientConfig>> = OnceLock::new();
pub struct Tls { io: Io, c: ClientConnection, raw: Vec<u8>, /** Write side closed or interrupted. What the server said can still be read. */ cut: bool }
fn err(e: impl std::error::Error + Send + Sync + 'static) -> io::Error { io::Error::new(io::ErrorKind::InvalidData, e) }
/// ring is marked deprecated because it lacks post-quantum key exchange. The alternative, aws-lc, is a far larger C build.
#[allow(deprecated)]
fn provider() -> Arc<rustls::crypto::CryptoProvider> { Arc::new(rustls::crypto::ring::default_provider()) }
fn config(roots: RootCertStore) -> Arc<ClientConfig> {
    let mut conf = ClientConfig::builder_with_provider(provider()).with_safe_default_protocol_versions()
        .expect("ring supports TLS 1.2 and 1.3").with_root_certificates(roots).with_no_client_auth();
    // rustls sets aside room for 32 servers at once, 14 KB that an app calling one or two never uses. This keeps eight.
    conf.resumption = rustls::client::Resumption::in_memory_sessions(64);
    Arc::new(conf)
}
impl Tls {
    pub async fn connect(host: &str, port: u16) -> io::Result<Self> {
        Self::over(dial(host, port).await?, host).await
    }
    /// Starts TLS on an already-connected stream without dialing or resolving a name.
    /// Verifies the peer against the Mozilla roots for `server_name`, which also supplies
    /// SNI if it is a DNS name. For a numeric identity pass the bare IP, without a port or brackets.
    pub async fn over(io: Io, server_name: &str) -> io::Result<Self> {
        let conf = CONF.get_or_init(|| config(RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.into() })).clone();
        Self::handshake(io, server_name, conf).await
    }
    /// Like `over`, but trusts only the supplied DER CA certificate. It never changes default trust.
    #[cfg(all(feature = "test-ca", debug_assertions))]
    pub async fn over_test_ca(io: Io, server_name: &str, ca_der: &[u8]) -> io::Result<Self> {
        let mut roots = RootCertStore::empty();
        roots.add(ca_der.into()).map_err(err)?;
        Self::handshake(io, server_name, config(roots)).await
    }
    async fn handshake(io: Io, server_name: &str, conf: Arc<ClientConfig>) -> io::Result<Self> {
        let c = ClientConnection::new(conf, server_name.to_owned().try_into().map_err(err)?).map_err(err)?;
        let mut t = Tls { io, c, raw: Vec::new(), cut: false };
        while t.c.is_handshaking() { t.flush().await?; if t.c.is_handshaking() && !t.fill(10).await? { return Err(io::ErrorKind::UnexpectedEof.into()) } }
        t.flush().await?;
        Ok(t)
    }
    async fn flush(&mut self) -> io::Result<()> {
        if self.cut { return Err(io::ErrorKind::BrokenPipe.into()) }
        while self.c.wants_write() {
            let mut b = Vec::new();
            self.c.write_tls(&mut b)?;
            self.cut = true;
            self.io.write(&b, &[]).await?;
            self.cut = false;
        }
        Ok(())
    }
    /// As `flush`, but false as soon as the server has said something or closed. The records are then incomplete, so nothing
    /// more can be written, only read.
    async fn flush_unless_answered(&mut self) -> io::Result<bool> {
        if self.cut { return Err(io::ErrorKind::BrokenPipe.into()) }
        while self.c.wants_write() {
            let mut b = Vec::new();
            self.c.write_tls(&mut b)?;
            self.cut = true;
            let Tls { io, c, raw, .. } = self;
            let io: &Io = io;
            let mut write = pin!(io.write(&b, &[]));
            let whole = poll_fn(|cx| loop {
                if matches!(io.peek(), Err(e) if e.kind() == io::ErrorKind::WouldBlock) { return write.as_mut().poll(cx).map_ok(|()| true) }
                // It may be only a session ticket.
                let filled = pin!(fill(io, c, raw, 0)).poll(cx);
                match filled {
                    Poll::Ready(Ok(true)) if !spoken(c) => {}
                    Poll::Ready(_) => return Poll::Ready(Ok(false)),
                    Poll::Pending => return Poll::Pending,
                }
            }).await?;
            if !whole { return Ok(false) }
            self.cut = false;
        }
        Ok(true)
    }
    async fn fill(&mut self, secs: u32) -> io::Result<bool> { fill(&self.io, &mut self.c, &mut self.raw, secs).await }
}
/// Takes in what the server sends next. False when it closed. Dropped while it waits, it loses nothing.
async fn fill(io: &Io, c: &mut ClientConnection, raw: &mut Vec<u8>, secs: u32) -> io::Result<bool> {
    raw.clear();
    if io.read_late(raw, secs).await? == 0 { return Ok(false) }
    let mut s = &raw[..];
    while !s.is_empty() { c.read_tls(&mut s)?; c.process_new_packets().map_err(err)?; }
    Ok(true)
}
/// Whether there is something to read: data, the end or an error.
fn spoken(c: &mut ClientConnection) -> bool { c.process_new_packets().map_or(true, |s| s.plaintext_bytes_to_read() > 0 || s.peer_has_closed()) }
impl Wire for Tls {
    async fn shutdown(&mut self) -> io::Result<()> {
        self.c.send_close_notify();
        self.flush().await?;
        self.cut = true;
        Ok(())
    }
    async fn read(&mut self, b: &mut Vec<u8>, secs: u32) -> io::Result<usize> {
        loop {
            let l = b.len(); b.resize(l + 4096, 0);
            let r = self.c.reader().read(&mut b[l..]);
            b.truncate(l + *r.as_ref().unwrap_or(&0));
            // A connection that waits for the server keeps no buffer.
            if b.is_empty() { *b = Vec::new() }
            match r { Ok(n) => return Ok(n), Err(e) if e.kind() == io::ErrorKind::WouldBlock => {} Err(e) => return Err(e) }
            let sent = self.flush().await;
            // After a cut write, report what the peer did, not flush's synthetic BrokenPipe.
            match self.fill(secs).await { Ok(true) => {}, end => return Err(end.err().or(sent.err().filter(|_| !self.cut)).unwrap_or_else(|| io::ErrorKind::UnexpectedEof.into())) }
        }
    }
    async fn write(&mut self, mut b: &[u8]) -> io::Result<()> {
        // rustls takes at most 64 KB before it wants to send.
        while !b.is_empty() {
            let n = self.c.writer().write(b)?;
            if n == 0 { return Err(io::ErrorKind::WriteZero.into()) }
            b = &b[n..];
            self.flush().await?;
        }
        Ok(())
    }
    async fn write_unless_answered(&mut self, mut b: &[u8]) -> io::Result<bool> {
        while !b.is_empty() {
            if spoken(&mut self.c) { return Ok(false) }
            let n = self.c.writer().write(b)?;
            if n == 0 { return Err(io::ErrorKind::WriteZero.into()) }
            b = &b[n..];
            if !self.flush_unless_answered().await? { return Ok(false) }
        }
        Ok(true)
    }
    async fn answered(&mut self) { while !spoken(&mut self.c) && matches!(self.fill(0).await, Ok(true)) {} }
    fn idle(&mut self) -> bool {
        !self.cut && !self.c.wants_write() && !spoken(&mut self.c)
            && matches!(self.io.peek(), Err(e) if e.kind() == io::ErrorKind::WouldBlock)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::{ServerConfig, ServerConnection};
    use std::{os::unix::net::UnixStream, sync::mpsc, time::Duration};

    /// A service that refuses an upload and closes while more is coming.
    async fn refuse(io: Io, conf: Arc<ServerConfig>) -> io::Result<()> {
        let (mut c, mut raw, mut plain) = (ServerConnection::new(conf).map_err(err)?, Vec::new(), Vec::new());
        while plain.len() < 1000 {
            while c.wants_write() { let mut b = Vec::new(); c.write_tls(&mut b)?; io.write(&b, &[]).await? }
            raw.clear();
            if io.read(&mut raw, 5).await? == 0 { return Err(io::ErrorKind::UnexpectedEof.into()) }
            let mut s = &raw[..];
            while !s.is_empty() { c.read_tls(&mut s)?; c.process_new_packets().map_err(err)?; let _ = c.reader().read_to_end(&mut plain); }
        }
        c.writer().write_all(b"HTTP/1.1 403 x\r\ncontent-length: 2\r\n\r\nno")?;
        while c.wants_write() { let mut b = Vec::new(); c.write_tls(&mut b)?; io.write(&b, &[]).await? }
        Ok(())
    }

    /// A service that says `answer` after 1,000 bytes, reads no more, and keeps the connection until `keep` is dropped.
    async fn answer_and_stay(io: Io, conf: Arc<ServerConfig>, answer: &[u8], keep: std::rc::Rc<()>) -> io::Result<()> {
        let (mut c, mut raw, mut plain) = (ServerConnection::new(conf).map_err(err)?, Vec::new(), Vec::new());
        while plain.len() < 1000 {
            while c.wants_write() { let mut b = Vec::new(); c.write_tls(&mut b)?; io.write(&b, &[]).await? }
            raw.clear();
            if io.read(&mut raw, 5).await? == 0 { return Err(io::ErrorKind::UnexpectedEof.into()) }
            let mut s = &raw[..];
            while !s.is_empty() { c.read_tls(&mut s)?; c.process_new_packets().map_err(err)?; let _ = c.reader().read_to_end(&mut plain); }
        }
        c.writer().write_all(answer)?;
        while c.wants_write() { let mut b = Vec::new(); c.write_tls(&mut b)?; io.write(&b, &[]).await? }
        while !answer.is_empty() && std::rc::Rc::strong_count(&keep) > 1 { mote::rt::sleep(Duration::from_millis(1)).await }
        Ok(())
    }

    /// Echoes one request of a known length back, then ends the session properly.
    async fn echo(io: Io, conf: Arc<ServerConfig>, length: usize) -> io::Result<()> {
        let (mut c, mut raw, mut plain) = (ServerConnection::new(conf).map_err(err)?, Vec::new(), Vec::new());
        let mut sent = 0;
        loop {
            if plain.len() == length && sent < length { sent += c.writer().write(&plain[sent..])?; if sent == length { c.send_close_notify() } }
            while c.wants_write() { let mut b = Vec::new(); c.write_tls(&mut b)?; io.write(&b, &[]).await? }
            if sent == length { return Ok(()) }
            if plain.len() == length { continue }
            raw.clear();
            if io.read(&mut raw, 5).await? == 0 { return Err(io::ErrorKind::UnexpectedEof.into()) }
            let mut s = &raw[..];
            while !s.is_empty() { c.read_tls(&mut s)?; c.process_new_packets().map_err(err)?; let _ = c.reader().read_to_end(&mut plain); }
        }
    }

    /// The certificate and key in tests/pair are only for these tests.
    fn configs() -> (Arc<ClientConfig>, Arc<ServerConfig>) {
        let cert = rustls::pki_types::CertificateDer::from(&include_bytes!("../tests/pair/cert.der")[..]);
        let key = rustls::pki_types::PrivatePkcs8KeyDer::from(&include_bytes!("../tests/pair/key.der")[..]);
        let mut roots = RootCertStore::empty();
        roots.add(cert.clone()).unwrap();
        let client = config(roots);
        let server = Arc::new(ServerConfig::builder_with_provider(provider()).with_safe_default_protocol_versions().unwrap().with_no_client_auth().with_single_cert(vec![cert], key.into()).unwrap());
        (client, server)
    }
    fn pair() -> (Io, Io) {
        let (a, b) = UnixStream::pair().unwrap();
        for s in [&a, &b] { s.set_nonblocking(true).unwrap(); }
        (Io::new(a.into()).unwrap(), Io::new(b.into()).unwrap())
    }

    #[cfg(feature = "test-ca")]
    #[test]
    fn a_pinned_address_and_explicit_test_ca_still_use_the_dns_identity() {
        let (_, server) = configs();
        let (done, result) = mpsc::channel();
        std::thread::spawn(move || mote::rt::run(async move {
            let listener = std::net::TcpListener::bind(mote::test::address()).unwrap();
            listener.set_nonblocking(true).unwrap();
            let a = Io::connect(listener.local_addr().unwrap()).await.unwrap();
            let (socket, _) = listener.accept().unwrap();
            socket.set_nonblocking(true).unwrap();
            let b = Io::new(socket.into()).unwrap();
            mote::rt::spawn(async move { echo(b, server, 1).await.unwrap(); });
            let mut t = Tls::over_test_ca(a, "localhost", include_bytes!("../tests/pair/cert.der")).await.unwrap();
            t.write(b"x").await.unwrap();
            let mut buf = Vec::new();
            assert_eq!(t.read(&mut buf, 1).await.unwrap(), 1);
            assert_eq!(buf, b"x");
            done.send(()).unwrap();
        }));
        result.recv().unwrap();
    }

    #[test]
    fn a_waiting_connection_holds_no_buffers_and_loses_nothing() {
        let (client, server) = configs();
        mote::rt::run(async move {
            let (a, b) = pair();
            mote::rt::spawn(async move { echo(b, server, 9000).await.unwrap() });
            let mut t = Tls::handshake(a, "localhost", client).await.unwrap();
            let mut buf = Vec::with_capacity(100);
            for sent in [1, 8999] {
                // Session tickets may still be on their way, and each ends one wait.
                for _ in 0..3 {
                    {
                        let mut read = pin!(t.read(&mut buf, 0));
                        poll_fn(|cx| { assert!(read.as_mut().poll(cx).is_pending()); Poll::Ready(()) }).await;
                    }
                    assert_eq!((buf.capacity(), t.raw.capacity()), (0, 0));
                    mote::rt::sleep(Duration::from_millis(1)).await;
                }
                t.write(&vec![b'x'; sent]).await.unwrap();
            }
            while buf.len() < 9000 { assert_ne!(t.read(&mut buf, 1).await.unwrap(), 0) }
            assert!(buf.iter().all(|&b| b == b'x'));
            mote::rt::stop();
        }).unwrap();
    }

    #[test]
    fn a_local_wake_can_interrupt_a_read_before_the_final_write() {
        let (client, server) = configs();
        let (a, b) = UnixStream::pair().unwrap();
        a.set_nonblocking(true).unwrap();
        let peer = std::thread::spawn(move || {
            let mut s = rustls::StreamOwned::new(ServerConnection::new(server).unwrap(), b);
            let mut msg = [0; 6];
            s.read_exact(&mut msg).unwrap();
            assert_eq!(&msg, b"DONE\r\n");
            s.write_all(b"ok").unwrap();
            s.read(&mut msg)
        });
        mote::rt::run(async move {
            let mut t = Tls::handshake(Io::new(a.into()).unwrap(), "localhost", client).await.unwrap();
            let mut buf = vec![1];
            {
                let mut read = pin!(t.read(&mut buf, 0));
                let local = std::rc::Rc::new(std::cell::Cell::new(false));
                let signal = local.clone();
                let task = mote::rt::current();
                mote::rt::spawn(async move { signal.set(true); mote::rt::wake(task); });
                poll_fn(|cx| {
                    assert!(read.as_mut().poll(cx).is_pending());
                    if local.get() { Poll::Ready(()) } else { Poll::Pending }
                }).await;
            }
            assert_eq!(buf, [1]);
            t.write(b"DONE\r\n").await.unwrap();
            t.answered().await;
            while buf.len() < 3 { assert_ne!(t.read(&mut buf, 1).await.unwrap(), 0) }
            assert_eq!(&buf, b"\x01ok");
            t.shutdown().await.unwrap();
            assert!(!t.idle());
            assert_eq!(t.write(b"next").await.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
            drop(t);
            mote::rt::stop();
        }).unwrap();
        assert_eq!(peer.join().unwrap().unwrap(), 0, "expected a clean end of TLS");
    }

    #[test]
    fn cancelling_a_blocked_write_prevents_further_writes() {
        let (client, server) = configs();
        let (done, result) = mpsc::channel();
        mote::rt::run(async move {
            let (a, b) = pair();
            mote::rt::spawn(async move { let _ = echo(b, server, usize::MAX).await; });
            let mut t = Tls::handshake(a, "localhost", client).await.unwrap();
            let data = vec![0; 1 << 20];
            poll_fn(|cx| { assert!(pin!(t.write(&data)).poll(cx).is_pending()); Poll::Ready(()) }).await;
            assert!(!t.idle());
            assert_eq!(t.shutdown().await.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
            done.send(t.write(b"next").await.unwrap_err().kind()).unwrap();
            mote::rt::stop();
        }).unwrap();
        assert_eq!(result.recv().unwrap(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn an_upgrade_refuses_plaintext_left_on_the_socket() {
        let (done, result) = mpsc::channel();
        mote::rt::run(async move {
            let (a, b) = pair();
            b.write(b"220 Ready\r\n", &[]).await.unwrap();
            let mut reply = Vec::new();
            a.read(&mut reply, 1).await.unwrap();
            assert_eq!(reply, b"220 Ready\r\n");
            b.write(b"250 plaintext\r\n", &[]).await.unwrap();
            done.send(Tls::over(a, "localhost").await.err().unwrap().kind()).unwrap();
            mote::rt::stop();
        }).unwrap();
        assert_eq!(result.recv().unwrap(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn a_drained_tls_reply_can_reuse_its_session() {
        const REQ: &[u8] = b"POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: 1\r\n\r\nx";
        let (client, server) = configs();
        let (done, result) = mpsc::channel();
        std::thread::spawn(move || mote::rt::run(async move {
            let (a, b) = pair();
            mote::rt::spawn(async move {
                let mut c = ServerConnection::new(server).unwrap();
                let mut raw = Vec::new();
                for _ in 0..2 {
                    let mut plain = Vec::new();
                    while plain.len() < REQ.len() {
                        raw.clear();
                        assert_ne!(b.read(&mut raw, 1).await.unwrap(), 0);
                        let mut s = raw.as_slice();
                        while !s.is_empty() { c.read_tls(&mut s).unwrap(); c.process_new_packets().unwrap(); }
                        let _ = c.reader().read_to_end(&mut plain);
                        while c.wants_write() { raw.clear(); c.write_tls(&mut raw).unwrap(); b.write(&raw, &[]).await.unwrap(); }
                    }
                    assert_eq!(plain, REQ);
                    c.writer().write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").unwrap();
                    raw.clear(); c.write_tls(&mut raw).unwrap(); b.write(&raw, &[]).await.unwrap();
                }
            });
            let pool = mote::client::Pool::new();
            let mut r = pool.send(REQ, async || Tls::handshake(a, "localhost", client).await).await.unwrap();
            assert_eq!(r.next().await.unwrap(), Some(b"ok".as_slice()));
            r.recycle();
            let mut r = pool.send(REQ, async || panic!("dialed again")).await.unwrap();
            assert_eq!(r.next().await.unwrap(), Some(b"ok".as_slice()));
            done.send(()).unwrap();
        }));
        result.recv().unwrap();
    }

    #[test]
    fn a_connected_socket_does_not_replace_the_tls_identity_or_trust_roots() {
        let (client, server) = configs();
        let (done, result) = mpsc::channel();
        std::thread::spawn(move || mote::rt::run(async move {
            let (a, b) = pair();
            let other = server.clone();
            mote::rt::spawn(async move { let _ = echo(b, other, 1).await; });
            let Err(name) = Tls::handshake(a, "wrong.invalid", client).await else { panic!("wrong identity was accepted") };
            assert!(matches!(name.get_ref().and_then(|e| e.downcast_ref::<rustls::Error>()),
                Some(rustls::Error::InvalidCertificate(rustls::CertificateError::NotValidForNameContext { .. }))));

            let (a, b) = pair();
            mote::rt::spawn(async move { let _ = echo(b, server, 1).await; });
            let Err(root) = Tls::over(a, "localhost").await else { panic!("private root was accepted") };
            assert!(matches!(root.get_ref().and_then(|e| e.downcast_ref::<rustls::Error>()),
                Some(rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer))));
            done.send(()).unwrap();
        }));
        result.recv().unwrap();
    }

    #[test]
    fn a_reused_tls_close_during_write_is_retried() {
        let (client, server) = configs();
        let (done, result) = mpsc::channel();
        std::thread::spawn(move || mote::rt::run(async move {
            // Answers the requested number of complete messages, then closes on the first bytes of the next.
            async fn serve(io: Io, conf: Arc<ServerConfig>, length: usize, answers: usize) -> io::Result<()> {
                let (mut c, mut raw, mut plain, mut n) = (ServerConnection::new(conf).map_err(err)?, Vec::new(), Vec::new(), 0);
                loop {
                    while c.wants_write() { let mut b = Vec::new(); c.write_tls(&mut b)?; io.write(&b, &[]).await? }
                    raw.clear();
                    if io.read(&mut raw, 5).await? == 0 { return Ok(()) }
                    let mut s = &raw[..];
                    while !s.is_empty() { c.read_tls(&mut s)?; c.process_new_packets().map_err(err)?; let _ = c.reader().read_to_end(&mut plain); }
                    if n == answers && !plain.is_empty() { return Ok(()) }
                    if plain.len() >= length { plain.clear(); n += 1; c.writer().write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok")?; }
                }
            }
            let run = async {
                let mut out = Vec::new();
                for body in [10usize, 8 << 20] {
                    let small = b"POST / HTTP/1.1\r\nhost: a\r\ncontent-length: 1\r\n\r\nx".to_vec();
                    let mut req = format!("POST / HTTP/1.1\r\nhost: a\r\ncontent-length: {body}\r\n\r\n").into_bytes(); req.resize(req.len() + body, b'x');
                    let pool = mote::client::Pool::new();
                    let dials = std::cell::Cell::new(0);
                    let (len, big) = (small.len(), req.len());
                    let dial = async || { dials.set(dials.get() + 1); let (a, b) = pair(); let first = dials.get() == 1; let s = server.clone(); mote::rt::spawn(async move { let _ = serve(b, s, if first { len } else { big }, 1).await; }); Tls::handshake(a, "localhost", client.clone()).await };
                    let mut r = pool.send(&small, &dial).await?; while r.next().await?.is_some() {} r.recycle();
                    let r = pool.send_repeatable(&req, &dial).await.map(|r| r.status).map_err(|e| e.kind());
                    out.push((body, r, dials.get()));
                }
                Ok::<_, io::Error>(out)
            };
            done.send(run.await).unwrap();
        }));
        let got = result.recv().unwrap().unwrap();
        assert!(got.iter().all(|g| g.1 == Ok(200) && g.2 == 2), "{got:?}");
    }

    #[test]
    fn a_refusal_in_the_middle_of_a_request_can_be_read() {
        let (client, server) = configs();
        let (done, result) = mpsc::channel();
        std::thread::spawn(move || mote::rt::run(async move {
            let (a, b) = pair();
            mote::rt::spawn(async move { refuse(b, server).await.unwrap(); });
            let run = async {
                let mut t = Tls::handshake(a, "localhost", client).await?;
                let sent = t.write(&vec![b'x'; 8 << 20]).await;
                let mut back = mote::client::send(t, b"").await?;
                let status = back.status;
                Ok::<_, io::Error>((sent.is_err(), status, back.next().await?.map(<[u8]>::to_vec)))
            };
            done.send(run.await).unwrap();
        }));
        assert_eq!(result.recv().unwrap().unwrap(), (true, 403, Some(b"no".to_vec())));
    }

    /// What a relay needs: to hear the service while it waits for its client, and while it writes.
    #[test]
    fn an_answer_is_heard_while_waiting_and_while_writing() {
        const NO: &[u8] = b"HTTP/1.1 403 x\r\ncontent-length: 2\r\n\r\nno";
        for (answer, length) in [(NO, 1000), (NO, 8 << 20), (b"", 1000)] {
            let (client, server) = configs();
            let (done, result) = mpsc::channel();
            std::thread::spawn(move || mote::rt::run(async move {
                let (a, b) = pair();
                let keep = std::rc::Rc::new(());
                let theirs = keep.clone();
                mote::rt::spawn(async move { let _ = answer_and_stay(b, server, answer, theirs).await; });
                let run = async {
                    let mut t = Tls::handshake(a, "localhost", client).await?;
                    // The session tickets that come after the handshake are no answer.
                    let early = mote::rt::timeout(Duration::from_millis(20), t.answered()).await.is_ok();
                    let whole = mote::rt::timeout(Duration::from_millis(500), t.write_unless_answered(&vec![b'x'; length])).await??;
                    if whole { mote::rt::timeout(Duration::from_millis(500), t.answered()).await?; }
                    // Said again at once, and nothing of it is lost.
                    t.answered().await;
                    let again = t.write_unless_answered(b"x").await?;
                    let status = match mote::client::send(t, b"").await { Ok(mut back) => (back.status, back.next().await?.map(<[u8]>::to_vec)), Err(_) => (0, None) };
                    Ok::<_, io::Error>((early, whole, again, status))
                };
                done.send(run.await).unwrap();
                drop(keep);
            }));
            let status = if answer.is_empty() { (0, None) } else { (403, Some(b"no".to_vec())) };
            assert_eq!(result.recv().unwrap().unwrap(), (false, length == 1000, false, status), "{length}");
        }
    }

    #[test]
    fn a_request_larger_than_the_tls_buffer_arrives_whole() {
        let (client, server) = configs();
        let (done, result) = mpsc::channel();
        std::thread::spawn(move || mote::rt::run(async move {
            let (a, b) = pair();
            let body: Vec<u8> = (0..300_000u32).map(|i| ((i * 7) >> 3) as u8).collect();
            let length = body.len();
            mote::rt::spawn(async move { let _ = echo(b, server, length).await; });
            let run = async {
                let mut t = Tls::handshake(a, "localhost", client).await?;
                t.write(&body).await?;
                let mut got = Vec::new();
                while t.read(&mut got, 5).await? > 0 {}
                Ok::<_, io::Error>(got == body)
            };
            done.send(run.await).unwrap();
        }));
        assert!(result.recv().unwrap().unwrap());
    }
}
