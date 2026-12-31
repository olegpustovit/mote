//! OAuth authorization server for one MCP resource, with PostgreSQL-backed public clients.
#![forbid(unsafe_code)]
mod input;
mod store;

use crate::{Limit, Proxy, encode::{base64, base64url, percent, secret}};
use input::{Form, Registration, Uri, secret_bytes, secret_shape, verifier};
use mote::{hash::{hmac_sha256, sha256}, http::{Body, Ctx, Reply, Req}, json};
use mote_pg as pg;
use std::{io::Write, sync::Mutex, time::{Duration, Instant}};
use store::{Consent, Tokens};

/// Add this SQL as a new migration. Keep the migration in all builds of the app.
pub const SCHEMA: &str = include_str!("../../oauth.sql");

const METADATA: &str = "/.well-known/oauth-authorization-server";
const AUTH_QUERY_LIMIT: usize = 4096;
const PREFIX_LIMIT: usize = 128;
const ENDPOINTS: [&str; 4] = ["/register", "/authorize", "/token", "/revoke"];
/// How long registration is refused without asking the database again, after the database said that there is no room.
const FULL: Duration = Duration::from_secs(5);
const NO_STORE: &str = "Cache-Control: no-store\r\nPragma: no-cache\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\n";
/// For an address over its limit. It has room for one more registration after six seconds.
const LIMITED: &str = "Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nRetry-After: 6\r\n";
/// For the consent page. With no-referrer, browsers send its form with `Origin: null`. This hides the query from others as well.
const PAGE: &str = "Cache-Control: no-store\r\nPragma: no-cache\r\nReferrer-Policy: same-origin\r\nX-Content-Type-Options: nosniff\r\n";

/// One authorization server at the app's public origin, serving one MCP resource and scope.
pub struct Config {
    /// The public origin (and issuer) without a trailing slash, e.g. https://app.example.com.
    pub public_url: String,
    /// The canonical public MCP URL, including its path if any. This may have a different origin.
    pub resource_url: String,
    pub scope: String,
    pub app_name: String,
    /// A local path such as /auth/login. The server appends an encoded return_to parameter.
    pub login_path: String,
    /// Trusted CSS for the server-rendered consent page. An empty string uses the browser defaults.
    pub consent_css: String,
}

/// A verified MCP access token.
pub struct Identity { pub subject: String, pub client_id: String, pub client_name: String }

/// One connected client, with PostgreSQL timestamps in microseconds since 2000-01-01 UTC.
pub struct Connection<'a> { pub id: &'a str, pub name: &'a str, pub created: i64, pub last_used: Option<i64> }

/// A connection with a redeemed, unexpired grant for this scope. Expiry is the latest
/// grant expiry, not the expiry of a particular access token, in PostgreSQL microseconds.
pub struct ActiveConnection<'a> { pub connection: Connection<'a>, pub expires: i64 }

pub struct OAuth { config: Config, prefix: String, resource_origin_len: usize, style_hash: String, full: Mutex<Option<Instant>>, limit: Option<Box<Limit>> }

fn path(s: &str) -> bool {
    s.starts_with('/') && !s.starts_with("//")
        && s.split('/').skip(1).all(|p| p != "." && p != ".." && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b)))
}

