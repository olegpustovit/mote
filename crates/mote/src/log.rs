//! One JSON line per event, built in a reused buffer, one write(2). The lines about requests wait for the end of the
//! runtime's turn, or for the next event, and share a write.
//! A reader that stops reading does not stop the app: lines without room are dropped and counted.
use crate::{json, rt};
use std::{cell::RefCell, io::{self, ErrorKind, Write}, os::fd::{AsFd, AsRawFd}, panic::PanicHookInfo, sync::{Mutex, OnceLock, atomic::{AtomicBool, AtomicI64, Ordering::{Acquire, Relaxed, Release}}}, time::{SystemTime, UNIX_EPOCH}};
thread_local!(static LINE: RefCell<Lines> = const { RefCell::new(Lines { b: Vec::new(), new: 0, lost: 0 }) });
// A partial line must finish before any other loop writes its next line.
static TAIL: Tail = Tail::new();
static PATHS: OnceLock<fn(&str) -> &str> = OnceLock::new();

/// Maps paths in the engine's request logs, on all loops. Set once before serving requests.
/// The mapper receives the path without its query. Returning an empty string omits the field.
pub fn paths(f: fn(&str) -> &str) { assert!(PATHS.set(f).is_ok(), "log::paths already set") }

/// The first field is the path, so it can be left out without rebuilding the other fields.
pub(crate) fn path_fields<'a, 'b>(fields: &'a mut [(&'static str, F<'b>)], path: &'b str) -> &'a [(&'static str, F<'b>)] {
    let path = if let Some(f) = PATHS.get() {
        let path = f(path);
        if path.is_empty() { return &fields[1..] }
        path
    } else { path };
    fields[0].1 = F::S(path);
    fields
}

pub(crate) fn cut_short(e: &io::Error) {
    let error = if PATHS.get().is_some() { format!("{:?}", e.kind()) } else { e.to_string() };
    event("error", "reply cut short", &[("error", F::S(&error))]);
}

struct Tail { bytes: Mutex<Vec<u8>>, pending: AtomicBool, lost: AtomicI64 }
impl Tail {
    const fn new() -> Self { Self { bytes: Mutex::new(Vec::new()), pending: AtomicBool::new(false), lost: AtomicI64::new(0) } }
    fn drain(&self, to: &mut (impl Write + AsFd), b: &mut Vec<u8>) -> bool {
        if b.is_empty() { return true }
        let n = write(to, b);
        b.drain(..n);
        if !b.is_empty() { return false }
        *b = Vec::new();
        self.pending.store(false, Release);
        true
    }
}
pub(crate) fn tail_pending() -> bool { TAIL.pending.load(Acquire) || TAIL.lost.load(Relaxed) != 0 }
pub(crate) fn share() { LINE.with_borrow_mut(|l| l.share(&mut io::stderr(), &TAIL)) }
pub(crate) fn retire() { LINE.with_borrow_mut(|l| l.leave_lost(&TAIL)) }
pub(crate) fn release_buffer() { LINE.with_borrow_mut(|l| if l.b.is_empty() { l.b = Vec::new() }); }
/// A field's value: `log::event("info", "saved", &[("id", F::S(id)), ("bytes", F::N(n))])`.
pub enum F<'a> { S(&'a str), N(i64) }
/// Writes one JSON line to standard error, unless its reader is stuck. The first line that fits again is
/// "log lines dropped", with their number.
pub fn event(level: &str, msg: &str, fields: &[(&str, F)]) { LINE.with_borrow_mut(|l| { l.add(&mut io::stderr(), level, msg, fields); l.flush(&mut io::stderr()) }); }
/// As `event`, but written with the others of this turn. Only on the runtime's thread, which calls `flush`.
pub(crate) fn later(level: &str, msg: &str, fields: &[(&str, F)]) { LINE.with_borrow_mut(|l| l.add(&mut io::stderr(), level, msg, fields)); }
/// Writes what `later` left.
pub(crate) fn flush() { LINE.with_borrow_mut(|l| if l.new > 0 { l.flush(&mut io::stderr()) }) }

