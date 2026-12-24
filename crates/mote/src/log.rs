//! One JSON line per event, built in a reused buffer, one write(2).
use crate::json;
use std::{cell::RefCell, io::Write, time::{SystemTime, UNIX_EPOCH}};
thread_local!(static LINE: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) });
pub(crate) fn release_buffer() { LINE.with_borrow_mut(|b| *b = Vec::new()); }
pub enum F<'a> { S(&'a str), N(i64) }
pub fn event(level: &str, msg: &str, fields: &[(&str, F)]) {
    LINE.with_borrow_mut(|b| {
        b.clear();
        b.extend_from_slice(b"{\"ts\":\"");
        json::rfc3339(b, SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_micros() as i64));
        b.extend_from_slice(b"\",\"level\":\""); b.extend_from_slice(level.as_bytes());
        b.extend_from_slice(b"\",\"msg\":"); json::str(b, msg.as_bytes());
        for (k, v) in fields { b.push(b','); json::str(b, k.as_bytes()); b.push(b':'); match v { F::S(s) => json::str(b, s.as_bytes()), F::N(n) => json::num(b, *n, 1) } }
        b.extend_from_slice(b"}\n");
        let _ = std::io::stderr().write_all(b);
    });
}
