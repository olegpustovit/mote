# mote-mcp

If the MCP endpoint must authorize before reading the body, enable mote-mcp's `upload` feature. In `mote::upload::serve`'s selector, use `Take::Stream` for the MCP POST route, with a ceiling at least as large as the handler limit. Route it to `server.handle_upload(r, c, max_bytes).await`. The usual bearer challenge and resource metadata are unchanged; on refusal the handler never starts collecting the body or sends 100 Continue. The upload engine may have already read a small piece alongside the head. Collected bytes are charged to the shared request memory budget. For a 12 MiB limit on MCP alone, select `Take::Stream(12 << 20)` and call `handle_upload` with 12 << 20; select `Take::Whole(1 << 20)` for ordinary routes. Whole-body routes can keep calling `server.handle(r, c).await`.

A stateless MCP server over Streamable HTTP, on the engine's request and reply types. It speaks protocol revision 2026-07-28, and 2025-11-25 and 2025-06-18 without sessions. Call `.legacy_versions()` to also negotiate 2025-03-26 and 2024-11-05 over Streamable HTTP. That opt-in lets headerless follow-up requests use 2025-03-26 semantics; no session is created.

```toml
mote-mcp = { git = "https://github.com/olegpustovit/mote", tag = "v0.7.2" }
```

For a standalone command, use a separate unprotected `Server` with the same tools. Pass one bounded input line to `server.stdio_line(&line).await?`. Write the returned bytes unchanged and flush: replies end with LF, notifications return no bytes. Use `rt::blocking` for stdin and stdout; log only to stderr. Read at most your limit plus one byte and stop on overflow rather than treating a partial line as a request. The caller owns concurrency and deadlines. Stdio runs tools with no subject or progress stream, and rejects servers configured with `protect`.

## Rules

- Before `run`, arguments are held to the input schema. Use `Server::new_nested` for nested validation. `Args::raw` exposes the arguments object as sent, including decimal and exponent spellings; nothing converts numbers to a float. Argument objects have no member-count limit beyond body and JSON depth limits; repeated keys are refused at every depth. Null params or arguments are treated like omitted fields.
- Scope every tool and resource query to the authenticated caller. `Server::handle` enforces bearer authentication when `protect` is installed. Only call `handle_authenticated` with a principal the app has already verified; the origin check and tool policy still apply.
- A failure the model can act on is `ToolResult::error`, or `ToolResult::json(…).failed()` when it has structured content. Log the cause; answer with a sentence, not with a database error.
- When a client hangs up, a tool marked `Hints.read_only` can be dropped at its next wait. Do not mark a mutating tool read-only. An app whose tools write in tasks of their own can have every call dropped with `Server::drop_calls_on_disconnect`. Other tools, including started event streams, run to completion on disconnect. An error reporting progress means only that the reply cannot be sent; finish the write anyway. Process shutdown can still interrupt work.
- Check tokens in `check`, and keep the rate limit there: one place, before any tool.
- Route the endpoint with every method, and `metadata_path()` beside it. A request from a browser page whose origin you did not allow gets 403. Use `origins` to check any present Origin with an app predicate instead of the `allow_origin` list; requests with no Origin still pass that check.
- Not implemented: subscriptions, pagination, sessions, the older standalone HTTP+SSE transport, JSON-RPC batches and `x-mcp-header`.

<!-- section: signatures | Look up tools, schemas, requests and authentication types. -->
## Signatures

