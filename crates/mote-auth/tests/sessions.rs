//! Sessions against the local PostgreSQL (podman `leanlab-pg`); `MOTE_DB` picks the database.
mod common;
use mote_auth::{SCHEMA, Sessions};
use mote_pg as pg;

/// Seconds left, as the database counts them.
async fn left(subject: &str) -> i64 {
    let mut n = -1;
    pg::get().await.unwrap().query("SELECT extract(epoch FROM max(expires_at) - now())::int8 FROM mote_sessions WHERE subject = $1", &[Some(subject.as_bytes())], |mut r| n = r.col().map_or(-1, |v| i64::from_be_bytes(v.try_into().unwrap()))).await.unwrap();
    n
}
async fn age(sql: &'static str, subject: &str) { pg::get().await.unwrap().query(sql, &[Some(subject.as_bytes())], |_| {}).await.unwrap(); }
/// What a browser sends back after this `Set-Cookie`.
fn sent(set_cookie: &str) -> &str { set_cookie.split(';').next().unwrap() }

#[test]
fn sessions_slide_expire_and_can_be_revoked() {
    let db = std::env::var("MOTE_DB").unwrap_or_else(|_| "lab".into());
    common::run(async move {
        // Inside the runtime: configured before it, the pool's thread-local outlives the runtime's and
        // dropping an idle connection at thread exit aborts.
        pg::configure(format!("postgres://postgres:lab@127.0.0.1:55432/{db}").leak(), 1);
        pg::get().await.unwrap().batch(SCHEMA).await.unwrap();
        let s = Sessions { idle: 1000, max: 5000 };
        let me = format!("test-{}", std::process::id());
        let me = me.as_str();
        s.end_all(me).await.unwrap();

        let set = s.start(None, me).await.unwrap();
        assert!(set.starts_with("__Host-session=") && set.ends_with("; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=5000"), "{set}");
        let first = sent(&set).to_owned();
        let token = first.split_once('=').unwrap().1;
        assert_eq!(token.len(), 43);
        assert_eq!(s.user(Some(&first)).await.unwrap().as_deref(), Some(me));

        // Only the SHA-256 is stored, checked with the database's own implementation.
        let mut hashed = 0;
        pg::get().await.unwrap().query("SELECT 1 FROM mote_sessions WHERE subject = $1 AND token_hash = sha256(convert_to($2, 'UTF8'))", &[Some(me.as_bytes()), Some(token.as_bytes())], |_| hashed += 1).await.unwrap();
        assert_eq!(hashed, 1);

        for wrong in [None, Some(""), Some("__Host-session=short"), Some("session=x")] { assert!(s.user(wrong).await.unwrap().is_none()); }
        let forged = format!("__Host-session={}", "A".repeat(43));
        assert!(s.user(Some(&forged)).await.unwrap().is_none());

        // In the first half of the idle window nothing is written; in the second half it slides.
        age("UPDATE mote_sessions SET expires_at = now() + interval '900 seconds' WHERE subject = $1", me).await;
        s.user(Some(&first)).await.unwrap().unwrap();
        assert!((895..=900).contains(&left(me).await));
        age("UPDATE mote_sessions SET expires_at = now() + interval '100 seconds' WHERE subject = $1", me).await;
        s.user(Some(&first)).await.unwrap().unwrap();
        assert!((995..=1000).contains(&left(me).await));
        // ...but never past the absolute limit.
        age("UPDATE mote_sessions SET created_at = now() - interval '4800 seconds', expires_at = now() + interval '100 seconds' WHERE subject = $1", me).await;
        s.user(Some(&first)).await.unwrap().unwrap();
        assert!((195..=200).contains(&left(me).await));
        age("UPDATE mote_sessions SET created_at = now() - interval '5001 seconds' WHERE subject = $1", me).await;
        assert!(s.user(Some(&first)).await.unwrap().is_none());
        age("UPDATE mote_sessions SET created_at = now(), expires_at = now() - interval '1 second' WHERE subject = $1", me).await;
        assert!(s.user(Some(&first)).await.unwrap().is_none());
        assert!(left(me).await <= 0, "an expired session must not be revived");

        // Signing in again replaces the session the browser had.
        let a = sent(&s.start(None, me).await.unwrap()).to_owned();
        let b = sent(&s.start(Some(&a), me).await.unwrap()).to_owned();
        assert!(s.user(Some(&a)).await.unwrap().is_none() && s.user(Some(&b)).await.unwrap().is_some());
        let cleared = s.end(Some(&b)).await.unwrap();
        assert!(cleared.starts_with("__Host-session=;") && cleared.ends_with("Max-Age=0"), "{cleared}");
        assert!(s.user(Some(&b)).await.unwrap().is_none());

        let c = sent(&s.start(None, me).await.unwrap()).to_owned();
        let d = sent(&s.start(None, me).await.unwrap()).to_owned();
        assert_eq!(s.end_all(me).await.unwrap(), 2);
        assert!(s.user(Some(&c)).await.unwrap().is_none() && s.user(Some(&d)).await.unwrap().is_none());
    });
}
