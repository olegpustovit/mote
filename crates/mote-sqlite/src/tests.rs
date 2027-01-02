use super::*;
use mote::{rt, task::both};
use std::{path::PathBuf, sync::{atomic::{AtomicUsize, Ordering::SeqCst}, mpsc}, time::Instant};

struct Dir(PathBuf);
impl Dir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        // In memory if possible: flushes to a busy disk take longer than a test may.
        let memory = PathBuf::from("/dev/shm");
        let dir = if memory.is_dir() { memory } else { std::env::temp_dir() }.join(format!("mote-sqlite-{}-{}", std::process::id(), NEXT.fetch_add(1, SeqCst)));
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
fn a_writer_that_is_not_kept_closes_the_file_while_idle() {
    let dir = Dir::new();
    let setups = Arc::new(AtomicUsize::new(0));
    let counted = setups.clone();
    let options = Options { idle: Duration::from_millis(5), keep_writer: false, ..Options::default() };
    let db = Db::open(&dir.file(), options, move |c| { counted.fetch_add(1, SeqCst); migrate(c, &FILES).map(drop) }).unwrap();
    let file = std::fs::canonicalize(dir.file()).unwrap();
    let open = move || std::fs::read_dir("/proc/self/fd").unwrap().flatten().filter(|f| std::fs::read_link(f.path()).is_ok_and(|p| p == file)).count();
    // Also before the first write.
    assert_eq!(open(), 0);
    on_loop(move || async move {
        for n in 1..=3 {
            db.write(insert(n)).await.unwrap();
            assert_eq!(db.read(count).await.unwrap(), n);
            let end = Instant::now() + Duration::from_secs(1);
            while open() > 0 { assert!(Instant::now() < end); rt::sleep(Duration::from_millis(5)).await; }
            // A read needs no writer.
            assert_eq!(db.read(count).await.unwrap(), n);
        }
        assert_eq!(setups.load(SeqCst), 4);
    });
}

