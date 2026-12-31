//! Files as replies: whole or in part, unchanged ones not at all, and never one outside the directory.
use crate::{dir::{Dir, open_below}, pool::{Buf, READ}};
use mote::{http::{Body, Ctx, Out, Reply, Req, descriptors}, log::{self, F}, rt::{self, Transfer}};
use std::{ffi::CStr, fmt::Write, fs::File, io, os::{fd::{AsRawFd, OwnedFd}, unix::fs::{FileExt, MetadataExt}}, sync::Arc, time::Duration};

/// How the browser is to treat a file.
pub enum Show<'a> {
    /// In the page's own origin, with this content type. Only for types that cannot run scripts, or files of your own.
    Inline(&'static str),
    /// Saved under this name, which may come from a user.
    Download(&'a str),
}

/// Read into memory at once, because that costs one step instead of two.
const SMALL: u64 = 32 << 10;
/// Handed to the kernel in one step.
const STEP: u64 = 1 << 20;
/// A reader that takes less than this in each such time is cut off.
const PACE: (u64, Duration) = (16 << 10, Duration::from_secs(60));
/// Downloads at one time. Each holds two more descriptors.
const MOST: usize = 1024;

fn bare(status: u16, extra: &'static str) -> Reply { Reply { status, ctype: "text/plain", extra, body: Body::Static(b"") } }

/// Trusted metadata of an immutable file, not values taken from a request.
/// The file still has to exist, be regular and have exactly this size.
#[derive(Clone, Copy)]
pub struct Known<'a> {
    pub size: u64,
    /// A strong ETag, including the surrounding double quotes, e.g. a content digest.
    pub etag: &'a str,
}

struct Text<const N: usize>([u8; N], usize);
impl<const N: usize> Text<N> {
    const fn new() -> Self { Self([0; N], 0) }
    fn as_str(&self) -> &str { std::str::from_utf8(&self.0[..self.1]).unwrap() }
}
impl<const N: usize> Write for Text<N> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.get_mut(self.1..self.1 + s.len()).ok_or(std::fmt::Error)?.copy_from_slice(s.as_bytes());
        self.1 += s.len();
        Ok(())
    }
}

struct Found { file: File, size: u64, changed: i64, tag: Text<72>, /** All of it, if it is SMALL. */ all: Buf }
/// The buffer for a small file comes from the caller. What a thread allocates stays in its own heap: glibc never gives
/// back the end of that, not even when the thread is gone, and each thread there ever was at a time would keep 40 KB.
fn find(dir: &Dir, path: &CStr, known: Option<u64>, read: bool, all: &mut Buf) -> io::Result<Option<Found>> {
    let file = match open_below(&dir.fd, path, libc::O_RDONLY) {
        Ok(fd) => File::from(fd),
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR | libc::EXDEV | libc::ELOOP | libc::EACCES | libc::ENAMETOOLONG | libc::ENXIO)) => return Ok(None),
        Err(e) => return Err(e),
    };
    let m = file.metadata()?;
    if !m.is_file() { return Ok(None) }
    // Unlike the time of the last write, this one cannot be set back.
    let mut tag = Text::new();
    if let Some(size) = known {
        if m.size() != size { return Err(io::Error::other("immutable file size does not match")) }
    } else { write!(tag, "\"{:x}-{:x}-{:x}-{:x}\"", m.ctime(), m.ctime_nsec(), m.ino(), m.size()).unwrap(); }
    if read && m.size() <= SMALL { all.1.resize(m.size() as usize, 0); file.read_exact_at(&mut all.1, 0)?; }
    Ok(Some(Found { file, size: m.size(), changed: m.mtime(), tag, all: all.take() }))
}

/// The path as the file system takes it. None if any part is empty or hidden, or could mean something else than it says.
const PATH: usize = 4096;

fn decode(path: &str, o: &mut [u8]) -> Option<usize> {
    let mut at = 0;
    for part in path.split('/') {
        if at != 0 { *o.get_mut(at)? = b'/'; at += 1 }
        let start = at;
        let mut b = part.bytes();
        while let Some(c) = b.next() {
            let c = if c == b'%' { let mut hex = || (b.next()? as char).to_digit(16); (hex()? * 16 + hex()?) as u8 } else { c };
            if matches!(c, b'/' | 0) { return None }
            *o.get_mut(at)? = c;
            at += 1;
        }
        if at == start || o[start] == b'.' { return None }
    }
    *o.get_mut(at)? = 0;
    Some(at + 1)
}

// Most names fit in the already allocated worker task. Use the same bounds for longer paths,
// but keep four kilobytes out of every queued job and request future.
enum Name { Short([u8; 128], usize), Long(Box<[u8]>) }
impl Name {
    fn new(raw: &str) -> Option<Self> {
        let mut short = [0; 128];
        if let Some(n) = decode(raw, &mut short) { return Some(Self::Short(short, n)) }
        if raw.len() < short.len() { return None }
        Self::long(raw)
    }
    #[inline(never)]
    fn long(raw: &str) -> Option<Self> {
        let mut buf = [0; PATH];
        let n = decode(raw, &mut buf)?;
        Some(Self::Long(buf[..n].into()))
    }
    fn c_str(&self) -> &CStr {
        CStr::from_bytes_with_nul(match self { Self::Short(bytes, n) => &bytes[..*n], Self::Long(bytes) => bytes }).unwrap()
    }
}

