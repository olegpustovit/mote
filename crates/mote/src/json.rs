//! JSON straight into the reply buffer, and a flat-object reader that borrows from the body.
use std::borrow::Cow;

/// Appends `s` as a JSON string, quoted and escaped. Other values are written as they are: `out.extend_from_slice(b"null")`.
pub fn str(out: &mut Vec<u8>, s: &[u8]) {
    out.push(b'"');
    str_contents(out, s);
    out.push(b'"');
}

/// Appends escaped JSON string content without quotes, for strings assembled from pieces.
#[inline]
pub fn str_contents(out: &mut Vec<u8>, s: &[u8]) {
    let mut from = 0;
    for (i, &b) in s.iter().enumerate() {
        if b >= 0x20 && b != b'"' && b != b'\\' { continue }
        out.extend_from_slice(&s[from..i]);
        from = i + 1;
        match b {
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'\n' => out.extend_from_slice(b"\\n"),
            _ => { const H: &[u8; 16] = b"0123456789abcdef"; out.extend_from_slice(b"\\u00"); out.push(H[(b >> 4) as usize]); out.push(H[(b & 15) as usize]); }
        }
    }
    out.extend_from_slice(&s[from..]);
}

/// PostgreSQL binary timestamptz (microseconds since 2000-01-01) as RFC 3339, or "infinity" and "-infinity".
pub fn timestamp(out: &mut Vec<u8>, raw: &[u8]) {
    out.push(b'"');
    match i64::from_be_bytes(raw.try_into().unwrap_or_default()) {
        i64::MAX => out.extend_from_slice(b"infinity"),
        i64::MIN => out.extend_from_slice(b"-infinity"),
        us => date(out, us, 10_957),
    }
    out.push(b'"');
}

/// Appends a time in microseconds since 1970 as RFC 3339, without quotes.
pub fn rfc3339(out: &mut Vec<u8>, us: i64) { date(out, us, 0) }

/// `epoch` is the day `us` counts from, in days since 1970.
fn date(out: &mut Vec<u8>, us: i64, epoch: i64) {
    let (secs, frac) = (us.div_euclid(1_000_000), us.rem_euclid(1_000_000));
    let (days, sod) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    let z = days + epoch + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + i64::from(m <= 2);
    let (sod, frac) = (sod as u32, frac as u32);
    let mut stamp = *b"0000-00-00T00:00:00.000000Z";
    stamp[5..7].copy_from_slice(&two(m as u32));
    stamp[8..10].copy_from_slice(&two(d as u32));
    stamp[11..13].copy_from_slice(&two(sod / 3600));
    stamp[14..16].copy_from_slice(&two(sod / 60 % 60));
    stamp[17..19].copy_from_slice(&two(sod % 60));
    stamp[20..22].copy_from_slice(&two(frac / 10_000));
    stamp[22..24].copy_from_slice(&two(frac / 100 % 100));
    stamp[24..26].copy_from_slice(&two(frac % 100));
    if (0..10_000).contains(&y) {
        stamp[..2].copy_from_slice(&two(y as u32 / 100));
        stamp[2..4].copy_from_slice(&two(y as u32 % 100));
        out.extend_from_slice(&stamp);
    } else {
        num(out, y, 4);
        out.extend_from_slice(&stamp[4..]);
    }
}

fn two(n: u32) -> [u8; 2] { [b'0' + (n / 10) as u8, b'0' + (n % 10) as u8] }

/// Appends `n`, with zeros before it up to `width` digits.
pub fn num(out: &mut Vec<u8>, n: i64, width: usize) {
    let mut digits = [b'0'; 20];
    let mut i = digits.len();
    let mut n_abs = n.unsigned_abs();
    loop {
        i -= 1;
        digits[i] = b'0' + (n_abs % 10) as u8;
        n_abs /= 10;
        if n_abs == 0 { break }
    }
    if n < 0 { out.push(b'-'); }
    let padding = width.saturating_sub(digits.len() - i + usize::from(n < 0));
    out.extend(std::iter::repeat_n(b'0', padding));
    out.extend_from_slice(&digits[i..]);
}

pub enum Val<'a> { Str(Cow<'a, str>), Num(&'a str), Bool(bool), Null, Raw(&'a str) }

