//! A protected MCP server with two tools on a database: a static bearer token from the settings,
//! and a rate limit per subject.
use mote::{
    conf,
    http::{self, Body, Ctx, Reply, Req},
    json as j,
    log::{self, F},
    rt,
};
use mote_mcp::{Auth, Call, Check, Checking, Hints, Server, Tool, ToolResult, same_secret};
use mote_pg::{self as pg, Param};
use std::{
    cell::RefCell,
    collections::HashMap,
    process::ExitCode,
    sync::OnceLock,
    time::{Duration, Instant},
};

const MIGRATIONS: &[(i64, &str)] = &[(
    1,
    "CREATE TABLE notes (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, owner text NOT NULL, title text NOT NULL, body text NOT NULL)",
)];

// Required members, unknown members and basic types are refused before `run`. Lengths and ranges are not.
static TOOLS: [Tool; 2] = [
    Tool {
        name: "add_note",
        title: "Add a note",
        description: "Saves a note and returns its id.",
        input: r#"{"type":"object","properties":{"title":{"type":"string","maxLength":200},"body":{"type":"string"}},"required":["title"]}"#,
        output: Some(r#"{"type":"object","properties":{"id":{"type":"integer"}},"required":["id"]}"#),
        hints: Hints { read_only: false, destructive: false, idempotent: false, open_world: false },
        streams: false,
        run: |call| Box::pin(add_note(call)),
    },
    Tool {
        name: "search_notes",
        title: "Search notes",
        description: "The newest notes whose title contains `query`; all of them without it.",
        input: r#"{"type":"object","properties":{"query":{"type":"string"},"limit":{"type":"integer","minimum":1,"maximum":50}}}"#,
        output: Some(r#"{"type":"object","properties":{"notes":{"type":"array"}},"required":["notes"]}"#),
        hints: Hints::READ,
        streams: false,
        run: |call| Box::pin(search_notes(call)),
    },
];

async fn add_note(call: Call) -> ToolResult {
    let (title, body) = (call.args.str("title").unwrap_or_default(), call.args.str("body").unwrap_or_default());
    if title.trim().is_empty() || title.chars().count() > 200 {
        return ToolResult::error("title must have 1 to 200 characters");
    }
    // Who the token belongs to. Every query of a tool is limited to what is theirs.
    let owner = call.subject.unwrap_or_default();
    let mut id = 0;
    let added = async {
        let params = [Param::Text(&owner), Param::Text(&title), Param::Text(&body)];
        let sql = "INSERT INTO notes (owner, title, body) VALUES ($1, $2, $3) RETURNING id";
        pg::get().await?.query(sql, &params, |mut row| id = row.int8().ok().flatten().unwrap_or_default()).await
    }
    .await;
    match added {
        Ok(_) => ToolResult::json(format!(r#"{{"id":{id}}}"#).into_bytes()),
        Err(e) => failed(e),
    }
}

async fn search_notes(call: Call) -> ToolResult {
    let (owner, query) = (call.subject.unwrap_or_default(), call.args.str("query").unwrap_or_default());
    let limit = call.args.int("limit").unwrap_or(10).clamp(1, 50);
    let mut out = b"{\"notes\":[".to_vec();
    let found = async {
        let params = [Param::Text(&owner), Param::Text(&query), Param::Int8(limit)];
        let sql = "SELECT id, title, body FROM notes WHERE owner = $1 AND strpos(lower(title), lower($2)) > 0 ORDER BY id DESC LIMIT $3";
        pg::get()
            .await?
            .query(sql, &params, |mut row| {
                let (Ok(Some(id)), Ok(Some(title)), Ok(Some(body))) = (row.int8(), row.text(), row.text()) else { return };
                if out.ends_with(b"}") {
                    out.push(b',');
                }
                out.extend_from_slice(b"{\"id\":");
                j::num(&mut out, id, 1);
                out.extend_from_slice(b",\"title\":");
                j::str(&mut out, title.as_bytes());
                out.extend_from_slice(b",\"body\":");
                j::str(&mut out, body.as_bytes());
                out.push(b'}');
            })
            .await
    }
    .await;
    out.extend_from_slice(b"]}");
    match found {
        Ok(_) => ToolResult::json(out),
        Err(e) => failed(e),
    }
}

/// The model gets a plain sentence, the log gets the cause.
fn failed(e: pg::Error) -> ToolResult {
    log::event("error", "tool failed", &[("error", F::S(&e.to_string()))]);
    ToolResult::error("the database failed, try again")
}

/// At most `MAX` requests per subject in each window of `PER`. The counts live in this process: copies
/// of an app limit separately, and a restart forgets.
#[derive(Default)]
struct Limit(HashMap<String, (Instant, u32)>);
impl Limit {
    const MAX: u32 = 60;
    const PER: Duration = Duration::from_secs(60);
    /// `Err` holds the seconds until the window ends.
    fn allow(&mut self, subject: &str, now: Instant) -> Result<(), u32> {
        if self.0.len() >= 10_000 {
            self.0.retain(|_, window| now.duration_since(window.0) < Self::PER);
        }
        let window = self.0.entry(subject.to_owned()).or_insert((now, 0));
        if now.duration_since(window.0) >= Self::PER {
            *window = (now, 0);
        }
        window.1 = window.1.saturating_add(1);
        if window.1 <= Self::MAX {
            return Ok(());
        }
        Err((Self::PER - now.duration_since(window.0)).as_secs() as u32 + 1)
    }
}
thread_local!(static LIMIT: RefCell<Limit> = RefCell::default());

/// The token check is a plain function, so what it compares against is set once at startup.
static TOKEN: OnceLock<conf::Secret> = OnceLock::new();

fn check(token: String) -> Checking {
    Box::pin(async move {
        if !TOKEN.get().is_some_and(|known| same_secret(&token, known.expose())) {
            return Check::Invalid;
        }
        // One token, one subject. With tokens in a table, look the subject up by the token's SHA-256.
        let subject = "owner".to_owned();
        // Counted only for good tokens, so strangers cannot fill the map.
        match LIMIT.with_borrow_mut(|limit| limit.allow(&subject, Instant::now())) {
            Ok(()) => Check::Allow(subject),
            Err(seconds) => Check::Limited(seconds),
        }
    })
}

struct Settings {
    database: conf::Secret,
    listen: &'static str,
    /// The app's address as clients see it, for example `https://notes.example.com`.
    public: &'static str,
    token: conf::Secret,
}

fn settings(env: &mut conf::Env) -> Settings {
    let s = Settings {
        database: env.secret("DATABASE_URL"),
        listen: env.text_or("LISTEN", "127.0.0.1:8080"),
        public: env.text("PUBLIC_URL").trim_end_matches('/'),
        token: env.secret("MCP_TOKEN"),
    };
    if (1..32).contains(&s.token.expose().len()) {
        env.fail("MCP_TOKEN", "must be at least 32 characters; make one with `openssl rand -hex 32`");
    }
    s
}

static SERVER: OnceLock<Server> = OnceLock::new();

/// Call once, before the runtime starts.
fn install(s: &Settings) {
    pg::configure(s.database.expose(), 2);
    let _ = TOKEN.set(s.token);
    let auth = Auth {
        resource: format!("{}/mcp", s.public),
        authorization_servers: Vec::new(), // the OAuth issuers, when clients should get tokens themselves
        scopes: Vec::new(),
        check,
    };
    let server = Server::new("notes", env!("CARGO_PKG_VERSION"), &TOOLS).instructions("Your notes.").allow_origin(s.public).protect(auth);
    let _ = SERVER.set(server);
}

async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply {
    let mcp = SERVER.get().expect("installed before the server starts");
    match r.path {
        // The second path is the metadata that tells a client how this server is protected.
        p if p == "/mcp" || mcp.metadata_path() == Some(p) => mcp.handle(r, c).await,
        "/healthz" => Reply { status: 200, ctype: "text/plain", extra: "", body: Body::Static(b"ok") },
        _ => Reply { status: 404, ctype: "text/plain", extra: "", body: Body::Static(b"not found") },
    }
}

async fn serve(listen: &'static str) -> Result<(), pg::Error> {
    pg::migrate(&mut *pg::get().await?, MIGRATIONS).await?;
    Ok(http::serve(listen, &route).await?)
}

fn main() -> ExitCode {
    let settings = match conf::load("APP_", settings) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    install(&settings);
    let run = rt::run(async move {
        if let Err(e) = serve(settings.listen).await {
            log::event("error", "fatal", &[("error", F::S(&e.to_string()))]);
            std::process::exit(1);
        }
    });
    if run.is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

#[test]
fn example() {
    pg::test::run(async |schema| {
        let port = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        let token = "0123456789abcdef0123456789abcdef";
        let env = [("APP_DATABASE_URL", schema.url().to_owned()), ("APP_LISTEN", format!("127.0.0.1:{port}")), ("APP_PUBLIC_URL", "https://notes.example".into()), ("APP_MCP_TOKEN", token.into())];
        let settings = conf::load_from("APP_", &|name| env.iter().find(|e| e.0 == name).map(|e| e.1.clone().into()), settings).unwrap();
        install(&settings);
        rt::spawn(async move { serve(settings.listen).await.unwrap() });

        let call = async |token: &str, tool: &str, arguments: &str| {
            let body = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"{tool}","arguments":{arguments}}}}}"#);
            let request = format!(
                "POST /mcp HTTP/1.1\r\nhost: x\r\nauthorization: Bearer {token}\r\nmcp-protocol-version: 2025-11-25\r\n\
                 content-type: application/json\r\naccept: application/json, text/event-stream\r\n\
                 content-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let io = loop {
                match mote::client::dial("127.0.0.1", port).await {
                    // The server task has not started listening yet.
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => rt::sleep(Duration::from_millis(1)).await,
                    io => break io.unwrap(),
                }
            };
            let mut response = mote::client::send(io, request.as_bytes()).await.unwrap();
            let mut answer = Vec::new();
            while let Some(piece) = response.next().await.unwrap() {
                answer.extend_from_slice(piece);
            }
            (response.status, String::from_utf8(answer).unwrap())
        };

        assert_eq!(call("wrong", "search_notes", "{}").await.0, 401);
        let (status, added) = call(token, "add_note", r#"{"title":"Tea","body":"green"}"#).await;
        assert!(status == 200 && added.contains(r#""structuredContent":{"id":1}"#), "{added}");
        let (_, found) = call(token, "search_notes", r#"{"query":"te"}"#).await;
        assert!(found.contains(r#""structuredContent":{"notes":[{"id":1,"title":"Tea","body":"green"}]}"#), "{found}");
        let (_, refused) = call(token, "add_note", r#"{"titel":"Tea"}"#).await;
        assert!(refused.contains("missing argument") && refused.contains("unknown argument") && refused.contains(r#""isError":true"#), "{refused}");

        // Three requests were counted so far.
        for _ in 3..Limit::MAX {
            assert_eq!(call(token, "search_notes", "{}").await.0, 200);
        }
        assert_eq!(call(token, "search_notes", "{}").await.0, 429);
        let later = Instant::now() + Limit::PER;
        assert_eq!(LIMIT.with_borrow_mut(|limit| limit.allow("owner", later)), Ok(()));
        Ok(())
    });
}
