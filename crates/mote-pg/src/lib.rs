//! PostgreSQL extended protocol with borrowed binary rows and a process-wide connection pool.
mod auth;
mod schema;
mod scram;
mod types;
#[cfg(feature = "jobs")]
pub mod jobs;
#[cfg(feature = "listen")]
mod listen;
#[cfg(any(test, feature = "test"))]
pub mod test;

pub use auth::settings;
pub use schema::{Column, Description, adopt, migrate, replaces, rollback_safe};
pub use scram::{hmac_sha256, sha256};
pub use types::{Array, Param, Row};
#[cfg(feature = "listen")]
pub use listen::{Changes, Feed, Listener};
#[cfg(feature = "feed-keys")]
pub use listen::KeyChanges;

use mote::rt::Io;
use std::io;

/// What a query can fail with.
#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    /// What the server said. See the accessors on [`Error`].
    Db { code: [u8; 5], msg: String, constraint: Option<Box<str>>, hint: Option<Box<str>>, position: Option<u32> },
}
impl From<io::Error> for Error { fn from(e: io::Error) -> Self { Self::Io(e) } }
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self { Self::Io(e) => write!(f, "io: {e}"), Self::Db { code, msg, .. } => write!(f, "{}: {msg}", String::from_utf8_lossy(code)) }
    }
}
impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self { Self::Io(e) => Some(e), Self::Db { .. } => None }
    }
}
impl Error {
    /// A five-character PostgreSQL SQLSTATE, if this error came from the server.
    pub fn sqlstate(&self) -> Option<&str> {
        match self { Self::Db { code, .. } => std::str::from_utf8(code).ok(), Self::Io(_) => None }
    }
    /// The constraint that was violated, by the name it has in the schema. A unique violation
    /// on `CONSTRAINT items_title_key` is what an app answers with 409.
    pub fn constraint(&self) -> Option<&str> {
        match self { Self::Db { constraint, .. } => constraint.as_deref(), Self::Io(_) => None }
    }
    /// The server's suggestion, if it has one.
    pub fn hint(&self) -> Option<&str> {
        match self { Self::Db { hint, .. } => hint.as_deref(), Self::Io(_) => None }
    }
    /// Where in the statement the error is: a count of characters, starting at 1.
    pub fn position(&self) -> Option<u32> {
        match self { Self::Db { position, .. } => *position, Self::Io(_) => None }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State { Busy, Idle, Transaction, Failed }
struct Statement { sql: &'static str, oids: Vec<u32> }

/// One connection. An app takes one from the pool ([`get`]) rather than connecting.
pub struct Pg {
    s: Option<Io>, r: Vec<u8>, at: usize, w: Vec<u8>, stmts: Vec<Statement>, cache: bool, state: State,
    /// A transaction was asked for, and BEGIN goes out with its first statement.
    begin: bool,
    /// Seconds without a byte from the server before an answer is given up. 0 waits as long as it takes.
    wait: u32,
    #[cfg(feature = "listen")]
    notifications: Option<listen::Notifications>,
    /// A job was enqueued: wake this process's workers once it is committed.
    #[cfg(feature = "jobs")]
    ring: bool,
}

/// Errors that a later connection attempt can cure.
fn refused(e: &Error) -> bool {
    use io::ErrorKind::*;
    match e {
        Error::Io(e) => matches!(e.kind(), ConnectionRefused | ConnectionReset | ConnectionAborted | BrokenPipe
            | UnexpectedEof | NotFound | AddrNotAvailable | WouldBlock | TimedOut),
        // Too many clients, or the server is starting or stopping.
        Error::Db { .. } => matches!(e.sqlstate(), Some("53300" | "57P01" | "57P02" | "57P03")),
    }
}

/// BEGIN in the extended protocol, without a Sync: if it fails, the server skips everything up to the next one.
const BEGIN: &[u8] = b"P\0\0\0\x0d\0BEGIN\0\0\0B\0\0\0\x0c\0\0\0\0\0\0\0\0E\0\0\0\x09\0\0\0\0\0";
const SYNC: &[u8] = b"S\0\0\0\x04";
/// How a statement was sent: already prepared, prepared under a name that stays, or without one.
#[derive(Clone, Copy, PartialEq)]
enum Sent { Known, Named, Unnamed }
/// Beyond the statement_timeout of 4 seconds, which the server enforces.
const WAIT: u32 = 5;

fn bad(m: &'static str) -> io::Error { io::Error::new(io::ErrorKind::InvalidData, m) }

#[cold]
fn command_rows(tag: &[u8]) -> io::Result<u32> {
    let tag = tag.strip_suffix(b"\0").ok_or_else(|| bad("unterminated PostgreSQL command tag"))?;
    // Tags with counts end in a decimal word, including INSERT's second number.
    let digits = tag.rsplit(|&b| b == b' ').next().unwrap_or_default();
    let mut count = 0u32;
    for &b in digits {
        let d = b.wrapping_sub(b'0');
        if d > 9 { return Ok(0) }
        count = count.saturating_mul(10).saturating_add(u32::from(d));
    }
    Ok(count)
}

impl Pg {
    /// Whether this connection is idle and the socket has no pending closures or messages.
    pub fn healthy(&self) -> bool {
        let Some(s) = &self.s else { return false; };
        if self.state != State::Idle || self.at != self.r.len() { return false; }
        s.peek().is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock)
    }

    /// Runs one statement in one round trip. The callback sees each binary row while it is borrowed.
    /// Returns rows delivered, or the command tag's count for a statement without rows, such as UPDATE.
    /// Counts above [u32::MAX] saturate.
    pub async fn query(&mut self, sql: &'static str, params: &[Param<'_>], mut f: impl FnMut(Row<'_>)) -> Result<u32, Error> {
        self.query_with(sql, params, &mut f).await
    }

    // Share the protocol state machine across row callbacks. The callback stays in the caller's future.
    #[inline(never)]
    async fn query_with(&mut self, sql: &'static str, params: &[Param<'_>], f: &mut dyn FnMut(Row<'_>)) -> Result<u32, Error> {
        self.ready()?;
        let begin = self.begin;
        if begin { self.w.extend_from_slice(BEGIN); }
        let new = match self.put(sql, params) { Ok(sent) => sent == Sent::Named, Err(e) => { self.w.clear(); return Err(e.into()); } };
        self.w.extend_from_slice(SYNC);
        let mut rows = 0u32;
        let mut parsed = 0;
        let mut discard = false;
        self.begin = false;
        let mut result = self.exchange(&mut |kind, bytes| {
            match kind {
                b'D' => { rows = rows.saturating_add(1); f(Row::new(bytes)?); }
                b'1' => parsed += 1,
                b'C' => {
                    discard |= matches!(bytes, b"DISCARD ALL\0" | b"DEALLOCATE\0" | b"DEALLOCATE ALL\0");
                    if rows == 0 { rows = command_rows(bytes)?; }
                }
                _ => {}
            }
            Ok(())
        }).await;
        if begin { result = self.begun(result); }
        if discard || result.as_ref().is_err_and(|e| matches!(e.sqlstate(), Some("26000" | "0A000"))) { self.disable_cache(); }
        if new && parsed <= usize::from(begin) { self.stmts.pop(); }
        result.map(|_| rows)
    }

    /// Writes the messages of one statement, without a Sync. One that is prepared here counts as known at once, for
    /// the same one later in its group. The caller takes it back if the server did not come to parse it.
    fn put(&mut self, sql: &'static str, params: &[Param<'_>]) -> io::Result<Sent> {
        // Only a previously validated string with the same address, length and parameter OIDs can hit.
        let known = self.stmts.iter().position(|s| std::ptr::eq(s.sql, sql) && s.oids.len() == params.len() && s.oids.iter().zip(params).all(|(&oid, p)| oid == p.oid()));
        let new = known.is_none() && self.cache && self.stmts.len() < 64;
        let mut name = [b's', b'0', b'0', 0];
        let name = if let Some(id) = known.or_else(|| new.then_some(self.stmts.len())) {
            name[1] += (id / 10) as u8;
            name[2] += (id % 10) as u8;
            &name[..]
        } else { &b"\0"[..] };
        if known.is_none() {
            if params.len() > i16::MAX as usize || sql.as_bytes().contains(&0) { return Err(bad("invalid PostgreSQL query")); }
            let m = self.begin(b'P');
            self.w.extend_from_slice(name);
            self.w.extend_from_slice(sql.as_bytes());
            self.w.push(0);
            self.w.extend_from_slice(&(params.len() as u16).to_be_bytes());
            for p in params { self.w.extend_from_slice(&p.oid().to_be_bytes()); }
            self.finish(m)?;
        }
        let m = self.begin(b'B');
        self.w.push(0);
        self.w.extend_from_slice(name);
        if params.iter().all(|p| p.format() == 1) {
            self.w.extend_from_slice(&[0, 1, 0, 1]); // all parameters use binary format
        } else {
            self.w.extend_from_slice(&(params.len() as u16).to_be_bytes());
            for p in params { self.w.extend_from_slice(&p.format().to_be_bytes()); }
        }
        self.w.extend_from_slice(&(params.len() as u16).to_be_bytes());
        for p in params { p.write(&mut self.w)?; }
        self.w.extend_from_slice(&[0, 1, 0, 1]); // all results use binary format
        self.finish(m)?;
        self.w.extend_from_slice(b"E\0\0\0\x09\0\0\0\0\0");
        if new { self.stmts.push(Statement { sql, oids: params.iter().map(Param::oid).collect() }); }
        Ok(match known { Some(_) => Sent::Known, None if new => Sent::Named, None => Sent::Unnamed })
    }

    /// Runs multi-statement SQL using PostgreSQL's simple-query protocol.
    pub async fn batch(&mut self, sql: &str) -> Result<u32, Error> { self.command(sql).await.map(|(rows, _)| rows) }

    async fn command(&mut self, sql: &str) -> Result<(u32, bool), Error> {
        self.begin_now().await?;
        if sql.contains('\0') { return Err(bad("NUL in PostgreSQL query").into()); }
        let m = self.begin(b'Q');
        self.w.extend_from_slice(sql.as_bytes());
        self.w.push(0);
        if let Err(e) = self.finish(m) { self.w.clear(); return Err(e.into()); }
        let (mut rows, mut commit, mut discard) = (0, false, false);
        let result = self.exchange(&mut |kind, bytes| {
            if kind == b'D' { rows += 1; }
            if kind == b'C' {
                commit = bytes == b"COMMIT\0";
                discard |= matches!(bytes, b"DISCARD ALL\0" | b"DEALLOCATE\0" | b"DEALLOCATE ALL\0");
            }
            Ok(())
        }).await;
        if discard { self.disable_cache(); }
        result.map(|_| (rows, commit))
    }

    /// Starts a transaction on an idle connection. `BEGIN` is sent together with the first statement, so it costs no
    /// round trip of its own, and one without statements costs none at all.
    pub async fn transaction(&mut self) -> Result<Transaction<'_>, Error> {
        self.start_transaction()?;
        Ok(Transaction { pg: self })
    }
    fn start_transaction(&mut self) -> Result<(), Error> {
        if self.state != State::Idle { return Err(bad("PostgreSQL connection is not idle").into()); }
        // Already now, so that a connection whose transaction was forgotten is not used again.
        (self.state, self.begin) = (State::Transaction, true);
        Ok(())
    }
    /// Sends a BEGIN that still waits, for messages that cannot share its group.
    async fn begin_now(&mut self) -> Result<(), Error> {
        self.ready()?;
        if !std::mem::take(&mut self.begin) { return Ok(()); }
        self.w.extend_from_slice(BEGIN);
        self.w.extend_from_slice(SYNC);
        let result = self.exchange(&mut |_, _| Ok(())).await;
        self.begun(result)
    }
    /// After an exchange that had BEGIN in front. If that failed there is no transaction, and what follows must not
    /// run without one.
    fn begun(&mut self, result: Result<(), Error>) -> Result<(), Error> {
        if result.is_err() && self.state == State::Idle { self.close(); }
        result
    }

    fn disable_cache(&mut self) { self.cache = false; self.stmts.clear(); }
    fn close(&mut self) { self.state = State::Busy; self.s.take(); }
    fn ready(&self) -> io::Result<()> {
        if self.state == State::Busy { return Err(bad("PostgreSQL connection is unusable after an incomplete operation")); }
        Ok(())
    }
    // Keep one protocol loop for queries, pipes and descriptions. The caller owns the callback.
    #[inline(never)]
    async fn exchange(&mut self, handle: &mut dyn FnMut(u8, &[u8]) -> io::Result<()>) -> Result<(), Error> {
        self.state = State::Busy;
        self.flush().await?;
        let mut err = None;
        loop {
            let (kind, a, b) = self.msg(false).await?;
            match kind {
                b'E' => err = Some(db_err(&self.r[a..b])),
                b'Z' => {
                    self.state = match &self.r[a..b] {
                        b"I" => State::Idle, b"T" => State::Transaction, b"E" => State::Failed,
                        _ => return Err(bad("invalid PostgreSQL transaction status").into()),
                    };
                    #[cfg(feature = "jobs")]
                    if self.state == State::Idle && std::mem::take(&mut self.ring) { jobs::ring_local(); }
                    return err.map_or(Ok(()), Err);
                }
                b'G' | b'H' | b'W' => { self.close(); return Err(bad("PostgreSQL COPY is unsupported").into()); }
                #[cfg(feature = "listen")]
                b'A' => if let Some(notifications) = &mut self.notifications { notifications.push(&self.r[a..b])?; },
                _ => handle(kind, &self.r[a..b])?,
            }
        }
    }
    fn begin(&mut self, kind: u8) -> usize {
        self.w.push(kind);
        self.w.extend_from_slice(&[0; 4]);
        self.w.len() - 4
    }
    fn finish(&mut self, at: usize) -> io::Result<()> {
        let len = i32::try_from(self.w.len() - at).map_err(|_| bad("PostgreSQL message too large"))?;
        self.w[at..at + 4].copy_from_slice(&len.to_be_bytes());
        Ok(())
    }
    async fn flush(&mut self) -> io::Result<()> {
        let s = self.s.as_ref().ok_or_else(|| bad("PostgreSQL connection is closed"))?;
        let result = s.write(&self.w, &[]).await;
        self.w.clear();
        result
    }
    async fn msg(&mut self, idle: bool) -> io::Result<(u8, usize, usize)> {
        let s = self.s.as_ref().ok_or_else(|| bad("PostgreSQL connection is closed"))?;
        loop {
            let h = &self.r[self.at..];
            if h.len() >= 5 {
                let n = u32::from_be_bytes(h[1..5].try_into().unwrap()) as usize + 1;
                if !(5..64 << 20).contains(&n) { return Err(bad("invalid PostgreSQL message length")); }
                if h.len() >= n { let start = self.at; self.at += n; return Ok((h[0], start + 5, start + n)); }
            }
            self.r.drain(..self.at);
            self.at = 0;
            if idle && self.r.is_empty() {
                // Free the previous buffer before the idle read borrows one on incoming traffic.
                mote::rt::give_buf(std::mem::take(&mut self.r));
                if s.read_idle(&mut self.r, 0).await? == 0 { return Err(io::ErrorKind::UnexpectedEof.into()); }
            } else if s.read(&mut self.r, self.wait).await? == 0 { return Err(io::ErrorKind::UnexpectedEof.into()); }
        }
    }
}

/// The connection is closed on drop if a commit or rollback did not complete.
/// PostgreSQL rolls back the transaction when its connection closes.
pub struct Transaction<'a> { pg: &'a mut Pg }
impl Transaction<'_> {
    /// Commits. An error if a statement of the transaction had failed, so nothing was saved.
    pub async fn commit(self) -> Result<(), Error> {
        if self.pg.begin { return Ok(()); }
        let (_, committed) = self.pg.command("COMMIT").await?;
        if !committed { return Err(bad("PostgreSQL rolled back the failed transaction").into()); }
        Ok(())
    }
    pub async fn rollback(self) -> Result<(), Error> {
        if self.pg.begin { return Ok(()); }
        self.pg.batch("ROLLBACK").await.map(|_| ())
    }
}
impl std::ops::Deref for Transaction<'_> { type Target = Pg; fn deref(&self) -> &Pg { self.pg } }
impl std::ops::DerefMut for Transaction<'_> { fn deref_mut(&mut self) -> &mut Pg { self.pg } }
impl Drop for Transaction<'_> { fn drop(&mut self) {
        // Nothing was sent yet, so there is nothing to undo.
        if std::mem::take(&mut self.pg.begin) { self.pg.state = State::Idle; }
        if self.pg.state != State::Idle { self.pg.close(); }
    }
}

