use super::*;
use crate::test::run;

#[test]
fn queue_leases_retry_and_schedule() {
    run(async |schema| {
        let mut a = schema.connect().await?;
        let mut b = schema.connect().await?;
        a.batch(SCHEMA).await?;
        let future = enqueue(&mut a, "2", Some(i64::MAX), 1).await?;
        assert_eq!(delay(&mut b).await?, Duration::from_secs(60));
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
        assert_eq!(delay(&mut a).await?, Duration::from_secs(60));
        Ok(())
    });
}

#[test]
fn worker_wakes_for_an_enqueued_job() {
    run(async |schema| {
        let mut writer = schema.connect().await?;
        writer.batch(SCHEMA).await?;
        let mut worker = Worker::connect(schema.url(), Duration::from_secs(60)).await?;
        worker.listener.pg.batch(&format!("SET search_path TO {}", schema.name())).await?;
        let mut next = std::pin::pin!(worker.next());
        poll_fn(|cx| { assert!(next.as_mut().poll(cx).is_pending()); Poll::Ready(()) }).await;
        let id = enqueue(&mut writer, "{}", None, 1).await?;
        let job = next.await?.unwrap();
        assert_eq!(job.id, id);
        assert!(job.complete(&mut writer).await?);
        Ok(())
    });
}
