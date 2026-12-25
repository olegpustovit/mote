# Patterns

What small apps need again and again. Each example is complete and run by the tests. Copy it, then change it. Where a route reads a session cookie, add the two checks of [mote-auth](mote-auth.md) first.

- [Relaying an AI answer](#relaying-an-ai-answer)
- [Signed webhooks](#signed-webhooks)
- [Jobs with a state the user sees](#jobs-with-a-state-the-user-sees)
- [PATCH and keyset paging](#patch-and-keyset-paging)
- [Body limits and uploads](#body-limits-and-uploads)

## Relaying an AI answer

- **Look at the provider's status before choosing your reply.** Await `client::send` in the handler and answer 502 if it fails, or if `Response::header` says that it is not an event stream. Once the stream has started, a failure can only be an event inside it.
- **Split bytes into lines before decoding them.** A chunk may end inside a character.
- **A browser that leaves drops the stream future**, which closes the provider connection, so it stops generating. Keep the `Response` inside that future.
- **Wait for the provider's status inside `Ctx::while_connected`.** Without it, a browser that leaves before the first byte is noticed only when the status arrives, and the call is paid for.
- **Hold no database connection while streaming.** Take one when the answer is complete.
- **Save in a task of its own**, then say `done`.
- Send each piece as JSON, so that a line break in the text does not end the event.
- The browser reads this with `fetch`, not `EventSource`, which cannot POST. A real app checks who asks and limits how often: every call costs money.

For `https`, make TLS a feature of the app:

```toml
[features]
default = ["tls"]
tls = ["dep:mote-tls"]

[dependencies]
mote-tls = { git = "https://github.com/olegpustovit/mote", tag = "v0.1.0", optional = true }
```

<!-- file: examples/relay.rs -->
```rust
//! Relaying an AI provider's streamed answer to the browser, and saving it when it is complete.
use mote::{
    client::{self, Response, Wire},
    conf,
    http::{self, Body, Ctx, Out, Reply, Req},
    json::{self, Val},
    log::{self, F},
    rt::{self, Topic},
};
use mote_pg::{self as pg, Param};
use std::{io, rc::Rc, sync::OnceLock};

const MIGRATIONS: &[(i64, &str)] = &[(1, "CREATE TABLE answers (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, prompt text NOT NULL, answer text NOT NULL)")];

/// An OpenAI-style API: `APP_AI_URL` such as `https://api.openai.com/v1`, `APP_AI_KEY`, `APP_AI_MODEL`.
struct Ai {
    tls: bool,
    /// `host` or `host:port`, as the request's `host` header wants it.
    authority: &'static str,
    host: &'static str,
    port: u16,
    path: &'static str,
    key: conf::Secret,
    model: &'static str,
}
static AI: OnceLock<Ai> = OnceLock::new();

fn ai_settings(env: &mut conf::Env) -> Ai {
    let url = env.text("AI_URL").trim_end_matches('/');
    let (tls, rest) = match url.split_once("://") {
        Some(("https", rest)) => (true, rest),
        Some(("http", rest)) => (false, rest),
        _ => (false, ""),
    };
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let (host, port) = authority.split_once(':').unwrap_or((authority, if tls { "443" } else { "80" }));
    let port = port.parse().unwrap_or(0);
    if host.is_empty() || port == 0 {
        env.fail("AI_URL", "must be http(s)://host[:port][/path]");
    }
    if tls && !cfg!(feature = "tls") {
        env.fail("AI_URL", "is https: build with the tls feature");
    }
    Ai { tls, authority, host, port, path, key: env.secret("AI_KEY"), model: env.text("AI_MODEL") }
}

impl Ai {
    fn request(&self, prompt: &str) -> Vec<u8> {
        let mut body = b"{\"model\":".to_vec();
        json::str(&mut body, self.model.as_bytes());
        body.extend_from_slice(b",\"stream\":true,\"messages\":[{\"role\":\"user\",\"content\":");
        json::str(&mut body, prompt.as_bytes());
        body.extend_from_slice(b"}]}");
        let mut request = format!(
            "POST {}/chat/completions HTTP/1.1\r\nhost: {}\r\nauthorization: Bearer {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            self.path,
            self.authority,
            self.key.expose(),
            body.len()
        )
        .into_bytes();
        request.extend(body);
        request
    }
}

fn text(status: u16, body: &'static str) -> Reply {
    Reply { status, ctype: "text/plain", extra: "", body: Body::Static(body.as_bytes()) }
}

async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply {
    // With a session cookie, `same_origin` and the session check go here: see mote-auth.md.
    match (r.method, r.path) {
        ("POST", "/api/chat") => chat(r, c).await,
        _ => text(404, "not found"),
    }
}

/// `{"prompt":"..."}` in, server-sent events out.
async fn chat(r: &Req<'_>, c: &mut Ctx) -> Reply {
    let mut prompt = None;
    let valid = json::object(r.body, |key, value| match (key, value) {
        ("prompt", Val::Str(s)) => {
            prompt = Some(s.into_owned());
            true
        }
        _ => false,
    });
    let (Some(()), Some(prompt)) = (valid, prompt) else { return text(400, "send {\"prompt\":\"...\"}") };
    let ai = AI.get().expect("set at startup");
    // `while_connected` drops the call when the browser leaves before the provider answers.
    let request = ai.request(&prompt);
    #[cfg(feature = "tls")]
    if ai.tls {
        let call = async { client::send(mote_tls::Tls::connect(ai.host, ai.port).await?, &request).await };
        return answer(c, prompt, c.while_connected(call).await);
    }
    let call = async { client::send(client::dial(ai.host, ai.port).await?, &request).await };
    answer(c, prompt, c.while_connected(call).await)
}

/// Chooses the reply once the provider's status is known: after the first byte it is too late.
fn answer<W: Wire + 'static>(c: &Ctx, prompt: String, call: Option<io::Result<Response<W>>>) -> Reply {
    let Some(call) = call else { return text(499, "the browser left") }; // nobody reads this
    let response = match call {
        Ok(response) if response.status == 200 && response.header("content-type").is_some_and(|t| t.starts_with("text/event-stream")) => response,
        Ok(response) => {
            let kind = response.header("content-type").unwrap_or("none");
            log::event("error", "AI provider refused", &[("status", F::N(response.status.into())), ("type", F::S(kind))]);
            return text(502, "the AI provider failed");
        }
        Err(e) => {
            log::event("error", "AI provider unreachable", &[("error", F::S(&e.to_string()))]);
            return text(502, "the AI provider failed");
        }
    };
    // The engine drops this future as soon as the browser leaves, and with it `response`: the
    // connection to the provider closes at once, so it stops generating.
    let stream = relay(response, c.stream(), prompt);
    Reply { status: 200, ctype: "text/event-stream", extra: "x-accel-buffering: no\r\n", body: Body::Stream(Box::pin(stream)) }
}

/// Takes no database connection until the provider has finished.
async fn relay<W: Wire>(mut response: Response<W>, out: Out, prompt: String) -> io::Result<()> {
    let mut lines = Lines::default();
    let mut answer = String::new();
    let complete = 'read: loop {
        let Ok(Some(piece)) = response.next().await else { break false };
        lines.push(piece)?;
        while let Some(data) = lines.data() {
            if data == "[DONE]" {
                break 'read true;
            }
            if let Some(delta) = delta(&data) {
                answer.push_str(&delta);
                let mut event = b"data: ".to_vec();
                json::str(&mut event, delta.as_bytes()); // a line break in the text stays inside the line
                event.extend_from_slice(b"\n\n");
                out.send(&event).await?;
            }
        }
    };
    drop(response);
    if !complete {
        return out.send(b"event: error\ndata: \"the answer was cut off\"\n\n").await;
    }
    // Saved by its own task, so that a browser that leaves at this moment does not lose the answer.
    let saved = Rc::new(Topic::default());
    let (told, live, mut seen) = (saved.clone(), rt::live(), 0);
    rt::spawn(async move {
        let _live = live; // shutdown waits for it
        if let Err(e) = save(&prompt, &answer).await {
            log::event("error", "answer not saved", &[("error", F::S(&e.to_string()))]);
        }
        told.publish(b"");
    });
    saved.next(&mut seen, &out).await;
    out.send(b"event: done\ndata: \"\"\n\n").await
}

async fn save(prompt: &str, answer: &str) -> Result<(), pg::Error> {
    pg::get().await?.query("INSERT INTO answers (prompt, answer) VALUES ($1, $2)", &[Param::Text(prompt), Param::Text(answer)], |_| {}).await?;
    Ok(())
}

/// The `data:` lines of an event stream. Bytes are kept until their line ends, because a chunk from
/// the network may stop anywhere, also inside a UTF-8 character. OpenAI-style APIs send one data line
/// per event.
#[derive(Default)]
struct Lines(Vec<u8>);
impl Lines {
    fn push(&mut self, piece: &[u8]) -> io::Result<()> {
        if self.0.len() + piece.len() > 1 << 20 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.0.extend_from_slice(piece);
        Ok(())
    }
    fn data(&mut self) -> Option<String> {
        loop {
            let end = self.0.iter().position(|&b| b == b'\n')?;
            let line: Vec<u8> = self.0.drain(..=end).collect();
            if let Some(data) = line.strip_prefix(b"data:") {
                return Some(String::from_utf8_lossy(data).trim().to_owned());
            }
        }
    }
}

/// The member `name` of a JSON object.
fn member<'a>(object: &'a str, name: &str) -> Option<Val<'a>> {
    let mut found = None;
    json::object(object.as_bytes(), |key, value| {
        if key == name {
            found = Some(value);
        }
        true
    })?;
    found
}

/// The text in `{"choices":[{"delta":{"content":"..."}}]}`.
fn delta(data: &str) -> Option<String> {
    let Val::Raw(choices) = member(data, "choices")? else { return None };
    let mut first = None;
    json::array(choices.as_bytes(), |choice| {
        if let (None, Val::Raw(choice)) = (first, choice) {
            first = Some(choice);
        }
        true
    })?;
    let Val::Raw(delta) = member(first?, "delta")? else { return None };
    match member(delta, "content")? {
        Val::Str(text) if !text.is_empty() => Some(text.into_owned()),
        _ => None,
    }
}

async fn serve(listen: &'static str) -> Result<(), pg::Error> {
    pg::migrate(&mut *pg::get().await?, MIGRATIONS).await?;
    Ok(http::serve(listen, &route).await?)
}

#[cfg(test)]
mod test {
    use super::*;
    use mote::rt::Io;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::mpsc,
        time::Duration,
    };

    /// A provider on a thread of its own. Each chunk of its answer reaches the app as one piece.
    fn provider(listener: TcpListener, told: mpsc::Sender<()>) {
        let accept = || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"}]}") {
                let mut some = [0; 1024];
                let n = socket.read(&mut some).unwrap();
                assert!(n > 0, "the request was cut off");
                request.extend_from_slice(&some[..n]);
            }
            socket
        };
        let chunk = |socket: &mut std::net::TcpStream, bytes: &[u8]| {
            socket.write_all(format!("{:x}\r\n", bytes.len()).as_bytes()).unwrap();
            socket.write_all(bytes).unwrap();
            socket.write_all(b"\r\n").unwrap();
        };
        let ok = b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n";

        // A whole answer, cut inside the two bytes of "é" and inside a line.
        let mut socket = accept();
        socket.write_all(ok).unwrap();
        let events = "data: {\"choices\":[{\"delta\":{\"content\":\"Caf\u{e9}\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"\\nau lait\"}}]}\n\ndata: {\"choices\":[]}\n\ndata: [DONE]\n\n".as_bytes();
        let inside = events.iter().position(|&b| b == 0xc3).unwrap() + 1;
        for part in [&events[..inside], &events[inside..inside + 30], &events[inside + 30..]] {
            chunk(&mut socket, part);
        }
        let _ = socket.write_all(b"0\r\n\r\n"); // the app may have hung up at [DONE] already

        // A refusal, and a page instead of a stream.
        accept().write_all(b"HTTP/1.1 500 x\r\ncontent-length: 0\r\n\r\n").unwrap();
        accept().write_all(b"HTTP/1.1 200 x\r\ncontent-type: text/html\r\ncontent-length: 2\r\n\r\nhi").unwrap();

        // No answer at all: report the request, then when the app hangs up.
        let mut socket = accept();
        told.send(()).unwrap();
        assert_eq!(socket.read(&mut [0; 16]).unwrap_or(0), 0);
        told.send(()).unwrap();

        // An answer that never ends: report when the app hangs up.
        let mut socket = accept();
        socket.write_all(ok).unwrap();
        chunk(&mut socket, b"data: {\"choices\":[{\"delta\":{\"content\":\"one\"}}]}\n\n");
        assert_eq!(socket.read(&mut [0; 16]).unwrap_or(0), 0);
        told.send(()).unwrap();
    }

    async fn ask(port: u16) -> Io {
        let io = loop {
            match client::dial("127.0.0.1", port).await {
                Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => rt::sleep(Duration::from_millis(1)).await,
                io => break io.unwrap(),
            }
        };
        let body = r#"{"prompt":"coffee?"}"#;
        let request = format!("POST /api/chat HTTP/1.1\r\nhost: x\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}", body.len());
        io.write(request.as_bytes(), &[]).await.unwrap();
        io
    }

    /// Reads until `end` has arrived, or to the end of the reply.
    async fn read_to(io: &Io, end: &str) -> String {
        let mut reply = Vec::new();
        while !String::from_utf8_lossy(&reply).contains(end) && io.read(&mut reply, 2).await.unwrap() > 0 {}
        String::from_utf8(reply).unwrap()
    }

    async fn hear(news: &mpsc::Receiver<()>) {
        while news.try_recv().is_err() {
            rt::sleep(Duration::from_millis(1)).await;
        }
    }

    #[test]
    fn example() {
        pg::test::run(async |schema| {
            let listener = TcpListener::bind("127.0.0.1:0")?;
            let url = format!("http://{}/v1", listener.local_addr()?);
            let (told, news) = mpsc::channel();
            let fake = std::thread::spawn(move || provider(listener, told));
            let env = [("APP_AI_URL", url), ("APP_AI_KEY", "key".into()), ("APP_AI_MODEL", "model".into())];
            let _ = AI.set(conf::load_from("APP_", &|name| env.iter().find(|e| e.0 == name).map(|e| e.1.clone().into()), ai_settings).unwrap());
            pg::configure(schema.url().to_owned().leak(), 2);
            let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
            let listen: &'static str = format!("127.0.0.1:{port}").leak();
            rt::spawn(async move { serve(listen).await.unwrap() });

            let reply = read_to(&ask(port).await, "\r\n0\r\n\r\n").await;
            for event in ["data: \"Caf\u{e9}\"\n\n", "data: \"\\nau lait\"\n\n", "event: done"] {
                assert!(reply.contains(event), "{reply}");
            }
            let mut saved = String::new();
            pg::get().await?.query("SELECT answer FROM answers", &[], |mut row| saved = row.text().ok().flatten().unwrap_or_default().to_owned()).await?;
            assert_eq!(saved, "Caf\u{e9}\nau lait");

            for _ in 0..2 {
                assert!(read_to(&ask(port).await, "failed").await.starts_with("HTTP/1.1 502"));
            }

            let browser = ask(port).await;
            hear(&news).await;
            drop(browser); // the browser leaves before the provider has answered
            hear(&news).await;

            let browser = ask(port).await;
            read_to(&browser, "\"one\"").await;
            drop(browser); // the browser leaves in the middle of an answer
            hear(&news).await;
            fake.join().unwrap();
            Ok(())
        });
    }
}
```

## Signed webhooks

- **Verify the HMAC over the raw body, before parsing it**, comparing every byte.
- **Take the event's ID from the signed body.** Anyone who saw one delivery could change an ID in a header.
- **Insert the event and enqueue its delivery in one transaction**, with `ON CONFLICT DO NOTHING` on the ID. Answer 202 after the commit, also for a repeat.
- **Keep the bytes as they came** and deliver those, so the receiver can verify the same signature.
- Delivery is at least once. The lease must outlast the slowest attempt.

## Jobs with a state the user sees

- Keep the job's ID beside your row, and read the state from `_mote_jobs` with a join: no row means done, `failed_at` means failed for good, `leased` means running. A worker that died then shows as it is.
- The queue forgets a finished job, so write attempts and the last error to your own table.
- The first retry comes about a second after the first failure, and each wait is twice the one before.
- `jobs::retry(db, id, n)` runs a failed job again with `n` more attempts.
- Start the worker once, beside the server: `rt::spawn(async move { if let Err(e) = work(worker).await { /* log */ } })`.

Both sections are this one app:

<!-- file: examples/webhook.rs -->
```rust
//! A signed webhook that is taken once, delivered by a job, and shown to the user with its state.
use mote::{
    client, conf,
    http::{Body, Ctx, Reply, Req},
    json::{self, Val},
    log::{self, F},
    rt,
};
use mote_pg::{self as pg, Error, Param, jobs};
use std::{sync::OnceLock, time::Duration};