```rust
pub const VERSIONS: [&str; 3];                 // newest first

pub struct Server<P: 'static = String> { /* ... */ }
impl Server<String> {
    pub fn new(name: &'static str, version: &'static str, tools: &'static [Tool]) -> Self;
}
impl<P: 'static> Server<P> {
    // Constructors panic on a bad declaration; call them at startup.
    pub fn new_typed(name: &'static str, version: &'static str, tools: &'static [Tool<P>]) -> Self;
    pub fn new_nested(name: &'static str, version: &'static str, tools: &'static [Tool<P>]) -> Self;
    pub fn new_unchecked(name: &'static str, version: &'static str, tools: &'static [Tool<P>]) -> Self;    // the tools check their arguments
    pub fn instructions(self, text: &'static str) -> Self;
    pub fn resources(self, resources: &'static [Resource]) -> Self;
    pub fn skills(self, skills: &'static [Skill]) -> Self;
    pub fn prompts(self, prompts: &'static [Prompt<P>]) -> Self;
    pub fn dynamic_resources(self, entries: &'static [ResourceInfo], templates: &'static [ResourceTemplate], read: ResourceReader<P>) -> Self;
    pub fn skill_bundles(self, bundles: &'static [SkillBundle]) -> Self;
    pub fn skills_cache(self, ttl_ms: u32, scope: CacheScope) -> Self;
    pub fn list_skills_once(self) -> Self;             // resources/list has one entry for each skill, not each file
    pub fn allow_origin(self, origin: &str) -> Self;   // browser pages of this origin may call
    pub fn origins(self, allow: fn(&str) -> bool) -> Self; // replaces the allow_origin list
    pub fn protect(self, auth: Auth<P>) -> Self;       // require a bearer token
    pub fn tool_policy(self, policy: ToolPolicy<P>) -> Self;
    pub fn drop_calls_on_disconnect(self) -> Self;     // of every tool, not only read-only ones
    pub fn unknown_tool(self, tool: &'static Tool<P>) -> Self; // answers calls to names that no tool has
    pub fn cache_time(self, ttl_ms: u32) -> Self;      // of the lists, instead of five minutes
    pub fn legacy_versions(self) -> Self;
    pub fn metadata_path(&self) -> Option<&str>;      // route it to handle too
    pub async fn handle(&self, r: &Req<'_>, c: &mut Ctx) -> Reply;
    // With the upload feature and a Take::Stream selector:
    pub async fn handle_upload(&self, r: &Req<'_>, c: &mut Ctx, limit: usize) -> Reply;
    pub async fn stdio_line(&self, body: &[u8]) -> io::Result<Vec<u8>>;
    pub async fn handle_authenticated(&self, r: &Req<'_>, c: &mut Ctx, caller: P) -> Reply;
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

pub struct SkillBundle {
    pub name: &'static str,
    pub description: &'static str,
    pub files: &'static [SkillFile],
}
pub struct SkillFile {
    pub path: &'static str,
    pub mime: &'static str,
    pub text: &'static str,                    // exact UTF-8 bytes
}
pub enum CacheScope { Private, Public }

pub struct Tool<P = String> {
    pub name: &'static str,                    // 1 to 128 of A-Z a-z 0-9 _ - .
    pub title: &'static str,                   // leave empty to omit from discovery
    pub description: &'static str,
    pub input: &'static str,                   // JSON Schema with "type":"object"
    pub output: Option<&'static str>,          // likewise; success must then be ToolResult::json
    pub hints: Hints,
    pub streams: bool,                         // answer as an event stream, for progress
    pub run: fn(Call<P>) -> Running,              // |call| Box::pin(your_tool(call))
}
pub type Running = Pin<Box<dyn Future<Output = ToolResult>>>;
pub struct Hints { pub read_only: bool, pub destructive: bool, pub idempotent: bool, pub open_world: bool }
// Hints::READ, Hints::WRITE

pub struct Call<P = String> { pub tool: &'static str, pub args: Args, pub subject: Option<P>, pub progress: Progress }
pub enum ToolRequest { List, Call }
pub enum ToolDenied { Unknown, Message(String) }
pub type ToolPolicy<P> = fn(Option<&P>, &Tool<P>, ToolRequest) -> Result<(), ToolDenied>;
impl Args {
    pub fn str(&self, name: &str) -> Option<String>;
    pub fn int(&self, name: &str) -> Option<i64>;
    pub fn bool(&self, name: &str) -> Option<bool>;
    pub fn raw(&self) -> &str;                 // the whole object, for anything else
}
pub enum Content {
    Text(String),
    Image { mime: &'static str, data: Vec<u8> }, // raw bytes, encoded once on the wire
}
impl ToolResult {
    pub fn text(s: impl Into<String>) -> Self;
    pub fn json(object: Vec<u8>) -> Self;      // structuredContent, and the same as text
    pub fn content(blocks: Vec<Content>) -> Self;
    pub fn with_image(self, mime: &'static str, base64: String) -> Self;
    pub fn error(s: impl Into<String>) -> Self; // the model reads it and can try again
}
impl Progress {
    pub async fn report(&self, done: u64, total: u64, message: &str) -> io::Result<()>; // total 0: unknown
}

pub struct Auth<P = String> {
    pub resource: String,                      // the public URL of the endpoint
    pub authorization_servers: Vec<String>,    // empty for tokens you hand out yourself
    pub scopes: Vec<String>,
    pub check: fn(String) -> Checking<P>,         // a plain function: no captures
}
pub type Checking<P = String> = Pin<Box<dyn Future<Output = Check<P>>>>;
pub enum Check<P = String> {
    Allow(P),   // whose token it is; reaches the tool as Call::subject
    Invalid,         // 401
    Forbidden,       // 403
    Limited(u32),    // 429, retry after these seconds
    Unavailable,     // 503
    Reply { status: u16, content_type: &'static str, body: Vec<u8> },
}
pub fn same_secret(a: &str, b: &str) -> bool;  // constant time
```

