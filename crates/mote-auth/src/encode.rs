//! Randomness from the kernel, base64 and percent coding.
use std::io;

/// Bytes from getrandom(2), which blocks only before the system has gathered entropy at boot.
pub fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut b = [0u8; N];
    let mut at = 0;
    while at < N {
        // SAFETY: the pointer and length describe the unfilled rest of `b`.
        let n = unsafe { libc::getrandom(b[at..].as_mut_ptr().cast(), N - at, 0) };
        if n < 0 { let e = io::Error::last_os_error(); if e.kind() == io::ErrorKind::Interrupted { continue } return Err(e) }
        at += n as usize;
    }
    Ok(b)
}

/// A fresh 256-bit secret as 43 URL-safe characters.
pub fn secret() -> io::Result<String> { Ok(base64url(&random::<32>()?)) }

fn base64_with(table: &[u8; 64], data: &[u8]) -> String {
    let mut o = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = c.iter().enumerate().fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..=c.len() { o.push(table[(n >> (18 - 6 * i) & 63) as usize] as char) }
    }
    o
}
/// Unpadded, as JWTs and PKCE write it.
pub fn base64url(data: &[u8]) -> String { base64_with(b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_", data) }
/// Padded standard alphabet, for HTTP Basic.
pub fn base64(data: &[u8]) -> String {
    let mut o = base64_with(b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/", data);
    while !o.len().is_multiple_of(4) { o.push('=') }
    o
}
pub fn base64url_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.trim_end_matches('=');
    if s.len() % 4 == 1 { return None }
    let (mut o, mut acc, mut bits) = (Vec::with_capacity(s.len() * 3 / 4), 0u32, 0);
    for c in s.bytes() {
        let v = match c { b'A'..=b'Z' => c - b'A', b'a'..=b'z' => c - b'a' + 26, b'0'..=b'9' => c - b'0' + 52, b'-' => 62, b'_' => 63, _ => return None };
        acc = (acc << 6 | u32::from(v)) & 0xfff;
        bits += 6;
        if bits >= 8 { bits -= 8; o.push((acc >> bits) as u8) }
    }
    Some(o)
}

/// Percent-encodes everything but the unreserved characters, for queries and form bodies.
pub fn percent(o: &mut String, s: &str) {
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { o.push(b as char) } else { o.push_str(&format!("%{b:02X}")) }
    }
}
pub(crate) fn unpercent(s: &str) -> Option<String> {
    let mut o = Vec::with_capacity(s.len());
    let mut b = s.bytes();
    while let Some(c) = b.next() {
        o.push(match c {
            b'+' => b' ',
            b'%' => { let (h, l) = ((b.next()? as char).to_digit(16)?, (b.next()? as char).to_digit(16)?); (h * 16 + l) as u8 }
            c => c,
        });
    }
    String::from_utf8(o).ok()
}
/// The decoded value of `name` in a query string. None when absent; an error when repeated or garbled.
pub fn param(query: &str, name: &str) -> Result<Option<String>, ()> {
    let mut found = query.split('&').map(|p| p.split_once('=').unwrap_or((p, ""))).filter(|p| unpercent(p.0).as_deref() == Some(name));
    let Some(first) = found.next() else { return Ok(None) };
    if found.next().is_some() { return Err(()) }
    unpercent(first.1).map(Some).ok_or(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn base64_matches_rfc_4648() {
        for (raw, b64) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE="), ("foobar", "Zm9vYmFy")] {
            assert_eq!(base64(raw.as_bytes()), b64);
            assert_eq!(base64url(raw.as_bytes()), b64.trim_end_matches('='));
            assert_eq!(base64url_decode(b64).unwrap(), raw.as_bytes());
        }
        assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
        for bad in ["a", "ab+/", "ab c", "Zm9vY"] { assert!(base64url_decode(bad).is_none(), "{bad}"); }
    }
    #[test]
    fn secrets_differ_and_percent_coding_round_trips() {
        let (a, b) = (secret().unwrap(), secret().unwrap());
        assert!(a.len() == 43 && a != b);
        let mut o = String::from("x=");
        percent(&mut o, "a b&=%/é~");
        assert_eq!(o, "x=a%20b%26%3D%25%2F%C3%A9~");
        assert_eq!(param(&o, "x"), Ok(Some("a b&=%/é~".into())));
        o.clear();
        percent(&mut o, "\x60");
        assert_eq!(o, "%60");
        assert_eq!(param("y=1", "x"), Ok(None));
        for bad in ["x=1&x=2", "x=1&%78=2", "x=%zz", "x=%2", "x=%ff"] { assert_eq!(param(bad, "x"), Err(()), "{bad}"); }
    }
}
