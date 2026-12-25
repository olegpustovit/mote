//! `mote-pg` in a program that is not a server, and the little the commands ask of a database.
use crate::Result;
use mote::rt;
use mote_pg::{Error, Pg};
use std::sync::mpsc;

/// Runs one task on a mote runtime in a thread of its own and returns what it returns.
pub fn run<T: Send + 'static>(task: impl AsyncFnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    let (send, receive) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        rt::run(async move {
            // Dropped when the task ends, however it ends.
            let _stop = Stop;
            let _ = send.send(task().await);
        })
    });
    match thread.join() {
        Ok(Ok(())) => receive.recv().unwrap_or_else(|_| Err("the database task stopped early".into())),
        Ok(Err(e)) => Err(format!("cannot start the runtime: {e}")),
        Err(_) => Err("the database task panicked".into()),
    }
}

struct Stop;
impl Drop for Stop {
    fn drop(&mut self) {
        // SAFETY: rt::run blocks SIGTERM on this thread and reads it from a signalfd: this ends the run.
        unsafe { libc::raise(libc::SIGTERM) };
    }
}

/// The server's own words, without the SQLSTATE in front.
pub fn say(e: Error) -> String {
    match e {
        Error::Db { msg, .. } => msg,
        e => e.to_string(),
    }
}

pub async fn connect(url: &str) -> Result<Pg> {
    Pg::connect(url).await.map_err(|e| {
        // The host, never the password.
        let host = url.split_once('@').and_then(|u| u.1.split('/').next()).unwrap_or("?");
        format!("cannot connect to PostgreSQL at {host}: {}", say(e))
    })
}

/// The database a URL names. It goes into SQL and gets a suffix, so it must be a plain name.
pub fn database_of(url: &str) -> Result<&str> {
    let name = url.rsplit_once('/').map_or("", |u| u.1);
    let plain = !name.is_empty() && name.len() <= 63 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if plain { Ok(name) } else { Err("the database URL must end in /name, of letters, digits, _ and - (at most 63)".into()) }
}

/// What the names of `mote sql`'s scratch databases start with, short enough that `_sql_<pid>` still
/// fits in PostgreSQL's 63 bytes. A long name is cut and told apart by a hash of the whole.
pub fn scratch_base(database: &str) -> String {
    if database.len() <= 51 {
        return database.to_owned();
    }
    format!("{}_{:08x}", &database[..42], crate::build::hash(database) as u32)
}

pub fn with_database(url: &str, database: &str) -> String {
    let server = url.rsplit_once('/').map_or(url, |u| u.0);
    format!("{server}/{database}")
}

/// Creates the database named in the URL if it is missing.
pub fn ensure_database(url: &str) -> Result {
    let url = url.to_owned();
    run(async move || {
        let name = database_of(&url)?;
        let mut admin = connect(&with_database(&url, "postgres")).await?;
        match admin.batch(&format!("CREATE DATABASE \"{name}\"")).await {
            Ok(_) => Ok(()),
            // Already there, or another process is creating it right now.
            Err(e) if matches!(e.sqlstate(), Some("42P04" | "23505")) => Ok(()),
            Err(e) => Err(say(e)),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swaps_the_database_and_refuses_odd_names() {
        let url = "postgres://u:p/w@127.0.0.1:5432/app_db";
        assert_eq!(database_of(url), Ok("app_db"));
        assert_eq!(with_database(url, "postgres"), "postgres://u:p/w@127.0.0.1:5432/postgres");
        assert!(database_of("postgres://u@h/a\"b").is_err() && database_of("postgres://u@h/").is_err());
        let long = "a".repeat(63);
        assert_eq!(database_of(&format!("postgres://u@h/{long}")), Ok(long.as_str()));
        assert!(database_of(&format!("postgres://u@h/{long}a")).is_err());
        let other = format!("{}b", &long[1..]);
        assert_eq!(scratch_base("app"), "app");
        assert_eq!((scratch_base(&long).len(), scratch_base(&long) == scratch_base(&other)), (51, false));
    }
}
