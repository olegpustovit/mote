//! Stateless MCP over Streamable HTTP: JSON-RPC in, JSON out.
use crate::{fail, json, note};
use mote::{http::{Body, Ctx, Reply, Req}, json::{self as j, Val}};
pub async fn handle(r: &Req<'_>, c: &mut Ctx) -> Reply {
    // Browsers send Origin; only the app's own host may call this from a page.
    if let Some(o) = r.header("origin") && o.split_once("://").map(|x| x.1) != r.header("host") { return fail(403, r#"{"error":"origin"}"#) }
    let (mut id, mut method, mut params) = (None, None, None);
    let ok = j::object(r.body, |k, v| { match (k, v) { ("id", Val::Num(n)) => id = Some(n.to_owned()), ("id", Val::Str(s)) => { let mut o = Vec::new(); j::str(&mut o, s.as_bytes()); id = String::from_utf8(o).ok() } ("method", Val::Str(s)) => method = Some(s), ("params", Val::Raw(p)) => params = Some(p), _ => {} } true });
    let (Some(()), Some(method)) = (ok, method) else { return fail(400, r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"parse error"}}"#) };
    let Some(id) = id else { return Reply { status: 202, ctype: "application/json", extra: "", body: Body::Static(b"") } };
    let get = |want: &str| { let mut out = None; j::object(params?.as_bytes(), |k, v| { if k == want && let Val::Str(s) = v { out = Some(s.into_owned()) } true }); out };
    c.out.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":"); c.out.extend_from_slice(id.as_bytes());
    match &*method {
        "initialize" => {
            c.out.extend_from_slice(b",\"result\":{\"protocolVersion\":"); j::str(&mut c.out, get("protocolVersion").unwrap_or_default().as_bytes());
            c.out.extend_from_slice(br#","capabilities":{"tools":{}},"serverInfo":{"name":"notes","version":"0.2.0"}}}"#);
        }
        "ping" => c.out.extend_from_slice(b",\"result\":{}}"),
        "tools/list" => c.out.extend_from_slice(br#","result":{"tools":[{"name":"list_notes","description":"List the 20 newest notes.","inputSchema":{"type":"object","additionalProperties":false},"annotations":{"readOnlyHint":true}}]}}"#),
        "tools/call" if get("name").as_deref() == Some("list_notes") => {
            let mut t = Vec::new();
            let failed = note::write_list(&mut t).await.is_err();
            if failed { t = b"could not read notes".to_vec() }
            c.out.extend_from_slice(b",\"result\":{\"content\":[{\"type\":\"text\",\"text\":"); j::str(&mut c.out, &t);
            c.out.extend_from_slice(if failed { b"}],\"isError\":true}}" } else { b"}]}}" });
        }
        "tools/call" => c.out.extend_from_slice(br#","error":{"code":-32602,"message":"unknown tool"}}"#),
        _ => c.out.extend_from_slice(br#","error":{"code":-32601,"message":"method not found"}}"#),
    }
    json(200)
}
