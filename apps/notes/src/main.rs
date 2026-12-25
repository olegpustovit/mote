mod ai;
mod mcp;
mod note;
#[cfg(feature = "signin")]
mod signin;
use mote::{http::{self, Body, Ctx, Reply, Req}, log::{self, F}, rt::{self, Topic}};
use mote_pg as pg;
use std::{cell::Cell, rc::Rc};

static INDEX: &[u8] = include_bytes!("../dist/index.html");
static APP_JS: &[u8] = include_bytes!("../dist/assets/app-1a2b3c4d.js.br");
thread_local!(pub static CHANGES: Rc<Topic> = Rc::default());

pub fn json(status: u16) -> Reply { Reply { status, ctype: "application/json", extra: "", body: Body::Out } }
pub fn fail(status: u16, body: &'static str) -> Reply { Reply { status, ctype: "application/json", extra: "", body: Body::Static(body.as_bytes()) } }
/// Final boundary: the only place a request failure is logged.
pub fn internal(e: &dyn std::fmt::Display) -> Reply { log::event("error", "request failed", &[("error", F::S(&e.to_string()))]); fail(500, r#"{"error":"internal"}"#) }

async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply {
    #[cfg(feature = "signin")]
    if let Some(reply) = signin::route(r, c).await { return reply }
    match (r.method, r.path) {
        ("GET", "/healthz") => Reply { status: 200, ctype: "text/plain", extra: "", body: Body::Static(b"ok") },
        ("GET", "/api/notes") => note::list(c).await,
        ("POST", "/api/notes") => note::create(r, c).await,
        ("GET", "/api/events") => events(c),
        ("POST", "/api/ask") => ai::ask(r, c).await,
        #[cfg(feature = "count")]
        ("GET", "/debug/allocs") => { mote::json::num(&mut c.out, mote::count::allocations() as i64, 1); json(200) }
        ("GET", "/assets/app-1a2b3c4d.js") => Reply { status: 200, ctype: "text/javascript", extra: "content-encoding: br\r\ncache-control: public, max-age=31536000, immutable\r\n", body: Body::Static(APP_JS) },
        ("GET", p) if p.starts_with("/api/notes/") => note::get(&p[11..], c).await,
        (_, p) if p == "/mcp" || mcp::SERVER.metadata_path() == Some(p) => mcp::SERVER.handle(r, c).await,
        ("GET", p) if p.starts_with("/.well-known/") => fail(404, r#"{"error":"not_found"}"#),
        ("GET" | "HEAD", p) if !p.starts_with("/api/") && !p.starts_with("/assets/") => Reply { status: 200, ctype: "text/html; charset=utf-8", extra: "cache-control: no-cache\r\n", body: Body::Static(INDEX) },
        _ => fail(404, r#"{"error":"not_found"}"#),
    }
}

/// Live updates: one server-sent event per change.
fn events(c: &Ctx) -> Reply {
    let (out, topic) = (c.stream(), CHANGES.with(Rc::clone));
    Reply { status: 200, ctype: "text/event-stream", extra: "", body: Body::Stream(Box::pin(async move {
        let mut seen = topic.seq();
        out.send(b": ready\n\n").await?;
        while let Some(m) = topic.next(&mut seen, &out).await { out.send(&m).await? }
        Ok(())
    })) }
}

fn main() -> std::process::ExitCode {
    let env = |k: &str| std::env::var(k).ok();
    let Some(db) = env("APP_DATABASE_URL") else { eprintln!("configuration: APP_DATABASE_URL is required"); return 2.into() };
    let listen = env("APP_LISTEN").unwrap_or_else(|| "127.0.0.1:8080".into());
    pg::configure(db.leak(), env("APP_DB_MAX").and_then(|v| v.parse().ok()).unwrap_or(2));
    // Wrong MCP or sign-in configuration stops here, not on the first request.
    std::sync::LazyLock::force(&mcp::SERVER);
    #[cfg(feature = "signin")]
    signin::configure();
    let failed = Rc::new(Cell::new(false));
    let r = rt::run(start(listen, failed.clone()));
    if r.is_err() || failed.get() { 1.into() } else { log::event("info", "stopped", &[]); 0.into() }
}

async fn start(listen: String, failed: Rc<Cell<bool>>) {
    let schema = async {
        let mut p = pg::get().await?;
        // Keep the sessions migration in every build so that switching features preserves schema history.
        pg::migrate(&mut p, &[(1, include_str!("../migrations/0001_init.sql")), (2, include_str!("../../../crates/mote-auth/sessions.sql"))]).await
    }.await;
    match schema {
        // The startup future can release its storage as soon as the server has its own task.
        Ok(v) => rt::spawn(async move {
            log::event("info", "ready", &[("listen", F::S(&listen)), ("schema", F::N(v))]);
            if let Err(e) = http::serve(&listen, &route).await { startup_failed(&e, &failed) }
        }),
        Err(e) => startup_failed(&e, &failed),
    }
}

fn startup_failed(e: &dyn std::fmt::Display, failed: &Cell<bool>) {
    log::event("error", "fatal", &[("error", F::S(&e.to_string()))]);
    failed.set(true);
    // SAFETY: libc_kill raises SIGTERM, which the runtime reads from signalfd.
    unsafe { libc_kill() }
}
unsafe extern "C" { safe fn raise(sig: i32) -> i32; }
unsafe fn libc_kill() { raise(15); }
