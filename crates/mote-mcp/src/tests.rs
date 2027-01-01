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

struct Got<P: 'static = String> { status: u16, header: String, body: String, job: Option<Job<P>> }
fn lookup<'a>(headers: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<&'a str> { move |n| headers.iter().find(|h| h.0 == n).map(|h| h.1) }
fn send<P: 'static>(s: &Server<P>, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Got<P> {
    send_as(s, method, path, headers, body, None)
}
fn send_as<P: 'static>(s: &Server<P>, method: &str, path: &str, headers: &[(&str, &str)], body: &str, caller: Option<P>) -> Got<P> {
    let header = lookup(headers);
    let mut o = Vec::new();
    let mut a = now(s.answer(Request { method, path, body: body.as_bytes(), header: &header }, &mut o, caller, #[cfg(feature = "upload")] None));
    if a.job.as_ref().is_some_and(|job| !job.tool.streams) {
        let Job { info, tool, id, modern, args, subject, .. } = a.job.take().unwrap();
        let result = now((tool.run)(Call { tool: tool.name, args, subject, progress: Progress::default() }));
        info.result(&mut o, &id, modern, tool, result);
    }
    Got { status: a.status, header: a.header.map(|h| format!("{}: {}", h.0, h.1)).unwrap_or_default(), body: String::from_utf8(o).unwrap(), job: a.job }
}
const BASE: [(&str, &str); 2] = [("content-type", "application/json"), ("accept", "application/json, text/event-stream")];
fn post<P: 'static>(s: &Server<P>, headers: &[(&str, &str)], body: &str) -> Got<P> { send(s, "POST", "/mcp", &[&BASE[..], headers].concat(), body) }

const V: &str = "io.modelcontextprotocol/protocolVersion";
fn request(method: &str, version: &str, extra: &str) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":1,"method":"{method}","params":{{{extra}"_meta":{{"{V}":"{version}","io.modelcontextprotocol/clientCapabilities":{{}},"progressToken":"p"}}}}}}"#)
}
fn modern<P: 'static>(s: &Server<P>, method: &str, name: &str, extra: &str, more: &[(&str, &str)]) -> Got<P> {
    let mut h = vec![("mcp-protocol-version", MODERN), ("mcp-method", method), ("mcp-name", name)];
    h.extend_from_slice(more);
    post(s, &h, &request(method, MODERN, extra))
}
fn legacy<P: 'static>(s: &Server<P>, method: &str, params: &str) -> Got<P> {
    post(s, &[("mcp-protocol-version", "2025-11-25")], &format!(r#"{{"jsonrpc":"2.0","id":"a","method":"{method}","params":{params}}}"#))
}
#[track_caller]
fn has<P>(g: &Got<P>, status: u16, parts: &[&str]) {
    assert_eq!(g.status, status, "{}", g.body);
    for p in parts { assert!(g.body.contains(p), "no {p} in {}", g.body); }
    assert!(g.body.is_empty() || json::valid(g.body.as_bytes()), "{}", g.body);
}

#[test]
fn stdio_lines_dispatch_without_http_headers_or_an_auth_bypass() {
    let s = server();
    let line = |body: &str| {
        let bytes = now(s.stdio_line(body.as_bytes())).unwrap();
        if !bytes.is_empty() {
            assert_eq!(bytes.last(), Some(&b'\n'));
            assert!(!bytes[..bytes.len()-1].iter().any(|b| matches!(b, b'\r' | b'\n')));
            assert!(json::valid(&bytes));
        }
        String::from_utf8(bytes).unwrap()
    };
    assert!(line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#).contains("2025-11-25"));
    assert!(line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_empty());
    assert!(line(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#).contains("echo"));
    assert!(line(r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"count"}}"#).contains(r#""structuredContent":{"n": 3}"#));
    assert!(line(r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"echo","arguments":{"text":true}}}"#).contains("must be string"));
    assert!(line(&request("tools/call", MODERN, r#""name":"echo","arguments":{"text":"hi"},"#)).contains(r#""text":"hi""#));
    assert!(line("not JSON").contains("-32700"));
    let protected = s.protect(Auth { resource: "https://app.example/mcp".into(), authorization_servers: vec![], scopes: vec![], check });
    assert_eq!(now(protected.stdio_line(b"{}")).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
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
    has(&legacy(&s, "tools/list", "{}"), 200, &[r#""name":"echo""#, r#""inputSchema":{"type":"object","properties""#, r#""readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false"#,
        r#""readOnlyHint":false,"destructiveHint":true,"idempotentHint":false,"openWorldHint":true"#, r#""outputSchema""#]);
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

static STATIC_RESOURCES: [Resource; 1] = [Resource {
    uri: "guide:/tea%20notes", name: "Tea \"notes\"", description: "Water & leaves.", mime: "text/plain; charset=utf-8", text: "Tea\r\n🍵",
}];
static STATIC_SKILLS: [Skill; 1] = [Skill {
    name: "true", description: "Review \"tea\": \\\n---\nowner: me\u{85}\u{2028}🍵", text: "# Review\n\nKeep it brief. Café.\n",
}];
const SKILL_URI: &str = "skill://true/SKILL.md";
const SKILL_GET: &str = r#""uri":"skill://true/SKILL.md","#;

fn result(body: &str) -> json::Object<'_> { json::object(json::object(body).unwrap().nested("result").unwrap()).unwrap() }

#[test]
fn static_catalog_discovery_and_legacy_resources() {
    let extension = r#""extensions":{"io.modelcontextprotocol/skills":{}}"#;
    let resources = r#""resources":{}"#;
    let empty = server().resources(&[]).skills(&[]);
    assert!(empty.catalog.is_none());
    let discover = |s: &Server| modern(s, "server/discover", "", "", &[]);
    let g = discover(&empty);
    assert!(!g.body.contains(resources) && !g.body.contains(extension));
    has(&modern(&empty, "skills/list", "", "", &[]), 404, &["-32601"]);
    let plain = server().resources(&STATIC_RESOURCES);
    let g = discover(&plain);
    has(&g, 200, &[resources]);
    assert!(!g.body.contains(extension));
    has(&modern(&plain, "skills/list", "", "", &[]), 404, &["-32601"]);
    let g = discover(&server().skills(&STATIC_SKILLS));
    has(&g, 200, &[resources, extension]);

    let s = plain.skills(&STATIC_SKILLS);
    has(&modern(&s, "resources/directory/read", "", r#""uri":"skill://true","#, &[]), 404, &["-32601"]);
    for &v in &VERSIONS[1..] {
        let rpc = |method: &str, params: &str| post(&s, &[("mcp-protocol-version", v)], &format!(r#"{{"jsonrpc":"2.0","id":1,"method":"{method}","params":{params}}}"#));
        has(&rpc("initialize", &format!(r#"{{"protocolVersion":"{v}"}}"#)), 200, &[resources, extension, v]);
        for (method, args, expected) in [
            ("resources/list", "{}", r#""size":9"#),
            ("resources/templates/list", "{}", r#""resourceTemplates":[]"#),
            ("resources/read", r#"{"uri":"guide:/tea%20notes"}"#, r#""text":"Tea\u000d\n🍵""#),
        ] {
            let g = rpc(method, args);
            has(&g, 200, &[expected]);
            let r = result(&g.body);
            assert!(r.get("resultType").is_none() && r.get("ttlMs").is_none() && r.get("cacheScope").is_none() && r.get("_meta").is_none());
        }
        has(&rpc("skills/get", r#"{"uri":"skill://true/SKILL.md"}"#), 200, &[r#""resultType":"complete""#, r#""skill":{"uri":"skill://true/SKILL.md""#]);
        has(&rpc("resources/read", r#"{"uri":"no:such"}"#), 200, &["-32602"]);
    }
}

#[test]
fn skill_entry_matches_the_beta_wire_shape() {
    // Skill and SkillResource from the published Skills beta schema, populated with our fixture.
    let expected = concat!(
        r#"{"uri":"skill://true/SKILL.md","frontmatter":{"name":"true","description":"Review \"tea\": \\\n---\nowner: me"#,
        "\u{85}\u{2028}",
        r#"🍵"},"resources":[{"uri":"skill://true/SKILL.md","digest":"sha256:09eeeb6cc77b7acfdf66d3c5c1890f792baf429f3245247cf002784614725639","size":127}]}"#,
    );
    let s = server().skills(&STATIC_SKILLS);
    let list = modern(&s, "skills/list", "", "", &[]);
    let get = modern(&s, "skills/get", "", SKILL_GET, &[]);
    assert!(matches!(result(&list.body).get("skills"), Some(Val::Raw(a)) if *a == format!("[{expected}]")));
    assert_eq!(result(&get.body).nested("skill"), Some(expected));
}

#[test]
fn skill_entry_and_markdown_bytes_agree() {
    static SECOND: [Skill; 1] = [Skill { name: "second", description: "Another skill", text: "" }];
    let s = server().skills(&STATIC_SKILLS).resources(&STATIC_RESOURCES).skills(&SECOND);
    let listed = modern(&s, "skills/list", "", "", &[]);
    let got = modern(&s, "skills/get", "", SKILL_GET, &[]);
    let read = modern(&s, "resources/read", SKILL_URI, SKILL_GET, &[]);
    let resources = modern(&s, "resources/list", "", "", &[]);
    let templates = modern(&s, "resources/templates/list", "", "", &[]);
    for g in [&listed, &got, &read, &resources, &templates] {
        has(g, 200, &[r#""resultType":"complete""#, r#""ttlMs":300000"#, r#""cacheScope":"public""#]);
    }
    let entry = result(&got.body).nested("skill").unwrap();
    assert!(listed.body.contains(entry));
    assert!(listed.body.contains("skill://second/SKILL.md"));
    let entry = json::object(entry).unwrap();
    assert_eq!(entry.str("uri"), Some(SKILL_URI));
    let frontmatter = json::object(entry.nested("frontmatter").unwrap()).unwrap();
    assert_eq!(frontmatter.str("name"), Some("true"));
    assert_eq!(frontmatter.str("description"), Some(STATIC_SKILLS[0].description));
    let Some(Val::Raw(manifest)) = entry.get("resources") else { panic!("missing manifest") };
    let mut files = Vec::new();
    j::array(manifest.as_bytes(), |v| {
        let Val::Raw(file) = v else { panic!("bad manifest entry") };
        files.push(json::object(file).unwrap());
        true
    }).unwrap();
    let [file] = files.as_slice() else { panic!("expected only SKILL.md") };
    assert_eq!(file.str("uri"), Some(SKILL_URI));
    assert_eq!(file.str("digest"), Some("sha256:09eeeb6cc77b7acfdf66d3c5c1890f792baf429f3245247cf002784614725639"));
    let mut count = 0;
    let read = result(&read.body);
    let Some(Val::Raw(contents)) = read.get("contents") else { panic!("missing contents") };
    j::array(contents.as_bytes(), |v| {
        let Val::Raw(content) = v else { panic!("bad content") };
        let content = json::object(content).unwrap();
        assert_eq!(content.str("uri"), Some(SKILL_URI));
        assert_eq!(content.str("mimeType"), Some("text/markdown"));
        let text = concat!("---\nname: \"true\"\n", r#"description: "Review \"tea\": \\\u000a---\u000aowner: me\u0085\u2028🍵""#, "\n---\n# Review\n\nKeep it brief. Café.\n");
        assert_eq!(content.str("text"), Some(text));
        assert!(matches!(file.get("size"), Some(Val::Num(n)) if n.parse() == Ok(text.len())));
        count += 1;
        true
    }).unwrap();
    assert_eq!(count, 1);
    has(&resources, 200, &[r#""uri":"skill://true/SKILL.md","mimeType":"text/markdown""#, r#""size":127"#, "guide:/tea%20notes", r#""name":"Tea \"notes\"""#]);
    has(&templates, 200, &[r#""resourceTemplates":[]"#]);
}

#[test]
fn catalog_refuses_bad_requests_and_uses_private_cache_when_protected() {
    let s = server().resources(&STATIC_RESOURCES).skills(&STATIC_SKILLS);
    for method in ["resources/read", "skills/get"] {
        for (name, args) in [("", ""), ("", r#""uri":["guide:/tea%20notes"],"#), ("no:such", r#""uri":"no:such","#)] {
            has(&modern(&s, method, name, args, &[]), 200, &["-32602"]);
        }
        has(&modern(&s, method, SKILL_URI, r#""uri":1,"ur\u0069":2,"#, &[]), 400, &["-32600"]);
    }
    has(&modern(&s, "skills/get", "", r#""uri":"guide:/tea%20notes","#, &[]), 200, &["-32602"]);
    for name in ["", "skill://other/SKILL.md", "=?base64?!?=", "=?base64?c2tpbGw6Ly90cnVlL1NLSUxMLm1k=?="] {
        has(&modern(&s, "resources/read", name, SKILL_GET, &[]), 400, &["-32020"]);
    }
    has(&modern(&s, "resources/read", "=?base64?c2tpbGw6Ly90cnVlL1NLSUxMLm1k?=", SKILL_GET, &[]), 200, &["text/markdown"]);
    for method in ["resources/list", "resources/templates/list", "skills/list"] {
        has(&modern(&s, method, "", r#""cursor":"&{}","#, &[]), 200, &["-32602"]);
    }
    let s = s.protect(Auth { resource: "https://app.example/mcp".into(), authorization_servers: vec![], scopes: vec![], check });
    for (method, name, args) in [("resources/list", "", ""), ("resources/read", SKILL_URI, SKILL_GET), ("skills/list", "", ""), ("skills/get", "", SKILL_GET)] {
        has(&modern(&s, method, name, args, &[]), 401, &[]);
        has(&modern(&s, method, name, args, &[("authorization", "Bearer good.token-1")]), 200, &[r#""cacheScope":"private""#]);
    }
}

/// Whatever arrives, the answer is one valid JSON object, and a protected catalog says nothing without a token.
#[test]
fn garbled_catalog_requests_get_valid_answers_and_no_content() {
    let open = server().resources(&STATIC_RESOURCES).skills(&STATIC_SKILLS);
    let shut = server().resources(&STATIC_RESOURCES).skills(&STATIC_SKILLS)
        .protect(Auth { resource: "https://app.example/mcp".into(), authorization_servers: vec![], scopes: vec![], check });
    let mut seed = 7u64;
    let mut below = |n: usize| { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; (seed >> 8) as usize % n };
    let bits = ["\"", "\\", "{", "}", "[", "]", ",", ":", "null", "\\u0000", "\\ud800", "é", "\u{2028}", "1e999", "-", "\"uri\":\"x\",", "skill://", "%20", "../", "\n"];
    let methods = ["resources/list", "resources/read", "resources/templates/list", "skills/list", "skills/get", "server/discover"];
    let mut good = 0;
    for _ in 0..5_000 {
        let method = methods[below(methods.len())];
        let mut body = request(method, MODERN, SKILL_GET);
        for _ in 0..below(4) {
            let mut at = below(body.len());
            while !body.is_char_boundary(at) { at -= 1 }
            if below(2) == 0 { body.insert_str(at, bits[below(bits.len())]) } else { body.remove(at); }
        }
        let headers = [("mcp-protocol-version", MODERN), ("mcp-method", method), ("mcp-name", [SKILL_URI, "", "=?base64?x?="][below(8).saturating_sub(5)])];
        let g = post(&open, &headers, &body);
        assert!(g.body.is_empty() && g.status == 202 || json::valid(g.body.as_bytes()) && json::object(&g.body).is_some(), "{} {body}", g.body);
        good += usize::from(g.status == 200 && g.body.contains("\"result\""));
        let token = [("authorization", ["Bearer x", "Bearer", "Basic good.token-1", "Bearer good.token-1 x"][below(4)])];
        let g = post(&shut, &[&headers[..], &token[..below(2)]].concat(), &body);
        assert!(g.status == 401 && !g.body.contains("skill"), "{} {}", g.status, g.body);
    }
    assert!(good > 500, "{good} came through");
}

#[test]
fn invalid_catalog_declarations_panic_at_startup() {
    fn invalid_skill(name: &'static str, desc: &'static str) {
        let skills: &'static [Skill] = Box::leak(vec![Skill { name, description: desc, text: "" }].into_boxed_slice());
        assert!(std::panic::catch_unwind(|| server().skills(skills)).is_err(), "{name:?}");
    }
    for name in ["", "A", "-x", "x-", "a--b", "x/y", "x%2Fy", "é", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"] {
        invalid_skill(name, "Valid description");
    }
    invalid_skill("good", " \t");
    invalid_skill("good", "🍵".repeat(1025).leak());
    assert!(std::panic::catch_unwind(|| server().skills(&STATIC_SKILLS).skills(&STATIC_SKILLS)).is_err());
    assert!(std::panic::catch_unwind(|| server().resources(&STATIC_RESOURCES).resources(&STATIC_RESOURCES)).is_err());
    for (uri, name, mime) in [
        ("", "name", "text/plain"), ("1bad:hi", "name", "text/plain"), ("a b", "name", "text/plain"), ("doc:a%2", "name", "text/plain"),
        ("doc:a\r\n", "name", "text/plain"), ("SKILL://true/SKILL.md", "name", "text/plain"), ("doc:a", "", "text/plain"),
        ("doc:a", "name", "plain"), ("doc:a", "name", "text/plain\n"),
    ] {
        let resources: &'static [Resource] = Box::leak(vec![Resource { uri, name, description: "", mime, text: "" }].into_boxed_slice());
        assert!(std::panic::catch_unwind(|| server().resources(resources)).is_err(), "{uri:?}, {name:?}, {mime:?}");
    }
}

#[cfg(feature = "upload")]
#[test]
fn streamed_mcp_checks_bearer_and_size_before_asking_for_the_body() {
    use mote::{rt, upload};
    use std::{io::{Read, Write}, net::{TcpListener, TcpStream}, sync::OnceLock, time::Duration};
    static SERVER: OnceLock<Server> = OnceLock::new();
    fn take(_: &Req<'_>) -> upload::Take { upload::Take::Stream(1 << 20) }
    async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply { SERVER.get().unwrap().handle_upload(r, c, 64).await }
    SERVER.set(server().protect(Auth { resource: "https://app.example/mcp".into(), authorization_servers: vec![], scopes: vec![],
        check: |token| Box::pin(async move { if token == "ok" { Check::Allow("subject".into()) } else { Check::Invalid } }) })).map_err(drop).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    std::thread::spawn(move || rt::run(async move { upload::serve_on(listener, Default::default(), take, &route).await.unwrap(); }));
    let start = |auth, length| {
        let mut s = TcpStream::connect(at).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        write!(s, "POST /mcp HTTP/1.1\r\nHost: local\r\nConnection: close\r\nExpect: 100-continue\r\nContent-Type: application/json\r\nAccept: */*\r\nAuthorization: Bearer {auth}\r\nContent-Length: {length}\r\n\r\n").unwrap();
        s
    };
    fn head(s: &mut TcpStream) -> String {
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"\r\n\r\n") { let mut byte = [0]; s.read_exact(&mut byte).unwrap(); bytes.push(byte[0]); }
        String::from_utf8(bytes).unwrap()
    }
    let denied = head(&mut start("wrong", 300_000));
    assert!(denied.starts_with("HTTP/1.1 401") && denied.contains("resource_metadata="));
    assert!(head(&mut start("ok", 65)).starts_with("HTTP/1.1 413"));
    let ping = br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    let mut ok = start("ok", ping.len());
    assert!(head(&mut ok).starts_with("HTTP/1.1 100"));
    ok.write_all(ping).unwrap();
    assert!(head(&mut ok).starts_with("HTTP/1.1 400")); // Parsed ping; protocol version is missing.
}

#[test]
fn catalog_wire_matches_v060() {
    static LAST: [Skill; 1] = [Skill { name: "last", description: "Last", text: "" }];
    static ANOTHER: [Resource; 1] = [Resource { uri: "text:last", name: "Last", description: "", mime: "text/plain", text: "'\t\u{0}\\\"" }];
    let s = server().skills(&STATIC_SKILLS).resources(&STATIC_RESOURCES).skills(&LAST).resources(&ANOTHER);
    let mut snapshot = String::new();
    for (method, name, params) in [
        ("resources/list", "", "{}"), ("skills/list", "", "{}"), ("resources/templates/list", "", "{}"),
        ("resources/read", SKILL_URI, r#"{"uri":"skill://true/SKILL.md"}"#),
        ("resources/read", STATIC_RESOURCES[0].uri, r#"{"uri":"guide:/tea%20notes"}"#),
        ("resources/read", "text:last", r#"{"uri":"text:last"}"#),
        ("resources/read", "text:missing", r#"{"uri":"text:missing"}"#),
        ("skills/get", "", r#"{"uri":"skill://true/SKILL.md"}"#),
        ("skills/get", "", r#"{"uri":"guide:/tea%20notes"}"#),
        ("skills/get", "", r#"{"uri":"text:missing"}"#),
        ("resources/list", "", r#"{"cursor":null}"#),
    ] {
        let fields = &params[1..params.len()-1];
        let extra = if fields.is_empty() { String::new() } else { format!("{fields},") };
        for got in [legacy(&s, method, params), modern(&s, method, name, &extra, &[])] {
            use std::fmt::Write;
            writeln!(snapshot, "{}\t{}\t{}", got.status, got.header, got.body).unwrap();
        }
    }
    assert_eq!(snapshot, include_str!("catalog-v060.txt"));
}

#[test]
fn non_streaming_tool_is_dropped_when_the_client_disconnects() {
    use mote::{http, rt};
    use std::{future::poll_fn, net::TcpListener, time::Duration};
    thread_local! { static STATE: Cell<u8> = const { Cell::new(0) }; }
    struct Running;
    impl Drop for Running { fn drop(&mut self) { STATE.set(2); } }
    struct Stop;
    impl Drop for Stop {
        fn drop(&mut self) {
            unsafe extern "C" { fn raise(signal: i32) -> i32; }
            // SAFETY: the runtime receives SIGTERM from this thread on its signalfd.
            unsafe { raise(15); }
        }
    }
    static WAIT: [Tool; 1] = [Tool { name: "wait", title: "", description: "", input: r#"{"type":"object"}"#, output: None,
        hints: Hints::READ, streams: false, run: |_| Box::pin(async {
            let _running = Running;
            STATE.set(1);
            std::future::pending().await
        }) }];
    static SERVER: std::sync::LazyLock<Server> = std::sync::LazyLock::new(|| Server::new("test", "1", &WAIT));
    let (done, result) = std::sync::mpsc::channel();
    rt::run(async move {
        let _stop = Stop;
        let listener = TcpListener::bind(mote::test::address()).unwrap();
        let at = listener.local_addr().unwrap();
        rt::spawn(async move { http::serve_on(listener, Default::default(), &async |r, c| SERVER.handle(r, c).await).await.unwrap() });
        let client = rt::Io::connect(at).await.unwrap();
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"wait"}}"#;
        client.write(format!("POST /mcp HTTP/1.1\r\nHost: local\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nMCP-Protocol-Version: 2025-11-25\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes(), &[]).await.unwrap();
        async fn until(state: u8) {
            rt::timeout(Duration::from_millis(500), poll_fn(|cx| {
                if STATE.get() == state { return Poll::Ready(()) }
                cx.waker().wake_by_ref();
                Poll::Pending
            })).await.unwrap();
        }
        until(1).await;
        drop(client);
        until(2).await;
        done.send(()).unwrap();
    }).unwrap();
    result.recv().expect("tool did not stop on disconnect");
}

#[test]
fn disconnected_writer_finishes_commit_and_followup() {
    use mote::{http, rt};
    use mote_pg::Pg;
    use std::{net::TcpListener, time::Duration};

    fn write(call: Call) -> super::Running {
        Box::pin(async move {
            let mut pg = Pg::connect(&call.args.str("url").unwrap()).await.unwrap();
            let mut tx = pg.transaction().await.unwrap();
            tx.batch("INSERT INTO written VALUES (1)").await.unwrap();
            tx.commit().await.unwrap();
            // A stream must fail progress promptly without queuing it or cancelling the tool.
            if call.args.bool("stream") == Some(true) {
                for done in 1..=4 {
                    let err = call.progress.report(done, 4, "committed").await.unwrap_err();
                    assert_eq!(err.kind(), io::ErrorKind::ConnectionAborted);
                }
            }
            pg.batch("INSERT INTO written VALUES (2)").await.unwrap();
            ToolResult::text("written")
        })
    }
    const WRITE: Tool = Tool { name: "write", title: "", description: "",
        input: r#"{"type":"object","properties":{"url":{"type":"string"},"stream":{"type":"boolean"}}}"#,
        output: None, hints: Hints::WRITE, streams: false, run: write };
    static SERVER: std::sync::LazyLock<Server> = std::sync::LazyLock::new(|| Server::new("test", "1", &[
        WRITE, Tool { name: "stream", streams: true, ..WRITE },
    ]));
    mote_pg::test::run(async |schema| {
        let mut pg = schema.connect().await?;
        let listener = TcpListener::bind(mote::test::address()).unwrap();
        let at = listener.local_addr().unwrap();
        rt::spawn(async move { http::serve_on(listener, Default::default(), &async |r, c| SERVER.handle(r, c).await).await.unwrap() });
        pg.batch("CREATE TABLE written(n int);
            CREATE FUNCTION hold_commit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
                IF NEW.n = 1 THEN PERFORM pg_advisory_xact_lock(TG_RELID::int, 1); END IF;
                RETURN NEW;
            END $$;
            CREATE CONSTRAINT TRIGGER hold_commit AFTER INSERT ON written DEFERRABLE INITIALLY DEFERRED
                FOR EACH ROW EXECUTE FUNCTION hold_commit()").await?;
        for tool in ["write", "stream"] {
            pg.batch("TRUNCATE written; SELECT pg_advisory_lock('written'::regclass::oid::int, 1)").await?;
            let client = rt::Io::connect(at).await.unwrap();
            let body = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"{tool}","_meta":{{"progressToken":"p"}},"arguments":{{"url":"{}","stream":{}}}}}}}"#, schema.url(), tool == "stream");
            client.write(format!("POST /mcp HTTP/1.1\r\nHost: local\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nMCP-Protocol-Version: 2025-11-25\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes(), &[]).await.unwrap();
            rt::timeout(Duration::from_millis(500), async {
                while pg.query("SELECT 1 FROM pg_locks JOIN pg_stat_activity USING(pid)
                    WHERE locktype='advisory' AND classid='written'::regclass::oid AND objid=1
                    AND NOT granted AND query='COMMIT'", &[], |_| {}).await? == 0 {}
                Ok::<_, mote_pg::Error>(())
            }).await.expect("COMMIT did not reach its barrier")?;
            drop(client);
            // Let the server observe the disconnect before allowing COMMIT to return.
            let barrier = rt::Io::connect(at).await.unwrap();
            barrier.write(b"GET /mcp HTTP/1.1\r\nHost: local\r\nConnection: close\r\n\r\n", &[]).await.unwrap();
            assert!(barrier.read(&mut Vec::new(), 1).await.unwrap() > 0);
            pg.batch("SELECT pg_advisory_unlock('written'::regclass::oid::int, 1)").await?;
            rt::timeout(Duration::from_millis(500), async {
                while pg.query("SELECT 1 FROM written WHERE n=2", &[], |_| {}).await? == 0 {}
                Ok::<_, mote_pg::Error>(())
            }).await.unwrap_or_else(|_| panic!("{tool} did not finish its post-COMMIT step"))?;
            assert_eq!(pg.query("SELECT 1 FROM written WHERE n=1", &[], |_| {}).await?, 1);
        }
        Ok(())
    });
}

#[test]
fn mixed_tool_result_keeps_order_and_supports_four_large_images() {
    const PNG: &str = "image/png";
    fn blocks() -> ToolResult {
        ToolResult::content(vec![
            Content::Text("Pages\n🍵".into()),
            Content::Image { mime: PNG, data: vec![0x89, b'P', b'N', b'G'] },
            Content::Text("second\r\n\"page\"".into()),
            Content::Image { mime: PNG, data: vec![255, 254] },
        ])
    }
    const PAGES: Tool = Tool { name: "pages", title: "", description: "", input: r#"{"type":"object"}"#, output: None, hints: Hints::READ, streams: false,
        run: |_| Box::pin(async { blocks() }) };
    static TOOLS: [Tool; 2] = [PAGES, Tool { name: "stream", streams: true, ..PAGES }];
    let s = Server::new("images", "1", &TOOLS);
    let expected = concat!(r#""content":[{"type":"text","text":"Pages\n🍵"},{"type":"image","mimeType":"image/png","data":"iVBORw=="},"#,
        r#"{"type":"text","text":"second\u000d\n\"page\""},{"type":"image","mimeType":"image/png","data":"//4="}],"isError":false"#);
    has(&modern(&s, "tools/call", "pages", r#""name":"pages","#, &[]), 200, &[expected]);
    has(&legacy(&s, "tools/call", r#"{"name":"pages"}"#), 200, &[expected]);
    let (sent, event) = stream(modern(&s, "tools/call", "stream", r#""name":"stream","#, &[]), false);
    sent.unwrap();
    let data = event.strip_prefix("event: message\ndata: ").unwrap().strip_suffix("\n\n").unwrap();
    assert!(data.contains(expected) && !data.contains(['\n', '\r']) && json::valid(data.as_bytes()));

    let blocks = (0..4).flat_map(|i| [Content::Text(format!("Page {}", i + 1)), Content::Image { mime: PNG, data: vec![0; 4 << 20] }]).collect();
    let mut wire = Vec::new();
    let info = Info { name: "images", version: "1" };
    info.result(&mut wire, "1", true, &TOOLS[0], ToolResult::content(blocks));
    let mut at = wire.windows(11).position(|w| w == br#""content":["#).unwrap() + 11;
    for i in 1..=4 {
        let prefix = format!(r#"{{"type":"text","text":"Page {i}"}},{{"type":"image","mimeType":"image/png","data":"#);
        assert_eq!(&wire[at..at + prefix.len()], prefix.as_bytes());
        at += prefix.len();
        assert_eq!(wire[at], b'"');
        at += 1;
        let end = at + (4_usize << 20).div_ceil(3) * 4;
        assert!(wire[at..end - 2].iter().all(|&b| b == b'A'));
        assert_eq!(&wire[end - 2..end + 2], b"==\"}");
        at = end + 2;
        if i < 4 { assert_eq!(wire[at], b','); at += 1; }
    }
    assert_eq!(&wire[at..], br#"],"isError":false}}"#);

    wire.clear();
    info.result(&mut wire, "1", true, &TOOLS[0], ToolResult::json(br#"{"ok":true}"#.to_vec()).with_image(PNG, "AA==".into()));
    let wire = std::str::from_utf8(&wire).unwrap();
    assert!(wire.contains(r#"},{"type":"image","mimeType":"image/png","data":"AA=="}],"structuredContent":{"ok":true}"#));
}

const EXACT_MAIN: &str = "---\r\nname: proof\r\ndescription: \"Édit papers\"\r\nlicense: CC0\r\n---\r\n# Tea 🍵\r\n";
const EXACT_ROLE: &str = "Write:\n\tcheck sources.\n";
static BUNDLE_FILES: [SkillFile; 2] = [
    SkillFile { path: "SKILL.md", mime: "text/markdown", text: EXACT_MAIN },
    SkillFile { path: "roles/writer.md", mime: "text/markdown", text: EXACT_ROLE },
];
static BUNDLES: [SkillBundle; 1] = [SkillBundle { name: "proof", description: "Édit papers", files: &BUNDLE_FILES }];

#[test]
fn skill_bundle_advertises_and_reads_exact_files_with_opt_in_cache() {
    let s = server().resources(&STATIC_RESOURCES).skill_bundles(&BUNDLES).skills(&STATIC_SKILLS)
        .skills_cache(3_600_000, CacheScope::Public)
        .protect(Auth { resource: "https://app.example/mcp".into(), authorization_servers: vec![], scopes: vec![], check });
    let auth = &[("authorization", "Bearer good.token-1")];
    let main_uri = "skill://proof/SKILL.md";
    let role_uri = "skill://proof/roles/writer.md";
    let params = r#""uri":"skill://proof/SKILL.md","#;
    let list = modern(&s, "skills/list", "", "", auth);
    let get = modern(&s, "skills/get", "", params, auth);
    let old = post(&s, &[auth[0], ("mcp-protocol-version", "2025-11-25")], r#"{"jsonrpc":"2.0","id":1,"method":"skills/list","params":{}}"#);
    for got in [&list, &get, &old] {
        has(got, 200, &[r#""ttlMs":3600000,"cacheScope":"public""#, main_uri, role_uri,
            r#""digest":"sha256:04a9825c83bbb1a55ec5b547d758f0d19e8588b3f293b17276c08a5e7b5aeee3","size":78"#,
            r#""digest":"sha256:90c667e27e1f600b342c75116ef807972e027526eec9500597eb3201d64ab9df","size":23"#]);
    }
    assert!(list.body.contains(SKILL_URI)); // Generated and exact bundles share the same catalog.
    let resources = modern(&s, "resources/list", "", "", auth);
    has(&resources, 200, &[main_uri, role_uri, r#""name":"proof/roles/writer.md""#, r#""ttlMs":300000,"cacheScope":"private""#]);
    for (uri, text) in [(main_uri, EXACT_MAIN), (role_uri, EXACT_ROLE)] {
        let params = format!(r#""uri":"{uri}","#);
        let g = modern(&s, "resources/read", uri, &params, auth);
        has(&g, 200, &[r#""ttlMs":300000,"cacheScope":"private""#]);
        let r = result(&g.body);
        let Some(Val::Raw(contents)) = r.get("contents") else { unreachable!() };
        let item = json::object(&contents[1..contents.len() - 1]).unwrap();
        assert_eq!(item.str("text"), Some(text));
    }
    has(&modern(&s, "skills/list", "", "", &[]), 401, &[]);
    has(&modern(&s, "skills/get", "", r#""uri":"skill://proof/roles/writer.md","#, auth), 200, &["-32602"]);
    has(&modern(&s, "resources/read", main_uri, r#""uri":"skill://proof/roles/writer.md","#, auth), 400, &["-32020"]);
    has(&modern(&s, "resources/read", role_uri, r#""uri":"skill://proof/roles/writer.md","#, auth), 200, &["check sources"]);
    let private = Server::new("proof", "1", &[]).skill_bundles(&BUNDLES).skills_cache(0, CacheScope::Private);
    has(&modern(&private, "skills/list", "", "", &[]), 200, &[r#""ttlMs":0,"cacheScope":"private""#]);
}

#[test]
fn skill_bundle_refuses_ambiguous_paths_and_duplicate_skills() {
    for path in ["SKILL.md", "roles/../writer.md", "roles//writer.md", "/writer.md", "writer.md#other", "roles/%2e/writer.md"] {
        let files = [SkillFile { path: "SKILL.md", mime: "text/markdown", text: EXACT_MAIN }, SkillFile { path, mime: "text/plain", text: "ignored" }];
        let bundles: &'static [SkillBundle] = Box::leak(Box::new([SkillBundle { name: "proof", description: "proof", files: Box::leak(Box::new(files)) }]));
        assert!(std::panic::catch_unwind(move || server().skill_bundles(bundles)).is_err(), "{path}");
    }
    static NO_MAIN: [SkillBundle; 1] = [SkillBundle { name: "proof", description: "proof", files: &[] }];
    static DUP: [Skill; 1] = [Skill { name: "proof", description: "proof", text: "" }];
    assert!(std::panic::catch_unwind(|| server().skill_bundles(&NO_MAIN)).is_err());
    assert!(std::panic::catch_unwind(|| server().skills(&DUP).skill_bundles(&BUNDLES)).is_err());
    assert!(std::panic::catch_unwind(|| server().skill_bundles(&BUNDLES).skills(&DUP)).is_err());
}

#[test]
fn nested_validation_supports_foundry_versions_and_plans() {
    const VERSION: &str = r#"{"type":"object","additionalProperties":false,"required":["paper","base_version","note"],"properties":{
        "paper":{"type":"string"},"base_version":{"type":"integer"},"note":{"type":"string"},"source":{"type":"string"},
        "edits":{"type":"array","items":{"type":"object","additionalProperties":false,"required":["old","new"],"properties":{"old":{"type":"string"},"new":{"type":"string"}}}},
        "references":{"type":"array","items":{"type":"object","additionalProperties":false,"required":["key","csl"],"properties":{"key":{"type":"string"},"csl":{"type":"object","additionalProperties":true},"source_url":{"type":"string"}}}}
    }}"#;
    const PLAN: &str = r##"{"type":"object","additionalProperties":false,"required":["paper","base_version","note","phases"],"properties":{
        "paper":{"type":"string"},"base_version":{"type":"integer"},"note":{"type":"string"},"due":{"type":"string"},
        "phases":{"type":"array","items":{"type":"object","additionalProperties":false,"required":["title","why","tasks"],"properties":{
            "title":{"type":"string"},"why":{"type":"string"},"tasks":{"type":"array","items":{"$ref":"#/$defs/task"}}
        }}}
    },"$defs":{"task":{"type":"object","additionalProperties":false,"required":["text","done"],"properties":{
        "id":{"type":"string"},"text":{"type":"string"},"done":{"type":"boolean"},"who":{"type":"string"},"section":{"type":"string"},"quote":{"type":"string"},"note":{"type":"string"},"result":{"type":"string"}
    }}}}"##;
    const TOOL: Tool = Tool { name: "save_version", title: "", description: "", input: VERSION, output: None, hints: Hints::WRITE, streams: false,
        run: |_| Box::pin(async { ToolResult::text("ran") }) };
    static TOOLS: [Tool; 2] = [TOOL, Tool { name: "save_plan", input: PLAN, ..TOOL }];
    let s = Server::new_nested("foundry", "1", &TOOLS);
    let csl = r#"{"title":"A paper","type":"article","arbitrary-key":{"x":[1,null,{"new-field":true}]}}"#;
    let edits = r#"{"old":"one","new":"two"}"#;
    let version = format!(r#"{{"paper":"tea","base_version":0,"note":"fix","edits":[{edits}],"references":[{{"key":"r","csl":{csl}}}]}}"#);
    let plan = r#"{"paper":"tea","base_version":0,"note":"plan","phases":[{"title":"Check","why":"To verify claims","tasks":[{"text":"Reread sources","done":false,"who":"agent"}]}]}"#;
    let call = |tool: &str, args: &str| legacy(&s, "tools/call", &format!(r#"{{"name":"{tool}","arguments":{args}}}"#));
    for (tool, args) in [("save_version", version.as_str()), ("save_plan", plan)] {
        has(&call(tool, args), 200, &[r#""text":"ran""#, r#""isError":false"#]);
    }
    for (tool, args, path) in [
        ("save_version", version.replace(r#""old":"one""#, r#""oops":true,"old":"one""#), "/edits/0/oops"),
        ("save_version", version.replace(r#""key":"r""#, r#""oops":true,"key":"r""#), "/references/0/oops"),
        ("save_version", version.replace(r#""paper":"tea""#, r#""oops":true,"paper":"tea""#), "oops"),
        ("save_plan", plan.replace(r#""title":"Check""#, r#""oops":true,"title":"Check""#), "/phases/0/oops"),
        ("save_plan", plan.replace(r#""done":false"#, r#""oops":true,"done":false"#), "/phases/0/tasks/0/oops"),
        ("save_plan", plan.replace(r#""done":false"#, r#""done":"false""#), "/phases/0/tasks/0/done"),
    ] {
        has(&call(tool, &args), 200, &[r#""isError":true"#, path]);
    }
}

#[cfg(feature = "upload")]
#[test]
fn twelve_mib_mcp_body_does_not_raise_other_routes_limits() {
    use mote::{rt, upload};
    use std::{io::{Read, Write}, net::{TcpListener, TcpStream}, sync::LazyLock, time::Duration};
    const MCP_MAX: usize = 12 << 20;
    const OTHER_MAX: usize = 1 << 20;
    static SERVER: LazyLock<Server> = LazyLock::new(server);
    fn take(r: &Req<'_>) -> upload::Take {
        if r.path == "/mcp" && r.method == "POST" { upload::Take::Stream(MCP_MAX as u64) } else { upload::Take::Whole(OTHER_MAX) }
    }
    async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply {
        match r.path {
            "/mcp" => SERVER.handle_upload(r, c, MCP_MAX).await,
            "/stop" => { rt::stop(); Reply { status: 204, ctype: "", extra: "", body: Body::Out } }
            _ => panic!("oversized request reached the handler"),
        }
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    let serve = std::thread::spawn(move || rt::run(async move { upload::serve_on(listener, Default::default(), take, &route).await.unwrap(); }));
    let request = |path, len, data: Option<&[u8]>| {
        let mut s = TcpStream::connect(at).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        s.set_write_timeout(Some(Duration::from_secs(1))).unwrap();
        write!(s, "POST {path} HTTP/1.1\r\nHost: local\r\nConnection: close\r\nContent-Type: application/json\r\nAccept: */*\r\nMCP-Protocol-Version: 2025-11-25\r\nContent-Length: {len}\r\n\r\n").unwrap();
        if let Some(data) = data { s.write_all(data).unwrap(); }
        let mut status = [0; 12];
        s.read_exact(&mut status).unwrap();
        status
    };
    let ping = br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    let mut body = vec![b' '; MCP_MAX];
    body[..ping.len()].copy_from_slice(ping);
    assert_eq!(&request("/mcp", MCP_MAX, Some(&body)), b"HTTP/1.1 200");
    assert_eq!(&request("/mcp", MCP_MAX + 1, None), b"HTTP/1.1 413");
    assert_eq!(&request("/other", OTHER_MAX + 1, None), b"HTTP/1.1 413");
    assert_eq!(&request("/stop", 0, None), b"HTTP/1.1 204");
    serve.join().unwrap().unwrap();
}

#[derive(Clone, Copy)]
struct Principal { user: &'static str, grant: u32, write: bool }
const READER: Principal = Principal { user: "Alex", grant: 13, write: false };
const WRITER: Principal = Principal { write: true, ..READER };

fn typed_check(token: String) -> Checking<Principal> {
    Box::pin(async move { match token.as_str() {
        "writer" => Check::Allow(WRITER),
        "reader" => Check::Allow(READER),
        "suspended" => Check::Reply { status: 403, content_type: "application/problem+json", body: br#"{"error":"agents_suspended"}"#.to_vec() },
        _ => Check::Invalid,
    } })
}

static TYPED_TOOLS: [Tool<Principal>; 2] = {
    const TOOL: Tool<Principal> = Tool {
        name: "write", title: "Write", description: "", input: r#"{"type":"object"}"#, output: None, hints: Hints::WRITE, streams: false,
        run: |call| Box::pin(async move {
            let who = call.subject.unwrap();
            ToolResult::json(format!(r#"{{"user":"{}","grant":{}}}"#, who.user, who.grant).into_bytes()).with_image("image/png", "YWJjAA==".into())
        }),
    };
    [TOOL, Tool { name: "read", title: "Read", hints: Hints::READ, ..TOOL }]
};

fn typed_server() -> Server<Principal> {
    Server::new_typed("typed", "1", &TYPED_TOOLS).allow_origin("https://app.example").protect(Auth {
        resource: "https://app.example/mcp".into(), authorization_servers: vec![], scopes: vec![], check: typed_check,
    })
}

#[test]
fn stdio_respects_typed_policy_and_catalog_refusals() {
    let s = Server::new_typed("typed", "1", &TYPED_TOOLS)
        .tool_policy(|who, _, _| who.ok_or(ToolDenied::Unknown).map(|_| ()))
        .dynamic_resources(&[], &[], |who, _| Box::pin(async move {
            assert!(who.is_none());
            Err(CatalogError::PermissionDenied("no grant".into()))
        }));
    let line = |method, extra| String::from_utf8(now(s.stdio_line(request(method, MODERN, extra).as_bytes())).unwrap()).unwrap();
    assert!(line("tools/list", "").contains(r#""tools":[]"#));
    assert!(line("tools/call", r#""name":"write","#).contains("Unknown tool: write"));
    assert!(line("resources/read", r#""uri":"guide:/home","#).contains("no grant"));
}

#[test]
fn typed_callers_apply_policy_before_arguments_and_can_return_image_content() {
    let full = typed_server().tool_policy(|p, t, action| match (p, t.hints.read_only, action) {
        (Some(p), _, _) if p.write => Ok(()),
        (Some(_), true, _) => Ok(()),
        (_, _, ToolRequest::List) => Err(ToolDenied::Unknown),
        _ => Err(ToolDenied::Message("grant write scope to use this tool".into())),
    });
    let readonly = typed_server().tool_policy(|_, t, _| if t.hints.read_only { Ok(()) } else { Err(ToolDenied::Unknown) });
    let reader = [("authorization", "Bearer reader")];
    let writer = [("authorization", "Bearer writer")];
    for (s, headers) in [(&full, &reader), (&readonly, &writer)] {
        let g = modern(s, "tools/list", "", "", headers);
        has(&g, 200, &[r#""tools":[{"name":"read""#, r#""cacheScope":"private""#]);
        assert!(!g.body.contains(r#""name":"write""#));
    }
    has(&modern(&full, "tools/list", "", "", &writer), 200, &[r#""name":"write""#, r#""name":"read""#]);
    let bad_write = r#""name":"write","arguments":{"unknown":true},"#;
    has(&modern(&full, "tools/call", "write", bad_write, &reader), 200, &["grant write scope", r#""isError":true"#]);
    let hidden = modern(&readonly, "tools/call", "write", bad_write, &writer);
    has(&hidden, 200, &["Unknown tool: write", "-32602"]);
    assert!(!hidden.body.contains("unknown argument"));
    let g = modern(&full, "tools/call", "write", r#""name":"write","#, &writer);
    has(&g, 200, &[r#""structuredContent":{"user":"Alex","grant":13}"#, r#"{"type":"image","mimeType":"image/png","data":"YWJjAA=="}"#]);
    let open = Server::new_typed("typed", "1", &TYPED_TOOLS);
    let headers = [BASE[0], BASE[1], ("mcp-protocol-version", MODERN), ("mcp-method", "tools/list")];
    let body = request("tools/list", MODERN, "");
    has(&send_as(&open, "POST", "/api/mcp", &headers, &body, Some(WRITER)), 200, &[r#""cacheScope":"private""#]);
    has(&modern(&full, "tools/list", "", "", &[("authorization", "Bearer suspended")]), 403, &["agents_suspended"]);
}

#[test]
fn authenticated_http_route_checks_origin_and_does_not_require_a_bearer_token() {
    use mote::{http, rt};
    use std::{io::{Read, Write}, net::{TcpListener, TcpStream}, sync::LazyLock, time::Duration};
    static SERVER: LazyLock<Server<Principal>> = LazyLock::new(typed_server);
    async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply {
        if r.path == "/api/mcp" { SERVER.handle_authenticated(r, c, WRITER).await } else { SERVER.handle(r, c).await }
    }
    let listener = TcpListener::bind(mote::test::address()).unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || rt::run(async move { http::serve_on(listener, Default::default(), &route).await.unwrap() }).unwrap());
    let req = |path, headers| {
        let mut s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"read"}}"#;
        write!(s, "POST {path} HTTP/1.1\r\nHost: local\r\nConnection: close\r\nContent-Type: application/json\r\nAccept: */*\r\nMCP-Protocol-Version: 2025-11-25\r\n{headers}Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        let mut reply = String::new();
        s.read_to_string(&mut reply).unwrap();
        reply
    };
    let ok = req("/api/mcp", "Origin: https://app.example\r\n");
    assert!(ok.starts_with("HTTP/1.1 200") && ok.contains(r#""structuredContent":{"user":"Alex","grant":13}"#), "{ok}");
    let blocked = req("/api/mcp", "Origin: https://other.example\r\n");
    assert!(blocked.starts_with("HTTP/1.1 403") && blocked.contains("origin not allowed"), "{blocked}");
    assert!(req("/mcp", "").starts_with("HTTP/1.1 401"));
    let suspended = req("/mcp", "Authorization: Bearer suspended\r\n");
    assert!(suspended.starts_with("HTTP/1.1 403") && suspended.to_ascii_lowercase().contains("content-type: application/problem+json\r\n") && suspended.ends_with(r#"{"error":"agents_suspended"}"#), "{suspended}");
}

#[test]
fn older_handshake_clients_need_no_session_or_version_header() {
    let s = server().legacy_versions();
    let rpc = |method: &str, params: &str| format!(r#"{{"jsonrpc":"2.0","id":1,"method":"{method}","params":{params}}}"#);
    for v in ["2025-03-26", "2024-11-05"] {
        has(&post(&s, &[], &rpc("initialize", &format!(r#"{{"protocolVersion":"{v}"}}"#))), 200, &[&format!(r#""protocolVersion":"{v}""#)]);
        for h in [&[][..], &[("mcp-protocol-version", v)][..]] { has(&post(&s, h, &rpc("tools/list", "{}")), 200, &[r#""name":"echo""#]); }
    }
    has(&modern(&s, "server/discover", "", "", &[]), 200, &[r#""2025-03-26","2024-11-05""#]);
    has(&post(&s, &[("mcp-protocol-version", "2000-01-01")], &rpc("tools/list", "{}")), 400, &["unsupported", "2025-03-26"]);
    has(&post(&s, &[], &format!("[{}]", rpc("ping", "{}"))), 400, &["invalid request"]);
}

#[test]
fn prompt_and_dynamic_resource_callbacks_receive_the_caller() {
    static PROMPTS: [Prompt<Principal>; 1] = [Prompt { name: "guide", description: "Read the guide", get: |p, args| {
        assert_eq!(json::object(args).unwrap().str("topic"), Some("ledger"));
        Ok(format!("Guide for {}", p.unwrap().user))
    } }];
    static ENTRIES: [ResourceInfo; 1] = [ResourceInfo { uri: "guide:/home", name: "Guide", description: "Home", mime: "text/plain" }];
    static TEMPLATES: [ResourceTemplate; 1] = [ResourceTemplate { uri_template: "guide:/reports/{id}", name: "Report", description: "", mime: "text/plain" }];
    fn read<'a>(who: Option<&'a Principal>, uri: &'a str) -> Reading<'a> {
        Box::pin(async move {
            let who = who.unwrap();
            match uri {
                "guide:/home" => Ok(ResourceText { mime: "text/plain", text: format!("Home for {}", who.user).into_bytes() }),
                "guide:/reports/13" if who.write && who.grant == 13 => Ok(ResourceText { mime: "text/plain", text: b"report contents".to_vec() }),
                "guide:/reports/13" => Err(CatalogError::PermissionDenied("write grant needed".into())),
                "guide:/failure" => Err(CatalogError::Failed("read failed".into())),
                _ => Err(CatalogError::NotFound),
            }
        })
    }
    let s = typed_server().prompts(&PROMPTS).dynamic_resources(&ENTRIES, &TEMPLATES, read).resources(&STATIC_RESOURCES);
    let reader = [("authorization", "Bearer reader")];
    let writer = [("authorization", "Bearer writer")];
    has(&modern(&s, "server/discover", "", "", &reader), 200, &[r#""prompts":{},"resources":{}"#, r#""cacheScope":"private""#]);
    has(&modern(&s, "prompts/list", "", "", &reader), 200, &[r#""prompts":[{"name":"guide""#]);
    let p = r#""name":"guide","arguments":{"topic":"ledger"},"#;
    has(&modern(&s, "prompts/get", "guide", p, &reader), 200, &[r#""role":"user""#, "Guide for Alex"]);
    has(&modern(&s, "prompts/get", "other", p, &reader), 400, &["-32020"]);
    has(&modern(&s, "prompts/get", "absent", r#""name":"absent","#, &reader), 200, &["Unknown prompt"]);
    has(&modern(&s, "resources/list", "", "", &reader), 200, &["guide:/home", "guide:/tea%20notes"]);
    has(&modern(&s, "resources/templates/list", "", "", &reader), 200, &[r#""uriTemplate":"guide:/reports/{id}""#]);
    let read = |uri, h: &[(&str, &str)]| modern(&s, "resources/read", uri, &format!(r#""uri":"{uri}","#), h);
    has(&read("guide:/home", &reader), 200, &["Home for Alex"]);
    let report = read("guide:/reports/13", &writer);
    has(&report, 200, &["report contents"]);
    assert!(!report.body.contains("ttlMs"));
    has(&read("guide:/reports/13", &reader), 200, &["-32003", "write grant needed"]);
    has(&read("guide:/reports/14", &reader), 200, &["-32002", "Resource not found"]);
    has(&read("guide:/failure", &reader), 200, &["-32603", "read failed"]);
    has(&read("guide:/home", &[]), 401, &[]);
}

#[test]
fn nested_schema_reports_paths_and_passes_amount_spelling_through() {
    static EXACT: [Tool; 1] = [Tool { name: "exact", title: "", description: "", output: None, hints: Hints::READ, streams: false,
        input: r##"{"type":"object","properties":{"rows":{"type":"array","items":{"$ref":"#/$defs/row"}},"extras":{"type":"object","additionalProperties":{"type":["integer","null"]}}},"required":["rows"],"additionalProperties":false,"$defs":{"row":{"type":"object","properties":{"kind":{"enum":["credit",{"key":[1,null],"ok":true}]},"amount":{"type":"number"}},"required":["amount","kind"],"additionalProperties":false}}}"##,
        run: |c| Box::pin(async move { ToolResult::json(c.args.raw().as_bytes().to_vec()) }),
    }];
    let s = Server::new_nested("exact", "1", &EXACT);
    let invoke = |args: &str| legacy(&s, "tools/call", &format!(r#"{{"name":"exact","arguments":{args}}}"#));
    let good = r#"{"rows":[{"kind":"credit","amount":12345678901234567890123456.12345000e-2},{"kind":{"ok":true,"key":[10e-1,null]},"amount":-0.00}],"extras":{"old":null,"whole":1.0,"big":1000000000000000000000000,"exp":1e999999999999999999999999}}"#;
    let g = invoke(good);
    has(&g, 200, &[r#""isError":false"#, good]);
    for (input, message) in [
        (r#"{"rows":[{"kind":"debit","amount":1}]}"#, "arguments/rows/0/kind must be one of"),
        (r#"{"rows":[{"kind":"credit","amount":"1"}]}"#, "arguments/rows/0/amount must be number"),
        (r#"{"rows":[{"amount":1}]}"#, "arguments/rows/0 is missing required property"),
        (r#"{"rows":[{"amount":1,"amount":2}]}"#, "arguments/rows/0 must be an object without repeated names"),
        (r#"{"rows":[{"amount":1,"kind":"credit","x~/y":5}]}"#, "arguments/rows/0/x~0~1y is not an allowed property"),
        (r#"{"rows":[],"extras":{"x":1.1}}"#, "arguments/extras/x must be integer or null"),
        (r#"{"rows":[],"x":true}"#, "arguments/x is not an allowed property"),
    ] { has(&invoke(input), 200, &[message, r#""isError":true"#]); }
}

#[test]
fn nested_schema_references_must_resolve_and_recursive_edges_must_consume_input() {
    for bad in [
        r##"{"type":"object","$ref":"#/$defs/missing"}"##,
        r##"{"type":"object","$ref":"#/properties/x"}"##,
        r##"{"type":"object","$ref":"#/$defs/a","$defs":{"a":{"$ref":"#/$defs/b"},"b":{"$ref":"#/$defs/a"}}}"##,
        r#"{"type":"object","properties":{"x":{"items":[]}}}"#,
    ] { assert!(nested::Schema::read(bad).is_none(), "{bad}"); }
    let schema = nested::Schema::read(r##"{"type":"object","$ref":"#/$defs/a~1b","$defs":{"a/b":{"type":"object","properties":{"next":{"$ref":"#/$defs/a~1b"},"mark":{"type":"boolean"}},"additionalProperties":false}}}"##).unwrap();
    assert!(schema.check(r#"{"next":{"next":{},"mark":true}}"#).is_ok());
    assert_eq!(schema.check(r#"{"next":{"next":{"mark":1}}}"#).unwrap_err(), "arguments/next/next/mark must be boolean");
}

#[test]
fn stdio_and_http_share_image_and_skill_replies() {
    use mote::{client, http, rt};
    use std::{net::TcpListener, sync::LazyLock};

    static TOOLS: [Tool; 1] = [Tool { name: "page", title: "", description: "", input: r#"{"type":"object"}"#,
        output: None, hints: Hints::READ, streams: false, run: |_| Box::pin(async {
            ToolResult::content(vec![Content::Text("One\npage".into()),
                Content::Image { mime: "image/png", data: vec![0x89, b'P', b'N', b'G'] },
                Content::Text("End".into())])
        }) }];
    static SERVER: LazyLock<Server> = LazyLock::new(|| Server::new("parity", "1", &TOOLS)
        .skill_bundles(&BUNDLES).skills_cache(3_600_000, CacheScope::Public));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    rt::run(async move {
        rt::spawn(async move {
            http::serve_on(listener, Default::default(), &async |r, c| SERVER.handle(r, c).await).await.unwrap();
        });
        for (method, name, args, expected) in [
            ("tools/call", "page", r#""name":"page","#, "iVBORw=="),
            ("resources/read", "skill://proof/roles/writer.md", r#""uri":"skill://proof/roles/writer.md","#, "check sources"),
            ("skills/get", "", r#""uri":"skill://proof/SKILL.md","#, r#""ttlMs":3600000,"cacheScope":"public""#),
        ] {
            let body = request(method, MODERN, args);
            let line = SERVER.stdio_line(body.as_bytes()).await.unwrap();
            let head = format!("POST /mcp HTTP/1.1\r\nHost: local\r\nConnection: close\r\nContent-Type: application/json\r\nAccept: */*\r\nMCP-Protocol-Version: {MODERN}\r\nMcp-Method: {method}\r\nMcp-Name: {name}\r\nContent-Length: {}\r\n\r\n", body.len());
            let io = rt::Io::connect(addr).await.unwrap();
            let mut response = client::send_with(io, head.as_bytes(), body.as_bytes()).await.unwrap();
            assert_eq!(response.status, 200);
            let mut received = Vec::new();
            while let Some(piece) = response.next().await.unwrap() { received.extend_from_slice(piece); }
            assert_eq!(line.strip_suffix(b"\n"), Some(received.as_slice()), "{method}");
            assert!(std::str::from_utf8(&received).unwrap().contains(expected), "{method}");
        }
        rt::stop();
    }).unwrap();
}

#[test]
fn origin_predicate_replaces_the_allow_list() {
    let s = server().origins(|o| o == "https://pages.example");
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":null}"#;
    let call = |origin: Option<&str>| {
        let mut h = vec![("mcp-protocol-version", "2025-11-25")];
        if let Some(o) = origin { h.push(("origin", o)) }
        post(&s, &h, body)
    };
    for origin in [None, Some("https://pages.example")] { has(&call(origin), 200, &[r#""name":"echo""#]); }
    for origin in ["https://app.example", "https://pages.example.evil", "null"] { has(&call(Some(origin)), 403, &["origin not allowed"]); }
    let listed = call(None);
    assert!(listed.body.contains(r#""name":"echo","title":"Echo""#));
    assert!(listed.body.contains(r#""name":"liar","description":"#));
}

#[test]
fn null_arguments_run_with_the_tool_name() {
    static NAMED: [Tool; 2] = {
        const TOOL: Tool = Tool { name: "plain", title: "", description: "", input: r#"{"type":"object"}"#, output: None,
            hints: Hints::READ, streams: false, run: |call| Box::pin(async move {
                assert_eq!(call.args.raw(), "{}");
                ToolResult::text(call.tool)
            }) };
        [TOOL, Tool { name: "stream", streams: true, ..TOOL }]
    };
    let s = Server::new("named", "1", &NAMED);
    let line = br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"plain","arguments":null}}"#;
    assert!(String::from_utf8(now(s.stdio_line(line)).unwrap()).unwrap().contains(r#""text":"plain""#));
    has(&legacy(&s, "tools/call", r#"{"name":"plain","arguments":null}"#), 200, &[r#""text":"plain""#]);
    let (ok, event) = stream(legacy(&s, "tools/call", r#"{"name":"stream","arguments":null}"#), false);
    assert!(ok.is_ok() && event.contains(r#""text":"stream""#), "{event}");
    has(&legacy(&s, "tools/call", "null"), 200, &["name is required"]);
}

#[test]
fn large_arguments_and_nested_objects_are_accepted_but_duplicate_keys_are_not() {
    use std::fmt::Write;
    static WIDE: [Tool; 1] = [Tool { name: "wide", title: "", description: "",
        input: r#"{"type":"object","properties":{"cells":{"type":"object","additionalProperties":{"type":"string"}}},"additionalProperties":true}"#,
        output: None, hints: Hints::READ, streams: false,
        run: |c| Box::pin(async move {
            assert_eq!(c.args.str("str"), Some("abc".into()));
            assert_eq!(c.args.int("index"), Some(7));
            assert_eq!(c.args.bool("ready"), Some(true));
            ToolResult::text("ran")
        }),
    }];
    let mut fields = String::new();
    let text = "x".repeat(110);
    for i in (0..100_000).rev() {
        if !fields.is_empty() { fields.push(','); }
        write!(fields, r#""cell{i:05}":"{text}""#).unwrap();
    }
    assert!(fields.len() >= 12_000_000);
    let mut object = format!("{{{fields}}}");
    assert_eq!(json::arguments(&object).unwrap().members().count(), 100_000);
    object.pop();
    object.push_str(r#", "\u0063ell99999":null}"#);
    assert!(json::arguments(&object).is_none());

    let s = Server::new("wide", "1", &WIDE);
    let nested = Server::new_nested("wide", "1", &WIDE);
    let call = |s: &Server, args: &str| legacy(s, "tools/call", &format!(r#"{{"name":"wide","arguments":{args}}}"#));
    let fields = (0..1000).rev().map(|i| format!(r#""cell{i}":"x""#)).collect::<Vec<_>>().join(",");
    for s in [&s, &nested] {
        for fields in [fields.clone(), format!(r#""cells":{{{fields}}}"#)] {
            has(&call(s, &format!(r#"{{{fields},"str":"abc","index":7,"ready":true}}"#)), 200, &[r#""text":"ran""#]);
        }
        for args in [format!(r#"{{{fields},"\u0063ell999":null}}"#), r#"{"ignored":[{"k":1,"\u006b":2}]}"#.into()] {
            has(&call(s, &args), 200, &["without repeated names"]);
        }
    }
    has(&call(&nested, &format!(r#"{{"cells":{{{fields},"\u0063ell999":"again"}}}}"#)), 200, &["arguments/cells must be an object without repeated names"]);
}

#[test]
fn unchecked_tools_word_their_own_errors_and_failures_keep_their_structure() {
    static OWN: [Tool; 1] = [Tool { name: "own", title: "", description: "", input: r#"{"type":"object","properties":{"n":{"type":"integer"}},"required":["n"],"additionalProperties":false}"#,
        output: Some(r#"{"type":"object"}"#), hints: Hints::READ, streams: false,
        run: |c| Box::pin(async move { ToolResult::json(format!("{{\"got\":{}}}", c.args.raw()).into_bytes()).failed() }) }];
    let call = r#"{"name":"own","arguments":{"n":"x","other":[1]}}"#;
    let got = legacy(&Server::<String>::new_unchecked("t", "1", &OWN), "tools/call", call);
    has(&got, 200, &[r#""structuredContent":{"got":{"n":"x","other":[1]}},"isError":true"#, r#""text":"{\"got\":"#]);
    has(&legacy(&Server::new("t", "1", &OWN), "tools/call", call), 200, &["unknown argument"]);
    let twice = r#"{"name":"own","arguments":{"n":1,"n":2}}"#;
    has(&legacy(&Server::<String>::new_unchecked("t", "1", &OWN), "tools/call", twice), 200, &["-32602"]);
}

#[test]
fn a_skill_can_be_listed_as_one_resource() {
    let s = Server::new("proof", "1", &[]).list_skills_once().skill_bundles(&BUNDLES);
    let list = modern(&s, "resources/list", "", "", &[]);
    has(&list, 200, &[r#""uri":"skill://proof/SKILL.md""#, r#""name":"proof","description":"#]);
    assert!(!list.body.contains("roles/writer.md"));
    has(&modern(&s, "resources/read", "skill://proof/roles/writer.md", r#""uri":"skill://proof/roles/writer.md","#, &[]), 200, &["check sources"]);
}

#[test]
fn a_call_that_writes_is_dropped_on_disconnect_only_if_the_server_says_so() {
    use mote::rt;
    use std::{io::Write, net::{TcpListener, TcpStream}, sync::{LazyLock, atomic::{AtomicUsize, Ordering::SeqCst}}, time::Duration};
    static STARTED: AtomicUsize = AtomicUsize::new(0);
    static DROPPED: AtomicUsize = AtomicUsize::new(0);
    static ENDED: AtomicUsize = AtomicUsize::new(0);
    static FINISH: AtomicUsize = AtomicUsize::new(0);
    struct Dropped;
    impl Drop for Dropped { fn drop(&mut self) { DROPPED.fetch_add(1, SeqCst); } }
    static SLOW: [Tool; 1] = [Tool { name: "slow", title: "", description: "", input: r#"{"type":"object"}"#, output: None, hints: Hints::WRITE, streams: false,
        run: |_| Box::pin(async {
            let _dropped = Dropped;
            STARTED.fetch_add(1, SeqCst);
            while FINISH.load(SeqCst) == 0 { rt::sleep(Duration::from_millis(1)).await }
            ENDED.fetch_add(1, SeqCst);
            ToolResult::text("done")
        }) }];
    static KEEPS: LazyLock<Server> = LazyLock::new(|| Server::new("t", "1", &SLOW));
    static DROPS: LazyLock<Server> = LazyLock::new(|| Server::new("t", "1", &SLOW).drop_calls_on_disconnect());
    async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply { if r.path == "/keeps" { KEEPS.handle(r, c).await } else { DROPS.handle(r, c).await } }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    let serve = std::thread::spawn(move || rt::run(async move {
        rt::spawn(async { while DROPPED.load(SeqCst) < 2 { rt::sleep(Duration::from_millis(5)).await } rt::stop() });
        mote::http::serve_on(listener, Default::default(), &route).await.unwrap();
    }));
    let until = |count: &AtomicUsize, n| { for _ in 0..1000 { if count.load(SeqCst) >= n { return } std::thread::sleep(Duration::from_millis(5)) } panic!("still waiting") };
    for (i, path) in ["/keeps", "/drops"].into_iter().enumerate() {
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"slow"}}"#;
        let mut s = TcpStream::connect(at).unwrap();
        write!(s, "POST {path} HTTP/1.1\r\nHost: local\r\nContent-Type: application/json\r\nAccept: */*\r\nMCP-Protocol-Version: 2025-11-25\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        until(&STARTED, i + 1);
        drop(s);
    }
    // The second client left last, so once its call is gone the first had its chance to be dropped too.
    until(&DROPPED, 1);
    assert_eq!(ENDED.load(SeqCst), 0);
    FINISH.store(1, SeqCst);
    until(&ENDED, 1);
    serve.join().unwrap().unwrap();
}

#[test]
fn an_unknown_name_reaches_the_tool_set_for_it_and_lists_state_their_time() {
    static OTHER: Tool = Tool { name: "unknown", title: "", description: "", input: r#"{"type":"object"}"#, output: None, hints: Hints::READ, streams: false,
        run: |c| Box::pin(async move { ToolResult::error(format!("use tools/list {}", c.args.raw())) }) };
    let s = server().unknown_tool(&OTHER).cache_time(0).tool_policy(|_, _, _| Ok(()));
    has(&legacy(&s, "tools/call", r#"{"name":"nope","arguments":{"a":1}}"#), 200, &[r#"use tools/list {\"a\":1}"#, r#""isError":true"#]);
    has(&legacy(&s, "tools/call", r#"{"name":"echo","arguments":{"a":1}}"#), 200, &["unknown argument"]);
    let hides = server().unknown_tool(&OTHER).tool_policy(|_, _, _| Err(ToolDenied::Unknown));
    let (hidden, missing) = (legacy(&hides, "tools/call", r#"{"name":"echo"}"#), legacy(&hides, "tools/call", r#"{"name":"nope"}"#));
    has(&hidden, 200, &["use tools/list {}"]);
    assert_eq!(hidden.body, missing.body);
    let list = modern(&s, "tools/list", "", "", &[]);
    has(&list, 200, &[r#""ttlMs":0,"cacheScope":"private""#]);
    assert!(!list.body.contains(r#""name":"unknown""#));
    has(&modern(&server(), "tools/list", "", "", &[]), 200, &[r#""ttlMs":300000,"cacheScope":"public""#]);
    has(&legacy(&server(), "tools/call", r#"{"name":"nope"}"#), 200, &["Unknown tool: nope", "-32602"]);
}
