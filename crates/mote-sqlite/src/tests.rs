use super::*;
use mote::{rt, task::both};
use std::{path::PathBuf, sync::{atomic::{AtomicUsize, Ordering::SeqCst}, mpsc}, time::Instant};

struct Dir(PathBuf);
impl Dir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!("mote-sqlite-{}-{}", std::process::id(), NEXT.fetch_add(1, SeqCst)));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    fn file(&self) -> PathBuf { self.0.join("a.db") }
}
impl Drop for Dir { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); } }

const FILES: [(i64, &str); 1] = [(1, "CREATE TABLE t(n INTEGER PRIMARY KEY, other INTEGER REFERENCES t(n)) STRICT")];
fn db(dir: &Dir, o: Options) -> Db { Db::open(&dir.file(), o, |c| migrate(c, &FILES).map(drop)).unwrap() }
fn on_loop<F: Future<Output = ()> + 'static>(f: impl FnOnce() -> F) {
    let (tell, told) = mpsc::channel();
    let work = f();
    rt::run(async move { work.await; tell.send(()).unwrap(); rt::stop(); }).unwrap();
    told.try_recv().expect("the test did not reach its end");
}
fn insert(n: i64) -> impl FnOnce(&mut Connection) -> Result<usize, Error> + Send { move |c| Ok(c.execute("INSERT INTO t(n) VALUES(?1)", [n])?) }
fn count(c: &mut Connection) -> Result<i64, Error> { Ok(c.query_row("SELECT count(*) FROM t", [], |r| r.get(0))?) }
fn threads() -> usize {
    std::fs::read_dir("/proc/self/task").unwrap().flatten().filter(|t| std::fs::read_to_string(t.path().join("comm")).is_ok_and(|n| n.trim() == "sqlite")).count()
}

#[test]
fn readers_see_answered_writes_and_cannot_write() {
    let dir = Dir::new();
    let db = db(&dir, Options::default());
    on_loop(|| async move {
        for n in 1..=50 {
            db.write(insert(n)).await.unwrap();
            assert_eq!(db.read(count).await.unwrap(), n);
        }
        assert!(matches!(db.read(insert(99)).await, Err(Error::Sqlite(_))));
        assert!(matches!(db.write(insert(1)).await, Err(Error::Sqlite(_))));
        let refers = db.write(|c| Ok::<_, Error>(c.execute("INSERT INTO t VALUES(200, 999)", [])?)).await;
        assert!(refers.is_err(), "foreign keys are off");
    });
}

#[test]
fn a_queued_write_is_done_although_its_caller_left() {
    let dir = Dir::new();
    let db = db(&dir, Options::default());
    on_loop(|| async move {
        let (go, wait) = mpsc::channel::<()>();
        let slow = db.write(move |_| { let _ = wait.recv_timeout(Duration::from_secs(1)); Ok::<_, Error>(()) });
        let left = async {
            // Long enough to be queued behind the slow one.
            assert!(rt::timeout(Duration::from_millis(1), db.write(insert(7))).await.is_err());
            go.send(()).unwrap();
        };
        both(slow, left).await.0.unwrap();
        assert_eq!(db.write(count).await.unwrap(), 1);
    });
}

#[test]
fn a_panic_rolls_back_and_the_next_operation_has_a_new_connection() {
    let dir = Dir::new();
    let setups = Arc::new(AtomicUsize::new(0));
    let counted = setups.clone();
    let db = Db::open(&dir.file(), Options::default(), move |c| { counted.fetch_add(1, SeqCst); migrate(c, &FILES).map(drop) }).unwrap();
    on_loop(|| async move {
        let died = db.write(|c| -> Result<(), Error> { c.execute_batch("BEGIN; INSERT INTO t(n) VALUES(1)")?; panic!("expected by the test") }).await;
        assert!(matches!(died, Err(Error::Panicked)));
        assert_eq!(db.write(count).await.unwrap(), 0);
        db.write(insert(2)).await.unwrap();
        assert!(matches!(db.read(|_| -> Result<(), Error> { panic!("expected by the test") }).await, Err(Error::Panicked)));
        assert_eq!(db.read(count).await.unwrap(), 1);
        assert_eq!(setups.load(SeqCst), 2);
    });
}

