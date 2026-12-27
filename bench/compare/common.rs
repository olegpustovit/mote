use std::{
    collections::BTreeMap,
    future::poll_fn,
    sync::Mutex,
    task::{Poll, Waker},
};

pub const INDEX: &[u8] = include_bytes!("../../apps/notes/dist/index.html");
pub const JS: &[u8] = include_bytes!("../../apps/notes/dist/assets/app-1a2b3c4d.js");
pub const JS_BR: &[u8] = include_bytes!("../../apps/notes/dist/assets/app-1a2b3c4d.js.br");
pub const IMMUTABLE: &str = "public, max-age=31536000, immutable";
pub const BODY_LIMIT: usize = 1 << 20;
pub const REQUEST_TIME: std::time::Duration = std::time::Duration::from_secs(10);
pub const SCHEMA: &str = include_str!("../../apps/notes/migrations/0001_init.sql");
pub const LIST: &str =
    "SELECT id, title, body, created_at FROM notes ORDER BY created_at DESC, id LIMIT 20";
pub const GET: &str = "SELECT id, title, body, created_at FROM notes WHERE id = $1";
pub const CREATE: &str = "INSERT INTO notes (id, title, body) VALUES (uuidv7()::text, $1, $2) RETURNING id, title, body, created_at";
pub const INVALID_JSON: &str = r#"{"error":"invalid_json"}"#;
pub const INVALID_NOTE: &str = r#"{"error":"invalid_note"}"#;
pub const NOTE_NOT_FOUND: &str = r#"{"error":"note_not_found"}"#;
pub const NOT_FOUND: &str = r#"{"error":"not_found"}"#;
pub const INTERNAL: &str = r#"{"error":"internal"}"#;
pub const READY: &str = ": ready

";
pub const CHANGED: &str = "event: notes
data: changed

";

pub struct Config {
    pub database: String,
    pub listen: String,
    pub pool: u32,
    pub threads: usize,
}

impl Config {
    pub fn from_env() -> Result<Self, std::env::VarError> {
        let env = |name| std::env::var(name).ok();
        Ok(Self {
            database: std::env::var("APP_DATABASE_URL")?,
            listen: env("APP_LISTEN").unwrap_or_else(|| "127.0.0.1:8080".into()),
            pool: env("APP_DB_MAX")
                .and_then(|v| v.parse().ok())
                .unwrap_or(2)
                .max(1),
            threads: env("APP_THREADS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(1)
                .max(1),
        })
    }
}

pub fn brotli(header: &str) -> bool {
    let mut wildcard = false;
    for coding in header.split(',') {
        let (name, quality) = coding
            .trim()
            .split_once(';')
            .unwrap_or((coding.trim(), "q=1"));
        let enabled = quality
            .trim()
            .strip_prefix("q=")
            .and_then(|q| q.parse::<f32>().ok())
            .is_some_and(|q| q > 0.0 && q <= 1.0);
        if name.trim().eq_ignore_ascii_case("br") {
            return enabled;
        }
        if name.trim() == "*" {
            wildcard = enabled
        }
    }
    wildcard
}

// A dependency chain of fixed length gives both runtimes exactly the same work.
// Prevent LLVM from replacing the calculation with its precomputed result.
pub fn slow() -> [u8; 8] {
    let mut value = std::hint::black_box(0xb732fde17829ed93_u64);
    for _ in 0..4_050_000 {
        value ^= value << 13;
        value ^= value >> 7;
        value ^= value << 17;
    }
    std::hint::black_box(value).to_be_bytes()
}

#[derive(Default)]
struct Pending {
    count: usize,
    waker: Option<Waker>,
}

// Changes have identical payloads, so each subscriber needs a count and a waker.
// Storage is bounded by the subscribers, even when a client stops reading.
static EVENTS: Mutex<(u64, BTreeMap<u64, Pending>)> = Mutex::new((0, BTreeMap::new()));

pub fn publish() {
    for pending in EVENTS.lock().unwrap().1.values_mut() {
        pending.count += 1;
        if let Some(waker) = pending.waker.take() {
            waker.wake();
        }
    }
}

pub struct Subscriber(u64);

impl Subscriber {
    pub fn new() -> Self {
        let mut events = EVENTS.lock().unwrap();
        let id = events.0;
        events.0 += 1;
        events.1.insert(id, Pending::default());
        Self(id)
    }

    pub async fn next(&self, stopping: impl Fn() -> bool) -> Option<&'static str> {
        poll_fn(|cx| {
            if stopping() {
                return Poll::Ready(None);
            }
            let mut events = EVENTS.lock().unwrap();
            let pending = events.1.get_mut(&self.0).unwrap();
            if pending.count == 0 {
                pending.waker = Some(cx.waker().clone());
                return Poll::Pending;
            }
            pending.count -= 1;
            Poll::Ready(Some(CHANGED))
        })
        .await
    }
}

impl Drop for Subscriber {
    fn drop(&mut self) {
        EVENTS.lock().unwrap().1.remove(&self.0);
    }
}
