use super::*;
use super::super::{configuration, get_for};
use crate::{Error, Idle, configure, get, keep_open, set_idle};
use std::io;
use std::{future::{Future, pending, poll_fn}, pin::pin, sync::{Arc, Barrier, mpsc}, thread};

pub(crate) struct Peer(mpsc::Receiver<thread::Result<()>>);
impl Peer {
    pub(crate) fn join(self) -> thread::Result<()> { receive(&self.0) }
}

pub(crate) fn loop_thread(f: impl AsyncFnOnce() + Send + 'static) -> Peer {
    let (send, receive) = mpsc::sync_channel(1);
    rt::start_loop(move || async move {
        let mut f = pin!(f());
        let done = poll_fn(|cx| match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f.as_mut().poll(cx))) {
            Ok(poll) => poll.map(Ok),
            Err(panic) => Poll::Ready(Err(panic)),
        }).await;
        send.send(done).unwrap();
    }).unwrap();
    Peer(receive)
}

fn stop() {
    // SAFETY: SIGTERM goes to this thread's signalfd and starts shutdown of its group.
    unsafe { libc::raise(libc::SIGTERM); }
}

pub(crate) async fn one_loop() {
    poll_fn(|cx| {
        if rt::running() == 1 { return Poll::Ready(()); }
        cx.waker().wake_by_ref();
        Poll::Pending
    }).await;
}

pub(crate) fn receive<T>(rx: &mpsc::Receiver<T>) -> T { rx.recv_timeout(Duration::from_millis(600)).unwrap() }

async fn pid(pg: &mut Pg) -> i32 {
    let mut pid = None;
    pg.query("SELECT pg_backend_pid()", &[], |mut row| pid = row.int4().unwrap()).await.unwrap();
    pid.unwrap()
}

#[test]
fn owned_transactions_move_between_functions_on_their_loop() {
    use crate::{OwnedTransaction, Param};
    const INSERT: &str = "INSERT INTO ownership VALUES ($1)";
    async fn insert(mut tx: OwnedTransaction, id: i32) -> Result<OwnedTransaction, Error> {
        tx.query(INSERT, &[Param::Int4(id)], |_| {}).await?;
        Ok(tx)
    }
    crate::test::run_with(|| crate::loops(2), async |schema| {
        configure(schema.url().to_owned().leak(), 1);
        schema.connect().await?.batch("CREATE TABLE ownership (id int PRIMARY KEY)").await?;
        let primary = thread::current().id();
        let peer = loop_thread(async move || {
            let worker = thread::current().id();
            assert_ne!(worker, primary);
            insert(get().await.unwrap().into_transaction().unwrap(), 1).await.unwrap().commit().await.unwrap();
            insert(get().await.unwrap().into_transaction().unwrap(), 2).await.unwrap()
                .commit_with(|p| p.query(INSERT, &[Param::Int4(3)])).await.unwrap();
            insert(get().await.unwrap().into_transaction().unwrap(), 4).await.unwrap().rollback().await.unwrap();
            drop(insert(get().await.unwrap().into_transaction().unwrap(), 5).await.unwrap());
            let mut never_commits = insert(get().await.unwrap().into_transaction().unwrap(), 6).await.unwrap();
            let former = pid(&mut never_commits).await;
            drop(never_commits.commit());
            let mut conn = get().await.unwrap();
            assert_ne!(pid(&mut conn).await, former);
            let mut ids = Vec::new();
            conn.query("SELECT id FROM ownership ORDER BY id", &[], |mut r| ids.push(r.int4().unwrap().unwrap())).await.unwrap();
            assert_eq!(ids, [1, 2, 3]);
            assert_eq!(thread::current().id(), worker);
        });
        rt::blocking(move || peer.join().unwrap()).await?;
        Ok(())
    });
}

