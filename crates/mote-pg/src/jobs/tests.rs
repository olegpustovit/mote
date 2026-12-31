use super::*;
use crate::test::run;

#[test]
fn queue_leases_retry_and_schedule() {
    run(async |schema| {
        let mut a = schema.connect().await?;
        let mut b = schema.connect().await?;
        a.batch(SCHEMA).await?;
        let future = enqueue(&mut a, "2", Some(i64::MAX), 1).await?;
        assert_eq!(delay(&mut b, CHECK).await?, CHECK);
        let now = enqueue(&mut a, "1", None, 2).await?;
        let mut lock = a.transaction().await?;
        lock.query("SELECT id FROM _mote_jobs WHERE id = $1 FOR UPDATE", &[Param::Int8(now)], |_| {}).await?;
        assert!(claim(&mut b, 60).await?.is_none());
        lock.commit().await?;
        let job = claim(&mut b, 60).await?.unwrap();
        assert_eq!((job.id, job.attempt(), job.payload.as_str()), (now, 1, "1"));
        assert!(claim(&mut a, 60).await?.is_none());
        assert!(job.fail(&mut a).await?);
        assert!(!job.complete(&mut a).await?);
        assert!(claim(&mut a, 60).await?.is_none());
        a.query("UPDATE _mote_jobs SET run_at = '-infinity' WHERE id = $1", &[Param::Int8(now)], |_| {}).await?;
        let job = claim(&mut a, 60).await?.unwrap();
        assert_eq!(job.attempt(), 2);
        assert!(job.fail(&mut b).await?);
        a.query("UPDATE _mote_jobs SET run_at = '-infinity' WHERE id = $1", &[Param::Int8(future)], |_| {}).await?;
        let scheduled = claim(&mut a, 60).await?.unwrap();
        assert_eq!(scheduled.id, future);
        assert!(scheduled.complete(&mut b).await?);
        assert!(claim(&mut a, 60).await?.is_none());
        assert_eq!(delay(&mut a, CHECK).await?, CHECK);
        Ok(())
    });
}

#[test]
fn a_failed_job_can_be_retried() {
    run(async |schema| {
        let mut db = schema.connect().await?;
        db.batch(SCHEMA).await?;
        let id = enqueue(&mut db, "{}", None, 1).await?;
        assert!(!retry(&mut db, id, 1).await?, "it has not failed");
        let job = claim(&mut db, 60).await?.unwrap();
        assert!(!retry(&mut db, id, 1).await?, "it is running");
        assert!(job.fail(&mut db).await?);
        assert!(claim(&mut db, 60).await?.is_none());
        assert!(!retry(&mut db, id, 0).await?);
        assert!(!retry(&mut db, id + 1, 1).await?);
        assert!(retry(&mut db, id, 1).await?);
        let again = claim(&mut db, 60).await?.unwrap();
        assert_eq!((again.id, again.attempt()), (id, 2));
        assert!(!job.complete(&mut db).await?, "the old claim is not this one");
        assert!(again.complete(&mut db).await?);
        assert!(!retry(&mut db, id, 1).await?, "it is done");
        Ok(())
    });
}

/// Such as another instance that migrates the queue's table for longer than a statement may take.
#[test]
fn a_worker_outlives_a_locked_queue() {
    run(async |schema| {
        let mut db = schema.connect().await?;
        db.batch(SCHEMA).await?;
        let id = enqueue(&mut db, "{}", None, 1).await?;
        let mut worker = Worker::connect(schema.url(), Duration::from_secs(60)).await?;
        let Source::Own(listener) = &mut worker.source else { unreachable!() };
        listener.pg.batch("SET statement_timeout = 10").await?;
        let mut lock = db.transaction().await?;
        lock.batch("LOCK _mote_jobs").await?;
        {
            let mut next = std::pin::pin!(worker.next());
            let mut later = std::pin::pin!(rt::sleep(Duration::from_millis(40)));
            poll_fn(|cx| { assert!(next.as_mut().poll(cx).is_pending(), "the worker ended"); later.as_mut().poll(cx) }).await;
            lock.commit().await?;
            assert_eq!(next.await?.unwrap().id, id);
        }
        Ok(())
    });
}

