//! Sessions in PostgreSQL. The cookie holds a random token; the database only ever sees its hash.
use crate::{cookie, encode, set_cookie, sha256::sha256};
use mote_pg as pg;

/// Add this to the app's migrations.
pub const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS mote_sessions (
  token_hash bytea PRIMARY KEY, subject text NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(), expires_at timestamptz NOT NULL);
CREATE INDEX IF NOT EXISTS mote_sessions_subject ON mote_sessions (subject);
CREATE INDEX IF NOT EXISTS mote_sessions_expires ON mote_sessions (expires_at)";

static START: &str = "WITH gone AS (DELETE FROM mote_sessions WHERE expires_at <= now() OR token_hash = $4::bytea)
INSERT INTO mote_sessions (token_hash, subject, expires_at) VALUES ($1::bytea, $2, now() + make_interval(secs => $3::float8))";
// The write happens only in the second half of the idle window, so most requests are a pure read.
static USER: &str = "WITH slid AS (UPDATE mote_sessions SET expires_at = least(now() + make_interval(secs => $2::float8), created_at + make_interval(secs => $3::float8))
  WHERE token_hash = $1::bytea AND expires_at > now() AND expires_at < now() + make_interval(secs => $2::float8 / 2))
SELECT subject FROM mote_sessions WHERE token_hash = $1::bytea AND expires_at > now() AND created_at > now() - make_interval(secs => $3::float8)";
static END: &str = "DELETE FROM mote_sessions WHERE token_hash = $1::bytea";
static END_ALL: &str = "DELETE FROM mote_sessions WHERE subject = $1 RETURNING 1";

const COOKIE: &str = "__Host-session";

/// The stored form of a token, as bytea input.
fn key(token: &str) -> String {
    let mut k = String::from("\\x");
    for b in sha256(token.as_bytes()) { k.push_str(&format!("{b:02x}")) }
    k
}
/// The key of the token the request carries, if it looks like one of ours.
fn presented(cookies: Option<&str>) -> Option<String> {
    cookie(cookies, COOKIE).filter(|t| t.len() == 43 && encode::base64url_decode(t).is_some()).map(key)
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
        let (new, old, idle) = (key(&token), presented(cookies), self.idle.min(self.max).to_string());
        pg::get().await?.query(START, &[Some(new.as_bytes()), Some(subject.as_bytes()), Some(idle.as_bytes()), old.as_ref().map(|s| s.as_bytes())], |_| {}).await?;
        Ok(set_cookie(COOKIE, &token, self.max))
    }
    /// The signed-in subject of a request's `Cookie` header, extending the session.
    pub async fn user(&self, cookies: Option<&str>) -> Result<Option<String>, pg::Error> {
        let Some(k) = presented(cookies) else { return Ok(None) };
        let (idle, max) = (self.idle.to_string(), self.max.to_string());
        let mut subject = None;
        pg::get().await?.query(USER, &[Some(k.as_bytes()), Some(idle.as_bytes()), Some(max.as_bytes())], |mut r| subject = r.col().and_then(|v| String::from_utf8(v.to_vec()).ok())).await?;
        Ok(subject)
    }
    /// Signs out: revokes the session and returns the `Set-Cookie` value that removes the cookie.
    pub async fn end(&self, cookies: Option<&str>) -> Result<String, pg::Error> {
        if let Some(k) = presented(cookies) { pg::get().await?.query(END, &[Some(k.as_bytes())], |_| {}).await?; }
        Ok(set_cookie(COOKIE, "", 0))
    }
    /// Revokes every session of one subject, and says how many there were.
    pub async fn end_all(&self, subject: &str) -> Result<u32, pg::Error> {
        pg::get().await?.query(END_ALL, &[Some(subject.as_bytes())], |_| {}).await
    }
}
