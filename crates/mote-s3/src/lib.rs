//! Object storage that speaks the S3 protocol: whole objects, multipart uploads, listing and removal.
mod xml;
use mote::{client::{self, Response, Wire}, rt};
use mote_tls::Tls;
use std::{fmt::{self, Write as _}, io, time::{Duration, Instant}};

/// One bucket and the key to it. Make one and keep it; it holds no connection.
pub struct Bucket {
    /// As in `s3.eu-central-1.amazonaws.com`, without the bucket, and with `:port` if it is not the usual one.
    pub host: String,
    pub region: String,
    pub name: String,
    pub key_id: String,
    /// Never printed: a `Bucket` has no `Debug`.
    pub secret: String,
    /// Puts the bucket in the path, which other services than AWS expect. A bucket with a dot in its name needs it too.
    pub path_style: bool,
    /// Plain HTTP if false, for a service on this machine.
    pub tls: bool,
    pub limits: Limits,
}
/// A call is tried again after a broken connection, a 5xx or a request to slow down, after a wait that doubles from 100 ms.
#[derive(Clone, Copy)]
pub struct Limits { pub attempts: u32, pub attempt: Duration, pub total: Duration }
impl Default for Limits { fn default() -> Self { Self { attempts: 3, attempt: Duration::from_secs(60), total: Duration::from_secs(150) } } }

#[derive(Debug)]
pub enum Error {
    /// The service refused. `code` is its own word for why, such as `AccessDenied`, and empty if it gave none.
    Refused { status: u16, code: String },
    /// No answer, or one that makes no sense. Whether the service did what was asked is not known.
    Io(io::Error),
}
impl Error {
    pub fn code(&self) -> &str { if let Self::Refused { code, .. } = self { code } else { "" } }
    pub fn status(&self) -> u16 { if let Self::Refused { status, .. } = self { *status } else { 0 } }
    fn passing(&self) -> bool {
        match self {
            Self::Refused { status, code } => *status >= 500 || *status == 429 || matches!(code.as_str(), "RequestTimeout" | "SlowDown" | "InternalError" | "Throttling" | "ThrottlingException"),
            Self::Io(e) => !matches!(e.kind(), io::ErrorKind::InvalidInput | io::ErrorKind::FileTooLarge),
        }
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self { Self::Refused { status, code } => write!(f, "storage refused: {status} {code}"), Self::Io(e) => write!(f, "storage unreachable: {e}") }
    }
}
impl std::error::Error for Error {}
impl From<io::Error> for Error { fn from(e: io::Error) -> Self { Self::Io(e) } }
type Result<T> = std::result::Result<T, Error>;
fn odd(what: &'static str) -> Error { Error::Io(io::Error::new(io::ErrorKind::InvalidData, what)) }

/// The SHA-256 that `put` and `part` ask for. About 1 ms per megabyte or two: for large bodies call it in `rt::blocking`.
pub fn digest(body: &[u8]) -> [u8; 32] {
    let mut out = [0; 32];
    out.copy_from_slice(ring::digest::digest(&ring::digest::SHA256, body).as_ref());
    out
}

pub struct Object { pub key: String, pub bytes: u64 }
pub struct Page { pub objects: Vec<Object>, pub more: bool }
struct Answer { etag: String, version: String, length: Option<u64>, body: Vec<u8> }

/// What goes out. `query` has the values as they are, sorted by name.
struct Call<'a> { method: &'a str, key: &'a str, query: &'a [(&'a str, &'a str)], headers: &'a [(&'a str, &'a str)], body: &'a [u8], sha: [u8; 32], most: usize }
impl Default for Call<'_> { fn default() -> Self { Self { method: "GET", key: "", query: &[], headers: &[], body: b"", sha: digest(b""), most: 4 << 20 } } }

const ENCRYPT: (&str, &str) = ("x-amz-server-side-encryption", "AES256");

impl Bucket {
    /// A bucket at AWS.
    pub fn aws(region: &str, name: &str, key_id: &str, secret: &str) -> Self {
        Self { host: format!("s3.{region}.amazonaws.com"), region: region.into(), name: name.into(), key_id: key_id.into(), secret: secret.into(), path_style: name.contains('.'), tls: true, limits: Limits::default() }
    }

