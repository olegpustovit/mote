use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const APP: &str = match option_env!("CARGO_BIN_EXE_compare-mote") {
    Some(path) => path,
    None => match option_env!("CARGO_BIN_EXE_compare-tokio") {
        Some(path) => path,
        None => panic!("build this test through either comparison app"),
    },
};

fn psql(db: &str) -> Command {
    let mut command = Command::new("podman");
    command.args([
        "exec",
        "-i",
        "-e",
        "PGPASSWORD=lab",
        "leanlab-pg",
        "psql",
        "-XqAt",
        "-v",
        "ON_ERROR_STOP=1",
        "-h",
        "127.0.0.1",
        "-p",
        "55432",
        "-U",
        "postgres",
        "-d",
        db,
    ]);
    command
}

fn sql(db: &str, statement: &str) -> String {
    let result = psql(db).args(["-c", statement]).output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

struct Database(String);

impl Drop for Database {
    fn drop(&mut self) {
        sql(
            "postgres",
            &format!("DROP DATABASE {} WITH (FORCE)", self.0),
        );
    }
}

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Response {
    status: u16,
    headers: String,
    body: Vec<u8>,
}

type Connection = BufReader<TcpStream>;

fn connect(port: u16) -> std::io::Result<Connection> {
    let stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(1)))?;
    stream.set_write_timeout(Some(Duration::from_secs(1)))?;
    stream.set_nodelay(true)?;
    Ok(BufReader::new(stream))
}

fn write(client: &mut Connection, request: &str) {
    client.get_mut().write_all(request.as_bytes()).unwrap();
}

