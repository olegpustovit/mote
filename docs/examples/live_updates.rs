//! Commit a change, forward NOTIFY to a Topic, and send an event to the browser.
use mote::{client, http::{self, Body, Ctx, Reply}, rt::{self, Topic}};
use mote_pg::{self as pg, Error, Listener, Pg};
use std::{net::TcpListener, rc::Rc};

// This server has one loop. Listener::run takes an Rc on that loop.
thread_local!(static CHANGES: Rc<Topic> = Rc::new(Topic::new()));

async fn add(db: &mut Pg, channel: &str) -> Result<(), Error> {
    let mut tx = db.transaction().await?;
    tx.query("INSERT INTO items DEFAULT VALUES", &[], |_| {}).await?;
    tx.notify(channel, "").await?;
    tx.commit().await
}

fn events(c: &Ctx) -> Reply {
    let changes = CHANGES.with(Rc::clone);
    let out = c.stream();
    let mut seen = changes.seq();
    let body = Body::Stream(Box::pin(async move {
        if out.closed() { return Ok(()); }
        // Refresh on connect as well as after each write or listener reconnect.
        out.send(b"data: reload\n\n").await?;
        while changes.next(&mut seen, &out).await.is_some() {
            out.send(b"data: reload\n\n").await?;
        }
        Ok(())
    }));
    Reply { status: 200, ctype: "text/event-stream", extra: "", body }
}

#[test]
fn a_committed_change_reaches_the_stream() {
    pg::test::run(async |schema| {
        let mut db = schema.connect().await?;
        db.batch("CREATE TABLE items (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY)").await?;
        let channel = schema.name(); // LISTEN channels are database-wide, even in a test schema.
        let listener = Listener::connect(schema.url(), channel).await?;
        rt::spawn(listener.run(CHANGES.with(Rc::clone)));

        let at = mote::test::address();
        let socket = TcpListener::bind(at)?;
        rt::spawn(async move {
            http::serve_on(socket, Default::default(), &async |_, c| events(c)).await.unwrap();
        });
        let io = client::dial(&at.ip().to_string(), at.port()).await?;
        let mut stream = client::send(io, b"GET /events HTTP/1.1\r\nhost: localhost\r\n\r\n").await?;
        assert_eq!(stream.status, 200);
        read_reload(&mut stream).await?;
        add(&mut db, channel).await?;
        read_reload(&mut stream).await?;
        Ok(())
    });
}

async fn read_reload(stream: &mut client::Response<rt::Io>) -> std::io::Result<()> {
    let mut event = Vec::new();
    while !event.ends_with(b"\n\n") {
        event.extend_from_slice(stream.next().await?.expect("stream ended before event"));
    }
    assert_eq!(event, b"data: reload\n\n");
    Ok(())
}

#[cfg(test)]
mod feed;
#[cfg(test)]
mod watched_documents;
