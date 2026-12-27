//! A PostgreSQL server that sends broken, cut and random messages. Needs no database.
use crate::{Error, Param, Pg, Row, State, auth::target, fuzz::{Rng, async_cases, block_on, cases, settle}};
use mote::rt::{self, Io};
use std::{cell::Cell, io, os::unix::net::UnixStream, rc::Rc};

fn msg(kind: u8, body: &[u8]) -> Vec<u8> { [&[kind][..], &(body.len() as u32 + 4).to_be_bytes(), body].concat() }
fn hello() -> Vec<u8> { [msg(b'R', &[0; 4]), msg(b'S', b"a\0b\0"), msg(b'K', &[7; 8]), msg(b'Z', b"I")].concat() }
fn error() -> Vec<u8> { msg(b'E', b"SERROR\0C23505\0Mduplicate\0nkey\0P7\0\0") }
fn row(columns: &[Option<Vec<u8>>]) -> Vec<u8> {
    let mut b = (columns.len() as u16).to_be_bytes().to_vec();
    for c in columns {
        b.extend_from_slice(&c.as_ref().map_or(-1, |c| c.len() as i32).to_be_bytes());
        b.extend_from_slice(c.as_deref().unwrap_or_default());
    }
    b
}

/// A client that is connected, with the server's end of its socket.
async fn session() -> (Pg, Io) {
    let (a, b) = UnixStream::pair().unwrap();
    for s in [&a, &b] { s.set_nonblocking(true).unwrap(); }
    let (client, server) = (Io::new(a.into()).unwrap(), Io::new(b.into()).unwrap());
    server.write(&hello(), &[]).await.unwrap();
    let pg = Pg::startup(client, "u", "", "d", None).await.unwrap();
    server.read(&mut Vec::new(), 1).await.unwrap();
    (pg, server)
}
/// Sends the pieces one by one, then hangs up unless told to stay.
fn say(server: Io, pieces: Vec<Vec<u8>>, stay: bool) {
    rt::spawn(async move {
        for p in &pieces {
            if server.write(p, &[]).await.is_err() { return }
            if pieces.len() > 1 { settle().await }
        }
        if stay { std::future::pending::<()>().await }
    });
}
fn split(r: &mut Rng, wire: &[u8]) -> Vec<Vec<u8>> {
    let mut cuts: Vec<usize> = if wire.len() < 300 && r.one_in(4) { (0..=wire.len()).collect() } else { (0..r.below(8)).map(|_| r.below(wire.len() + 1)).collect() };
    cuts.extend([0, wire.len()]); cuts.sort_unstable(); cuts.dedup();
    cuts.windows(2).map(|w| wire[w[0]..w[1]].to_vec()).collect()
}
/// Reads a row with random accessors, past its end too.
fn poke(r: &mut Rng, mut row: Row<'_>) {
    for _ in 0..r.below(12) {
        match r.below(14) {
            0 => drop(row.text()), 1 => drop(row.int2()), 2 => drop(row.int4()), 3 => drop(row.int8()), 4 => drop(row.bool()),
            5 => drop(row.uuid()), 6 => drop(row.jsonb()), 7 => drop(row.numeric()), 8 => drop(row.float8()), 9 => drop(row.col()), 10 => drop(row.date()),
            11 => if let Ok(Some(a)) = row.text_array() { assert!(a.count() < 100_000) },
            12 => if let Ok(Some(a)) = row.int8_array() { drop(a.collect::<Vec<_>>()) },
            _ => drop(row.timestamptz()),
        }
    }
}

