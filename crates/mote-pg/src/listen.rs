use crate::{Error, Param, Pg, bad, db_err, types::Read};
use mote::rt::{self, Topic};
use std::{io, rc::Rc, time::Duration};

/// Where a channel's notifications go.
enum Sink {
    /// The first channel: `next` returns it and `run` publishes it.
    Caller,
    Topic(Rc<Topic>),
    #[cfg(feature = "jobs")]
    Bell(crate::jobs::Bell),
}
impl Sink {
    fn tell(&self, payload: &str) {
        match self {
            Sink::Caller => {}
            Sink::Topic(topic) => topic.publish(payload.as_bytes()),
            #[cfg(feature = "jobs")]
            Sink::Bell(bell) => bell.ring(),
        }
    }
}
struct Channel { name: String, latest: Option<String>, sink: Sink }

#[derive(Default)]
pub(crate) struct Notifications(Vec<Channel>);
impl Notifications {
    pub(crate) fn push(&mut self, bytes: &[u8]) -> io::Result<()> {
        let mut r = Read(bytes);
        r.bytes(4)?; // sender's backend PID
        let channel = r.cstr()?;
        let payload = r.cstr()?;
        r.end()?;
        if let Some(c) = self.0.iter_mut().find(|c| c.name == channel) { c.latest = Some(payload.to_owned()); }
        Ok(())
    }
}

/// One dedicated PostgreSQL connection that listens on one or more channels.
/// Payloads are latest-value updates, like `Topic`.
pub struct Listener { pub(crate) pg: Pg, url: String }
impl Listener {
    /// Registers LISTEN before returning. One listener per process is enough: add channels to it.
    pub async fn connect(url: &str, channel: &str) -> Result<Self, Error> {
        check(channel)?;
        let mut pg = Self::open(url).await?;
        listen(&mut pg, channel).await?;
        pg.notifications = Some(Notifications(vec![Channel { name: channel.into(), latest: None, sink: Sink::Caller }]));
        pg.w = Vec::new();
        Ok(Self { pg, url: url.into() })
    }
    async fn open(url: &str) -> Result<Pg, Error> {
        let mut pg = Pg::connect(url).await?;
        pg.notifications = Some(Notifications::default());
        Ok(pg)
    }
    /// Listens on one more channel over the same connection, and publishes what it hears to `topic`
    /// while `run` or `next` is waiting.
    pub async fn also(&mut self, channel: &str, topic: Rc<Topic>) -> Result<(), Error> { self.add(channel, Sink::Topic(topic)).await }

    #[cfg(feature = "jobs")]
    pub(crate) async fn add_bell(&mut self, channel: &str, bell: crate::jobs::Bell) -> Result<(), Error> { self.add(channel, Sink::Bell(bell)).await }

    async fn add(&mut self, channel: &str, sink: Sink) -> Result<(), Error> {
        check(channel)?;
        if self.channels()?.0.iter().any(|c| c.name == channel) { return Err(bad("already listening on this channel").into()); }
        // Known before the server is asked, so that nothing sent in between is dropped.
        self.channels()?.0.push(Channel { name: channel.into(), latest: None, sink });
        let done = listen(&mut self.pg, channel).await;
        self.pg.w = Vec::new();
        if done.is_err() { self.channels()?.0.pop(); }
        done
    }
    fn channels(&mut self) -> Result<&mut Notifications, Error> {
        self.pg.notifications.as_mut().ok_or_else(|| bad("this listener is closed").into())
    }
    /// Waits for the next notification on the first channel, without a periodic socket wakeup.
    /// Those of other channels are passed on meanwhile.
    /// Dropping this future leaves any partial message available to the next call.
    pub async fn next(&mut self) -> Result<String, Error> {
        loop {
            let channels = &mut self.channels()?.0;
            for c in &mut channels[1..] {
                if let Some(payload) = c.latest.take() { c.sink.tell(&payload); }
            }
            if let Some(payload) = channels[0].latest.take() { return Ok(payload); }
            let (kind, a, b) = self.pg.msg(true).await?;
            match kind {
                b'A' => self.pg.notifications.as_mut().unwrap().push(&self.pg.r[a..b])?,
                b'E' => return Err(db_err(&self.pg.r[a..b])),
                b'N' | b'S' => {}
                _ => return Err(bad("unexpected message on a PostgreSQL listener").into()),
            }
        }
    }
    /// Forwards notifications until runtime shutdown, reconnecting after failures: the first
    /// channel to `topic`, the others to where they were added. PostgreSQL does not keep
    /// notifications sent during a disconnect, so after a reconnect every channel gets one empty
    /// message. Treat it as "load everything again".
    pub async fn run(mut self, topic: Rc<Topic>) {
        while !rt::draining() {
            match self.next().await {
                Ok(payload) => topic.publish(payload.as_bytes()),
                Err(_) if self.reconnect().await => {
                    topic.publish(b"");
                    if let Ok(channels) = self.channels() {
                        for c in &channels.0 { c.sink.tell(""); }
                    }
                }
                Err(_) => return,
            }
        }
    }
    pub(crate) async fn reconnect(&mut self) -> bool {
        self.pg.close();
        self.pg.r = Vec::new();
        self.pg.w = Vec::new();
        self.pg.at = 0;
        let mut delay = Duration::from_millis(100);
        while !rt::draining() {
            rt::sleep(delay).await;
            if rt::draining() { break; }
            if let Ok(mut pg) = self.subscribe_again().await {
                // Moved only now: a cancelled or failed attempt keeps the channels.
                pg.notifications = self.pg.notifications.take();
                pg.w = Vec::new();
                self.pg = pg;
                return true;
            }
            delay = (delay * 2).min(Duration::from_secs(60));
        }
        false
    }
    async fn subscribe_again(&self) -> Result<Pg, Error> {
        let mut pg = Self::open(&self.url).await?;
        let channels = self.pg.notifications.as_ref().ok_or_else(|| bad("this listener is closed"))?;
        for c in &channels.0 { listen(&mut pg, &c.name).await?; }
        Ok(pg)
    }
}

fn check(channel: &str) -> Result<(), Error> {
    if channel.is_empty() || channel.len() > 63 || channel.contains('\0') { return Err(bad("invalid PostgreSQL notification channel").into()); }
    Ok(())
}
async fn listen(pg: &mut Pg, channel: &str) -> Result<(), Error> {
    pg.batch(&format!("LISTEN \"{}\"", channel.replace('"', "\"\""))).await?;
    Ok(())
}

impl Pg {
    /// Sends a notification on commit. The payload must be UTF-8 and fit PostgreSQL's NOTIFY limit.
    pub async fn notify(&mut self, channel: &str, payload: &str) -> Result<(), Error> {
        self.query("SELECT pg_catalog.pg_notify($1, $2)", &[Param::Text(channel), Param::Text(payload)], |_| {}).await?;
        Ok(())
    }
}
