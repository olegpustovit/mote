//! OpenID Connect sign-in: code flow with PKCE, state and nonce bound to the browser.
use crate::{cookie, encode::{self, base64url, param, percent}, set_cookie};
use mote::{client::{self, Response, Wire}, json::{self as j, Val}, rt};
use mote_pg::sha256;
use std::{collections::VecDeque, io, sync::{Mutex, OnceLock}, time::{SystemTime, UNIX_EPOCH}};

const FLOW: &str = "__Host-oidc";
/// Clock difference tolerated on `exp`, in seconds.
const LEEWAY: i64 = 60;
/// For one exchange with the provider: how much it may answer, and how long all of it may take.
const REPLY: u64 = 256 << 10;
const WAIT: std::time::Duration = std::time::Duration::from_secs(20);

pub struct Config {
    /// Exactly as the provider writes it in `iss`, for example `https://accounts.google.com`.
    pub issuer: String,
    pub client_id: String,
    /// None for a public client, which PKCE alone protects.
    pub client_secret: Option<String>,
    /// The URL the app routes to `finish`, as registered at the provider.
    pub redirect_uri: String,
}

#[derive(Debug)]
pub enum Error {
    Config(&'static str),
    Io(io::Error),
    /// The callback does not belong to a sign-in this browser started, or was already used.
    Flow(&'static str),
    /// The provider answered with `error=`: the user cancelled or may not sign in.
    Denied(String),
    Provider(&'static str),
    Token(&'static str),
}
impl From<io::Error> for Error { fn from(e: io::Error) -> Self { Self::Io(e) } }
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Config(m) => write!(f, "sign-in configuration: {m}"),
            Self::Io(e) => write!(f, "sign-in provider unreachable: {e}"),
            Self::Flow(m) => write!(f, "sign-in refused: {m}"),
            Self::Denied(e) => write!(f, "sign-in denied by the provider: {e}"),
            Self::Provider(m) => write!(f, "sign-in provider: {m}"),
            Self::Token(m) => write!(f, "ID token refused: {m}"),
        }
    }
}

/// Where to send the browser, and the `Set-Cookie` value that ties the sign-in to it.
pub struct Begin { pub location: String, pub cookie: String }

/// Who signed in. Only `Provider::finish` makes one.
#[derive(Debug)]
pub struct Identity { issuer: String, subject: String, email: Option<String>, name: Option<String> }
impl Identity {
    pub fn issuer(&self) -> &str { &self.issuer }
    /// Stable and unique within the issuer: the thing to key accounts on.
    pub fn subject(&self) -> &str { &self.subject }
    /// Present only when the provider says it verified the address.
    pub fn email(&self) -> Option<&str> { self.email.as_deref() }
    pub fn name(&self) -> Option<&str> { self.name.as_deref() }
}

struct Url<'a> { tls: bool, authority: &'a str, host: &'a str, port: u16, path: &'a str }
/// `https`, or `http` to a loopback host. Refuses anything that could change the meaning of a request line.
fn url<'a>(s: &'a str, loopback: &[&str]) -> Option<Url<'a>> {
    if !s.bytes().all(|b| b.is_ascii_graphic()) || s.contains(['#', '\\']) { return None }
    let (tls, rest) = match s.strip_prefix("https://") { Some(r) => (true, r), None => (false, s.strip_prefix("http://")?) };
    let (authority, path) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
    let (host, port) = match authority.strip_prefix('[') {
        Some(v6) => { let (h, p) = v6.split_once(']')?; (h, if p.is_empty() { None } else { Some(p.strip_prefix(':')?) }) }
        None => authority.split_once(':').map_or((authority, None), |(h, p)| (h, Some(p))),
    };
    if host.is_empty() || !host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:".contains(&b)) || !tls && !loopback.contains(&host) { return None }
    let port = match port { None => if tls { 443 } else { 80 }, Some(p) => p.parse().ok()? };
    Some(Url { tls, authority, host, port, path })
}
const LOCAL: &[&str] = &["127.0.0.1", "::1"];