<!-- section: resources | Expose static resources and SKILL.md files. -->
## Static resources and skills

- Call the builders at startup. They append declarations and panic on invalid names, URIs or media types and repeated resource URIs. An empty slice leaves discovery unchanged.
- Give each resource a non-blank name and an absolute URI with any spaces or non-ASCII bytes percent-encoded. The server matches the URI literally. Give it a MIME type such as `text/plain` or `application/json`.
- A skill name has 1–64 lowercase ASCII letters, digits or hyphens. Leading, trailing and consecutive hyphens are forbidden. Its description must have content and fit in 1,024 characters. Use `skills()` for just the Markdown body of `SKILL.md`, with generated YAML frontmatter. Use `skill_bundles()` for exact file bytes, including `SKILL.md` with your own frontmatter. Declare the same name and description as in that frontmatter. File paths are relative, with slash-separated letters, digits, hyphens, dots, underscores or tildes; empty segments, . and .. are refused. Keep the whole skill within 16 MiB for hosts that enforce the extension limit.
- `skills/list` and `skills/get` include the URI of the main file, frontmatter metadata, and a manifest of every file with its URI, SHA-256 digest and byte size. Pass `skill://<name>/SKILL.md` to `skills/get`; every declared file is listed in `resources/list` and can be requested by its own URI with `resources/read`. The 2026-07-28 revision also requires that read URI in the `Mcp-Name` header. The skill URI scheme is reserved for these builders.
- Digests are computed at startup without copying the file text. By default cacheable replies allow five minutes and use private scope on servers that require a bearer token. `skills_cache` changes only the hints on `skills/list` and `skills/get`; use Public only if the skills are not private. It does not bypass authentication. All static resources and skills are visible to every client allowed to call that server. Install a dynamic resource reader to advertise URI templates, and authorize reads in that callback.

<!-- section: callers | Use typed caller data, tool policies, prompts and dynamic resources. -->
## Typed callers and dynamic catalogs

- Use `new_typed` for the same flat schema rules as `new`: enforce required members and the types of their direct properties, and reject undeclared members unless `additionalProperties` permits them. Use `new_nested` for the JSON Schema subset that checks `required`, `properties`, type unions, enums, `items`, `additionalProperties` (boolean or a schema), and local `$ref` links to the root `$defs` at every depth. Unspecified `additionalProperties` permits extra members in nested mode. Input schemas must declare `"type":"object"` at the root. Pattern, lengths, ranges, formats and unsupported keywords remain the tool's responsibility.
- Return `Check::Allow(principal)` from bearer validation. For a cookie or other app authentication path, call `handle_authenticated` instead. The app is responsible for preventing CSRF on cookie-authenticated requests. `Check::Reply` sends the app's chosen status, content type and body rather than the standard bearer challenge.
- A policy runs before call argument validation. For listing, either error omits the entry. For calling, `ToolDenied::Unknown` behaves exactly like an unknown name; `Message` produces a readable tool result. Use different policies over the same static tool table to expose a read-only endpoint. User-dependent lists use private caching; tool and prompt contents and dynamic reads are not marked cacheable.
- `with_image` appends standard padded base64 image data beside the tool's text or JSON. Supply the MIME type and data separately, without a data URL prefix.
- A `Prompt`'s `get` receives the caller and the JSON arguments object (or `{}`). It returns one user text message. In the modern revision supply `Mcp-Name` for `prompts/get`. `ResourceReader` receives the caller and the literal requested URI; it must match concrete URIs and validate expanded templates. Static resources and skills take precedence. `NotFound`, `PermissionDenied` and `Failed` from a dynamic read become JSON-RPC errors; dynamic resource text must be UTF-8. These catalogs and callbacks are optional.

