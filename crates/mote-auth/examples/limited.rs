//! One route with a limit per visitor address, for bench/address.py: 200 or 429.
//! limited <address> <header> <from end> [<other proxy>...]
use mote::{http::{self, Body, Ctx, Reply, Req}, rt};
use mote_auth::{Limit, Proxy};
use std::sync::OnceLock;

static LIMIT: OnceLock<Limit> = OnceLock::new();

async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply {
    let status = if LIMIT.get().unwrap().allow(r, c) { 200 } else { 429 };
    Reply { status, ctype: "text/plain", extra: "", body: Body::Static(b"") }
}

fn main() {
    let arg: Vec<String> = std::env::args().skip(1).collect();
    let peers = arg[3..].iter().map(|a| a.parse().unwrap()).collect::<Vec<_>>().leak();
    let proxy = Proxy { header: arg[1].clone().leak(), from_end: arg[2].parse().unwrap(), peers };
    assert!(LIMIT.set(Limit::new(10, 5, proxy)).is_ok());
    rt::run(async move { http::serve(&arg[0], &route).await.unwrap() }).unwrap();
}
