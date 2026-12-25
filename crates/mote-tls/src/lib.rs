//! TLS for outbound calls: rustls driven over the engine's sockets.
use mote::{client::{Wire, dial}, rt::Io};
use rustls::{ClientConfig, ClientConnection, RootCertStore};
use std::{io::{self, Read, Write}, sync::{Arc, OnceLock}};
static CONF: OnceLock<Arc<ClientConfig>> = OnceLock::new();
pub struct Tls { io: Io, c: ClientConnection, raw: Vec<u8> }
fn err(e: impl std::error::Error + Send + Sync + 'static) -> io::Error { io::Error::new(io::ErrorKind::InvalidData, e) }
/// ring is marked deprecated because it lacks post-quantum key exchange. The alternative, aws-lc, is a far larger C build.
#[allow(deprecated)]
fn provider() -> Arc<rustls::crypto::CryptoProvider> { Arc::new(rustls::crypto::ring::default_provider()) }
impl Tls {
    pub async fn connect(host: &str, port: u16) -> io::Result<Self> {
        let conf = CONF.get_or_init(|| Arc::new(ClientConfig::builder_with_provider(provider()).with_safe_default_protocol_versions().expect("ring supports TLS 1.2 and 1.3").with_root_certificates(RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.into() }).with_no_client_auth())).clone();
        let c = ClientConnection::new(conf, host.to_owned().try_into().map_err(err)?).map_err(err)?;
        let mut t = Tls { io: dial(host, port).await?, c, raw: Vec::new() };
        while t.c.is_handshaking() { t.flush().await?; if t.c.is_handshaking() && !t.fill(10).await? { return Err(io::ErrorKind::UnexpectedEof.into()) } }
        t.flush().await?;
        Ok(t)
    }
    async fn flush(&mut self) -> io::Result<()> { while self.c.wants_write() { let mut b = Vec::new(); self.c.write_tls(&mut b)?; self.io.write(&b, &[]).await? } Ok(()) }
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
            self.flush().await?;
            if !self.fill(secs).await? { return Err(io::ErrorKind::UnexpectedEof.into()) }
        }
    }
    async fn write(&mut self, b: &[u8]) -> io::Result<()> { self.c.writer().write_all(b)?; self.flush().await }
}
