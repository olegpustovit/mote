# mote-tls

TLS for outgoing calls, on rustls. It is the one heavy dependency, so only apps that call HTTPS add it. Incoming TLS is the reverse proxy's job.

```toml
mote-tls = { git = "https://github.com/olegpustovit/mote", tag = "v0.7.0" }
```

It compiles C code (`ring`): cross-building needs what [cli.md](cli.md#mote-build) says.

## Signatures

```rust
impl Tls {
    pub async fn connect(host: &str, port: u16) -> io::Result<Tls>; // verifies against the Mozilla roots
    pub async fn over(io: mote::rt::Io, server_name: &str) -> io::Result<Tls>;
}
impl mote::client::Wire for Tls {} // so mote::client::send takes it
```

The request is bytes you write yourself: send `host` and a `content-length` for a body. For one-shot calls also send `connection: close`. Each `connect` is a new connection. For repeated calls to one origin, use mote's optional `client-pool` feature and pass `async || Tls::connect(host, port).await` to `Pool<Tls>::send`. See [mote.md](mote.md) for response handling and retry rules.

If the app has already approved a specific `SocketAddr`, dial that numeric address and then start TLS:

```rust
let socket = mote::rt::Io::connect(approved_address).await?;
let tls = mote_tls::Tls::over(socket, "api.example.com").await?;
```

`over` performs no lookup. The server name is still used for certificate verification against the Mozilla roots and, for DNS names, SNI. For an IP certificate, pass the bare IP. This is not an egress policy: approving the address and checking any redirect are up to the caller.

## Private CAs in tests

Enable mote-tls's `test-ca` feature in `[dev-dependencies]` only. Call `Tls::over_test_ca(socket, "localhost", include_bytes!("ca.der")).await?` to verify a local TLS peer against that one DER-encoded CA. Normal name checks remain on and the Mozilla roots used by `connect` and `over` are unchanged. This feature is a build error when debug assertions are disabled (including the standard release profile); it is not a production trust setting.

## Stored secrets

`seal(key: &[u8; 32], context: &[u8], plain: &[u8]) -> Vec<u8>` creates a versioned AES-256-GCM envelope. Store the returned bytes in a `bytea` column. `open(key, context, sealed) -> Option<Vec<u8>>` authenticates the envelope before returning any plaintext. It returns `None` for an unknown format or failed authentication.

Keep the random key outside the database. Use stable associated data that identifies the secret's purpose and owner, such as a column name and account ID, so a valid envelope cannot be moved to another account. The context is authenticated and remains public. Keep key IDs alongside envelopes if you rotate keys. Rotate each key before 2^32 seals. The envelope contains one version byte, a random 12-byte nonce, the ciphertext and a 16-byte tag.

<!-- section: example | Copy and test an outbound HTTPS call and stored-secret handling. -->
## Example

<!-- file: examples/tls.rs -->
```rust
//! HTTPS out and stored secrets. The HTTPS future stays unpolled in tests.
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

#[test]
fn stores_a_secret_for_one_account() {
    // In production load a random 32-byte key from secret configuration.
    let key = [42; 32];
    let stored = mote_tls::seal(&key, b"account/17/provider-key", b"example secret");
    assert_eq!(mote_tls::open(&key, b"account/17/provider-key", &stored).unwrap(), b"example secret");
    assert!(mote_tls::open(&key, b"account/18/provider-key", &stored).is_none());
}
```

For STARTTLS, read and validate the complete plaintext upgrade reply. Refuse any trailing bytes already in the application's read buffer before handing the socket to `over`. It cannot see those bytes. Plaintext left on the socket fails the handshake.

For a long-lived session, race `wire.answered()` against a local wake or deadline. Dropping this wait loses no input. Use `read` afterwards to get data, EOF or the error. A dropped write may already have reached the peer in part: discard the connection, and never retry a non-idempotent command blindly.

After the final protocol reply, `wire.shutdown().await?` sends TLS `close_notify` without waiting for the peer's reply. Bound it with `rt::timeout` and drop the wire afterwards. A plain wire needs only the drop. Dropping TLS directly aborts without sending the alert.