fn handoff(loops: usize) {
    crate::test::run_with(move || crate::loops(loops), async move |schema| {
        configure(schema.url().to_owned().leak(), 2);
        set_idle(Idle(None));
        keep_open(1);
        let mut held = get().await?;
        let first = pid(&mut held).await;
        let mut idle = get().await?;
        let second = pid(&mut idle).await;
        assert_ne!(first, second);
        drop(idle);
        assert!(matches!(ROUTE.get(), Route::Local));
        let arrived = Arc::new(Barrier::new(loops));
        let (opened, opening) = mpsc::channel();
        let (armed, arming) = mpsc::channel();
        let (claimed, claiming) = mpsc::channel();
        let mut peers = Vec::new();
        for i in 0..loops - 1 {
            let (go, commands) = mpsc::channel();
            let (arrived, opened, armed, claimed) = (arrived.clone(), opened.clone(), armed.clone(), claimed.clone());
            peers.push((go, loop_thread(async move || {
                arrived.wait();
                let mut resident = if i == 0 {
                    let mut c = get().await.unwrap();
                    opened.send(pid(&mut c).await).unwrap();
                    Some(c)
                } else { None };
                let commands = rt::blocking(move || { receive(&commands); commands }).await.unwrap();
                {
                    let mut cancelled = pin!(get());
                    poll_fn(|cx| { assert!(cancelled.as_mut().poll(cx).is_pending()); Poll::Ready(()) }).await;
                }
                let mut next = pin!(get());
                poll_fn(|cx| { assert!(next.as_mut().poll(cx).is_pending()); Poll::Ready(()) }).await;
                armed.send(i).unwrap();
                if let Some(mut c) = resident.take() {
                    rt::blocking(move || receive(&commands)).await.unwrap();
                    c.close(); // An interrupted operation releases its slot to the queue.
                }
                let mut c = next.await.unwrap();
                let backend = pid(&mut c).await;
                claimed.send((i, backend)).unwrap();
            })));
        }
        arrived.wait();
        // This loop is stalled while the worker claims the socket it parked before growth.
        assert_eq!(receive(&opening), second);
        assert!(matches!(get_for(Duration::ZERO).await, Err(Error::Io(e)) if e.kind() == io::ErrorKind::TimedOut));
        for (i, (send, _)) in peers.iter().enumerate() {
            send.send(()).unwrap();
            assert_eq!(receive(&arming), i);
        }
        peers[0].0.send(()).unwrap();
        let replacement = receive(&claiming);
        assert_eq!(replacement.0, 0);
        assert_ne!(replacement.1, second);
        for i in 1..loops - 1 { assert_eq!(receive(&claiming), (i, replacement.1)); }
        for (_, peer) in peers { peer.join().unwrap(); }
        one_loop().await;
        let mut c = get().await?;
        assert!(matches!(ROUTE.get(), Route::Local));
        assert_eq!(pid(&mut c).await, replacement.1);
        assert_eq!(pid(&mut held).await, first);
        Ok(())
    });
}

#[test]
fn two_loops_share_slots_and_shrink() { handoff(2); }
#[test]
fn four_loops_share_slots_and_shrink() { handoff(4); }

#[test]
fn a_solo_http_listener_shares_the_pool_with_a_job_loop() {
    use mote::http::{self, Body, Ctx, Reply, Req};
    use std::rc::Rc;

    crate::test::run_with(|| crate::loops(4), async |schema| {
        configure(schema.url().to_owned().leak(), 1);
        set_idle(Idle(None));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let root = Rc::new(thread::current().id());
        let h = Box::leak(Box::new(async move |_: &Req<'_>, ctx: &mut Ctx| {
            assert_eq!(thread::current().id(), *root);
            let mut c = get().await.unwrap();
            ctx.out.extend_from_slice(format!("{} {}", pid(&mut c).await, rt::running()).as_bytes());
            Reply { status: 200, ctype: "text/plain", extra: "", body: Body::Out }
        }));
        rt::spawn(async move { http::serve_on(listener, Default::default(), h).await.unwrap() });
        let (opened, opening) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let peer = loop_thread(async move || {
            let mut c = get().await.unwrap();
            let backend = pid(&mut c).await;
            drop(c);
            opened.send(backend).unwrap();
            rt::blocking(move || released.recv_timeout(Duration::from_secs(5)).unwrap()).await.unwrap();
        });
        let backend = rt::blocking(move || receive(&opening)).await.unwrap();
        let request = async |loops| {
            let io = rt::Io::connect(addr).await.unwrap();
            let mut res = mote::client::send(io, b"GET / HTTP/1.1\r\nHost: local\r\nConnection: close\r\n\r\n").await.unwrap();
            assert_eq!(res.status, 200);
            let mut body = Vec::new();
            while let Some(piece) = res.next().await.unwrap() { body.extend_from_slice(piece) }
            assert_eq!(body, format!("{backend} {loops}").as_bytes());
        };
        request(2).await;
        release.send(()).unwrap();
        peer.join().unwrap();
        one_loop().await;
        request(1).await;
        Ok(())
    });
}

