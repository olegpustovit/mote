//! HTTPS out: the streaming client over `mote_tls::Tls`. Compiled by the tests, not run,
//! because tests use no external network.
use mote::client;
use mote_tls::Tls;

/// Calls `piece` with each part of the answer as it arrives.
pub async fn post(host: &str, path: &str, key: &str, body: &str, mut piece: impl FnMut(&[u8])) -> std::io::Result<u16> {
    let request = format!(
        "POST {path} HTTP/1.1\r\nhost: {host}\r\nauthorization: Bearer {key}\r\n\
         content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    // Certificates are checked against the Mozilla roots built into the binary.
    let tls = Tls::connect(host, 443).await?;
    let mut response = client::send(tls, request.as_bytes()).await?;
    while let Some(part) = response.next().await? {
        piece(part);
    }
    Ok(response.status)
}

#[test]
fn compiles() {
    // A future that is never polled: nothing is sent.
    drop(post("api.example.com", "/v1/chat", "key", "{}", |_| {}));
}
