# mote-tls

TLS for outgoing calls, on rustls. It is the one heavy dependency, so only apps that call HTTPS add it. Incoming TLS is the reverse proxy's job.

```toml
mote-tls = { git = "https://github.com/olegpustovit/mote", tag = "v0.1.0" }
```

It compiles C code (`ring`): cross-building needs what [cli.md](cli.md#how-mote-build-cross-compiles) says.

## Signatures

```rust
impl Tls {
    pub async fn connect(host: &str, port: u16) -> io::Result<Tls>; // verifies against the Mozilla roots
}
impl mote::client::Wire for Tls {} // so mote::client::send takes it
```

The request is bytes you write yourself: send `host`, a `content-length` for a body, and `connection: close`. Each `connect` is a new connection. See [mote.md](mote.md) for `Response`.

## Example

<!-- file: examples/tls.rs -->
```rust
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
```