/// A panic message does not wait for a stuck reader either.
pub(crate) fn guard_panics() {
    type Hook = Box<dyn Fn(&PanicHookInfo<'_>) + Send + Sync>;
    // In a static, because a box for it would keep a page of the heap from being returned in every idle app.
    static PRINT: OnceLock<Hook> = OnceLock::new();
    PRINT.get_or_init(|| {
        let print = std::panic::take_hook();
        std::panic::set_hook(Box::new(|info| {
            // Panic payloads may quote a request target, even on a failed string index.
            let redact = PATHS.get().is_some();
            if !rt::concurrent_logs() {
                // First the requests before it, in case the process ends here.
                let _ = LINE.try_with(|l| if let Ok(mut l) = l.try_borrow_mut() {
                    let mut to = io::stderr();
                    // This loop must keep a partial panic line in its own buffer, as it does for other events.
                    if redact { panic_fields(info, true, |fields| l.add(&mut to, "error", "panic", fields)); }
                    if l.new > 0 { l.flush(&mut to) }
                });
                if !redact && let Some(print) = PRINT.get() && room(&io::stderr()) { print(info) }
                return;
            }
            if let Ok(mut tail) = TAIL.bytes.try_lock() {
                // The default panic hook may write a message longer than a pipe can take.
                let mut to = io::stderr();
                if TAIL.drain(&mut to, &mut tail) && room(&to) {
                    let mut b = Vec::new();
                    panic_fields(info, redact, |fields| line(&mut b, "error", "panic", fields));
                    if let Ok(n) = to.write(&b) && n > 0 && n < b.len() {
                        b.drain(..n);
                        *tail = b;
                        TAIL.pending.store(true, Release);
                    }
                }
            }
        }));
        print
    });
}

fn panic_fields(info: &PanicHookInfo<'_>, redact: bool, emit: impl FnOnce(&[(&str, F)])) {
    let source = info.location();
    let line_no = source.map_or(0, |l| i64::from(l.line()));
    if redact {
        let file = source.map_or("", |l| l.file());
        let column = source.map_or(0, |l| i64::from(l.column()));
        emit(&[("file", F::S(file)), ("line", F::N(line_no)), ("column", F::N(column))]);
    } else {
        let text = info.payload_as_str().unwrap_or("non-string panic");
        emit(&[("error", F::S(&text[..text.floor_char_boundary(256)])), ("line", F::N(line_no))]);
    }
}

/// What a writable pipe takes without waiting, also from several writers.
const PIECE: usize = 4096;
/// Whether a write of PIECE bytes returns at once.
fn room(to: &impl AsFd) -> bool { cfg!(miri) || rt::writable(to.as_fd().as_raw_fd()) }

/// `b` holds `new` lines that wait for `flush`. With `new` 0 it is empty, unless a long line got stuck half way: its
/// rest goes out before anything else.
struct Lines { b: Vec<u8>, new: i64, lost: i64 }
impl Lines {
    fn leave_lost(&mut self, shared: &Tail) {
        let lost = std::mem::take(&mut self.lost);
        if lost != 0 { shared.lost.fetch_add(lost, Relaxed); }
    }
    fn collect_lost(&mut self, shared: &Tail) {
        if shared.lost.load(Relaxed) != 0 { self.lost += shared.lost.swap(0, Relaxed); }
    }
    fn share(&mut self, to: &mut (impl Write + AsFd), shared: &Tail) {
        self.flush(to);
        if self.b.is_empty() { return }
        let mut tail = shared.bytes.lock().unwrap_or_else(|e| e.into_inner());
        if tail.is_empty() {
            *tail = std::mem::take(&mut self.b);
            shared.pending.store(true, Release);
        } else {
            self.lost += self.b.iter().filter(|&&b| b == b'\n').count() as i64;
            self.b.clear();
        }
    }
    fn add(&mut self, to: &mut (impl Write + AsFd), level: &str, msg: &str, fields: &[(&str, F)]) {
        if self.new == 0 {
            self.write(to);
            if !self.b.is_empty() { self.lost += 1; return }
            if rt::concurrent_logs() { self.collect_lost(&TAIL) }
            if self.lost > 0 { line(&mut self.b, "error", "log lines dropped", &[("lines", F::N(self.lost))]) }
        }
        line(&mut self.b, level, msg, fields);
        self.new += 1;
        if self.b.len() >= PIECE { self.flush(to) }
    }
    fn flush(&mut self, to: &mut (impl Write + AsFd)) {
        if self.new == 0 { return }
        let lost = std::mem::take(&mut self.lost);
        if !self.write(to) { self.b.clear(); self.lost = lost + self.new }
        self.new = 0;
    }
    /// False if nothing could be written.
    fn write(&mut self, to: &mut (impl Write + AsFd)) -> bool {
        if self.b.is_empty() { return false }
        if rt::concurrent_logs() { return self.write_parallel(to, &TAIL) }
        let at = write(to, &self.b);
        self.b.drain(..at);
        at > 0
    }
    fn write_parallel(&mut self, to: &mut (impl Write + AsFd), shared: &Tail) -> bool {
        let mut tail = shared.bytes.lock().unwrap_or_else(|e| e.into_inner());
        if !shared.drain(to, &mut tail) { return false }
        let at = write(to, &self.b);
        if at == 0 { return false }
        let mut rest = &self.b[at..];
        if !rest.is_empty() && self.b[at - 1] != b'\n' {
            let end = rest.iter().position(|&b| b == b'\n').map_or(rest.len(), |i| i + 1);
            tail.extend_from_slice(&rest[..end]);
            shared.pending.store(true, Release);
            rest = &rest[end..];
        }
        self.lost += rest.iter().filter(|&&b| b == b'\n').count() as i64;
        self.b.clear();
        true
    }
}
fn write(to: &mut (impl Write + AsFd), b: &[u8]) -> usize {
    let mut at = 0;
    while at < b.len() && room(to) {
        let mut end = b.len().min(at + PIECE);
        if end < b.len() && let Some(n) = b[at..end].iter().rposition(|&c| c == b'\n') { end = at + n + 1 }
        match to.write(&b[at..end]) {
            Ok(n @ 1..) => at += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            _ => break,
        }
    }
    at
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
    #[test]
    fn retired_writers_report_their_last_losses_through_the_survivor() {
        let tail = Tail::new();
        std::thread::scope(|scope| {
            for lost in [12, 49] {
                let tail = &tail;
                scope.spawn(move || {
                    let mut l = Lines { b: Vec::new(), new: 0, lost };
                    l.leave_lost(tail);
                    assert_eq!(l.lost, 0);
                });
            }
        });
        let (reader, mut writer) = io::pipe().unwrap();
        let mut survivor = Lines { b: Vec::new(), new: 0, lost: 3 };
        survivor.collect_lost(&tail);
        survivor.collect_lost(&tail);
        survivor.add(&mut writer, "info", "still serving", &[]);
        survivor.flush(&mut writer);
        drop(writer);
        let mut read = std::io::BufReader::new(reader);
        let mut line = String::new();
        std::io::BufRead::read_line(&mut read, &mut line).unwrap();
        let lost: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(lost["lines"], 64);
    }
    use super::*;
    use std::{io::Read, time::{Duration, Instant}};

    #[test]
    #[cfg_attr(miri, ignore)]
    fn a_stuck_reader_costs_lines_and_no_time() {
        let long = "x".repeat(5 * PIECE);
        // Short lines fill the pipe between lines, long ones in the middle of one.
        for (text, batch) in [("short", 1), (&long, 1), ("short", 7), ("short", 500), (&long, 3)] {
            let (mut reader, mut writer) = io::pipe().unwrap();
            let mut lines = Lines { b: Vec::new(), new: 0, lost: 0 };
            let start = Instant::now();
            for n in 0..3000 {
                    lines.add(&mut writer, "info", text, &[("n", F::N(n))]);
                    if n % batch == batch - 1 { lines.flush(&mut writer) }
                }
            lines.flush(&mut writer);
            assert!(lines.lost > 0 && start.elapsed() < Duration::from_secs(1));
            let half = lines.b.len();
            // Short lines go out whole, also when many share a write.
            assert!(half == 0 || text == long || lines.b.ends_with(b"\n"));
            assert!(half > 0 || text != long || batch > 1);
            // Room again: the rest of the line, the number, and the new line.
            // A user with many pipes gets new ones of one page, which take the rest of a long line in two goes.
            let (mut got, mut piece, mut sent) = (Vec::new(), vec![0; 1 << 20], 3000);
            loop {
                let n = reader.read(&mut piece).unwrap();
                got.extend_from_slice(&piece[..n]);
                lines.add(&mut writer, "info", "after", &[]);
                lines.flush(&mut writer);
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

    #[test]
    #[cfg_attr(miri, ignore)]
    fn lines_that_wait_keep_their_order_and_come_whole() {
        let (mut reader, mut writer) = io::pipe().unwrap();
        const F_SETPIPE_SZ: i32 = 1031;
        unsafe extern "C" { fn fcntl(fd: i32, cmd: i32, ...) -> i32; }
        // SAFETY: the reader owns a pipe, and this command takes a number. One page is what a user with many pipes gets.
        assert!(unsafe { fcntl(reader.as_raw_fd(), F_SETPIPE_SZ, PIECE as i32) } >= PIECE as i32);
        let mut lines = Lines { b: Vec::new(), new: 0, lost: 0 };
        let mut got = vec![0; 1 << 20];
        lines.add(&mut writer, "info", "a", &[]);
        assert!(!rt_readable(&reader) && lines.new == 1 && !lines.b.is_empty());
        lines.add(&mut writer, "error", "b", &[]);
        lines.flush(&mut writer);
        let n = reader.read(&mut got).unwrap();
        let text = str::from_utf8(&got[..n]).unwrap();
        assert!(text.ends_with('\n') && text.lines().count() == 2 && text.find("\"a\"") < text.find("\"b\""));
        // Drain completed writes as a reader would. Linux can give a pipe only one page.
        let mut messages = Vec::new();
        let mut drain = || {
            while rt_readable(&reader) {
                let n = reader.read(&mut got[..PIECE]).unwrap();
                messages.extend_from_slice(&got[..n]);
            }
        };
        for i in 0..40 {
            lines.add(&mut writer, "info", &"y".repeat(100 + i * 7), &[]);
            drain();
        }
        lines.flush(&mut writer);
        drain();
        assert!(messages.ends_with(b"\n"));
        let lengths: Vec<_> = str::from_utf8(&messages).unwrap().lines().map(|line| {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            value["msg"].as_str().unwrap().len()
        }).collect();
        assert_eq!(lengths, (0..40).map(|i| 100 + i * 7).collect::<Vec<_>>());
        assert_eq!((lines.lost, lines.b.len()), (0, 0));
    }
    #[test]
    #[cfg_attr(miri, ignore)]
    fn a_partial_line_precedes_another_threads_line() {
        for grow in [false, true] {
            let (mut reader, writer) = io::pipe().unwrap();
            let tail = Tail::new();
            let long = "a".repeat(128 * PIECE);
            std::thread::scope(|scope| {
                let mut w = writer.try_clone().unwrap();
                let tail = &tail;
                let long = &long;
                scope.spawn(move || {
                    let mut lines = Lines { b: Vec::new(), new: 0, lost: 0 };
                    line(&mut lines.b, "info", long, &[]);
                    if grow {
                        let n = write(&mut w, &lines.b);
                        assert!(n > 0 && n < lines.b.len());
                        lines.b.drain(..n);
                        lines.share(&mut w, tail);
                        assert!(lines.b.is_empty());
                    } else { assert!(lines.write_parallel(&mut w, tail)); }
                    assert!(tail.pending.load(Acquire));
                    assert!(!tail.bytes.lock().unwrap().is_empty());
                }).join().unwrap();
            });
            let mut got = Vec::new();
            std::thread::scope(|scope| {
                let read = scope.spawn(|| reader.read_to_end(&mut got).unwrap());
                let mut w = writer;
                let mut lines = Lines { b: Vec::new(), new: 0, lost: 0 };
                line(&mut lines.b, "info", "second", &[]);
                let end = Instant::now() + Duration::from_secs(1);
                while !lines.write_parallel(&mut w, &tail) {
                    assert!(Instant::now() < end);
                    if lines.b.is_empty() { line(&mut lines.b, "info", "second", &[]); }
                    std::thread::yield_now();
                }
                assert!(!tail.pending.load(Acquire));
                drop(w);
                read.join().unwrap();
            });
            let lines: Vec<serde_json::Value> = str::from_utf8(&got).unwrap().lines().map(|s| serde_json::from_str(s).unwrap()).collect();
            assert_eq!(lines.len(), 2);
            assert_eq!(lines[0]["msg"], long);
            assert_eq!(lines[1]["msg"], "second");
        }
    }
    #[test]
    #[cfg_attr(miri, ignore)]
    fn lines_a_short_pipe_has_no_room_for_are_counted() {
        unsafe extern "C" { fn fcntl(fd: i32, cmd: i32, ...) -> i32; }
        let mut seen = Vec::new();
        for parallel in [false, true] {
            let (mut reader, mut writer) = io::pipe().unwrap();
            // SAFETY: F_SETPIPE_SZ takes one integer.
            assert_eq!(unsafe { fcntl(writer.as_fd().as_raw_fd(), 1031, 4096) }, 4096);
            let tail = Tail::new();
            let mut lines = Lines { b: Vec::new(), new: 0, lost: 0 };
            for _ in 0..12 { line(&mut lines.b, "info", &"x".repeat(400), &[]); lines.new += 1; }
            let wrote = if parallel { lines.write_parallel(&mut writer, &tail) } else {
                let at = write(&mut writer, &lines.b);
                lines.b.drain(..at);
                at > 0
            };
            assert!(wrote);
            let mut got = vec![0; 8192];
            let n = reader.read(&mut got).unwrap();
            let sent = got[..n].iter().filter(|&&b| b == b'\n').count();
            let kept = lines.b.iter().chain(&*tail.bytes.lock().unwrap()).filter(|&&b| b == b'\n').count();
            seen.push((parallel, sent + kept + lines.lost as usize));
        }
        assert_eq!(seen, [(false, 12), (true, 12)], "lines sent, kept or counted as lost");
    }
    fn rt_readable(r: &io::PipeReader) -> bool {
        let mut p = crate::sys::pollfd { fd: r.as_fd().as_raw_fd(), events: 1, revents: 0 };
        // SAFETY: one valid pollfd, and no waiting.
        unsafe { crate::sys::poll(&mut p, 1, 0) > 0 }
    }
}