    /// Stores an object in one call, encrypted by the service. Returns its version, which is empty in a bucket without them.
    pub async fn put(&self, key: &str, body: &[u8], sha256: [u8; 32]) -> Result<String> {
        Ok(self.call(Call { method: "PUT", key, headers: &[ENCRYPT], body, sha: sha256, ..Call::default() }).await?.version)
    }
    /// Reads an object of at most `most` bytes. A larger one is an error.
    pub async fn get(&self, key: &str, most: usize) -> Result<Vec<u8>> { Ok(self.call(Call { key, most, ..Call::default() }).await?.body) }
    pub async fn size(&self, key: &str) -> Result<u64> {
        self.call(Call { method: "HEAD", key, ..Call::default() }).await?.length.ok_or_else(|| odd("no object length"))
    }
    /// Removes one object, or one version of it. One that is not there is no error.
    pub async fn remove(&self, key: &str, version: Option<&str>) -> Result<()> {
        let query = version.map(|v| ("versionId", v));
        self.call(Call { method: "DELETE", key, query: query.as_slice(), ..Call::default() }).await.map(drop)
    }
    /// Removes any number of objects, a thousand per call. An error means that some may be left.
    pub async fn remove_all(&self, keys: &[String]) -> Result<()> {
        for keys in keys.chunks(1000) {
            let mut body = String::from("<Delete xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Quiet>true</Quiet>");
            for key in keys { body.push_str("<Object><Key>"); xml::escape(&mut body, key); body.push_str("</Key></Object>"); }
            body.push_str("</Delete>");
            let sha = digest(body.as_bytes());
            let check = base64(&sha);
            let answer = self.call(Call { method: "POST", query: &[("delete", "")], headers: &[("x-amz-checksum-sha256", &check)], body: body.as_bytes(), sha, ..Call::default() }).await?;
            let text = utf8(&answer.body)?;
            if let Some(e) = xml::raw(text, "Error") { return Err(Error::Refused { status: 200, code: xml::text(e, "Code").unwrap_or_default() }) }
            xml::raw(text, "DeleteResult").ok_or_else(|| odd("no delete result"))?;
        }
        Ok(())
    }