fn date(t: i64) -> Text<48> {
    let (days, s) = (t.div_euclid(86400), t.rem_euclid(86400));
    // Civil date from days, with years beginning in March.
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (day, month) = (doy - (153 * mp + 2) / 5 + 1, (mp + 2) % 12);
    let year = yoe + era * 400 + i64::from(month < 2);
    let week = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"][days.rem_euclid(7) as usize];
    let month = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"][month as usize];
    let mut out = Text::new();
    write!(out, "{week}, {day:02} {month} {year:04} {:02}:{:02}:{:02} GMT", s / 3600, s / 60 % 60, s % 60).unwrap();
    out
}

#[derive(Debug, PartialEq)]
enum Part { Whole, Of(u64, u64), Beyond }
/// One range of a file of `size` bytes as start and length. Anything else than one well-formed range means the whole file.
fn range(header: &str, size: u64) -> Part {
    let number = |s: &str| if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) { Some(s.parse().unwrap_or(u64::MAX)) } else { None };
    let Some((unit, set)) = header.split_once('=') else { return Part::Whole };
    let Some((from, to)) = set.trim().split_once('-').filter(|_| unit.eq_ignore_ascii_case("bytes")) else { return Part::Whole };
    let (from, to) = match (number(from), number(to)) {
        (None, Some(last)) if from.is_empty() => if last == 0 { return Part::Beyond } else { (size.saturating_sub(last), u64::MAX) },
        (Some(from), None) if to.is_empty() => (from, u64::MAX),
        (Some(from), Some(to)) if from <= to => (from, to),
        _ => return Part::Whole,
    };
    if from >= size { Part::Beyond } else { Part::Of(from, to.min(size - 1) - from + 1) }
}

fn unchanged(r: &Req<'_>, tag: &str, date: Option<&str>) -> bool {
    match r.header("if-none-match") {
        Some(tags) => tags.trim() == "*" || tags.split(',').any(|t| t.trim().trim_start_matches("W/") == tag),
        None => date.is_some_and(|date| r.header("if-modified-since") == Some(date)),
    }
}

/// A file name a user sent, made harmless for showing and for saving: no path, no control or text-direction
/// characters, no leading dot. Do not name files on the server by it.
pub fn clean_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or("");
    let turns = |c: char| matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let kept: String = last.chars().filter(|c| !c.is_control() && !turns(*c)).map(|c| if "\"<>:|?*%".contains(c) { '_' } else { c }).collect();
    let mut kept = kept.trim_matches(|c: char| c == '.' || c.is_whitespace());
    // The ending is kept, because it says what opens the file.
    let (mut stem, mut end) = (kept, "");
    if let Some(dot) = kept.rfind('.').filter(|dot| kept.len() - dot <= 16) { (stem, end) = kept.split_at(dot) }
    if kept.len() > 150 { kept = &stem[..stem.floor_char_boundary(150 - end.len())]; return format!("{kept}{end}") }
    if kept.is_empty() { "file".into() } else { kept.into() }
}
fn attachment(name: &str) -> String {
    let name = clean_name(name);
    let mut o = String::from("attachment; filename=\"");
    o.extend(name.chars().map(|c| if c.is_ascii() { c } else { '_' }));
    o.push('"');
    if !name.is_ascii() {
        o.push_str("; filename*=UTF-8''");
        for b in name.bytes() { if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { o.push(b as char) } else { let _ = write!(o, "%{b:02X}"); } }
    }
    o
}

impl Dir {
    /// The file at `path`, a piece of the request's path without a slash at the start, as a reply to GET or HEAD.
    /// Caches ask again each time, unless `c.header("cache-control", ..)` was called before.
    pub async fn reply(&self, r: &Req<'_>, c: &mut Ctx, path: &str, show: Show<'_>) -> Reply {
        self.serve(r, c, path, show, None).await
    }

    /// Serves an immutable, already identified file (including a sharded path).
    /// Uses the supplied validator for conditional and range requests and omits Last-Modified.
    /// An absent file still returns 404; a size mismatch returns 500. Call only after authorization.
    pub async fn reply_known(&self, r: &Req<'_>, c: &mut Ctx, path: &str, show: Show<'_>, known: Known<'_>) -> Reply {
        let Some(token) = known.etag.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else { return bare(500, "") };
        if !token.bytes().all(|b| b == b'!' || (b'#'..=b'~').contains(&b)) { return bare(500, "") }
        self.serve(r, c, path, show, Some(known)).await
    }

