use crate::{Error, Param, Pg, bad, db_err, pool, types::Read};
use mote::{log::{self, F}, rt::{self, Topic}};
use std::{cell::RefCell, collections::BTreeMap, future::{Future, poll_fn}, io, pin::{Pin, pin}, rc::Rc, task::Poll, time::{Duration, Instant}};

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
    /// Registers LISTEN before returning. Add channels to listen to them on the same connection.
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

/// A channel that is listened to only while somebody wants to hear it: the usual way to live
/// updates. The first subscriber opens a connection (to the URL given to [`configure`](crate::configure)),
/// and it closes once nobody has been subscribed for the [idle time](crate::set_idle). With
/// `Idle(None)` it stays open once opened. Keep one per channel and per loop, in a `thread_local!`. Each open Feed uses
/// one dedicated connection outside the query pool.
pub struct Feed(Rc<Shared>);
struct Shared { channel: &'static str, state: RefCell<State> }
#[derive(Default)]
struct State {
    /// Subscribers waiting for news, and the tasks to wake.
    waiting: BTreeMap<u64, u32>,
    serial: u64,
    subscribers: usize,
    /// When the last subscriber left.
    left: Option<Instant>,
    /// The task that holds the connection, while there is one.
    driver: Option<u32>,
    running: bool,
    listening: bool,
    /// Counts the times LISTEN came into effect. A subscriber that has not seen the current one may
    /// have missed something, and is told to load again.
    epoch: u64,
    /// Counts notifications, of which only the newest is kept.
    seq: u64,
    latest: Rc<str>,
    #[cfg(feature = "feed-keys")]
    keys: BTreeMap<u64, Key>,
}
impl State {
    fn wake(&self) { for &task in self.waiting.values() { rt::wake(task); } }

    #[cfg(feature = "feed-keys")]
    fn mark_keys(&mut self, payload: &str) {
        for entry in self.keys.values_mut() {
            if payload.is_empty() || entry.text.as_ref() == payload {
                entry.dirty = true;
                if let Some(task) = entry.waiting.take() { rt::wake(task); }
            }
        }
    }

    fn published(&mut self, payload: String) {
        #[cfg(feature = "feed-keys")]
        self.mark_keys(&payload);
        self.latest = payload.into();
        self.seq += 1;
        self.wake();
    }

    fn opened(&mut self) {
        self.listening = true;
        self.epoch += 1;
        self.wake();
        #[cfg(feature = "feed-keys")]
        self.mark_keys("");
    }
}

#[cfg(feature = "feed-keys")]
struct Key { text: Box<str>, dirty: bool, waiting: Option<u32> }

/// One exact-payload subscription to a [`Feed`]. Dropping it unsubscribes.
#[cfg(feature = "feed-keys")]
pub struct KeyChanges { feed: Rc<Shared>, serial: u64 }

#[cfg(feature = "feed-keys")]
impl KeyChanges {
    /// Waits until the subscribed key needs reloading, or returns None on shutdown.
    /// The first call waits for LISTEN to be in effect; reconnects and empty payloads also
    /// require a reload. Matching notifications coalesce, but a different key cannot overwrite one.
    pub async fn next(&mut self) -> Option<()> {
        struct ClearWait<'a>(&'a KeyChanges);
        impl Drop for ClearWait<'_> {
            fn drop(&mut self) {
                self.0.feed.state.borrow_mut().keys.get_mut(&self.0.serial).unwrap().waiting = None;
            }
        }
        let _wait = ClearWait(self);
        poll_fn(|_| {
            if rt::draining() { return Poll::Ready(None); }
            let mut state = self.feed.state.borrow_mut();
            let listening = state.listening;
            let key = state.keys.get_mut(&self.serial).unwrap();
            if listening && key.dirty {
                key.dirty = false;
                return Poll::Ready(Some(()));
            }
            key.waiting = Some(rt::current());
            Poll::Pending
        }).await
    }
}

#[cfg(feature = "feed-keys")]
impl Drop for KeyChanges {
    fn drop(&mut self) {
        let mut state = self.feed.state.borrow_mut();
        state.keys.remove(&self.serial);
        state.unsubscribe();
    }
}

/// One subscriber of a [`Feed`]; dropping it unsubscribes.
pub struct Changes { feed: Rc<Shared>, serial: u64, epoch: u64, seq: u64 }

