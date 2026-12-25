//! A server with a JSON route and live updates, settings, logging, and the streaming client.
use mote::{
    client, conf,
    http::{self, Body, Ctx, Reply, Req},
    json::{self, Val},
    log::{self, F},
    rt::{self, Topic},
};
use std::{rc::Rc, time::Duration};

// One per process: everything runs on one thread.
thread_local!(static NEWS: Rc<Topic> = Rc::default());

fn reply(status: u16, ctype: &'static str, body: Body) -> Reply {
    Reply { status, ctype, extra: "", body }
}

async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply {
    match (r.method, r.path) {
        ("GET", "/healthz") => reply(200, "text/plain", Body::Static(b"ok")),
        ("POST", "/api/greet") => greet(r, c),
        ("GET", "/api/news") => news(c),
        _ => reply(404, "text/plain", Body::Static(b"not found")),
    }
}

/// Reads a flat JSON object and writes the answer into the reused reply buffer.
fn greet(r: &Req<'_>, c: &mut Ctx) -> Reply {
    let mut name = None;
    let valid = json::object(r.body, |key, value| {
        if let ("name", Val::Str(s)) = (key, value) {
            name = Some(s);
        }
        true // false refuses the whole body
    });
    let (Some(()), Some(name)) = (valid, name) else {
        return reply(400, "application/json", Body::Static(br#"{"error":"name"}"#));
    };
    NEWS.with(|t| t.publish(name.as_bytes()));
    c.out.extend_from_slice(br#"{"hello":"#);
    json::str(&mut c.out, name.as_bytes());
    c.out.push(b'}');
    reply(200, "application/json", Body::Out)
}

/// Server-sent events: the newest name after each greeting. A slow client skips to the latest.
fn news(c: &Ctx) -> Reply {
    let (out, topic) = (c.stream(), NEWS.with(Rc::clone));
    let mut seen = topic.seq();
    let stream = Body::Stream(Box::pin(async move {
        out.send(b": ready\n\n").await?;
        // None when the client leaves or the app is stopping.
        while let Some(name) = topic.next(&mut seen, &out).await {
            let mut event = b"data: ".to_vec();
            json::str(&mut event, &name);
            event.extend_from_slice(b"\n\n");
            out.send(&event).await?;
        }
        Ok(())
    }));
    reply(200, "text/event-stream", stream)
}

/// An outbound request. The body arrives piece by piece, which is how AI answers are relayed.
/// One read may take a minute or two, so the caller chooses how long all of it may take, and how large it may be.
async fn fetch(port: u16, request: &str) -> std::io::Result<(u16, String)> {
    rt::timeout(Duration::from_secs(20), exchange(port, request)).await?
}

async fn exchange(port: u16, request: &str) -> std::io::Result<(u16, String)> {
    let io = client::dial("127.0.0.1", port).await?;
    let mut response = client::send(io, request.as_bytes()).await?.limit(1 << 20);
    let mut body = Vec::new();
    while let Some(piece) = response.next().await? {
        body.extend_from_slice(piece);
    }
    Ok((response.status, String::from_utf8_lossy(&body).into_owned()))
}

#[test]
fn example() {
    // As an app's main does it, except that the port is a free one.
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let listen = conf::load_from("APP_", &|_| Some(format!("127.0.0.1:{port}").into()), |env| {
        env.text_or("LISTEN", "127.0.0.1:8080")
    })
    .unwrap();

    let answer = Rc::new(std::cell::RefCell::new(None));
    let got = answer.clone();
    rt::run(async move {
        rt::spawn(async move {
            if let Err(e) = http::serve(listen, &route).await {
                log::event("error", "fatal", &[("error", F::S(&e.to_string()))]);
            }
        });
        let post = "POST /api/greet HTTP/1.1\r\nhost: x\r\ncontent-length: 14\r\n\r\n{\"name\":\"Ada\"}";
        let result = loop {
            match fetch(port, post).await {
                // The server task has not started listening yet.
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => rt::sleep(Duration::from_millis(1)).await,
                result => break result,
            }
        };
        *got.borrow_mut() = Some(result);
        // SAFETY: rt::run blocks SIGTERM on this thread and takes it as the order to stop.
        unsafe { libc::raise(libc::SIGTERM) };
    })
    .unwrap();

    let (status, body) = answer.borrow_mut().take().unwrap().unwrap();
    assert_eq!((status, body.as_str()), (200, r#"{"hello":"Ada"}"#));
}
