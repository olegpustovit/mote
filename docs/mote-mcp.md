# mote-mcp

If the MCP endpoint must authorize before reading the body, enable mote-mcp's `upload` feature. In `mote::upload::serve`'s selector, use `Take::Stream` for the MCP POST route, with a ceiling at least as large as the handler limit. Route it to `server.handle_upload(r, c, max_bytes).await`. The usual bearer challenge and resource metadata are unchanged; on refusal the handler never starts collecting the body or sends 100 Continue. The upload engine may have already read a small piece alongside the head. Collected bytes are charged to the shared request memory budget. Whole-body routes can keep calling `server.handle(r, c).await`.

A stateless MCP server over Streamable HTTP, on the engine's request and reply types. It speaks protocol revision 2026-07-28, and 2025-11-25 and 2025-06-18 without sessions.

```toml
mote-mcp = { git = "https://github.com/olegpustovit/mote", tag = "v0.6.3" }
```

For a standalone command, use a separate unprotected `Server` with the same tools. Pass one bounded input line to `server.stdio_line(&line).await?`. Write the returned bytes unchanged and flush: replies end with LF, notifications return no bytes. Use `rt::blocking` for stdin and stdout; log only to stderr. Read at most your limit plus one byte and stop on overflow rather than treating a partial line as a request. The caller owns concurrency and deadlines. Stdio runs tools with no subject or progress stream, and rejects servers configured with `protect`.

## Rules

- Before `run`, arguments are held to the schema's `required`, `properties` and each property's `type`. Members that are not declared are refused unless `additionalProperties` is `true` or a schema. Lengths, ranges, formats and nested values are yours to check.
- Limit every query of a tool to `call.subject`.
- A failure the model can act on is `ToolResult::error`. Log the cause; answer with a sentence, not with a database error.
- When a client hangs up, a tool marked `Hints.read_only` can be dropped at its next wait. Do not mark a mutating tool read-only. Other tools, including started event streams, run to completion on disconnect. An error reporting progress means only that the reply cannot be sent; finish the write anyway. Process shutdown can still interrupt work.
- Check tokens in `check`, and keep the rate limit there: one place, before any tool.
- Route the endpoint with every method, and `metadata_path()` beside it. A request from a browser page whose origin you did not allow gets 403.
- Not implemented: resource templates, prompts, subscriptions, pagination and `x-mcp-header`.

<!-- section: signatures | Look up tools, schemas, requests and authentication types. -->
## Signatures

```rust
pub const VERSIONS: [&str; 3];                 // newest first

impl Server {
    // Panics on a bad declaration, so build it at startup.
    pub fn new(name: &'static str, version: &'static str, tools: &'static [Tool]) -> Server;
    pub fn instructions(self, text: &'static str) -> Server;
    pub fn resources(self, resources: &'static [Resource]) -> Server;
    pub fn skills(self, skills: &'static [Skill]) -> Server;
    pub fn allow_origin(self, origin: &str) -> Server;   // browser pages of this origin may call
    pub fn protect(self, auth: Auth) -> Server;          // require a bearer token
    pub fn metadata_path(&self) -> Option<&str>;         // route it to handle too
    pub async fn handle(&self, r: &Req<'_>, c: &mut Ctx) -> Reply;
    pub async fn stdio_line(&self, body: &[u8]) -> io::Result<Vec<u8>>;
}

pub struct Resource {
    pub uri: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub mime: &'static str,
    pub text: &'static str,
}
pub struct Skill {
    pub name: &'static str,
    pub description: &'static str,
    pub text: &'static str,                    // Markdown after the frontmatter
}

pub struct Tool {
    pub name: &'static str,                    // 1 to 128 of A-Z a-z 0-9 _ - .
    pub title: &'static str,
    pub description: &'static str,
    pub input: &'static str,                   // JSON Schema with "type":"object"
    pub output: Option<&'static str>,          // likewise; success must then be ToolResult::json
    pub hints: Hints,
    pub streams: bool,                         // answer as an event stream, for progress
    pub run: fn(Call) -> Running,              // |call| Box::pin(your_tool(call))
}
pub type Running = Pin<Box<dyn Future<Output = ToolResult>>>;
pub struct Hints { pub read_only: bool, pub destructive: bool, pub idempotent: bool, pub open_world: bool }
// Hints::READ, Hints::WRITE

pub struct Call { pub args: Args, pub subject: Option<String>, pub progress: Progress }
impl Args {
    pub fn str(&self, name: &str) -> Option<String>;
    pub fn int(&self, name: &str) -> Option<i64>;
    pub fn bool(&self, name: &str) -> Option<bool>;
    pub fn raw(&self) -> &str;                 // the whole object, for anything else
}
impl ToolResult {
    pub fn text(s: impl Into<String>) -> Self;
    pub fn json(object: Vec<u8>) -> Self;      // structuredContent, and the same as text
    pub fn error(s: impl Into<String>) -> Self; // the model reads it and can try again
}
impl Progress {
    pub async fn report(&self, done: u64, total: u64, message: &str) -> io::Result<()>; // total 0: unknown
}

pub struct Auth {
    pub resource: String,                      // the public URL of the endpoint
    pub authorization_servers: Vec<String>,    // empty for tokens you hand out yourself
    pub scopes: Vec<String>,
    pub check: fn(String) -> Checking,         // a plain function: no captures
}
pub type Checking = Pin<Box<dyn Future<Output = Check>>>;
pub enum Check {
    Allow(String),   // whose token it is; reaches the tool as Call::subject
    Invalid,         // 401
    Forbidden,       // 403
    Limited(u32),    // 429, retry after these seconds
    Unavailable,     // 503
}
pub fn same_secret(a: &str, b: &str) -> bool;  // constant time
```