#[test]
fn worker_wakes_for_an_enqueued_job() {
    run(async |schema| {
        let mut writer = schema.connect().await?;
        writer.batch(SCHEMA).await?;
        let mut worker = Worker::connect(schema.url(), Duration::from_secs(60)).await?;
        let mut next = std::pin::pin!(worker.next());
        poll_fn(|cx| { assert!(next.as_mut().poll(cx).is_pending()); Poll::Ready(()) }).await;
        let id = enqueue(&mut writer, "{}", None, 1).await?;
        let job = next.await?.unwrap();
        assert_eq!(job.id, id);
        assert!(job.complete(&mut writer).await?);
        Ok(())
    });
}

#[test]
fn a_worker_shares_the_connection_of_a_listener() {
    run(async |schema| {
        let url: &'static str = schema.url().to_owned().leak();
        crate::configure(url, 2);
        let mut writer = schema.connect().await?;
        writer.batch(SCHEMA).await?;
        let mut listener = Listener::connect(url, schema.name()).await?;
        let mut worker = listener.worker(Duration::from_secs(60)).await?;
        assert!(listener.worker(Duration::from_secs(60)).await.is_err(), "a second worker would get no rings");
        let mut next = std::pin::pin!(worker.next());
        let mut heard = std::pin::pin!(listener.next());
        // The worker finds nothing and waits for a ring.
        let mut polls = 0;
        poll_fn(|cx| {
            assert!(next.as_mut().poll(cx).is_pending());
            assert!(heard.as_mut().poll(cx).is_pending());
            polls += 1;
            if polls == 1 { cx.waker().wake_by_ref(); }
            Poll::Ready(())
        }).await;
        let id = enqueue(&mut writer, "{}", None, 1).await?;
        writer.notify(schema.name(), "page").await?;
        let (mut job, mut page) = (None, None);
        poll_fn(|cx| {
            if page.is_none() && let Poll::Ready(v) = heard.as_mut().poll(cx) { page = Some(v); }
            if job.is_none() && let Poll::Ready(v) = next.as_mut().poll(cx) { job = Some(v); }
            if job.is_some() && page.is_some() { Poll::Ready(()) } else { Poll::Pending }
        }).await;
        assert_eq!(page.unwrap()?, "page");
        let job = job.unwrap()?.unwrap();
        assert_eq!(job.id, id);
        assert!(job.complete(&mut writer).await?);
        Ok(())
    });
}

#[test]
fn a_worker_without_a_connection_hears_this_process_at_once_and_others_at_its_next_check() {
    run(async |schema| {
        crate::configure(schema.url().to_owned().leak(), 2);
        let mut writer = schema.connect().await?;
        writer.batch(SCHEMA).await?;
        let mut worker = Worker::new(Duration::from_secs(60))?;
        let done = {
            let mut next = std::pin::pin!(worker.next());
            // It finds nothing and settles down to wait a minute.
            poll_for(&mut next, Duration::from_millis(30)).await;
            let mut tx = writer.transaction().await?;
            let id = enqueue(&mut tx, "1", None, 1).await?;
            tx.commit().await?;
            let job = next.await?.unwrap();
            assert_eq!(job.id, id, "the commit woke it");
            job
        };
        assert!(done.complete(&mut writer).await?);

        // As another process would: no ring here, only the row.
        let mut worker = Worker::new(Duration::from_secs(60))?.check_every(Duration::from_millis(100));
        let mut next = std::pin::pin!(worker.next());
        poll_for(&mut next, Duration::from_millis(30)).await;
        writer.batch("INSERT INTO _mote_jobs (payload, run_at, max_attempts) VALUES ('2', now(), 1)").await?;
        assert_eq!(next.await?.unwrap().payload, "2");
        Ok(())
    });
}

