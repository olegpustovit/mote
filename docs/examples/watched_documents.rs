//! One loop, one Feed subscriber, one Topic per watched document.
use mote::{client, http::{self, Body, Ctx, Reply, Req}, log, rt::{self, Topic}};
use mote_pg::{self as pg, Error, Feed, Param, Pg};
use std::{cell::{Cell, RefCell}, collections::BTreeMap, net::{SocketAddr, TcpListener}, rc::Rc, time::Duration};

#[derive(Default)]
struct Entry {
    viewers: usize,
    topic: Rc<Topic>,
    revision: Option<Option<i64>>, // unknown, absent, or present at this revision
}
thread_local!(static WATCHED: RefCell<BTreeMap<i64, Entry>> = const { RefCell::new(BTreeMap::new()) });

struct Watch { id: i64, topic: Rc<Topic> }
impl Watch {
    fn new(id: i64) -> Self {
        let topic = WATCHED.with_borrow_mut(|map| {
            let entry = map.entry(id).or_default();
            entry.viewers += 1;
            entry.topic.clone()
        });
        Self { id, topic }
    }
}
impl Drop for Watch {
    fn drop(&mut self) {
        WATCHED.with_borrow_mut(|map| {
            let entry = map.get_mut(&self.id).unwrap();
            entry.viewers -= 1;
            if entry.viewers == 0 { map.remove(&self.id); }
        });
    }
}

fn events(id: i64, c: &Ctx) -> Reply {
    let watch = Watch::new(id);
    let mut seen = watch.topic.seq();
    let out = c.stream();
    let body = Body::Stream(Box::pin(async move {
        out.send(b"data: reload\n\n").await?; // The browser reads the current document after subscribing.
        while watch.topic.next(&mut seen, &out).await.is_some() {
            out.send(b"data: reload\n\n").await?;
        }
        Ok(())
    }));
    Reply { status: 200, ctype: "text/event-stream", extra: "", body }
}

async fn read_revisions() -> Result<BTreeMap<i64, Option<i64>>, Error> {
    let ids = WATCHED.with_borrow(|map| map.keys().copied().collect::<Vec<_>>());
    let mut revisions: BTreeMap<_, _> = ids.iter().map(|&id| (id, None)).collect();
    if ids.is_empty() { return Ok(revisions); }
    let mut db = pg::get().await?;
    db.query("SELECT id, revision FROM documents WHERE id = ANY($1)", &[Param::Int8Array(&ids)], |mut row| {
        revisions.insert(row.int8().unwrap().unwrap(), row.int8().unwrap());
    }).await?;
    Ok(revisions)
}

fn publish(revisions: BTreeMap<i64, Option<i64>>, reload_all: bool) {
    WATCHED.with_borrow_mut(|map| {
        for (id, revision) in revisions {
            if let Some(entry) = map.get_mut(&id) {
                if reload_all || entry.revision != Some(revision) { entry.topic.publish(b"reload"); }
                entry.revision = Some(revision);
            }
        }
    });
}

