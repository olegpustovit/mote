//! Runs one future on mote's runtime and returns when it is done.
use std::{cell::Cell, rc::Rc};

struct Stop;
// Also on panic, so that a failed assertion fails the test instead of leaving the runtime waiting.
impl Drop for Stop { fn drop(&mut self) { unsafe { libc::raise(libc::SIGTERM); } } }

pub fn run(test: impl Future<Output = ()> + 'static) {
    let passed = Rc::new(Cell::new(false));
    let p = passed.clone();
    mote::rt::run(async move { let _stop = Stop; test.await; p.set(true) }).unwrap();
    assert!(passed.get(), "the test task failed; its panic is above");
}
