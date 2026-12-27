//! Several statements in one round trip.
use crate::{BEGIN, Error, Param, Pg, Row, SYNC, Sent, State, Transaction, bad};
use std::io;

/// Both ends would wait for each other if neither read while it writes. This much fits the socket's buffers.
const BYTES: usize = 16 << 10;
const STATEMENTS: usize = 32;

/// Statements that are sent together. See [`Pg::pipe`].
pub struct Pipe<'a> {
    pg: &'a mut Pg, was: State, /** Prepared statements before this. */ before: usize,
    /// How each was sent.
    sent: Vec<Sent>,
    /// A statement was refused, so the rest must not run.
    spoilt: bool,
    /// Sending has begun, and the exchange decides what becomes of the connection.
    gone: bool,
    /// A pending BEGIN, handed back if an unsent pipe is dropped.
    begin: bool,
}

impl Pg {
    /// Collects statements that do not depend on each other's results, to send them in one round trip. They run in
    /// order. After one that fails the others are skipped, and outside a transaction nothing of the group stays.
    pub fn pipe(&mut self) -> Result<Pipe<'_>, Error> {
        self.ready()?;
        // Until it is sent or dropped, so that a forgotten one leaves an unusable connection and no half message.
        let was = std::mem::replace(&mut self.state, State::Busy);
        let begin = std::mem::take(&mut self.begin);
        if begin { self.w.extend_from_slice(BEGIN); }
        Ok(Pipe { was, begin, before: self.stmts.len(), sent: Vec::new(), spoilt: false, gone: false, pg: self })
    }
}

impl Pipe<'_> {
    /// Adds a statement, without sending anything yet. At most 32, of 16 KB together. After an error `run` fails too.
    pub fn query(&mut self, sql: &'static str, params: &[Param<'_>]) -> Result<(), Error> {
        let added = if self.sent.len() == STATEMENTS { Err(bad("more than 32 statements in one pipe")) } else { self.pg.put(sql, params) };
        match added {
            Ok(sent) if self.pg.w.len() <= BYTES => { self.sent.push(sent); Ok(()) }
            Ok(_) => { self.spoilt = true; Err(io::Error::new(io::ErrorKind::InvalidInput, "more than 16 KB in one pipe").into()) }
            Err(e) => { self.spoilt = true; Err(e.into()) }
        }
    }
    /// Sends them. The callback gets the number of the statement, from 0, with each of its rows. An error is that of
    /// the first statement that failed; rows of those before it have been seen, but outside a transaction undone.
    pub async fn run(self, f: impl FnMut(usize, Row<'_>)) -> Result<(), Error> { self.send(f).await.map(|_| ()) }

    /// The bool says whether the last command was a COMMIT that committed.
    async fn send(mut self, mut f: impl FnMut(usize, Row<'_>)) -> Result<bool, Error> {
        if self.spoilt { return Err(bad("a statement of this pipe was refused").into()); }
        if self.sent.is_empty() { return Ok(false); }
        self.gone = true;
        let (sent, before) = (std::mem::take(&mut self.sent), self.before);
        let pg = &mut *self.pg;
        pg.w.extend_from_slice(SYNC);
        let begin = self.begin;
        let (mut done, mut parsed, mut discard, mut committed) = (0, 0, false, false);
        // The server may keep every answer until the last statement is done, and each may take its 4 seconds.
        let wait = pg.wait;
        if wait > 0 { pg.wait = wait + 4 * (sent.len() as u32 - 1); }
        let mut result = pg.exchange(&mut |kind, bytes| {
            match kind {
                b'D' => f(done - usize::from(begin), Row::new(bytes)?),
                b'1' => parsed += 1,
                b'C' | b'I' => {
                    done += 1;
                    committed = bytes == b"COMMIT\0";
                    discard |= matches!(bytes, b"DISCARD ALL\0" | b"DEALLOCATE\0" | b"DEALLOCATE ALL\0");
                }
                _ => {}
            }
            Ok(())
        }).await;
        pg.wait = wait;
        // What the server has parsed is prepared, whatever became of the group.
        let named = sent.iter().filter(|s| **s != Sent::Known).take(parsed - usize::from(begin).min(parsed)).filter(|s| **s == Sent::Named).count();
        pg.stmts.truncate(before + named);
        if begin { result = pg.begun(result); }
        if discard || result.as_ref().is_err_and(|e| matches!(e.sqlstate(), Some("26000" | "0A000"))) { pg.disable_cache(); }
        result.map(|()| committed)
    }
}
impl Drop for Pipe<'_> {
    fn drop(&mut self) {
        if self.gone { return }
        self.pg.w.clear();
        self.pg.stmts.truncate(self.before);
        self.pg.state = self.was;
        self.pg.begin = self.begin;
    }
}

impl Transaction<'_> {
    /// Commits with last statements, in one round trip: `tx.commit_with(|p| { p.query(..)?; Ok(()) })`. If one of
    /// them fails nothing is saved. Their rows are not seen, so whatever the app has to check, such as whether
    /// a claim found its row, belongs in a query before this: a statement that changes no row is not an error.
    pub async fn commit_with(self, build: impl FnOnce(&mut Pipe<'_>) -> Result<(), Error>) -> Result<(), Error> {
        let mut pipe = self.pg.pipe()?;
        build(&mut pipe)?;
        if pipe.sent.is_empty() && !pipe.spoilt { drop(pipe); return self.commit().await; }
        pipe.query("COMMIT", &[])?;
        if !pipe.send(|_, _| {}).await? { return Err(bad("PostgreSQL rolled back the failed transaction").into()); }
        Ok(())
    }
}
