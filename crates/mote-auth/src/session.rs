//! Sessions in PostgreSQL. The cookie holds a random token; the database only ever sees its hash.
use crate::{cookie, encode, set_cookie};
use mote_pg::{self as pg, Param, sha256};

/// The table and its indexes: a migration for the app's history, whether or not every build signs people in.
/// `migrate` checksums what it applied, so this file never changes; a later change will be a second one.
pub const SCHEMA: &str = include_str!("../sessions.sql");

static START: &str = "WITH gone AS (DELETE FROM mote_sessions WHERE expires_at <= now() OR token_hash = $4::bytea)
INSERT INTO mote_sessions (token_hash, subject, expires_at) VALUES ($1::bytea, $2, now() + make_interval(secs => $3::float8))";
// The write happens only in the second half of the idle window, so most requests are a pure read.
static USER: &str = "WITH slid AS (UPDATE mote_sessions SET expires_at = least(now() + make_interval(secs => $2::float8), created_at + make_interval(secs => $3::float8))
  WHERE token_hash = $1::bytea AND expires_at > now() AND expires_at < now() + make_interval(secs => $2::float8 / 2))
SELECT subject FROM mote_sessions WHERE token_hash = $1::bytea AND expires_at > now() AND created_at > now() - make_interval(secs => $3::float8)";
static END: &str = "DELETE FROM mote_sessions WHERE token_hash = $1::bytea";
static END_ALL: &str = "DELETE FROM mote_sessions WHERE subject = $1 RETURNING 1";

const COOKIE: &str = "__Host-session";

/// The stored form of the token the request carries, if it looks like one of ours.
fn presented(cookies: Option<&str>) -> Option<[u8; 32]> {
    cookie(cookies, COOKIE).filter(|t| t.len() == 43 && encode::base64url_decode(t).is_some()).map(|t| sha256(t.as_bytes()))
}

/// Lifetimes in seconds. `idle` slides with use; `max` is counted from sign-in and never moves.
#[derive(Clone, Copy)]
pub struct Sessions { pub idle: u32, pub max: u32 }
impl Sessions {
    /// Two weeks without use, ninety days in all.
    pub const DEFAULT: Sessions = Sessions { idle: 14 * 86400, max: 90 * 86400 };

    /// A new session for `subject`, returned as the `Set-Cookie` value. A session the request already
    /// carried ends, so a token planted before sign-in is worth nothing after it.
    pub async fn start(&self, cookies: Option<&str>, subject: &str) -> Result<String, pg::Error> {
        let token = encode::secret()?;
        let (new, old) = (sha256(token.as_bytes()), presented(cookies));
        let old = old.as_ref().map_or(Param::Null, |k| Param::Bytea(k));
        pg::get().await?.query(START, &[Param::Bytea(&new), Param::Text(subject), Param::Int8(self.idle.min(self.max).into()), old], |_| {}).await?;
        Ok(set_cookie(COOKIE, &token, self.max))
    }
    /// The signed-in subject of a request's `Cookie` header, extending the session.
    pub async fn user(&self, cookies: Option<&str>) -> Result<Option<String>, pg::Error> {
        let Some(k) = presented(cookies) else { return Ok(None) };
        let mut subject = None;
        pg::get().await?.query(USER, &[Param::Bytea(&k), Param::Int8(self.idle.into()), Param::Int8(self.max.into())], |mut r| subject = r.text().ok().flatten().map(str::to_owned)).await?;
        Ok(subject)
    }
    /// Signs out: revokes the session and returns the `Set-Cookie` value that removes the cookie.
    pub async fn end(&self, cookies: Option<&str>) -> Result<String, pg::Error> {
        if let Some(k) = presented(cookies) { pg::get().await?.query(END, &[Param::Bytea(&k)], |_| {}).await?; }
        Ok(set_cookie(COOKIE, "", 0))
    }
    /// Revokes every session of one subject, and says how many there were.
    pub async fn end_all(&self, subject: &str) -> Result<u32, pg::Error> {
        pg::get().await?.query(END_ALL, &[Param::Text(subject)], |_| {}).await
    }
}