/// Polls a future that must stay pending for this long.
async fn poll_for<F: Future>(future: &mut Pin<&mut F>, time: Duration) {
    let mut pause = std::pin::pin!(mote::rt::sleep(time));
    poll_fn(|cx| {
        assert!(future.as_mut().poll(cx).is_pending(), "finished early");
        pause.as_mut().poll(cx)
    }).await
}

fn wakes_across_loops(loops: usize) {
    use crate::pool::tests::{loop_thread, one_loop, receive};
    use std::sync::mpsc;
    crate::test::run_with(move || crate::loops(loops), async move |schema| {
        let mut pg = schema.connect().await?;
        pg.batch(SCHEMA).await?;
        let (armed, arming) = mpsc::channel();
        let peers: Vec<_> = (1..loops).map(|_| {
            let armed = armed.clone();
            loop_thread(async move || {
                let worker = Worker::new(Duration::from_secs(2)).unwrap();
                let Source::Pool(bell) = &worker.source else { unreachable!() };
                bell.register();
                let mut first = true;
                poll_fn(|cx| {
                    let heard = bell.poll(cx);
                    if std::mem::take(&mut first) { assert!(heard.is_pending()); armed.send(()).unwrap(); }
                    heard
                }).await;
            })
        }).collect();
        rt::blocking(move || for _ in 1..loops { receive(&arming); }).await?;
        enqueue(&mut pg, "{}", None, 2).await?;
        for peer in peers { peer.join().unwrap(); }
        one_loop().await;
        Ok(())
    });
}

#[test]
fn a_committed_job_wakes_workers_across_loops() { wakes_across_loops(2); wakes_across_loops(4); }

#[test]
fn a_transient_renewal_is_retried_before_polling_the_handler() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        pg.batch(SCHEMA).await?;
        enqueue(&mut pg, "{}", None, 2).await?;
        let mut job = claim(&mut pg, 60).await?.unwrap();
        let attempts = std::cell::Cell::new(0);
        let answer = job.keep_lease(async { assert_eq!(attempts.get(), 2); 42 }, async || {
            attempts.set(attempts.get() + 1);
            if attempts.get() == 1 { return Err(io::Error::from(io::ErrorKind::ConnectionReset).into()) }
            job.renew(&mut pg).await
        }).await;
        assert_eq!(answer, Some(42));
        job.confirmed_until = Instant::now();
        assert_eq!(job.keep_lease::<()>(async { panic!("expired handler polled"); }, async || { panic!("expired claim retried"); }).await, None);
        assert!(job.complete(&mut pg).await?);
        Ok(())
    });
}

#[test]
fn a_waiting_renewal_does_not_revive_an_expired_or_replaced_claim() {
    run(async |schema| {
        let mut pg = schema.connect().await?;
        pg.batch(SCHEMA).await?;
        enqueue(&mut pg, "{}", None, 2).await?;
        let job = claim(&mut pg, 60).await?.unwrap();
        let mut blocker = schema.connect().await?;
        let mut tx = blocker.transaction().await?;
        tx.batch("SELECT id FROM _mote_jobs FOR UPDATE").await?;
        let mut pid = 0;
        pg.query("SELECT pg_backend_pid()", &[], |mut row| pid = row.int4().unwrap().unwrap()).await?;
        let renewed = {
            let mut renew = std::pin::pin!(job.renew(&mut pg));
            rt::timeout(Duration::from_millis(500), async {
                loop {
                    poll_fn(|cx| {
                        assert!(renew.as_mut().poll(cx).is_pending());
                        Poll::Ready(())
                    }).await;
                    if tx.query("SELECT 1 FROM pg_locks WHERE pid = $1 AND NOT granted", &[Param::Int4(pid)], |_| {}).await? != 0 { break; }
                }
                tx.batch("UPDATE _mote_jobs SET run_at = '-infinity'").await?;
                tx.commit().await?;
                renew.await
            }).await??
        };
        assert!(!renewed);
        let next = claim(&mut pg, 60).await?.unwrap();
        assert_eq!((next.id, next.attempt()), (job.id, job.attempt() + 1));
        assert!(!job.renew(&mut pg).await?);
        assert!(next.complete(&mut pg).await?);
        Ok(())
    });
}