const DEPTH: usize = 128;
/// Calls `f(key, value)` for each member. Numbers and nested values arrive as raw text that is valid JSON.
/// Nesting deeper than 128 is refused.
pub fn object<'a>(body: &'a [u8], mut f: impl FnMut(&str, Val<'a>) -> bool) -> Option<()> {
    object_with(body, &mut f)
}
#[inline(never)]
fn object_with<'a>(body: &'a [u8], f: &mut dyn FnMut(&str, Val<'a>) -> bool) -> Option<()> {
    let s = std::str::from_utf8(body).ok()?;
    let mut p = P { s, i: 0 };
    p.ws(); p.eat(b'{')?; p.ws();
    if p.peek() == Some(b'}') { p.i += 1; return p.end() }
    loop {
        p.ws(); let k = p.string()?; p.ws(); p.eat(b':')?; p.ws();
        let v = p.value()?;
        if !f(&k, v) { return None }
        p.ws();
        match p.next()? { b',' => {} b'}' => return p.end(), _ => return None }
    }
}
/// Whether `s` is exactly one JSON value.
pub fn valid(s: &[u8]) -> bool {
    std::str::from_utf8(s).is_ok_and(|s| { let mut p = P { s, i: 0 }; p.ws(); p.value().and_then(|_| p.end()).is_some() })
}
/// Calls `f` with each element of an array, such as a `Val::Raw` that starts with `[`.
pub fn array<'a>(body: &'a [u8], mut f: impl FnMut(Val<'a>) -> bool) -> Option<()> {
    array_with(body, &mut f)
}
#[inline(never)]
fn array_with<'a>(body: &'a [u8], f: &mut dyn FnMut(Val<'a>) -> bool) -> Option<()> {
    let s = std::str::from_utf8(body).ok()?;
    let mut p = P { s, i: 0 };
    p.ws(); p.eat(b'[')?; p.ws();
    if p.peek() == Some(b']') { p.i += 1; return p.end() }
    loop {
        p.ws(); let v = p.value()?;
        if !f(v) { return None }
        p.ws();
        match p.next()? { b',' => {} b']' => return p.end(), _ => return None }
    }
}
struct P<'a> { s: &'a str, i: usize }
impl<'a> P<'a> {
    fn peek(&self) -> Option<u8> { self.s.as_bytes().get(self.i).copied() }
    fn next(&mut self) -> Option<u8> { let b = self.peek()?; self.i += 1; Some(b) }
    fn eat(&mut self, b: u8) -> Option<()> { (self.next()? == b).then_some(()) }
    fn ws(&mut self) { while matches!(self.peek(), Some(b' ' | b'\n' | b'\r' | b'\t')) { self.i += 1 } }
    fn end(&mut self) -> Option<()> { self.ws(); (self.i == self.s.len()).then_some(()) }
    fn lit(&mut self, l: &str) -> Option<()> { self.s[self.i..].starts_with(l).then(|| self.i += l.len()) }
    fn value(&mut self) -> Option<Val<'a>> {
        Some(match self.peek()? {
            b'"' => Val::Str(self.string()?),
            b't' => { self.lit("true")?; Val::Bool(true) }
            b'f' => { self.lit("false")?; Val::Bool(false) }
            b'n' => { self.lit("null")?; Val::Null }
            b'{' | b'[' => { let from = self.i; self.nested(DEPTH - 1)?; Val::Raw(&self.s[from..self.i]) }
            _ => Val::Num(self.number()?),
        })
    }
    /// Passes over one object or array with at most `left` levels.
    fn nested(&mut self, left: usize) -> Option<()> {
        let left = left.checked_sub(1)?;
        let (object, close) = match self.next()? { b'{' => (true, b'}'), _ => (false, b']') };
        self.ws();
        if self.peek()? == close { self.i += 1; return Some(()) }
        loop {
            self.ws();
            if object { self.string()?; self.ws(); self.eat(b':')?; self.ws() }
            if matches!(self.peek()?, b'{' | b'[') { self.nested(left)? } else { self.value()?; }
            self.ws();
            match self.next()? { b',' => {} b if b == close => return Some(()), _ => return None }
        }
    }
    fn number(&mut self) -> Option<&'a str> {
        let from = self.i;
        if self.peek()? == b'-' { self.i += 1 }
        if self.peek()? == b'0' { self.i += 1 } else { self.digits()? }
        if self.peek() == Some(b'.') { self.i += 1; self.digits()? }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) { self.i += 1 }
            self.digits()?
        }
        Some(&self.s[from..self.i])
    }
    fn digits(&mut self) -> Option<()> {
        let from = self.i;
        while matches!(self.peek(), Some(b'0'..=b'9')) { self.i += 1 }
        (self.i > from).then_some(())
    }
    fn string(&mut self) -> Option<Cow<'a, str>> {
        self.eat(b'"')?;
        let from = self.i;
        loop { match self.next()? { b'"' => return Some(Cow::Borrowed(&self.s[from..self.i - 1])), b'\\' => { self.i -= 1; break } 0..0x20 => return None, _ => {} } }
        let mut o = self.s[from..self.i].to_owned();
        loop {
            let run = self.i;
            while !matches!(self.peek()?, b'"' | b'\\' | 0..0x20) { self.i += 1 }
            o.push_str(&self.s[run..self.i]);
            match self.next()? {
                b'"' => return Some(Cow::Owned(o)),
                b'\\' => match self.next()? {
                    b'n' => o.push('\n'), b't' => o.push('\t'), b'r' => o.push('\r'), b'b' => o.push('\u{8}'), b'f' => o.push('\u{c}'),
                    c @ (b'"' | b'\\' | b'/') => o.push(c as char),
                    b'u' => { let mut c = self.hex()?; if (0xD800..0xDC00).contains(&c) { self.lit("\\u")?; let l = self.hex()?; if !(0xDC00..0xE000).contains(&l) { return None } c = 0x10000 + ((c - 0xD800) << 10) + (l - 0xDC00); } o.push(char::from_u32(c)?) }
                    _ => return None,
                },
                _ => return None,
            }
        }
    }
    fn hex(&mut self) -> Option<u32> { let h = self.s.get(self.i..self.i + 4).filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))?; self.i += 4; u32::from_str_radix(h, 16).ok() }
}

