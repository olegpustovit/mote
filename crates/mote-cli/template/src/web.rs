//! What every resource shares: replies, keyset paging and writes that announce themselves.
use crate::CHANGES;
use mote::{
    http::{Body, Reply},
    json as j,
    log::{self, F},
};
use mote_pg as pg;

pub fn json(status: u16) -> Reply {
    Reply { status, ctype: "application/json", extra: "", body: Body::Out }
}

pub fn error(status: u16, body: &'static str) -> Reply {
    Reply { status, ctype: "application/json", extra: "", body: Body::Static(body.as_bytes()) }
}

pub fn not_found() -> Reply {
    error(404, r#"{"error":"not_found"}"#)
}

/// The one place a failed request is logged.
pub fn internal(e: pg::Error) -> Reply {
    log::event("error", "request failed", &[("error", F::S(&e.to_string()))]);
    error(500, r#"{"error":"internal"}"#)
}

/// `{"items":[…],"next":…}`, newest first. `?limit=20&cursor=41` asks for what is below id 41.
pub struct Page<'a> {
    pub limit: i64,
    pub below: i64,
    out: &'a mut Vec<u8>,
    sent: i64,
    next: Option<i64>,
    last: i64,
}

impl<'a> Page<'a> {
    pub fn open(query: &str, out: &'a mut Vec<u8>) -> Option<Self> {
        let (mut limit, mut below) = (20, i64::MAX);
        for pair in query.split('&') {
            match pair.split_once('=') {
                Some(("limit", n)) => limit = n.parse().ok().filter(|n| (1..=100).contains(n))?,
                Some(("cursor", n)) => below = n.parse().ok()?,
                _ => {}
            }
        }
        out.extend_from_slice(b"{\"items\":[");
        Some(Self { limit, below, out, sent: 0, next: None, last: 0 })
    }

    /// Takes the rows of a query for `limit + 1` of them: the extra one only says that more follow.
    pub fn row(&mut self, id: i64, write: impl FnOnce(&mut Vec<u8>)) {
        if self.sent == self.limit {
            self.next = Some(self.last);
            return;
        }
        if self.sent > 0 {
            self.out.push(b',');
        }
        write(self.out);
        (self.sent, self.last) = (self.sent + 1, id);
    }

    pub fn close(self) {
        self.out.extend_from_slice(b"],\"next\":");
        match self.next {
            Some(id) => j::num(self.out, id, 1),
            None => self.out.extend_from_slice(b"null"),
        }
        self.out.push(b'}');
    }
}

/// Commits a write and announces it in the same transaction, or rolls it back and keeps the connection.
pub async fn finish(mut tx: pg::Transaction<'_>, done: Result<u32, pg::Error>) -> Result<u32, pg::Error> {
    match done {
        Ok(rows) => {
            if rows > 0 {
                tx.notify(CHANGES, "").await?;
            }
            tx.commit().await?;
            Ok(rows)
        }
        Err(e) => {
            tx.rollback().await?;
            Err(e)
        }
    }
}
