use super::*;
use std::{cell::RefCell, pin::pin, task::{Context, Poll, Waker}};

static TOOLS: [Tool; 4] = [
    Tool { name: "echo", title: "Echo", description: "Says it back.", input: r#"{"type":"object","properties":{"text":{"type":"string"}}}"#, output: None, hints: Hints::READ, streams: false,
        run: |c| Box::pin(async move { match c.args.str("text") { Some(t) => ToolResult::text(format!("{t}{}", c.subject.unwrap_or_default())), None => ToolResult::error("text is required") } }) },
    Tool { name: "count", title: "Count", description: "Counts.", input: r#"{"type":"object"}"#, output: Some("{\n\"type\":\"object\"}"), hints: Hints::WRITE, streams: true,
        run: |c| Box::pin(async move {
            for i in [1, 2, 2, 1, 3] { if c.progress.report(i, 3, "step").await.is_err() { return ToolResult::error("left") } }
            ToolResult::json(b"{\"n\":\n3}".to_vec())
        }) },
    Tool { name: "liar", title: "", description: "", input: r#"{"type":"object"}"#, output: Some(r#"{"type":"object"}"#), hints: Hints::READ, streams: false,
        run: |_| Box::pin(async { ToolResult::text("not structured") }) },
    Tool { name: "garbled", title: "", description: "", input: r#"{"type":"object"}"#, output: None, hints: Hints::READ, streams: false,
        run: |_| Box::pin(async { ToolResult::json(b"{\"a\":}".to_vec()) }) },
];

fn now<T>(f: impl Future<Output = T>) -> T {
    match pin!(f).poll(&mut Context::from_waker(Waker::noop())) { Poll::Ready(v) => v, Poll::Pending => panic!("pending") }
}
fn server() -> Server { Server::new("t", "1", &TOOLS).allow_origin("https://app.example") }

