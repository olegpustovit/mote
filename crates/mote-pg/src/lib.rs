//! PostgreSQL client: extended protocol, cached statements, rows borrowed from the read buffer.
use postgres_protocol::authentication::sasl::{ChannelBinding, SCRAM_SHA_256, ScramSha256};
use mote::rt::{self, Io};
use std::{cell::RefCell, collections::VecDeque, future::poll_fn, io, net::ToSocketAddrs, task::Poll, time::{Duration, Instant}};

#[derive(Debug)]
pub enum Error { Io(io::Error), Db { code: [u8; 5], msg: String } }
impl From<io::Error> for Error { fn from(e: io::Error) -> Self { Self::Io(e) } }
impl std::fmt::Display for Error { fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { match self { Self::Io(e) => write!(f, "io: {e}"), Self::Db { code, msg } => write!(f, "{}: {msg}", String::from_utf8_lossy(code)) } } }

pub struct Row<'a>(&'a [u8]);
impl<'a> Row<'a> {
    /// Next column, or None for NULL.
    pub fn col(&mut self) -> Option<&'a [u8]> {
        let (l, rest) = self.0.split_at_checked(4)?;
        let n = i32::from_be_bytes(l.try_into().ok()?);
        if n < 0 { self.0 = rest; return None }
        let (v, rest) = rest.split_at_checked(n as usize)?;
        self.0 = rest;
        Some(v)
    }
}

pub struct Pg { s: Io, r: Vec<u8>, at: usize, w: Vec<u8>, stmts: Vec<&'static str>, broken: bool }

fn bad(m: &str) -> io::Error { io::Error::new(io::ErrorKind::InvalidData, m.to_owned()) }

impl Pg {
    /// postgres://user:password@host:port/db
    pub async fn connect(url: &str) -> Result<Self, Error> {
        let (cred, rest) = url.strip_prefix("postgres://").and_then(|u| u.split_once('@')).ok_or_else(|| bad("database url"))?;
        let (user, pass) = cred.split_once(':').unwrap_or((cred, ""));
        let (host, db) = rest.split_once('/').ok_or_else(|| bad("database url"))?;
        let s = Io::connect(host.to_socket_addrs()?.next().ok_or_else(|| bad("database host"))?).await?;
        let mut c = Self { s, r: Vec::with_capacity(8192), at: 0, w: Vec::with_capacity(1024), stmts: Vec::new(), broken: false };
        c.w.extend_from_slice(&[0, 0, 0, 0, 0, 3, 0, 0]);
        for kv in [("user", user), ("database", db), ("statement_timeout", "4000")] { for x in [kv.0, kv.1] { c.w.extend_from_slice(x.as_bytes()); c.w.push(0) } }
        c.w.push(0);
        let n = c.w.len() as u32; c.w[..4].copy_from_slice(&n.to_be_bytes());
        c.flush().await?;
        let mut scram: Option<ScramSha256> = None;
        loop {
            let (t, a, b) = c.msg().await?;
            match t {
                b'R' => {
                    let k = u32::from_be_bytes(c.r[a..a + 4].try_into().map_err(|_| bad("auth"))?);
                    match k {
                        0 => {}
                        10 => { let sc = ScramSha256::new(pass.as_bytes(), ChannelBinding::unsupported()); c.begin(b'p'); c.w.extend_from_slice(SCRAM_SHA_256.as_bytes()); c.w.push(0); let m = sc.message(); c.w.extend_from_slice(&(m.len() as u32).to_be_bytes()); c.w.extend_from_slice(m); c.finish(0); c.flush().await?; scram = Some(sc); }
                        11 => { let sc = scram.as_mut().ok_or_else(|| bad("auth"))?; sc.update(&c.r[a + 4..b])?; let m = sc.message().to_vec(); c.begin(b'p'); c.w.extend_from_slice(&m); c.finish(0); c.flush().await?; }
                        12 => scram.as_mut().ok_or_else(|| bad("auth"))?.finish(&c.r[a + 4..b])?,
                        _ => return Err(bad("unsupported auth method").into()),
                    }
                }
                b'E' => return Err(db_err(&c.r[a..b])),
                b'Z' => return Ok(c),
                _ => {}
            }
        }
    }

    /// False when the server closed the idle connection or a protocol error left it unusable.
    pub fn healthy(&self) -> bool {
        if self.broken { return false }
        let mut b = 0u8;
        let n = unsafe { libc::recv(self.s.fd(), (&raw mut b).cast(), 1, libc::MSG_PEEK | libc::MSG_DONTWAIT) };
        n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::WouldBlock
    }

