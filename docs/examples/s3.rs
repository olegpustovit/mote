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
