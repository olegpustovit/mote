//! A stateless MCP server over Streamable HTTP or newline-delimited stdio.
//!
//! It speaks revision 2026-07-28 and the handshake revisions 2025-11-25 and 2025-06-18.
//! Use [Server::legacy_versions] for older handshake clients. There are no sessions or batches.
//! Tools and catalogs are static; callbacks can receive app-defined authenticated caller data.
//!
//! [Server::new] and [Server::new_typed] check flat argument schemas. [Server::new_nested] also
//! checks nested objects, arrays, local $defs references, types and enums. Unsupported keywords
//! such as pattern and numeric ranges are the tool's responsibility. [Args::raw] keeps the exact
//! numeric spelling.
//!
//! Servers can expose static resources, Agent Skills, prompts and asynchronously read resources.
//! Not implemented: subscriptions, pagination or x-mcp-header. Rate limiting is the app's:
//! its token check can answer [Check::Limited].
mod args;
mod auth;
mod json;
mod nested;
mod resources;
mod result;

pub use auth::{Auth, Check, Checking, same_secret};
pub use resources::{CacheScope, CatalogError, Prompt, Reading, Resource, ResourceInfo, ResourceReader, ResourceTemplate, ResourceText, Skill, SkillBundle, SkillFile};
pub use result::{Content, ToolResult};
use auth::Guard;
use mote::{http::{Body, Ctx, Out, Reply, Req}, json::{self as j, Val}, log};
use std::{cell::Cell, future::Future, io, pin::Pin, rc::Rc};

/// Newest first. The first is stateless; the others open with `initialize`.
pub const VERSIONS: [&str; 3] = ["2026-07-28", "2025-11-25", "2025-06-18"];
const ALL_VERSIONS: [&str; 5] = [VERSIONS[0], VERSIONS[1], VERSIONS[2], "2025-03-26", "2024-11-05"];
const MODERN: &str = VERSIONS[0];

pub struct Tool<P = String> {
    /// 1 to 128 of `A-Z a-z 0-9 _ - .`
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    /// A JSON Schema object with `"type":"object"`.
    pub input: &'static str,
    /// Likewise. A tool that has one answers success with `ToolResult::json`.
    pub output: Option<&'static str>,
    pub hints: Hints,
    /// Answer as an event stream, so that `Progress` reaches the client while the tool runs.
    pub streams: bool,
    pub run: fn(Call<P>) -> Running,
}
pub type Running = Pin<Box<dyn Future<Output = ToolResult>>>;

/// The tool annotations. Clients treat them as hints, never as permission.
/// The server uses `read_only` to decide whether disconnect can cancel the tool.
#[derive(Clone, Copy)]
pub struct Hints { pub read_only: bool, pub destructive: bool, pub idempotent: bool, pub open_world: bool }
impl Hints {
    /// Reads the app's own data.
    pub const READ: Hints = Hints { read_only: true, destructive: false, idempotent: true, open_world: false };
    /// What the specification assumes when nothing is said: may destroy, may reach outside.
    pub const WRITE: Hints = Hints { read_only: false, destructive: true, idempotent: false, open_world: true };
}

pub struct Call<P = String> {
    pub tool: &'static str,
    pub args: Args,
    /// The authenticated caller, or None on a public endpoint.
    pub subject: Option<P>,
    pub progress: Progress,
}
/// The `arguments` object of a call. A missing member and one of another type both read as None.
pub struct Args(String);
impl Args {
    /// The original JSON object, including unmodified numeric lexemes.
    pub fn raw(&self) -> &str { &self.0 }
    pub fn str(&self, name: &str) -> Option<String> { match self.get(name)? { Val::Str(s) => Some(s.into_owned()), _ => None } }
    pub fn int(&self, name: &str) -> Option<i64> { match self.get(name)? { Val::Num(n) => n.parse().ok(), _ => None } }
    pub fn bool(&self, name: &str) -> Option<bool> { match self.get(name)? { Val::Bool(b) => Some(b), _ => None } }

    fn get(&self, name: &str) -> Option<Val<'_>> {
        let mut found = None;
        j::object(self.0.as_bytes(), |k, v| {
            if k != name { return true }
            found = Some(v);
            false
        });
        found
    }
}

/// Why the server is consulting the tool policy.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ToolRequest { List, Call }

/// How to refuse a known tool. Either refusal hides it from lists when returned for List.
pub enum ToolDenied {
    Unknown,
    Message(String),
}

pub type ToolPolicy<P> = fn(Option<&P>, &Tool<P>, ToolRequest) -> Result<(), ToolDenied>;

