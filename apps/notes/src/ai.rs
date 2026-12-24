//! Relays a streaming answer from an upstream model, as it arrives.
use crate::{fail, internal};
use mote::{client::{self, Response, Wire}, http::{Body, Ctx, Out, Reply, Req}};
use std::io;
fn relay<W: Wire + 'static>(mut up: Response<W>, out: Out) -> Reply {
    Reply { status: 200, ctype: "text/event-stream", extra: "", body: Body::Stream(Box::pin(async move { while let Some(b) = up.next().await? { out.send(b).await? } Ok(()) })) }
}
pub async fn ask(r: &Req<'_>, c: &Ctx) -> Reply {
    let Ok(target) = std::env::var("APP_AI") else { return fail(503, r#"{"error":"no_upstream"}"#) };
    let run = async {
        let (scheme, rest) = target.split_once("://").ok_or(io::ErrorKind::InvalidInput)?;
        let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
        let (name, port) = host.split_once(':').map_or((host, if scheme == "https" { 443 } else { 80 }), |(h, p)| (h, p.parse().unwrap_or(80)));
        let method = if r.body.is_empty() { "GET" } else { "POST" };
        let mut q = format!("{method} /{path} HTTP/1.1\r\nhost: {name}\r\nuser-agent: mote\r\naccept: */*\r\nconnection: close\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n", r.body.len()).into_bytes();
        q.extend_from_slice(r.body);
        #[cfg(feature = "tls")]
        if scheme == "https" { return Ok(relay(client::send(mote_tls::Tls::connect(name, port).await?, &q).await?, c.stream())) }
        Ok::<_, io::Error>(relay(client::send(client::dial(name, port).await?, &q).await?, c.stream()))
    };
    match run.await { Ok(r) => r, Err(e) => { internal(&e); fail(502, r#"{"error":"upstream"}"#) } }
}