fn reply(status: u16, ctype: &'static str, body: Body) -> Reply { Reply { status, ctype, extra: NO_STORE, body } }
fn error(c: &mut Ctx, status: u16, value: &str) -> Reply {
    c.out.clear();
    c.out.extend_from_slice(b"{\"error\":");
    json::str(&mut c.out, value.as_bytes());
    c.out.push(b'}');
    reply(status, "application/json", Body::Out)
}

fn field(c: &mut Ctx, name: &str, value: &str) {
    c.out.push(b',');
    json::str(&mut c.out, name.as_bytes());
    c.out.push(b':');
    json::str(&mut c.out, value.as_bytes());
}

fn redirect(c: &mut Ctx, to: &str) -> Reply {
    c.header("Location", to);
    reply(303, "text/plain", Body::Static(b""))
}

fn media(r: &Req<'_>, expected: &str) -> bool {
    r.header("content-type").is_some_and(|s| s.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case(expected))
}

fn form(r: &Req<'_>) -> Option<Form> {
    if !r.query.is_empty() || !media(r, "application/x-www-form-urlencoded") || r.body.len() > input::LIMIT { return None }
    Form::parse(std::str::from_utf8(r.body).ok()?)
}

fn credential(c: &mut Ctx, tokens: &Tokens, scope: &str) -> Reply {
    c.out.extend_from_slice(b"{\"token_type\":\"Bearer\",\"expires_in\":");
    json::num(&mut c.out, tokens.seconds, 0);
    field(c, "access_token", &tokens.access);
    if let Some(refresh) = &tokens.refresh { field(c, "refresh_token", refresh); }
    field(c, "scope", scope);
    c.out.push(b'}');
    reply(200, "application/json", Body::Out)
}

fn html(out: &mut Vec<u8>, value: &str) {
    for &b in value.as_bytes() {
        let escaped: &[u8] = match b {
            b'&' => b"&amp;", b'<' => b"&lt;", b'>' => b"&gt;", b'"' => b"&quot;", b'\'' => b"&#39;",
            _ => { out.push(b); continue }
        };
        out.extend_from_slice(escaped);
    }
}

impl OAuth {
    /// Validates public settings at app startup. HTTPS is required except for loopback development.
    pub fn new(config: Config) -> Result<Self, &'static str> {
        let issuer = Uri::parse(&config.public_url).filter(|u| u.web() && u.tail.is_empty()).ok_or("OAuth public_url must be an origin")?;
        let resource = Uri::parse(&config.resource_url).filter(|u| u.web() && !u.tail.contains('?')).ok_or("OAuth resource_url must be an HTTP(S) URL without a query or fragment")?;
        if !issuer.scheme.bytes().all(|b| !b.is_ascii_uppercase()) || !issuer.host.bytes().all(|b| !b.is_ascii_uppercase()) {
            return Err("OAuth public_url must use a lowercase scheme and host")
        }
        if config.scope.is_empty() || !config.scope.bytes().all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\') {
            return Err("OAuth scope must be a single scope token")
        }
        if !path(&config.login_path) || matches!(config.login_path.as_str(), METADATA | "/register" | "/authorize" | "/token" | "/revoke") {
            return Err("OAuth login_path must be a separate local path")
        }
        if config.consent_css.contains('\r') || config.consent_css.to_ascii_lowercase().contains("</style") {
            return Err("OAuth consent_css must be plain CSS with LF line endings")
        }
        let resource_origin_len = config.resource_url.len() - resource.tail.len();
        let style_hash = base64(&sha256(config.consent_css.as_bytes()));
        Ok(Self { config, prefix: String::new(), resource_origin_len, style_hash, full: Mutex::new(None), limit: None })
    }

    /// Mounts protocol endpoints below a local path without changing the issuer or its discovery URL.
    /// Call before serving and use the instance's login continuation validators for this mount.
    pub fn mount(mut self, prefix: &str) -> Result<Self, &'static str> {
        if !prefix.is_empty() && (prefix.len() > PREFIX_LIMIT || !path(prefix)
            || prefix.split('/').skip(1).any(str::is_empty)) {
            return Err("OAuth mount must be an unescaped local path prefix without a trailing slash")
        }
        if ENDPOINTS.iter().any(|route| self.config.login_path.strip_prefix(prefix) == Some(*route)) {
            return Err("OAuth mount collides with login_path")
        }
        self.prefix = prefix.into();
        Ok(self)
    }

    /// Limits registrations to 10 a minute, 5 of them at once, for each visitor's address, in each process. Without it
    /// one address can use up the 100 a minute that everybody shares. See [`Proxy`] for what the proxy has to do.
    pub fn limit_registrations(self, proxy: Proxy) -> Self { Self { limit: Some(Box::new(Limit::new(10, 5, proxy))), ..self } }

    /// Validates the decoded return_to value passed to the app's login flow. Use the same
    /// check before persisting it and before putting it in the sign-in callback's Location header.
    pub fn return_to(value: &str) -> Option<&str> {
        Self::return_after("", value)
    }

    /// Validates a decoded login continuation for this server's configured mount.
    pub fn mounted_return_to<'a>(&self, value: &'a str) -> Option<&'a str> { Self::return_after(&self.prefix, value) }

    fn return_after<'a>(prefix: &str, value: &'a str) -> Option<&'a str> {
        let query = value.strip_prefix(prefix)?.strip_prefix("/authorize?")?;
        (query.len() <= AUTH_QUERY_LIMIT && input::uri_chars(query) && Form::parse(query).is_some()).then_some(value)
    }

    /// Reads and validates the return_to parameter on the app's login route.
    pub fn login_return(query: &str) -> Option<String> {
        Self::login_return_after("", query)
    }

    /// Extracts the login continuation for this server's configured mount.
    pub fn mounted_login_return(&self, query: &str) -> Option<String> { Self::login_return_after(&self.prefix, query) }

    fn login_return_after(prefix: &str, query: &str) -> Option<String> {
        // The authorization query can expand to three times its size when nested in a login URL.
        if query.len() > (AUTH_QUERY_LIMIT + prefix.len()) * 3 + 64 { return None }
        let value = crate::encode::param(query, "return_to").ok()??;
        Self::return_after(prefix, &value)?;
        Some(value)
    }

    /// Handles OAuth's five routes, returning None for routes the app owns. The callback is called
    /// only for authorization and normally reads the request's cookie using Sessions::user.
    pub async fn handle(&self, r: &Req<'_>, c: &mut Ctx,
        subject: impl AsyncFnOnce(&Req<'_>) -> Result<Option<String>, pg::Error>) -> Option<Reply> {
        let path = if r.path == METADATA { METADATA } else {
            let route = r.path.strip_prefix(&self.prefix)?;
            if !ENDPOINTS.contains(&route) { return None }
            route
        };
        let result = match (r.method, path) {
            ("GET", METADATA) => return Some(self.metadata(c)),
            ("POST", "/register") => self.register(r, c).await,
            ("GET", "/authorize") => self.authorize(r, c, subject).await,
            ("POST", "/authorize") => self.decision(r, c, subject).await,
            ("POST", "/token" | "/revoke") => self.token(r, c, path == "/revoke").await,
            (_, METADATA | "/authorize" | "/register" | "/token" | "/revoke") => {
                c.header("Allow", match path { METADATA => "GET", "/authorize" => "GET, POST", _ => "POST" });
                return Some(error(c, 405, "invalid_request"))
            }
            _ => return None,
        };
        Some(result.unwrap_or_else(|_| {
            // PostgreSQL diagnostics can include parameter values. Keep them out of the log.
            mote::log::event("error", "OAuth request failed", &[]);
            error(c, 503, "temporarily_unavailable")
        }))
    }

    /// Checks an opaque access token for this exact issuer, resource and app scope.
    pub async fn check(&self, token: &str) -> Result<Option<Identity>, pg::Error> {
        if !secret_shape(token) { return Ok(None) }
        self.identity(&sha256(token.as_bytes())).await
    }

    fn resource_matches(&self, value: Option<&str>) -> bool {
        let Some(value) = value else { return true };
        let (origin, path) = self.config.resource_url.split_at(self.resource_origin_len);
        value.split_at_checked(origin.len()).is_some_and(|(o, p)| o.eq_ignore_ascii_case(origin) && p == path)
    }

    fn metadata(&self, c: &mut Ctx) -> Reply {
        c.out.extend_from_slice(b"{\"response_types_supported\":[\"code\"],\"grant_types_supported\":[\"authorization_code\",\"refresh_token\"],\"response_modes_supported\":[\"query\"],\"code_challenge_methods_supported\":[\"S256\"],\"token_endpoint_auth_methods_supported\":[\"none\"],\"revocation_endpoint_auth_methods_supported\":[\"none\"],\"authorization_response_iss_parameter_supported\":true");
        let issuer = &self.config.public_url;
        field(c, "issuer", issuer);
        for (name, path) in [("registration_endpoint", "/register"), ("authorization_endpoint", "/authorize"), ("token_endpoint", "/token"), ("revocation_endpoint", "/revoke")] {
            field(c, name, &format!("{issuer}{}{path}", self.prefix));
        }
        c.out.extend_from_slice(b",\"scopes_supported\":[");
        json::str(&mut c.out, self.config.scope.as_bytes());
        c.out.extend_from_slice(b"]}");
        reply(200, "application/json", Body::Out)
    }

    /// A flood of registrations must not queue for the connections that the rest of the app needs.
    fn full(&self) -> bool { self.full.lock().unwrap().is_some_and(|t| t.elapsed() < FULL) }

    async fn register(&self, r: &Req<'_>, c: &mut Ctx) -> Result<Reply, pg::Error> {
        if self.limit.as_ref().is_some_and(|l| !l.allow(r, c)) {
            return Ok(Reply { extra: LIMITED, ..error(c, 429, "temporarily_unavailable") })
        }
        if !r.query.is_empty() || !media(r, "application/json") || r.header("authorization").is_some() {
            return Ok(error(c, 400, "invalid_client_metadata"))
        }
        let reg = match Registration::parse(r.body) { Ok(reg) => reg, Err(e) => return Ok(error(c, 400, e)) };
        let id = secret()?;
        if self.full() || !self.save_client(&id, &reg).await? {
            c.header("Retry-After", "60");
            return Ok(error(c, 429, "temporarily_unavailable"))
        }
        c.out.extend_from_slice(b"{\"token_endpoint_auth_method\":\"none\",\"response_types\":[\"code\"],\"grant_types\":[\"authorization_code\"");
        if reg.refresh { c.out.extend_from_slice(b",\"refresh_token\""); }
        c.out.push(b']');
        field(c, "client_id", &id);
        field(c, "client_name", &reg.name);
        c.out.extend_from_slice(b",\"redirect_uris\":[");
        for (i, uri) in reg.redirects.iter().enumerate() {
            if i != 0 { c.out.push(b','); }
            json::str(&mut c.out, uri.as_bytes());
        }
        c.out.extend_from_slice(b"]}");
        Ok(reply(201, "application/json", Body::Out))
    }

    async fn authorize(&self, r: &Req<'_>, c: &mut Ctx,
        subject: impl AsyncFnOnce(&Req<'_>) -> Result<Option<String>, pg::Error>) -> Result<Reply, pg::Error> {
        if r.query.len() > AUTH_QUERY_LIMIT || !input::uri_chars(r.query) { return Ok(error(c, 400, "invalid_request")) }
        let Some(p) = Form::parse(r.query) else { return Ok(error(c, 400, "invalid_request")) };
        let (Some(client), Some(target)) = (p.get("client_id").filter(|s| secret_shape(s)), p.get("redirect_uri"))
            else { return Ok(error(c, 400, "invalid_request")) };
        let Some(uri) = Uri::redirect(target) else { return Ok(error(c, 400, "invalid_request")) };
        let Some(reg) = self.client(client).await? else { return Ok(error(c, 400, "invalid_client")) };
        if !reg.redirects.iter().any(|u| uri.matches_redirect(u, target)) { return Ok(error(c, 400, "invalid_request")) }
        if !self.resource_matches(p.get("resource")) { return Ok(error(c, 400, "invalid_target")) }
        if p.get("scope").is_some_and(|s| s != self.config.scope) { return Ok(error(c, 400, "invalid_scope")) }
        if p.get("response_type") != Some("code") { return Ok(error(c, 400, "unsupported_response_type")) }
        let state = p.get("state");
        let Some(challenge) = p.get("code_challenge").and_then(secret_bytes) else { return Ok(error(c, 400, "invalid_request")) };
        if p.get("code_challenge_method") != Some("S256") || state.is_some_and(|s| s.len() > 1024)
            || p.get("response_mode").is_some_and(|s| s != "query") { return Ok(error(c, 400, "invalid_request")) }
        let Some(subject) = subject(r).await? else {
            let mut login = format!("{}?return_to=", self.config.login_path);
            percent(&mut login, &self.prefix);
            percent(&mut login, "/authorize?");
            percent(&mut login, r.query);
            return Ok(redirect(c, &login))
        };
        let nonce = secret()?;
        let consent = Consent { redirect: target.to_owned(), state: state.map(str::to_owned), challenge };
        if !self.save_consent(client, &subject, &sha256(nonce.as_bytes()), &consent).await? {
            return Ok(error(c, 429, "temporarily_unavailable"))
        }
        Ok(self.page(c, client, &reg.name, &uri, &nonce))
    }

    fn page(&self, c: &mut Ctx, client: &str, name: &str, uri: &Uri<'_>, nonce: &str) -> Reply {
        // No form-action: Chromium applies it to every redirect that follows the form, so it would also have to
        // name each host that the client's callback goes on to, and it cannot name an IPv6 address at all.
        let target = if uri.authority.is_empty() || !uri.web() { format!("{}:", uri.scheme) }
            else { format!("{}://{}", uri.scheme, uri.authority) };
        c.header("Content-Security-Policy", &format!("default-src 'none'; base-uri 'none'; frame-ancestors 'none'; font-src 'self'; style-src 'sha256-{}'", self.style_hash));
        c.out.extend_from_slice(br#"<!doctype html><html lang=en><meta charset=utf-8><meta name=viewport content="width=device-width,initial-scale=1"><title>Authorize app access</title><style>"#);
        c.out.extend_from_slice(self.config.consent_css.as_bytes());
        c.out.extend_from_slice(b"</style><main class=oauth-consent><h1>Allow access to ");
        html(&mut c.out, &self.config.app_name);
        c.out.extend_from_slice(b"?</h1><p class=oauth-client>Client name (provided by the client): <bdi>");
        html(&mut c.out, name);
        c.out.extend_from_slice(b"</bdi></p><p class=oauth-destination>Return destination: <code dir=ltr>");
        html(&mut c.out, &target);
        if !uri.web() && !uri.authority.is_empty() { c.out.extend_from_slice(b"//"); html(&mut c.out, uri.authority); }
        c.out.extend_from_slice(b"</code></p><p class=oauth-scope>Requested permission: <code>");
        html(&mut c.out, &self.config.scope);
        let _ = write!(c.out, "</code></p><form method=post action=\"{}/authorize\"><input type=hidden name=client_id value=\"{client}\"><input type=hidden name=consent value=\"{nonce}\"><button name=decision value=allow>Allow and return</button> <button name=decision value=deny>Deny and return</button></form></main></html>", self.prefix);
        Reply { status: 200, ctype: "text/html; charset=utf-8", extra: PAGE, body: Body::Out }
    }

    async fn decision(&self, r: &Req<'_>, c: &mut Ctx,
        subject: impl AsyncFnOnce(&Req<'_>) -> Result<Option<String>, pg::Error>) -> Result<Reply, pg::Error> {
        let origin = Uri::parse(&self.config.public_url).expect("validated public_url");
        // A page under `Referrer-Policy: no-referrer`, which a proxy may add, sends a null origin even to itself.
        // Sec-Fetch-Site cannot be set by a page, and is cross-site for frames and documents without an origin.
        let site = r.header("sec-fetch-site");
        let ours = r.header("origin").is_some_and(|o| Uri::parse(o).is_some_and(|o| o.same_origin(&origin)) || o == "null" && site.is_some());
        if !ours || site.is_some_and(|s| s != "same-origin") {
            return Ok(error(c, 403, "access_denied"))
        }
        let Some(p) = form(r) else { return Ok(error(c, 400, "invalid_request")) };
        let (Some(client), Some(nonce), Some(decision @ ("allow" | "deny"))) = (
            p.get("client_id").filter(|s| secret_shape(s)), p.get("consent").filter(|s| secret_shape(s)), p.get("decision"),
        ) else { return Ok(error(c, 400, "invalid_request")) };
        let Some(subject) = subject(r).await? else { return Ok(error(c, 403, "access_denied")) };
        // The same page gives the same code, so that a second click, whose answer is the one the browser shows, works too.
        let code = base64url(&hmac_sha256(nonce.as_bytes(), b"code"));
        let allow = decision == "allow";
        let Some(consent) = self.decide(client, &subject, &sha256(nonce.as_bytes()), &sha256(code.as_bytes()), allow).await? else {
            return Ok(error(c, 400, "invalid_request"))
        };
        let mut target = consent.redirect;
        target.push(if target.contains('?') { '&' } else { '?' });
        if allow { target.push_str("code="); target.push_str(&code); }
        else { target.push_str("error=access_denied"); }
        target.push_str("&iss=");
        percent(&mut target, &self.config.public_url);
        if let Some(state) = consent.state { target.push_str("&state="); percent(&mut target, &state); }
        Ok(redirect(c, &target))
    }

    async fn token(&self, r: &Req<'_>, c: &mut Ctx, revoke: bool) -> Result<Reply, pg::Error> {
        let Some(p) = form(r) else { return Ok(error(c, 400, "invalid_request")) };
        let Some(client) = p.get("client_id").filter(|s| secret_shape(s)) else { return Ok(error(c, 400, "invalid_client")) };
        if r.header("authorization").is_some() || p.get("client_secret").is_some() || p.get("client_assertion").is_some() {
            return Ok(error(c, 400, "invalid_client"))
        }
        if revoke {
            let Some(token) = p.get("token").filter(|s| !s.is_empty()) else { return Ok(error(c, 400, "invalid_request")) };
            if secret_shape(token) { self.revoke(client, &sha256(token.as_bytes())).await?; }
            return Ok(reply(200, "text/plain", Body::Static(b"")))
        }
        if !self.resource_matches(p.get("resource")) { return Ok(error(c, 400, "invalid_target")) }
        if p.get("scope").is_some_and(|s| s != self.config.scope) { return Ok(error(c, 400, "invalid_scope")) }
        let tokens = match p.get("grant_type") {
            Some("authorization_code") => {
                let (Some(code), Some(proof)) = (p.get("code").filter(|s| secret_shape(s)), p.get("code_verifier").filter(|s| verifier(s)))
                    else { return Ok(error(c, 400, "invalid_grant")) };
                self.exchange(client, &sha256(code.as_bytes()), &sha256(proof.as_bytes()), p.get("redirect_uri")).await?
            }
            Some("refresh_token") => {
                let Some(old) = p.get("refresh_token").filter(|s| secret_shape(s)) else { return Ok(error(c, 400, "invalid_grant")) };
                self.rotate(client, old).await?
            }
            None => return Ok(error(c, 400, "invalid_request")),
            _ => return Ok(error(c, 400, "unsupported_grant_type")),
        };
        Ok(match tokens {
            Some(t) => credential(c, &t, &self.config.scope),
            // A registration can be gone, evicted or cleaned up. The client has to know, to make a new one.
            None if self.client(client).await?.is_none() => error(c, 400, "invalid_client"),
            None => error(c, 400, "invalid_grant"),
        })
    }
}