enum Wire { Http(Out), #[cfg(test)] Memory(std::cell::RefCell<Vec<u8>>, Cell<bool>) }
impl Wire {
    fn closed(&self) -> bool { match self { Wire::Http(o) => o.closed(), #[cfg(test)] Wire::Memory(_, gone) => gone.get() } }
    async fn send(&self, d: &[u8]) -> io::Result<()> { match self { Wire::Http(o) => o.send(d).await, #[cfg(test)] Wire::Memory(b, _) => { b.borrow_mut().extend_from_slice(d); Ok(()) } } }
}

struct Sink { wire: Wire, token: Option<String>, last: Cell<Option<u64>>, busy: Cell<bool> }
/// How a running tool reports how far it is, and learns that nobody is waiting any more.
#[derive(Clone, Default)]
pub struct Progress(Option<Rc<Sink>>);
impl Progress {
    /// Sends `done` of `total` (0 when unknown) if the client asked for progress. Values that do not
    /// increase are dropped. An error means progress cannot be sent; it is not a reason to interrupt a write.
    pub async fn report(&self, done: u64, total: u64, message: &str) -> io::Result<()> {
        let Some(s) = &self.0 else { return Ok(()) };
        if s.wire.closed() { return Err(io::ErrorKind::ConnectionAborted.into()) }
        let Some(token) = &s.token else { return Ok(()) };
        if s.busy.get() || s.last.get().is_some_and(|l| done <= l) { return Ok(()) }
        s.last.set(Some(done));
        let mut m = format!("event: message\ndata: {{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{{\"progressToken\":{token},\"progress\":{done}").into_bytes();
        if total > 0 { m.extend_from_slice(b",\"total\":"); j::num(&mut m, total as i64, 1) }
        if !message.is_empty() { m.extend_from_slice(b",\"message\":"); j::str(&mut m, message.as_bytes()) }
        m.extend_from_slice(b"}}\n\n");
        // Two reports at once would interleave on the socket, so the second is dropped.
        s.busy.set(true);
        let r = s.wire.send(&m).await;
        s.busy.set(false);
        r
    }
}

#[derive(Clone, Copy)]
struct Info { name: &'static str, version: &'static str }
impl Info {
    fn write(self, o: &mut Vec<u8>) {
        o.extend_from_slice(b"{\"name\":"); j::str(o, self.name.as_bytes());
        o.extend_from_slice(b",\"version\":"); j::str(o, self.version.as_bytes());
        o.push(b'}');
    }
    /// Starts a success response; the caller writes the members and `}}`.
    fn open(self, o: &mut Vec<u8>, id: &str, modern: bool) {
        o.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":"); o.extend_from_slice(id.as_bytes());
        o.extend_from_slice(b",\"result\":{");
        if modern {
            o.extend_from_slice(b"\"resultType\":\"complete\",\"_meta\":{\"io.modelcontextprotocol/serverInfo\":");
            self.write(o);
            o.extend_from_slice(b"},");
        }
    }
    fn result<P>(self, o: &mut Vec<u8>, id: &str, modern: bool, tool: &Tool<P>, mut r: ToolResult) {
        if !r.valid(tool.output.is_some()) {
            log::event("error", "tool output does not fit its declaration", &[("tool", log::F::S(tool.name))]);
            r = ToolResult::error("the tool produced invalid output");
        }
        self.open(o, id, modern);
        r.write(o);
    }
}

/// A validated tool call, detached from the request it came from.
struct Job<P: 'static = String> { info: Info, tool: &'static Tool<P>, id: String, modern: bool, args: Args, subject: Option<P>, token: Option<String>, /** Dropped when the client leaves. */ droppable: bool }
impl<P: 'static> Job<P> {
    async fn plain(self, c: &mut Ctx) {
        let Self { info, tool, id, modern, args, subject, droppable, .. } = self;
        let call = async { (tool.run)(Call { tool: tool.name, args, subject, progress: Progress::default() }).await };
        let result = if droppable { c.while_connected(call).await } else { Some(call.await) };
        if let Some(result) = result { info.result(&mut c.out, &id, modern, tool, result); }
    }
    async fn run(self, sink: Rc<Sink>) -> io::Result<()> {
        let r = (self.tool.run)(Call { tool: self.tool.name, args: self.args, subject: self.subject, progress: Progress(Some(sink.clone())) }).await;
        sink.busy.set(true);
        if sink.wire.closed() { return Err(io::ErrorKind::ConnectionAborted.into()) }
        let mut m = b"event: message\ndata: ".to_vec();
        let from = m.len();
        let structured = r.structured();
        self.info.result(&mut m, &self.id, self.modern, self.tool, r);
        if structured { single_line(&mut m[from..]); }
        m.extend_from_slice(b"\n\n");
        // Out::send frames and copies each slice; don't create another image-sized buffer.
        for chunk in m.chunks(64 << 10) { sink.wire.send(chunk).await?; }
        Ok(())
    }
    fn sink(&self, wire: Wire) -> Rc<Sink> { Rc::new(Sink { wire, token: self.token.clone(), last: Cell::new(None), busy: Cell::new(false) }) }
}

// In valid JSON a raw line break is just whitespace, but it would split an event or stdio reply.
fn single_line(msg: &mut [u8]) {
    for b in msg { if matches!(b, b'\r' | b'\n') { *b = b' ' } }
}

// A stdio message has no HTTP headers.
type Headers<'a, 'h> = &'h dyn Fn(&str) -> Option<&'a str>;
struct Request<'a, 'h> { method: &'a str, path: &'a str, body: &'a [u8], header: Headers<'a, 'h> }
struct Answer<P: 'static = String> { status: u16, header: Option<(&'static str, String)>, job: Option<Job<P>>, content_type: &'static str }
fn status<P>(status: u16) -> Answer<P> { Answer { status, header: None, job: None, content_type: "application/json" } }
fn with<P>(code: u16, name: &'static str, value: impl Into<String>) -> Answer<P> { Answer { header: Some((name, value.into())), ..status(code) } }

/// A JSON-RPC error. `id` is left out when the request could not be read that far.
fn fault<P>(o: &mut Vec<u8>, code: u16, id: Option<&str>, error: i64, message: &str, data: Option<&[u8]>) -> Answer<P> {
    o.clear();
    o.extend_from_slice(b"{\"jsonrpc\":\"2.0\"");
    if let Some(id) = id { o.extend_from_slice(b",\"id\":"); o.extend_from_slice(id.as_bytes()) }
    o.extend_from_slice(if error < 0 { b",\"error\":{\"code\":-" } else { b",\"error\":{\"code\":" });
    j::num(o, error.abs(), 1);
    o.extend_from_slice(b",\"message\":"); j::str(o, message.as_bytes());
    if let Some(d) = data { o.extend_from_slice(b",\"data\":"); o.extend_from_slice(d) }
    o.extend_from_slice(b"}}");
    status(code)
}

fn method_not_found<P>(o: &mut Vec<u8>, id: &str, modern: bool) -> Answer<P> {
    fault(o, if modern { 404 } else { 200 }, Some(id), -32601, "method not found", None)
}

fn versions(o: &mut Vec<u8>, supported: &[&str]) {
    for (i, v) in supported.iter().enumerate() { o.push(if i == 0 { b'[' } else { b',' }); j::str(o, v.as_bytes()) }
    o.push(b']');
}

fn cache(o: &mut Vec<u8>, ttl_ms: u32, protected: bool) {
    o.extend_from_slice(b",\"ttlMs\":"); j::num(o, ttl_ms.into(), 1);
    o.extend_from_slice(if protected { b",\"cacheScope\":\"private\"" } else { b",\"cacheScope\":\"public\"" });
}

/// `Mcp-Name` may arrive as `=?base64?...?=` when the name is not plain ASCII.
fn header_value(v: &str) -> Option<std::borrow::Cow<'_, str>> {
    let Some(b) = v.strip_prefix("=?base64?").and_then(|r| r.strip_suffix("?=")) else { return Some(v.into()) };
    let digits = b.trim_end_matches('=');
    if !b.len().is_multiple_of(4) || b.len() - digits.len() > 2 { return None }
    let (mut out, mut acc, mut bits) = (Vec::new(), 0u32, 0);
    for c in digits.bytes() {
        let v = match c { b'A'..=b'Z' => c - b'A', b'a'..=b'z' => c - b'a' + 26, b'0'..=b'9' => c - b'0' + 52, b'+' => 62, b'/' => 63, _ => return None };
        acc = (acc << 6 | u32::from(v)) & 0xfff;
        bits += 6;
        if bits >= 8 { bits -= 8; out.push((acc >> bits) as u8) }
    }
    if acc & ((1 << bits) - 1) != 0 { return None }
    String::from_utf8(out).ok().map(Into::into)
}

pub struct Server<P: 'static = String> { info: Info, instructions: &'static str, tools: &'static [Tool<P>], validation: Box<dyn Validate + Send + Sync>, origins: Vec<String>, origin_policy: Option<fn(&str) -> bool>, auth: Option<Guard<P>>, catalog: Option<Box<resources::Catalog<P>>>, policy: Option<ToolPolicy<P>>, old_handshake: bool, detached: bool, unknown: Option<&'static Tool<P>>, ttl_ms: u32 }

trait Validate {
    fn check(&self, index: usize, args: &str, fields: &json::Object<'_>) -> Result<(), String>;
}

impl Validate for Box<[args::Shape]> {
    fn check(&self, index: usize, _: &str, fields: &json::Object<'_>) -> Result<(), String> { self[index].check(fields) }
}

impl Validate for Box<[nested::Schema]> {
    fn check(&self, index: usize, args: &str, _: &json::Object<'_>) -> Result<(), String> { self[index].check(args) }
}

impl Validate for () {
    fn check(&self, _: usize, _: &str, _: &json::Object<'_>) -> Result<(), String> { Ok(()) }
}

impl Server<String> {
    /// Builds a server with string subjects. Panics on a bad tool declaration.
    pub fn new(name: &'static str, version: &'static str, tools: &'static [Tool]) -> Self { Self::new_typed(name, version, tools) }
}

impl<P: 'static> Server<P> {
    /// Builds a server with app-defined subjects. Panics on a bad tool declaration.
    pub fn new_typed(name: &'static str, version: &'static str, tools: &'static [Tool<P>]) -> Self {
        Self::new_with(name, version, tools, |tools| {
            let flat: Box<[_]> = tools.iter().map(|t| args::Shape::read(t.input).unwrap_or_else(|| panic!("mcp: the input schema of {} has properties, types or required members that cannot be enforced", t.name))).collect();
            Box::new(flat)
        })
    }