fn head(client: &mut Connection) -> Response {
    let mut line = String::new();
    assert!(client.read_line(&mut line).unwrap() > 0);
    let status = line.split_whitespace().nth(1).unwrap().parse().unwrap();
    let mut headers = String::new();
    loop {
        line.clear();
        assert!(client.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        headers.push_str(&line.to_ascii_lowercase());
    }
    Response {
        status,
        headers,
        body: Vec::new(),
    }
}

fn response(client: &mut Connection) -> Response {
    let mut reply = head(client);
    let length = reply
        .headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .unwrap();
    reply.body.resize(length.trim().parse().unwrap(), 0);
    client.read_exact(&mut reply.body).unwrap();
    reply
}

fn get(client: &mut Connection, path: &str) -> Response {
    write(
        client,
        &format!("GET {path} HTTP/1.1\r\nHost: local\r\n\r\n"),
    );
    response(client)
}

fn post(client: &mut Connection, body: &str) -> Response {
    write(
        client,
        &format!(
            "POST /api/notes HTTP/1.1\r\nHost: local\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ),
    );
    response(client)
}

fn event(client: &mut Connection) -> String {
    let mut line = String::new();
    client.read_line(&mut line).unwrap();
    let mut bytes = vec![0; usize::from_str_radix(line.trim(), 16).unwrap()];
    client.read_exact(&mut bytes).unwrap();
    let mut end = [0; 2];
    client.read_exact(&mut end).unwrap();
    assert_eq!(&end, b"\r\n");
    String::from_utf8(bytes).unwrap()
}

fn subscribe(port: u16) -> Connection {
    let mut client = connect(port).unwrap();
    write(
        &mut client,
        "GET /api/events HTTP/1.1\r\nHost: local\r\n\r\n",
    );
    let reply = head(&mut client);
    assert_eq!(reply.status, 200);
    assert!(
        reply
            .headers
            .contains("content-type: text/event-stream\r\n")
    );
    assert!(reply.headers.contains("cache-control: no-store\r\n"));
    assert_eq!(event(&mut client), ": ready\n\n");
    client
}

fn fixture(case: &str, port_offset: u16) -> (Database, Process, u16, Connection) {
    let name = format!("lane_scoreboard_test_{}_{case}", std::process::id());
    sql("postgres", &format!("CREATE DATABASE {name}"));
    let db = Database(name);
    let default_port = if APP.ends_with("compare-mote") {
        9776
    } else {
        9778
    };
    let port = std::env::var("COMPARE_TEST_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default_port)
        + port_offset;
    let mut app = Process(
        Command::new(APP)
            .env(
                "APP_DATABASE_URL",
                format!("postgres://postgres:lab@127.0.0.1:55432/{}", db.0),
            )
            .env("APP_LISTEN", format!("127.0.0.1:{port}"))
            .env("APP_DB_MAX", "4")
            .env(
                "APP_THREADS",
                std::env::var("COMPARE_TEST_THREADS").unwrap_or_else(|_| "1".into()),
            )
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(1);
    let client = loop {
        if let Ok(client) = connect(port) {
            break client;
        }
        assert!(
            app.0.try_wait().unwrap().is_none() && Instant::now() < deadline,
            "app did not start"
        );
        std::thread::yield_now();
    };
    (db, app, port, client)
}

#[test]
fn same_http() {
    let (_db, _app, port, mut client) = fixture("http", 0);
    let reply = get(&mut client, "/healthz");
    assert_eq!(
        (reply.status, reply.body.as_slice()),
        (200, b"ok".as_slice())
    );
    let reply = get(&mut client, "/");
    assert_eq!(reply.status, 200);
    assert_eq!(
        reply.body,
        include_bytes!("../../apps/notes/dist/index.html")
    );
    assert!(reply.headers.contains("cache-control: no-cache\r\n"));
    assert_eq!(
        get(&mut client, "/assets/app.js").body,
        include_bytes!("../../apps/notes/dist/assets/app-1a2b3c4d.js")
    );

    // Three requests in one write. HEAD advertises the GET length and leaves the next response aligned.
    write(
        &mut client,
        "HEAD /healthz HTTP/1.1\r\nHost: local\r\n\r\nGET /assets/app.js HTTP/1.1\r\nHost: local\r\nAccept-Encoding: gzip, br\r\n\r\nGET /api/missing HTTP/1.1\r\nHost: local\r\n\r\n",
    );
    let reply = head(&mut client);
    assert_eq!(reply.status, 200);
    assert!(reply.headers.contains("content-length: 2\r\n"));
    let reply = response(&mut client);
    assert_eq!(reply.status, 200);
    assert_eq!(
        reply.body,
        include_bytes!("../../apps/notes/dist/assets/app-1a2b3c4d.js.br")
    );
    assert!(reply.headers.contains("content-encoding: br\r\n"));
    assert!(
        reply
            .headers
            .contains("cache-control: public, max-age=31536000, immutable\r\n")
    );
    assert!(reply.headers.contains("vary: accept-encoding\r\n"));
    assert_eq!(response(&mut client).status, 404);
    assert_eq!(get(&mut client, "/assets/app-1a2b3c4d.js").status, 200);
    assert_eq!(get(&mut client, "/api/notes").body, b"[]");
    let reply = get(&mut client, "/api/notes/absent");
    assert_eq!(reply.status, 404);
    assert_eq!(reply.body, br#"{"error":"note_not_found"}"#);
    for invalid in [
        "{",
        "[]",
        r#"["one","two"]"#,
        r#"{"title":"valid"}"#,
        r#"{"title":"a","title":"b","body":""}"#,
    ] {
        let reply = post(&mut client, invalid);
        assert_eq!(reply.status, 400);
        assert_eq!(reply.body, br#"{"error":"invalid_json"}"#);
    }
    let reply = post(&mut client, r#"{"title":" \t","body":""}"#);
    assert_eq!(reply.status, 400);
    assert_eq!(reply.body, br#"{"error":"invalid_note"}"#);
    let mut within_limit = " ".repeat((1 << 20) - 1);
    within_limit.push('{');
    let reply = post(&mut client, &within_limit);
    assert_eq!(reply.status, 400);
    assert_eq!(reply.body, br#"{"error":"invalid_json"}"#);
    let mut large = connect(port).unwrap();
    write(
        &mut large,
        "POST /api/notes HTTP/1.1\r\nHost: local\r\nContent-Length: 1048577\r\n\r\n",
    );
    assert_eq!(response(&mut large).status, 413);
    drop(large);

    let mut viewers: Vec<_> = (0..8).map(|_| subscribe(port)).collect();
    let reply = post(&mut client, r#"{"title":"one","body":"x\n✓"}"#);
    assert_eq!(reply.status, 201);
    let text = std::str::from_utf8(&reply.body).unwrap();
    let id = text
        .strip_prefix(r#"{"id":""#)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    assert_eq!(id.len(), 36);
    assert!(text.contains(r#""body":"x\n✓","createdAt":""#));
    let read = get(&mut client, &format!("/api/notes/{id}"));
    assert_eq!((read.status, read.body), (200, reply.body));
    for n in 2..=22 {
        assert_eq!(
            post(
                &mut client,
                &format!(r#"{{"title":"row-{n:02}","body":""}}"#)
            )
            .status,
            201
        );
    }
    for viewer in &mut viewers {
        for _ in 0..22 {
            assert_eq!(event(viewer), "event: notes\ndata: changed\n\n");
        }
    }
    let reply = get(&mut client, "/api/notes");
    let text = std::str::from_utf8(&reply.body).unwrap();
    let titles: Vec<_> = text
        .split(r#""title":""#)
        .skip(1)
        .map(|s| s.split('"').next().unwrap())
        .collect();
    assert_eq!(
        titles,
        (3..=22)
            .rev()
            .map(|n| format!("row-{n:02}"))
            .collect::<Vec<_>>()
    );
    let inline = get(&mut client, "/api/slow");
    let blocking = get(&mut client, "/api/slow-blocking");
    assert_eq!((inline.status, blocking.status), (200, 200));
    assert_eq!(inline.body.len(), 8);
    assert_eq!(inline.body, blocking.body);
}

#[test]
fn drains_in_flight_requests_and_events() {
    let (db, mut app, port, mut client) = fixture("drain", 1);
    let mut viewers = [subscribe(port), subscribe(port)];
    // Hold the table until a real handler is waiting on it. SIGTERM must leave that handler alive.
    let mut lock = Process(
        psql(&db.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let locker = lock.0.stdin.as_mut().unwrap();
    writeln!(
        locker,
        "BEGIN; LOCK TABLE notes IN ACCESS EXCLUSIVE MODE; SELECT 'locked';"
    )
    .unwrap();
    let mut locked = String::new();
    BufReader::new(lock.0.stdout.take().unwrap())
        .read_line(&mut locked)
        .unwrap();
    assert_eq!(locked.trim(), "locked");
    write(
        &mut client,
        "GET /api/notes HTTP/1.1\r\nHost: local\r\nConnection: close\r\n\r\n",
    );
    let deadline = Instant::now() + Duration::from_millis(650);
    loop {
        let waiting = sql(
            &db.0,
            "SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock' AND query LIKE 'SELECT id,%'",
        );
        if waiting.trim() == "1" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "list handler never waited for the lock"
        );
    }
    assert!(
        Command::new("kill")
            .args(["-TERM", &app.0.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    writeln!(locker, "COMMIT;").unwrap();
    // The psql stdout pipe was consumed above. Closing stdin also ends the client.
    drop(lock.0.stdin.take());
    assert_eq!(response(&mut client).status, 200);
    for viewer in &mut viewers {
        assert_eq!(event(viewer), "");
    }
    drop(viewers);
    assert!(app.0.wait().unwrap().success());
}