#[test]
fn a_draining_loop_returns_its_checked_out_socket() {
    crate::test::run_with(|| crate::loops(2), async |schema| {
        configure(schema.url().to_owned().leak(), 1);
        let mut c = get().await?;
        let backend = pid(&mut c).await;
        drop(c);
        let (ready, waiting) = mpsc::channel();
        let (stop, ending) = mpsc::channel();
        let peer = loop_thread(async move || {
            let c = get().await.unwrap();
            ready.send(()).unwrap();
            rt::blocking(move || receive(&ending)).await.unwrap();
            rt::spawn(async move { let _held = c; pending::<()>().await; });
        });
        receive(&waiting);
        let mut queued = pin!(get());
        poll_fn(|cx| { assert!(queued.as_mut().poll(cx).is_pending()); Poll::Ready(()) }).await;
        stop.send(()).unwrap();
        let mut c = queued.await?;
        assert_eq!(pid(&mut c).await, backend);
        peer.join().unwrap();
        one_loop().await;
        Ok(())
    });
}

#[cfg(feature = "listen")]
fn feeds(loops: usize) {
    crate::test::run_with(move || crate::loops(loops), async move |schema| {
        configure(schema.url().to_owned().leak(), 2);
        set_idle(Idle(None));
        let feed = crate::Feed::new("mote_multiloop");
        let mut first = feed.subscribe();
        assert_eq!(&*first.next().await.unwrap(), "");
        let (ready, waiting) = mpsc::channel();
        let peers: Vec<_> = (1..loops).map(|_| {
            let ready = ready.clone();
            loop_thread(async move || {
                let feed = crate::Feed::new("mote_multiloop");
                let mut changes = feed.subscribe();
                assert_eq!(&*changes.next().await.unwrap(), "");
                ready.send(()).unwrap();
                assert_eq!(&*changes.next().await.unwrap(), "across loops");
            })
        }).collect();
        rt::blocking(move || for _ in 1..loops { receive(&waiting); }).await?;
        let mut pg = schema.connect().await?;
        pg.notify("mote_multiloop", "across loops").await?;
        assert_eq!(&*first.next().await.unwrap(), "across loops");
        for peer in peers { peer.join().unwrap(); }
        one_loop().await;
        Ok(())
    });
}

#[cfg(feature = "listen")]
#[test]
fn feeds_hear_the_same_commit_across_loops() { feeds(2); feeds(4); }

fn reaps_across_loops(loops: usize) {
    crate::test::run_with(move || crate::loops(loops), async move |schema| {
        pool(|p| p.url = schema.url().to_owned().leak()); // Keep the default limit of two.
        set_idle(Idle(Some(Duration::ZERO)));
        keep_open(1);
        let mut first = get().await?;
        let mut second = get().await?;
        let newest = pid(&mut second).await;
        assert_ne!(pid(&mut first).await, newest);
        let arrived = Arc::new(Barrier::new(loops));
        let peers: Vec<_> = (1..loops).map(|_| {
            let arrived = arrived.clone();
            let (stop, ending) = mpsc::channel();
            (stop, loop_thread(async move || {
                arrived.wait();
                rt::blocking(move || receive(&ending)).await.unwrap();
            }))
        }).collect();
        arrived.wait();
        drop(first);
        drop(second);
        poll_fn(|cx| {
            if with_shared(|s| s.pool.open == 1) { return Poll::Ready(()); }
            cx.waker().wake_by_ref();
            Poll::Pending
        }).await;
        let mut reused = get().await?;
        assert_eq!(pid(&mut reused).await, newest);
        for (stop, peer) in peers { stop.send(()).unwrap(); peer.join().unwrap(); }
        one_loop().await;
        Ok(())
    });
}

#[test]
fn idle_connections_close_down_to_the_process_floor() { reaps_across_loops(2); reaps_across_loops(4); }

#[test]
fn independent_runtime_groups_keep_their_own_urls() {
    let together = Arc::new(Barrier::new(2));
    let peers: Vec<_> = (0..2).map(|_| {
        let together = together.clone();
        thread::spawn(move || {
            let (send, result) = mpsc::channel();
            rt::run(async move {
                let done = async {
                    let schema = crate::test::Schema::create(&crate::test::database_url()).await?;
                    configure(schema.url().to_owned().leak(), 1);
                    together.wait();
                    let mut pg = get().await?;
                    let mut actual = String::new();
                    pg.query("SELECT current_schema()::text", &[], |mut row| {
                        actual = row.text().unwrap().unwrap().to_owned();
                    }).await?;
                    drop(pg);
                    let correct = actual == schema.name();
                    super::super::clear_idle();
                    schema.drop_schema().await?;
                    Ok::<_, Error>(correct && rt::running() == 1)
                }.await;
                send.send(done).unwrap();
                stop();
            }).unwrap();
            assert!(receive(&result).unwrap());
        })
    }).collect();
    for peer in peers { peer.join().unwrap(); }
}

