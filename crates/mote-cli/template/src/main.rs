#![forbid(unsafe_code)]
mod db;
{{resource_before_ui}}mod ui;
{{resource_after_ui}}
use mote::{
    conf,
    http::{self, Body, Ctx, Reply, Req},
    log::{self, F},
    rt,
};
use mote_pg as pg;
use std::{
    net::{Ipv4Addr, TcpListener},
    process::ExitCode,
};

/// Writes announce themselves here, so that every copy of the app on this database hears of them.
pub const CHANGES: &str = "changes";

// Each loop listens while it has a viewer. PostgreSQL sends each notification to all listeners.
thread_local!(static FEED: pg::Feed = pg::Feed::new(CHANGES));

async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply {
    // Browsers send Origin with anything that writes: only this app's own pages may.
    let foreign = |o: &str| o.split_once("://").map(|o| o.1) != r.header("host");
    if !matches!(r.method, "GET" | "HEAD") && r.header("origin").is_some_and(foreign) {
        return error(403, r#"{"error":"origin"}"#);
    }
    match (r.method, r.path) {
        ("GET", "/healthz") => Reply { status: 200, ctype: "text/plain", extra: "", body: Body::Static(b"ok") },
        ("GET", "/api/events") => events(c),
        #[cfg(feature = "count")]
        ("GET", "/debug/allocs") => {
            mote::json::num(&mut c.out, mote::count::allocations() as i64, 1);
            Reply { status: 200, ctype: "application/json", extra: "", body: Body::Out }
        }
        (_, path) if path == "/api" || path.starts_with("/api/") => {{api_dispatch}},
        ("GET" | "HEAD", _) => ui::serve(r),
        _ => not_found(),
    }
}

/// Live updates: an invalidation can stand for several changes.
fn events(c: &Ctx) -> Reply {
    let (out, mut changes) = (c.stream(), FEED.with(pg::Feed::subscribe));
    let body = Body::Stream(Box::pin(async move {
        // The first comes as soon as the database is being listened to, so that the page reads again
        // whatever changed since it loaded, on subsequent hints, and after a lost connection.
        while changes.next().await.is_some() {
            out.send(b"data: changed\n\n").await?;
        }
        Ok(())
    }));
    Reply { status: 200, ctype: "text/event-stream", extra: "", body }
}

/// Read once from APP_* variables.
struct Settings {
    database: conf::Secret,
    listen: Option<&'static str>,
    port: u16,
    db_max: usize,
    db_idle: pg::Idle,
}

async fn serve(settings: &Settings) -> Result<(), pg::Error> {
    let schema = pg::migrate(&mut *pg::get().await?, db::MIGRATIONS).await?;
    // Bound before "ready" is said: with the port taken the app fails and promises nothing.
    let listener = match settings.listen {
        Some(address) => TcpListener::bind(address),
        None => TcpListener::bind((Ipv4Addr::LOCALHOST, settings.port)),
    }?;
    log::event("info", "ready", &[("listen", F::S(&listener.local_addr()?.to_string())), ("schema", F::N(schema))]);
    Ok(http::serve_on(listener, http::Limits::default(), &route).await?)
}

fn main() -> ExitCode {
    let settings = conf::load("APP_", |env| Settings {
        database: env.secret("DATABASE_URL"),
        listen: env.opt("LISTEN"),
        port: 8080,
        db_max: env.parse_or("DB_MAX", 2),
        // Seconds a quiet connection stays open; 0 or keep to keep them.
        db_idle: env.parse_or("DB_IDLE_SECS", pg::Idle::default()),
    })
    .and_then(|mut settings| {
        if settings.listen.is_none() {
            settings.port = conf::load("", |env| env.parse_or("PORT", 8080))?;
        }
        Ok(settings)
    });
    let settings = match settings {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    pg::configure(settings.database.expose(), settings.db_max);
    pg::set_idle(settings.db_idle);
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

fn error(status: u16, body: &'static str) -> Reply {
    Reply { status, ctype: "application/json", extra: "", body: Body::Static(body.as_bytes()) }
}

fn not_found() -> Reply {
    error(404, r#"{"error":"not_found"}"#)
}