#[cfg(test)]
mod hostile;
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_escapes_and_rejects_garbage() {
        let mut got = String::new();
        assert!(object(br#"{"a":"x\u00e9\ud83d\ude00\n","b":[1,"]"],"c":-1.5}"#, |k, v| { if let Val::Str(s) = v { got = format!("{k}={s}") } true }).is_some());
        assert_eq!(got, "a=x\u{e9}\u{1f600}\n");
        for bad in ["", "{", "{\"a\"}", "{\"a\":1}x", "{\"a\":\"\\q\"}"] { assert!(object(bad.as_bytes(), |_, _| true).is_none(), "{bad}"); }
    }
    #[test]
    fn reads_arrays() {
        let mut got = Vec::new();
        let all = br#" [ "a]", -2, true, null, {"k":[1]}, [] ] "#;
        assert!(array(all, |v| { got.push(match v { Val::Str(s) => s.into_owned(), Val::Num(n) => n.into(), Val::Bool(b) => b.to_string(), Val::Null => "null".into(), Val::Raw(r) => r.into() }); true }).is_some());
        assert_eq!(got, ["a]", "-2", "true", "null", r#"{"k":[1]}"#, "[]"]);
        assert!(array(b"[]", |_| false).is_some());
        for bad in ["", "[", "[1,]", "[1 2]", "[1]x", "{}"] { assert!(array(bad.as_bytes(), |_| true).is_none(), "{bad}"); }
    }
    #[test]
    fn writes_escaped_text_and_dates() {
        let mut o = vec![]; str(&mut o, b"a\"\\\n\x01"); assert_eq!(o, br#""a\"\\\n\u0001""#);
        let mut o = vec![]; rfc3339(&mut o, 951_782_400_000_001); assert_eq!(o, b"2000-02-29T00:00:00.000001Z");
        o.clear(); rfc3339(&mut o, -1); assert_eq!(o, b"1969-12-31T23:59:59.999999Z");
        o.clear(); rfc3339(&mut o, 253_402_300_800_000_000); assert_eq!(o, b"10000-01-01T00:00:00.000000Z");
    }
    #[test]
    fn writes_signed_integers_and_padding() {
        let mut out = Vec::new();
        num(&mut out, i64::MIN, 0);
        assert_eq!(out, b"-9223372036854775808");
        out.clear();
        num(&mut out, -4, 4);
        assert_eq!(out, b"-004");
    }

}