/// A transaction that owns its pooled connection and stays on the loop that opened it.
/// On drop it follows the same rules as [Transaction].
pub struct OwnedTransaction { pg: Conn }
impl OwnedTransaction {
    fn borrowed(&mut self) -> Transaction<'_> { Transaction { pg: &mut self.pg } }
    /// Commits as in [Transaction::commit] and releases the connection.
    pub async fn commit(mut self) -> Result<(), Error> { self.borrowed().commit().await }
    /// Commits with the last statements as in [Transaction::commit_with].
    pub async fn commit_with(mut self, build: impl FnOnce(&mut Pipe<'_>) -> Result<(), Error>) -> Result<(), Error> {
        self.borrowed().commit_with(build).await
    }
    /// Rolls back as in [Transaction::rollback] and releases the connection.
    pub async fn rollback(mut self) -> Result<(), Error> { self.borrowed().rollback().await }
}
impl std::ops::Deref for OwnedTransaction { type Target = Pg; fn deref(&self) -> &Pg { &self.pg } }
impl std::ops::DerefMut for OwnedTransaction { fn deref_mut(&mut self) -> &mut Pg { &mut self.pg } }
impl Drop for OwnedTransaction { fn drop(&mut self) { drop(self.borrowed()) } }

fn db_err(bytes: &[u8]) -> Error {
    let mut fields = types::Read(bytes);
    let (mut code, mut msg, mut constraint, mut hint, mut position) = (*b"XX000", "", None, None, None);
    while let Ok([kind]) = fields.take::<1>() {
        if kind == 0 { break; }
        let Ok(value) = fields.cstr() else { break; };
        match kind {
            b'C' if value.len() == 5 && value.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()) => code.copy_from_slice(value.as_bytes()),
            b'M' => msg = value,
            b'n' => constraint = Some(value.into()),
            b'H' => hint = Some(value.into()),
            b'P' => position = value.parse().ok(),
            _ => {}
        }
    }
    Error::Db { code, msg: msg.into(), constraint, hint, position }
}

#[cfg(test)]
use mote::rt;
#[cfg(test)]
#[path = "../../mote/src/fuzz.rs"]
mod fuzz;
#[cfg(test)]
mod hostile;

mod pipe;
mod pool;
pub use pipe::Pipe;
pub use pool::{Conn, Idle, configure, get, keep_open, loops, set_idle};
