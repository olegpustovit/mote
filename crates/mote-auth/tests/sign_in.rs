//! The public sign-in API over real sockets, against a provider on a loopback port.
mod common;
use mote_auth::{Config, Error, Provider};
use std::{io::{Read, Write}, net::TcpListener, sync::{Arc, Mutex}};

fn b64(data: &str) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let (mut o, mut acc, mut bits) = (String::new(), 0u32, 0);
    for b in data.bytes() { acc = acc << 8 | u32::from(b); bits += 8; while bits >= 6 { bits -= 6; o.push(T[(acc >> bits & 63) as usize] as char) } }
    if bits > 0 { o.push(T[(acc << (6 - bits) & 63) as usize] as char) }
    o
}
fn request(s: &mut std::net::TcpStream) -> String {
    let mut got = Vec::new();
    let mut b = [0; 2048];
    loop {
        let n = s.read(&mut b).unwrap();
        got.extend_from_slice(&b[..n]);
        let text = String::from_utf8_lossy(&got).into_owned();
        let Some((head, body)) = text.split_once("\r\n\r\n") else { assert!(n > 0); continue };
        let length = head.lines().find_map(|l| l.strip_prefix("content-length: ")).map_or(0, |v| v.parse().unwrap());
        if body.len() >= length { return text }
    }
}

#[test]
fn discovery_and_code_exchange_over_http() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let issuer = format!("http://{}", l.local_addr().unwrap());
    let nonce = Arc::new(Mutex::new(String::new()));
    let (iss, n) = (issuer.clone(), nonce.clone());
    let served = std::thread::spawn(move || {
        for path in ["GET /.well-known/openid-configuration HTTP/1.1", "POST /token HTTP/1.1"] {
            let mut s = l.accept().unwrap().0;
            let got = request(&mut s);
            assert!(got.starts_with(path), "{got}");
            let body = if path.starts_with("GET") {
                format!(r#"{{"issuer":"{iss}","authorization_endpoint":"{iss}/authorize","token_endpoint":"{iss}/token"}}"#)
            } else {
                let claims = format!(r#"{{"iss":"{iss}","aud":"app","exp":4000000000,"sub":"u","nonce":"{}"}}"#, n.lock().unwrap());
                format!(r#"{{"id_token":"{}.{}.sig"}}"#, b64("{}"), b64(&claims))
            };
            // The token reply is chunked, as many providers send it.
            let reply = if path.starts_with("GET") { format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n{body}", body.len()) }
                else { format!("HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n", body.len()) };
            s.write_all(reply.as_bytes()).unwrap();
        }
    });
    common::run(async move {
        let p = Provider::new(Config { issuer: issuer.clone(), client_id: "app".into(), client_secret: Some("s".into()), redirect_uri: "http://localhost/cb".into() }).unwrap();
        // Every request of an app takes as much memory as its largest route.
        let sizes = (size_of_val(&p.begin()), size_of_val(&p.finish("", None)));
        assert!(sizes.0 < 2048 && sizes.1 < 2048, "{sizes:?}");
        let begin = p.begin().await.unwrap();
        let after = |name: &str| begin.location.split_once(name).unwrap().1.split('&').next().unwrap().to_owned();
        *nonce.lock().unwrap() = after("&nonce=");
        let cookie = begin.cookie.split(';').next().unwrap();
        let who = p.finish(&format!("code=c&state={}", after("&state=")), Some(cookie)).await.unwrap();
        assert_eq!((who.subject(), who.issuer()), ("u", issuer.as_str()));
        assert!(matches!(p.finish("code=c&state=x", Some(cookie)).await, Err(Error::Flow(_))));
    });
    served.join().unwrap();
}
