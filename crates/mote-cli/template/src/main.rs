#![forbid(unsafe_code)]
mod db;
mod items;
mod ui;

use mote::{
    conf,
    http::{self, Body, Ctx, Reply, Req},
    log::{self, F},
    rt::{self, Topic},
};
use mote_pg as pg;
use std::{process::ExitCode, rc::Rc};

/// Writes announce themselves here, so that every copy of the app on this database hears of them.
pub const CHANGES: &str = "changes";

// What this copy hears, for the pages connected to it.
thread_local!(static HEARD: Rc<Topic> = Rc::default());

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

async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply {
    // Browsers send Origin with anything that writes: only this app's own pages may.
    let foreign = |o: &str| o.split_once("://").map(|o| o.1) != r.header("host");
    if !matches!(r.method, "GET" | "HEAD") && r.header("origin").is_some_and(foreign) {
        return error(403, r#"{"error":"origin"}"#);
    }
    if let Some(id) = r.path.strip_prefix("/api/items/") {
        return items::one(id, r, c).await;
    }
    match (r.method, r.path) {
        ("GET", "/healthz") => Reply { status: 200, ctype: "text/plain", extra: "", body: Body::Static(b"ok") },
        ("GET", "/api/items") => items::list(c).await,
        ("POST", "/api/items") => items::create(r, c).await,
        ("GET", "/api/events") => events(c),
        #[cfg(feature = "count")]
        ("GET", "/debug/allocs") => {
            mote::json::num(&mut c.out, mote::count::allocations() as i64, 1);
            json(200)
        }
        (_, path) if path == "/api" || path.starts_with("/api/") => not_found(),
        ("GET" | "HEAD", _) => ui::serve(r),
        _ => not_found(),
    }
}

/// Live updates: one server-sent event after each change.
fn events(c: &Ctx) -> Reply {
    let (out, topic) = (c.stream(), HEARD.with(Rc::clone));
    let mut seen = topic.seq();
    let body = Body::Stream(Box::pin(async move {
        out.send(b": ready\n\n").await?;
        // Also sent after the database connection was lost and found: notifications may have been missed.
        while topic.next(&mut seen, &out).await.is_some() {
            out.send(b"data: changed\n\n").await?;
        }
        Ok(())
    }));
    Reply { status: 200, ctype: "text/event-stream", extra: "", body }
}

/// Read once from APP_* variables.
struct Settings {
    database: conf::Secret,
    listen: &'static str,
    db_max: usize,
}

async fn serve(settings: &Settings) -> Result<(), pg::Error> {
    let schema = pg::migrate(&mut *pg::get().await?, db::MIGRATIONS).await?;
    let listener = pg::Listener::connect(settings.database.expose(), CHANGES).await?;
    rt::spawn(listener.run(HEARD.with(Rc::clone)));
    log::event("info", "ready", &[("listen", F::S(settings.listen)), ("schema", F::N(schema))]);
    Ok(http::serve(settings.listen, &route).await?)
}

fn main() -> ExitCode {
    let settings = conf::load("APP_", |env| Settings {
        database: env.secret("DATABASE_URL"),
        listen: env.text_or("LISTEN", "127.0.0.1:8080"),
        db_max: env.parse_or("DB_MAX", 2),
    });
    let settings = match settings {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    pg::configure(settings.database.expose(), settings.db_max);
    let run = rt::run(async move {
        if let Err(e) = serve(&settings).await {
            log::event("error", "fatal", &[("error", F::S(&e.to_string()))]);
            std::process::exit(1);
        }
    });
    match run {
        Ok(()) => {
            log::event("info", "stopped", &[]);
            ExitCode::SUCCESS
        }
        Err(e) => {
            log::event("error", "fatal", &[("error", F::S(&e.to_string()))]);
            ExitCode::FAILURE
        }
    }
}
