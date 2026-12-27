//! Who watches a loop that starts to work, in http_loops.rs at fca631d: begin_turn, wake_monitor, inspect and before_wait.
//! Loop 0 has just looked at the others and goes to wait. Loop 1 starts a turn that will stall. Afterwards loop 0 must wait
//! for a short time only, or nobody notices the stall. Time is two values: SHORT, and FAR for the end of the quiet period.
//!
//! Loom takes SeqCst for less than it is. So each access here is one step under a lock: every order of steps is tried, and
//! all threads see the same one. A failure is then real for the engine too. A pass says nothing about weaker orders.
use loom::{
    sync::{Arc, Mutex},
    thread,
};

const NO: usize = 9;
const NEED: usize = 8;
const SHORT: usize = 1;
const FAR: usize = 2;
struct Cell(Mutex<usize>);
impl Cell {
    fn new(v: usize) -> Self {
        Self(Mutex::new(v))
    }
    fn load(&self) -> usize {
        *self.0.lock().unwrap()
    }
    fn swap(&self, v: usize) -> usize {
        std::mem::replace(&mut *self.0.lock().unwrap(), v)
    }
    fn store(&self, v: usize) {
        self.swap(v);
    }
    fn exchange(&self, old: usize, new: usize) {
        let mut v = self.0.lock().unwrap();
        if *v == old {
            *v = new
        }
    }
}
struct Group {
    turn: [Cell; 2],
    monitor: Cell,
    until: Cell,
    needed: Cell,
    woken: Cell,
}

impl Group {
    /// begin_turn and wake_monitor of loop 1.
    fn begin(&self) {
        self.turn[1].store(1);
        let monitor = self.monitor.load();
        if monitor == 1 || self.needed.load() == 1 && self.needed.swap(0) == 1 {
            self.until.store(SHORT);
            if self.turn[0].load() == 0 {
                self.monitor.store(0);
                if self.turn[0].load() == 0 {
                    self.woken.store(1);
                    return;
                }
            }
            self.monitor.store(NEED);
            self.needed.store(1);
        }
    }
    /// The end of inspect on loop 0, from its load of the monitor.
    fn inspect(&self) {
        let original = self.monitor.load();
        let mut monitor = original;
        self.needed.store(1);
        let working = self.turn[1].load() != 0;
        self.until.store(if working { SHORT } else { FAR });
        if monitor >= NEED || self.turn[monitor].load() != 0 {
            monitor = 0
        }
        self.monitor.exchange(original, monitor);
    }
    /// The rest of before_wait: how long loop 0 may wait. None is for ever. `capped`: SHORT, whatever was agreed.
    fn limit(&self, capped: bool) -> Option<usize> {
        if self.monitor.load() == NEED {
            self.monitor.exchange(NEED, 0)
        }
        (self.monitor.load() == 0).then(|| if capped { SHORT } else { self.until.load() })
    }
}

fn run(cap: bool) {
    for monitor in [NO, 0, 1] {
        loom::model(move || {
            let g = Arc::new(Group {
                turn: [Cell::new(1), Cell::new(0)],
                monitor: Cell::new(monitor),
                until: Cell::new(FAR),
                needed: Cell::new(1),
                woken: Cell::new(0),
            });
            let works = {
                let g = g.clone();
                thread::spawn(move || g.begin())
            };
            g.turn[0].swap(0);
            g.inspect();
            let mut limit = g.limit(false);
            works.join().unwrap();
            // The wake ends that wait. Loop 0 is then inside the millisecond in which nobody scans again.
            let woken = g.woken.load() == 1;
            if woken {
                limit = g.limit(cap);
            }
            assert_eq!(
                limit,
                Some(SHORT),
                "loop 0 sleeps past the stall (monitor was {monitor}, woken {woken})"
            );
        });
    }
}

/// As the code is. Fails: the scan writes FAR over the SHORT that the woken loop is about to read.
#[test]
fn a_turn_that_starts_during_a_scan_is_watched() {
    run(false)
}
/// With a possible repair: a loop that may not scan yet waits for a short time at most.
#[test]
fn a_skipped_scan_followed_by_a_short_wait_is_enough() {
    run(true)
}