const MIGRATIONS: &[(i64, &str)] = &[
    (1, jobs::SCHEMA), // copied into the app's own migration files, this is the text to copy
    (2, "CREATE TABLE events (
            id text PRIMARY KEY,
            body bytea NOT NULL,
            job bigint UNIQUE,
            attempts int NOT NULL DEFAULT 0,
            error text,
            received_at timestamptz NOT NULL DEFAULT now())"),
];
/// Automatic attempts, the first one included: the waits between them are 1, 2, 4 and 8 seconds.
const ATTEMPTS: i32 = 5;

struct Hooks {
    /// Shared with the sender.
    secret: conf::Secret,
    /// Where events are delivered: `host:port`.
    host: &'static str,
    port: u16,
}
static HOOKS: OnceLock<Hooks> = OnceLock::new();

fn text(status: u16, body: &'static str) -> Reply {
    Reply { status, ctype: "text/plain", extra: "", body: Body::Static(body.as_bytes()) }
}

fn internal(e: Error) -> Reply {
    log::event("error", "request failed", &[("error", F::S(&e.to_string()))]);
    text(500, "something went wrong")
}

async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply {
    match (r.method, r.path) {
        ("POST", "/hooks/events") => receive(r).await,
        // These two are for the signed-in user: check the session and `same_origin` first.
        ("GET", "/api/events") => list(c).await,
        ("POST", path) => match path.strip_prefix("/api/events/").and_then(|p| p.strip_suffix("/retry")) {
            Some(id) => retry(id).await,
            None => text(404, "not found"),
        },
        _ => text(404, "not found"),
    }
}

