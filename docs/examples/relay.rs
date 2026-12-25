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
