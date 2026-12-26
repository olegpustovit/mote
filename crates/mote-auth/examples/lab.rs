//! The server for bench/oauth.py: the OAuth routes, a sign-in that believes anything, and a protected route.
//! lab <address> <public url> <database url> <connections> [<header> <from end>], the last two to limit registrations per
//! address. For local tests only.
use mote::{http::{self, Body, Ctx, Reply, Req}, rt};
use mote_auth::{OAuth, Proxy, Sessions, oauth::{Config, SCHEMA}};
use mote_pg as pg;
use std::sync::OnceLock;

static APP: OnceLock<OAuth> = OnceLock::new();
const SESSIONS: Sessions = Sessions::DEFAULT;

fn text(status: u16, body: &'static [u8]) -> Reply { Reply { status, ctype: "text/plain", extra: "cache-control: no-store\r\n", body: Body::Static(body) } }

async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply {
    let oauth = APP.get().unwrap();
    if let Some(reply) = oauth.handle(r, c, async |r| SESSIONS.user(r.header("cookie")).await).await { return reply }
    match r.path {
        "/healthz" => text(200, b"ok"),
        // One query, as any page of the app would need.
        "/read" => match async { pg::get().await?.query("SELECT 1", &[], |_| {}).await }.await { Ok(_) => text(200, b"read"), Err(_) => text(503, b"no database") },
        "/login" => {
            let who = param(r.query, "as").unwrap_or("alice");
            let Ok(cookie) = SESSIONS.start(r.header("cookie"), who).await else { return text(503, b"no database") };
            c.header("set-cookie", &cookie);
            c.header("location", OAuth::login_return(r.query).as_deref().unwrap_or("/healthz"));
            text(303, b"")
        }
        "/me" => match r.header("authorization").and_then(|h| h.strip_prefix("Bearer ")) {
            Some(token) => match oauth.check(token).await {
                Ok(Some(who)) => { c.out.extend_from_slice(who.subject.as_bytes()); Reply { body: Body::Out, ..text(200, b"") } }
                Ok(None) => text(401, b""),
                Err(_) => text(503, b""),
            },
            None => text(401, b""),
        },
        _ => text(404, b""),
    }
}
fn param<'a>(query: &'a str, name: &str) -> Option<&'a str> { query.split('&').filter_map(|p| p.split_once('=')).find(|p| p.0 == name).map(|p| p.1) }

fn main() {
    let arg: Vec<String> = std::env::args().skip(1).collect();
    let config = Config { public_url: arg[1].clone(), resource_url: format!("{}/mcp", arg[1]), scope: "tools".into(), app_name: "Lab".into(), login_path: "/login".into(), consent_css: "main { margin: 2rem }".into() };
    let mut app = OAuth::new(config).unwrap();
    if let [.., header, from_end] = &arg[4..] { app = app.limit_registrations(Proxy { header: header.clone().leak(), from_end: from_end.parse().unwrap(), peers: &[] }) }
    assert!(APP.set(app).is_ok());
    pg::configure(arg[2].clone().leak(), arg[3].parse().unwrap());
    rt::run(async move {
        let run = async { pg::migrate(&mut *pg::get().await?, &[(1, mote_auth::SCHEMA), (2, SCHEMA)]).await };
        if let Err(e) = run.await { eprintln!("{e}"); std::process::exit(1) }
        if let Err(e) = http::serve(&arg[0], &route).await { eprintln!("{e}"); std::process::exit(1) }
    }).unwrap();
}
