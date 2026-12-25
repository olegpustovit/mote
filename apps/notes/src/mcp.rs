//! The app's MCP tools, at `/mcp`.
use mote::{log::{self, F}, rt};
use mote_mcp::{Auth, Call, Check, Checking, Hints, Server, Tool, ToolResult, same_secret};
use mote_pg as pg;
use std::{sync::LazyLock, time::Duration};
use crate::note;

static TOOLS: [Tool; 2] = [
    Tool {
        name: "list_notes", title: "List notes", description: "List the 20 newest notes.",
        input: r#"{"type":"object","additionalProperties":false}"#,
        output: Some(r#"{"type":"object","properties":{"notes":{"type":"array"}},"required":["notes"]}"#),
        hints: Hints::READ, streams: false,
        run: |_| Box::pin(list()),
    },
    Tool {
        name: "export_notes", title: "Export notes", description: "The 20 newest notes as Markdown, one at a time, reporting progress.",
        input: r#"{"type":"object","properties":{"pause_ms":{"type":"integer","minimum":0,"maximum":1000,"description":"Wait between notes."}},"additionalProperties":false}"#,
        output: None, hints: Hints::READ, streams: true,
        run: |call| Box::pin(export(call)),
    },
];

fn unreadable(e: &pg::Error) -> ToolResult {
    log::event("error", "tool failed", &[("error", F::S(&e.to_string()))]);
    ToolResult::error("could not read notes")
}

async fn list() -> ToolResult {
    let mut o = b"{\"notes\":".to_vec();
    if let Err(e) = note::write_list(&mut o).await { return unreadable(&e) }
    o.push(b'}');
    ToolResult::json(o)
}

/// A client that hangs up drops the tool's future at its next wait, so cleanup and bookkeeping go in `Drop`.
struct Unfinished(usize);
impl Drop for Unfinished {
    fn drop(&mut self) { log::event("info", "export cancelled", &[("done", F::N(self.0 as i64))]) }
}

async fn export(call: Call) -> ToolResult {
    let pause = call.args.int("pause_ms").unwrap_or(0);
    if !(0..=1000).contains(&pause) { return ToolResult::error("pause_ms must be between 0 and 1000") }
    let mut notes = Vec::new();
    let read = async {
        let text = |v: Option<&[u8]>| String::from_utf8_lossy(v.unwrap_or_default()).into_owned();
        pg::get().await?.query("SELECT title, body FROM notes ORDER BY created_at DESC, id LIMIT 20", &[], |mut r| notes.push((text(r.col()), text(r.col())))).await
    };
    if let Err(e) = read.await { return unreadable(&e) }
    let mut out = String::new();
    let mut unfinished = Unfinished(0);
    for (i, (title, body)) in notes.iter().enumerate() {
        if pause > 0 { rt::sleep(Duration::from_millis(pause as u64)).await }
        // An error also means the client hung up: nobody will read the rest.
        if call.progress.report(i as u64 + 1, notes.len() as u64, title).await.is_err() { return ToolResult::error("cancelled") }
        out.push_str(&format!("## {title}\n\n{body}\n\n"));
        unfinished.0 = i + 1;
    }
    std::mem::forget(unfinished);
    ToolResult::text(out)
}

/// The example accepts one token from the environment. A real app looks its tokens up.
fn check(token: String) -> Checking {
    Box::pin(async move {
        match std::env::var("APP_MCP_TOKEN") { Ok(t) if same_secret(&token, &t) => Check::Allow("owner".into()), _ => Check::Invalid }
    })
}

/// `APP_PUBLIC_URL` lets the app's own pages call; `APP_MCP_TOKEN` closes the endpoint to everyone else.
pub static SERVER: LazyLock<Server> = LazyLock::new(|| {
    let public = std::env::var("APP_PUBLIC_URL").ok().map(|u| u.trim_end_matches('/').to_owned());
    let protected = std::env::var("APP_MCP_TOKEN").is_ok_and(|t| !t.is_empty());
    let mut server = Server::new("notes", "0.2.0", &TOOLS);
    let Some(public) = public else {
        // Refuse to start rather than serve openly when a token was meant to protect the endpoint.
        assert!(!protected, "APP_MCP_TOKEN needs APP_PUBLIC_URL");
        return server;
    };
    server = server.allow_origin(&public);
    if protected {
        let authorization_servers = std::env::var("APP_OIDC_ISSUER").into_iter().collect();
        server = server.protect(Auth { resource: format!("{public}/mcp"), authorization_servers, scopes: Vec::new(), check });
    }
    server
});