/// `x-signature: sha256=<hex of HMAC-SHA-256(secret, body)>`, over the bytes exactly as they came.
fn signed(secret: &str, body: &[u8], header: Option<&str>) -> bool {
    let Some(given) = header.and_then(|h| h.strip_prefix("sha256=")) else { return false };
    let expected: String = pg::hmac_sha256(secret.as_bytes(), body).iter().map(|b| format!("{b:02x}")).collect();
    // Every byte is compared, so the time taken does not say where a forgery went wrong.
    given.len() == expected.len() && std::hint::black_box(given.bytes().zip(expected.bytes()).fold(0, |d, (a, b)| d | (a ^ b))) == 0
}

/// The sender's ID, from the signed body: one in a header could be changed by whoever saw a delivery.
fn event_id(body: &[u8]) -> Option<String> {
    let mut id = None;
    json::object(body, |key, value| match (key, value) {
        ("id", Val::Str(s)) if id.is_none() => {
            id = Some(s.into_owned());
            true
        }
        ("id", _) => false,
        _ => true,
    })?;
    id.filter(|id| !id.is_empty() && id.len() <= 200 && !id.contains('\0'))
}

async fn receive(r: &Req<'_>) -> Reply {
    let hooks = HOOKS.get().expect("set at startup");
    if !signed(hooks.secret.expose(), r.body, r.header("x-signature")) {
        return text(401, "bad signature");
    }
    let Some(id) = event_id(r.body) else { return text(400, "no event id") };
    match store(&id, r.body).await {
        Ok(()) => text(202, "accepted"), // only after the commit
        Err(e) => internal(e),
    }
}

