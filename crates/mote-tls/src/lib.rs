//! TLS for outbound calls: rustls driven over the engine's sockets.
use mote::{client::{Wire, dial}, rt::Io};
use rustls::{ClientConfig, ClientConnection, RootCertStore};
use std::{io::{self, Read, Write}, sync::{Arc, OnceLock}};
static CONF: OnceLock<Arc<ClientConfig>> = OnceLock::new();
pub struct Tls { io: Io, c: ClientConnection, raw: Vec<u8>, /** A write failed, so records are missing. What the server said before can still be read. */ cut: bool }
fn err(e: impl std::error::Error + Send + Sync + 'static) -> io::Error { io::Error::new(io::ErrorKind::InvalidData, e) }
/// ring is marked deprecated because it lacks post-quantum key exchange. The alternative, aws-lc, is a far larger C build.
#[allow(deprecated)]
fn provider() -> Arc<rustls::crypto::CryptoProvider> { Arc::new(rustls::crypto::ring::default_provider()) }
impl Tls {
    pub async fn connect(host: &str, port: u16) -> io::Result<Self> {
        let conf = CONF.get_or_init(|| Arc::new(ClientConfig::builder_with_provider(provider()).with_safe_default_protocol_versions().expect("ring supports TLS 1.2 and 1.3").with_root_certificates(RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.into() }).with_no_client_auth())).clone();
        Self::over(dial(host, port).await?, conf, host).await
    }
    async fn over(io: Io, conf: Arc<ClientConfig>, host: &str) -> io::Result<Self> {
        let c = ClientConnection::new(conf, host.to_owned().try_into().map_err(err)?).map_err(err)?;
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
    async fn fill(&mut self, secs: u32) -> io::Result<bool> {
        self.raw.clear();
        if self.io.read(&mut self.raw, secs).await? == 0 { return Ok(false) }
        let mut s = &self.raw[..];
        while !s.is_empty() { self.c.read_tls(&mut s)?; self.c.process_new_packets().map_err(err)?; }
        Ok(true)
    }
}
impl Wire for Tls {
    async fn read(&mut self, b: &mut Vec<u8>, secs: u32) -> io::Result<usize> {
        loop {
            let l = b.len(); b.resize(l + 4096, 0);
            let r = self.c.reader().read(&mut b[l..]);
            b.truncate(l + *r.as_ref().unwrap_or(&0));
            match r { Ok(n) => return Ok(n), Err(e) if e.kind() == io::ErrorKind::WouldBlock => {} Err(e) => return Err(e) }
            let sent = self.flush().await;
            match self.fill(secs).await { Ok(true) => {}, end => return Err(sent.err().or(end.err()).unwrap_or_else(|| io::ErrorKind::UnexpectedEof.into())) }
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::{ServerConfig, ServerConnection};
    use std::{os::unix::net::UnixStream, sync::mpsc};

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
        let client = Arc::new(ClientConfig::builder_with_provider(provider()).with_safe_default_protocol_versions().unwrap().with_root_certificates(roots).with_no_client_auth());
        let server = Arc::new(ServerConfig::builder_with_provider(provider()).with_safe_default_protocol_versions().unwrap().with_no_client_auth().with_single_cert(vec![cert], key.into()).unwrap());
        (client, server)
    }
    fn pair() -> (Io, Io) {
        let (a, b) = UnixStream::pair().unwrap();
        for s in [&a, &b] { s.set_nonblocking(true).unwrap(); }
        (Io::new(a.into()).unwrap(), Io::new(b.into()).unwrap())
    }

    #[test]
    fn a_refusal_in_the_middle_of_a_request_can_be_read() {
        let (client, server) = configs();
        let (done, result) = mpsc::channel();
        std::thread::spawn(move || mote::rt::run(async move {
            let (a, b) = pair();
            mote::rt::spawn(async move { refuse(b, server).await.unwrap(); });
            let run = async {
                let mut t = Tls::over(a, client, "localhost").await?;
                let sent = t.write(&vec![b'x'; 8 << 20]).await;
                let mut back = mote::client::send(t, b"").await?;
                let status = back.status;
                Ok::<_, io::Error>((sent.is_err(), status, back.next().await?.map(<[u8]>::to_vec)))
            };
            done.send(run.await).unwrap();
        }));
        assert_eq!(result.recv().unwrap().unwrap(), (true, 403, Some(b"no".to_vec())));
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
                let mut t = Tls::over(a, client, "localhost").await?;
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