#[test]
fn closing_the_idle_writer_disturbs_no_read_or_write() {
    let dir = Dir::new();
    // The last connection to close deletes the log. Work that comes at that moment must not notice.
    let db = db(&dir, Options { idle: Duration::from_millis(1), keep_writer: false, ..Options::default() });
    on_loop(|| async move {
        for n in 1..=150 {
            let pause = Duration::from_micros(900 + n as u64 * 7 % 400);
            let (wrote, seen) = both(db.write(insert(n)), db.read(count)).await;
            wrote.unwrap();
            assert!((n - 1..=n).contains(&seen.unwrap()));
            rt::sleep(pause).await;
            assert_eq!(db.read(count).await.unwrap(), n);
            rt::sleep(pause).await;
        }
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
    refused(&[two[0], two[1], (6, "COMMIT")], "ends the transaction");
    assert_eq!(count(&mut c).unwrap(), 1);
    // A table can be built anew although others refer to it.
    let anew = "CREATE TABLE u(n INTEGER PRIMARY KEY, other INTEGER REFERENCES t(n)) STRICT; INSERT INTO u SELECT * FROM t; DROP TABLE t; ALTER TABLE u RENAME TO t";
    assert_eq!(migrate(&mut c, &[two[0], two[1], (6, anew)]).unwrap(), 6);
    assert!(c.execute("INSERT INTO t VALUES(9, 999)", []).is_err());
}

#[test]
fn a_transaction_left_open_is_rolled_back_and_reported() {
    let dir = Dir::new();
    let db = db(&dir, Options { readers: 1, ..Options::default() });
    on_loop(|| async move {
        let open = db.write(|c| Ok::<_, Error>(c.execute_batch("BEGIN; INSERT INTO t(n) VALUES(1)")?)).await;
        assert!(matches!(open, Err(Error::Unfinished)));
        // The operation's own error is the one to tell.
        let own = db.write(|c| -> Result<(), Error> { c.execute_batch("BEGIN; INSERT INTO t(n) VALUES(2)")?; Err(Error::Setup("own".into())) }).await;
        assert!(matches!(own, Err(Error::Setup(_))));
        db.write(insert(3)).await.unwrap();
        // A reader that stayed in its transaction would see the past for ever.
        assert!(matches!(db.read(|c| { c.execute_batch("BEGIN")?; count(c) }).await, Err(Error::Unfinished)));
        db.write(insert(4)).await.unwrap();
        assert_eq!(db.read(count).await.unwrap(), 2);
    });
}

#[test]
fn a_failed_setup_says_why_and_is_tried_again() {
    let dir = Dir::new();
    let runs = AtomicUsize::new(0);
    let db = Db::open(&dir.file(), Options::default(), move |c| match runs.fetch_add(1, SeqCst) {
        1 => Err(Error::Migration("the reason".into())),
        _ => migrate(c, &FILES).map(drop),
    }).unwrap();
    on_loop(|| async move {
        let _ = db.write(|_| -> Result<(), Error> { panic!("expected by the test") }).await;
        assert!(db.write(insert(1)).await.unwrap_err().to_string().contains("the reason"));
        db.write(insert(1)).await.unwrap();
    });
}

#[test]
fn a_full_disk_fails_the_write_and_nothing_else() {
    let dir = Dir::new();
    let db = db(&dir, Options::default());
    on_loop(|| async move {
        let fill = |c: &mut Connection| Ok::<_, Error>(c.execute("WITH RECURSIVE k(n) AS (SELECT 10 UNION ALL SELECT n + 1 FROM k WHERE n < 100000) INSERT INTO t(n) SELECT n FROM k", [])?);
        db.write(|c| Ok::<_, Error>(c.pragma_update(None, "max_page_count", 10)?)).await.unwrap();
        db.write(insert(1)).await.unwrap();
        assert!(db.write(fill).await.unwrap_err().to_string().contains("full"));
        assert_eq!(db.read(count).await.unwrap(), 1);
        db.write(insert(2)).await.unwrap();
        db.write(|c| Ok::<_, Error>(c.pragma_update(None, "max_page_count", 100_000)?)).await.unwrap();
        db.write(fill).await.unwrap();
        assert_eq!(db.read(count).await.unwrap(), 99_993);
    });
}

#[test]
fn the_log_of_a_large_write_does_not_stay() {
    let dir = Dir::new();
    let db = db(&dir, Options::default());
    let log = dir.0.join("a.db-wal");
    on_loop(|| async move {
        let size = || std::fs::metadata(&log).unwrap().len();
        // The commit itself copies the log into the database, and the next write starts it anew.
        db.write(|c| Ok::<_, Error>(c.execute_batch("CREATE TABLE large(b BLOB) STRICT; INSERT INTO large VALUES(zeroblob(9000000))")?)).await.unwrap();
        assert!(size() > 9_000_000);
        db.write(insert(1)).await.unwrap();
        assert!(size() <= 4 << 20, "{}", size());
    });
}

/// The test starts itself once more as the process that is killed.
#[test]
fn a_killed_process_loses_no_answered_write() {
    use std::io::{BufRead, BufReader, Write};
    const CHILD: &str = "MOTE_SQLITE_CHILD";
    let files = [FILES[0], (2, "CREATE TABLE twin(n INTEGER PRIMARY KEY, pad BLOB) STRICT")];
    if let Some(file) = std::env::var_os(CHILD) {
        let db = Db::open(file.as_ref(), Options::default(), move |c| migrate(c, &files).map(drop)).unwrap();
        return on_loop(|| async move {
            loop {
                let n: i64 = db.write(|c| {
                    let t = c.transaction()?;
                    let n = t.query_row("INSERT INTO t(n) SELECT count(*) + 1 FROM t RETURNING n", [], |r| r.get(0))?;
                    t.execute("INSERT INTO twin VALUES(?1, zeroblob(5000))", [n])?;
                    t.commit()?;
                    Ok::<_, Error>(n)
                }).await.unwrap();
                writeln!(std::io::stdout(), "wrote {n}").unwrap();
            }
        });
    }
    let dir = Dir::new();
    let mut last = 0;
    for round in 1..=3 {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::a_killed_process_loses_no_answered_write", "--nocapture"])
            .env(CHILD, dir.file()).stdout(std::process::Stdio::piped()).spawn().unwrap();
        let goal = last + 37 * round;
        for line in BufReader::new(child.stdout.take().unwrap()).lines() {
            let line = line.unwrap();
            let Some((_, n)) = line.split_once("wrote ") else { continue };
            last = n.parse().unwrap();
            if last == goal { child.kill().unwrap() }
        }
        child.wait().unwrap();
        assert!(last >= goal);
        let c = writer(&dir.file(), Options::default()).unwrap();
        let (kept, twins, sound): (i64, i64, String) = c.query_row("SELECT (SELECT max(n) FROM t), (SELECT count(*) FROM twin), (SELECT * FROM pragma_integrity_check)", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        // One more may have been kept whose answer never got out.
        assert!(kept == last || kept == last + 1, "answered {last}, kept {kept}");
        assert_eq!((twins, sound.as_str()), (kept, "ok"));
        last = kept;
    }
}

#[test]
fn the_connections_are_set_up_for_safety() {
    let dir = Dir::new();
    let db = db(&dir, Options::default());
    on_loop(|| async move {
        let ask = |c: &mut Connection| {
            let n = |name| c.pragma_query_value(None, name, |r| r.get::<_, i64>(0));
            Ok::<_, Error>((n("synchronous")?, n("foreign_keys")?, n("busy_timeout")?, n("cache_size")?))
        };
        assert_eq!(db.write(ask).await.unwrap(), (2, 1, 500, -512));
        let (_, keys, busy, cache) = db.read(ask).await.unwrap();
        assert_eq!((keys, busy, cache), (1, 500, -512));
        assert_eq!(db.write(|c| Ok::<_, Error>(c.pragma_query_value(None, "journal_mode", |r| r.get::<_, String>(0))?)).await.unwrap(), "wal");
    });
}
