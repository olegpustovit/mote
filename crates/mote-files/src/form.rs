//! `multipart/form-data` (RFC 7578), read as it arrives. All names in it are what a stranger wrote.
use mote::{head, http::Req, upload::Upload};
use std::io::{self, ErrorKind};

#[derive(Clone, Copy)]
pub struct Limits { /** Fields and files together. */ pub parts: usize, /** Bytes of header lines of one part. */ pub head: usize }
impl Default for Limits { fn default() -> Self { Limits { parts: 100, head: 8 << 10 } } }

#[derive(Debug, PartialEq)]
pub struct Part {
    pub name: String,
    /// Present for a file; empty if the user chose none. Never use it as a path: see `clean_name`.
    pub file_name: Option<String>,
    /// What the client says it is, which proves nothing.
    pub ctype: Option<String>,
}

/// The parts of a form, in the order they come. Each part's content is read, or skipped, before the next one.
pub struct Form<'a> { upload: &'a mut Upload, p: Parser }

fn bad() -> io::Error { io::Error::new(ErrorKind::InvalidData, "malformed form") }

impl<'a> Form<'a> {
    /// None if the request is not such a form (answer 415).
    pub fn new(r: &Req<'_>, upload: &'a mut Upload, limits: Limits) -> Option<Self> {
        Some(Form { upload, p: Parser::new(boundary(r.header("content-type")?)?, limits) })
    }
    /// The next part, or None at the end of a complete form.
    pub async fn next(&mut self) -> io::Result<Option<Part>> {
        loop {
            match self.p.pull()? {
                Step::More => self.fill().await?,
                Step::Data(..) | Step::DataEnd => {}
                Step::Part(part) => return Ok(Some(part)),
                Step::End => {
                    // Up to the end of the body, so that the connection can go on.
                    let mut after = self.p.buf.len() - self.p.at;
                    while after <= AROUND { match self.upload.next().await? { Some(b) => after += b.len(), None => return Ok(None) } }
                    return Err(bad());
                }
            }
        }
    }
    /// The next piece of the current part's content, or None at its end.
    pub async fn read(&mut self) -> io::Result<Option<&[u8]>> {
        loop {
            if self.p.state != State::Data { return Ok(None) }
            match self.p.pull()? {
                Step::More => self.fill().await?,
                Step::Data(from, to) => return Ok(Some(&self.p.buf[from..to])),
                _ => return Ok(None),
            }
        }
    }
    /// The whole content of a text field of at most `most` bytes.
    pub async fn text(&mut self, most: usize) -> io::Result<String> {
        let mut all = Vec::new();
        while let Some(b) = self.read().await? {
            if all.len() + b.len() > most { return Err(ErrorKind::FileTooLarge.into()) }
            all.extend_from_slice(b);
        }
        String::from_utf8(all).map_err(|_| bad())
    }
    async fn fill(&mut self) -> io::Result<()> {
        self.p.compact();
        // The body is complete and the form is not.
        if self.upload.read(&mut self.p.buf).await? == 0 { return Err(bad()) }
        Ok(())
    }
}

/// The boundary from a content type. The first of two, or an odd one, could be read differently by a filter in front.
fn boundary(ctype: &str) -> Option<&str> {
    let (kind, rest) = ctype.split_once(';')?;
    if !kind.trim().eq_ignore_ascii_case("multipart/form-data") { return None }
    let mut found = None;
    for p in rest.split(';') {
        let (k, v) = p.split_once('=')?;
        if !k.trim().eq_ignore_ascii_case("boundary") { continue }
        let v = v.trim();
        let v = v.strip_prefix('"').map_or(Some(v), |v| v.strip_suffix('"'))?;
        let plain = (1..=70).contains(&v.len()) && !v.ends_with(' ') && v.bytes().all(|b| b.is_ascii_alphanumeric() || b"'()+_,-./:=? ".contains(&b));
        if !plain || found.replace(v).is_some() { return None }
    }
    found
}