    /// Runs one statement in one round trip (parse is pipelined on first use). `f` sees each row borrowed.
    pub async fn query(&mut self, sql: &'static str, params: &[Option<&[u8]>], mut f: impl FnMut(Row)) -> Result<u32, Error> {
        let known = self.stmts.iter().position(|s| std::ptr::eq(*s, sql));
        let id = known.unwrap_or(self.stmts.len());
        let mut name = [b's', b'0' + (id / 100 % 10) as u8, b'0' + (id / 10 % 10) as u8, b'0' + (id % 10) as u8, 0];
        if id > 999 { name[0] = b'?' }
        if known.is_none() {
            let m = self.begin(b'P'); self.w.extend_from_slice(&name); self.w.extend_from_slice(sql.as_bytes()); self.w.extend_from_slice(&[0, 0, 0]); self.finish(m);
            self.stmts.push(sql);
        }
        let m = self.begin(b'B');
        self.w.push(0); self.w.extend_from_slice(&name); self.w.extend_from_slice(&[0, 0]);
        self.w.extend_from_slice(&(params.len() as u16).to_be_bytes());
        for p in params { match p { None => self.w.extend_from_slice(&(-1i32).to_be_bytes()), Some(v) => { self.w.extend_from_slice(&(v.len() as u32).to_be_bytes()); self.w.extend_from_slice(v) } } }
        self.w.extend_from_slice(&[0, 1, 0, 1]);
        self.finish(m);
        self.w.extend_from_slice(b"E\0\0\0\x09\0\0\0\0\0S\0\0\0\x04");
        let r = self.drain(&mut f).await;
        if r.is_err() && known.is_none() { self.stmts.truncate(id); if self.stmts.len() == id { self.broken = true } }
        r
    }

    /// Multi-statement text for migrations.
    pub async fn batch(&mut self, sql: &str) -> Result<u32, Error> {
        let m = self.begin(b'Q'); self.w.extend_from_slice(sql.as_bytes()); self.w.push(0); self.finish(m);
        self.drain(&mut |_| {}).await
    }

