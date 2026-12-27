//! Wake one local waiter, then give cleanup time during shutdown.
use mote::rt;
use std::{cell::Cell, future::poll_fn, rc::Rc, task::Poll};

#[test]
fn local_wake_and_shutdown() {
    let cleaned = Rc::new(Cell::new(false));
    let done = cleaned.clone();
    rt::run(async move {
        let ready = Rc::new(Cell::new(false));
        let signal = ready.clone();
        let waiting = rt::current();
        rt::spawn(async move {
            signal.set(true);
            rt::wake(waiting); // This task and the waiter are on the same loop.
        });
        poll_fn(|_| if ready.get() { Poll::Ready(()) } else { Poll::Pending }).await;

        let guard = rt::live(); // Acquire before spawning so shutdown counts this task.
        rt::spawn(async move {
            let _guard = guard;
            poll_fn(|_| if rt::draining() { Poll::Ready(()) } else { Poll::Pending }).await;
            done.set(true);
        });
        rt::stop(); // draining() becomes true on a later turn.
    }).unwrap();
    assert!(cleaned.get());
}