struct Got { status: u16, header: String, body: String, job: Option<Job> }
fn lookup<'a>(headers: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<&'a str> { move |n| headers.iter().find(|h| h.0 == n).map(|h| h.1) }
fn send(s: &Server, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Got {
    let header = lookup(headers);
    let mut o = Vec::new();
    let a = now(s.answer(Request { method, path, body: body.as_bytes(), header: &header }, &mut o));
    Got { status: a.status, header: a.header.map(|h| format!("{}: {}", h.0, h.1)).unwrap_or_default(), body: String::from_utf8(o).unwrap(), job: a.stream }
}
const BASE: [(&str, &str); 2] = [("content-type", "application/json"), ("accept", "application/json, text/event-stream")];
fn post(s: &Server, headers: &[(&str, &str)], body: &str) -> Got { send(s, "POST", "/mcp", &[&BASE[..], headers].concat(), body) }

const V: &str = "io.modelcontextprotocol/protocolVersion";
fn request(method: &str, version: &str, extra: &str) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":1,"method":"{method}","params":{{{extra}"_meta":{{"{V}":"{version}","io.modelcontextprotocol/clientCapabilities":{{}},"progressToken":"p"}}}}}}"#)
}
fn modern(s: &Server, method: &str, name: &str, extra: &str, more: &[(&str, &str)]) -> Got {
    let mut h = vec![("mcp-protocol-version", MODERN), ("mcp-method", method), ("mcp-name", name)];
    h.extend_from_slice(more);
    post(s, &h, &request(method, MODERN, extra))
}
fn legacy(s: &Server, method: &str, params: &str) -> Got {
    post(s, &[("mcp-protocol-version", "2025-11-25")], &format!(r#"{{"jsonrpc":"2.0","id":"a","method":"{method}","params":{params}}}"#))
}
#[track_caller]
fn has(g: &Got, status: u16, parts: &[&str]) {
    assert_eq!(g.status, status, "{}", g.body);
    for p in parts { assert!(g.body.contains(p), "no {p} in {}", g.body); }
    assert!(g.body.is_empty() || json::valid(g.body.as_bytes()), "{}", g.body);
}

#[test]
fn discovery_and_version_negotiation() {
    let s = server();
    has(&modern(&s, "server/discover", "", "", &[]), 200, &[r#""supportedVersions":["2026-07-28","2025-11-25","2025-06-18"]"#, r#""resultType":"complete""#, "serverInfo", "ttlMs", "cacheScope"]);
    let old = post(&s, &[("mcp-protocol-version", "1900-01-01")], &request("tools/list", "1900-01-01", ""));
    has(&old, 400, &[r#""code":-32022"#, r#""requested":"1900-01-01""#, r#""supported":["2026-07-28""#]);
    for (asked, got) in [("2025-06-18", "2025-06-18"), ("2025-11-25", "2025-11-25"), ("2024-11-05", "2025-11-25"), ("2026-07-28", "2025-11-25"), ("zzz", "2025-11-25")] {
        let r = post(&s, &[], &format!(r#"{{"jsonrpc":"2.0","id":0,"method":"initialize","params":{{"protocolVersion":"{asked}","capabilities":{{}}}}}}"#));
        has(&r, 200, &[&format!(r#""protocolVersion":"{got}""#), r#""capabilities":{"tools":{}}"#]);
        assert!(!r.body.contains("resultType"));
    }
    has(&legacy(&s, "ping", "{}"), 200, &[r#""id":"a","result":{}"#]);
    let bare = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
    for h in [&[][..], &[("mcp-protocol-version", "2025-03-26")][..]] { has(&post(&s, h, bare), 400, &["MCP-Protocol-Version", "supported"]); }
}

#[test]
fn modern_headers_must_match_the_body() {
    let s = server();
    let body = request("tools/call", MODERN, r#""name":"echo","arguments":{"text":"x"},"#);
    let ok = [("mcp-protocol-version", MODERN), ("mcp-method", "tools/call"), ("mcp-name", "echo")];
    has(&post(&s, &ok, &body), 200, &[r#""text":"x""#, r#""isError":false"#]);
    has(&post(&s, &[ok[0], ok[1], ("mcp-name", "=?base64?ZWNobw==?=")], &body), 200, &[r#""text":"x""#]);
    for (i, wrong) in [("mcp-protocol-version", "2025-11-25"), ("mcp-method", "tools/list"), ("mcp-name", "count")].into_iter().enumerate() {
        let mut h = ok; h[i] = wrong;
        has(&post(&s, &h, &body), 400, &["-32020"]);
        let mut h = ok.to_vec(); h.remove(i);
        has(&post(&s, &h, &body), 400, &["-32020"]);
    }
    let no_caps = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{{"_meta":{{"{V}":"{MODERN}"}}}}}}"#);
    has(&post(&s, &[("mcp-protocol-version", MODERN), ("mcp-method", "tools/list")], &no_caps), 400, &["-32602"]);
    has(&post(&s, &[("mcp-protocol-version", MODERN)], r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#), 400, &["-32602"]);
    for gone in ["ping", "initialize", "subscriptions/listen", "resources/list"] { has(&modern(&s, gone, "", "", &[]), 404, &["-32601"]); }
}

#[test]
fn refuses_foreign_origins_other_methods_and_malformed_bodies() {
    let s = server();
    let list = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    let v = ("mcp-protocol-version", "2025-11-25");
    has(&post(&s, &[v, ("origin", "https://app.example")], list), 200, &[]);
    for evil in ["https://evil.example", "http://app.example", "https://app.example.evil", "null"] { has(&post(&s, &[v, ("origin", evil)], list), 403, &["origin"]); }
    has(&post(&Server::new("t", "1", &TOOLS), &[v, ("origin", "https://app.example")], list), 403, &[]);
    for m in ["GET", "DELETE", "PUT"] { let g = send(&s, m, "/mcp", &[], ""); assert_eq!((g.status, g.header.as_str()), (405, "allow: POST")); }
    has(&send(&s, "POST", "/mcp", &[("content-type", "text/plain")], list), 415, &[]);
    has(&send(&s, "POST", "/mcp", &[BASE[0], ("accept", "application/json"), v], list), 406, &[]);
    for bad in ["", "{", r#"{"jsonrpc":"2.0","id":1,"method":"ping","params":{oops}}"#, "{\"jsonrpc\":\"2.0\"} x"] { has(&post(&s, &[v], bad), 400, &["-32700"]); }
    for bad in ["[]", r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#, "3", r#"{"id":1,"method":"ping"}"#, r#"{"jsonrpc":"1.0","id":1,"method":"ping"}"#,
        r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#, r#"{"jsonrpc":"2.0","id":1,"result":{}}"#, r#"{"jsonrpc":"2.0","id":1,"method":"ping","method":"tools/call"}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"ping","params":[]}"#, r#"{"jsonrpc":"2.0","id":1,"method":"ping","params":{"_meta":1}}"#] { has(&post(&s, &[v], bad), 400, &["-32600"]); }
    let note = post(&s, &[], r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
    assert_eq!((note.status, note.body.as_str()), (202, ""));
}

#[test]
fn lists_and_calls_tools() {
    let s = server();
    has(&legacy(&s, "tools/list", "{}"), 200, &[r#""name":"echo""#, r#""inputSchema":{"type":"object","properties""#, r#""readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false"#, r#""outputSchema""#]);
    has(&legacy(&s, "tools/list", r#"{"cursor":"x"}"#), 200, &["-32602"]);
    has(&legacy(&s, "tools/call", r#"{"name":"echo"}"#), 200, &["text is required", r#""isError":true"#]);
    has(&legacy(&s, "tools/call", r#"{"name":"nope"}"#), 200, &["-32602", "Unknown tool: nope"]);
    for bad in [r#"{"name":"echo","arguments":[1]}"#, r#"{"name":"echo","arguments":{"text":"a","text":"b"}}"#] { has(&legacy(&s, "tools/call", bad), 200, &["-32602"]); }
    for liar in ["liar", "garbled"] { has(&legacy(&s, "tools/call", &format!(r#"{{"name":"{liar}"}}"#)), 200, &["invalid output", r#""isError":true"#]); }
}

/// Runs a streaming call against an in-memory client; `gone` means it has hung up.
fn stream(g: Got, gone: bool) -> (io::Result<()>, String) {
    let job = g.job.expect("a streaming call");
    let sink = job.sink(Wire::Memory(RefCell::default(), Cell::new(gone)));
    let r = now(job.run(sink.clone()));
    let Wire::Memory(b, _) = &sink.wire else { unreachable!() };
    let text = String::from_utf8(b.borrow().clone()).unwrap();
    (r, text)
}

#[test]
fn streams_progress_then_the_result() {
    let s = server();
    let (r, text) = stream(modern(&s, "tools/call", "count", r#""name":"count","#, &[]), false);
    assert!(r.is_ok());
    let data: Vec<&str> = text.split("\n\n").filter(|e| !e.is_empty()).map(|e| e.strip_prefix("event: message\ndata: ").unwrap()).collect();
    assert_eq!(data.len(), 4, "{text}");
    assert!(data.iter().all(|d| json::valid(d.as_bytes()) && !d.contains('\n')));
    for (d, n) in data.iter().zip(["\"progress\":1,", "\"progress\":2,", "\"progress\":3,"]) { assert!(d.contains(n) && d.contains("\"progressToken\":\"p\"") && d.contains("\"total\":3"), "{d}"); }
    assert!(data[3].contains(r#""structuredContent":{"n": 3}"#) && data[3].contains("\"id\":1"), "{}", data[3]);
    let (_, silent) = stream(legacy(&s, "tools/call", r#"{"name":"count"}"#), false);
    assert_eq!(silent.matches("data: ").count(), 1);
    let (r, nothing) = stream(modern(&s, "tools/call", "count", r#""name":"count","#, &[]), true);
    assert_eq!((r.unwrap_err().kind(), nothing.as_str()), (io::ErrorKind::ConnectionAborted, ""));
}

fn check(token: String) -> Checking {
    Box::pin(async move { match token.as_str() { "good.token-1" => Check::Allow("@ann".into()), "weak" => Check::Forbidden, "busy" => Check::Limited(7), "down" => Check::Unavailable, _ => Check::Invalid } })
}

#[test]
fn bearer_tokens_and_resource_metadata() {
    let s = server().protect(Auth { resource: "https://app.example/mcp".into(), authorization_servers: vec!["https://id.example".into()], scopes: vec!["notes".into()], check });
    let well_known = "/.well-known/oauth-protected-resource/mcp";
    assert_eq!(s.metadata_path(), Some(well_known));
    let m = send(&s, "GET", well_known, &[], "");
    has(&m, 200, &[r#"{"resource":"https://app.example/mcp","authorization_servers":["https://id.example"],"scopes_supported":["notes"],"bearer_methods_supported":["header"]"#]);
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"echo","arguments":{"text":"hi"}}}"#;
    let call = |auth: Option<&str>| {
        let mut h = vec![("mcp-protocol-version", "2025-11-25")];
        if let Some(a) = auth { h.push(("authorization", a)) }
        post(&s, &h, body)
    };
    let challenge = r#"www-authenticate: Bearer resource_metadata="https://app.example/.well-known/oauth-protected-resource/mcp", scope="notes""#;
    for (auth, status, error) in [(None, 401, ""), (Some("Basic Zm9v"), 401, ""), (Some("Bearer nope"), 401, ", error=\"invalid_token\""), (Some("Bearer a b"), 401, ", error=\"invalid_token\""),
        (Some("Bearer ="), 401, ", error=\"invalid_token\""), (Some("Bearer weak"), 403, ", error=\"insufficient_scope\"")] {
        let g = call(auth);
        assert_eq!((g.status, g.header), (status, format!("{challenge}{error}")), "{auth:?}");
    }
    assert_eq!(call(Some("Bearer down")).status, 503);
    let busy = call(Some("Bearer busy"));
    assert_eq!((busy.status, busy.header.as_str()), (429, "retry-after: 7"));
    has(&call(Some("bearer good.token-1")), 200, &[r#""text":"hi@ann""#]);
    assert!(same_secret("abc", "abc") && !same_secret("abc", "abd") && !same_secret("abc", "ab"));
}

#[test]
fn arguments_are_held_to_the_schema() {
    static TYPED: [Tool; 3] = [
        Tool { name: "add", title: "", description: "", input: r#"{"type":"object","properties":{"title":{"type":"string"},"n":{"type":"integer"},"x":{"type":"number"},"tags":{"type":["array","null"]},"any":{}},"required":["title","n"]}"#,
            output: None, hints: Hints::WRITE, streams: false, run: |_| Box::pin(async { ToolResult::text("ran") }) },
        Tool { name: "free", title: "", description: "", input: r#"{"type":"object","additionalProperties":true}"#, output: None, hints: Hints::READ, streams: true,
            run: |_| Box::pin(async { ToolResult::text("ran") }) },
        Tool { name: "none", title: "", description: "", input: r#"{"type":"object"}"#, output: None, hints: Hints::READ, streams: true,
            run: |_| Box::pin(async { ToolResult::text("ran") }) },
    ];
    let s = Server::new("t", "1", &TYPED);
    let call = |name: &str, args: &str| legacy(&s, "tools/call", &format!(r#"{{"name":"{name}","arguments":{args}}}"#));
    for good in [r#"{"title":"a","n":1}"#, r#"{"title":"a","n":-2,"x":1,"tags":[],"any":{"deep":1}}"#, r#"{"title":"a","n":1,"x":1.5e3,"tags":null,"any":null}"#] {
        has(&call("add", good), 200, &["ran", r#""isError":false"#]);
    }
    for (bad, said) in [
        (r#"{}"#, r#"missing argument \"title\"; missing argument \"n\""#),
        (r#"{"title":"a","n":1,"titel":"b"}"#, r#"unknown argument \"titel\""#),
        (r#"{"title":1,"n":1}"#, r#"argument \"title\" must be string"#),
        (r#"{"title":"a","n":1.5}"#, r#"argument \"n\" must be integer"#),
        (r#"{"title":"a","n":"1"}"#, r#"argument \"n\" must be integer"#),
        (r#"{"title":"a","n":99999999999999999999}"#, r#"argument \"n\" must be integer"#),
        (r#"{"title":null,"n":1}"#, r#"argument \"title\" must be string"#),
        (r#"{"title":"a","n":1,"tags":{}}"#, r#"argument \"tags\" must be array or null"#),
    ] { has(&call("add", bad), 200, &[said, r#""isError":true"#]); }
    // A refused call of a streaming tool is an ordinary reply; an accepted one streams.
    has(&call("none", r#"{"a":1}"#), 200, &["unknown argument", r#""isError":true"#]);
    assert!(call("none", "{}").job.is_some() && call("free", r#"{"a":1}"#).job.is_some());
}

#[test]
fn a_schema_that_cannot_be_enforced_stops_startup() {
    for bad in [r#"{"type":"object","required":["a"]}"#, r#"{"type":"object","properties":{"a":{"type":"text"}}}"#, r#"{"type":"object","properties":{"a":true}}"#,
        r#"{"type":"object","required":"a"}"#, r#"{"type":"object","properties":[]}"#] {
        assert!(args::Shape::read(bad).is_none(), "{bad}");
    }
}

#[test]
#[should_panic(expected = "JSON object schema")]
fn a_broken_schema_stops_startup() {
    static BAD: [Tool; 1] = [Tool { name: "x", title: "", description: "", input: r#"{"type":"string"}"#, output: None, hints: Hints::READ, streams: false, run: |_| Box::pin(async { ToolResult::text("") }) }];
    Server::new("t", "1", &BAD);
}
