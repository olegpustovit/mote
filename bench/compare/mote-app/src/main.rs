#[path = "../../common.rs"]
mod common;

use common::*;
use mote::{
    http::{self, Body, Ctx, Reply, Req},
    json, rt,
};
#[cfg(feature = "loops")]
use mote::http::serve_loops as serve_listener;
#[cfg(not(feature = "loops"))]
use mote::http::serve_on as serve_listener;
use mote_pg::{self as pg, Param, Row};
use std::net::TcpListener;

fn fixed(status: u16, ctype: &'static str, extra: &'static str, bytes: &'static [u8]) -> Reply {
    Reply {
        status,
        ctype,
        extra,
        body: Body::Static(bytes),
    }
}

fn error(status: u16, message: &'static str) -> Reply {
    fixed(status, "application/json", "", message.as_bytes())
}

fn data(status: u16) -> Reply {
    Reply {
        status,
        ctype: "application/json",
        extra: "",
        body: Body::Out,
    }
}

fn note(out: &mut Vec<u8>, mut row: Row<'_>) {
    out.extend_from_slice(br#"{"id":"#);
    json::str(out, row.col().unwrap());
    out.extend_from_slice(br#","title":"#);
    json::str(out, row.col().unwrap());
    out.extend_from_slice(br#","body":"#);
    json::str(out, row.col().unwrap());
    out.extend_from_slice(br#","createdAt":"#);
    json::timestamp(out, row.col().unwrap());
    out.push(b'}');
}

async fn database(req: &Req<'_>, out: &mut Vec<u8>) -> Result<Reply, pg::Error> {
    match (req.method, req.path) {
        ("GET" | "HEAD", "/api/notes") => {
            let mut db = pg::get().await?;
            out.push(b'[');
            let start = out.len();
            db.query(LIST, &[], |row| {
                if out.len() > start {
                    out.push(b',');
                }
                note(out, row);
            })
            .await?;
            out.push(b']');
            Ok(data(200))
        }
        ("POST", "/api/notes") => {
            let (mut title, mut body) = (None, None);
            let valid = json::object(req.body, |key, value| match (key, value) {
                ("title", json::Val::Str(s)) if title.is_none() => {
                    title = Some(s);
                    true
                }
                ("body", json::Val::Str(s)) if body.is_none() => {
                    body = Some(s);
                    true
                }
                _ => false,
            });
            let (Some(()), Some(title), Some(body)) = (valid, title, body) else {
                return Ok(error(400, INVALID_JSON));
            };
            if title.trim().is_empty() {
                return Ok(error(400, INVALID_NOTE));
            }
            pg::get()
                .await?
                .query(CREATE, &[Param::Text(&title), Param::Text(&body)], |row| {
                    note(out, row)
                })
                .await?;
            publish();
            Ok(data(201))
        }
        _ => {
            let id = &req.path[11..];
            let rows = pg::get()
                .await?
                .query(GET, &[Param::Text(id)], |row| note(out, row))
                .await?;
            Ok(if rows == 0 {
                error(404, NOTE_NOT_FOUND)
            } else {
                data(200)
            })
        }
    }
}

async fn route(req: &Req<'_>, ctx: &mut Ctx) -> Reply {
    let method = if req.method == "HEAD" {
        "GET"
    } else {
        req.method
    };
    match (method, req.path) {
        ("GET", "/healthz") => fixed(200, "text/plain", "", b"ok"),
        ("GET", "/") => fixed(
            200,
            "text/html; charset=utf-8",
            "cache-control: no-cache\r\n",
            INDEX,
        ),
        ("GET", "/assets/app.js" | "/assets/app-1a2b3c4d.js") => {
            debug_assert_eq!(IMMUTABLE, "public, max-age=31536000, immutable");
            if brotli(req.header("accept-encoding").unwrap_or("")) {
                fixed(
                    200,
                    "text/javascript",
                    "cache-control: public, max-age=31536000, immutable\r\nvary: accept-encoding\r\ncontent-encoding: br\r\n",
                    JS_BR,
                )
            } else {
                fixed(
                    200,
                    "text/javascript",
                    "cache-control: public, max-age=31536000, immutable\r\nvary: accept-encoding\r\n",
                    JS,
                )
            }
        }
        ("GET", "/api/events") => {
            let out = ctx.stream();
            Reply {
                status: 200,
                ctype: "text/event-stream",
                extra: "",
                body: Body::Stream(Box::pin(async move {
                    let subscriber = Subscriber::new();
                    out.send(READY.as_bytes()).await?;
                    while let Some(event) = subscriber.next(rt::draining).await {
                        out.send(event.as_bytes()).await?;
                    }
                    Ok(())
                })),
            }
        }
        ("GET", "/api/slow" | "/api/slow-blocking") => {
            let value = if req.path == "/api/slow" {
                Ok(slow())
            } else {
                rt::blocking(slow).await
            };
            match value {
                Ok(value) => {
                    ctx.out.extend_from_slice(&value);
                    Reply {
                        status: 200,
                        ctype: "application/octet-stream",
                        extra: "",
                        body: Body::Out,
                    }
                }
                Err(_) => error(500, INTERNAL),
            }
        }
        ("GET" | "POST", "/api/notes") => database(req, &mut ctx.out)
            .await
            .unwrap_or_else(|_| error(500, INTERNAL)),
        ("GET", path)
            if path
                .strip_prefix("/api/notes/")
                .is_some_and(|id| !id.is_empty() && !id.contains('/')) =>
        {
            database(req, &mut ctx.out)
                .await
                .unwrap_or_else(|_| error(500, INTERNAL))
        }
        _ => error(404, NOT_FOUND),
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let config = Config::from_env()?;
    #[cfg(feature = "loops")]
    pg::loops(config.threads);
    #[cfg(not(feature = "loops"))]
    if config.threads != 1 {
        return Err("APP_THREADS>1 requires the loops feature and the shared PostgreSQL pool".into());
    }
    pg::configure(config.database.leak(), config.pool as usize);
    let listener = TcpListener::bind(config.listen)?;
    rt::run(async move {
        let result = async {
            pg::get().await?.batch(SCHEMA).await?;
            let limits = http::Limits {
                body_bytes: BODY_LIMIT,
                request_time: REQUEST_TIME,
            };
            serve_listener(listener, limits, &route).await?;
            Ok::<(), pg::Error>(())
        }
        .await;
        if let Err(err) = result {
            eprintln!("{err}");
            std::process::exit(1);
        }
    })?;
    Ok(())
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{err}");
            std::process::ExitCode::FAILURE
        }
    }
}