<!-- file: examples/mcp_catalog.rs -->
```rust
use mote_mcp::{CacheScope, Resource, Server, SkillBundle, SkillFile};

static RESOURCES: [Resource; 1] = [Resource {
    uri: "guide:/notes",
    name: "Notes guide",
    description: "Where to keep working notes.",
    mime: "text/plain",
    text: "Keep one note per topic.\n",
}];

static FILES: [SkillFile; 2] = [
    SkillFile {
        path: "SKILL.md",
        mime: "text/markdown",
        text: "---\nname: review-notes\ndescription: Check notes before sharing.\n---\nSee roles/reviewer.md.\n",
    },
    SkillFile {
        path: "roles/reviewer.md",
        mime: "text/markdown",
        text: "Check facts and remove private details before sharing.\n",
    },
];
static SKILLS: [SkillBundle; 1] = [SkillBundle {
    name: "review-notes",
    description: "Check notes before sharing.",
    files: &FILES,
}];

fn server() -> Server {
    Server::new("notes", "1.0.0", &[])
        .resources(&RESOURCES)
        .skill_bundles(&SKILLS)
        .skills_cache(3_600_000, CacheScope::Public)
}

#[test]
fn static_catalog() {
    let _ = server();
}

#[derive(Clone, Copy)]
struct Reader { user: &'static str, may_read: bool }

static TOOLS: [mote_mcp::Tool<Reader>; 1] = [mote_mcp::Tool {
    name: "owner", title: "Owner", description: "Return the caller's name.",
    input: r#"{"type":"object","additionalProperties":false}"#,
    output: None, hints: mote_mcp::Hints::READ, streams: false,
    run: |call| Box::pin(async move {
        match call.subject {
            Some(who) => mote_mcp::ToolResult::text(who.user),
            None => mote_mcp::ToolResult::error("Sign in first"),
        }
    }),
}];
static PROMPTS: [mote_mcp::Prompt<Reader>; 1] = [mote_mcp::Prompt {
    name: "outline", description: "Make a notes outline",
    get: |who, _| Ok(format!("Outline the notes for {}.", checked(who)?.user)),
}];
static TEMPLATES: [mote_mcp::ResourceTemplate; 1] = [mote_mcp::ResourceTemplate {
    uri_template: "guide:/notes/{owner}", name: "Notes", description: "Notes for the signed-in user", mime: "text/plain",
}];

fn checked(who: Option<&Reader>) -> Result<&Reader, mote_mcp::CatalogError> {
    who.filter(|who| who.may_read).ok_or_else(|| mote_mcp::CatalogError::PermissionDenied("Ask for notes:read".into()))
}

fn read<'a>(who: Option<&'a Reader>, uri: &'a str) -> mote_mcp::Reading<'a> {
    Box::pin(async move {
        let who = checked(who)?;
        if uri.strip_prefix("guide:/notes/") != Some(who.user) { return Err(mote_mcp::CatalogError::NotFound) }
        Ok(mote_mcp::ResourceText { mime: "text/plain", text: b"Your notes go here.".to_vec() })
    })
}

fn protected_server() -> Server<Reader> {
    use mote_mcp::{Auth, Check, ToolDenied, ToolRequest};
    Server::new_nested("notes", "1.0.0", &TOOLS)
        .tool_policy(|who, _, request| {
            if checked(who).is_ok() { return Ok(()) }
            Err(match request {
                ToolRequest::List => ToolDenied::Unknown,
                ToolRequest::Call => ToolDenied::Message("Ask for notes:read".into()),
            })
        })
        .prompts(&PROMPTS).dynamic_resources(&[], &TEMPLATES, read)
        .protect(Auth {
            resource: "https://notes.example/mcp".into(), authorization_servers: vec![], scopes: vec!["notes:read".into()],
            // Look up and validate your bearer token here. This example denies every token.
            check: |_| Box::pin(async { Check::Invalid }),
        })
}

#[test]
fn typed_catalog() {
    assert!(protected_server().metadata_path().unwrap().ends_with("/mcp"));
}
```

<!-- section: images | Return ordered tool text and images. -->
## Tool images

Use `ToolResult::content` for mixed text and raw images. For instance, emit a summary and then a caption followed by the corresponding PNG for each page. The server base64-encodes each image directly into the response buffer, then releases the original bytes. For SSE, the result is still one event; it is sent in bounded HTTP chunks. Bound the number and size of images in your tool. For a tool with an output schema, return `ToolResult::json`; `with_image` can attach one already-base64-encoded image to that JSON result.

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
