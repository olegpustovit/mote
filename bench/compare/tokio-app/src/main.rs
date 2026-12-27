#[path = "../../common.rs"]
mod common;

use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::{Request, State},
    http::{StatusCode, Uri, header},
    middleware::{self, Next},
    response::Response,
    routing::get,
    serve::ListenerExt,
};
use common::*;
use futures_util::stream;
use http_body::Body as _;
use serde::{Deserialize, Serialize};
use sqlx::{
    PgPool, Row,
    postgres::{PgPoolOptions, PgRow},
};
use std::{
    borrow::Cow,
    cell::RefCell,
    io::{Cursor, Write},
    time::{Duration, Instant},
};
use time::{OffsetDateTime, macros::format_description};
use tokio::{
    net::TcpListener,
    signal::unix::{SignalKind, signal},
    sync::watch,
};

#[cfg(feature = "mimalloc")]
#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[derive(Clone)]
struct App {
    pool: PgPool,
    stopping: watch::Receiver<bool>,
}

fn fixed(status: StatusCode, content_type: &'static str, body: &'static [u8]) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(Bytes::from_static(body)))
        .unwrap()
}

fn error(status: StatusCode, message: &'static str) -> Response {
    fixed(status, "application/json", message.as_bytes())
}

fn internal() -> Response {
    error(StatusCode::INTERNAL_SERVER_ERROR, INTERNAL)
}

async fn missing() -> Response {
    error(StatusCode::NOT_FOUND, NOT_FOUND)
}

async fn health() -> Response {
    fixed(StatusCode::OK, "text/plain", b"ok")
}

async fn index() -> Response {
    let mut res = fixed(StatusCode::OK, "text/html; charset=utf-8", INDEX);
    res.headers_mut()
        .insert(header::CACHE_CONTROL, "no-cache".parse().unwrap());
    res
}

async fn script(req: Request) -> Response {
    let compressed = req
        .headers()
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(brotli);
    let mut res = fixed(
        StatusCode::OK,
        "text/javascript",
        if compressed { JS_BR } else { JS },
    );
    let headers = res.headers_mut();
    headers.insert(header::CACHE_CONTROL, IMMUTABLE.parse().unwrap());
    headers.insert(header::VARY, "accept-encoding".parse().unwrap());
    if compressed {
        headers.insert(header::CONTENT_ENCODING, "br".parse().unwrap());
    }
    res
}

const TIMESTAMP: &[time::format_description::BorrowedFormatItem<'static>] =
    format_description!("[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:6]Z");

fn timestamp(date: OffsetDateTime, buffer: &mut [u8]) -> &str {
    let mut writer = Cursor::new(buffer);
    let length = date.format_into(&mut writer, TIMESTAMP).unwrap();
    std::str::from_utf8(&writer.into_inner()[..length]).unwrap()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Note<'a> {
    id: &'a str,
    title: &'a str,
    body: &'a str,
    created_at: &'a str,
}

fn note<'a>(row: &'a PgRow, stamp: &'a mut [u8]) -> Result<Note<'a>, sqlx::Error> {
    Ok(Note {
        id: row.try_get(0)?,
        title: row.try_get(1)?,
        body: row.try_get(2)?,
        created_at: timestamp(row.try_get(3)?, stamp),
    })
}

fn json(status: StatusCode, body: Vec<u8>) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap()
}

async fn list(State(app): State<App>) -> Response {
    let result = async {
        let rows = sqlx::query(LIST).fetch_all(&app.pool).await?;
        let mut out = Vec::with_capacity(rows.len() * 128 + 2);
        out.push(b'[');
        let mut stamp = [0; 32];
        for row in &rows {
            if out.len() > 1 {
                out.push(b',');
            }
            serde_json::to_writer(&mut out, &note(row, &mut stamp)?)?;
        }
        out.push(b']');
        Ok::<_, Box<dyn std::error::Error>>(json(StatusCode::OK, out))
    }
    .await;
    result.unwrap_or_else(|_| internal())
}

fn one(status: StatusCode, row: PgRow) -> Response {
    let mut stamp = [0; 32];
    let Ok(note) = note(&row, &mut stamp) else {
        return internal();
    };
    let mut out = Vec::with_capacity(96 + note.title.len() + note.body.len());
    match serde_json::to_writer(&mut out, &note) {
        Ok(()) => json(status, out),
        Err(_) => internal(),
    }
}

