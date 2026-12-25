use mote::{http::{self, Body, Limits, Reply}, rt};
use std::time::Duration;

fn main() -> std::io::Result<()> {
    let addr = std::env::args().nth(1).expect("listen address");
    rt::run(async move {
        http::serve_with_limits(&addr, Limits { body_bytes: 32, request_time: Duration::from_millis(650) }, &async |r, _| {
            if r.path == "/panic" { panic!("the test asked for it") }
            Reply { status: 200, ctype: "text/plain", extra: "", body: Body::Static(b"ok") }
        }).await.expect("serve");
    })
}
