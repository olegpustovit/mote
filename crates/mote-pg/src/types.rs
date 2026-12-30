use crate::bad;
use std::{fmt::Write as _, io};

/// Binary parameters. PostgreSQL resolves casts from the type of the variant.
#[derive(Clone, Copy, Debug)]
pub enum Param<'a> {
    /// Infer the type from the SQL, for example `$1::text`.
    Null,
    Text(&'a str),
    Int2(i16),
    Int4(i32),
    Int8(i64),
    Bool(bool),
    Bytea(&'a [u8]),
    /// Microseconds since 2000-01-01 UTC. PostgreSQL uses i64::MIN/MAX for infinities.
    TimestampTz(i64),
    Uuid([u8; 16]),
    Jsonb(&'a str),
    TextArray(&'a [&'a str]),
    Int8Array(&'a [i64]),
    Float4(f32),
    Float8(f64),
    /// Days since 2000-01-01. PostgreSQL uses i32::MIN/MAX for infinities.
    Date(i32),
    /// A `numeric` written out, such as `"-12.50"`. PostgreSQL reads and checks the text.
    Numeric(&'a str),
}

impl Param<'_> {
    pub(crate) fn oid(&self) -> u32 {
        match self {
            Self::Null => 0, Self::Text(_) => 25, Self::Int2(_) => 21, Self::Int4(_) => 23,
            Self::Int8(_) => 20, Self::Bool(_) => 16, Self::Bytea(_) => 17,
            Self::TimestampTz(_) => 1184, Self::Uuid(_) => 2950, Self::Jsonb(_) => 3802,
            Self::TextArray(_) => 1009, Self::Int8Array(_) => 1016,
            Self::Float4(_) => 700, Self::Float8(_) => 701, Self::Date(_) => 1082, Self::Numeric(_) => 1700,
        }
    }

    /// The wire format of the value: 0 for text, 1 for binary.
    pub(crate) fn format(&self) -> u16 { u16::from(!matches!(self, Self::Numeric(_))) }

    pub(crate) fn write(&self, out: &mut Vec<u8>) -> io::Result<()> {
        match self {
            Self::Null => out.extend_from_slice(&(-1i32).to_be_bytes()),
            Self::Text(s) => field(out, s.as_bytes())?,
            Self::Int2(n) => field(out, &n.to_be_bytes())?,
            Self::Int4(n) | Self::Date(n) => field(out, &n.to_be_bytes())?,
            Self::Float4(n) => field(out, &n.to_be_bytes())?,
            Self::Float8(n) => field(out, &n.to_be_bytes())?,
            Self::Numeric(s) => field(out, s.as_bytes())?,
            Self::Int8(n) | Self::TimestampTz(n) => field(out, &n.to_be_bytes())?,
            Self::Bool(b) => field(out, &[u8::from(*b)])?,
            Self::Bytea(b) => field(out, b)?,
            Self::Uuid(b) => field(out, b)?,
            Self::Jsonb(s) => {
                length(out, s.len() + 1)?;
                out.push(1);
                out.extend_from_slice(s.as_bytes());
            }
            Self::TextArray(a) => array(out, 25, a.len(), |out| {
                for s in *a { field(out, s.as_bytes())?; }
                Ok(())
            })?,
            Self::Int8Array(a) => array(out, 20, a.len(), |out| {
                for n in *a { field(out, &n.to_be_bytes())?; }
                Ok(())
            })?,
        }
        Ok(())
    }
}

fn length(out: &mut Vec<u8>, n: usize) -> io::Result<()> {
    out.extend_from_slice(&i32::try_from(n).map_err(|_| bad("parameter too large"))?.to_be_bytes());
    Ok(())
}
fn field(out: &mut Vec<u8>, bytes: &[u8]) -> io::Result<()> {
    length(out, bytes.len())?;
    out.extend_from_slice(bytes);
    Ok(())
}
fn array(out: &mut Vec<u8>, oid: u32, n: usize, write: impl FnOnce(&mut Vec<u8>) -> io::Result<()>) -> io::Result<()> {
    let at = out.len();
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&u32::from(n != 0).to_be_bytes()); // dimensions
    out.extend_from_slice(&[0; 4]); // no NULL elements
    out.extend_from_slice(&oid.to_be_bytes());
    if n != 0 {
        length(out, n)?;
        out.extend_from_slice(&1u32.to_be_bytes()); // lower bound
        write(out)?;
    }
    let len = i32::try_from(out.len() - at - 4).map_err(|_| bad("array too large"))?;
    out[at..at + 4].copy_from_slice(&len.to_be_bytes());
    Ok(())
}

pub(crate) struct Read<'a>(pub(crate) &'a [u8]);
impl<'a> Read<'a> {
    pub(crate) fn bytes(&mut self, n: usize) -> io::Result<&'a [u8]> {
        let (bytes, rest) = self.0.split_at_checked(n).ok_or_else(|| bad("truncated PostgreSQL field"))?;
        self.0 = rest;
        Ok(bytes)
    }
    pub(crate) fn take<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        Ok(self.bytes(N)?.try_into().unwrap())
    }
    pub(crate) fn cstr(&mut self) -> io::Result<&'a str> {
        let n = self.0.iter().position(|&b| b == 0).ok_or_else(|| bad("unterminated PostgreSQL string"))?;
        let bytes = self.bytes(n + 1)?;
        text(&bytes[..n])
    }
    fn field(&mut self) -> io::Result<Option<&'a [u8]>> {
        match i32::from_be_bytes(self.take()?) {
            -1 => Ok(None),
            n if n >= 0 => self.bytes(n as usize).map(Some),
            _ => Err(bad("invalid PostgreSQL field length")),
        }
    }
    pub(crate) fn end(&self) -> io::Result<()> {
        if self.0.is_empty() { Ok(()) } else { Err(bad("trailing bytes in PostgreSQL message")) }
    }
}