/// The event and its delivery commit together, once for each ID. A sender that repeats itself gets
/// 202 again and nothing happens twice.
async fn store(id: &str, body: &[u8]) -> Result<(), Error> {
    let mut db = pg::get().await?;
    let mut tx = db.transaction().await?;
    let sql = "INSERT INTO events (id, body) VALUES ($1, $2) ON CONFLICT (id) DO NOTHING RETURNING id";
    if tx.query(sql, &[Param::Text(id), Param::Bytea(body)], |_| {}).await? == 1 {
        let mut payload = b"{\"event\":".to_vec(); // jsonb, for whoever reads the queue
        json::str(&mut payload, id.as_bytes());
        payload.push(b'}');
        let job = jobs::enqueue(&mut tx, &String::from_utf8_lossy(&payload), None, ATTEMPTS).await?;
        tx.query("UPDATE events SET job = $2 WHERE id = $1", &[Param::Text(id), Param::Int8(job)], |_| {}).await?;
    }
    tx.commit().await
}

/// Sends the stored bytes on, unchanged. A job can run twice: the receiver gets the ID to notice.
async fn deliver(body: &[u8]) -> Result<(), String> {
    let hooks = HOOKS.get().expect("set at startup");
    let mut request = format!(
        "POST /events HTTP/1.1\r\nhost: {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        hooks.host,
        body.len()
    )
    .into_bytes();
    request.extend_from_slice(body);
    let call = async { client::send(client::dial(hooks.host, hooks.port).await?, &request).await };
    // Well below the lease of the job, or a slow receiver would get it twice.
    match rt::timeout(Duration::from_secs(60), call).await.flatten() {
        Ok(response) if (200..300).contains(&response.status) => Ok(()),
        Ok(response) => Err(format!("the receiver answered {}", response.status)),
        Err(e) => Err(format!("the receiver was not reached: {e}")),
    }
}

