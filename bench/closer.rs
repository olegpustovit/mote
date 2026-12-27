//! A server for bench/closer.py: one short route, and one that holds the loop for 6 ms.
use mote::{http::{self, Body, Ctx, Reply, Req}, rt};

async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply {
    if r.path == "/stall" { std::thread::sleep(std::time::Duration::from_millis(6)) }
    c.out.extend_from_slice(rt::running().to_string().as_bytes());
    Reply { status: 200, ctype: "text/plain", extra: "", body: Body::Out }
}

fn main() -> std::io::Result<()> {
    let listener = std::net::TcpListener::bind(std::env::args().nth(1).expect("listen address"))?;
    rt::loops(2);
    rt::run(async move { http::serve_loops(listener, http::Limits::default(), &route).await.expect("serve") })
}