/// Allowed before the first boundary and after the last. Browsers send nothing there.
const AROUND: usize = 1024;
#[derive(Clone, Copy, PartialEq, Debug)]
enum State { Before, Data, Boundary, Head, End }
#[derive(Debug, PartialEq)]
enum Step { More, Data(usize, usize), /** Of one part's content. The next call goes on to the next part. */ DataEnd, Part(Part), End }
/// The form itself, without any input or output: `buf[at..]` is what has arrived and was not used.
struct Parser { buf: Vec<u8>, at: usize, state: State, mark: Vec<u8>, limits: Limits, parts: usize, before: usize }
impl Parser {
    fn new(boundary: &str, limits: Limits) -> Self {
        // As if a line had ended before the first byte, so that every boundary looks the same.
        Parser { buf: b"\r\n".to_vec(), at: 0, state: State::Before, mark: format!("\r\n--{boundary}").into_bytes(), limits, parts: 0, before: 0 }
    }
    fn compact(&mut self) { self.buf.drain(..self.at); self.at = 0; }
    fn pull(&mut self) -> io::Result<Step> {
        loop {
            let have = &self.buf[self.at..];
            match self.state {
                State::End => return Ok(Step::End),
                State::Before | State::Data => {
                    let (to, found) = search(have, &self.mark);
                    if to > 0 {
                        let from = self.at;
                        self.at += to;
                        if self.state == State::Data { return Ok(Step::Data(from, from + to)) }
                        self.before += to;
                        if self.before > AROUND { return Err(bad()) }
                    } else if found {
                        self.at += self.mark.len();
                        let was = std::mem::replace(&mut self.state, State::Boundary);
                        if was == State::Data { return Ok(Step::DataEnd) }
                    } else { return Ok(Step::More) }
                }
                State::Boundary => {
                    if have.len() < 2 { return Ok(Step::More) }
                    self.state = match &have[..2] { b"--" => State::End, b"\r\n" => State::Head, _ => return Err(bad()) };
                    self.at += 2;
                }
                State::Head => {
                    let Some(end) = have.windows(4).position(|w| w == b"\r\n\r\n").filter(|n| *n <= self.limits.head) else {
                        if have.len() > self.limits.head + 4 { return Err(bad()) }
                        return Ok(Step::More);
                    };
                    self.parts += 1;
                    if self.parts > self.limits.parts { return Err(io::Error::new(ErrorKind::FileTooLarge, "too many parts")) }
                    let part = part(&have[..end + 4]).ok_or_else(bad)?;
                    self.at += end + 4;
                    self.state = State::Data;
                    return Ok(Step::Part(part));
                }
            }
        }
    }
}
/// How many bytes of `b` come before `mark` for certain, and whether it stands right there.
fn search(b: &[u8], mark: &[u8]) -> (usize, bool) {
    let mut from = 0;
    while let Some(i) = b[from..].iter().position(|c| *c == b'\r') {
        let rest = &b[from + i..];
        if rest.starts_with(mark) { return (from + i, true) }
        if mark.starts_with(rest) { return (from + i, false) }
        from += i + 1;
    }
    (b.len(), false)
}

fn part(mut b: &[u8]) -> Option<Part> {
    let (mut disposition, mut ctype, mut left) = (None, None, 16);
    while let Some((name, value)) = head::field(&mut b, &mut left).ok()? {
        if name.eq_ignore_ascii_case(b"content-disposition") && disposition.replace(value).is_some() { return None }
        if name.eq_ignore_ascii_case(b"content-type") && ctype.replace(value).is_some() { return None }
        // Forms are sent as they are. Something else would be stored still encoded.
        if name.eq_ignore_ascii_case(b"content-transfer-encoding") && ![&b"binary"[..], b"8bit", b"7bit"].iter().any(|v| value.eq_ignore_ascii_case(v)) { return None }
    }
    let (name, file_name) = names(disposition?)?;
    Some(Part { name: String::from_utf8(name).ok()?, file_name: file_name.map(|n| String::from_utf8_lossy(&n).into_owned()), ctype: ctype.map(|c| String::from_utf8_lossy(c).into_owned()) })
}
/// `form-data; name="a"; filename="b"`
fn names(value: &[u8]) -> Option<(Vec<u8>, Option<Vec<u8>>)> {
    let end = value.iter().position(|c| *c == b';').unwrap_or(value.len());
    if !head::ows(&value[..end]).eq_ignore_ascii_case(b"form-data") { return None }
    let (mut rest, mut name, mut file) = (&value[end..], None, None);
    while let Some(b) = rest.strip_prefix(b";") {
        let (key, b) = head::ows(b).split_at_checked(head::ows(b).iter().position(|c| *c == b'=')?)?;
        let mut b = &b[1..];
        let mut v = Vec::new();
        if let Some(q) = b.strip_prefix(b"\"") {
            b = q;
            loop {
                match b {
                    [b'"', after @ ..] => { b = after; break }
                    // Browsers write a quote as %22 and a backslash as itself, other clients put a backslash before both.
                    [b'\\', b'"', after @ ..] if !after.is_empty() && !after.starts_with(b";") => { v.push(b'"'); b = after }
                    [b'\\', b'\\', after @ ..] => { v.push(b'\\'); b = after }
                    [b'%', b'2', b'2', after @ ..] => { v.push(b'"'); b = after }
                    [c, after @ ..] => { v.push(*c); b = after }
                    [] => return None,
                }
            }
        } else {
            let n = b.iter().position(|c| *c == b';').unwrap_or(b.len());
            v.extend_from_slice(head::ows(&b[..n]));
            if !head::token(&v) { return None }
            b = &b[n..];
        }
        rest = head::ows(b);
        let old = if key.eq_ignore_ascii_case(b"name") { name.replace(v) } else if key.eq_ignore_ascii_case(b"filename") { file.replace(v) } else { None };
        if old.is_some() { return None }
    }
    if rest.is_empty() { Some((name?, file)) } else { None }
}

#[cfg(test)]
mod tests;