    /// Starts an upload in parts and returns its ID. Until `complete` or `abort` the parts cost storage.
    pub async fn begin(&self, key: &str) -> Result<String> {
        let answer = self.call(Call { method: "POST", key, query: &[("uploads", "")], headers: &[ENCRYPT], ..Call::default() }).await?;
        xml::text(utf8(&answer.body)?, "UploadId").filter(|id| !id.is_empty()).ok_or_else(|| odd("no upload ID"))
    }
    /// Sends one part, numbered from 1 to 10,000. All but the last need 5 MiB. Returns the tag that `complete` wants.
    pub async fn part(&self, key: &str, upload: &str, number: u32, body: &[u8], sha256: [u8; 32]) -> Result<String> {
        let number = number.to_string();
        let tag = self.call(Call { method: "PUT", key, query: &[("partNumber", &number), ("uploadId", upload)], body, sha: sha256, ..Call::default() }).await?.etag;
        if tag.is_empty() { Err(odd("no part tag")) } else { Ok(tag) }
    }
    /// Makes the object from its parts, in rising order of their numbers.
    pub async fn complete(&self, key: &str, upload: &str, parts: &[(u32, String)]) -> Result<()> {
        let mut body = String::from("<CompleteMultipartUpload xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">");
        for (number, tag) in parts { let _ = write!(body, "<Part><PartNumber>{number}</PartNumber><ETag>"); xml::escape(&mut body, tag); body.push_str("</ETag></Part>"); }
        body.push_str("</CompleteMultipartUpload>");
        let answer = self.call(Call { method: "POST", key, query: &[("uploadId", upload)], body: body.as_bytes(), sha: digest(body.as_bytes()), ..Call::default() }).await?;
        xml::raw(utf8(&answer.body)?, "CompleteMultipartUploadResult").map(drop).ok_or_else(|| odd("no completion"))
    }
    /// Gives up an upload and its parts. One that is not there is no error.
    pub async fn abort(&self, key: &str, upload: &str) -> Result<()> {
        match self.call(Call { method: "DELETE", key, query: &[("uploadId", upload)], ..Call::default() }).await {
            Err(e) if e.code() != "NoSuchUpload" => Err(e),
            _ => Ok(()),
        }
    }
    /// The IDs of unfinished uploads to exactly this key, for one whose ID was lost.
    pub async fn unfinished(&self, key: &str) -> Result<Vec<String>> {
        let (mut ids, mut key_at, mut id_at) = (Vec::new(), String::new(), String::new());
        for _ in 0..100 {
            let all = [("key-marker", key_at.as_str()), ("max-uploads", "1000"), ("prefix", key), ("upload-id-marker", &id_at), ("uploads", "")];
            let first = [all[1], all[2], all[4]];
            let answer = self.call(Call { query: if key_at.is_empty() { &first } else { &all }, ..Call::default() }).await?;
            let text = xml::raw(utf8(&answer.body)?, "ListMultipartUploadsResult").ok_or_else(|| odd("no list of uploads"))?;
            for upload in xml::each(text, "Upload") {
                if xml::text(upload, "Key").as_deref() == Some(key) { ids.push(xml::text(upload, "UploadId").ok_or_else(|| odd("no upload ID"))?) }
            }
            if xml::raw(text, "IsTruncated") != Some("true") { return Ok(ids) }
            let next = (xml::text(text, "NextKeyMarker").unwrap_or_default(), xml::text(text, "NextUploadIdMarker").unwrap_or_default());
            if next.0.is_empty() || (&next.0, &next.1) == (&key_at, &id_at) { break }
            (key_at, id_at) = next;
        }
        Err(odd("the list of uploads does not end"))
    }
    /// Objects whose key begins with `prefix`, in order of their keys and after `after`, at most `most` (up to 1,000).
    pub async fn list(&self, prefix: &str, after: &str, most: u16) -> Result<Page> {
        let most = most.to_string();
        let all = [("list-type", "2"), ("max-keys", most.as_str()), ("prefix", prefix), ("start-after", after)];
        let answer = self.call(Call { query: if after.is_empty() { &all[..3] } else { &all }, ..Call::default() }).await?;
        let text = xml::raw(utf8(&answer.body)?, "ListBucketResult").ok_or_else(|| odd("no list of objects"))?;
        let objects = xml::each(text, "Contents").map(|o| Some(Object { key: xml::text(o, "Key")?, bytes: xml::raw(o, "Size")?.parse().ok()? })).collect::<Option<_>>().ok_or_else(|| odd("an object without key or size"))?;
        Ok(Page { objects, more: xml::raw(text, "IsTruncated") == Some("true") })
    }
    /// The answer to a question about the bucket itself, such as `object-lock`, as the service's XML.
    pub async fn about(&self, what: &str) -> Result<String> {
        let answer = self.call(Call { query: &[(what, "")], ..Call::default() }).await?;
        utf8(&answer.body).map(str::to_owned)
    }

    async fn call(&self, call: Call<'_>) -> Result<Answer> {
        let end = Instant::now() + self.limits.total;
        let mut wait = Duration::from_millis(100);
        for attempt in 1.. {
            let left = end.saturating_duration_since(Instant::now());
            // The signature holds the time, so every attempt gets its own.
            let result = rt::timeout(self.limits.attempt.min(left), self.once(&call)).await.unwrap_or_else(|e| Err(e.into()));
            match result {
                Err(e) if e.passing() && attempt < self.limits.attempts && Instant::now() + wait < end => { rt::sleep(wait).await; wait *= 2; }
                result => return result,
            }
        }
        unreachable!("the last attempt returns")
    }
    async fn once(&self, call: &Call<'_>) -> Result<Answer> {
        let head = self.head(call, &stamp());
        let (host, port) = match self.host.rsplit_once(':') {
            Some((host, port)) => (host, port.parse().map_err(|_| Error::Io(io::ErrorKind::InvalidInput.into()))?),
            None => (self.host.as_str(), if self.tls { 443 } else { 80 }),
        };
        let name = if self.path_style { host.to_owned() } else { format!("{}.{host}", self.name) };
        if self.tls { answer(client::send_with(Tls::connect(&name, port).await?, &head, call.body).await?, call).await }
        else { answer(client::send_with(client::dial(&name, port).await?, &head, call.body).await?, call).await }
    }
    /// The request line and headers, signed with Signature Version 4.
    fn head(&self, call: &Call<'_>, stamp: &str) -> Vec<u8> {
        let mut path = String::new();
        if self.path_style { path.push('/'); path.push_str(&self.name); }
        path.push('/');
        percent(&mut path, call.key, true);
        let mut query = String::new();
        for (name, value) in call.query {
            if !query.is_empty() { query.push('&') }
            percent(&mut query, name, false);
            query.push('=');
            percent(&mut query, value, false);
        }
        let host = if self.path_style { self.host.clone() } else { format!("{}.{}", self.name, self.host) };
        let sha = hex(&call.sha);
        let mut headers = vec![("host", host.as_str()), ("x-amz-content-sha256", &sha), ("x-amz-date", stamp)];
        headers.extend_from_slice(call.headers);
        headers.sort_unstable();
        let (mut lines, mut names) = (String::new(), String::new());
        for (name, value) in &headers {
            let _ = writeln!(lines, "{name}:{value}");
            if !names.is_empty() { names.push(';') }
            names.push_str(name);
        }
        let canonical = format!("{}\n{path}\n{query}\n{lines}\n{names}\n{sha}", call.method);
        let (day, region) = (&stamp[..8], &self.region);
        let scope = format!("{day}/{region}/s3/aws4_request");
        let mut key = mac(format!("AWS4{}", self.secret).as_bytes(), day);
        for piece in [region, "s3", "aws4_request"] { key = mac(&key, piece) }
        let signature = hex(&mac(&key, &format!("AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}", hex(&digest(canonical.as_bytes())))));
        let mut out = format!("{} {path}{}{query} HTTP/1.1\r\n", call.method, if query.is_empty() { "" } else { "?" });
        for (name, value) in &headers { let _ = write!(out, "{name}: {value}\r\n"); }
        let _ = write!(out, "authorization: AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={names}, Signature={signature}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", self.key_id, call.body.len());
        out.into_bytes()
    }
}

async fn answer<W: Wire>(response: Response<W>, call: &Call<'_>) -> Result<Answer> {
    let status = response.status;
    let value = |name| response.header(name).unwrap_or_default().to_owned();
    let (etag, version, length) = (value("etag"), value("x-amz-version-id"), response.header("content-length").and_then(|n| n.parse().ok()));
    let good = (200..300).contains(&status);
    let mut response = response.limit(if good { call.most as u64 } else { 64 << 10 });
    let mut body = Vec::new();
    while let Some(piece) = response.next().await? { body.extend_from_slice(piece); }
    // A long copy or completion can fail after the 200 has gone out.
    let text = std::str::from_utf8(&body).unwrap_or_default();
    let failed = !good || (call.method == "POST" && text.trim_start().starts_with("<") && is_error(text));
    if failed { return Err(Error::Refused { status, code: xml::text(text, "Code").unwrap_or_default() }) }
    Ok(Answer { etag, version, length, body })
}
/// Whether the document is an error, not one that contains some.
fn is_error(text: &str) -> bool {
    let text = text.trim_start();
    let text = if text.starts_with("<?") { text.split_once("?>").map_or("", |(_, rest)| rest.trim_start()) } else { text };
    text.starts_with("<Error>") || text.starts_with("<Error ")
}
fn utf8(body: &[u8]) -> Result<&str> { std::str::from_utf8(body).map_err(|_| odd("not UTF-8")) }
fn mac(key: &[u8], text: &str) -> [u8; 32] { mote::hash::hmac_sha256(key, text.as_bytes()) }
fn hex(b: &[u8]) -> String { b.iter().fold(String::with_capacity(64), |mut s, b| { let _ = write!(s, "{b:02x}"); s }) }
fn base64(b: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    b.chunks(3).flat_map(|c| {
        let n = u32::from(c[0]) << 16 | u32::from(*c.get(1).unwrap_or(&0)) << 8 | u32::from(*c.get(2).unwrap_or(&0));
        [0, 1, 2, 3].map(|i| if i <= c.len() { ABC[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' })
    }).collect()
}
fn percent(out: &mut String, s: &str, path: bool) {
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) || (path && b == b'/') { out.push(b as char) } else { let _ = write!(out, "%{b:02X}"); }
    }
}
/// Now, as `20130524T000000Z`.
fn stamp() -> String {
    let now = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_micros() as i64);
    let mut b = Vec::new();
    mote::json::rfc3339(&mut b, now);
    let mut s: String = b.iter().filter(|b| b.is_ascii_digit() || **b == b'T').take(15).map(|b| *b as char).collect();
    s.push('Z');
    s
}

#[cfg(test)]
mod tests;
