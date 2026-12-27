use super::*;
use std::{pin::pin, sync::{atomic::{AtomicU32, Ordering::SeqCst}, mpsc}};

/// Not shared with other tests, which run at the same time under plain cargo test.
static OWN: Pool = Pool::new();
static RAN: AtomicU32 = AtomicU32::new(0);
static DROPPED: AtomicU32 = AtomicU32::new(0);
struct Work;
impl Drop for Work { fn drop(&mut self) { assert_eq!(thread::current().name(), Some("disk")); DROPPED.fetch_add(1, SeqCst); } }

#[test]
fn a_joined_worker_returns_the_buffer_and_wakes_the_caller() {
    use std::task::Wake;
    struct WakeCount(AtomicU32);
    impl Wake for WakeCount {
        fn wake(self: Arc<Self>) { self.0.fetch_add(1, SeqCst); }
    }
    let task = Arc::new(Task { step: Mutex::new(Step::Waiting(None)),
        part: Mutex::new(Stage::Work(|buf: &mut Buf| {
            buf.1.extend_from_slice(b"file data");
            std::mem::take(&mut buf.1)
        })) });
    let wake = Arc::new(WakeCount(AtomicU32::new(0)));
    let waker = Waker::from(wake.clone());
    let work: Arc<Task<dyn Part>> = task.clone();
    let ask = Ask(&OWN, work.clone());
    let mut cx = Context::from_waker(&waker);
    assert!(ask.poll(&mut cx).is_pending());
    thread::spawn(move || work.go(&mut Buf(&OWN, Vec::new(), false))).join().unwrap();
    assert_eq!(ask.poll(&mut cx), Poll::Ready(true));
    assert_eq!(wake.0.load(SeqCst), 1);
    assert!(matches!(&*lock(&task.part), Stage::Result(bytes) if bytes == b"file data"));
}

#[test]
fn few_buffers_go_round_in_the_order_asked_for() {
    static LENDS: Pool = Pool::new();
    const N: usize = BUFS + 12;
    let waker = Waker::noop();
    let ((begun, begins), (went, wents)) = (mpsc::channel(), mpsc::channel());
    let busy = LENDS.occupy();
    let mut all: Vec<_> = (0..N).map(|n| {
        let (begun, went) = (begun.clone(), went.clone());
        let mut run = Box::pin(LENDS.lend(100, move |buf| {
            assert_eq!((buf.1.len(), buf.1.capacity()), (0, 100));
            buf.1.push(n as u8);
            // Work goes on when the test says so, one at a time.
            let (go, gone) = mpsc::channel::<()>();
            begun.send((n, go)).unwrap();
            let _ = gone.recv();
            assert!(n != 5, "on purpose");
            went.send(()).unwrap();
            buf.take()
        }));
        assert!(run.as_mut().poll(&mut Context::from_waker(waker)).is_pending());
        Some(run)
    }).collect();
    assert_eq!(LENDS.counts(), (BUFS, 12, BUFS));
    // Given up with a buffer, and while waiting for one.
    let left = [3, BUFS + 1, BUFS + 2, N - 1];
    for n in left { all[n] = None }
    drop(busy);
    let mut running: Vec<_> = (0..THREADS).map(|_| begins.recv().unwrap()).collect();
    running.sort_by_key(|r| r.0);
    let mut order: Vec<_> = running.iter().map(|r| r.0).collect();
    let mut left_to_begin = N - left.len() - THREADS;
    while !running.is_empty() {
        let (n, go) = running.remove(0);
        drop(go);
        if n != 5 { wents.recv().unwrap(); }
        // The loop looks at a result and is done with its buffer, or work that panicked never had a result.
        let mut run = all[n].take().unwrap();
        let end = loop { match run.as_mut().poll(&mut Context::from_waker(waker)) { Poll::Ready(end) => break end, Poll::Pending => thread::yield_now() } };
        assert_eq!(end.ok().map(|buf| buf.1[0]), (n != 5).then_some(n as u8));
        if left_to_begin > 0 { left_to_begin -= 1; running.push(begins.recv().unwrap()); order.push(running.last().unwrap().0) }
    }
    assert_eq!(order, (0..N).filter(|n| !left.contains(n)).collect::<Vec<_>>());
    drop(LENDS.occupy());
    assert_eq!(LENDS.counts(), (0, 0, 0));
}

#[test]
fn results_nobody_wants_make_room_for_those_who_wait() {
    static LENDS: Pool = Pool::new();
    static DONE: AtomicU32 = AtomicU32::new(0);
    let mut cx = Context::from_waker(Waker::noop());
    let busy = LENDS.occupy();
    let mut all: Vec<_> = (0..BUFS + 3).map(|_| Box::pin(LENDS.lend(100, |buf| { DONE.fetch_add(1, SeqCst); buf.take() }))).collect();
    for run in &mut all { assert!(run.as_mut().poll(&mut cx).is_pending()) }
    // Behind those that wait.
    let mut last = Box::pin(LENDS.run(|| 7));
    assert!(last.as_mut().poll(&mut cx).is_pending());
    drop(busy);
    let until = |done| while DONE.load(SeqCst) < done { thread::sleep(Duration::from_millis(1)) };
    until(BUFS as u32);
    while LENDS.idle() < THREADS { thread::sleep(Duration::from_millis(1)) }
    assert_eq!(DONE.load(SeqCst), BUFS as u32);
    drop(all.drain(..BUFS));
    until(BUFS as u32 + 3);
    while !matches!(last.as_mut().poll(&mut cx), Poll::Ready(Ok(7))) { thread::yield_now() }
    drop(all);
    drop(LENDS.occupy());
    assert_eq!(LENDS.counts(), (0, 0, 0));
}

#[test]
fn work_without_a_buffer_does_not_wait_for_the_read_before_it() {
    static LENDS: Pool = Pool::new();
    let mut cx = Context::from_waker(Waker::noop());
    let mut bufs: Vec<_> = (0..BUFS).map(|_| {
        let mut run = Box::pin(LENDS.lend(100, |buf| buf.take()));
        loop { if let Poll::Ready(buf) = run.as_mut().poll(&mut cx) { break buf.unwrap() } thread::yield_now() }
    }).collect();
    drop(LENDS.occupy());
    while LENDS.idle() < THREADS { thread::yield_now() }
    let (ran, runs) = mpsc::channel::<()>();
    let mut read = Box::pin(LENDS.lend(100, move |_| runs.recv().is_ok()));
    let mut last = Box::pin(LENDS.run(move || ran.send(()).unwrap()));
    assert!(read.as_mut().poll(&mut cx).is_pending() && last.as_mut().poll(&mut cx).is_pending());
    assert_eq!(LENDS.counts(), (1, 1, BUFS));
    // One buffer wakes a thread for each of them.
    bufs.pop();
    loop { if let Poll::Ready(done) = read.as_mut().poll(&mut cx) { assert!(done.unwrap()); break } thread::yield_now() }
}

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