struct Reply { wire: Vec<u8>, rows: Vec<Vec<Option<Vec<u8>>>>, fails: bool }
fn reply(r: &mut Rng) -> Reply {
    let mut wire = [msg(b'1', b""), msg(b'2', b"")].concat();
    let columns = r.below(5);
    let rows: Vec<Vec<Option<Vec<u8>>>> = (0..r.below(5)).map(|_| (0..columns).map(|_| (!r.one_in(5)).then(|| { let n = r.pick(&[0, 1, 4, 8, 16, 6000]); (0..n).map(|_| r.next() as u8).collect() })).collect()).collect();
    for columns in &rows {
        if r.one_in(4) { wire.extend(msg(b'N', b"SNOTICE\0\0")); }
        wire.extend(msg(b'D', &row(columns)));
    }
    let fails = r.one_in(3);
    wire.extend(if fails { error() } else { msg(b'C', format!("SELECT {}\0", rows.len()).as_bytes()) });
    wire.extend(msg(b'Z', b"I"));
    Reply { wire, rows, fails }
}

#[test]
fn a_successful_command_count_saturates() {
    block_on(|| async {
        let (mut pg, server) = session().await;
        let wire = [msg(b'1', b""), msg(b'2', b""), msg(b'C', b"UPDATE 18446744073709551615\0"), msg(b'Z', b"I")].concat();
        say(server, vec![wire], true);
        assert_eq!(pg.query("UPDATE t SET v = 1", &[], |_| {}).await.unwrap(), u32::MAX);
        assert!(pg.healthy());
    });
}

#[test]
fn any_split_gives_the_same_rows_and_an_error_mid_row_leaves_the_connection_usable() {
    async_cases(120, |mut r| async move {
        let (mut pg, server) = session().await;
        let want = reply(&mut r);
        let next = [msg(b'2', b""), msg(b'D', &row(&[Some(vec![0, 0, 0, 5])])), msg(b'C', b"SELECT 1\0"), msg(b'Z', b"I")].concat();
        let mut got = Vec::new();
        let pieces = split(&mut r, &want.wire);
        rt::spawn(async move {
            for p in &pieces { server.write(p, &[]).await.unwrap(); if pieces.len() > 1 { settle().await } }
            // The second query's bytes prove that the first left nothing behind.
            let mut asked = Vec::new();
            while !asked.windows(4).any(|w| w == b"next") { server.read(&mut asked, 1).await.unwrap(); }
            server.write(&next, &[]).await.unwrap();
        });
        let result = pg.query("SELECT 'first'", &[], |mut r| { let n = r.remaining(); got.push((0..n).map(|_| r.raw().unwrap().map(<[u8]>::to_vec)).collect::<Vec<_>>()) }).await;
        assert_eq!(got, want.rows);
        match result {
            Ok(n) => assert!(!want.fails && n as usize == want.rows.len()),
            Err(e) => { assert!(want.fails); assert_eq!((e.sqlstate(), e.constraint(), e.position()), (Some("23505"), Some("key"), Some(7))); }
        }
        assert!(pg.healthy());
        let mut five = None;
        assert_eq!(pg.query("SELECT next", &[], |mut r| five = r.int4().unwrap()).await.unwrap(), 1);
        assert_eq!(five, Some(5));
    });
}

#[test]
fn a_connection_lost_at_any_byte_is_an_error_and_never_reused() {
    async_cases(60, |mut r| async move {
        let want = reply(&mut r);
        for _ in 0..4 {
            let (mut pg, server) = session().await;
            let cut = r.below(want.wire.len());
            say(server, split(&mut r, &want.wire[..cut]), false);
            assert!(matches!(pg.query("SELECT 1", &[], |_| {}).await, Err(Error::Io(_))), "cut at {cut}");
            assert!(!pg.healthy() && pg.query("SELECT 1", &[], |_| {}).await.is_err() && pg.transaction().await.is_err());
        }
    });
}

#[test]
fn a_connection_lost_at_every_byte_of_the_greeting() {
    block_on(|| async {
        let whole = hello();
        for cut in 0..whole.len() {
            let (a, b) = UnixStream::pair().unwrap();
            for s in [&a, &b] { s.set_nonblocking(true).unwrap(); }
            let (client, server) = (Io::new(a.into()).unwrap(), Io::new(b.into()).unwrap());
            say(server, vec![whole[..cut].to_vec()], false);
            assert!(Pg::startup(client, "u", "", "d", None).await.is_err(), "cut at {cut}");
        }
    });
}