/// A cursor over one row. Each accessor consumes one column and borrows any variable-length data.
/// Use the accessor matching the SQL result type. Typed accessors distinguish NULL from invalid data.
pub struct Row<'a> { data: Read<'a>, remaining: u16 }
impl<'a> Row<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> io::Result<Self> {
        let mut data = Read(bytes);
        let remaining = u16::from_be_bytes(data.take()?);
        Ok(Self { data, remaining })
    }
    #[cfg(test)]
    pub(crate) fn remaining(&self) -> u16 { self.remaining }
    /// Reads the next column as raw binary bytes. NULL or an invalid field yields None.
    #[inline]
    pub fn col(&mut self) -> Option<&'a [u8]> { self.raw().ok().flatten() }
    pub fn raw(&mut self) -> io::Result<Option<&'a [u8]>> {
        self.remaining = self.remaining.checked_sub(1).ok_or_else(|| bad("no more PostgreSQL columns"))?;
        let field = self.data.field()?;
        if self.remaining == 0 { self.data.end()?; }
        Ok(field)
    }
    #[inline]
    pub fn text(&mut self) -> io::Result<Option<&'a str>> { self.raw()?.map(text).transpose() }
    pub fn int2(&mut self) -> io::Result<Option<i16>> { self.fixed().map(|n| n.map(i16::from_be_bytes)) }
    pub fn int4(&mut self) -> io::Result<Option<i32>> { self.fixed().map(|n| n.map(i32::from_be_bytes)) }
    #[inline]
    pub fn int8(&mut self) -> io::Result<Option<i64>> { self.fixed().map(|n| n.map(i64::from_be_bytes)) }
    #[inline]
    pub fn bool(&mut self) -> io::Result<Option<bool>> {
        match self.fixed()? { Some([0]) => Ok(Some(false)), Some([1]) => Ok(Some(true)), None => Ok(None), _ => Err(bad("invalid PostgreSQL bool")) }
    }
    pub fn bytea(&mut self) -> io::Result<Option<&'a [u8]>> { self.raw() }
    /// Microseconds since 2000-01-01 UTC. PostgreSQL uses i64::MIN/MAX for infinities.
    pub fn timestamptz(&mut self) -> io::Result<Option<i64>> { self.int8() }
    pub fn uuid(&mut self) -> io::Result<Option<[u8; 16]>> { self.fixed() }
    pub fn jsonb(&mut self) -> io::Result<Option<&'a str>> {
        self.raw()?.map(|s| text(s.strip_prefix(&[1]).ok_or_else(|| bad("unsupported jsonb format"))?)).transpose()
    }
    pub fn float4(&mut self) -> io::Result<Option<f32>> { self.fixed().map(|n| n.map(f32::from_be_bytes)) }
    pub fn float8(&mut self) -> io::Result<Option<f64>> { self.fixed().map(|n| n.map(f64::from_be_bytes)) }
    /// Days since 2000-01-01. PostgreSQL uses i32::MIN/MAX for infinities.
    pub fn date(&mut self) -> io::Result<Option<i32>> { self.int4() }
    /// A `numeric` written out as PostgreSQL would, with every digit of its scale. Also `NaN` and `Infinity`.
    pub fn numeric(&mut self) -> io::Result<Option<String>> { self.raw()?.map(numeric).transpose() }
    pub fn text_array(&mut self) -> io::Result<Option<Array<'a, &'a str>>> { self.array(25, text) }
    pub fn int8_array(&mut self) -> io::Result<Option<Array<'a, i64>>> {
        self.array(20, |b| fixed(b).map(i64::from_be_bytes))
    }
    fn fixed<const N: usize>(&mut self) -> io::Result<Option<[u8; N]>> { self.raw()?.map(fixed).transpose() }
    fn array<T>(&mut self, oid: u32, decode: fn(&'a [u8]) -> io::Result<T>) -> io::Result<Option<Array<'a, T>>> {
        let Some(bytes) = self.raw()? else { return Ok(None); };
        let mut data = Read(bytes);
        let dims = u32::from_be_bytes(data.take()?);
        let flags = u32::from_be_bytes(data.take()?);
        let element = u32::from_be_bytes(data.take()?);
        if dims > 1 || flags > 1 || element != oid { return Err(bad("expected a one-dimensional PostgreSQL array")); }
        let remaining = if dims == 0 { 0 } else {
            let n = u32::from_be_bytes(data.take()?);
            let _lower_bound = data.take::<4>()?;
            n
        };
        if remaining == 0 { data.end()?; }
        Ok(Some(Array { data, remaining, decode }))
    }
}

/// The binary form is a sign, a scale and base-10000 digits, the first worth 10000^weight.
fn numeric(bytes: &[u8]) -> io::Result<String> {
    let mut data = Read(bytes);
    let count = usize::from(u16::from_be_bytes(data.take()?));
    let weight = i32::from(i16::from_be_bytes(data.take()?));
    let sign = u16::from_be_bytes(data.take()?);
    let scale = usize::from(u16::from_be_bytes(data.take()?));
    let digits = data.bytes(count * 2)?;
    data.end()?;
    match sign {
        0 | 0x4000 if scale <= 0x3fff => {}
        0xc000 => return Ok("NaN".into()),
        0xd000 => return Ok("Infinity".into()),
        0xf000 => return Ok("-Infinity".into()),
        _ => return Err(bad("invalid PostgreSQL numeric")),
    }
    if digits.chunks(2).any(|d| u16::from_be_bytes([d[0], d[1]]) > 9999) { return Err(bad("invalid PostgreSQL numeric")); }
    let digit = |i: i32| usize::try_from(i).ok().and_then(|i| digits.get(i * 2..i * 2 + 2)).map_or(0, |d| u16::from_be_bytes([d[0], d[1]]));
    let mut out = String::from(if sign == 0 { "" } else { "-" });
    if weight < 0 { out.push('0'); } else {
        let _ = write!(out, "{}", digit(0));
        for i in 1..=weight { let _ = write!(out, "{:04}", digit(i)); }
    }
    if scale > 0 {
        out.push('.');
        let end = out.len() + scale;
        let mut i = weight + 1;
        while out.len() < end { let _ = write!(out, "{:04}", digit(i)); i += 1; }
        out.truncate(end);
    }
    Ok(out)
}

fn text(bytes: &[u8]) -> io::Result<&str> { std::str::from_utf8(bytes).map_err(|_| bad("invalid PostgreSQL UTF-8")) }
fn fixed<const N: usize>(bytes: &[u8]) -> io::Result<[u8; N]> { bytes.try_into().map_err(|_| bad("invalid PostgreSQL field width")) }

/// Borrowed elements of a one-dimensional array, including SQL NULL elements.
pub struct Array<'a, T> { data: Read<'a>, remaining: u32, decode: fn(&'a [u8]) -> io::Result<T> }
impl<T> Iterator for Array<'_, T> {
    type Item = io::Result<Option<T>>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 { return None; }
        self.remaining -= 1;
        let value = self.data.field().and_then(|v| {
            if self.remaining == 0 { self.data.end()?; }
            v.map(self.decode).transpose()
        });
        if value.is_err() { self.remaining = 0; }
        Some(value)
    }
}
