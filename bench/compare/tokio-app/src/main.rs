#[path = "../../common.rs"]
mod common;

use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::{FromRef, Request, State},
    http::{HeaderValue, StatusCode, Uri, header},
    middleware::{self, Next},
    response::Response,
    routing::get,
    serve::ListenerExt,
};
use common::*;
use futures_util::{StreamExt, TryStreamExt, stream};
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
    queries: Queries,
    stopping: watch::Receiver<bool>,
}

#[derive(Clone)]
struct Queries {
    pool: PgPool,
    stream_rows: bool,
}

impl FromRef<App> for Queries {
    fn from_ref(app: &App) -> Self {
        app.queries.clone()
    }
}

impl FromRef<App> for PgPool {
    fn from_ref(app: &App) -> Self {
        app.queries.pool.clone()
    }
}

impl FromRef<App> for watch::Receiver<bool> {
    fn from_ref(app: &App) -> Self {
        app.stopping.clone()
    }
}

const JSON: HeaderValue = HeaderValue::from_static("application/json");
const TEXT: HeaderValue = HeaderValue::from_static("text/plain");
const HTML: HeaderValue = HeaderValue::from_static("text/html; charset=utf-8");
const JS_TYPE: HeaderValue = HeaderValue::from_static("text/javascript");
const CLOSE: HeaderValue = HeaderValue::from_static("close");

fn reply(status: StatusCode, content_type: HeaderValue, body: Body) -> Response {
    let mut res = Response::new(body);
    *res.status_mut() = status;
    res.headers_mut().insert(header::CONTENT_TYPE, content_type);
    res
}

fn fixed(status: StatusCode, content_type: HeaderValue, body: &'static [u8]) -> Response {
    reply(status, content_type, Body::from(Bytes::from_static(body)))
}

fn error(status: StatusCode, message: &'static str) -> Response {
    fixed(status, JSON, message.as_bytes())
}

fn internal() -> Response {
    error(StatusCode::INTERNAL_SERVER_ERROR, INTERNAL)
}

async fn missing() -> Response {
    error(StatusCode::NOT_FOUND, NOT_FOUND)
}

async fn health() -> Response {
    fixed(StatusCode::OK, TEXT, b"ok")
}

async fn index() -> Response {
    const NO_CACHE: HeaderValue = HeaderValue::from_static("no-cache");
    let mut res = fixed(StatusCode::OK, HTML, INDEX);
    res.headers_mut().insert(header::CACHE_CONTROL, NO_CACHE);
    res
}

async fn script(req: Request) -> Response {
    const LONG_CACHE: HeaderValue = HeaderValue::from_static(IMMUTABLE);
    const ACCEPT_ENCODING: HeaderValue = HeaderValue::from_static("accept-encoding");
    const BR: HeaderValue = HeaderValue::from_static("br");
    let compressed = req
        .headers()
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(brotli);
    let mut res = fixed(StatusCode::OK, JS_TYPE, if compressed { JS_BR } else { JS });
    let headers = res.headers_mut();
    headers.insert(header::CACHE_CONTROL, LONG_CACHE);
    headers.insert(header::VARY, ACCEPT_ENCODING);
    if compressed {
        headers.insert(header::CONTENT_ENCODING, BR);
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
    reply(status, JSON, Body::from(body))
}

fn append_note(out: &mut Vec<u8>, row: &PgRow) -> Result<(), Box<dyn std::error::Error>> {
    if out.len() > 1 {
        out.push(b',');
    }
    serde_json::to_writer(out, &note(row, &mut [0; 32])?)?;
    Ok(())
}

async fn list(State(queries): State<Queries>) -> Response {
    let result = async {
        let mut out = Vec::with_capacity(20 * 128 + 2);
        out.push(b'[');
        if queries.stream_rows {
            let mut rows = sqlx::query(LIST).fetch(&queries.pool);
            while let Some(row) = rows.try_next().await? {
                append_note(&mut out, &row)?;
            }
        } else {
            for row in sqlx::query(LIST).fetch_all(&queries.pool).await? {
                append_note(&mut out, &row)?;
            }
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

async fn read(State(pool): State<PgPool>, uri: Uri) -> Response {
    let id = &uri.path()[11..];
    match sqlx::query(GET).bind(id).fetch_optional(&pool).await {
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

async fn create(State(pool): State<PgPool>, request: Request) -> Response {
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
        .fetch_one(&pool)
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
    close_with(StatusCode::PAYLOAD_TOO_LARGE)
}

fn close_with(status: StatusCode) -> Response {
    let mut res = Response::new(Body::empty());
    *res.status_mut() = status;
    res.headers_mut().insert(header::CONNECTION, CLOSE);
    res
}

async fn events(State(stopping): State<watch::Receiver<bool>>) -> Response {
    let subscriber = Subscriber::new();
    let ready = stream::once(async {
        Ok::<_, std::convert::Infallible>(Bytes::from_static(READY.as_bytes()))
    });
    let changes = stream::unfold(
        (subscriber, stopping),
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
    const EVENT: HeaderValue = HeaderValue::from_static("text/event-stream");
    const NO_STORE: HeaderValue = HeaderValue::from_static("no-store");
    Response::builder()
        .header(header::CONTENT_TYPE, EVENT)
        .header(header::CACHE_CONTROL, NO_STORE)
        .body(Body::from_stream(ready.chain(changes)))
        .unwrap()
}

fn slow_response(value: [u8; 8]) -> Response {
    const BYTES_TYPE: HeaderValue = HeaderValue::from_static("application/octet-stream");
    reply(
        StatusCode::OK,
        BYTES_TYPE,
        Body::from(Bytes::copy_from_slice(&value)),
    )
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

async fn with_timeout(req: Request, next: Next) -> Response {
    tokio::time::timeout(REQUEST_TIME, next.run(req))
        .await
        .unwrap_or_else(|_| close_with(StatusCode::REQUEST_TIMEOUT))
}

async fn request_log(req: Request, next: Next) -> Response {
    let start = Instant::now();
    let method = req.method().clone();
    let uri = req.uri().clone();
    let response = with_timeout(req, next).await;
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
        .with_state(App {
            queries: Queries {
                pool,
                stream_rows: !std::env::var_os("APP_LIST_FETCH")
                    .is_some_and(|mode| mode == "collect"),
            },
            stopping: wait.clone(),
        });
    let app = if std::env::var_os("APP_REQUEST_LOG").is_some_and(|mode| mode == "off") {
        app.layer(middleware::from_fn(with_timeout))
    } else {
        app.layer(middleware::from_fn(request_log))
    };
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
    let one_worker = std::env::var_os("APP_TOKIO_ONE_WORKER").as_deref() == Some(std::ffi::OsStr::new("1"));
    let mut runtime = if config.threads == 1 && !one_worker {
        tokio::runtime::Builder::new_current_thread()
    } else {
        let mut runtime = tokio::runtime::Builder::new_multi_thread();
        if std::env::var_os("APP_TOKIO_DEFAULT").as_deref() != Some(std::ffi::OsStr::new("1")) {
            runtime.worker_threads(config.threads);
        }
        runtime
    };
    runtime
        .max_blocking_threads(16)
        .enable_all()
        .build()?
        .block_on(serve(config))
}