#[test]
fn a_stalled_first_waiter_does_not_hold_a_second_slot() {
    crate::test::run_with(|| crate::loops(2), async |schema| {
        configure(schema.url().to_owned().leak(), 2);
        let mut first = get().await?;
        let mut second = get().await?;
        let first_pid = pid(&mut first).await;
        let second_pid = pid(&mut second).await;
        let (armed, waiting) = mpsc::channel();
        let (resume, stalled) = mpsc::channel();
        let peer = loop_thread(async move || {
            let mut next = pin!(get());
            poll_fn(|cx| { assert!(next.as_mut().poll(cx).is_pending()); Poll::Ready(()) }).await;
            armed.send(()).unwrap();
            receive(&stalled);
            let mut c = next.await.unwrap();
            assert_eq!(pid(&mut c).await, first_pid);
        });
        receive(&waiting);
        drop(first);
        drop(second);
        let mut next = rt::timeout(Duration::from_millis(300), get()).await??;
        assert_eq!(pid(&mut next).await, second_pid);
        resume.send(()).unwrap();
        peer.join().unwrap();
        one_loop().await;
        Ok(())
    });
}

fn stalled_last_slot(loops: usize) {
    crate::test::run_with(move || crate::loops(loops), async move |schema| {
        configure(schema.url().to_owned().leak(), 1);
        let mut held = get().await?;
        let backend = pid(&mut held).await;
        let (armed, waiting) = mpsc::channel();
        let (resume, stalled) = mpsc::channel::<()>();
        let peer = loop_thread(async move || {
            let mut first = pin!(get());
            poll_fn(|cx| { assert!(first.as_mut().poll(cx).is_pending()); Poll::Ready(()) }).await;
            armed.send(()).unwrap();
            assert_eq!(stalled.recv_timeout(Duration::from_millis(500)), Err(mpsc::RecvTimeoutError::Timeout));
            let mut c = first.await.unwrap();
            assert_eq!(pid(&mut c).await, backend);
        });
        let others: Vec<_> = (2..loops).map(|_| {
            let (stop, ending) = mpsc::channel();
            (stop, loop_thread(async move || { rt::blocking(move || receive(&ending)).await.unwrap(); }))
        }).collect();
        receive(&waiting);
        assert_eq!(rt::running(), loops);
        let fast = {
            let mut next = pin!(get());
            let mut yielded = false;
            poll_fn(|cx| {
                if std::mem::replace(&mut yielded, true) { return Poll::Ready(()); }
                assert!(next.as_mut().poll(cx).is_pending());
                cx.waker().wake_by_ref();
                Poll::Pending
            }).await;
            drop(held);
            match rt::timeout(Duration::from_millis(200), &mut next).await {
                Ok(result) => { let mut c = result?; Some(pid(&mut c).await) }
                Err(_) => None,
            }
        };
        peer.join().unwrap();
        drop(resume);
        for (stop, peer) in others { stop.send(()).unwrap(); peer.join().unwrap(); }
        assert_eq!(fast, Some(backend), "the last available slot stayed reserved for the stalled waiter");
        one_loop().await;
        Ok(())
    });
}

#[test]
fn a_stalled_first_waiter_releases_the_last_slot_with_two_loops() { stalled_last_slot(2); }

#[test]
fn a_stalled_first_waiter_releases_the_last_slot_with_four_loops() { stalled_last_slot(4); }