#[test]
fn an_idle_database_has_no_thread_and_works_again() {
    let dir = Dir::new();
    let db = db(&dir, Options { idle: Duration::from_millis(5), ..Options::default() });
    on_loop(|| async move {
        db.write(|c| Ok::<_, Error>(c.execute_batch("CREATE TEMP TABLE kept(n)")?)).await.unwrap();
        for n in 1..=3 {
            db.write(insert(n)).await.unwrap();
            assert_eq!(db.read(count).await.unwrap(), n);
            let end = Instant::now() + Duration::from_secs(1);
            while threads() > 0 { assert!(Instant::now() < end); rt::sleep(Duration::from_millis(5)).await; }
        }
        // The writer's connection is still the first one.
        db.write(|c| Ok::<_, Error>(c.execute_batch("INSERT INTO kept VALUES(1)")?)).await.unwrap();
    });
}

#[test]
fn readers_work_side_by_side_up_to_their_number_and_the_queue_is_bounded() {
    let dir = Dir::new();
    let db = db(&dir, Options { readers: 2, queue: 3, ..Options::default() });
    on_loop(|| async move {
        let (now, most, done) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        for _ in 0..12 {
            let (db, now, most, done) = (db.clone(), now.clone(), most.clone(), done.clone());
            rt::spawn(async move {
                db.read(move |_| {
                    most.fetch_max(now.fetch_add(1, SeqCst) + 1, SeqCst);
                    std::thread::sleep(Duration::from_millis(3));
                    now.fetch_sub(1, SeqCst);
                    Ok::<_, Error>(())
                }).await.unwrap();
                done.fetch_add(1, SeqCst);
            });
        }
        while done.load(SeqCst) < 12 { rt::sleep(Duration::from_millis(1)).await; }
        assert_eq!(most.load(SeqCst), 2);
    });
}

#[test]
fn migrations_run_once_in_order_and_refuse_what_does_not_fit() {
    let dir = Dir::new();
    let mut c = writer(&dir.file(), Options::default()).unwrap();
    let two = [FILES[0], (5, "INSERT INTO t(n) VALUES(1)")];
    assert_eq!(migrate(&mut c, &[]).unwrap(), 0);
    assert_eq!(migrate(&mut c, &two).unwrap(), 5);
    assert_eq!(migrate(&mut c, &two).unwrap(), 5);
    let mut refused = |files: &[(i64, &str)], why: &str| {
        let e = migrate(&mut c, files).unwrap_err().to_string();
        assert!(e.contains(why), "{e}");
    };
    refused(&FILES, "does not know");
    refused(&[(1, "SELECT 1"), two[1]], "was edited");
    refused(&[two[0], (3, "SELECT 1"), two[1]], "already applied");
    refused(&[two[0], two[1], (4, "SELECT 1")], "in order");
    refused(&[two[0], two[1], (6, "INSERT INTO t(n) VALUES(2); nonsense")], "version 6");
    refused(&[two[0], two[1], (6, "INSERT INTO t VALUES(3, 99)")], "refers");
    assert_eq!(count(&mut c).unwrap(), 1);
    // A table can be built anew although others refer to it.
    let anew = "CREATE TABLE u(n INTEGER PRIMARY KEY, other INTEGER REFERENCES t(n)) STRICT; INSERT INTO u SELECT * FROM t; DROP TABLE t; ALTER TABLE u RENAME TO t";
    assert_eq!(migrate(&mut c, &[two[0], two[1], (6, anew)]).unwrap(), 6);
    assert!(c.execute("INSERT INTO t VALUES(9, 999)", []).is_err());
}