impl Feed {
    /// Connects nowhere yet. A channel name is 1 to 63 bytes.
    pub fn new(channel: &'static str) -> Self { Self(Rc::new(Shared { channel, state: RefCell::default() })) }

    /// Subscribes, and connects if need be. Call inside `rt::run`.
    pub fn subscribe(&self) -> Changes {
        let mut state = self.0.state.borrow_mut();
        let serial = self.start(&mut state);
        Changes { feed: self.0.clone(), serial, epoch: 0, seq: 0 }
    }

    /// Subscribes to one exact payload on the same connection as [`Feed::subscribe`].
    /// Subscribe and await [`KeyChanges::next`] before the first database query. Keep the
    /// subscription while querying and sending the reply: notifications arriving between a
    /// query and the next wait stay pending. Call inside [`rt::run`].
    #[cfg(feature = "feed-keys")]
    pub fn subscribe_key(&self, key: &str) -> KeyChanges {
        let mut state = self.0.state.borrow_mut();
        let serial = self.start(&mut state);
        state.keys.insert(serial, Key { text: key.into(), dirty: true, waiting: None });
        KeyChanges { feed: self.0.clone(), serial }
    }

    fn start(&self, state: &mut State) -> u64 {
        state.subscribers += 1;
        state.serial += 1;
        if !state.running {
            state.running = true;
            rt::spawn(drive(self.0.clone()));
        }
        state.serial
    }
}

impl Changes {
    /// Waits for news, or returns None when the app is stopping.
    ///
    /// An empty string means "load what you show again": it comes first, as soon as the database is
    /// being listened to, and again after a lost connection. Whatever was committed before it is
    /// there to be read. Otherwise it is the payload of the newest notification: one that arrives
    /// while the subscriber is busy replaces the one before.
    pub async fn next(&mut self) -> Option<Rc<str>> {
        poll_fn(|_| {
            if rt::draining() { return Poll::Ready(None); }
            let mut state = self.feed.state.borrow_mut();
            if state.listening && self.epoch != state.epoch {
                (self.epoch, self.seq) = (state.epoch, state.seq);
                return Poll::Ready(Some("".into()));
            }
            if state.listening && self.seq != state.seq {
                self.seq = state.seq;
                return Poll::Ready(Some(state.latest.clone()));
            }
            state.waiting.insert(self.serial, rt::current());
            Poll::Pending
        }).await
    }
}

impl Drop for Changes {
    fn drop(&mut self) {
        let mut state = self.feed.state.borrow_mut();
        state.waiting.remove(&self.serial);
        state.unsubscribe();
    }
}

impl State {
    fn unsubscribe(&mut self) {
        self.subscribers -= 1;
        if self.subscribers == 0 {
            self.left = Some(Instant::now());
            // It has a time to close to set.
            if let Some(driver) = self.driver { rt::wake(driver); }
        }
    }
}

impl Shared {
    /// How long until the connection is to be closed, or None while it is wanted.
    fn quiet_left(&self) -> Option<Duration> {
        let idle = pool::settings().1.0?;
        let state = self.state.borrow();
        (state.subscribers == 0).then(|| idle.saturating_sub(state.left.map_or(Duration::ZERO, |at| at.elapsed())))
    }

    /// Passes notifications on until the connection is no longer wanted (Ok) or fails.
    async fn forward(&self, listener: &mut Listener) -> Result<(), Error> {
        let mut timer: Option<Pin<Box<dyn Future<Output = ()>>>> = None;
        loop {
            let got = {
                let mut incoming = pin!(listener.next());
                poll_fn(|cx| {
                    if let Poll::Ready(got) = incoming.as_mut().poll(cx) { return Poll::Ready(Some(got)); }
                    loop {
                        let Some(left) = self.quiet_left() else { return Poll::Pending };
                        if left.is_zero() { return Poll::Ready(None); }
                        // One timer at a time, however often subscribers come and go.
                        if timer.get_or_insert_with(|| Box::pin(rt::sleep(left))).as_mut().poll(cx).is_pending() { return Poll::Pending; }
                        timer = None;
                    }
                }).await
            };
            let Some(payload) = got else { return Ok(()) };
            self.state.borrow_mut().published(payload?);
        }
    }

