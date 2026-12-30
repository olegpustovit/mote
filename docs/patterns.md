# Patterns

What small apps need again and again. Each example is complete and run by the tests. Copy it, then change it. Where a route reads a session cookie, add the two checks of [mote-auth](mote-auth.md) first.

- [Relaying an AI answer](#relaying-an-ai-answer)
- [Signed webhooks](#signed-webhooks)
- [Jobs with a state the user sees](#jobs-with-a-state-the-user-sees)
- [PATCH and keyset paging](#patch-and-keyset-paging)
- [Body limits and uploads](#body-limits-and-uploads)
- [Files of any size](#files-of-any-size)
- [Many viewers, one document each](#many-viewers-one-document-each)

Authenticate and authorize before writing or starting outbound work. Keep secrets out of URLs and logs. Verify webhook signatures on the raw bytes before trusting any fields. Deduplicate deliveries using the event ID from the signed body. Acknowledge only after the write or durable job commits. Keep the claimed payload unchanged if forwarding it with its signature. A job can run more than once. Keep uploads and downstream waits bounded, and change a stored file by atomic replacement. Never overwrite bytes in a file people may be downloading. For streaming, keep no database connection while waiting on a browser or upstream. End the work on disconnect or shutdown. Only promise saved work after it commits. For retries of partial updates and offline edits, bind each receipt to the authenticated owner, record and payload.

<!-- section: relay | Check provider status, stream and save an answer, and cancel it on disconnect. -->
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
mote-tls = { git = "https://github.com/olegpustovit/mote", tag = "v0.5.1", optional = true }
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

    async fn ask(at: std::net::SocketAddr) -> Io {
        let io = loop {
            match client::dial(&at.ip().to_string(), at.port()).await {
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
            let at = mote::test::address();
            let listen: &'static str = at.to_string().leak();
            rt::spawn(async move { serve(listen).await.unwrap() });

            let reply = read_to(&ask(at).await, "\r\n0\r\n\r\n").await;
            for event in ["data: \"Caf\u{e9}\"\n\n", "data: \"\\nau lait\"\n\n", "event: done"] {
                assert!(reply.contains(event), "{reply}");
            }
            let mut saved = String::new();
            pg::get().await?.query("SELECT answer FROM answers", &[], |mut row| saved = row.text().ok().flatten().unwrap_or_default().to_owned()).await?;
            assert_eq!(saved, "Caf\u{e9}\nau lait");

            for _ in 0..2 {
                assert!(read_to(&ask(at).await, "failed").await.starts_with("HTTP/1.1 502"));
            }

            let browser = ask(at).await;
            hear(&news).await;
            drop(browser); // the browser leaves before the provider has answered
            hear(&news).await;

            let browser = ask(at).await;
            read_to(&browser, "\"one\"").await;
            drop(browser); // the browser leaves in the middle of an answer
            hear(&news).await;
            fake.join().unwrap();
            Ok(())
        });
    }
}
```

<!-- section: webhooks | Verify a webhook on raw bytes and make replay safe. -->
## Signed webhooks

- **Verify the HMAC over the raw body, before parsing it**, comparing every byte.
- **Take the event's ID from the signed body.** Anyone who saw one delivery could change an ID in a header.
- **Insert the event and enqueue its delivery in one transaction**, with `ON CONFLICT DO NOTHING` on the ID. Answer 202 after the commit, also for a repeat.
- **Keep the bytes as they came** and deliver those, so the receiver can verify the same signature.
- Delivery is at least once. The lease must outlast the slowest attempt.

The complete example, receipt and delivery by a job, is in `mote docs patterns jobs`.

<!-- section: jobs | Track a durable job and its retries in the UI; the complete signed webhook example. -->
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

/// Spawn once at startup, with `jobs::Worker::new(Duration::from_secs(300))`.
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

    async fn connect(at: std::net::SocketAddr) -> Io {
        loop {
            match client::dial(&at.ip().to_string(), at.port()).await {
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => rt::sleep(Duration::from_millis(1)).await,
                io => return io.unwrap(),
            }
        }
    }

    /// The status and the whole reply.
    async fn send(at: std::net::SocketAddr, line: &str, headers: &str, body: &str) -> (u16, String) {
        let mut io = connect(at).await;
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
            let (app, receiving) = (mote::test::address(), mote::test::address());
            let env = [("APP_HOOK_SECRET", "shared".to_owned())];
            let secret = conf::load_from("APP_", &|name| env.iter().find(|e| e.0 == name).map(|e| e.1.clone().into()), |env| env.secret("HOOK_SECRET")).unwrap();
            let _ = HOOKS.set(Hooks { secret, host: receiving.ip().to_string().leak(), port: receiving.port() });
            pg::configure(schema.url().to_owned().leak(), 2);
            pg::migrate(&mut *pg::get().await?, MIGRATIONS).await?;
            let mut worker = jobs::Worker::new(Duration::from_secs(300))?;
            let serve: &'static str = app.to_string().leak();
            rt::spawn(async move { http::serve(serve, &route).await.unwrap() });
            let serve: &'static str = receiving.to_string().leak();
            rt::spawn(async move { http::serve(serve, &receiver).await.unwrap() });

            let signature: String = pg::hmac_sha256(b"shared", BODY.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
            let signature = format!("x-signature: sha256={signature}\r\n");
            assert_eq!(send(app, "POST /hooks/events", "", BODY).await.0, 401);
            assert_eq!(send(app, "POST /hooks/events", &signature, &BODY.replace('5', "500")).await.0, 401);
            for _ in 0..2 {
                assert_eq!(send(app, "POST /hooks/events", &signature, BODY).await.0, 202);
            }

            // The receiver is down: the first retry comes after about a second.
            handle(worker.next().await?.unwrap()).await?;
            assert!(run_at_once("SELECT run_at > now() AND run_at <= now() + interval '1 second' FROM _mote_jobs").await);
            let (_, events) = send(app, "GET /api/events", "", "").await;
            assert!(events.ends_with(r#"[{"id":"evt_1","state":"retrying","attempts":1,"error":"the receiver answered 503"}]"#), "{events}");
            assert_eq!(send(app, "POST /api/events/evt_1/retry", "", "").await.0, 409, "it has not failed for good");

            // Skip the waits of the other attempts.
            for _ in 1..ATTEMPTS {
                run_at_once("UPDATE _mote_jobs SET run_at = now() RETURNING true").await;
                handle(worker.next().await?.unwrap()).await?;
            }
            assert!(send(app, "GET /api/events", "", "").await.1.contains(r#""state":"failed","attempts":5"#));

            RECEIVER_UP.set(true);
            assert_eq!(send(app, "POST /api/events/evt_1/retry", "", "").await.0, 202);
            handle(worker.next().await?.unwrap()).await?;
            assert!(send(app, "GET /api/events", "", "").await.1.ends_with(r#"[{"id":"evt_1","state":"delivered","attempts":6,"error":null}]"#));
            Ok(())
        });
        let _ = work; // `handle` in a loop that ends at shutdown
    }
}
```

<!-- section: patch | Apply partial updates and page through a stable sort key. -->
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

<!-- section: uploads | Choose per-route limits and stream the body to another service. -->
## Body limits and uploads

- The engine takes bodies up to 1 MB, sent within 10 seconds. `http::serve_with_limits` changes both, for the whole listener. Above the limit the answer is 413, before the app sees the request.
- So a route with a small limit checks `r.body.len()` itself.
- A body is held in memory whole, and a chunked request body is refused (411): the client must send its length.
- **For bigger files**, stream the body: see [Files of any size](#files-of-any-size). Or have the client send numbered parts, as below, which survive a lost connection. Do not raise this limit to hundreds of megabytes.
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
        let at = mote::test::address();
        let listen: &'static str = at.to_string().leak();
        rt::spawn(async move { serve(listen).await.unwrap() });

        let status = async |line: &str, body: &[u8]| {
            let io = loop {
                match client::dial(&at.ip().to_string(), at.port()).await {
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

<!-- section: files | Stream files to disk, commit atomically and serve downloads. -->
## Files of any size

With `upload::serve` a route says from the head of a request whether it reads the body itself. Then nothing is taken from the socket before the handler asks, and a file of 5 GB needs as little memory as one of 50 KB. [mote-files](mote-files.md) puts the pieces on the disk and serves them.

- **Check who asks before reading.** A reply that comes before the end of the body ends the connection, and the client gets it.
- **Never use a name from the client as a path.** Name the file by an id of yours and keep `clean_name(name)` in the database.
- **Never show a user's file as a page of your site**: `Show::Download` is safe for everything, `Show::Inline` only for types that cannot run scripts.
- Return the error of a read or write to `upload::status`: 408, 413 and 507 tell the user what to do.
- **An upload that is cut off cannot be continued.** If your users have bad connections and big files, send numbered parts instead. Downloads do continue, by `Range`.
- **nginx** needs `client_max_body_size`, and `proxy_request_buffering off` or room for every upload on its own disk. While it buffers, the browser's progress reaches 100% before the app has seen a byte. **Caddy** needs nothing.
- Object storage: `upload::relay` keeps the key on the server. A presigned URL that the browser uses directly saves the traffic.

<!-- file: examples/files.rs -->
```rust
//! Files of any size: uploads and HTML forms to disk, downloads that resume, and a backup sent on to object storage.
use mote::{
    client,
    http::{Body, Ctx, Reply, Req},
    log::{self, F},
    upload::{self, Limits, Take},
};
use mote_files::{
    Dir, Save, Show, clean_name,
    form::{self, Form},
};
use mote_pg::{self as pg, Param};
use std::{io, sync::OnceLock};

const MIGRATIONS: &[(i64, &str)] = &[(
    1,
    "CREATE TABLE files (id bigint GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, name text NOT NULL, bytes int8 NOT NULL, sha256 bytea NOT NULL)",
)];

const LARGEST: u64 = 5 << 30;
/// Opened at startup, so that a missing directory stops the app then: `Dir::open("/var/lib/app/files")`.
static FILES: OnceLock<Dir> = OnceLock::new();
/// Host and port of the storage service. For https, pass `mote_tls::Tls::connect(..)` to `relay` instead of `dial`.
static STORAGE: OnceLock<(&str, u16)> = OnceLock::new();

fn text(status: u16, body: &'static str) -> Reply {
    Reply { status, ctype: "text/plain", extra: "", body: Body::Static(body.as_bytes()) }
}

/// Decided from the head: these routes read the body themselves, all others get it in `r.body`.
fn take(r: &Req<'_>) -> Take {
    match (r.method, r.path) {
        ("POST", "/api/files" | "/api/forms") | ("PUT", "/api/backup") => Take::Stream(LARGEST),
        _ => Take::Whole(64 << 10),
    }
}

async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply {
    // Who may do this is checked here, before a byte of the body is asked for. A browser with a session cookie
    // needs `same_origin` too: see mote-auth.md.
    let result = match (r.method, r.path) {
        ("POST", "/api/files") => store(r, c).await,
        ("POST", "/api/forms") => form(r, c).await,
        ("GET" | "HEAD", path) if path.starts_with("/api/files/") => fetch(&path[11..], r, c).await,
        ("PUT" | "GET", "/api/backup") => backup(r, c).await,
        _ => return text(404, "not found"),
    };
    result.unwrap_or_else(|e| {
        let status = upload::status(&e);
        if status >= 500 {
            log::event("error", "file request failed", &[("error", F::S(&e.to_string()))]);
        }
        text(
            status,
            match status {
                408 => "too slow",
                413 => "too large",
                507 => "the disk is full",
                500 => "something went wrong",
                _ => "the upload did not arrive whole",
            },
        )
    })
}

fn failed(e: pg::Error) -> io::Error {
    io::Error::other(e.to_string())
}

/// The raw bytes as the body, the name in `x-file-name`, percent-encoded because headers are ASCII.
async fn store(r: &Req<'_>, c: &mut Ctx) -> io::Result<Reply> {
    let name = decoded(r.header("x-file-name").unwrap_or(""));
    // Fails with 507 before the client has sent anything if it would not fit.
    let mut file = FILES.get().unwrap().create(c.upload.len()).await?.hashed();
    file.copy(&mut c.upload).await?;
    let id = keep(file, &name).await?;
    c.out.extend_from_slice(id.to_string().as_bytes());
    Ok(Reply { status: 201, ctype: "text/plain", extra: "", body: Body::Out })
}

/// The file on disk is named by its id, never by the user. Only the row makes it visible, so a crash between
/// the two steps leaves at most a file that nothing refers to.
async fn keep(file: Save, name: &str) -> io::Result<i64> {
    let mut id = 0;
    pg::get().await.map_err(failed)?.query("SELECT nextval(pg_get_serial_sequence('files', 'id'))", &[], |mut row| id = row.int8().ok().flatten().unwrap_or(0)).await.map_err(failed)?;
    let saved = file.commit(&id.to_string()).await?;
    let hash = saved.sha256.unwrap_or_default();
    let row = [Param::Int8(id), Param::Text(&clean_name(name)), Param::Int8(saved.bytes as i64), Param::Bytea(&hash)];
    pg::get().await.map_err(failed)?.query("INSERT INTO files (id, name, bytes, sha256) VALUES ($1, $2, $3, $4)", &row, |_| {}).await.map_err(failed)?;
    Ok(id)
}

/// `<form method="post" enctype="multipart/form-data">` with any number of files.
async fn form(r: &Req<'_>, c: &mut Ctx) -> io::Result<Reply> {
    let Some(mut form) = Form::new(r, &mut c.upload, form::Limits::default()) else { return Ok(text(415, "send a form")) };
    while let Some(part) = form.next().await? {
        match part.file_name {
            // No file was chosen.
            Some(name) if name.is_empty() => {}
            Some(name) => {
                let mut file = FILES.get().unwrap().create(None).await?.hashed();
                while let Some(piece) = form.read().await? {
                    file.write(piece).await?;
                }
                keep(file, &name).await?;
            }
            None => {
                let _value = form.text(1000).await?;
            }
        }
    }
    Ok(Reply { status: 303, ctype: "text/plain", extra: "location: /files\r\n", body: Body::Static(b"") })
}

/// Ranges, `If-None-Match` and HEAD are handled by `reply`. A user's file is always a download, never a page of this site.
async fn fetch(id: &str, r: &Req<'_>, c: &mut Ctx) -> io::Result<Reply> {
    let Ok(number) = id.parse::<i64>() else { return Ok(text(404, "not found")) };
    let mut name = None;
    pg::get().await.map_err(failed)?.query("SELECT name FROM files WHERE id = $1", &[Param::Int8(number)], |mut row| name = row.text().ok().flatten().map(str::to_owned)).await.map_err(failed)?;
    let Some(name) = name else { return Ok(text(404, "not found")) };
    Ok(FILES.get().unwrap().reply(r, c, &number.to_string(), Show::Download(&name)).await)
}

/// Both directions through this app, a piece at a time. S3 and its kin want the length first, so an upload without one is refused.
/// `path` would be a presigned URL's path and query.
async fn backup(r: &Req<'_>, c: &mut Ctx) -> io::Result<Reply> {
    if c.upload.len().is_none() {
        return Ok(text(411, "state the length"));
    }
    let (host, port) = *STORAGE.get().unwrap();
    let head = format!("{} /bucket/backup HTTP/1.1\r\nhost: {host}\r\nconnection: close\r\n", r.method);
    let answer = match client::dial(host, port).await {
        Ok(service) => upload::relay(service, head.as_bytes(), &mut c.upload).await,
        Err(e) => Err(e),
    };
    match answer {
        Ok(answer) => Ok(Reply { status: answer.status, ctype: "application/octet-stream", extra: "", body: Body::Stream(upload::hand_back(c, answer)) }),
        // The browser's fault, or the service's?
        Err(e) => match c.upload.error() {
            Some(e) => Err(e),
            None => {
                log::event("error", "storage failed", &[("error", F::S(&e.to_string()))]);
                Ok(text(502, "storage does not answer"))
            }
        },
    }
}

fn decoded(s: &str) -> String {
    let (mut out, mut b) = (Vec::new(), s.bytes());
    while let Some(c) = b.next() {
        let hex = |c: Option<u8>| (c? as char).to_digit(16);
        out.push(if c == b'%' { (hex(b.next()).unwrap_or(2) * 16 + hex(b.next()).unwrap_or(0)) as u8 } else { c });
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Instead of `http::serve`.
async fn serve(listen: &str) -> io::Result<()> {
    upload::serve(listen, Limits::default(), take, &route).await
}

#[test]
fn example() {
    use mote::rt;
    use std::time::Duration;
    let place = std::env::temp_dir().join(format!("mote-doc-files-{}", std::process::id()));
    std::fs::create_dir_all(&place).unwrap();
    let _ = FILES.set(Dir::open(&place).unwrap());
    let there = place.clone();
    pg::test::run(async move |schema| {
        pg::configure(schema.url().to_owned().leak(), 2);
        pg::migrate(&mut *pg::get().await?, MIGRATIONS).await?;
        let (app, storage) = (mote::test::address(), mote::test::address());
        let _ = STORAGE.set((storage.ip().to_string().leak(), storage.port()));
        rt::spawn(async move { serve(app.to_string().leak()).await.unwrap() });
        // A storage service that answers with what it was sent.
        rt::spawn(async move {
            mote::http::serve(storage.to_string().leak(), &async |r: &Req<'_>, c: &mut Ctx| {
                c.out.extend_from_slice(if r.method == "PUT" { r.body } else { b"the backup" });
                Reply { status: 200, ctype: "text/plain", extra: "", body: Body::Out }
            })
            .await
            .unwrap()
        });
        let ask = async |head: &str, body: &[u8]| {
            let io = loop {
                match client::dial(&app.ip().to_string(), app.port()).await {
                    Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => rt::sleep(Duration::from_millis(1)).await,
                    io => break io.unwrap(),
                }
            };
            let mut request = format!("{head}\r\nhost: x\r\nconnection: close\r\ncontent-length: {}\r\n\r\n", body.len()).into_bytes();
            request.extend_from_slice(body);
            let mut answer = client::send(io, &request).await.unwrap();
            let (mut all, disposition) = (Vec::new(), answer.header("content-disposition").map(str::to_owned));
            while let Some(piece) = answer.next().await.unwrap() {
                all.extend_from_slice(piece);
            }
            (answer.status, all, disposition)
        };
        let photo: Vec<u8> = (0..300_000u32).map(|i| (i.wrapping_mul(i) >> 7) as u8).collect();
        let (status, id, _) = ask("POST /api/files HTTP/1.1\r\nx-file-name: ..%2Fsummer%20%F0%9F%8C%9E.jpg", &photo).await;
        assert_eq!((status, &id[..]), (201, &b"1"[..]));
        let (status, back, disposition) = ask("GET /api/files/1 HTTP/1.1", b"").await;
        assert_eq!((status, back == photo), (200, true));
        assert_eq!(disposition.unwrap(), "attachment; filename=\"summer _.jpg\"; filename*=UTF-8''summer%20%F0%9F%8C%9E.jpg");
        assert_eq!(ask("GET /api/files/1 HTTP/1.1\r\nrange: bytes=100-199", b"").await.1, &photo[100..200]);
        assert_eq!(ask("GET /api/files/..%2f1 HTTP/1.1", b"").await.0, 404);
        let body = b"--b\r\ncontent-disposition: form-data; name=\"note\"\r\n\r\nhi\r\n--b\r\ncontent-disposition: form-data; name=\"f\"; filename=\"a.txt\"\r\n\r\nin a form\r\n--b--\r\n";
        assert_eq!(ask("POST /api/forms HTTP/1.1\r\ncontent-type: multipart/form-data; boundary=b", body).await.0, 303);
        assert_eq!(ask("GET /api/files/2 HTTP/1.1", b"").await.1, b"in a form");
        assert_eq!(ask("PUT /api/backup HTTP/1.1", &photo).await.1, photo);
        assert_eq!(ask("GET /api/backup HTTP/1.1", b"").await.1, b"the backup");
        assert_eq!(std::fs::read_dir(&there)?.count(), 2);
        Ok(())
    });
    std::fs::remove_dir_all(place).unwrap();
}
```

In the browser, with progress and a way to stop:

<!-- file: examples/upload.tsx -->
```tsx
import { useEffect, useRef, useState } from "react";

type State =
  | { step: "idle" }
  | { step: "sending"; percent: number }
  | { step: "storing" }
  | { step: "done"; id: string }
  | { step: "failed"; why: string };

const WHY: Record<number, string> = {
  408: "The connection is too slow.",
  413: "The file is too large.",
  503: "Too many uploads at the moment. Try again in a minute.",
  507: "There is no room for this file.",
};

/** One file as the raw request body. `fetch` cannot report how much was sent, so this is an XMLHttpRequest. */
function send(file: File, onState: (state: State) => void): () => void {
  const request = new XMLHttpRequest();
  request.open("POST", "/api/files");
  request.setRequestHeader("content-type", "application/octet-stream");
  request.setRequestHeader("x-file-name", encodeURIComponent(file.name));
  request.upload.onprogress = (e) => onState({ step: "sending", percent: Math.floor((100 * e.loaded) / Math.max(e.total, 1)) });
  // All sent. The server still writes it to the disk, and a buffering proxy only now begins to pass it on.
  request.upload.onload = () => onState({ step: "storing" });
  request.onload = () =>
    onState(request.status === 201 ? { step: "done", id: request.responseText } : { step: "failed", why: WHY[request.status] ?? "The upload failed." });
  request.onerror = () => onState({ step: "failed", why: "The connection was lost." });
  request.onabort = () => onState({ step: "idle" });
  request.send(file);
  return () => request.abort();
}

export function Upload({ onDone }: { onDone?: (id: string) => void }) {
  const [state, setState] = useState<State>({ step: "idle" });
  const cancel = useRef<(() => void) | null>(null);
  // Leaving the page stops the upload.
  useEffect(() => () => cancel.current?.(), []);
  const busy = state.step === "sending" || state.step === "storing";

  function choose(file: File | undefined) {
    if (!file) return;
    setState({ step: "sending", percent: 0 });
    cancel.current = send(file, (next) => {
      setState(next);
      if (next.step === "done") onDone?.(next.id);
    });
  }

  return (
    <div>
      <input
        type="file"
        aria-label="File"
        disabled={busy}
        onChange={(e) => {
          choose(e.target.files?.[0]);
          e.target.value = ""; // so that the same file can be chosen again
        }}
      />
      {state.step === "sending" && <progress aria-label="Sent" max={100} value={state.percent} />}
      {state.step === "storing" && <span role="status">Storing…</span>}
      {busy && <button onClick={() => cancel.current?.()}>Cancel</button>}
      {state.step === "done" && <a href={`/api/files/${state.id}`}>Download</a>}
      {state.step === "failed" && <p role="alert">{state.why}</p>}
    </div>
  );
}
```

<!-- section: viewers | Share one revision query across streams that each watch one document. -->
## Many viewers, one document each

This example serves on one loop. Start `rt::spawn(forward(Feed::new(CHANNEL)))` once after configuring PostgreSQL. The driver holds one dedicated listening connection even when no documents are watched. There are no database reads while it waits for a hint. Advance the document revision on every update. Use fresh IDs for new documents. Inserts, updates and deletes call `tx.notify` in the same transaction as the write. Check a viewer's authorization before opening the stream and on each document read.

Every hint leads to one query for the IDs currently watched. A changed revision or deletion sends an event only to viewers of that document. Several notifications can arrive as one, so the query covers the whole set of watched IDs. When the feed reconnects it sends an empty hint. The driver reloads the whole set and tells all its current viewers to refresh. A failed read is retried after a delay. PostgreSQL connections and map borrows are released before sending anything to a browser.

Register a viewer and capture the topic's sequence before sending its initial event. The browser reads the current document on that event and every later event. If the viewer joins after the driver's query, it still gets its own initial read. For an ID already in the query, any publication after registration remains visible to `Topic::next`. The last viewer drops the map entry and its topic. On disconnect the stream future is dropped, and on shutdown `Changes::next` and `Topic::next` return `None`.

<!-- file: examples/watched_documents.rs -->
```rust
//! One loop, one Feed subscriber, one Topic per watched document.
use mote::{client, http::{self, Body, Ctx, Reply, Req}, log, rt::{self, Topic}};
use mote_pg::{self as pg, Error, Feed, Param, Pg};
use std::{cell::{Cell, RefCell}, collections::BTreeMap, net::{SocketAddr, TcpListener}, rc::Rc, time::Duration};

#[derive(Default)]
struct Entry {
    viewers: usize,
    topic: Rc<Topic>,
    revision: Option<Option<i64>>, // unknown, absent, or present at this revision
}
thread_local!(static WATCHED: RefCell<BTreeMap<i64, Entry>> = const { RefCell::new(BTreeMap::new()) });

struct Watch { id: i64, topic: Rc<Topic> }
impl Watch {
    fn new(id: i64) -> Self {
        let topic = WATCHED.with_borrow_mut(|map| {
            let entry = map.entry(id).or_default();
            entry.viewers += 1;
            entry.topic.clone()
        });
        Self { id, topic }
    }
}
impl Drop for Watch {
    fn drop(&mut self) {
        WATCHED.with_borrow_mut(|map| {
            let entry = map.get_mut(&self.id).unwrap();
            entry.viewers -= 1;
            if entry.viewers == 0 { map.remove(&self.id); }
        });
    }
}

fn events(id: i64, c: &Ctx) -> Reply {
    let watch = Watch::new(id);
    let mut seen = watch.topic.seq();
    let out = c.stream();
    let body = Body::Stream(Box::pin(async move {
        out.send(b"data: reload\n\n").await?; // The browser reads the current document after subscribing.
        while watch.topic.next(&mut seen, &out).await.is_some() {
            out.send(b"data: reload\n\n").await?;
        }
        Ok(())
    }));
    Reply { status: 200, ctype: "text/event-stream", extra: "", body }
}

async fn read_revisions() -> Result<BTreeMap<i64, Option<i64>>, Error> {
    let ids = WATCHED.with_borrow(|map| map.keys().copied().collect::<Vec<_>>());
    let mut revisions: BTreeMap<_, _> = ids.iter().map(|&id| (id, None)).collect();
    if ids.is_empty() { return Ok(revisions); }
    let mut db = pg::get().await?;
    db.query("SELECT id, revision FROM documents WHERE id = ANY($1)", &[Param::Int8Array(&ids)], |mut row| {
        revisions.insert(row.int8().unwrap().unwrap(), row.int8().unwrap());
    }).await?;
    Ok(revisions)
}

fn publish(revisions: BTreeMap<i64, Option<i64>>, reload_all: bool) {
    WATCHED.with_borrow_mut(|map| {
        for (id, revision) in revisions {
            if let Some(entry) = map.get_mut(&id) {
                if reload_all || entry.revision != Some(revision) { entry.topic.publish(b"reload"); }
                entry.revision = Some(revision);
            }
        }
    });
}

async fn forward(feed: Feed) {
    let mut changes = feed.subscribe();
    while let Some(hint) = changes.next().await {
        // Refresh on every hint. After reconnect, invalidate even if the versions look unchanged.
        while !rt::draining() {
            match read_revisions().await {
                Ok(revisions) => { publish(revisions, hint.is_empty()); break; }
                Err(_) => {
                    log::event("error", "cannot read document revisions", &[]);
                    // Retry a failed refresh. There is no periodic read while the feed is quiet.
                    rt::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    }
}

async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply {
    match (r.method, r.path.strip_prefix("/events/").and_then(|id| id.parse().ok())) {
        ("GET", Some(id)) => events(id, c),
        _ => Reply { status: 404, ctype: "text/plain", extra: "", body: Body::Static(b"not found") },
    }
}

#[test]
fn a_viewer_can_join_after_the_query() {
    pg::test::run(async |schema| {
        setup(schema).await?;
        let at = serve()?;
        let mut first = open_events(at, 1).await?;
        reload_event(&mut first).await?;
        let revisions = read_revisions().await?;
        assert_eq!(revisions, [(1, Some(1))].into());

        let mut late = open_events(at, 1).await?;
        let mut new_id = open_events(at, 2).await?;
        reload_event(&mut late).await?;
        reload_event(&mut new_id).await?; // The new ID has its initial reload even though the query missed it.
        publish(revisions, false);
        reload_event(&mut first).await?;
        reload_event(&mut late).await?;
        Ok(())
    });
}

#[test]
fn changes_to_two_documents_and_reconnect_reach_viewers() {
    pg::test::run(async |schema| {
        let mut db = setup(schema).await?;
        let at = serve()?;
        let mut first = open_events(at, 1).await?;
        let mut second = open_events(at, 2).await?;
        reload_event(&mut first).await?;
        reload_event(&mut second).await?;

        let channel = schema.name().to_owned().leak();
        rt::spawn(forward(Feed::new(channel)));
        // The driver's initial refresh proves the LISTEN is active.
        reload_event(&mut first).await?;
        reload_event(&mut second).await?;
        let mut tx = db.transaction().await?;
        tx.query("UPDATE documents SET revision = revision + 1", &[], |_| {}).await?;
        tx.notify(channel, "1").await?;
        tx.notify(channel, "2").await?;
        tx.commit().await?;
        reload_event(&mut first).await?;
        reload_event(&mut second).await?;

        // Simulate a change whose hint was lost. Close only this test's dedicated listener.
        db.query("DELETE FROM documents WHERE id = 2", &[], |_| {}).await?;
        let listen = format!("LISTEN \"{channel}\"");
        let count = db.query("SELECT pg_terminate_backend(pid, 1000) FROM pg_stat_activity WHERE query = $1",
            &[Param::Text(&listen)], |mut row| assert_eq!(row.bool().unwrap(), Some(true))).await?;
        assert_eq!(count, 1);
        reload_event(&mut first).await?; // An unchanged document also refreshes on reconnect.
        reload_event(&mut second).await?;
        assert_eq!(WATCHED.with_borrow(|map| map[&2].revision), Some(None));
        Ok(())
    });
}

#[test]
fn stream_ends_and_entries_are_removed_at_shutdown() {
    let ended = Rc::new(Cell::new(false));
    let observed = ended.clone();
    rt::run(async move {
        let at = serve().unwrap();
        let mut first = open_events(at, 1).await.unwrap();
        let mut second = open_events(at, 1).await.unwrap();
        reload_event(&mut first).await.unwrap();
        reload_event(&mut second).await.unwrap();
        assert_eq!(WATCHED.with_borrow(|map| map[&1].viewers), 2);
        let _guard = rt::live();
        rt::stop();
        observed.set(matches!(first.next().await, Ok(None)) && matches!(second.next().await, Ok(None)));
    }).unwrap();
    assert!(ended.get());
    assert!(WATCHED.with_borrow(BTreeMap::is_empty));
}

async fn setup(schema: &pg::test::Schema) -> Result<Pg, Error> {
    pg::configure(schema.url().to_owned().leak(), 2);
    let mut db = schema.connect().await?;
    db.batch("CREATE TABLE documents (id bigint PRIMARY KEY, revision bigint NOT NULL); INSERT INTO documents VALUES (1, 1), (2, 1)").await?;
    Ok(db)
}

fn serve() -> std::io::Result<SocketAddr> {
    let at = mote::test::address();
    let listener = TcpListener::bind(at)?;
    rt::spawn(async move { http::serve_on(listener, Default::default(), &route).await.unwrap(); });
    Ok(at)
}

async fn open_events(at: SocketAddr, id: i64) -> std::io::Result<client::Response<rt::Io>> {
    let io = client::dial(&at.ip().to_string(), at.port()).await?;
    let reply = client::send(io, format!("GET /events/{id} HTTP/1.1\r\nhost: localhost\r\n\r\n").as_bytes()).await?;
    assert_eq!(reply.status, 200);
    Ok(reply)
}

async fn reload_event(reply: &mut client::Response<rt::Io>) -> std::io::Result<()> {
    let mut event = Vec::new();
    while !event.ends_with(b"\n\n") {
        event.extend_from_slice(reply.next().await?.expect("stream ended before event"));
    }
    assert_eq!(event, b"data: reload\n\n");
    Ok(())
}
```