<!-- section: resources | Expose static resources and SKILL.md files. -->
## Static resources and skills

- Call the builders at startup. They append declarations and panic on invalid names, URIs or media types and repeated resource URIs. An empty slice leaves discovery unchanged.
- Give each resource a non-blank name and an absolute URI with any spaces or non-ASCII bytes percent-encoded. The server matches the URI literally. Give it a MIME type such as `text/plain` or `application/json`.
- A skill name has 1–64 lowercase ASCII letters, digits or hyphens. Leading, trailing and consecutive hyphens are forbidden. Its description must have content and fit in 1,024 characters. Each skill contains one file, `SKILL.md`. Supply its Markdown body in `text` and the server writes the YAML frontmatter. Keep the resulting file within 16 MiB for compatibility with hosts that enforce the extension size limit.
- Each skill appears in `resources/list` and can be read with `resources/read` at `skill://<name>/SKILL.md`. The `skill` URI scheme is reserved for `skills()`. The `resources/templates/list` method returns an empty list. The Skills extension provides `skills/list` and `skills/get`. Both return entries with `uri`, `frontmatter` and a `resources` manifest containing one file with `uri`, `digest` and `size`. The SHA-256 digest and byte size describe the full generated `SKILL.md`. Pass the file URI as `params.uri` to read a resource or get a skill entry. An unknown URI returns `-32602`. For the 2026-07-28 revision, `resources/read` also requires the URI in the `Mcp-Name` request header.
- Lists and resource contents are prepared at startup. Cacheable replies allow five minutes of caching and use private scope on servers that require a bearer token. All resources and skills on a server are visible to every client allowed to call that server.

<!-- file: examples/mcp_catalog.rs -->
```rust
use mote_mcp::{Resource, Server, Skill};

static RESOURCES: [Resource; 1] = [Resource {
    uri: "guide:/notes",
    name: "Notes guide",
    description: "Where to keep working notes.",
    mime: "text/plain",
    text: "Keep one note per topic.\n",
}];

static SKILLS: [Skill; 1] = [Skill {
    name: "review-notes",
    description: "Review notes before sharing them.",
    text: "# Review notes\n\nCheck facts and remove private details before sharing.\n",
}];

fn server() -> Server {
    Server::new("notes", "1.0.0", &[]).resources(&RESOURCES).skills(&SKILLS)
}

#[test]
fn static_catalog() {
    let _ = server();
}
```

<!-- section: protected | Copy a server that checks bearer tokens and rate limits requests. -->
## A protected server

Two tools on a database, a bearer token from `APP_MCP_TOKEN` and 60 requests a minute. Settings: `APP_DATABASE_URL`, `APP_PUBLIC_URL`, `APP_MCP_TOKEN` (`openssl rand -hex 32`), `APP_LISTEN`. A client connects to `<APP_PUBLIC_URL>/mcp` with the header `Authorization: Bearer <token>`.

<!-- file: examples/mcp.rs -->
```rust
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
    collections::HashMap,
    process::ExitCode,
    sync::{LazyLock, Mutex, OnceLock},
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
static LIMIT: LazyLock<Mutex<Limit>> = LazyLock::new(Mutex::default);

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
        match LIMIT.lock().unwrap().allow(&subject, Instant::now()) {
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
        let at = mote::test::address();
        let token = "0123456789abcdef0123456789abcdef";
        let env = [("APP_DATABASE_URL", schema.url().to_owned()), ("APP_LISTEN", at.to_string()), ("APP_PUBLIC_URL", "https://notes.example".into()), ("APP_MCP_TOKEN", token.into())];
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
                match mote::client::dial(&at.ip().to_string(), at.port()).await {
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
        assert_eq!(LIMIT.lock().unwrap().allow("owner", later), Ok(()));
        Ok(())
    });
}
```
