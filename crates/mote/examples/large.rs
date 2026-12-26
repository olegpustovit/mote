//! Small reads next to one rare route that keeps KB of state while it waits, for bench/large.py.
//! Usage: large ADDRESS KB [boxed]
use mote::{http::{self, Body, Ctx, Reply, Req}, rt};
use std::{hint::black_box, time::Duration};

fn main() -> std::io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let addr = args.first().expect("listen address").clone();
    let boxed = args.get(2).is_some_and(|a| a == "boxed");
    match args.get(1).map_or("0", String::as_str) {
        "0" => serve(addr, &route::<0>),
        "1" if boxed => serve(addr, &boxed_route::<{ 1 << 10 }>),
        "1" => serve(addr, &route::<{ 1 << 10 }>),
        "4" if boxed => serve(addr, &boxed_route::<{ 4 << 10 }>),
        "4" => serve(addr, &route::<{ 4 << 10 }>),
        "16" if boxed => serve(addr, &boxed_route::<{ 16 << 10 }>),
        "16" => serve(addr, &route::<{ 16 << 10 }>),
        "64" if boxed => serve(addr, &boxed_route::<{ 64 << 10 }>),
        "64" => serve(addr, &route::<{ 64 << 10 }>),
        other => panic!("no route with {other} KB"),
    }
}

fn serve<H: AsyncFn(&Req<'_>, &mut Ctx) -> Reply>(addr: String, h: &'static H) -> std::io::Result<()> {
    rt::run(async move { http::serve(&addr, h).await.expect("serve") })
}

async fn route<const N: usize>(r: &Req<'_>, c: &mut Ctx) -> Reply {
    if r.path == "/rare" { rare::<N>(c).await } else { other(r, c).await }
}
async fn boxed_route<const N: usize>(r: &Req<'_>, c: &mut Ctx) -> Reply {
    if r.path == "/rare" { Box::pin(rare::<N>(c)).await } else { other(r, c).await }
}

async fn other(r: &Req<'_>, c: &mut Ctx) -> Reply {
    match r.path {
        "/slow" => { rt::sleep(Duration::from_millis(50)).await; text(c, b"slow") }
        #[cfg(feature = "count")]
        "/allocs" => { let n = mote::count::allocations(); text(c, n.to_string().as_bytes()) }
        _ => text(c, b"small"),
    }
}

async fn rare<const N: usize>(c: &mut Ctx) -> Reply {
    let mut state = [0u8; N];
    black_box(&mut state).fill(7);
    rt::sleep(Duration::from_millis(50)).await;
    text(c, if black_box(&state).iter().all(|&b| b == 7) { b"rare" } else { b"lost" })
}

fn text(c: &mut Ctx, b: &[u8]) -> Reply {
    c.out.extend_from_slice(b);
    Reply { status: 200, ctype: "text/plain", extra: "", body: Body::Out }
}