/// One attempt: deliver, write down how it went, then settle the job.
async fn handle(job: jobs::Job) -> Result<(), Error> {
    let mut body = Vec::new();
    let sql = "SELECT body FROM events WHERE job = $1";
    pg::get().await?.query(sql, &[Param::Int8(job.id)], |mut row| body = row.bytea().ok().flatten().unwrap_or_default().to_vec()).await?;
    let outcome = deliver(&body).await; // no database connection is held meanwhile
    let mut db = pg::get().await?;
    let why = outcome.as_ref().err().map_or(Param::Null, |why| Param::Text(why));
    db.query("UPDATE events SET attempts = $2, error = $3 WHERE job = $1", &[Param::Int8(job.id), Param::Int4(job.attempt()), why], |_| {}).await?;
    match outcome {
        Ok(()) => job.complete(&mut db).await?, // the job's row is deleted
        Err(_) => job.fail(&mut db).await?,     // it runs again, or stays as failed
    };
    Ok(())
}

/// Spawn once at startup, with `jobs::Worker::connect(database_url, Duration::from_secs(300))`.
/// The lease must outlast the slowest attempt.
async fn work(mut worker: jobs::Worker) -> Result<(), Error> {
    while let Some(job) = worker.next().await? {
        let _live = rt::live(); // shutdown waits for the attempt in hand
        if let Err(e) = handle(job).await {
            // The database was gone for a moment. The lease runs out, and then the job runs again.
            log::event("error", "job not settled", &[("error", F::S(&e.to_string()))]);
        }
    }
    Ok(())
}

/// The state of every event, read from the queue itself: a worker that died shows as it is.
const LIST: &str = "SELECT e.id,
    CASE WHEN j.id IS NULL THEN 'delivered' WHEN j.failed_at IS NOT NULL THEN 'failed'
         WHEN j.leased THEN 'sending' WHEN j.attempts > 0 THEN 'retrying' ELSE 'waiting' END,
    coalesce(j.attempts, e.attempts), e.error
    FROM events e LEFT JOIN _mote_jobs j ON j.id = e.job ORDER BY e.received_at DESC, e.id LIMIT 50";

async fn list(c: &mut Ctx) -> Reply {
    let out = &mut c.out;
    out.push(b'[');
    let found = async {
        pg::get()
            .await?
            .query(LIST, &[], |mut row| {
                let (Ok(Some(id)), Ok(Some(state)), Ok(Some(attempts)), Ok(error)) = (row.text(), row.text(), row.int4(), row.text()) else { return };
                if out.len() > 1 {
                    out.push(b',');
                }
                out.extend_from_slice(b"{\"id\":");
                json::str(out, id.as_bytes());
                out.extend_from_slice(b",\"state\":");
                json::str(out, state.as_bytes());
                out.extend_from_slice(b",\"attempts\":");
                json::num(out, attempts.into(), 1);
                out.extend_from_slice(b",\"error\":");
                match error {
                    Some(error) => json::str(out, error.as_bytes()),
                    None => out.extend_from_slice(b"null"),
                }
                out.push(b'}');
            })
            .await
    }
    .await;
    out.push(b']');
    match found {
        Ok(_) => Reply { status: 200, ctype: "application/json", extra: "", body: Body::Out },
        Err(e) => internal(e),
    }
}