#[test]
fn a_thousand_contested_returns_share_one_clock_alert() {
    use std::{sync::atomic::{AtomicUsize, Ordering::Relaxed}, task::Wake};
    #[derive(Default)]
    struct Count(AtomicUsize);
    impl Wake for Count {
        fn wake(self: Arc<Self>) { self.wake_by_ref(); }
        fn wake_by_ref(self: &Arc<Self>) { self.0.fetch_add(1, Relaxed); }
    }

    for loops in [2, 4] {
        let start = Instant::now();
        let clock = Arc::new(Count::default());
        let next = Arc::new(Count::default());
        let waiting = |serial| Remote { local: Waiting { serial, task: 0, deadline: start + super::super::WAIT }, wake: None, notified: None };
        let mut s = Shared {
            settings: Settings { max: 1, ..pool(|p| p.settings()) },
            pool: Pool { open: 1, serial: 0, wait: vec![waiting(0), waiting(1)], free: Vec::new() },
            users: loops, reapers: Vec::new(), alarmed: false,
            clocks: (0..loops).map(|i| (i, Waker::from(clock.clone()))).collect(), expires: None, handoff: None,
        };
        // Fit all the returns into one grace period on a synthetic clock. Claim
        // the slot after each return except the last, when the head stops polling.
        for i in 0..1000 {
            let now = start + Duration::from_micros(3 * i);
            s.pool.open -= 1;
            wake_waiters(&mut s, now);
            if i != 999 {
                s.pool.open += 1;
                s.pool.wait.remove(0);
                s.pool.wait.push(waiting(i + 2));
                wake_waiters(&mut s, now);
            }
        }
        assert_eq!(clock.0.load(Relaxed), loops);
        s.pool.wait[1].wake = Some(Waker::from(next.clone()));
        expire_pool(&mut s, start + GRACE);
        assert_eq!(clock.0.load(Relaxed), 2 * loops);
        assert_eq!(next.0.load(Relaxed), 0);
        expire_pool(&mut s, start + GRACE * 2);
        assert_eq!(next.0.load(Relaxed), 1);
        assert_eq!(clock.0.load(Relaxed), 2 * loops);
        s.pool.wait.clear();
        expire_pool(&mut s, start + GRACE * 3);
        assert_eq!(s.handoff, None);
        assert_eq!(clock.0.load(Relaxed), 2 * loops);
    }
}

#[test]
fn a_shared_waiter_keeps_its_deadline_after_shrink() {
    crate::test::run_with(|| crate::loops(2), async |schema| {
        configure(schema.url().to_owned().leak(), 1);
        let held = get().await?;
        let (stop, ending) = mpsc::channel();
        let peer = loop_thread(async move || rt::blocking(move || receive(&ending)).await.unwrap());
        let mut next = pin!(get_for(Duration::from_millis(100)));
        poll_fn(|cx| { assert!(next.as_mut().poll(cx).is_pending()); Poll::Ready(()) }).await;
        stop.send(()).unwrap();
        peer.join().unwrap();
        one_loop().await;
        configuration();
        assert!(matches!(ROUTE.get(), Route::Local));
        let result = rt::timeout(Duration::from_millis(300), next).await?;
        assert!(matches!(result, Err(Error::Io(e)) if e.kind() == io::ErrorKind::TimedOut));
        drop(held);
        Ok(())
    });
}

fn deadlines_out_of_fifo_order(loops: usize) {
    crate::test::run_with(move || crate::loops(loops), async move |schema| {
        configure(schema.url().to_owned().leak(), 1);
        let held = get().await?;
        let others: Vec<_> = (2..loops).map(|_| {
            let (stop, ending) = mpsc::channel();
            (stop, loop_thread(async move || receive(&ending)))
        }).collect();
        let (go, begin) = mpsc::channel();
        let peer = loop_thread(async move || {
            receive(&begin);
            let result = get_for(Duration::from_millis(30)).await;
            assert!(matches!(result, Err(Error::Io(e)) if e.kind() == io::ErrorKind::TimedOut));
        });
        let mut first = pin!(get());
        poll_fn(|cx| { assert!(first.as_mut().poll(cx).is_pending()); Poll::Ready(()) }).await;
        go.send(()).unwrap();
        // The worker must wake for its own deadline while the first caller still has time left.
        peer.join().unwrap();
        for (stop, peer) in others { stop.send(()).unwrap(); peer.join().unwrap(); }
        one_loop().await;
        drop(held);
        first.await?;
        Ok(())
    });
}

#[test]
fn a_later_waiter_can_time_out_first() { deadlines_out_of_fifo_order(2); deadlines_out_of_fifo_order(4); }

#[test]
fn a_worker_can_make_the_first_query_with_settings_from_before_run() {
    thread::spawn(|| {
        crate::loops(2);
        configure(crate::test::database_url().leak(), 1);
        set_idle(Idle(None));
        keep_open(1);
        let (send, outcome) = mpsc::channel();
        rt::run(async move {
            let peer = loop_thread(async move || {
                let mut c = get().await.unwrap();
                assert_eq!(c.batch("SELECT 1").await.unwrap(), 1);
                let settings = configuration();
                assert_eq!((settings.max, settings.min, settings.idle), (1, 1, Idle(None)));
            });
            send.send(peer.join()).unwrap();
            one_loop().await;
            stop();
        }).unwrap();
        receive(&outcome).unwrap();
    }).join().unwrap();
}

