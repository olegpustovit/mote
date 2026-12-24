//! A small blocking PostgreSQL client for development tasks: run SQL, and describe a statement.
use crate::Result;
use postgres_protocol::authentication::{
    md5_hash,
    sasl::{ChannelBinding, SCRAM_SHA_256, ScramSha256},
};
use std::{
    io::{Read, Write},
    net::{TcpStream, ToSocketAddrs},
    time::Duration,
};

/// Parts of `postgres://user:password@host:port/database`, read the way `mote-pg` reads them.
#[derive(Clone)]
pub struct Url {
    user: String,
    password: String,
    host: String,
    pub database: String,
}

impl Url {
    pub fn parse(url: &str) -> Result<Self> {
        let bad = || "the database URL must look like postgres://user:password@host:port/database".to_owned();
        let (cred, rest) = url.strip_prefix("postgres://").and_then(|u| u.split_once('@')).ok_or_else(bad)?;
        let (user, password) = cred.split_once(':').unwrap_or((cred, ""));
        let (host, database) = rest.split_once('/').ok_or_else(bad)?;
        if database.is_empty() || database.contains(['?', '/', '"']) {
            return Err(bad());
        }
        Ok(Self { user: user.into(), password: password.into(), host: host.into(), database: database.into() })
    }
    pub fn with_database(&self, database: &str) -> Self {
        Self { database: database.into(), ..self.clone() }
    }
}

/// An error reported by the server. `position` counts characters of the statement from 1.
#[derive(Debug)]
pub struct Error {
    pub code: String,
    pub message: String,
    pub position: Option<usize>,
}

impl From<String> for Error {
    fn from(message: String) -> Self {
        Self { code: String::new(), message, position: None }
    }
}
impl From<Error> for String {
    fn from(e: Error) -> Self {
        e.message
    }
}

pub struct Column {
    pub name: String,
    pub oid: u32,
    /// The table and column number it comes from, or zeros for an expression.
    pub table: u32,
    pub number: i16,
}

pub struct Described {
    pub params: Vec<u32>,
    pub columns: Vec<Column>,
}

pub struct Conn {
    stream: TcpStream,
}

type Outcome<T> = std::result::Result<T, Error>;

/// Parses a statement without running it: the types of its parameters and columns.
/// The one place to swap for `mote_pg::describe`.
pub fn describe(conn: &mut Conn, sql: &str) -> Outcome<Described> {
    let mut parse = vec![0];
    parse.extend_from_slice(sql.as_bytes());
    parse.extend_from_slice(&[0, 0, 0]);
    let mut request = message(b'P', &parse);
    request.extend(message(b'D', b"S\0"));
    request.extend(message(b'S', b""));
    conn.send(&request)?;
    let mut out = Described { params: Vec::new(), columns: Vec::new() };
    conn.until_ready(|kind, body| {
        let mut b = Bytes(body);
        match kind {
            b't' => out.params = (0..b.u16()).map(|_| b.u32()).collect(),
            b'T' => {
                out.columns = (0..b.u16())
                    .map(|_| {
                        let name = b.cstr();
                        let (table, number) = (b.u32(), b.u16() as i16);
                        let oid = b.u32();
                        b.take(8);
                        Column { name, oid, table, number }
                    })
                    .collect();
            }
            _ => {}
        }
    })?;
    Ok(out)
}

impl Conn {
    pub fn connect(url: &Url) -> Result<Self> {
        let host = if url.host.contains(':') { url.host.clone() } else { format!("{}:5432", url.host) };
        let fail = |e: std::io::Error| format!("cannot reach PostgreSQL at {host}: {e}");
        let address = host.to_socket_addrs().map_err(fail)?.next().ok_or_else(|| format!("unknown host {host}"))?;
        let stream = TcpStream::connect_timeout(&address, Duration::from_secs(5)).map_err(fail)?;
        stream.set_read_timeout(Some(Duration::from_secs(30))).map_err(fail)?;
        let mut conn = Self { stream };

        let mut start = vec![0, 3, 0, 0];
        for part in ["user", &url.user, "database", &url.database, "client_min_messages", "warning"] {
            start.extend_from_slice(part.as_bytes());
            start.push(0);
        }
        start.push(0);
        let mut request = (start.len() as u32 + 4).to_be_bytes().to_vec();
        request.extend(start);
        conn.send(&request)?;

        let mut scram = None;
        loop {
            let (kind, body) = conn.receive()?;
            let mut b = Bytes(&body);
            match kind {
                b'R' => match b.u32() {
                    0 => {}
                    3 => conn.send(&message(b'p', format!("{}\0", url.password).as_bytes()))?,
                    5 => {
                        let salt = b.take(4).try_into().map_err(|_| "bad authentication message")?;
                        let hash = md5_hash(url.user.as_bytes(), url.password.as_bytes(), salt);
                        conn.send(&message(b'p', format!("{hash}\0").as_bytes()))?;
                    }
                    10 => {
                        let s = ScramSha256::new(url.password.as_bytes(), ChannelBinding::unsupported());
                        let mut first = format!("{SCRAM_SHA_256}\0").into_bytes();
                        first.extend((s.message().len() as u32).to_be_bytes());
                        first.extend_from_slice(s.message());
                        conn.send(&message(b'p', &first))?;
                        scram = Some(s);
                    }
                    11 => {
                        let s = scram.as_mut().ok_or("unexpected authentication message")?;
                        s.update(b.0).map_err(|e| e.to_string())?;
                        conn.send(&message(b'p', s.message()))?;
                    }
                    12 => {
                        let s = scram.as_mut().ok_or("unexpected authentication message")?;
                        s.finish(b.0).map_err(|e| e.to_string())?;
                    }
                    _ => return Err("the server asks for an unsupported authentication method".into()),
                },
                b'E' => return Err(server_error(&body).message),
                b'Z' => return Ok(conn),
                _ => {}
            }
        }
    }