#[test]
fn impossible_lengths_are_refused_at_once() {
    block_on(|| async {
        for n in [0u32, 1, 3, 64 << 20, i32::MAX as u32, u32::MAX] {
            let (mut pg, server) = session().await;
            say(server, vec![[&b"D"[..], &n.to_be_bytes(), b"xx"].concat()], true);
            let e = pg.query("SELECT 1", &[], |_| {}).await.unwrap_err();
            assert!(matches!(&e, Error::Io(e) if e.kind() == io::ErrorKind::InvalidData), "{n}: {e}");
            assert!(pg.state == State::Busy && pg.r.capacity() < 64 << 10);
        }
    });
}

#[test]
fn mutated_messages_never_leave_a_connection_out_of_step() {
    async_cases(400, |mut r| async move {
        let (mut pg, server) = session().await;
        let mut wire = reply(&mut r).wire;
        r.mutate(&mut wire, b"\0\0\0\x01\x04\x05\x7f\xffDCZEITGHSNA12");
        say(server, split(&mut r, &wire), false);
        let mut pick = Rng::new(r.next());
        let described = r.one_in(4);
        let _ = if described { pg.describe("SELECT 1").await.map(|_| 0) } else { pg.query("SELECT 1", &[Param::Int4(1)], |row| poke(&mut pick, row)).await };
        // The server is gone, so nothing may count as healthy, and whatever is left must not hang or panic.
        for _ in 0..3 { settle().await; }
        assert!(!pg.healthy());
        for _ in 0..4 { let _ = pg.query("SELECT 2", &[], |row| poke(&mut pick, row)).await; }
    });
}

#[test]
fn random_greetings_and_challenges() {
    async_cases(400, |mut r| async move {
        let (a, b) = UnixStream::pair().unwrap();
        for s in [&a, &b] { s.set_nonblocking(true).unwrap(); }
        let (client, server) = (Io::new(a.into()).unwrap(), Io::new(b.into()).unwrap());
        let mut wire = [msg(b'R', b"\0\0\0\x0aSCRAM-SHA-256-PLUS\0SCRAM-SHA-256\0\0"), msg(b'R', b"\0\0\0\x0br=x,s=QSXCR+Q6sek8bf92,i=4095"), msg(b'R', b"\0\0\0\x0cv=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4="), hello()].concat();
        if r.one_in(3) { wire = hello(); }
        r.mutate(&mut wire, b"\0\0\0\x05\x08\x0a\x0b\x0cRSKZNE,=rsiv");
        say(server, split(&mut r, &wire), false);
        if let Ok(pg) = Pg::startup(client, "u", "secret", "d", None).await { assert!(pg.state == State::Idle); }
    });
}

#[test]
fn rows_survive_any_bytes() {
    cases(5000, |r| {
        let mut b = if r.one_in(3) { (0..r.below(60)).map(|_| r.next() as u8).collect() } else {
            let mut columns = Vec::new();
            for _ in 0..r.below(6) {
                let mut c = Vec::new();
                let words = ["a", "é", ""];
                let ints = [1, i64::MIN];
                let p = match r.below(6) { 0 => Param::TextArray(&words), 1 => Param::Int8Array(&ints), 2 => Param::Jsonb("{}"), 3 => Param::Text("x"), 4 => Param::Uuid([3; 16]), _ => Param::Null };
                p.write(&mut c).unwrap();
                columns.push(if matches!(p, Param::Null) { None } else { Some(c[4..].to_vec()) });
            }
            row(&columns)
        };
        r.mutate(&mut b, b"\0\0\x01\x02\x19\x14\x7f\xff");
        if let Ok(row) = Row::new(&b) { poke(r, row); }
    });
}