fn signal_drains(loops: usize) {
    let database = crate::test::database_url();
    let (observed, results) = mpsc::channel();
    let (group, id) = mpsc::channel();
    let stopped = thread::spawn(move || {
        crate::loops(loops);
        configure(database.leak(), 2);
        set_idle(Idle(None));
        rt::run(async move {
            let mut first = get().await.unwrap();
            let first_pid = pid(&mut first).await;
            let arrived = Arc::new(Barrier::new(loops));
            for _ in 2..loops {
                let arrived = arrived.clone();
                rt::start_loop(move || async move { arrived.wait(); pending::<()>().await; }).unwrap();
            }
            let (send, receive_pid) = mpsc::channel();
            let workers = arrived.clone();
            rt::start_loop(move || async move {
                workers.wait();
                let mut second = get().await.unwrap();
                send.send(pid(&mut second).await).unwrap();
                stop();
                pending::<()>().await;
                drop(second);
            }).unwrap();
            arrived.wait();
            observed.send((first_pid, receive(&receive_pid))).unwrap();
            group.send(rt::group()).unwrap();
            pending::<()>().await;
            drop(first);
        }).unwrap();
    });
    let (first, second) = receive(&results);
    let group = receive(&id);
    stopped.join().unwrap();
    assert!(lock(&GROUPS).iter().all(|(id, _)| *id != group));
    crate::test::run(async move |schema| {
        // Observe the server after all local descriptors have been closed.
        let mut pg = schema.connect().await?;
        let mut open = 0;
        while {
            pg.query("SELECT count(*)::int4 FROM pg_stat_activity WHERE pid IN ($1, $2)",
                &[crate::Param::Int4(first), crate::Param::Int4(second)], |mut row| open = row.int4().unwrap().unwrap()).await?;
            open != 0
        } {}
        Ok(())
    });
}

#[test]
fn a_signal_on_a_worker_drains_the_group_and_closes_its_sockets() { signal_drains(2); signal_drains(4); }

#[test]
fn a_group_without_pg_opt_in_reports_the_missing_call_on_first_use() {
    // Opting in on one thread must not let a different runtime grow without the pool hooks.
    thread::spawn(|| crate::loops(2)).join().unwrap();
    thread::spawn(|| {
        rt::loops(4);
        configure(crate::test::database_url().leak(), 2);
        let (send, outcome) = mpsc::channel();
        rt::run(async move {
            let mut first = pin!(get());
            let result = poll_fn(|cx| match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| first.as_mut().poll(cx))) {
                Ok(poll) => poll.map(|_| Ok(())),
                Err(panic) => Poll::Ready(Err(panic)),
            }).await;
            send.send((rt::running(), result)).unwrap();
            stop();
        }).unwrap();
        let (running, result) = receive(&outcome);
        assert_eq!(running, 1);
        let err = result.unwrap_err().downcast::<&str>().unwrap();
        assert!(err.contains("mote_pg::loops"));
    }).join().unwrap();
}

fn settings_from_a_worker(loops: usize) {
    crate::test::run_with(move || crate::loops(loops), async move |schema| {
        let url: &'static str = schema.url().to_owned().leak();
        let (ready, waiting) = mpsc::channel();
        let (stop, ending) = mpsc::channel();
        let peer = loop_thread(async move || {
            configure(url, 1);
            set_idle(Idle(None));
            keep_open(1);
            ready.send(()).unwrap();
            receive(&ending);
        });
        receive(&waiting);
        let check = move || {
            let s = configuration();
            assert_eq!((s.url, s.max, s.idle, s.min), (url, 1, Idle(None), 1));
        };
        let others: Vec<_> = (2..loops).map(|_| loop_thread(async move || check())).collect();
        check();
        let mut c = get().await?;
        assert_eq!(c.batch("SELECT 1").await?, 1);
        for other in others { other.join().unwrap(); }
        stop.send(()).unwrap();
        peer.join().unwrap();
        one_loop().await;
        check();
        Ok(())
    });
}

#[test]
fn a_workers_settings_are_visible_to_every_loop() { settings_from_a_worker(2); settings_from_a_worker(4); }
