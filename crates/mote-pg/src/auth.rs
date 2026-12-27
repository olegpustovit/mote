use crate::{Error, Pg, State, bad, db_err, scram, types::Read};
use mote::rt::{self, Io};
use std::{borrow::Cow, io, path::Path};

impl Pg {
    /// Connects using postgres://user:password@host:port/db, or postgresql:// (default port 5432).
    /// A percent-escaped absolute host path names a Unix socket directory.
    /// Uses plaintext transport. Non-ASCII SCRAM passwords require the saslprep feature.
    /// The one option is `?search_path=name`, sent when the session starts.
    pub async fn connect(url: &str) -> Result<Self, Error> {
        let Target { user, pass, host, port, db, path } = target(url)?;
        let socket = if host.starts_with('/') { Io::connect_unix(&Path::new(host.as_ref()).join(format!(".s.PGSQL.{port}")))? } else { mote::client::dial(&host, port).await? };
        Self::startup(socket, &user, &pass, &db, path).await
    }

    /// Connects to PostgreSQL by the Unix-domain socket's full filesystem path.
    pub async fn connect_unix(socket: &Path, user: &str, password: &str, database: &str) -> Result<Self, Error> {
        Self::startup(Io::connect_unix(socket)?, user, password, database, None).await
    }

    pub(crate) async fn startup(sock: Io, user: &str, password: &str, database: &str, search_path: Option<&str>) -> Result<Self, Error> {
        if user.is_empty() || database.is_empty() || [user, password, database].iter().any(|s| s.contains('\0')) {
            return Err(bad("invalid PostgreSQL credentials or database name").into());
        }
        // A listener waits without a time limit, and must notice a server that vanished without a word.
        sock.keepalive();
        let mut c = Self { s: Some(sock), r: Vec::with_capacity(8192), at: 0, w: Vec::with_capacity(1024), stmts: Vec::new(), cache: true, begin: false, state: State::Busy, wait: crate::WAIT,
            #[cfg(feature = "listen")]
            notifications: None,
            #[cfg(feature = "jobs")]
            ring: false,
        };
        c.w.extend_from_slice(&[0, 0, 0, 0, 0, 3, 0, 0]);
        let fixed = [("user", user), ("database", database), ("client_encoding", "UTF8"), ("statement_timeout", "4000")];
        for (k, v) in fixed.into_iter().chain(search_path.map(|p| ("search_path", p))) {
            for s in [k, v] { c.w.extend_from_slice(s.as_bytes()); c.w.push(0); }
        }
        c.w.push(0);
        c.finish(0)?;
        c.flush().await?;
        enum Auth { Start, First(scram::Scram), Verify([u8; 32]), Verified, Ok }
        let mut auth = Auth::Start;
        loop {
            let (kind, a, b) = c.msg(false).await?;
            let mut payload = Read(&c.r[a..b]);
            match kind {
                b'R' => {
                    let method = u32::from_be_bytes(payload.take()?);
                    auth = match (method, auth) {
                        (0, Auth::Start | Auth::Verified) => { payload.end()?; Auth::Ok }
                        (10, Auth::Start) => {
                            let mut offered = false;
                            loop {
                                let mechanism = payload.cstr()?;
                                if mechanism.is_empty() { break; }
                                offered |= mechanism == "SCRAM-SHA-256";
                            }
                            payload.end()?;
                            if !offered { return Err(bad("server did not offer SCRAM-SHA-256").into()); }
                            let client = scram::Scram::new()?;
                            let m = c.begin(b'p');
                            c.w.extend_from_slice(b"SCRAM-SHA-256\0");
                            c.w.extend_from_slice(&(client.first().len() as u32).to_be_bytes());
                            c.w.extend_from_slice(client.first());
                            c.finish(m)?;
                            c.flush().await?;
                            Auth::First(client)
                        }
                        (11, Auth::First(client)) => {
                            if payload.0.len() > 4096 { return Err(bad("SCRAM challenge too large").into()); }
                            let (password, challenge) = (password.to_owned(), payload.0.to_owned());
                            let (proof, signature) = rt::blocking(move || client.respond(&password, &challenge)).await??;
                            let m = c.begin(b'p');
                            c.w.extend_from_slice(proof.as_bytes());
                            c.finish(m)?;
                            c.flush().await?;
                            Auth::Verify(signature)
                        }
                        (12, Auth::Verify(signature)) => { scram::verify(signature, payload.0)?; Auth::Verified }
                        (0 | 10..=12, _) => return Err(bad("out-of-order PostgreSQL authentication").into()),
                        _ => return Err(io::Error::new(io::ErrorKind::Unsupported, format!("PostgreSQL authentication method {method} is unsupported; use trust or SCRAM-SHA-256")).into()),
                    };
                }
                b'E' => return Err(db_err(payload.0)),
                b'Z' if matches!(auth, Auth::Ok) && payload.0 == b"I" => { c.state = State::Idle; return Ok(c); }
                b'K' | b'S' | b'N' => {}
                _ => return Err(bad("unexpected PostgreSQL startup message").into()),
            }
        }
    }
}

/// A database URL taken apart.
#[derive(Debug, PartialEq)]
pub(crate) struct Target<'a> { pub user: Cow<'a, str>, pub pass: Cow<'a, str>, pub host: Cow<'a, str>, pub port: u16, pub db: Cow<'a, str>, pub path: Option<&'a str> }
pub(crate) fn target(url: &str) -> io::Result<Target<'_>> {
    let invalid = || bad("expected postgres://user:password@host:port/database, with no option but ?search_path=name");
    let (url, path) = match url.split_once("?search_path=") {
        Some((url, path)) if !path.is_empty() && path.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b',') => (url, Some(path)),
        Some(_) => return Err(bad("search_path in a database URL must be plain schema names")),
        None => (url, None),
    };
    let after = url.strip_prefix("postgres://").or_else(|| url.strip_prefix("postgresql://"));
    let (cred, rest) = after.and_then(|u| u.split_once('@')).ok_or_else(invalid)?;
    let (user, pass) = cred.split_once(':').unwrap_or((cred, ""));
    let (authority, db) = rest.split_once('/').ok_or_else(invalid)?;
    if db.contains(['/', '?', '#']) || authority.contains(['?', '#', '@']) { return Err(invalid()); }
    let (host, port) = match authority.strip_prefix('[') {
        Some(ipv6) => {
            let (host, rest) = ipv6.split_once(']').ok_or_else(invalid)?;
            (host, if rest.is_empty() { "5432" } else { rest.strip_prefix(':').ok_or_else(invalid)? })
        }
        None => authority.split_once(':').unwrap_or((authority, "5432")),
    };
    let port = port.parse::<u16>().map_err(|_| invalid())?;
    let (user, pass, host, db) = (unescape(user)?, unescape(pass)?, unescape(host)?, unescape(db)?);
    if host.is_empty() || host.contains('\0') { return Err(invalid()); }
    Ok(Target { user, pass, host, port, db, path })
}

fn unescape(s: &str) -> io::Result<Cow<'_, str>> {
    if !s.contains('%') { return Ok(Cow::Borrowed(s)); }
    let mut out = Vec::with_capacity(s.len());
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        let hex = |b: Option<u8>| b.and_then(|b| (b as char).to_digit(16)).ok_or_else(|| bad("invalid database URL escape"));
        out.push(if b == b'%' { (hex(bytes.next())? * 16 + hex(bytes.next())?) as u8 } else { b });
    }
    String::from_utf8(out).map(Cow::Owned).map_err(|_| bad("invalid UTF-8 in database URL"))
}
