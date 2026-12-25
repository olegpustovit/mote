//! The strictness that untrusted input needs on top of mote's borrowing reader.
use mote::json::{self as j, Val};

const DEPTH: u32 = 32;
const MEMBERS: usize = 64;

/// Whether `s` is exactly one JSON value as RFC 8259 writes it, at most 32 levels deep.
/// mote's reader only matches brackets inside nested values, so every body passes through here first.
pub fn valid(s: &[u8]) -> bool {
    if std::str::from_utf8(s).is_err() { return false }
    let mut p = P { s, i: 0 };
    p.value(0).is_some() && { p.ws(); p.i == s.len() }
}

struct P<'a> { s: &'a [u8], i: usize }
impl P<'_> {
    fn next(&mut self) -> Option<u8> { let b = *self.s.get(self.i)?; self.i += 1; Some(b) }
    fn eat(&mut self, b: u8) -> bool { let hit = self.s.get(self.i) == Some(&b); if hit { self.i += 1 } hit }
    fn ws(&mut self) { while matches!(self.s.get(self.i), Some(b' ' | b'\n' | b'\r' | b'\t')) { self.i += 1 } }
    fn value(&mut self, depth: u32) -> Option<()> {
        if depth > DEPTH { return None }
        self.ws();
        match self.next()? {
            open @ (b'{' | b'[') => {
                let (object, close) = (open == b'{', if open == b'{' { b'}' } else { b']' });
                self.ws();
                if self.eat(close) { return Some(()) }
                loop {
                    if object { self.ws(); if !self.eat(b'"') { return None } self.string()?; self.ws(); if !self.eat(b':') { return None } }
                    self.value(depth + 1)?;
                    self.ws();
                    match self.next()? { b',' => {} b if b == close => return Some(()), _ => return None }
                }
            }
            b'"' => self.string(),
            b't' => self.word(b"rue"),
            b'f' => self.word(b"alse"),
            b'n' => self.word(b"ull"),
            b'-' => { let first = self.next()?; self.number(first) }
            first => self.number(first),
        }
    }
    fn word(&mut self, rest: &[u8]) -> Option<()> { self.s[self.i..].starts_with(rest).then(|| self.i += rest.len()) }
    fn digits(&mut self) -> usize { let from = self.i; while matches!(self.s.get(self.i), Some(b'0'..=b'9')) { self.i += 1 } self.i - from }
    fn number(&mut self, first: u8) -> Option<()> {
        match first { b'0' => {} b'1'..=b'9' => { self.digits(); } _ => return None }
        if self.eat(b'.') && self.digits() == 0 { return None }
        if self.eat(b'e') || self.eat(b'E') { let _ = self.eat(b'+') || self.eat(b'-'); if self.digits() == 0 { return None } }
        Some(())
    }
    fn hex(&mut self) -> Option<u32> {
        let mut n = 0;
        for _ in 0..4 { n = n * 16 + (self.next()? as char).to_digit(16)? }
        Some(n)
    }
    fn string(&mut self) -> Option<()> {
        loop {
            match self.next()? {
                b'"' => return Some(()),
                b'\\' => match self.next()? {
                    b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => {}
                    b'u' => match self.hex()? {
                        0xD800..0xDC00 => if !(self.eat(b'\\') && self.eat(b'u') && (0xDC00..0xE000).contains(&self.hex()?)) { return None },
                        0xDC00..0xE000 => return None,
                        _ => {}
                    },
                    _ => return None,
                },
                0..0x20 => return None,
                _ => {}
            }
        }
    }
}

/// The members of one object. A repeated name is refused: two readers could each pick a different one.
pub struct Object<'a>(Vec<(String, Val<'a>)>);
pub fn object(json: &str) -> Option<Object<'_>> {
    let mut all: Vec<(String, Val)> = Vec::new();
    j::object(json.as_bytes(), |k, v| {
        if all.len() == MEMBERS || all.iter().any(|m| m.0 == k) { return false }
        all.push((k.to_owned(), v));
        true
    })?;
    Some(Object(all))
}
impl<'a> Object<'a> {
    pub fn get(&self, name: &str) -> Option<&Val<'a>> { self.0.iter().find(|m| m.0 == name).map(|m| &m.1) }
    pub fn members(&self) -> impl Iterator<Item = (&String, &Val<'a>)> { self.0.iter().map(|m| (&m.0, &m.1)) }
    pub fn str(&self, name: &str) -> Option<&str> { match self.get(name) { Some(Val::Str(s)) => Some(s), _ => None } }
    /// The raw text of a member that is itself an object.
    pub fn nested(&self, name: &str) -> Option<&'a str> { match self.get(name) { Some(Val::Raw(r)) if r.starts_with('{') => Some(r), _ => None } }
    /// A string or whole number, written back as JSON: what request ids and progress tokens may be.
    pub fn scalar(&self, name: &str) -> Option<String> {
        match self.get(name)? {
            Val::Str(s) => { let mut o = Vec::new(); j::str(&mut o, s.as_bytes()); String::from_utf8(o).ok() }
            Val::Num(n) if n.strip_prefix('-').unwrap_or(n).bytes().all(|b| b.is_ascii_digit()) => Some((*n).to_owned()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_json_and_nothing_else() {
        for good in ["{}", " [1,-0.5e+2,true,false,null] ", r#"{"a":{"b":["\u00e9\ud83d\ude00\n\/"]}}"#, "0", r#""""#] { assert!(valid(good.as_bytes()), "{good}"); }
        for bad in ["", "{", "{]", "[1,]", "{a:1}", "{\"a\":1,}", "{\"a\" 1}", "01", "1.", ".5", "+1", "1e", "--1", "tru", "\"\x01\"", "\"\\q\"", r#""\u+12f""#, r#""\ud800""#, r#""\udc00""#, "{} {}", "{\"a\":{abc}}"] {
            assert!(!valid(bad.as_bytes()), "{bad}");
        }
        assert!(!valid(b"\"\xff\""));
        assert!(valid(format!("{}{}", "[".repeat(33), "]".repeat(33)).as_bytes()));
        assert!(!valid(format!("{}{}", "[".repeat(100_000), "]".repeat(100_000)).as_bytes()));
    }
    #[test]
    fn repeated_names_are_refused() {
        assert!(object(r#"{"method":"a","method":"b"}"#).is_none());
        assert!(object(r#"{"a":1,"\u0061":2}"#).is_none());
        assert_eq!(object(r#"{"id":7}"#).unwrap().scalar("id").unwrap(), "7");
        for bad in [r#"{"id":1.5}"#, r#"{"id":null}"#, r#"{"id":[1]}"#] { assert!(object(bad).unwrap().scalar("id").is_none()); }
    }
}