#[test]
fn huge_array_dimensions_allocate_nothing() {
    for (dims, n) in [(1u32, u32::MAX), (1, 1 << 30), (u32::MAX, 1), (2, 2)] {
        let a = [dims.to_be_bytes(), [0; 4], 20u32.to_be_bytes(), n.to_be_bytes(), 1u32.to_be_bytes()].concat();
        let b = row(&[Some(a)]);
        match Row::new(&b).unwrap().int8_array() {
            Err(_) => assert!(dims > 1),
            Ok(a) => { let all: Vec<_> = a.unwrap().collect(); assert!(all.len() == 1 && all[0].is_err()); }
        }
    }
    // The widest numeric PostgreSQL's format can claim.
    let b = row(&[Some([&[0, 0, 0x7f, 0xff, 0, 0, 0x3f, 0xff][..]].concat())]);
    assert!(Row::new(&b).unwrap().numeric().unwrap().unwrap().len() < 200_000);
}

#[test]
fn a_cancelled_query_spoils_the_connection() {
    block_on(|| async {
        let (mut pg, server) = session().await;
        let seen = Rc::new(Cell::new(0));
        {
            let mut q = std::pin::pin!(pg.query("SELECT 1", &[], |_| seen.set(seen.get() + 1)));
            server.write(&msg(b'D', &row(&[])), &[]).await.unwrap();
            for _ in 0..3 {
                std::future::poll_fn(|cx| { assert!(std::future::Future::poll(q.as_mut(), cx).is_pending()); std::task::Poll::Ready(()) }).await;
                settle().await;
            }
        }
        server.write(&[msg(b'C', b"SELECT 1\0"), msg(b'Z', b"I")].concat(), &[]).await.unwrap();
        settle().await;
        assert!(seen.get() == 1 && !pg.healthy() && pg.query("SELECT 1", &[], |_| {}).await.is_err());
    });
}

#[test]
fn urls_round_trip_or_are_refused() {
    cases(5000, |r| {
        let word = |r: &mut Rng| (0..1 + r.below(6)).map(|_| r.pick(&['a', 'Z', '0', '@', ':', '/', '%', '?', '#', ' ', 'é', '[', '&'])).collect::<String>();
        let hide = |s: &str| s.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02x}") }).collect::<String>();
        let (user, pass, host, db, port) = (word(r), word(r), word(r), word(r), r.next() as u16);
        let url = format!("postgres://{}:{}@{}:{port}/{}", hide(&user), hide(&pass), hide(&host), hide(&db));
        let t = target(&url).unwrap();
        assert_eq!((&*t.user, &*t.pass, &*t.host, t.port, &*t.db), (&*user, &*pass, &*host, port, &*db));
        let mut b = url.into_bytes();
        r.mutate(&mut b, b"@:/%?#[]postgres0%00search_path=");
        if let Ok(s) = std::str::from_utf8(&b) && let Ok(t) = target(s) { assert!(!t.host.is_empty() && !t.host.contains('\0')); }
    });
    assert_eq!(target("postgresql://u:p@h/d").unwrap(), target("postgres://u:p@h/d").unwrap());
    for bad in ["", "postgres://", "postgres://u@h", "postgres://u@/d", "postgres://u@h:x/d", "postgres://u@h:70000/d", "postgres://u@[::1/d", "postgres://u@[::1]x/d", "postgres://u@h/d?sslmode=require", "postgres://u@h%00/d", "postgres://u%f@h/d", "postgres://u@h@i/d", "mysql://u@h/d", "postgresql:/u@h/d"] {
        assert!(target(bad).is_err(), "{bad}");
    }
}

/// What the server was sent, by kind.
fn kinds(mut b: &[u8]) -> String {
    let mut all = String::new();
    while !b.is_empty() { all.push(b[0] as char); let n = u32::from_be_bytes(b[1..5].try_into().unwrap()) as usize; b = &b[1 + n..]; }
    all
}
async fn heard(server: &Io) -> Vec<u8> { let mut b = Vec::new(); server.read(&mut b, 1).await.unwrap(); b }

