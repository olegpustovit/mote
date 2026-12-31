//! What happens to connections with nothing to do.
use super::{Schema, run};
use crate::{Error, Idle, Param, Pg, configure, get, keep_open, set_idle};
use mote::rt;
use std::{cell::{Cell, RefCell}, rc::Rc, time::{Duration, Instant}};

const MS: Duration = Duration::from_millis(1);

/// A login of the test's own, so that the server can tell its connections from everyone else's.
struct Role { name: String, url: &'static str, admin: Pg }
impl Role {
    async fn create(schema: &Schema, limit: i32) -> Result<Self, Error> {
        let name = format!("{}_r", schema.name());
        let mut admin = schema.connect().await?;
        admin.batch(&format!("CREATE ROLE {name} LOGIN PASSWORD 'x' CONNECTION LIMIT {limit}; GRANT USAGE ON SCHEMA {} TO {name}", schema.name())).await?;
        let server = schema.url().split_once('@').expect("a URL with credentials").1;
        let url = format!("postgres://{name}:x@{server}").leak();
        Ok(Self { name, url, admin })
    }
    /// The server's process ids for the role's connections.
    async fn backends(&mut self) -> Result<Vec<i32>, Error> {
        let mut pids = Vec::new();
        self.admin.query("SELECT pid FROM pg_stat_activity WHERE usename = $1", &[Param::Text(&self.name)],
            |mut row| pids.extend(row.int4().ok().flatten())).await?;
        Ok(pids)
    }
    /// Waits for the server to see this many, a second at most.
    async fn count(&mut self, wanted: usize) -> Result<(), Error> {
        let until = Instant::now() + Duration::from_secs(1);
        loop {
            let found = self.backends().await?.len();
            if found == wanted { return Ok(()); }
            assert!(Instant::now() < until, "{found} connections, not {wanted}");
            rt::sleep(5 * MS).await;
        }
    }
    async fn drop_role(mut self) -> Result<(), Error> {
        self.admin.batch(&format!("DROP OWNED BY {0}; DROP ROLE {0}", self.name)).await?;
        Ok(())
    }
}

#[test]
fn reads_the_idle_setting() {
    let read = |s: &str| s.parse::<Idle>().map(|i| i.0);
    assert_eq!((read("keep"), read("0"), read("0.0")), (Ok(None), Ok(None), Ok(None)));
    assert_eq!((read("10"), read("0.05")), (Ok(Some(Duration::from_secs(10))), Ok(Some(50 * MS))));
    for bad in ["", "-1", "soon", "inf", "NaN"] { assert!(read(bad).is_err(), "{bad}"); }
}

#[test]
fn a_burst_after_a_quiet_time_stays_within_the_limit() {
    run(async |schema| {
        let mut role = Role::create(schema, -1).await?;
        configure(role.url, 2);
        set_idle(Idle(Some(20 * MS)));
        drop(get().await?);
        role.count(0).await?;
        let (pids, done) = (Rc::new(RefCell::new(Vec::new())), Rc::new(Cell::new(0)));
        for _ in 0..20 {
            let (pids, done) = (pids.clone(), done.clone());
            rt::spawn(async move {
                let mut db = get().await.expect("a connection");
                db.query("SELECT pg_backend_pid()", &[], |mut row| pids.borrow_mut().extend(row.int4().ok().flatten())).await.expect("a query");
                done.set(done.get() + 1);
            });
        }
        while done.get() < 20 {
            assert!(role.backends().await?.len() <= 2);
            rt::sleep(MS).await;
        }
        let mut used = pids.borrow().clone();
        used.sort_unstable();
        used.dedup();
        assert_eq!((pids.borrow().len(), used.len()), (20, 2));
        role.count(0).await?;
        role.drop_role().await
    });
}

#[test]
fn a_minimum_stays_open_and_the_rest_close() {
    run(async |schema| {
        let mut role = Role::create(schema, -1).await?;
        configure(role.url, 3);
        set_idle(Idle(Some(20 * MS)));
        keep_open(1);
        let (a, b, c) = (get().await?, get().await?, get().await?);
        role.count(3).await?;
        drop((a, b, c));
        role.count(1).await?;
        rt::sleep(60 * MS).await;
        role.count(1).await?;
        crate::pool::clear_idle();
        role.count(0).await?;
        role.drop_role().await
    });
}

#[test]
fn a_refused_connection_is_tried_again() {
    run(async |schema| {
        let mut role = Role::create(schema, 1).await?;
        configure(role.url, 2);
        let holder = Pg::connect(role.url).await?;
        assert_eq!(Pg::connect(role.url).await.err().and_then(|e| e.sqlstate().map(str::to_owned)).as_deref(), Some("53300"));
        rt::spawn(async move {
            rt::sleep(60 * MS).await;
            drop(holder);
        });
        let started = Instant::now();
        let mut db = get().await?;
        assert!(started.elapsed() >= 50 * MS);
        assert_eq!(db.batch("SELECT 1").await?, 1);
        drop(db);
        crate::pool::clear_idle();
        role.count(0).await?;
        role.drop_role().await
    });
}

#[cfg(feature = "listen")]
#[test]
fn a_feed_listens_while_somebody_is_subscribed() {
    run(async |schema| {
        let mut role = Role::create(schema, -1).await?;
        configure(role.url, 2);
        set_idle(Idle(Some(60 * MS)));
        let channel: &'static str = schema.name().to_owned().leak();
        let mut writer = schema.connect().await?;
        let feed = crate::Feed::new(channel);
        role.count(0).await?;
        // Both subscribe while the connection is being made, and both are told once it listens.
        let (mut a, mut b) = (feed.subscribe(), feed.subscribe());
        assert_eq!((a.next().await.as_deref(), b.next().await.as_deref()), (Some(""), Some("")));
        // At once: had "load again" come before LISTEN was in effect, this would go unheard.
        writer.notify(channel, "x").await?;
        assert_eq!((a.next().await.as_deref(), b.next().await.as_deref()), (Some("x"), Some("x")));
        role.count(1).await?;
        drop(a);
        rt::sleep(100 * MS).await;
        role.count(1).await?;
        drop(b);
        role.count(0).await?;

        let mut c = feed.subscribe();
        assert_eq!(c.next().await.as_deref(), Some(""));
        // One that comes while the connection is waiting to be closed keeps it.
        drop(c);
        rt::sleep(30 * MS).await;
        let mut d = feed.subscribe();
        assert_eq!(d.next().await.as_deref(), Some(""));
        rt::sleep(100 * MS).await;
        role.count(1).await?;
        writer.notify(channel, "y").await?;
        assert_eq!(d.next().await.as_deref(), Some("y"));

        // A lost connection: notifications may have been missed, so the subscriber loads again.
        #[cfg(feature = "feed-keys")]
        let mut keyed = {
            let mut sub = feed.subscribe_key("z");
            assert_eq!(sub.next().await, Some(()));
            sub
        };
        let pid = role.backends().await?[0];
        writer.query("SELECT pg_terminate_backend($1)", &[Param::Int4(pid)], |_| {}).await?;
        assert_eq!(d.next().await.as_deref(), Some(""));
        #[cfg(feature = "feed-keys")]
        assert_eq!(keyed.next().await, Some(()));
        writer.notify(channel, "z").await?;
        assert_eq!(d.next().await.as_deref(), Some("z"));
        #[cfg(feature = "feed-keys")]
        {
            assert_eq!(keyed.next().await, Some(()));
            drop(keyed);
        }
        drop(d);
        role.count(0).await?;
        role.drop_role().await
    });
}

#[cfg(feature = "listen")]
#[test]
fn a_kept_feed_stays_connected() {
    run(async |schema| {
        let mut role = Role::create(schema, -1).await?;
        configure(role.url, 2);
        set_idle(Idle(None));
        let channel: &'static str = schema.name().to_owned().leak();
        let feed = crate::Feed::new(channel);
        assert_eq!(feed.subscribe().next().await.as_deref(), Some(""));
        let first = role.backends().await?;
        rt::sleep(60 * MS).await;
        let mut again = feed.subscribe();
        assert_eq!(again.next().await.as_deref(), Some(""));
        assert_eq!((role.backends().await?, first.len()), (first.clone(), 1));
        schema.connect().await?.notify(channel, "x").await?;
        assert_eq!(again.next().await.as_deref(), Some("x"));
        role.drop_role().await
    });
}
