//! The plain page is part of the binary.
use mote::http::{Body, Reply, Req};

pub fn serve(r: &Req) -> Reply {
    if r.path.starts_with("/assets/") {
        return Reply { status: 404, ctype: "text/plain", extra: "", body: Body::Static(b"not found") };
    }
    Reply {
        status: 200,
        ctype: "text/html; charset=utf-8",
        extra: "cache-control: no-cache\r\nx-content-type-options: nosniff\r\n",
        body: Body::Static(include_bytes!("../web/index.html")),
    }
}