    /// Like new, but enforces nested schemas, including local references, and leaves undeclared
    /// members open by default as in JSON Schema. Use explicit additionalProperties: false to close them.
    pub fn new_nested(name: &'static str, version: &'static str, tools: &'static [Tool<P>]) -> Self {
        Self::new_with(name, version, tools, |tools| {
            let schemas: Box<[_]> = tools.iter().map(|t| nested::Schema::read(t.input).unwrap_or_else(|| panic!("mcp: the nested input schema of {} cannot be enforced", t.name))).collect();
            Box::new(schemas)
        })
    }

    /// Like new_typed, but leaves every argument check to the tool, which then words the errors itself. What it gets is
    /// still an object without repeated names.
    pub fn new_unchecked(name: &'static str, version: &'static str, tools: &'static [Tool<P>]) -> Self {
        Self::new_with(name, version, tools, |_| Box::new(()))
    }

    fn new_with(name: &'static str, version: &'static str, tools: &'static [Tool<P>], validation: fn(&[Tool<P>]) -> Box<dyn Validate + Send + Sync>) -> Self {
        for (i, t) in tools.iter().enumerate() {
            assert!((1..=128).contains(&t.name.len()) && t.name.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b)), "mcp: bad tool name {:?}", t.name);
            assert!(tools[..i].iter().all(|o| o.name != t.name), "mcp: two tools named {}", t.name);
            for s in std::iter::once(t.input).chain(t.output) {
                let object = json::valid(s.as_bytes()) && json::object(s).is_some_and(|o| o.str("type") == Some("object"));
                assert!(object && !s.contains("x-mcp-header"), "mcp: a schema of {} is not a supported JSON object schema", t.name);
            }
        }
        Server { info: Info { name, version }, instructions: "", tools, validation: validation(tools), origins: Vec::new(), origin_policy: None, auth: None, catalog: None, policy: None, old_handshake: false, detached: false, unknown: None, ttl_ms: 300_000 }
    }
    pub fn instructions(mut self, text: &'static str) -> Self { self.instructions = text; self }
    /// Adds static text resources. Panics on an invalid declaration or a repeated URI.
    pub fn resources(mut self, resources: &'static [Resource]) -> Self {
        if !resources.is_empty() { self.catalog.get_or_insert_with(Default::default).add_resources(resources) }
        self
    }
    /// Adds a static catalog of prompts whose text can depend on the caller.
    pub fn prompts(mut self, prompts: &'static [Prompt<P>]) -> Self {
        if !prompts.is_empty() { self.catalog.get_or_insert_with(Default::default).add_prompts(prompts) }
        self
    }
    /// Installs one reader and publishes its static resource and URI template descriptions.
    pub fn dynamic_resources(mut self, entries: &'static [ResourceInfo], templates: &'static [ResourceTemplate], read: ResourceReader<P>) -> Self {
        self.catalog.get_or_insert_with(Default::default).add_dynamic(entries, templates, read);
        self
    }
    /// Adds skills, also available as resources at `skill://<name>/SKILL.md`. Panics on a bad declaration.
    pub fn skills(mut self, skills: &'static [Skill]) -> Self {
        if !skills.is_empty() { self.catalog.get_or_insert_with(Default::default).add_skills(skills) }
        self
    }
    /// Adds skills whose files, including SKILL.md, are served verbatim. Panics on bad declarations.
    pub fn skill_bundles(mut self, bundles: &'static [SkillBundle]) -> Self {
        if !bundles.is_empty() { self.catalog.get_or_insert_with(Default::default).add_bundles(bundles) }
        self
    }
    /// Sets cache hints for skills/list and skills/get. Use Public only for non-private skills.
    pub fn skills_cache(mut self, ttl_ms: u32, scope: CacheScope) -> Self {
        self.catalog.get_or_insert_with(Default::default).skills_cache = Some((ttl_ms, scope));
        self
    }
    /// Lets pages of this origin (`https://app.example.com`) call. Every other `Origin` is refused, which is
    /// what stops DNS rebinding; clients that are not browsers send none.
    pub fn allow_origin(mut self, origin: &str) -> Self { self.origins.push(origin.trim_end_matches('/').to_owned()); self }
    /// Checks present Origin headers with this predicate instead of the allow_origin list.
    /// Requests without an Origin header are still accepted.
    pub fn origins(mut self, allow: fn(&str) -> bool) -> Self { self.origin_policy = Some(allow); self }
    /// Requires a bearer token on every request and publishes the metadata at `metadata_path`.
    pub fn protect(mut self, auth: Auth<P>) -> Self { self.auth = Some(Guard::new(auth, self.info.name)); self }
    /// Installs a policy for listing and calling tools. A missing policy allows every tool.
    pub fn tool_policy(mut self, policy: ToolPolicy<P>) -> Self { self.policy = Some(policy); self }
    /// Drops the call of any tool when its client leaves, not only of read-only ones. For an app whose tools do their
    /// writing in tasks of their own, and learn from the drop that nobody waits for the answer.
    pub fn drop_calls_on_disconnect(mut self) -> Self { self.detached = true; self }
    /// Answers a call to a name that no tool has, or that the policy calls unknown, for an app that records those or words
    /// its own advice. It is not listed, sees no policy and gets its arguments unchecked. Without it such a call is a protocol error.
    pub fn unknown_tool(mut self, tool: &'static Tool<P>) -> Self { self.unknown = Some(tool); self }
    /// How long clients may keep the lists and descriptions of this server, instead of five minutes. Skills have `skills_cache`.
    pub fn cache_time(mut self, ttl_ms: u32) -> Self { self.ttl_ms = ttl_ms; self }
    /// Lists one resource for each skill, named after it, instead of one for each of its files. All stay readable, and
    /// the skill's manifest names them.
    pub fn list_skills_once(mut self) -> Self { self.catalog.get_or_insert_with(Default::default).skills_once = true; self }
    /// Also negotiates 2025-03-26 and 2024-11-05. A missing handshake header assumes 2025-03-26.
    pub fn legacy_versions(mut self) -> Self { self.old_handshake = true; self }
    /// Where the app must route `GET` to `handle` as well, on a protected server.
    pub fn metadata_path(&self) -> Option<&str> { self.auth.as_ref().map(|g| g.path.as_str()) }

    /// Dispatch one bounded stdio line. Returns a newline-terminated reply, or nothing for
    /// a notification. No bearer identity or progress stream; protected servers refuse this.
    pub async fn stdio_line(&self, body: &[u8]) -> io::Result<Vec<u8>> {
        if self.auth.is_some() { return Err(io::ErrorKind::PermissionDenied.into()) }
        let mut out = Vec::new();
        let answer = match self.dispatch(None, body, &mut out, &mut None) {
            resources::Response::Ready(a) => a,
            resources::Response::Read(read) => read.await,
        };
        let flatten = if let Some(Job { info, tool, id, modern, args, subject, .. }) = answer.job {
            let result = (tool.run)(Call { tool: tool.name, args, subject, progress: Progress::default() }).await;
            let structured = result.structured();
            info.result(&mut out, &id, modern, tool, result);
            structured
        } else { true }; // Discovery can include formatted tool schemas.
        if !out.is_empty() {
            if flatten { single_line(&mut out); }
            out.push(b'\n');
        }
        Ok(out)
    }

    /// Serves the MCP endpoint (every method) and the metadata document.
    pub async fn handle(&self, r: &Req<'_>, c: &mut Ctx) -> Reply {
        self.handle_whole(r, c, None).await
    }

    /// Serves a caller the app has already authenticated. This bypasses the bearer check, not the
    /// origin check, method checks or tool policy. Authenticate the caller before invoking it.
    pub async fn handle_authenticated(&self, r: &Req<'_>, c: &mut Ctx, caller: P) -> Reply {
        self.handle_whole(r, c, Some(caller)).await
    }

    #[inline(always)]
    async fn handle_whole(&self, r: &Req<'_>, c: &mut Ctx, caller: Option<P>) -> Reply {
        let header = |name: &str| r.header(name);
        let a = self.answer(Request { method: r.method, path: r.path, body: r.body, header: &header }, &mut c.out, caller,
            #[cfg(feature = "upload")] None).await;
        Self::reply(c, a).await
    }

    #[cfg(feature = "upload")]
    /// With a route using Take::Stream, authorizes before collecting up to the given body limit.
    /// The upload is charged to mote's shared request memory budget. Whole routes keep using handle.
    pub async fn handle_upload(&self, r: &Req<'_>, c: &mut Ctx, limit: usize) -> Reply {
        let header = |name: &str| r.header(name);
        let a = self.answer(Request { method: r.method, path: r.path, body: r.body, header: &header },
            &mut c.out, None, Some((&mut c.upload, limit))).await;
        Self::reply(c, a).await
    }

    async fn reply(c: &mut Ctx, a: Answer<P>) -> Reply {
        if let Some((name, value)) = &a.header { c.header(name, value) }
        if let Some(job) = a.job {
            if job.tool.streams {
                let out = if job.droppable { c.stream() } else { c.stream_to_completion() };
                let sink = job.sink(Wire::Http(out));
                return Reply { status: a.status, ctype: "text/event-stream", extra: "x-accel-buffering: no\r\n", body: Body::Stream(Box::pin(job.run(sink))) };
            }
            job.plain(c).await;
        }
        Reply { status: a.status, ctype: a.content_type, extra: "", body: Body::Out }
    }

    async fn answer(&self, q: Request<'_, '_>, o: &mut Vec<u8>, mut subject: Option<P>,
        #[cfg(feature = "upload")] upload: Option<(&mut mote::upload::Upload, usize)>) -> Answer<P> {
        if let Some(g) = &self.auth && q.path == g.path {
            if !matches!(q.method, "GET" | "HEAD") { return with(405, "allow", "GET") }
            o.extend_from_slice(&g.metadata);
            return status(200);
        }
        let h = q.header;
        if let Some(origin) = h("origin") && !self.origin_policy.map_or_else(|| self.origins.iter().any(|a| a == origin), |allow| allow(origin)) { return fault(o, 403, None, -32600, "origin not allowed", None) }
        if q.method != "POST" { return with(405, "allow", "POST") }
        if let Some(g) = &self.auth && subject.is_none() {
            let (code, error) = match auth::bearer(h("authorization")) {
                Err(sent) => (401, sent.then_some("invalid_token")),
                Ok(token) => match (g.check)(token.to_owned()).await {
                    Check::Allow(who) => { subject = Some(who); (200, None) }
                    Check::Invalid => (401, Some("invalid_token")),
                    Check::Forbidden => (403, Some("insufficient_scope")),
                    Check::Limited(seconds) => return Answer { header: Some(("retry-after", seconds.to_string())), ..fault(o, 429, None, -32600, "too many requests", None) },
                    Check::Unavailable => return fault(o, 503, None, -32603, "token check unavailable", None),
                    Check::Reply { status: code, content_type, body } => {
                        o.clear(); o.extend_from_slice(&body);
                        return Answer { content_type, ..status(code) };
                    }
                },
            };
            if code != 200 {
                let challenge = match error { Some(e) => format!("{}, error=\"{e}\"", g.challenge), None => g.challenge.clone() };
                return with(code, "www-authenticate", challenge);
            }
        }
        if !h("content-type").is_some_and(|t| t.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("application/json")) { return fault(o, 415, None, -32600, "content-type must be application/json", None) }
        #[cfg(feature = "upload")]
        let collected;
        #[cfg(feature = "upload")]
        let wire_body = if let Some((upload, limit)) = upload {
            collected = match upload.collect(limit).await {
                Ok(body) => body,
                Err(e) => return fault(o, mote::upload::status(&e), None, -32600, "cannot read request body", None),
            };
            &*collected
        } else { q.body };
        #[cfg(not(feature = "upload"))]
        let wire_body = q.body;
        let dispatch = self.dispatch(Some(h), wire_body, o, &mut subject);
        match dispatch {
            resources::Response::Ready(a) => a,
            resources::Response::Read(read) => read.await,
        }
    }

    #[inline(never)]
    fn dispatch<'a, 'r>(&self, header: Option<Headers<'r, '_>>, wire_body: &[u8], o: &'a mut Vec<u8>, subject: &'a mut Option<P>) -> resources::Response<'a, P> {
        let body = match std::str::from_utf8(wire_body) { Ok(b) if json::valid(wire_body) => b, _ => return resources::Response::Ready(fault(o, 400, None, -32700, "parse error", None)) };
        let invalid = |o: &mut Vec<u8>| fault(o, 400, None, -32600, "invalid request", None);
        let Some(msg) = json::object(body) else { return resources::Response::Ready(invalid(o)) };
        let (Some("2.0"), Some(method)) = (msg.str("jsonrpc"), msg.str("method")) else { return resources::Response::Ready(invalid(o)) };
        // A notification (initialized, cancelled) needs nothing from a server without state.
        if msg.get("id").is_none() { return resources::Response::Ready(status(202)) }
        let Some(id) = msg.scalar("id") else { return resources::Response::Ready(invalid(o)) };
        if let Some(h) = header {
            let accept = h("accept").unwrap_or("");
            if !accept.contains("*/*") && !(accept.contains("application/json") && accept.contains("text/event-stream")) { return resources::Response::Ready(fault(o, 406, Some(&id), -32600, "accept must list application/json and text/event-stream", None)) }
        }
        let params = match msg.get("params") { None | Some(Val::Null) => Some("{}"), Some(_) => msg.nested("params") };
        let Some(params) = params.and_then(json::object) else { return resources::Response::Ready(invalid(o)) };
        let meta = match params.get("_meta") { None => None, Some(_) => match params.nested("_meta").and_then(json::object) { Some(m) => Some(m), None => return resources::Response::Ready(invalid(o)) } };

        let body_version = meta.as_ref().and_then(|m| m.str("io.modelcontextprotocol/protocolVersion"));
        let header_version = header.and_then(|h| h("mcp-protocol-version"));
        let supported = if self.old_handshake { &ALL_VERSIONS[..] } else { &VERSIONS[..] };
        let modern = body_version.is_some() || header_version.is_some_and(|v| v >= MODERN);
        if modern {
            let (Some(meta), Some(version)) = (&meta, body_version) else { return resources::Response::Ready(fault(o, 400, Some(&id), -32602, "_meta lacks io.modelcontextprotocol/protocolVersion", None)) };
            if header.is_some() && header_version != Some(version) { return resources::Response::Ready(fault(o, 400, Some(&id), -32020, "MCP-Protocol-Version header does not match the body", None)) }
            if version != MODERN {
                let mut d = b"{\"supported\":".to_vec(); versions(&mut d, supported);
                d.extend_from_slice(b",\"requested\":"); j::str(&mut d, version.as_bytes()); d.push(b'}');
                return resources::Response::Ready(fault(o, 400, Some(&id), -32022, "Unsupported protocol version", Some(&d)));
            }
            if meta.nested("io.modelcontextprotocol/clientCapabilities").is_none() { return resources::Response::Ready(fault(o, 400, Some(&id), -32602, "_meta lacks io.modelcontextprotocol/clientCapabilities", None)) }
            if let Some(h) = header && h("mcp-method") != Some(method) { return resources::Response::Ready(fault(o, 400, Some(&id), -32020, "Mcp-Method header does not match the body", None)) }
            if let Some(h) = header && method == "tools/call" && !matches!((h("mcp-name").and_then(header_value), params.str("name")), (Some(a), Some(b)) if a == b) {
                return resources::Response::Ready(fault(o, 400, Some(&id), -32020, "Mcp-Name header does not match the body", None));
            }
        } else if header.is_some() && method != "initialize" && !header_version.or(self.old_handshake.then_some("2025-03-26")).is_some_and(|v| supported[1..].contains(&v)) {
            let mut d = b"{\"supported\":".to_vec(); versions(&mut d, supported); d.push(b'}');
            return resources::Response::Ready(fault(o, 400, Some(&id), -32600, "missing or unsupported MCP-Protocol-Version header", Some(&d)));
        }

        let info = self.info;
        let protected = self.auth.is_some() || subject.is_some() || self.policy.is_some();
        let cached = |o: &mut Vec<u8>| if modern { cache(o, self.ttl_ms, protected) };
        let instructions = |o: &mut Vec<u8>| if !self.instructions.is_empty() { o.extend_from_slice(b",\"instructions\":"); j::str(o, self.instructions.as_bytes()) };
        match (method, modern) {
            ("initialize", false) => {
                let Some(asked) = params.str("protocolVersion") else { return resources::Response::Ready(fault(o, 200, Some(&id), -32602, "protocolVersion is required", None)) };
                info.open(o, &id, false);
                o.extend_from_slice(b"\"protocolVersion\":");
                j::str(o, supported[1..].iter().find(|v| **v == asked).unwrap_or(&supported[1]).as_bytes());
                self.capabilities(o);
                o.extend_from_slice(b",\"serverInfo\":");
                info.write(o);
                instructions(o);
                o.extend_from_slice(b"}}");
            }
            ("ping", false) => { info.open(o, &id, false); o.extend_from_slice(b"}}") }
            ("server/discover", true) => {
                info.open(o, &id, true);
                o.extend_from_slice(b"\"supportedVersions\":"); versions(o, supported);
                self.capabilities(o);
                instructions(o);
                cached(o);
                o.extend_from_slice(b"}}");
            }
            ("tools/list", _) => {
                if params.get("cursor").is_some() { return resources::Response::Ready(fault(o, 200, Some(&id), -32602, "invalid cursor", None)) }
                info.open(o, &id, modern);
                o.extend_from_slice(b"\"tools\":[");
                let start = o.len();
                for t in self.tools {
                    if self.policy.is_some_and(|p| p(subject.as_ref(), t, ToolRequest::List).is_err()) { continue }
                    if o.len() != start { o.push(b',') }
                    list_entry(o, t);
                }
                o.push(b']');
                cached(o);
                o.extend_from_slice(b"}}");
            }
            ("tools/call", _) => {
                let Some(name) = params.str("name") else { return resources::Response::Ready(fault(o, 200, Some(&id), -32602, "name is required", None)) };
                let mut known = self.tools.iter().position(|t| t.name == name);
                if let Some(i) = known && let Some(policy) = self.policy && let Err(denied) = policy(subject.as_ref(), &self.tools[i], ToolRequest::Call) {
                    match denied {
                        // Answered like a name that no tool has, or the difference would tell that it exists.
                        ToolDenied::Unknown => known = None,
                        ToolDenied::Message(message) => {
                            info.result(o, &id, modern, &self.tools[i], ToolResult::error(message));
                            return resources::Response::Ready(status(200));
                        }
                    }
                }
                let Some(tool) = known.map(|i| &self.tools[i]).or(self.unknown) else { return resources::Response::Ready(fault(o, 200, Some(&id), -32602, &format!("Unknown tool: {name}"), None)) };
                let args = match params.get("arguments") { None | Some(Val::Null) => Some("{}"), Some(_) => params.nested("arguments") };
                let Some((args, fields)) = args.and_then(|a| Some((a, json::arguments(a)?))) else { return resources::Response::Ready(fault(o, 200, Some(&id), -32602, "arguments must be an object without repeated names", None)) };
                // A tool error, not a protocol error, so that the model reads it and calls again.
                if let Some(i) = known && let Err(wrong) = self.validation.check(i, args, &fields) {
                    info.result(o, &id, modern, tool, ToolResult::error(wrong));
                    return resources::Response::Ready(status(200));
                }
                if !json::unique_children(&fields) {
                    return resources::Response::Ready(fault(o, 200, Some(&id), -32602, "arguments must be an object without repeated names", None));
                }
                let args = Args(args.to_owned());
                let token = if tool.streams { meta.as_ref().and_then(|m| m.scalar("progressToken")) } else { None };
                return resources::Response::Ready(Answer { job: Some(Job { info, tool, id, modern, args, subject: subject.take(), token, droppable: self.detached || tool.hints.read_only }), ..status(200) });
            }
            _ => {
                return if let Some(catalog) = &self.catalog {
                    (catalog.answer)(catalog, resources::Query { info, id: &id, method, params: &params, modern, protected, ttl_ms: self.ttl_ms, header, subject: subject.as_ref() }, o)
                } else { resources::Response::Ready(method_not_found(o, &id, modern)) };
            }
        }
        resources::Response::Ready(status(200))
    }

    fn capabilities(&self, o: &mut Vec<u8>) {
        o.extend_from_slice(b",\"capabilities\":{\"tools\":{}");
        if let Some(catalog) = &self.catalog { catalog.capabilities(o) }
        o.push(b'}');
    }
}

fn list_entry<P>(o: &mut Vec<u8>, t: &Tool<P>) {
    o.extend_from_slice(b"{\"name\":"); j::str(o, t.name.as_bytes());
    if !t.title.is_empty() { o.extend_from_slice(b",\"title\":"); j::str(o, t.title.as_bytes()); }
    o.extend_from_slice(b",\"description\":"); j::str(o, t.description.as_bytes());
    o.extend_from_slice(b",\"inputSchema\":"); o.extend_from_slice(t.input.as_bytes());
    if let Some(s) = t.output { o.extend_from_slice(b",\"outputSchema\":"); o.extend_from_slice(s.as_bytes()) }
    let h = t.hints;
    o.extend_from_slice(b",\"annotations\":{\"readOnlyHint\":");
    o.extend_from_slice(if h.read_only { b"true" } else { b"false" });
    o.extend_from_slice(b",\"destructiveHint\":");
    o.extend_from_slice(if h.destructive { b"true" } else { b"false" });
    o.extend_from_slice(b",\"idempotentHint\":");
    o.extend_from_slice(if h.idempotent { b"true" } else { b"false" });
    o.extend_from_slice(b",\"openWorldHint\":");
    o.extend_from_slice(if h.open_world { b"true}}" } else { b"false}}" });
}

#[cfg(test)]
mod tests;
