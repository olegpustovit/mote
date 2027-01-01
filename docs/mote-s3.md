# mote-s3

Objects in Amazon S3 or a service that speaks its protocol: put, get, size, list, remove and uploads in parts. It adds no dependency beyond [mote-tls](mote-tls.md).

```toml
mote-s3 = { git = "https://github.com/olegpustovit/mote", tag = "v0.7.0" }
```

- A `Bucket` is settings only. Each call makes its own connection, so several parts may go out at once.
- `put` and `part` take the body's SHA-256 from `digest`. Call it in `rt::blocking` when the body has megabytes.
- Calls are tried three times after broken connections, 5xx and requests to slow down. Change `limits` if that is not right.
- After `Error::Io` nobody knows whether the service did it. Use a key of its own for each write, and remove it or look with `size`.
- An upload that is neither completed nor aborted costs storage. Store its key first: `unfinished` finds the ID again after a crash.
- New objects are encrypted with the service's own key (`AES256`).
- Not implemented: temporary credentials with a session token, signed links, copying, and reading a range or a stream. `get` holds the whole object.

<!-- section: signatures | Look up the bucket settings, calls and errors. -->
## Signatures

```rust
pub struct Bucket { pub host: String, pub region: String, pub name: String, pub key_id: String, pub secret: String, pub path_style: bool, pub tls: bool, pub limits: Limits }
pub struct Limits { pub attempts: u32, pub attempt: Duration, pub total: Duration } // 3, 60 s, 150 s
impl Bucket {
    pub fn aws(region: &str, name: &str, key_id: &str, secret: &str) -> Self;
    pub async fn put(&self, key: &str, body: &[u8], sha256: [u8; 32]) -> Result<String, Error>; // the version, if the bucket keeps them
    pub async fn get(&self, key: &str, most: usize) -> Result<Vec<u8>, Error>;
    pub async fn size(&self, key: &str) -> Result<u64, Error>;
    pub async fn remove(&self, key: &str, version: Option<&str>) -> Result<(), Error>;
    pub async fn remove_all(&self, keys: &[String]) -> Result<(), Error>;
    pub async fn list(&self, prefix: &str, after: &str, most: u16) -> Result<Page, Error>; // Page { objects, more }, Object { key, bytes }
    pub async fn begin(&self, key: &str) -> Result<String, Error>;
    pub async fn part(&self, key: &str, upload: &str, number: u32, body: &[u8], sha256: [u8; 32]) -> Result<String, Error>;
    pub async fn complete(&self, key: &str, upload: &str, parts: &[(u32, String)]) -> Result<(), Error>;
    pub async fn abort(&self, key: &str, upload: &str) -> Result<(), Error>;
    pub async fn unfinished(&self, key: &str) -> Result<Vec<String>, Error>;
    pub async fn about(&self, what: &str) -> Result<String, Error>; // XML, for example of "object-lock"
}
pub fn digest(body: &[u8]) -> [u8; 32];
pub enum Error { Refused { status: u16, code: String }, Io(io::Error) } // code() and status() read either
```

For a service other than AWS set `host` to its address, `path_style` to true, and `tls` to false only on this machine.

<!-- section: example | Copy a multipart upload that cleans up after itself. -->
## Example

<!-- file: examples/s3.rs -->
```rust
//! A backup in parts to object storage. The future stays unpolled in tests.
use mote::rt;
use mote_s3::{Bucket, Error, digest};

/// Sends the parts that `next` makes. Every part but the last has at least 5 MiB.
pub async fn store(bucket: &Bucket, key: &str, mut next: impl FnMut() -> Option<Vec<u8>> + Clone + Send + 'static) -> Result<u64, Error> {
    let upload = bucket.begin(key).await?;
    let sent = async {
        let (mut parts, mut total) = (Vec::new(), 0);
        loop {
            // Making and hashing megabytes is work for another thread.
            let made = rt::blocking(move || { let part = next().map(|b| (digest(&b), b)); (part, next) }).await?;
            next = made.1;
            let Some((sha, body)) = made.0 else { break };
            let number = parts.len() as u32 + 1;
            parts.push((number, bucket.part(key, &upload, number, &body, sha).await?));
            total += body.len() as u64;
        }
        bucket.complete(key, &upload, &parts).await?;
        Ok(total)
    };
    let result = sent.await;
    // Parts of an upload that never completes would be paid for until someone removes them.
    if result.is_err() { let _ = bucket.abort(key, &upload).await; }
    result
}

#[test]
fn compiles() {
    let bucket = Bucket::aws("eu-central-1", "example", "key id", "secret key");
    assert_eq!(bucket.host, "s3.eu-central-1.amazonaws.com");
    drop(store(&bucket, "backups/1", || None));
}
```
