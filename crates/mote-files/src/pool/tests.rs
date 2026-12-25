use super::*;
use std::{pin::pin, sync::{atomic::{AtomicU32, Ordering::SeqCst}, mpsc}};

/// Not shared with other tests, which run at the same time under plain cargo test.
static OWN: Pool = Pool::new();
static RAN: AtomicU32 = AtomicU32::new(0);
static DROPPED: AtomicU32 = AtomicU32::new(0);
struct Work;
impl Drop for Work { fn drop(&mut self) { assert_eq!(thread::current().name(), Some("disk")); DROPPED.fetch_add(1, SeqCst); } }

#[test]
fn work_given_up_at_any_moment_is_dropped_once_on_a_thread() {
    let mut cx = Context::from_waker(Waker::noop());
    let counts = || { drop(OWN.occupy()); (RAN.swap(0, SeqCst), DROPPED.swap(0, SeqCst)) };
    let work = Work;
    let job = move || { RAN.fetch_add(1, SeqCst); work };
    // Before its turn.
    let busy = OWN.occupy();
    { let mut run = pin!(OWN.run(job)); assert!(run.as_mut().poll(&mut cx).is_pending()); }
    drop(busy);
    assert_eq!(counts(), (0, 1));
    // While it runs.
    let ((begun, begins), (go, wait)) = (mpsc::channel(), mpsc::channel::<()>());
    let work = Work;
    { let mut run = pin!(OWN.run(move || { RAN.fetch_add(1, SeqCst); begun.send(()).unwrap(); let _ = wait.recv(); work })); assert!(run.as_mut().poll(&mut cx).is_pending()); begins.recv().unwrap(); }
    drop(go);
    assert_eq!(counts(), (1, 1));
    // When it is done and nobody has looked.
    let (busy, work) = (OWN.occupy(), Work);
    {
        let mut run = pin!(OWN.run(move || { RAN.fetch_add(1, SeqCst); work }));
        assert!(run.as_mut().poll(&mut cx).is_pending());
        drop(busy);
        assert_eq!(counts(), (1, 0));
    }
    assert_eq!(counts(), (0, 1));
}
