//! Tasks that wait for one another, and a child process.
use mote::{process, rt, task::{self, Cancel, Either, Semaphore, State}};
use std::{collections::VecDeque, process::Command, sync::Arc, time::Duration};

/// Doubles what comes through a queue with room for two, until told to stop.
async fn worker(queue: Arc<State<VecDeque<u32>>>, stop: Cancel) -> u32 {
    let mut sum = 0;
    while let Some(n) = stop.run(queue.wait(VecDeque::pop_front)).await {
        sum += 2 * n;
    }
    sum
}

#[test]
fn example() {
    rt::run(async {
        let (queue, stop) = (Arc::new(State::new(VecDeque::new())), Cancel::new());
        let worker = task::spawn(worker(queue.clone(), stop.child()));
        for n in 1..=4 {
            // Waits for room, and wakes the worker once it has put something in.
            queue.wait(|q| (q.len() < 2).then(|| q.push_back(n))).await;
        }
        queue.wait(|q| q.is_empty().then_some(())).await;
        stop.cancel();
        assert_eq!(worker.join().await, Ok(20));

        // One at a time. The permit goes back when it is dropped.
        let turns = Arc::new(Semaphore::new(1));
        let permit = turns.acquire().await;
        assert!(turns.try_acquire().is_none());
        drop(permit);

        let slow = rt::sleep(Duration::from_secs(60));
        assert!(matches!(task::first(async { 1 }, slow).await, Either::A(1)));

        // The timeout kills the process if it takes too long.
        let sort = process::output(Command::new("sort"), b"b\na\n", 1 << 20);
        let (status, out, _errors) = rt::timeout(Duration::from_secs(1), sort).await.unwrap().unwrap();
        assert!(status.success() && out == b"a\nb\n");
        rt::stop();
    })
    .unwrap();
}
