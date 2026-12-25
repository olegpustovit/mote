//! Seeded random cases for the test suites. A short fixed run by default.
//! MOTE_FUZZ_SECS=60 runs new seeds for that long; MOTE_FUZZ_SEED=n repeats one case.
//! mote-pg includes this file too.
#![allow(dead_code)]
use crate::rt;
use std::{cell::Cell, future::{Future, poll_fn}, panic::{AssertUnwindSafe, catch_unwind}, rc::Rc, task::Poll, time::{Duration, Instant, SystemTime}};

pub(crate) struct Rng(u64);
impl Rng {
    pub(crate) fn new(seed: u64) -> Self { Rng(seed) }
    pub(crate) fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ z >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ z >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ z >> 31
    }
    pub(crate) fn below(&mut self, n: usize) -> usize { (self.next() % n.max(1) as u64) as usize }
    pub(crate) fn pick<T: Copy>(&mut self, of: &[T]) -> T { of[self.below(of.len())] }
    pub(crate) fn one_in(&mut self, n: usize) -> bool { self.below(n) == 0 }
    /// Changes, removes, repeats or inserts a few bytes, preferring ones that matter to a parser.
    pub(crate) fn mutate(&mut self, b: &mut Vec<u8>, alphabet: &[u8]) {
        for _ in 0..=self.below(3) {
            let at = self.below(b.len() + 1);
            let byte = if self.one_in(4) { self.next() as u8 } else { self.pick(alphabet) };
            match self.below(5) {
                0 if at < b.len() => { b.remove(at); }
                1 if at < b.len() => b[at] = byte,
                2 => { let to = (at + self.below(24)).min(b.len()); let part = b[at..to].to_vec(); let into = self.below(b.len() + 1); b.splice(into..into, part); }
                3 => b.truncate(at),
                _ => b.insert(at, byte),
            }
        }
    }
}

fn seeds(short: u64) -> impl Iterator<Item = u64> {
    // Miri runs a few hundred times slower.
    let short = if cfg!(miri) { short.div_ceil(100) } else { short };
    let number = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<u64>().ok());
    let one = number("MOTE_FUZZ_SEED");
    let until = number("MOTE_FUZZ_SECS").map(|s| Instant::now() + Duration::from_secs(s));
    let first = one.unwrap_or_else(|| until.map_or(0, |_| SystemTime::UNIX_EPOCH.elapsed().unwrap().as_nanos() as u64 >> 8));
    (0u64..).map(move |i| first.wrapping_add(i)).take_while(move |s| {
        let i = s.wrapping_sub(first);
        if one.is_some() { i == 0 } else if let Some(at) = until {
            if Instant::now() >= at { println!("{i} cases from seed {first}"); }
            Instant::now() < at
        } else { i < short }
    })
}

pub(crate) fn cases(short: u64, mut f: impl FnMut(&mut Rng)) {
    for seed in seeds(short) {
        if catch_unwind(AssertUnwindSafe(|| f(&mut Rng(seed)))).is_err() { panic!("failed with MOTE_FUZZ_SEED={seed}") }
    }
}

/// Runs `f` as the main task of a runtime on its own thread and passes on its panic.
pub(crate) fn block_on<F: Future<Output = ()> + 'static>(f: impl FnOnce() -> F + Send + 'static) {
    std::thread::spawn(move || {
        let done = Rc::new(Cell::new(false));
        let mark = done.clone();
        rt::run(async move {
            let mut f = Box::pin(f());
            let ok = poll_fn(|cx| match catch_unwind(AssertUnwindSafe(|| f.as_mut().poll(cx))) {
                Ok(Poll::Pending) => Poll::Pending,
                done => Poll::Ready(done.is_ok()),
            }).await;
            mark.set(ok);
            // SAFETY: rt::run blocks SIGTERM on this thread and reads it from a signalfd.
            #[cfg(not(miri))]
            unsafe { unsafe extern "C" { fn raise(signal: i32) -> i32; } raise(15); }
            #[cfg(miri)]
            rt::stop();
        }).unwrap();
        assert!(done.get(), "the test's main task panicked");
    }).join().unwrap();
}

pub(crate) fn async_cases<F: Future<Output = ()>>(short: u64, f: impl Fn(Rng) -> F + Send + 'static) {
    block_on(move || async move {
        for seed in seeds(short) {
            let mut case = Box::pin(f(Rng(seed)));
            poll_fn(|cx| match catch_unwind(AssertUnwindSafe(|| case.as_mut().poll(cx))) {
                Ok(p) => p,
                Err(_) => panic!("failed with MOTE_FUZZ_SEED={seed}"),
            }).await;
        }
    });
}

/// Repeats a case that needs a descriptor number to come back, until no other test's thread took it.
pub(crate) async fn until<F: Future<Output = bool>>(f: impl Fn() -> F) {
    for _ in 0..100 { if f().await { return } }
    panic!("no descriptor number came back in 100 attempts");
}

/// Lets every ready task and every arrived event run.
pub(crate) async fn settle() {
    for _ in 0..4 {
        let mut again = true;
        poll_fn(|_| if std::mem::take(&mut again) { rt::wake(rt::current()); Poll::Pending } else { Poll::Ready(()) }).await;
    }
}