/// One more attempt for a delivery that failed for good.
async fn retry(id: &str) -> Reply {
    let again = async {
        let mut db = pg::get().await?;
        let mut job = None;
        db.query("SELECT job FROM events WHERE id = $1", &[Param::Text(id)], |mut row| job = row.int8().ok().flatten()).await?;
        match job {
            Some(job) => jobs::retry(&mut db, job, 1).await,
            None => Ok(false),
        }
    }
    .await;
    match again {
        Ok(true) => text(202, "queued"),
        Ok(false) => text(409, "not a failed delivery"),
        Err(e) => internal(e),
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use mote::{
        client::Wire,
        http,
        rt::Io,
    };
    use std::cell::Cell;

    thread_local!(static RECEIVER_UP: Cell<bool> = Cell::default());

    async fn receiver(r: &Req<'_>, _: &mut Ctx) -> Reply {
        assert_eq!(r.body, BODY.as_bytes(), "the bytes arrive as they were sent");
        if RECEIVER_UP.get() { text(200, "") } else { text(503, "") }
    }

    const BODY: &str = r#"{"id":"evt_1",  "amount": 5}"#;

    async fn connect(port: u16) -> Io {
        loop {
            match client::dial("127.0.0.1", port).await {
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => rt::sleep(Duration::from_millis(1)).await,
                io => return io.unwrap(),
            }
        }
    }

    /// The status and the whole reply.
    async fn send(port: u16, line: &str, headers: &str, body: &str) -> (u16, String) {
        let mut io = connect(port).await;
        let request = format!("{line} HTTP/1.1\r\nhost: x\r\nconnection: close\r\ncontent-length: {}\r\n{headers}\r\n{body}", body.len());
        Wire::write(&mut io, request.as_bytes()).await.unwrap();
        let mut reply = Vec::new();
        while io.read(&mut reply, 2).await.unwrap() > 0 {}
        let reply = String::from_utf8(reply).unwrap();
        (reply[9..12].parse().unwrap(), reply)
    }

    async fn run_at_once(sql: &'static str) -> bool {
        let mut yes = false;
        pg::get().await.unwrap().query(sql, &[], |mut row| yes = row.bool().unwrap() == Some(true)).await.unwrap();
        yes
    }

    #[test]
    fn example() {
        pg::test::run(async |schema| {
            let free = || std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map(|a| a.port());
            let (port, receiver_port) = (free()?, free()?);
            let env = [("APP_HOOK_SECRET", "shared".to_owned())];
            let secret = conf::load_from("APP_", &|name| env.iter().find(|e| e.0 == name).map(|e| e.1.clone().into()), |env| env.secret("HOOK_SECRET")).unwrap();
            let _ = HOOKS.set(Hooks { secret, host: "127.0.0.1", port: receiver_port });
            pg::configure(schema.url().to_owned().leak(), 2);
            pg::migrate(&mut *pg::get().await?, MIGRATIONS).await?;
            let mut worker = jobs::Worker::connect(schema.url(), Duration::from_secs(300)).await?;
            let serve: &'static str = format!("127.0.0.1:{port}").leak();
            rt::spawn(async move { http::serve(serve, &route).await.unwrap() });
            let serve: &'static str = format!("127.0.0.1:{receiver_port}").leak();
            rt::spawn(async move { http::serve(serve, &receiver).await.unwrap() });

            let signature: String = pg::hmac_sha256(b"shared", BODY.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
            let signature = format!("x-signature: sha256={signature}\r\n");
            assert_eq!(send(port, "POST /hooks/events", "", BODY).await.0, 401);
            assert_eq!(send(port, "POST /hooks/events", &signature, &BODY.replace('5', "500")).await.0, 401);
            for _ in 0..2 {
                assert_eq!(send(port, "POST /hooks/events", &signature, BODY).await.0, 202);
            }

            // The receiver is down: the first retry comes after about a second.
            handle(worker.next().await?.unwrap()).await?;
            assert!(run_at_once("SELECT run_at > now() AND run_at <= now() + interval '1 second' FROM _mote_jobs").await);
            let (_, events) = send(port, "GET /api/events", "", "").await;
            assert!(events.ends_with(r#"[{"id":"evt_1","state":"retrying","attempts":1,"error":"the receiver answered 503"}]"#), "{events}");
            assert_eq!(send(port, "POST /api/events/evt_1/retry", "", "").await.0, 409, "it has not failed for good");

            // Skip the waits of the other attempts.
            for _ in 1..ATTEMPTS {
                run_at_once("UPDATE _mote_jobs SET run_at = now() RETURNING true").await;
                handle(worker.next().await?.unwrap()).await?;
            }
            assert!(send(port, "GET /api/events", "", "").await.1.contains(r#""state":"failed","attempts":5"#));

            RECEIVER_UP.set(true);
            assert_eq!(send(port, "POST /api/events/evt_1/retry", "", "").await.0, 202);
            handle(worker.next().await?.unwrap()).await?;
            assert!(send(port, "GET /api/events", "", "").await.1.ends_with(r#"[{"id":"evt_1","state":"delivered","attempts":6,"error":null}]"#));
            Ok(())
        });
        let _ = work; // `handle` in a loop that ends at shutdown
    }
}
```

## PATCH and keyset paging

- **One statement.** For a required column, `coalesce($n, column)`: a missing member is sent as NULL, and `null` in the request is refused. For a column that can be NULL, two parameters: `CASE WHEN $set THEN $value ELSE column END`.
- Refuse unknown and repeated members: a misspelled one would otherwise report success.
- **Page by position, not by offset:** `(created_at, id) < (last seen)`, with an index in the same order. Ask for one row more than the page holds to learn whether there is a next one.
- The cursor is a string the client only hands back.

With [`mote sql`](cli.md#sql), the same statements go into `src/sql/`.

<!-- file: examples/tasks.rs -->
```rust
//! A partial update in one statement, and keyset paging with an opaque cursor.
use mote::{
    http::{Body, Ctx, Reply, Req},
    json::{self, Val},
    log::{self, F},
};
use mote_pg::{self as pg, Error, Param, Row};
use std::borrow::Cow;

const MIGRATIONS: &[(i64, &str)] = &[(
    1,
    "CREATE TABLE tasks (
        id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        title text NOT NULL,
        note text,
        created_at timestamptz NOT NULL DEFAULT now());
     CREATE INDEX tasks_page ON tasks (created_at DESC, id DESC)",
)];

async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply {
    let status = match (r.method, r.path) {
        ("GET", "/api/tasks") => list(r.query, &mut c.out).await,
        ("PATCH", path) => match path.strip_prefix("/api/tasks/").and_then(|id| id.parse().ok()) {
            Some(id) => update(id, r.body, &mut c.out).await,
            None => Ok(404),
        },
        _ => Ok(404),
    };
    let status = status.unwrap_or_else(|e| {
        log::event("error", "request failed", &[("error", F::S(&e.to_string()))]);
        c.out.clear();
        500
    });
    Reply { status, ctype: "application/json", extra: "", body: Body::Out }
}

/// What a PATCH asks for. A member that is absent leaves its column alone; `"note": null` empties it.
#[derive(Default)]
struct Patch<'a> {
    title: Option<Cow<'a, str>>,
    note: Option<Option<Cow<'a, str>>>,
}

/// None for anything else: an unknown or repeated member, a wrong type, `null` for a required column.
fn patch(body: &[u8]) -> Option<Patch<'_>> {
    let mut p = Patch::default();
    json::object(body, |key, value| match (key, value) {
        ("title", Val::Str(s)) if p.title.is_none() && !s.trim().is_empty() && !s.contains('\0') => {
            p.title = Some(s);
            true
        }
        ("note", Val::Str(s)) if p.note.is_none() && !s.contains('\0') => {
            p.note = Some(Some(s));
            true
        }
        ("note", Val::Null) if p.note.is_none() => {
            p.note = Some(None);
            true
        }
        _ => false,
    })?;
    Some(p)
}

async fn update(id: i64, body: &[u8], out: &mut Vec<u8>) -> Result<u16, Error> {
    let Some(p) = patch(body) else { return Ok(400) };
    let title = p.title.as_deref().map_or(Param::Null, Param::Text);
    // Two parameters for a column that can be NULL: whether to set it, and what to.
    let set_note = Param::Bool(p.note.is_some());
    let note = p.note.iter().flatten().next().map_or(Param::Null, |s| Param::Text(s));
    let sql = "UPDATE tasks SET title = coalesce($2, title), note = CASE WHEN $3 THEN $4 ELSE note END
               WHERE id = $1 RETURNING id, title, note, created_at";
    let found = pg::get().await?.query(sql, &[Param::Int8(id), title, set_note, note], |mut row| _ = write(out, &mut row)).await?;
    Ok(if found == 1 { 200 } else { 404 })
}

/// One task as JSON. Returns where it stands in the order of the list.
fn write(out: &mut Vec<u8>, row: &mut Row<'_>) -> Option<(i64, i64)> {
    let (id, title, note, created) = (row.int8().ok()??, row.text().ok()??, row.text().ok()?, row.timestamptz().ok()??);
    out.extend_from_slice(b"{\"id\":");
    json::num(out, id, 1);
    out.extend_from_slice(b",\"title\":");
    json::str(out, title.as_bytes());
    out.extend_from_slice(b",\"note\":");
    match note {
        Some(note) => json::str(out, note.as_bytes()),
        None => out.extend_from_slice(b"null"),
    }
    out.extend_from_slice(b",\"created_at\":");
    json::timestamp(out, &created.to_be_bytes());
    out.push(b'}');
    Some((created, id))
}

/// Opaque to clients: where the last task of a page stands. Paging by position in the order, not by
/// offset, stays fast and neither skips nor repeats when tasks are added meanwhile.
fn cursor((created, id): (i64, i64)) -> String {
    format!("{created:016x}{id:016x}")
}

fn position(cursor: &str) -> Option<(i64, i64)> {
    if cursor.len() != 32 || !cursor.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let part = |s| u64::from_str_radix(s, 16).ok().map(|n| n as i64);
    Some((part(&cursor[..16])?, part(&cursor[16..])?))
}

/// `?limit=20&cursor=...` answers `{"items":[...],"next":"..."}`, newest first; `next` is null at the end.
async fn list(query: &str, out: &mut Vec<u8>) -> Result<u16, Error> {
    let (mut limit, mut after) = (20, None);
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        match pair.split_once('=') {
            Some(("limit", n)) => match n.parse() {
                Ok(n @ 1..=100) => limit = n,
                _ => return Ok(400),
            },
            Some(("cursor", c)) => match position(c) {
                Some(p) => after = Some(p),
                None => return Ok(400),
            },
            _ => return Ok(400),
        }
    }
    let (created, id) = after.map_or((Param::Null, Param::Null), |(c, i)| (Param::TimestampTz(c), Param::Int8(i)));
    // The comparison of pairs uses the index; the first page starts above every row.
    let sql = "SELECT id, title, note, created_at FROM tasks
               WHERE (created_at, id) < (coalesce($1::timestamptz, 'infinity'), coalesce($2::int8, 9223372036854775807))
               ORDER BY created_at DESC, id DESC LIMIT $3";
    out.extend_from_slice(b"{\"items\":[");
    let (mut sent, mut last, mut more) = (0, None, false);
    // One row more than asked for only says that there is a next page.
    pg::get()
        .await?
        .query(sql, &[created, id, Param::Int8(limit + 1)], |mut row| {
            if sent == limit {
                more = true;
                return;
            }
            if sent > 0 {
                out.push(b',');
            }
            last = write(out, &mut row);
            sent += 1;
        })
        .await?;
    out.extend_from_slice(b"],\"next\":");
    match last.filter(|_| more) {
        Some(at) => json::str(out, cursor(at).as_bytes()),
        None => out.extend_from_slice(b"null"),
    }
    out.push(b'}');
    Ok(200)
}

#[test]
fn example() {
    pg::test::run(async |schema| {
        pg::configure(schema.url().to_owned().leak(), 1);
        pg::migrate(&mut *pg::get().await?, MIGRATIONS).await?;
        // Three rows of one instant: the id decides their order.
        pg::get().await?.batch("INSERT INTO tasks (title, note, created_at) VALUES ('a', 'x', '2001-01-01Z'), ('b', NULL, '2001-01-01Z'), ('c', NULL, '2001-01-01Z')").await?;
        let text = |out: &mut Vec<u8>| String::from_utf8(std::mem::take(out)).unwrap();
        let mut out = Vec::new();

        assert_eq!(update(1, br#"{"title":"A"}"#, &mut out).await?, 200);
        assert!(text(&mut out).contains(r#""title":"A","note":"x""#), "an absent member is left alone");
        assert_eq!(update(1, br#"{"note":null}"#, &mut out).await?, 200);
        assert!(text(&mut out).contains(r#""title":"A","note":null"#));
        assert_eq!(update(1, br#"{"note":"y"}"#, &mut out).await?, 200);
        assert!(text(&mut out).contains(r#""title":"A","note":"y""#));
        for bad in [r#"{"title":null}"#, r#"{"titel":"x"}"#, r#"{"note":1}"#, "[]"] {
            assert_eq!(update(1, bad.as_bytes(), &mut out).await?, 400, "{bad}");
        }
        assert_eq!(update(9, b"{}", &mut out).await?, 404);

        out.clear();
        assert_eq!(list("limit=2", &mut out).await?, 200);
        let first = text(&mut out);
        assert!(first.contains(r#""title":"c""#) && first.contains(r#""title":"b""#) && !first.contains(r#""title":"A""#), "{first}");
        let next = first.split_once(r#""next":""#).unwrap().1.trim_end_matches(r#""}"#);
        assert_eq!(list(&format!("limit=2&cursor={next}"), &mut out).await?, 200);
        let second = text(&mut out);
        assert!(second.contains(r#""title":"A""#) && !second.contains(r#""title":"b""#) && second.ends_with(r#""next":null}"#), "{second}");
        for bad in ["limit=0", "limit=101", "cursor=zz", "page=2"] {
            assert_eq!(list(bad, &mut out).await?, 400, "{bad}");
        }
        let _ = route;
        Ok(())
    });
}
```

## Body limits and uploads

- The engine takes bodies up to 1 MB, sent within 10 seconds. `http::serve_with_limits` changes both, for the whole listener. Above the limit the answer is 413, before the app sees the request.
- So a route with a small limit checks `r.body.len()` itself.
- A body is held in memory whole, and a chunked request body is refused (411): the client must send its length.
- **For bigger files**, have the client send numbered parts, or upload straight from the browser to object storage with a presigned URL. Do not raise the limit to hundreds of megabytes.
- The proxy in front has a limit of its own (nginx: 1 MB unless told otherwise).

<!-- file: examples/uploads.rs -->
```rust
//! Body limits, and files bigger than one request should be.
use mote::{
    http::{self, Body, Ctx, Limits, Reply, Req},
    log::{self, F},
};
use mote_pg::{self as pg, Error, Param};
use std::time::Duration;

const MIGRATIONS: &[(i64, &str)] = &[(1, "CREATE TABLE parts (upload text, part int4, bytes bytea NOT NULL, PRIMARY KEY (upload, part))")];

/// The largest body of any route, and the time a client has to send it. The engine answers 413 or 408
/// before the app sees anything. The default is 1 MB in 10 seconds. A body is held in memory whole.
const LIMITS: Limits = Limits { body_bytes: 4 << 20, request_time: Duration::from_secs(30) };
/// What one JSON write of this app may be.
const JSON: usize = 16 << 10;
/// One upload: at most 64 parts of 4 MB.
const PARTS: i32 = 64;

fn text(status: u16, body: &'static str) -> Reply {
    Reply { status, ctype: "text/plain", extra: "", body: Body::Static(body.as_bytes()) }
}

async fn route(r: &Req<'_>, _: &mut Ctx) -> Reply {
    // Every route that writes starts from a small limit; only the upload is allowed the large one.
    if let Some(rest) = r.path.strip_prefix("/api/uploads/")
        && r.method == "PUT"
    {
        return put(rest, r.body).await;
    }
    if r.body.len() > JSON {
        return text(413, "too large");
    }
    match (r.method, r.path) {
        ("POST", "/api/notes") => text(201, "made"),
        _ => text(404, "not found"),
    }
}

/// `PUT /api/uploads/{id}/{part}` with the raw bytes. The client cuts the file, numbers the parts from 0
/// and may send any of them again. Check who owns `id` before this in an app with users.
async fn put(rest: &str, bytes: &[u8]) -> Reply {
    let Some((upload, part)) = rest.split_once('/').and_then(|(u, p)| Some((u, p.parse::<i32>().ok()?))) else { return text(404, "not found") };
    if upload.is_empty() || upload.len() > 64 || !(0..PARTS).contains(&part) {
        return text(400, "bad upload or part");
    }
    match save(upload, part, bytes).await {
        Ok(()) => text(204, ""),
        Err(e) => {
            log::event("error", "upload failed", &[("error", F::S(&e.to_string()))]);
            text(500, "something went wrong")
        }
    }
}

async fn save(upload: &str, part: i32, bytes: &[u8]) -> Result<(), Error> {
    let sql = "INSERT INTO parts (upload, part, bytes) VALUES ($1, $2, $3) ON CONFLICT (upload, part) DO UPDATE SET bytes = excluded.bytes";
    pg::get().await?.query(sql, &[Param::Text(upload), Param::Int4(part), Param::Bytea(bytes)], |_| {}).await?;
    Ok(())
}

/// `http::serve` takes the default limits; this takes the app's own.
async fn serve(listen: &str) -> std::io::Result<()> {
    http::serve_with_limits(listen, LIMITS, &route).await
}

#[test]
fn example() {
    use mote::{client, rt};
    pg::test::run(async |schema| {
        pg::configure(schema.url().to_owned().leak(), 2);
        pg::migrate(&mut *pg::get().await?, MIGRATIONS).await?;
        let port = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        let listen: &'static str = format!("127.0.0.1:{port}").leak();
        rt::spawn(async move { serve(listen).await.unwrap() });

        let status = async |line: &str, body: &[u8]| {
            let io = loop {
                match client::dial("127.0.0.1", port).await {
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => rt::sleep(Duration::from_millis(1)).await,
                    io => break io.unwrap(),
                }
            };
            let mut request = format!("{line} HTTP/1.1\r\nhost: x\r\nconnection: close\r\ncontent-length: {}\r\n\r\n", body.len()).into_bytes();
            request.extend_from_slice(body);
            client::send(io, &request).await.unwrap().status
        };
        assert_eq!(status("POST /api/notes", &[b'x'; 100]).await, 201);
        assert_eq!(status("POST /api/notes", &vec![b'x'; JSON + 1]).await, 413);
        assert_eq!(status("PUT /api/uploads/a1/0", &vec![7; 2 << 20]).await, 204);
        assert_eq!(status("PUT /api/uploads/a1/0", &vec![8; 2 << 20]).await, 204);
        assert_eq!(status("PUT /api/uploads/a1/64", b"x").await, 400);
        let mut size = 0;
        pg::get().await?.query("SELECT sum(length(bytes)) FROM parts WHERE upload = 'a1'", &[], |mut row| size = row.int8().ok().flatten().unwrap_or_default()).await?;
        assert_eq!(size, 2 << 20);
        Ok(())
    });
}
```
