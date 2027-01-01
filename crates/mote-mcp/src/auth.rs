//! Bearer tokens: the challenge (RFC 6750) and the protected resource metadata (RFC 9728).
use mote::json as j;
use std::{future::Future, pin::Pin};

/// What the app's token check decided.
pub enum Check<P = String> {
    /// The token is good; the caller reaches the tool as `Call::subject`.
    Allow(P),
    /// Unknown, expired, revoked or issued for another service: 401.
    Invalid,
    /// Good token without the scope this server needs: 403.
    Forbidden,
    /// Good token, too many requests: 429, with the seconds after which to try again.
    Limited(u32),
    /// The check itself failed (database down): 503.
    Unavailable,
    /// A refusal with an app-defined HTTP body and content type.
    Reply { status: u16, content_type: &'static str, body: Vec<u8> },
}
pub type Checking<P = String> = Pin<Box<dyn Future<Output = Check<P>>>>;

pub struct Auth<P = String> {
    /// Public URL of the MCP endpoint, for example `https://app.example.com/mcp`.
    pub resource: String,
    /// Issuer URLs of the authorization servers that give out tokens for `resource`.
    pub authorization_servers: Vec<String>,
    pub scopes: Vec<String>,
    /// MUST accept only tokens issued for `resource` (the audience check).
    pub check: fn(String) -> Checking<P>,
}

pub(crate) struct Guard<P> { pub path: String, pub metadata: Vec<u8>, pub challenge: String, pub check: fn(String) -> Checking<P> }

/// Fit to stand inside a quoted header parameter.
fn plain(s: &str) -> bool { !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\') }

fn list(o: &mut Vec<u8>, name: &str, items: &[String]) {
    if items.is_empty() { return }
    o.extend_from_slice(b",\""); o.extend_from_slice(name.as_bytes()); o.extend_from_slice(b"\":");
    for (i, s) in items.iter().enumerate() { o.push(if i == 0 { b'[' } else { b',' }); j::str(o, s.as_bytes()) }
    o.push(b']');
}

impl<P> Guard<P> {
    pub fn new(a: Auth<P>, name: &str) -> Self {
        let (scheme, rest) = a.resource.split_once("://").unwrap_or(("", ""));
        assert!(matches!(scheme, "https" | "http") && plain(rest) && !rest.contains(['?', '#']), "mcp: resource must be an http(s) URL without query or fragment");
        assert!(a.scopes.iter().all(|s| plain(s)), "mcp: a scope has a space, quote or control character");
        let (host, path) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
        let well_known = format!("/.well-known/oauth-protected-resource{}", if path == "/" { "" } else { path });
        let mut m = b"{\"resource\":".to_vec();
        j::str(&mut m, a.resource.as_bytes());
        list(&mut m, "authorization_servers", &a.authorization_servers);
        list(&mut m, "scopes_supported", &a.scopes);
        m.extend_from_slice(b",\"bearer_methods_supported\":[\"header\"],\"resource_name\":");
        j::str(&mut m, name.as_bytes());
        m.push(b'}');
        let scope = a.scopes.join(" ");
        let mut challenge = format!("Bearer resource_metadata=\"{scheme}://{host}{well_known}\"");
        if !scope.is_empty() { challenge = format!("{challenge}, scope=\"{scope}\"") }
        Guard { path: well_known, metadata: m, challenge, check: a.check }
    }
}

/// The token of an `Authorization: Bearer` header. `Err(true)` when a bearer token was sent but is not one.
pub(crate) fn bearer(header: Option<&str>) -> Result<&str, bool> {
    let (scheme, token) = header.and_then(|h| h.split_once(' ')).ok_or(false)?;
    if !scheme.eq_ignore_ascii_case("bearer") { return Err(false) }
    let token = token.trim();
    let body = token.trim_end_matches('=');
    if body.is_empty() || !body.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b)) { return Err(true) }
    Ok(token)
}

/// Compares secrets in time that depends on the length only, never on where they first differ.
pub fn same_secret(a: &str, b: &str) -> bool {
    a.len() == b.len() && std::hint::black_box(a.bytes().zip(b.bytes()).fold(0, |d, (x, y)| d | (x ^ y))) == 0
}

#[cfg(test)]
#[test]
fn bearer_takes_the_characters_of_rfc_6750() {
    assert_eq!(bearer(Some("bearer aZ09-._~+/==")), Ok("aZ09-._~+/=="));
    for bad in ["Bearer a\x60b", "Bearer a=b", "Bearer é", "Bearer a\"b"] { assert_eq!(bearer(Some(bad)), Err(true), "{bad}"); }
}