    /// Connects, unless the app begins to stop first: a half-made connection must be dropped while
    /// the runtime is still there to close it.
    async fn open(&self) -> Option<Result<Listener, Error>> {
        let mut connect = pin!(Listener::connect(pool::settings().0, self.channel));
        poll_fn(|cx| if rt::draining() { Poll::Ready(None) } else { connect.as_mut().poll(cx).map(Some) }).await
    }
}

/// Holds the connection of a feed for as long as it is wanted.
async fn drive(feed: Rc<Shared>) {
    feed.state.borrow_mut().driver = Some(rt::current());
    let mut pause = Duration::from_millis(100);
    // Wanted while somebody is subscribed, and always when nothing is to be closed.
    while !rt::draining() && (pool::settings().1.0.is_none() || feed.state.borrow().subscribers > 0) {
        let Some(opened) = feed.open().await else { break };
        let failed = match opened {
            Ok(mut listener) => {
                pause = Duration::from_millis(100);
                feed.state.borrow_mut().opened();
                let done = feed.forward(&mut listener).await;
                feed.state.borrow_mut().listening = false;
                // Nothing awaits between this and `running = false`: a later subscriber starts anew.
                let Err(e) = done else { break };
                e
            }
            Err(e) => e,
        };
        if rt::draining() { break; }
        log::event("error", "cannot listen", &[("channel", F::S(feed.channel)), ("error", F::S(&failed.to_string()))]);
        rt::sleep(pause).await;
        pause = (pause * 2).min(Duration::from_secs(5));
    }
    let mut state = feed.state.borrow_mut();
    (state.driver, state.running) = (None, false);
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

#[cfg(all(test, feature = "feed-keys"))]
mod keyed_tests {
    use super::*;

    fn poll<T>(f: impl Future<Output = T>) -> Poll<T> {
        pin!(f).poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
    }

    #[test]
    fn matching_during_a_query_survives_other_notifications() {
        crate::test::run(async |schema| {
            crate::configure(schema.url().to_owned().leak(), 2);
            let channel = schema.name().to_owned().leak();
            let feed = Feed::new(channel);
            let mut writer = schema.connect().await?;
            let mut a = feed.subscribe_key("A");
            let mut b = feed.subscribe_key("B");
            let mut other = feed.subscribe_key("AB");
            let mut all = feed.subscribe();
            assert_eq!(a.next().await, Some(()));
            assert_eq!(b.next().await, Some(()));
            assert_eq!(other.next().await, Some(()));
            assert_eq!(all.next().await.as_deref(), Some(""));
            // No keyed reader re-arms while work is in flight. The legacy subscriber is
            // our barrier: seeing B proves the driver has consumed the preceding A.
            writer.batch(&format!("BEGIN; NOTIFY {channel}, 'A'; NOTIFY {channel}, 'B'; COMMIT")).await?;
            while all.next().await.as_deref() != Some("B") {}
            assert_eq!(poll(a.next()), Poll::Ready(Some(())));
            assert_eq!(poll(b.next()), Poll::Ready(Some(())));
            assert!(poll(a.next()).is_pending());
            assert!(poll(other.next()).is_pending());
            writer.notify(channel, "").await?;
            assert_eq!(all.next().await.as_deref(), Some(""));
            assert_eq!(poll(a.next()), Poll::Ready(Some(())));
            assert_eq!(poll(b.next()), Poll::Ready(Some(())));
            assert_eq!(poll(other.next()), Poll::Ready(Some(())));

            Ok(())
        });
    }

    #[test]
    fn a_thousand_keyed_subscriptions_leave_no_waiters() {
        crate::test::run(async |_| {
            let feed = Feed::new("unused");
            // Suppress the driver; register and drop every waiter before a socket is needed.
            feed.0.state.borrow_mut().running = true;
            let mut readers: Vec<_> = (0..1000).map(|i| feed.subscribe_key(&format!("key-{i}"))).collect();
            let mut waits: Vec<_> = readers.iter_mut().map(|reader| Box::pin(reader.next())).collect();
            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            for wait in &mut waits { assert!(wait.as_mut().poll(&mut cx).is_pending()); }
            assert!(feed.0.state.borrow().keys.values().all(|key| key.waiting.is_some()));
            drop(waits);
            assert!(feed.0.state.borrow().keys.values().all(|key| key.waiting.is_none()));
            drop(readers);
            let state = feed.0.state.borrow();
            assert!(state.keys.is_empty());
            assert_eq!(state.subscribers, 0);
            Ok(())
        });
    }
}

#[cfg(all(test, feature = "feed-keys"))]
#[test]
#[ignore = "manual fan-out measurement, run with T_SLOW=1 and --release"]
fn measure_keyed_fanout() {
    use std::{hint::black_box, time::Instant};
    let mut state = State::default();
    for i in 0..1000 {
        state.keys.insert(i, Key { text: format!("key-{i:04}").into(), dirty: false, waiting: None });
    }
    let n = 20_000;
    for payload in ["key-0999", "key-1001", ""] {
        for _ in 0..5 {
            let start = Instant::now();
            for _ in 0..n { black_box(&mut state).mark_keys(black_box(payload)); }
            println!("keys=1000 payload={payload:?} iterations={n} ns_per_dispatch={:.1}", start.elapsed().as_nanos() as f64 / n as f64);
        }
    }
}