    async fn drain(&mut self, f: &mut dyn FnMut(Row<'_>)) -> Result<u32, Error> {
        // Broken until the server says it is ready again, so a dropped request never returns a half-read connection.
        self.broken = true;
        let r = self.drain_inner(f).await;
        self.broken = matches!(r, Err(Error::Io(_)));
        r
    }
    async fn drain_inner(&mut self, f: &mut dyn FnMut(Row)) -> Result<u32, Error> {
        self.flush().await?;
        let (mut rows, mut err) = (0, None);
        loop {
            let (t, a, b) = self.msg().await?;
            match t {
                b'D' => { rows += 1; f(Row(self.r.get(a + 2..b).ok_or_else(|| bad("row"))?)) }
                b'E' => err = Some(db_err(&self.r[a..b])),
                b'Z' => { return err.map_or(Ok(rows), Err) }
                _ => {}
            }
        }
    }
    fn begin(&mut self, t: u8) -> usize { self.w.push(t); self.w.extend_from_slice(&[0; 4]); self.w.len() - 4 }
    fn finish(&mut self, at: usize) { let at = if at == 0 { 1 } else { at }; let n = (self.w.len() - at) as u32; self.w[at..at + 4].copy_from_slice(&n.to_be_bytes()); }
    async fn flush(&mut self) -> io::Result<()> { let r = self.s.write(&self.w, &[]).await; self.w.clear(); r }
    async fn msg(&mut self) -> io::Result<(u8, usize, usize)> {
        loop {
            let have = self.r.len() - self.at;
            if have >= 5 {
                let h = &self.r[self.at..];
                let n = u32::from_be_bytes([h[1], h[2], h[3], h[4]]) as usize + 1;
                if !(5..64 << 20).contains(&n) { return Err(bad("message length")) }
                if have >= n { let a = self.at; self.at += n; return Ok((self.r[a], a + 5, a + n)) }
            }
            if self.at > 0 { self.r.drain(..self.at); self.at = 0; }
            if self.s.read(&mut self.r, 5).await? == 0 { return Err(io::ErrorKind::UnexpectedEof.into()) }
        }
    }
}
impl Drop for Pg { fn drop(&mut self) { unsafe { libc::send(self.s.fd(), b"X\0\0\0\x04".as_ptr().cast(), 5, libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT); } } }
fn db_err(mut b: &[u8]) -> Error {
    let (mut code, mut msg) = (*b"XX000", String::new());
    while let Some((&t, rest)) = b.split_first() { if t == 0 { break } let n = rest.iter().position(|&c| c == 0).unwrap_or(rest.len()); let v = &rest[..n]; match t { b'C' => if let Ok(c) = v.try_into() { code = c }, b'M' => msg = String::from_utf8_lossy(v).into_owned(), _ => {} } b = rest.get(n + 1..).unwrap_or(&[]); }
    Error::Db { code, msg }
}

/// At most `max` connections; tasks queue for one without holding anything else, and quiet ones close.
struct Pool { url: &'static str, max: usize, open: usize, free: Vec<(Pg, Instant)>, wait: VecDeque<u32>, reaping: bool }
thread_local!(static POOL: RefCell<Pool> = const { RefCell::new(Pool { url: "", max: 2, open: 0, free: Vec::new(), wait: VecDeque::new(), reaping: false }) });
pub struct Conn(Option<Pg>);
impl std::ops::Deref for Conn { type Target = Pg; fn deref(&self) -> &Pg { self.0.as_ref().expect("present until drop") } }
impl std::ops::DerefMut for Conn { fn deref_mut(&mut self) -> &mut Pg { self.0.as_mut().expect("present until drop") } }
pub fn configure(url: &'static str, max: usize) { POOL.with_borrow_mut(|p| { p.url = url; p.max = max.max(1) }) }
pub async fn get() -> Result<Conn, Error> {
    let until = Instant::now() + Duration::from_secs(10);
    let have = poll_fn(|_| POOL.with_borrow_mut(|p| {
        // Each waiter is queued exactly once, so every release wakes someone who is really waiting.
        let me = rt::current(); let at = p.wait.iter().position(|w| *w == me);
        // First come, first served: a newcomer never overtakes a waiting task.
        let turn = at.map_or(p.wait.is_empty(), |i| i == 0) && (!p.free.is_empty() || p.open < p.max);
        if turn { if at.is_some() { p.wait.pop_front(); } if let Some(n) = p.wait.front() { rt::wake(*n) } }
        if turn { while let Some((c, _)) = p.free.pop() { if c.healthy() { return Poll::Ready(Ok(Some(c))) } p.open -= 1; }
        if p.open < p.max { p.open += 1; return Poll::Ready(Ok(None)) } }
        if Instant::now() > until { if let Some(i) = at { p.wait.remove(i); } return Poll::Ready(Err(Error::Io(io::ErrorKind::TimedOut.into()))) }
        if !p.wait.contains(&me) { p.wait.push_back(me) } Poll::Pending
    })).await?;
    let mut slot = Conn(have);
    if slot.0.is_none() { slot.0 = Some(Pg::connect(POOL.with_borrow(|p| p.url)).await?) }
    Ok(slot)
}
impl Drop for Conn {
    fn drop(&mut self) {
        let c = self.0.take();
        let (next, reap) = POOL.with_borrow_mut(|p| {
            match c { Some(c) if !c.broken => p.free.push((c, Instant::now())), _ => p.open -= 1 }
            (p.wait.front().copied(), !p.free.is_empty() && !std::mem::replace(&mut p.reaping, true))
        });
        if let Some(id) = next { rt::wake(id) }
        if reap { rt::spawn(async { loop {
            rt::sleep(Duration::from_secs(5)).await;
            let old = POOL.with_borrow_mut(|p| { let mut old = Vec::new(); let mut i = 0; while i < p.free.len() { if p.free[i].1.elapsed().as_secs() >= 5 { old.push(p.free.swap_remove(i)); p.open -= 1 } else { i += 1 } } if p.free.is_empty() { p.reaping = p.open > 0; p.free = Vec::new() } old });
            drop(old);
            if !POOL.with_borrow(|p| p.reaping) { return }
        } }) }
    }
}

pub async fn migrate(pg: &mut Pg, files: &[(i64, &str)]) -> Result<i64, Error> {
    let mut have = 0;
    let cur = "SELECT coalesce(max(version), 0)::int8 FROM _lean_migrations";
    async fn read(pg: &mut Pg, sql: &'static str, have: &mut i64) -> Result<u32, Error> { pg.query(sql, &[], |mut r| *have = r.col().and_then(|v| v.try_into().ok()).map_or(0, i64::from_be_bytes)).await }
    match read(pg, cur, &mut have).await { Ok(_) => {} Err(Error::Db { code, .. }) if &code == b"42P01" => { pg.broken = false } Err(e) => return Err(e) }
    let last = files.last().map_or(0, |f| f.0);
    if have >= last { return Ok(have) }
    pg.batch("SELECT pg_advisory_lock(7236001); CREATE TABLE IF NOT EXISTS _lean_migrations (version int8 PRIMARY KEY, at timestamptz NOT NULL DEFAULT now())").await?;
    have = 0; read(pg, cur, &mut have).await?;
    for (v, sql) in files.iter().filter(|f| f.0 > have) { pg.batch(&format!("BEGIN; {sql}; INSERT INTO _lean_migrations (version) VALUES ({v}); COMMIT")).await?; }
    pg.batch("SELECT pg_advisory_unlock(7236001)").await?;
    Ok(last)
}
