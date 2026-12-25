//! Shared HTTP/1.x line and field grammar. Framing policy belongs to each caller.

#[derive(Clone, Copy, Debug)]
pub(crate) enum Error { Partial, Syntax, Fields }

pub(crate) fn token(s: &[u8]) -> bool {
    !s.is_empty() && s.iter().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_\x60|~".contains(b))
}

pub(crate) fn line<'a>(rest: &mut &'a [u8]) -> Result<&'a [u8], Error> {
    let end = rest.iter().position(|&b| b == b'\n').ok_or(Error::Partial)?;
    let line = rest[..end].strip_suffix(b"\r").ok_or(Error::Syntax)?;
    *rest = &rest[end + 1..];
    Ok(line)
}

pub(crate) fn version(s: &[u8]) -> Result<bool, Error> {
    match s { b"HTTP/1.1" => Ok(true), b"HTTP/1.0" => Ok(false), _ => Err(Error::Syntax) }
}

pub(crate) fn value(s: &[u8]) -> bool {
    s.iter().all(|&b| b == b'\t' || b >= b' ' && b != 127)
}

pub(crate) fn ows(s: &[u8]) -> &[u8] {
    let start = s.iter().position(|b| !matches!(b, b' ' | b'\t')).unwrap_or(s.len());
    let s = &s[start..];
    let end = s.iter().rposition(|b| !matches!(b, b' ' | b'\t')).map_or(0, |i| i + 1);
    &s[..end]
}

pub(crate) type Field<'a> = (&'a [u8], &'a [u8]);

pub(crate) fn field<'a>(rest: &mut &'a [u8], left: &mut usize) -> Result<Option<Field<'a>>, Error> {
    let line = line(rest)?;
    if line.is_empty() { return Ok(None) }
    *left = left.checked_sub(1).ok_or(Error::Fields)?;
    let at = line.iter().position(|&b| b == b':').ok_or(Error::Syntax)?;
    let (name, val) = (&line[..at], &line[at + 1..]);
    if !token(name) || !value(val) { return Err(Error::Syntax) }
    Ok(Some((name, ows(val))))
}

/// A decimal length with a distinct result for a syntactically valid overflow.
pub(crate) fn decimal(s: &[u8]) -> Result<Option<usize>, Error> {
    if s.is_empty() { return Err(Error::Syntax) }
    let mut n = Some(0usize);
    for &b in s {
        if !b.is_ascii_digit() { return Err(Error::Syntax) }
        n = n.and_then(|n| n.checked_mul(10)?.checked_add(usize::from(b - b'0')));
    }
    Ok(n)
}
