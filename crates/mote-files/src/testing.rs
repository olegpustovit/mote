//! A served app on a real port, and directories that go away.
use mote::{http::{Ctx, Reply, Req}, rt, upload::{self, Limits, Take}};
use std::{io::{Read, Write}, net::TcpStream, path::{Path, PathBuf}, time::Duration};

pub(crate) struct Temp(pub PathBuf);
impl Temp {
    pub(crate) fn new() -> Self {
        let path = std::env::temp_dir().join(format!("mote-files-{}-{:?}", std::process::id(), std::time::Instant::now()).replace([' ', '{', '}', ':'], ""));
        std::fs::create_dir(&path).unwrap();
        Temp(path)
    }
    /// Names of everything in it, sorted.
    pub(crate) fn names(&self) -> Vec<String> {
        let mut all: Vec<String> = std::fs::read_dir(&self.0).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        all.sort();
        all
    }
}
impl std::ops::Deref for Temp { type Target = Path; fn deref(&self) -> &Path { &self.0 } }
impl Drop for Temp { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); } }

/// Runs `f` in a runtime of its own until it returns.
pub(crate) fn run<T: Send + 'static>(f: impl AsyncFnOnce() -> T + Send + 'static) -> T {
    let (tell, told) = std::sync::mpsc::channel();
    std::thread::spawn(move || rt::run(async move {
        let _ = tell.send(f().await);
        // SAFETY: rt::run blocks SIGTERM on this thread and takes it as the order to stop.
        unsafe { libc::raise(libc::SIGTERM) };
    }));
    told.recv().expect("the test's main task panicked")
}

/// Serves until the test's process ends.
pub(crate) fn serve<H: AsyncFn(&Req<'_>, &mut Ctx) -> Reply + Send + Sync>(h: &'static H) -> u16 {
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    std::thread::spawn(move || rt::run(async move { upload::serve(&format!("127.0.0.1:{port}"), Limits::default(), |_| Take::Stream(1 << 30), h).await.unwrap() }));
    while TcpStream::connect(("127.0.0.1", port)).is_err() { std::thread::sleep(Duration::from_millis(1)) }
    port
}
/// The head and all that follows until the server closes.
pub(crate) fn ask(port: u16, wire: &[u8]) -> (String, Vec<u8>) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    s.write_all(wire).unwrap();
    let mut b = Vec::new();
    s.read_to_end(&mut b).unwrap();
    let end = b.windows(4).position(|w| w == b"\r\n\r\n").expect("a head") + 4;
    (String::from_utf8(b[..end].to_vec()).unwrap(), b[end..].to_vec())
}