async fn read(State(app): State<App>, uri: Uri) -> Response {
    let id = &uri.path()[11..];
    match sqlx::query(GET).bind(id).fetch_optional(&app.pool).await {
        Ok(Some(row)) => one(StatusCode::OK, row),
        Ok(None) => error(StatusCode::NOT_FOUND, NOTE_NOT_FOUND),
        Err(_) => internal(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create<'a> {
    #[serde(borrow)]
    title: Cow<'a, str>,
    #[serde(borrow)]
    body: Cow<'a, str>,
}

async fn create(State(app): State<App>, request: Request) -> Response {
    if request.body().size_hint().lower() > BODY_LIMIT as u64 {
        return too_large();
    }
    let bytes = match to_bytes(request.into_body(), BODY_LIMIT).await {
        Ok(bytes) => bytes,
        Err(err)
            if std::error::Error::source(&err)
                .is_some_and(|e| e.is::<http_body_util::LengthLimitError>()) =>
        {
            return too_large();
        }
        Err(_) => return error(StatusCode::BAD_REQUEST, INVALID_JSON),
    };
    if bytes
        .iter()
        .copied()
        .find(|byte| !matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
        != Some(b'{')
    {
        return error(StatusCode::BAD_REQUEST, INVALID_JSON);
    }
    let Ok(input) = serde_json::from_slice::<Create<'_>>(&bytes) else {
        return error(StatusCode::BAD_REQUEST, INVALID_JSON);
    };
    if input.title.trim().is_empty() {
        return error(StatusCode::BAD_REQUEST, INVALID_NOTE);
    }
    match sqlx::query(CREATE)
        .bind(input.title.as_ref())
        .bind(input.body.as_ref())
        .fetch_one(&app.pool)
        .await
    {
        Ok(row) => {
            publish();
            one(StatusCode::CREATED, row)
        }
        Err(_) => internal(),
    }
}

fn too_large() -> Response {
    Response::builder()
        .status(413)
        .header(header::CONNECTION, "close")
        .body(Body::empty())
        .unwrap()
}

async fn events(State(app): State<App>) -> Response {
    let subscriber = Subscriber::new();
    let ready = stream::once(async {
        Ok::<_, std::convert::Infallible>(Bytes::from_static(READY.as_bytes()))
    });
    let changes = stream::unfold(
        (subscriber, app.stopping),
        |(subscriber, mut stopping)| async move {
            let event = tokio::select! {
                _ = stopping.wait_for(|done| *done) => None,
                event = subscriber.next(|| false) => event,
            }?;
            Some((
                Ok(Bytes::from_static(event.as_bytes())),
                (subscriber, stopping),
            ))
        },
    );
    use futures_util::StreamExt;
    Response::builder()
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from_stream(ready.chain(changes)))
        .unwrap()
}

fn slow_response(value: [u8; 8]) -> Response {
    Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .body(Body::from(Bytes::copy_from_slice(&value)))
        .unwrap()
}

async fn inline() -> Response {
    slow_response(slow())
}

async fn blocking() -> Response {
    match tokio::task::spawn_blocking(slow).await {
        Ok(value) => slow_response(value),
        Err(_) => internal(),
    }
}

#[derive(Serialize)]
struct RequestLog<'a> {
    ts: &'a str,
    level: &'static str,
    msg: &'static str,
    method: &'a str,
    path: &'a str,
    status: u16,
    us: u128,
}

thread_local! { static LINE: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) }; }

async fn request_log(req: Request, next: Next) -> Response {
    let start = Instant::now();
    let method = req.method().clone();
    let uri = req.uri().clone();
    let response = tokio::time::timeout(REQUEST_TIME, next.run(req))
        .await
        .unwrap_or_else(|_| {
            Response::builder()
                .status(408)
                .header(header::CONNECTION, "close")
                .body(Body::empty())
                .unwrap()
        });
    let mut stamp = [0; 32];
    let entry = RequestLog {
        ts: timestamp(OffsetDateTime::now_utc(), &mut stamp),
        level: "info",
        msg: "request",
        method: method.as_str(),
        path: uri.path(),
        status: response.status().as_u16(),
        us: start.elapsed().as_micros(),
    };
    LINE.with_borrow_mut(|line| {
        line.clear();
        serde_json::to_writer(&mut *line, &entry).unwrap();
        line.push(b'\n');
        let _ = std::io::stderr().lock().write_all(line);
    });
    response
}

async fn serve(config: Config) -> Result<(), Box<dyn std::error::Error>> {
    let pool = PgPoolOptions::new()
        .max_connections(config.pool)
        .min_connections(0)
        .idle_timeout(Some(Duration::from_secs(10)))
        .max_lifetime(None)
        .test_before_acquire(false)
        .acquire_timeout(REQUEST_TIME)
        .connect(&config.database)
        .await?;
    sqlx::raw_sql(SCHEMA).execute(&pool).await?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let (stopping, wait) = watch::channel(false);
    let app = Router::new()
        .route("/healthz", get(health))
        .route("/", get(index))
        .route("/assets/app.js", get(script))
        .route("/assets/app-1a2b3c4d.js", get(script))
        .route("/api/notes", get(list).post(create))
        .route("/api/notes/{id}", get(read))
        .route("/api/events", get(events))
        .route("/api/slow", get(inline))
        .route("/api/slow-blocking", get(blocking))
        .fallback(missing)
        .method_not_allowed_fallback(missing)
        .layer(middleware::from_fn(request_log))
        .with_state(App {
            pool: pool.clone(),
            stopping: wait.clone(),
        });
    let listener = TcpListener::bind(config.listen).await?.tap_io(|socket| {
        let _ = socket.set_nodelay(true);
    });
    let server = async {
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                tokio::select! { _ = terminate.recv() => (), _ = interrupt.recv() => () }
                stopping.send_replace(true);
            })
            .await
    };
    let mut wait = wait;
    tokio::select! {
        result = server => result?,
        _ = async { let _ = wait.wait_for(|done| *done).await; tokio::time::sleep(Duration::from_secs(4)).await; } => (),
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = Config::from_env()?;
    let mut runtime = if config.threads == 1 {
        tokio::runtime::Builder::new_current_thread()
    } else {
        let mut runtime = tokio::runtime::Builder::new_multi_thread();
        runtime.worker_threads(config.threads);
        runtime
    };
    runtime
        .max_blocking_threads(16)
        .enable_all()
        .build()?
        .block_on(serve(config))
}