async fn forward(feed: Feed) {
    let mut changes = feed.subscribe();
    while let Some(hint) = changes.next().await {
        // Refresh on every hint. After reconnect, invalidate even if the versions look unchanged.
        while !rt::draining() {
            match read_revisions().await {
                Ok(revisions) => { publish(revisions, hint.is_empty()); break; }
                Err(_) => {
                    log::event("error", "cannot read document revisions", &[]);
                    // Retry a failed refresh. There is no periodic read while the feed is quiet.
                    rt::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    }
}

async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply {
    match (r.method, r.path.strip_prefix("/events/").and_then(|id| id.parse().ok())) {
        ("GET", Some(id)) => events(id, c),
        _ => Reply { status: 404, ctype: "text/plain", extra: "", body: Body::Static(b"not found") },
    }
}

#[test]
fn a_viewer_can_join_after_the_query() {
    pg::test::run(async |schema| {
        setup(schema).await?;
        let at = serve()?;
        let mut first = open_events(at, 1).await?;
        reload_event(&mut first).await?;
        let revisions = read_revisions().await?;
        assert_eq!(revisions, [(1, Some(1))].into());

        let mut late = open_events(at, 1).await?;
        let mut new_id = open_events(at, 2).await?;
        reload_event(&mut late).await?;
        reload_event(&mut new_id).await?; // The new ID has its initial reload even though the query missed it.
        publish(revisions, false);
        reload_event(&mut first).await?;
        reload_event(&mut late).await?;
        Ok(())
    });
}

#[test]
fn changes_to_two_documents_and_reconnect_reach_viewers() {
    pg::test::run(async |schema| {
        let mut db = setup(schema).await?;
        let at = serve()?;
        let mut first = open_events(at, 1).await?;
        let mut second = open_events(at, 2).await?;
        reload_event(&mut first).await?;
        reload_event(&mut second).await?;

        let channel = schema.name().to_owned().leak();
        rt::spawn(forward(Feed::new(channel)));
        // The driver's initial refresh proves the LISTEN is active.
        reload_event(&mut first).await?;
        reload_event(&mut second).await?;
        let mut tx = db.transaction().await?;
        tx.query("UPDATE documents SET revision = revision + 1", &[], |_| {}).await?;
        tx.notify(channel, "1").await?;
        tx.notify(channel, "2").await?;
        tx.commit().await?;
        reload_event(&mut first).await?;
        reload_event(&mut second).await?;

        // Simulate a change whose hint was lost. Close only this test's dedicated listener.
        db.query("DELETE FROM documents WHERE id = 2", &[], |_| {}).await?;
        let listen = format!("LISTEN \"{channel}\"");
        let count = db.query("SELECT pg_terminate_backend(pid, 1000) FROM pg_stat_activity WHERE query = $1",
            &[Param::Text(&listen)], |mut row| assert_eq!(row.bool().unwrap(), Some(true))).await?;
        assert_eq!(count, 1);
        reload_event(&mut first).await?; // An unchanged document also refreshes on reconnect.
        reload_event(&mut second).await?;
        assert_eq!(WATCHED.with_borrow(|map| map[&2].revision), Some(None));
        Ok(())
    });
}

#[test]
fn stream_ends_and_entries_are_removed_at_shutdown() {
    let ended = Rc::new(Cell::new(false));
    let observed = ended.clone();
    rt::run(async move {
        let at = serve().unwrap();
        let mut first = open_events(at, 1).await.unwrap();
        let mut second = open_events(at, 1).await.unwrap();
        reload_event(&mut first).await.unwrap();
        reload_event(&mut second).await.unwrap();
        assert_eq!(WATCHED.with_borrow(|map| map[&1].viewers), 2);
        let _guard = rt::live();
        rt::stop();
        observed.set(matches!(first.next().await, Ok(None)) && matches!(second.next().await, Ok(None)));
    }).unwrap();
    assert!(ended.get());
    assert!(WATCHED.with_borrow(BTreeMap::is_empty));
}

async fn setup(schema: &pg::test::Schema) -> Result<Pg, Error> {
    pg::configure(schema.url().to_owned().leak(), 2);
    let mut db = schema.connect().await?;
    db.batch("CREATE TABLE documents (id bigint PRIMARY KEY, revision bigint NOT NULL); INSERT INTO documents VALUES (1, 1), (2, 1)").await?;
    Ok(db)
}

fn serve() -> std::io::Result<SocketAddr> {
    let at = mote::test::address();
    let listener = TcpListener::bind(at)?;
    rt::spawn(async move { http::serve_on(listener, Default::default(), &route).await.unwrap(); });
    Ok(at)
}

async fn open_events(at: SocketAddr, id: i64) -> std::io::Result<client::Response<rt::Io>> {
    let io = client::dial(&at.ip().to_string(), at.port()).await?;
    let reply = client::send(io, format!("GET /events/{id} HTTP/1.1\r\nhost: localhost\r\n\r\n").as_bytes()).await?;
    assert_eq!(reply.status, 200);
    Ok(reply)
}

async fn reload_event(reply: &mut client::Response<rt::Io>) -> std::io::Result<()> {
    let mut event = Vec::new();
    while !event.ends_with(b"\n\n") {
        event.extend_from_slice(reply.next().await?.expect("stream ended before event"));
    }
    assert_eq!(event, b"data: reload\n\n");
    Ok(())
}