/// One exchange with the provider. Private on purpose: whoever implements this decides who signed in.
trait Transport {
    async fn send(&self, to: &str, headers: &str, form: Option<&str>) -> io::Result<(u16, Vec<u8>)>;
}
struct Net;
impl Transport for Net {
    async fn send(&self, to: &str, headers: &str, form: Option<&str>) -> io::Result<(u16, Vec<u8>)> {
        let u = url(to, LOCAL).ok_or(io::ErrorKind::InvalidInput)?;
        let slash = if u.path.starts_with('/') { "" } else { "/" };
        let mut q = format!("{} {slash}{} HTTP/1.1\r\nhost: {}\r\nuser-agent: mote\r\naccept: application/json\r\nconnection: close\r\n{headers}", if form.is_some() { "POST" } else { "GET" }, u.path, u.authority);
        match form { Some(f) => q.push_str(&format!("content-length: {}\r\n\r\n{f}", f.len())), None => q.push_str("\r\n") }
        // Boxed, because every request of the app would have room for these 5 KB, and only a sign-in needs them.
        if !u.tls { return rt::timeout(WAIT, Box::pin(async { reply(client::send(client::dial(u.host, u.port).await?, q.as_bytes()).await?).await })).await? }
        #[cfg(feature = "tls")]
        return rt::timeout(WAIT, Box::pin(async { reply(client::send(mote_tls::Tls::connect(u.host, u.port).await?, q.as_bytes()).await?).await })).await?;
        #[cfg(not(feature = "tls"))]
        Err(io::Error::new(io::ErrorKind::Unsupported, "mote-auth was built without its tls feature"))
    }
}
async fn reply<W: Wire>(r: Response<W>) -> io::Result<(u16, Vec<u8>)> {
    let (mut r, mut body) = (r.limit(REPLY), Vec::new());
    while let Some(part) = r.next().await? { body.extend_from_slice(part) }
    Ok((r.status, body))
}

/// The members of one JSON object. A repeated name is refused rather than resolved.
struct Doc<'a>(Vec<(String, Val<'a>)>);
impl<'a> Doc<'a> {
    fn read(body: &'a [u8]) -> Option<Self> {
        let mut all: Vec<(String, Val)> = Vec::new();
        j::object(body, |k, v| {
            if all.len() == 256 || all.iter().any(|m| m.0 == k) { return false }
            all.push((k.to_owned(), v));
            true
        })?;
        Some(Doc(all))
    }
    fn get(&self, name: &str) -> Option<&Val<'a>> { self.0.iter().find(|m| m.0 == name).map(|m| &m.1) }
    fn str(&self, name: &str) -> Option<&str> { match self.get(name) { Some(Val::Str(s)) => Some(s), _ => None } }
    fn yes(&self, name: &str) -> bool { matches!(self.get(name), Some(Val::Bool(true))) }
    /// An array of strings; None when absent, empty when it is something else.
    fn list(&self, name: &str) -> Option<Vec<String>> { self.get(name).map(|v| match v { Val::Raw(r) => strings(r).unwrap_or_default(), _ => Vec::new() }) }
}
fn strings(raw: &str) -> Option<Vec<String>> {
    let mut rest = raw.strip_prefix('[')?.strip_suffix(']')?.trim();
    let mut all = Vec::new();
    while !rest.is_empty() {
        let mut escaped = false;
        let end = 1 + rest.strip_prefix('"')?.bytes().position(|b| { let quote = b == b'"' && !escaped; escaped = b == b'\\' && !escaped; quote })?;
        let mut one = None;
        j::object(format!("{{\"v\":{}}}", &rest[..=end]).as_bytes(), |_, v| { if let Val::Str(s) = v { one = Some(s.into_owned()) } true })?;
        all.push(one?);
        rest = rest[end + 1..].trim_start();
        if !rest.is_empty() { rest = rest.strip_prefix(',')?.trim_start(); if rest.is_empty() { return None } }
    }
    Some(all)
}

/// Compares without telling by its timing where two secrets differ.
fn same(a: &str, b: &str) -> bool { a.len() == b.len() && std::hint::black_box(a.bytes().zip(b.bytes()).fold(0, |d, (x, y)| d | (x ^ y))) == 0 }

struct Meta { authorize: String, token: String, basic: bool, iss_in_callback: bool }

pub struct Provider { config: Config, meta: OnceLock<Meta>, used: Mutex<VecDeque<[u8; 32]>> }

