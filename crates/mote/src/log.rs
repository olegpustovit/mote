//! One JSON line per event, built in a reused buffer, one write(2).
//! A reader that stops reading does not stop the app: lines without room are dropped and counted.
use crate::{json, rt};
use std::{cell::RefCell, io::{self, ErrorKind, Write}, os::fd::{AsFd, AsRawFd}, panic::PanicHookInfo, sync::OnceLock, time::{SystemTime, UNIX_EPOCH}};
thread_local!(static LINE: RefCell<Lines> = const { RefCell::new(Lines { b: Vec::new(), lost: 0 }) });
pub(crate) fn release_buffer() { LINE.with_borrow_mut(|l| if l.b.is_empty() { l.b = Vec::new() }); }
/// A field's value: `log::event("info", "saved", &[("id", F::S(id)), ("bytes", F::N(n))])`.
pub enum F<'a> { S(&'a str), N(i64) }
/// Writes one JSON line to standard error, unless its reader is stuck. The first line that fits again is
/// "log lines dropped", with their number.
pub fn event(level: &str, msg: &str, fields: &[(&str, F)]) { LINE.with_borrow_mut(|l| l.event(&mut io::stderr(), level, msg, fields)); }

/// A panic message does not wait for a stuck reader either.
pub(crate) fn guard_panics() {
    type Hook = Box<dyn Fn(&PanicHookInfo<'_>) + Send + Sync>;
    // In a static, because a box for it would keep a page of the heap from being returned in every idle app.
    static PRINT: OnceLock<Hook> = OnceLock::new();
    PRINT.get_or_init(|| {
        let print = std::panic::take_hook();
        std::panic::set_hook(Box::new(|info| if let Some(print) = PRINT.get() && room(&io::stderr()) { print(info) }));
        print
    });
}

/// What a writable pipe takes without waiting, also from several writers.
const PIECE: usize = 4096;
/// Whether a write of PIECE bytes returns at once.
fn room(to: &impl AsFd) -> bool { cfg!(miri) || rt::writable(to.as_fd().as_raw_fd()) }

/// `b` is empty between events, unless a long line got stuck half way. Its rest goes out before anything else.
struct Lines { b: Vec<u8>, lost: i64 }
impl Lines {
    fn event(&mut self, to: &mut (impl Write + AsFd), level: &str, msg: &str, fields: &[(&str, F)]) {
        self.write(to);
        if !self.b.is_empty() { self.lost += 1; return }
        if self.lost > 0 { line(&mut self.b, "error", "log lines dropped", &[("lines", F::N(self.lost))]) }
        line(&mut self.b, level, msg, fields);
        if self.write(to) { self.lost = 0 } else { self.b.clear(); self.lost += 1 }
    }
    /// False if nothing could be written.
    fn write(&mut self, to: &mut (impl Write + AsFd)) -> bool {
        let mut at = 0;
        while at < self.b.len() && room(to) {
            match to.write(&self.b[at..self.b.len().min(at + PIECE)]) {
                Ok(n @ 1..) => at += n,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                _ => break,
            }
        }
        self.b.drain(..at);
        at > 0
    }
}

fn line(b: &mut Vec<u8>, level: &str, msg: &str, fields: &[(&str, F)]) {
    b.extend_from_slice(b"{\"ts\":\"");
    json::rfc3339(b, SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_micros() as i64));
    b.extend_from_slice(b"\",\"level\":\""); b.extend_from_slice(level.as_bytes());
    b.extend_from_slice(b"\",\"msg\":"); json::str(b, msg.as_bytes());
    for (k, v) in fields { b.push(b','); json::str(b, k.as_bytes()); b.push(b':'); match v { F::S(s) => json::str(b, s.as_bytes()), F::N(n) => json::num(b, *n, 1) } }
    b.extend_from_slice(b"}\n");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Read, time::{Duration, Instant}};

    #[test]
    #[cfg_attr(miri, ignore)]
    fn a_stuck_reader_costs_lines_and_no_time() {
        let long = "x".repeat(5 * PIECE);
        // Short lines fill the pipe between lines, long ones in the middle of one.
        for text in ["short", &long] {
            let (mut reader, mut writer) = io::pipe().unwrap();
            let mut lines = Lines { b: Vec::new(), lost: 0 };
            let start = Instant::now();
            for n in 0..3000 { lines.event(&mut writer, "info", text, &[("n", F::N(n))]); }
            assert!(lines.lost > 0 && start.elapsed() < Duration::from_secs(1));
            let half = lines.b.len();
            assert_eq!(half > 0, text == long);
            // Room again: the rest of the line, the number, and the new line.
            // A user with many pipes gets new ones of one page, which take the rest of a long line in two goes.
            let (mut got, mut piece, mut sent) = (Vec::new(), vec![0; 1 << 20], 3000);
            loop {
                let n = reader.read(&mut piece).unwrap();
                got.extend_from_slice(&piece[..n]);
                lines.event(&mut writer, "info", "after", &[]);
                if lines.lost == 0 { break }
                sent += 1;
                assert!(sent < 3010);
            }
            assert_eq!(lines.b.len(), 0);
            drop(writer);
            reader.read_to_end(&mut got).unwrap();
            let got: Vec<_> = str::from_utf8(&got).unwrap().lines().collect();
            for line in &got { serde_json::from_str::<serde_json::Value>(line).unwrap(); }
            let [whole @ .., told, after] = &got[..] else { panic!() };
            assert!(after.contains("after") && told.ends_with(&format!("\"log lines dropped\",\"lines\":{}}}", sent - whole.len())), "{told}");
        }
    }
}