#[test]
fn a_transaction_begins_with_its_first_statement_and_never_runs_without() {
    block_on(|| async {
        let one = || [msg(b'1', b""), msg(b'2', b""), msg(b'C', b"BEGIN\0"), msg(b'1', b""), msg(b'2', b""), msg(b'C', b"SELECT 0\0"), msg(b'Z', b"T")].concat();
        // One group: a server that refuses BEGIN skips the statement.
        let (mut pg, server) = session().await;
        let mut tx = pg.transaction().await.unwrap();
        server.write(&one(), &[]).await.unwrap();
        tx.query("SELECT a", &[], |_| {}).await.unwrap();
        assert_eq!(kinds(&heard(&server).await), "PBEPBES");
        server.write(&[msg(b'C', b"COMMIT\0"), msg(b'Z', b"I")].concat(), &[]).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(kinds(&heard(&server).await), "Q");
        assert!(pg.healthy() && pg.stmts.len() == 1);
        // BEGIN refused: the connection is not used outside a transaction by mistake.
        let mut tx = pg.transaction().await.unwrap();
        server.write(&[error(), msg(b'Z', b"I")].concat(), &[]).await.unwrap();
        assert!(tx.query("INSERT", &[], |_| {}).await.is_err());
        assert!(tx.query("INSERT", &[], |_| {}).await.is_err() && tx.commit().await.is_err());
        assert!(!pg.healthy() && pg.stmts.len() == 1);
        // The same for a group.
        let (mut other, server) = session().await;
        let mut tx = other.transaction().await.unwrap();
        let mut pipe = tx.pipe().unwrap();
        pipe.query("INSERT", &[]).unwrap();
        server.write(&[error(), msg(b'Z', b"I")].concat(), &[]).await.unwrap();
        assert!(pipe.run(|_, _| {}).await.is_err() && tx.query("INSERT", &[], |_| {}).await.is_err());
        drop(tx);
        assert!(!other.healthy() && other.stmts.is_empty());
        // Without a statement nothing is sent, however it ends. A forgotten one is not given out again.
        let (mut pg, server) = session().await;
        pg.transaction().await.unwrap().commit().await.unwrap();
        pg.transaction().await.unwrap().rollback().await.unwrap();
        drop(pg.transaction().await.unwrap());
        assert!(pg.healthy());
        assert!(server.peek().is_err());
        // A statement that could not be sent has not begun it: the next one does.
        let mut tx = pg.transaction().await.unwrap();
        assert!(tx.query("bad\0", &[], |_| {}).await.is_err());
        server.write(&one(), &[]).await.unwrap();
        tx.query("SELECT a", &[], |_| {}).await.unwrap();
        assert_eq!(kinds(&heard(&server).await), "PBEPBES");
        let (mut pg, _server) = session().await;
        std::mem::forget(pg.transaction().await.unwrap());
        assert!(!pg.healthy() && pg.transaction().await.is_err());
    });
}

