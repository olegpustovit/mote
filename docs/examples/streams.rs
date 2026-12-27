//! An HTTP stream finishes when the runtime drains.
#[test]
fn a_topic_stream_finishes_at_shutdown() {
    use mote::{client, http::{self, Body, Reply}, rt::{self, Topic}};
    use std::{cell::Cell, net::TcpListener, rc::Rc};
    static CHANGES: Topic = Topic::new();
    let at = mote::test::address();
    let listener = TcpListener::bind(at).unwrap();
    let ended = Rc::new(Cell::new(false));
    let observed = ended.clone();
    rt::run(async move {
        rt::spawn(async move {
            http::serve_on(listener, Default::default(), &async |_, c| {
                let out = c.stream();
                Reply { status: 200, ctype: "text/plain", extra: "", body: Body::Stream(Box::pin(async move {
                    out.send(b"!").await?;
                    let mut seen = CHANGES.seq();
                    assert!(CHANGES.next(&mut seen, &out).await.is_none());
                    Ok(())
                })) }
            }).await.unwrap();
        });
        let io = client::dial(&at.ip().to_string(), at.port()).await.unwrap();
        let mut reply = client::send(io, b"GET / HTTP/1.1\r\nhost: localhost\r\n\r\n").await.unwrap();
        assert_eq!(reply.next().await.unwrap().unwrap(), b"!");
        let _guard = rt::live();
        rt::stop();
        observed.set(matches!(reply.next().await, Ok(None)));
    }).unwrap();
    assert!(ended.get());
}
