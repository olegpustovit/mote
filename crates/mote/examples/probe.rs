//! Says how it read each request, for bench/proxies.py: as the reply, and as a line on stdout.
use mote::{http::{self, Body, Reply}, json, rt};
use std::time::Duration;

fn main() -> std::io::Result<()> {
    let addr = std::env::args().nth(1).expect("listen address");
    rt::run(async move {
        http::serve(&addr, &async |r, c| {
            let mut line = b"[".to_vec();
            for part in [r.method, r.path, r.query, r.header("x-id").unwrap_or("-"), r.header("host").unwrap_or("-")] {
                json::str(&mut line, part.as_bytes());
                line.push(b',');
            }
            json::str(&mut line, r.body);
            line.push(b']');
            println!("{}", String::from_utf8_lossy(&line));
            let status = r.path.strip_prefix("/status/").and_then(|s| s.parse().ok()).unwrap_or(200);
            if r.path == "/wait" {
                let stayed = c.while_connected(rt::sleep(Duration::from_millis(700))).await.is_some();
                println!("{}", if stayed { "stayed" } else { "left" });
            }
            if r.path == "/stream" {
                c.header("Cache-Control", "no-store, no-transform");
                let out = c.stream();
                return Reply { status, ctype: "text/plain", extra: "", body: Body::Stream(Box::pin(async move {
                    for _ in 0..3 { out.send(&line).await?; rt::sleep(Duration::from_millis(5)).await; }
                    Ok(())
                })) };
            }
            c.out.extend_from_slice(&line);
            Reply { status, ctype: "text/plain", extra: "", body: Body::Out }
        }).await.expect("serve");
    })
}