impl Provider {
    /// The `Set-Cookie` value to send with the reply to the callback, whatever its outcome.
    pub const CLEAR_COOKIE: &'static str = "__Host-oidc=; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=0";

    pub fn new(config: Config) -> Result<Provider, Error> {
        if url(&config.issuer, LOCAL).is_none_or(|u| u.path.contains('?')) { return Err(Error::Config("the issuer must be an https URL without a query")) }
        if url(&config.redirect_uri, &["127.0.0.1", "::1", "localhost"]).is_none() { return Err(Error::Config("the redirect URI must be https, or http on this machine")) }
        if config.client_id.is_empty() { return Err(Error::Config("the client id is empty")) }
        Ok(Provider { config, meta: OnceLock::new(), used: Mutex::default() })
    }

    /// Starts a sign-in: redirect the browser to `location` and set `cookie`.
    pub async fn begin(&self) -> Result<Begin, Error> { self.begin_via(&Net).await }

    /// Completes it, given the callback's query string and `Cookie` header.
    pub async fn finish(&self, query: &str, cookies: Option<&str>) -> Result<Identity, Error> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(i64::MAX - LEEWAY, |d| d.as_secs() as i64);
        self.finish_via(&Net, query, cookies, now).await
    }

    /// Discovery, fetched once and kept for the life of the process.
    async fn meta<T: Transport>(&self, t: &T) -> Result<&Meta, Error> {
        if let Some(m) = self.meta.get() { return Ok(m) }
        let issuer = &self.config.issuer;
        let (status, body) = t.send(&format!("{}/.well-known/openid-configuration", issuer.trim_end_matches('/')), "", None).await?;
        let doc = Doc::read(&body).filter(|_| status == 200).ok_or(Error::Provider("discovery failed"))?;
        if doc.str("issuer") != Some(issuer) { return Err(Error::Provider("discovery names another issuer")) }
        let secure = issuer.starts_with("https://");
        let endpoint = |name| doc.str(name).filter(|e| url(e, LOCAL).is_some_and(|u| u.tls || !secure)).map(str::to_owned).ok_or(Error::Provider("discovery has a missing or insecure endpoint"));
        if doc.list("code_challenge_methods_supported").is_some_and(|m| !m.iter().any(|m| m == "S256")) { return Err(Error::Provider("the provider does not do PKCE with S256")) }
        let meta = Meta {
            authorize: endpoint("authorization_endpoint")?,
            token: endpoint("token_endpoint")?,
            basic: doc.list("token_endpoint_auth_methods_supported").is_none_or(|m| m.iter().any(|m| m == "client_secret_basic")),
            iss_in_callback: doc.yes("authorization_response_iss_parameter_supported"),
        };
        Ok(self.meta.get_or_init(|| meta))
    }

    async fn begin_via<T: Transport>(&self, t: &T) -> Result<Begin, Error> {
        let meta = self.meta(t).await?;
        let (state, nonce, verifier) = (encode::secret()?, encode::secret()?, encode::secret()?);
        let challenge = base64url(&sha256(verifier.as_bytes()));
        let mut location = meta.authorize.clone();
        let mut mark = if location.contains('?') { '&' } else { '?' };
        for (k, v) in [("response_type", "code"), ("client_id", &self.config.client_id), ("redirect_uri", &self.config.redirect_uri), ("scope", "openid email profile"),
            ("state", &state), ("nonce", &nonce), ("code_challenge", &challenge), ("code_challenge_method", "S256")] {
            location.push(mark); location.push_str(k); location.push('='); percent(&mut location, v);
            mark = '&';
        }
        Ok(Begin { location, cookie: set_cookie(FLOW, &format!("{state}.{nonce}.{verifier}"), 600) })
    }

    async fn finish_via<T: Transport>(&self, t: &T, query: &str, cookies: Option<&str>, now: i64) -> Result<Identity, Error> {
        let get = |name| param(query, name).map_err(|_| Error::Flow("malformed callback"));
        let bound = cookie(cookies, FLOW).ok_or(Error::Flow("no sign-in was started in this browser"))?;
        let mut parts = bound.split('.');
        let (Some(state), Some(nonce), Some(verifier), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else { return Err(Error::Flow("damaged cookie")) };
        if state.is_empty() || nonce.is_empty() || !get("state")?.is_some_and(|s| same(&s, state)) { return Err(Error::Flow("state does not match")) }
        let meta = self.meta(t).await?;
        // RFC 9207: says which provider answered, so one cannot be passed off as another.
        match get("iss")? {
            Some(iss) if iss != self.config.issuer => return Err(Error::Flow("the callback is from another issuer")),
            None if meta.iss_in_callback => return Err(Error::Flow("the callback does not name its issuer")),
            _ => {}
        }
        if let Some(error) = get("error")? { return Err(Error::Denied(error)) }
        let code = get("code")?.filter(|c| !c.is_empty()).ok_or(Error::Flow("no code"))?;
        self.spend(state)?;

        let mut form = String::from("grant_type=authorization_code");
        let field = |form: &mut String, k: &str, v: &str| { form.push('&'); form.push_str(k); form.push('='); percent(form, v) };
        field(&mut form, "code", &code);
        field(&mut form, "redirect_uri", &self.config.redirect_uri);
        field(&mut form, "code_verifier", verifier);
        let mut headers = String::from("content-type: application/x-www-form-urlencoded\r\n");
        match &self.config.client_secret {
            Some(secret) if meta.basic => {
                let mut pair = String::new(); percent(&mut pair, &self.config.client_id); pair.push(':'); percent(&mut pair, secret);
                headers.push_str(&format!("authorization: Basic {}\r\n", encode::base64(pair.as_bytes())));
            }
            secret => { field(&mut form, "client_id", &self.config.client_id); if let Some(s) = secret { field(&mut form, "client_secret", s) } }
        }
        let (status, body) = t.send(&meta.token, &headers, Some(&form)).await?;
        if status != 200 { return Err(Error::Provider("the token endpoint refused the code")) }
        let doc = Doc::read(&body).ok_or(Error::Provider("the token endpoint did not answer with JSON"))?;
        self.claims(doc.str("id_token").ok_or(Error::Provider("no ID token"))?, nonce, now)
    }

    /// Refuses a second use of one sign-in. The provider refuses a reused code too; this does not rely on it.
    fn spend(&self, state: &str) -> Result<(), Error> {
        let id = sha256(state.as_bytes());
        let mut used = self.used.lock().unwrap_or_else(|e| e.into_inner());
        if used.contains(&id) { return Err(Error::Flow("this callback was already used")) }
        if used.len() == 1024 { used.pop_front(); }
        used.push_back(id);
        Ok(())
    }

    /// Checks of OpenID Connect Core 3.1.3.7. Only ever given a token the token endpoint just sent.
    fn claims(&self, jwt: &str, nonce: &str, now: i64) -> Result<Identity, Error> {
        let mut parts = jwt.split('.');
        let (Some(_), Some(payload), Some(_), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else { return Err(Error::Token("not a signed JWT")) };
        let payload = encode::base64url_decode(payload).ok_or(Error::Token("bad encoding"))?;
        let c = Doc::read(&payload).ok_or(Error::Token("claims are not one object"))?;
        let us = self.config.client_id.as_str();
        if c.str("iss") != Some(&self.config.issuer) { return Err(Error::Token("wrong issuer")) }
        // No other audience is trusted, so an array must hold this client alone.
        if !(c.str("aud") == Some(us) || c.list("aud").is_some_and(|a| a == [us])) { return Err(Error::Token("wrong audience")) }
        if c.get("azp").is_some() && c.str("azp") != Some(us) { return Err(Error::Token("wrong authorized party")) }
        let exp = match c.get("exp") { Some(Val::Num(n)) => n.parse::<f64>().ok(), _ => None }.ok_or(Error::Token("no expiry"))?;
        if now - LEEWAY >= exp as i64 { return Err(Error::Token("expired")) }
        if !c.str("nonce").is_some_and(|n| same(n, nonce)) { return Err(Error::Token("wrong nonce")) }
        let subject = c.str("sub").filter(|s| (1..=255).contains(&s.len())).ok_or(Error::Token("no subject"))?;
        let verified = c.yes("email_verified") || c.str("email_verified") == Some("true");
        Ok(Identity {
            issuer: self.config.issuer.clone(),
            subject: subject.to_owned(),
            email: c.str("email").filter(|_| verified).map(str::to_owned),
            name: c.str("name").map(str::to_owned),
        })
    }
}

#[cfg(test)]
mod tests;