    async fn serve(&self, r: &Req<'_>, c: &mut Ctx, path: &str, show: Show<'_>, known: Option<Known<'_>>) -> Reply {
        if !matches!(r.method, "GET" | "HEAD") { return bare(405, "allow: GET, HEAD\r\n") }
        let read = r.method == "GET" && known.is_none_or(|v| !unchanged(r, v.etag, None));
        let Some(path) = Name::new(path) else { return bare(404, "") };
        let dir = self.clone();
        // Others may use the reply's buffer as long as this one waits for the disk.
        if c.out.is_empty() { rt::give_buf(std::mem::take(&mut c.out)) }
        let size = known.map(|v| v.size);
        let room = if read && size.is_none_or(|size| size <= SMALL) { SMALL as usize } else { 0 };
        let found = READ.lend(room, move |buf| {
            find(&dir, path.c_str(), size, read, buf)
        }).await.flatten();
        if c.out.capacity() == 0 { c.out = rt::take_buf() }
        let f = match found {
            Ok(Some(mut f)) => { f.all.2 = true; f }
            Ok(None) => return bare(404, ""),
            Err(e) => { log::event("error", "cannot open a file", &[("error", F::S(&e.to_string()))]); return bare(500, "") }
        };
        let date = known.is_none().then(|| date(f.changed));
        let tag = known.map_or_else(|| f.tag.as_str(), |v| v.etag);
        if !c.head.split(|b| *b == b'\n').any(|l| l.get(..14).is_some_and(|n| n.eq_ignore_ascii_case(b"cache-control:"))) { c.header("cache-control", "private, no-cache") }
        c.header("etag", tag);
        if let Some(date) = &date { c.header("last-modified", date.as_str()); }
        if unchanged(r, tag, date.as_ref().map(Text::as_str)) { return bare(304, "") }
        let slot = if f.size > SMALL && r.method == "GET" { let Some(slot) = Transfer::Download.take(MOST.min(descriptors() / 16)) else { return bare(503, "retry-after: 5\r\n") }; Some(slot) } else { None };
        // A date is no proof that nothing changed within its second, so only the tag joins an old part to a new one.
        let part = match r.header("range") {
            Some(h) if r.method == "GET" && r.header("if-range").is_none_or(|t| t == tag) => range(h, f.size),
            _ => Part::Whole,
        };
        let (status, from, length) = match part {
            Part::Whole => (200, 0, f.size),
            Part::Of(from, length) => { let mut field = Text::<72>::new(); write!(field, "bytes {from}-{}/{}", from + length - 1, f.size).unwrap(); c.header("content-range", field.as_str()); (206, from, length) }
            Part::Beyond => { let mut field = Text::<32>::new(); write!(field, "bytes */{}", f.size).unwrap(); c.header("content-range", field.as_str()); return bare(416, "") }
        };
        let ctype = match show { Show::Inline(ctype) => ctype, Show::Download(name) => { c.header("content-disposition", &attachment(name)); "application/octet-stream" } };
        let body = if r.method == "HEAD" {
            c.stream_sized(length);
            Body::Stream(Box::pin(async { Ok(()) }))
        } else if f.size <= SMALL {
            c.out.extend_from_slice(&f.all.1[from as usize..(from + length) as usize]);
            Body::Out
        } else {
            let out = c.stream_sized(length);
            Body::Stream(Box::pin(async move { let _slot = slot; send(out, f.file, from, length).await }))
        };
        Reply { status, ctype, extra: "accept-ranges: bytes\r\nx-content-type-options: nosniff\r\n", body }
    }
}

async fn send(out: Out, file: File, from: u64, length: u64) -> io::Result<()> {
    // The thread's own descriptor of the socket: the connection may be gone, and its number reused, while a step runs.
    let both = Both(Some(Arc::new((file, out.duplicate()?))));
    let (mut at, end) = (from, from + length);
    out.send_by(PACE, async || {
        let Some(both) = both.0.clone() else { return Ok(0) };
        let n = READ.run(move || step(&both.0, &both.1, at, (end - at).min(STEP))).await??;
        at += n as u64;
        Ok(n)
    }).await
}
struct Both(Option<Arc<(File, OwnedFd)>>);
/// Closing the last descriptor of a deleted file frees its space, which can take long.
impl Drop for Both { fn drop(&mut self) { if let Some(both) = self.0.take() { READ.dispose(both) } } }
fn step(file: &File, socket: &impl AsRawFd, from: u64, length: u64) -> io::Result<usize> {
    let mut at = from as libc::off_t;
    loop {
        let done = at as u64 - from;
        if done == length { return Ok(done as usize) }
        // SAFETY: both descriptors are open and at is writable. Rust's start-up code turned SIGPIPE into an error.
        let n = unsafe { libc::sendfile(socket.as_raw_fd(), file.as_raw_fd(), &mut at, (length - done) as usize) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted { continue }
            if done == 0 { return Err(e) }
        }
        if n <= 0 { return Ok(done as usize) }
    }
}

#[cfg(test)]
mod tests;
