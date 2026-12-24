use crate::{Error, Param, Pg, bad, db_err, types::Read};
use mote::rt::{self, Topic};
use std::{io, rc::Rc, time::Duration};

pub(crate) struct Notifications { channel: String, latest: Option<String> }
impl Notifications {
    pub(crate) fn push(&mut self, bytes: &[u8]) -> io::Result<()> {
        let mut r = Read(bytes);
        r.bytes(4)?; // sender's backend PID
        let channel = r.cstr()?;
        let payload = r.cstr()?;
        r.end()?;
        if channel == self.channel { self.latest = Some(payload.to_owned()); }
        Ok(())
    }
}

/// One dedicated PostgreSQL connection for a channel. Payloads are latest-value updates, like Topic.
pub struct Listener { pub(crate) pg: Pg, url: String, channel: String }
impl Listener {
    /// Registers LISTEN before returning. Start a listener once per channel per process.
    pub async fn connect(url: &str, channel: &str) -> Result<Self, Error> {
        let pg = Self::subscribe(url, channel).await?;
        Ok(Self { pg, url: url.into(), channel: channel.into() })
    }
    async fn subscribe(url: &str, channel: &str) -> Result<Pg, Error> {
        if channel.is_empty() || channel.len() > 63 || channel.contains('\0') { return Err(bad("invalid PostgreSQL notification channel").into()); }
        let mut pg = Pg::connect(url).await?;
        pg.notifications = Some(Notifications { channel: channel.into(), latest: None });
        pg.batch(&format!("LISTEN \"{}\"", channel.replace('"', "\"\""))).await?;
        pg.w = Vec::new();
        Ok(pg)
    }
    /// Waits for the next notification without a periodic socket wakeup.
    /// Dropping this future leaves any partial message available to the next call.
    pub async fn next(&mut self) -> Result<String, Error> {
        loop {
            let notifications = self.pg.notifications.as_mut().unwrap();
            if let Some(payload) = notifications.latest.take() { return Ok(payload); }
            let (kind, a, b) = self.pg.msg(true).await?;
            match kind {
                b'A' => self.pg.notifications.as_mut().unwrap().push(&self.pg.r[a..b])?,
                b'E' => return Err(db_err(&self.pg.r[a..b])),
                b'N' | b'S' => {}
                _ => return Err(bad("unexpected message on a PostgreSQL listener").into()),
            }
        }
    }
    /// Forwards notifications to the topic until runtime shutdown, reconnecting after failures.
    /// PostgreSQL does not retain notifications sent during a disconnect, so the topic gets one
    /// empty message after a reconnect. Clients should treat it as "load everything again".
    pub async fn run(mut self, topic: Rc<Topic>) {
        while !rt::draining() {
            match self.next().await {
                Ok(payload) => topic.publish(payload.as_bytes()),
                Err(_) if self.reconnect().await => topic.publish(b""),
                Err(_) => return,
            }
        }
    }
    pub(crate) async fn reconnect(&mut self) -> bool {
        self.pg.close();
        self.pg.r = Vec::new();
        self.pg.w = Vec::new();
        let mut delay = Duration::from_millis(100);
        while !rt::draining() {
            rt::sleep(delay).await;
            if rt::draining() { break; }
            if let Ok(pg) = Self::subscribe(&self.url, &self.channel).await { self.pg = pg; return true; }
            delay = (delay * 2).min(Duration::from_secs(60));
        }
        false
    }
}

impl Pg {
    /// Sends a notification on commit. The payload must be UTF-8 and fit PostgreSQL's NOTIFY limit.
    pub async fn notify(&mut self, channel: &str, payload: &str) -> Result<(), Error> {
        self.query("SELECT pg_catalog.pg_notify($1, $2)", &[Param::Text(channel), Param::Text(payload)], |_| {}).await?;
        Ok(())
    }
}