    /// Runs one or more statements and returns the rows as text.
    pub fn run(&mut self, sql: &str) -> Outcome<Vec<Vec<Option<String>>>> {
        let mut body = sql.as_bytes().to_vec();
        body.push(0);
        self.send(&message(b'Q', &body))?;
        let mut rows = Vec::new();
        self.until_ready(|kind, body| {
            if kind == b'D' {
                let mut b = Bytes(body);
                let row = (0..b.u16())
                    .map(|_| {
                        let n = b.u32() as i32;
                        (n >= 0).then(|| String::from_utf8_lossy(b.take(n as usize)).into_owned())
                    })
                    .collect();
                rows.push(row);
            }
        })?;
        Ok(rows)
    }

    fn until_ready(&mut self, mut f: impl FnMut(u8, &[u8])) -> Outcome<()> {
        let mut error = None;
        loop {
            let (kind, body) = self.receive()?;
            match kind {
                b'E' => error = Some(server_error(&body)),
                b'Z' => return error.map_or(Ok(()), Err),
                _ => f(kind, &body),
            }
        }
    }

    fn send(&mut self, bytes: &[u8]) -> Result {
        self.stream.write_all(bytes).map_err(|e| format!("PostgreSQL connection: {e}"))
    }

    fn receive(&mut self) -> Result<(u8, Vec<u8>)> {
        let lost = |e: std::io::Error| format!("PostgreSQL connection: {e}");
        let mut head = [0; 5];
        self.stream.read_exact(&mut head).map_err(lost)?;
        let length = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
        if !(4..64 << 20).contains(&length) {
            return Err("PostgreSQL sent a malformed message".into());
        }
        let mut body = vec![0; length - 4];
        self.stream.read_exact(&mut body).map_err(lost)?;
        Ok((head[0], body))
    }
}

fn message(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut m = vec![kind];
    m.extend((body.len() as u32 + 4).to_be_bytes());
    m.extend_from_slice(body);
    m
}

fn server_error(body: &[u8]) -> Error {
    let mut error = Error { code: String::new(), message: String::new(), position: None };
    let mut hint = String::new();
    let mut b = Bytes(body);
    loop {
        let field = b.take(1).first().copied().unwrap_or(0);
        if field == 0 {
            break;
        }
        let value = b.cstr();
        match field {
            b'C' => error.code = value,
            b'M' => error.message = value,
            b'P' => error.position = value.parse().ok(),
            b'D' | b'H' => hint = format!("{hint}\n  {value}"),
            _ => {}
        }
    }
    error.message.push_str(&hint);
    error
}

/// A cursor over a message body; reads past the end give zeros.
struct Bytes<'a>(&'a [u8]);
impl<'a> Bytes<'a> {
    fn take(&mut self, n: usize) -> &'a [u8] {
        let (head, rest) = self.0.split_at(n.min(self.0.len()));
        self.0 = rest;
        head
    }
    fn u16(&mut self) -> u16 {
        self.take(2).try_into().map_or(0, u16::from_be_bytes)
    }
    fn u32(&mut self) -> u32 {
        self.take(4).try_into().map_or(0, u32::from_be_bytes)
    }
    fn cstr(&mut self) -> String {
        let n = self.0.iter().position(|&c| c == 0).unwrap_or(self.0.len());
        let text = String::from_utf8_lossy(self.take(n)).into_owned();
        self.take(1);
        text
    }
}

/// Creates the database named in the URL if it is missing.
pub fn ensure_database(url: &Url) -> Result {
    let mut admin = Conn::connect(&url.with_database("postgres"))?;
    match admin.run(&format!("CREATE DATABASE \"{}\"", url.database)) {
        // Already there, or another process is creating it right now.
        Ok(_) => Ok(()),
        Err(e) if e.code == "42P04" || e.code == "23505" => Ok(()),
        Err(e) => Err(e.message),
    }
}
