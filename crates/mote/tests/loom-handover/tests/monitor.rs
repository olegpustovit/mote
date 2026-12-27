//! Models a worker starting a turn while the watching loop is preparing to sleep.
//! Each simulated atomic operation is serialized. This explores sequentially consistent
//! interleavings. It does not model weaker memory orderings or kernel wakeups.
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
            for _ in 0..2 {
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
        let monitor = self.monitor.load();
        if monitor == NEED {
            self.monitor.exchange(NEED, 0)
        }
        (monitor == NEED || monitor == 0).then(|| if capped { SHORT } else { self.until.load() })
    }
}

#[test]
fn a_turn_that_starts_during_a_scan_is_watched() {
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
                limit = g.limit(true);
            }
            assert_eq!(
                limit,
                Some(SHORT),
                "loop 0 sleeps past the stall (monitor was {monitor}, woken {woken})"
            );
        });
    }
}

#[test]
fn a_turn_that_starts_between_scans_is_watched() {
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
            // The cooldown prevents a scan, so this wait is short only if loop 0 is the watcher.
            let limit = g.limit(true);
            works.join().unwrap();
            assert!(
                limit == Some(SHORT) || g.woken.load() == 1,
                "nobody watched (monitor was {monitor})"
            );
        });
    }
}