const SQL: [&str; 4] = ["SELECT 'p0'", "SELECT 'p1'", "SELECT 'p2'", "SELECT 'p3'"];
/// One group: some statements known, some new, one perhaps twice, an error at any place, any split.
#[test]
fn any_split_of_a_piped_reply_and_an_error_at_any_statement() {
    async_cases(150, |mut r| async move {
        let (mut pg, server) = session().await;
        for _ in 0..3 {
            let tx = r.one_in(2);
            let picks: Vec<usize> = (0..1 + r.below(6)).map(|_| r.below(SQL.len())).collect();
            let known: Vec<&str> = pg.stmts.iter().map(|s| s.sql).collect();
            let fails = r.one_in(2).then(|| (r.below(picks.len()), r.one_in(2)));
            let (mut wire, mut want, mut now) = (Vec::new(), Vec::new(), known.clone());
            if tx { wire.extend([msg(b'1', b""), msg(b'2', b""), msg(b'C', b"BEGIN\0")].concat()); }
            for (i, &s) in picks.iter().enumerate() {
                let new = !now.contains(&SQL[s]);
                // An error either of the parse or of the execution, after some rows.
                if fails == Some((i, true)) { wire.extend(error()); break }
                if new { wire.extend(msg(b'1', b"")); now.push(SQL[s]); }
                wire.extend(msg(b'2', b""));
                for n in 0..r.below(3) as i32 { wire.extend(msg(b'D', &row(&[Some(n.to_be_bytes().to_vec())]))); want.push((i, n)); }
                if r.one_in(4) { wire.extend(msg(b'N', b"SNOTICE\0\0")); }
                if fails == Some((i, false)) { wire.extend(error()); break }
                wire.extend(msg(b'C', b"SELECT 1\0"));
            }
            wire.extend(msg(b'Z', if !tx { b"I" } else if fails.is_some() { b"E" } else { b"T" }));
            let mut got = Vec::new();
            let result = {
                // As `transaction` leaves it.
                if tx { (pg.state, pg.begin) = (State::Transaction, true); }
                let mut pipe = pg.pipe().unwrap();
                for &s in &picks { pipe.query(SQL[s], &[]).unwrap(); }
                let pieces = split(&mut r, &wire);
                let mut talk = std::pin::pin!(async { for p in &pieces { server.write(p, &[]).await.unwrap(); settle().await } std::future::pending::<()>().await });
                let mut run = std::pin::pin!(pipe.run(|i, mut row| got.push((i, row.int4().unwrap().unwrap()))));
                std::future::poll_fn(|cx| { use std::future::Future; let _ = talk.as_mut().poll(cx); run.as_mut().poll(cx) }).await
            };
            assert_eq!(got, want);
            assert_eq!(result.is_err(), fails.is_some());
            // Only what the server has parsed counts as prepared, under the number it was sent with.
            assert_eq!(pg.stmts.iter().map(|s| s.sql).collect::<Vec<_>>(), now);
            assert_eq!(kinds(&heard(&server).await).matches('S').count(), 1);
            pg.state = State::Idle;
            assert!(pg.healthy());
        }
    });
}

#[test]
fn a_piped_group_given_up_at_any_point_leaves_nothing_behind() {
    block_on(|| async {
        let (mut pg, server) = session().await;
        // Not sent: too many, too large, invalid, or just dropped.
        let mut pipe = pg.pipe().unwrap();
        for _ in 0..32 { pipe.query("SELECT 1", &[]).unwrap(); }
        assert!(pipe.query("SELECT 1", &[]).is_err());
        drop(pipe);
        let large = "x".repeat(20_000);
        for bad in [("SELECT $1", Param::Text(&large)), ("a\0", Param::Null)] {
            let mut pipe = pg.pipe().unwrap();
            pipe.query("SELECT 2", &[]).unwrap();
            assert!(pipe.query(bad.0, &[bad.1]).is_err());
            // One that was refused must not leave the others to run without it.
            assert!(pipe.run(|_, _| {}).await.is_err());
        }
        pg.pipe().unwrap().run(|_, _| {}).await.unwrap();
        assert!(pg.healthy() && pg.stmts.is_empty() && pg.w.is_empty() && server.peek().is_err());
        std::mem::forget(pg.pipe().unwrap());
        assert!(!pg.healthy() && pg.query("SELECT 1", &[], |_| {}).await.is_err());
        // Sent and dropped, or cut off.
        for cut in [false, true] {
            let (mut pg, server) = session().await;
            let mut pipe = pg.pipe().unwrap();
            pipe.query("SELECT 1", &[]).unwrap();
            {
                let mut run = std::pin::pin!(pipe.run(|_, _| {}));
                std::future::poll_fn(|cx| { assert!(std::future::Future::poll(run.as_mut(), cx).is_pending()); std::task::Poll::Ready(()) }).await;
                if cut { drop(server); assert!(run.await.is_err()); }
            }
            assert!(!pg.healthy() && pg.query("SELECT 1", &[], |_| {}).await.is_err());
        }
    });
}
