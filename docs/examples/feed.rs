//! The starter's model: one Feed per channel and loop, shared by that loop's streams.
use mote::{client, http::{self, Body, Ctx, Reply}, rt};
use mote_pg::{self as pg, Error, Feed, Pg};
use std::net::TcpListener;

const ITEMS: &str = "doc_feed_items_changed";
thread_local!(static ITEMS_FEED: Feed = Feed::new(ITEMS));

async fn add(db: &mut Pg) -> Result<(), Error> {
    let mut tx = db.transaction().await?;
    tx.query("INSERT INTO items DEFAULT VALUES", &[], |_| {}).await?;
    tx.notify(ITEMS, "reload").await?;
    tx.commit().await
}

fn events(c: &Ctx) -> Reply {
    let out = c.stream();
    let mut changes = ITEMS_FEED.with(Feed::subscribe);
    let body = Body::Stream(Box::pin(async move {
        // First event follows LISTEN. Initial load, later changes and reconnect all use the same event.
        while changes.next().await.is_some() {
            out.send(b"data: reload\n\n").await?;
        }
        Ok(()) // The runtime is draining. Disconnect also drops the future and subscription.
    }));
    Reply { status: 200, ctype: "text/event-stream", extra: "", body }
}

#[test]
fn feed_sends_initial_and_committed_updates() {
    pg::test::run(async |schema| {
        pg::configure(schema.url().to_owned().leak(), 2);
        let mut db = schema.connect().await?;
        db.batch("CREATE TABLE items (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY)").await?;
        let at = mote::test::address();
        let listener = TcpListener::bind(at)?;
        rt::spawn(async move {
            http::serve_on(listener, Default::default(), &async |_, c| events(c)).await.unwrap();
        });
        let io = client::dial(&at.ip().to_string(), at.port()).await?;
        let mut stream = client::send(io, b"GET /events HTTP/1.1\r\nhost: localhost\r\n\r\n").await?;
        assert_eq!(stream.status, 200);
        for initial in [true, false] {
            if !initial { add(&mut db).await?; }
            let mut event = Vec::new();
            while !event.ends_with(b"\n\n") {
                event.extend_from_slice(stream.next().await?.expect("stream ended before event"));
            }
            assert_eq!(event, b"data: reload\n\n");
        }
        Ok(())
    });
}
