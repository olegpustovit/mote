# mote-auth

Sign-in without passwords: OpenID Connect, sessions in PostgreSQL, and refusal of cross-site requests. It works with any provider that has discovery and the authorization code flow, such as Google or a Microapps-style provider that gives you an issuer, a client ID and a client secret.

```toml
# "tls" for an https issuer, which every real provider is
mote-auth = { git = "https://github.com/olegpustovit/mote", tag = "v0.7.1", features = ["tls"] }
```

## Rules

- **Cross-site:** call `same_origin` before every route a session cookie can reach. There are no CSRF tokens. It lets `GET`, `HEAD` and `OPTIONS` through, so those must change nothing.
- **Session:** a route for signed-in users starts with `Sessions::user`, and limits its queries to that subject.
- Key accounts on the subject (with more than one provider, issuer and subject), never on the email.
- Send `Provider::CLEAR_COOKIE` with every answer to the callback.
- Put `SCHEMA` in the migrations of every build of the app: `migrate` refuses a database with a version the binary lacks.
- With `tls` the static binary of a new app grows from 0.9 to 2 MB, because rustls is in it: raise `binary_kb` in `mote.toml` to 2200 in the commit that adds sign-in.
- The cookies are `__Host-` and `Secure`: serve the app over HTTPS. An `http` issuer is accepted only on 127.0.0.1, for tests.
- The ID token's signature is not checked. It is only read from the token endpoint's reply to this process's own request, where TLS vouches for it. No function accepts a token from a caller.

For MCP OAuth, serve the public issuer and endpoint over HTTPS, and add its schema as a migration in every build. Validate `return_to` before redirecting. Keep request queries, form bodies and response locations off proxy logs for OAuth routes. Keep registration and sign-in limits shared across loops. Take the account subject from the session when viewing or revoking connections.

<!-- section: signatures | Look up sign-in, session and visitor limit types. -->
## Signatures

```rust
pub struct Config {
    pub issuer: String,                 // exactly as the provider writes it in `iss`
    pub client_id: String,
    pub client_secret: Option<String>,  // None for a public client
    pub redirect_uri: String,           // your callback route, as registered at the provider
}
impl Provider {
    pub const CLEAR_COOKIE: &'static str;
    pub fn new(config: Config) -> Result<Provider, Error>;
    pub async fn begin(&self) -> Result<Begin, Error>;
    pub async fn finish(&self, query: &str, cookies: Option<&str>) -> Result<Identity, Error>;
}
pub struct Begin { pub location: String, pub cookie: String }   // redirect to location, set cookie
impl Identity {
    pub fn issuer(&self) -> &str;
    pub fn subject(&self) -> &str;      // stable within the issuer
    pub fn email(&self) -> Option<&str>; // only when the provider verified it
    pub fn name(&self) -> Option<&str>;
}
pub enum Error { Config(&'static str), Io(io::Error), Flow(&'static str), Denied(String), Provider(&'static str), Token(&'static str) }

pub struct Sessions { pub idle: u32, pub max: u32 }             // seconds
impl Sessions {
    pub const DEFAULT: Sessions;        // 14 days without use, 90 days in all
    // `cookies` is the request's Cookie header. The returned strings are Set-Cookie values.
    pub async fn start(&self, cookies: Option<&str>, subject: &str) -> Result<String, mote_pg::Error>;
    pub async fn user(&self, cookies: Option<&str>) -> Result<Option<String>, mote_pg::Error>;
    pub async fn end(&self, cookies: Option<&str>) -> Result<String, mote_pg::Error>;
    pub async fn end_all(&self, subject: &str) -> Result<u32, mote_pg::Error>;
}
pub const SCHEMA: &str;                 // the sessions table, for a migration

pub fn same_origin(r: &Req<'_>, origin: &str) -> bool;

// A limit per visitor address, with the feature "limit" or "server"
pub struct Proxy { pub header: &'static str, pub from_end: usize, pub peers: &'static [IpAddr] }
impl Limit {
    pub const fn new(per_minute: u32, burst: u32, proxy: Proxy) -> Limit;
    pub fn allow(&self, r: &Req<'_>, c: &Ctx) -> bool;          // false: answer 429
}
```

<!-- section: signin | Copy the OpenID Connect callback and session routes. -->
## Sign-in

Settings: `APP_DATABASE_URL`, `APP_PUBLIC_URL`, `APP_OIDC_ISSUER`, `APP_OIDC_CLIENT_ID`, `APP_OIDC_CLIENT_SECRET`, `APP_LISTEN`. Register `<APP_PUBLIC_URL>/auth/callback` at the provider. The UI links to `/auth/login`, asks `/api/me` who is signed in, and signs out with a `POST` to `/auth/logout`.

<!-- file: examples/auth.rs -->
```rust
//! Sign-in through an OpenID Connect provider (issuer, client ID and secret from the settings),
//! sessions in PostgreSQL, and the two checks every route needs.
use mote::{
    conf,
    http::{self, Body, Ctx, Reply, Req},
    json,
    log::{self, F},
    rt,
};
use mote_auth::{Config, Error, Provider, SCHEMA, Sessions, same_origin};
use mote_pg as pg;
use std::{process::ExitCode, sync::OnceLock};

// An app with its own tables adds the sessions as one more migration.
const MIGRATIONS: &[(i64, &str)] = &[(1, SCHEMA)];
const SESSIONS: Sessions = Sessions::DEFAULT;

struct Settings {
    database: conf::Secret,
    listen: &'static str,
    /// The app's address as browsers see it, for example `https://app.example.com`.
    public: &'static str,
    issuer: &'static str,
    client_id: &'static str,
    client_secret: conf::Secret,
}

fn settings(env: &mut conf::Env) -> Settings {
    Settings {
        database: env.secret("DATABASE_URL"),
        listen: env.text_or("LISTEN", "127.0.0.1:8080"),
        public: env.text("PUBLIC_URL").trim_end_matches('/'),
        issuer: env.text("OIDC_ISSUER"),
        client_id: env.text("OIDC_CLIENT_ID"),
        client_secret: env.secret("OIDC_CLIENT_SECRET"),
    }
}

struct App {
    signin: Provider,
    public: &'static str,
}
static APP: OnceLock<App> = OnceLock::new();

/// Call once, before the runtime starts.
fn install(s: &Settings) -> Result<(), Error> {
    let signin = Provider::new(Config {
        issuer: s.issuer.to_owned(),
        client_id: s.client_id.to_owned(),
        client_secret: Some(s.client_secret.expose().to_owned()),
        // Register exactly this address at the provider.
        redirect_uri: format!("{}/auth/callback", s.public),
    })?;
    pg::configure(s.database.expose(), 2);
    let _ = APP.set(App { signin, public: s.public });
    Ok(())
}

fn text(status: u16, body: &'static str) -> Reply {
    Reply { status, ctype: "text/plain", extra: "", body: Body::Static(body.as_bytes()) }
}

fn internal(e: pg::Error) -> Reply {
    log::event("error", "request failed", &[("error", F::S(&e.to_string()))]);
    text(500, "something went wrong")
}

async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply {
    let app = APP.get().expect("installed before the server starts");
    // The cross-site rule comes first: no page of another site may change anything with our cookie.
    // It lets every GET through, so a GET must change nothing.
    if !same_origin(r, app.public) {
        return text(403, "cross-site request refused");
    }
    match (r.method, r.path) {
        ("GET", "/healthz") => text(200, "ok"),
        ("GET", "/auth/login") => login(app, c).await,
        ("GET", "/auth/callback") => callback(app, r, c).await,
        ("POST", "/auth/logout") => logout(r, c).await,
        ("GET", "/api/me") => me(r, c).await,
        _ => text(404, "not found"),
    }
}

/// A route for signed-in users starts with the session check.
async fn me(r: &Req<'_>, c: &mut Ctx) -> Reply {
    let user = match SESSIONS.user(r.header("cookie")).await {
        Ok(Some(user)) => user,
        Ok(None) => return text(401, "sign in at /auth/login"),
        Err(e) => return internal(e),
    };
    // From here on, limit every query to what belongs to `user`.
    c.out.extend_from_slice(b"{\"user\":");
    json::str(&mut c.out, user.as_bytes());
    c.out.push(b'}');
    Reply { status: 200, ctype: "application/json", extra: "", body: Body::Out }
}

async fn login(app: &App, c: &mut Ctx) -> Reply {
    match app.signin.begin().await {
        Ok(begin) => {
            c.header("set-cookie", &begin.cookie);
            c.header("location", &begin.location);
            text(302, "")
        }
        Err(e) => refused(e),
    }
}

async fn callback(app: &App, r: &Req<'_>, c: &mut Ctx) -> Reply {
    let cookies = r.header("cookie");
    // Whatever happens, this sign-in attempt is over.
    c.header("set-cookie", Provider::CLEAR_COOKIE);
    let who = match app.signin.finish(r.query, cookies).await {
        Ok(who) => who,
        Err(e) => return refused(e),
    };
    // Key accounts on the subject (with two providers: issuer and subject). An email can change hands.
    match SESSIONS.start(cookies, who.subject()).await {
        Ok(session) => {
            c.header("set-cookie", &session);
            c.header("location", "/");
            text(302, "")
        }
        Err(e) => internal(e),
    }
}

async fn logout(r: &Req<'_>, c: &mut Ctx) -> Reply {
    match SESSIONS.end(r.header("cookie")).await {
        Ok(cleared) => {
            c.header("set-cookie", &cleared);
            text(200, "signed out")
        }
        Err(e) => internal(e),
    }
}

fn refused(e: Error) -> Reply {
    log::event("error", "sign-in failed", &[("error", F::S(&e.to_string()))]);
    match e {
        Error::Io(_) | Error::Provider(_) | Error::Config(_) => text(502, "the sign-in service failed"),
        _ => text(400, "sign-in refused, start again"),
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
    if let Err(e) = install(&settings) {
        eprintln!("{e}");
        return ExitCode::from(2);
    }
    let run = rt::run(async move {
        if let Err(e) = serve(settings.listen).await {
            log::event("error", "fatal", &[("error", F::S(&e.to_string()))]);
            std::process::exit(1);
        }
    });
    if run.is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// Stands in for the identity provider, on this machine. Plain http is accepted for 127.0.0.1 only,
/// where other tests are too: so it serves from the listener it was given, and nobody can take its port.
mod provider {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::Mutex,
    };

    pub static NONCE: Mutex<String> = Mutex::new(String::new());

    fn base64url(data: &[u8]) -> String {
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for c in data.chunks(3) {
            let n = c.iter().enumerate().fold(0, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
            (0..=c.len()).for_each(|i| out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char));
        }
        out
    }

    pub fn serve(listener: TcpListener, issuer: &str) {
        for socket in listener.incoming() {
            let mut socket = socket.unwrap();
            let mut request = Vec::new();
            // Read all of it first: closing on unread bytes can lose the reply.
            loop {
                let mut piece = [0; 4096];
                let n = socket.read(&mut piece).unwrap();
                request.extend_from_slice(&piece[..n]);
                let text = String::from_utf8_lossy(&request);
                let Some((head, body)) = text.split_once("\r\n\r\n") else {
                    assert!(n > 0, "the request ended early");
                    continue;
                };
                let length = head.lines().filter_map(|l| l.split_once(':')).find(|h| h.0.eq_ignore_ascii_case("content-length"));
                if n == 0 || body.len() >= length.map_or(0, |h| h.1.trim().parse().unwrap()) {
                    break;
                }
            }
            let json = if request.starts_with(b"POST /token ") {
                let exp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() + 300;
                let nonce = NONCE.lock().unwrap();
                let claims = format!(r#"{{"iss":"{issuer}","aud":"app","sub":"ann","exp":{exp},"nonce":"{nonce}"}}"#);
                format!(r#"{{"id_token":"e30.{}.signature"}}"#, base64url(claims.as_bytes()))
            } else {
                format!(r#"{{"issuer":"{issuer}","authorization_endpoint":"{issuer}/authorize","token_endpoint":"{issuer}/token"}}"#)
            };
            write!(socket, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{json}", json.len()).unwrap();
        }
    }
}

#[test]
fn example() {
    pg::test::run(async |schema| {
        let at = mote::test::address();
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let issuer = format!("http://{}", listener.local_addr()?);
        let env = [("APP_DATABASE_URL", schema.url().to_owned()), ("APP_LISTEN", at.to_string()), ("APP_PUBLIC_URL", "https://app.example".into()),
            ("APP_OIDC_ISSUER", issuer.clone()), ("APP_OIDC_CLIENT_ID", "app".into()), ("APP_OIDC_CLIENT_SECRET", "secret".into())];
        let settings = conf::load_from("APP_", &|name| env.iter().find(|e| e.0 == name).map(|e| e.1.clone().into()), settings).unwrap();
        install(&settings).unwrap();
        rt::spawn(async move { serve(settings.listen).await.unwrap() });
        std::thread::spawn(move || provider::serve(listener, &issuer));

        // What a browser does, with the reply's head kept so that its cookies can be read.
        let send = async |line: &str, headers: &str| {
            let io = loop {
                match mote::client::dial(&at.ip().to_string(), at.port()).await {
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => rt::sleep(std::time::Duration::from_millis(1)).await,
                    io => break io.unwrap(),
                }
            };
            let request = format!("{line} HTTP/1.1\r\nhost: x\r\nconnection: close\r\ncontent-length: 0\r\n{headers}\r\n");
            io.write(request.as_bytes(), &[]).await.unwrap();
            let mut reply = Vec::new();
            while io.read(&mut reply, 2).await.unwrap() > 0 {}
            String::from_utf8(reply).unwrap()
        };
        let cookie = |reply: &str, name: &str| {
            let set = reply.lines().filter_map(|l| l.strip_prefix("set-cookie: ")).find(|c| c.starts_with(name) && !c.contains("Max-Age=0"));
            format!("cookie: {}\r\n", set.expect("the cookie").split(';').next().unwrap())
        };

        let login = send("GET /auth/login", "").await;
        assert!(login.starts_with("HTTP/1.1 302"), "{login}");
        let param = |name: &str| login.split_once(name).unwrap().1.split(['&', '\r']).next().unwrap().to_owned();
        *provider::NONCE.lock().unwrap() = param("nonce=");
        let callback = format!("GET /auth/callback?code=c&state={}", param("state="));
        assert!(send(&callback, "").await.starts_with("HTTP/1.1 400"), "another browser cannot finish it");
        let session = cookie(&send(&callback, &cookie(&login, "__Host-oidc")).await, "__Host-session");

        let me = send("GET /api/me", &session).await;
        assert!(me.ends_with(r#"{"user":"ann"}"#), "{me}");
        assert!(send("GET /api/me", "").await.starts_with("HTTP/1.1 401"));
        let foreign = format!("{session}sec-fetch-site: cross-site\r\n");
        assert!(send("POST /auth/logout", &foreign).await.starts_with("HTTP/1.1 403"));
        assert!(send("GET /api/me", &session).await.starts_with("HTTP/1.1 200"));
        let own = format!("{session}sec-fetch-site: same-origin\r\n");
        assert!(send("POST /auth/logout", &own).await.starts_with("HTTP/1.1 200"));
        assert!(send("GET /api/me", &session).await.starts_with("HTTP/1.1 401"));
        Ok(())
    });
}
```

<!-- section: oauth | Configure the issuer, protect credentials and limit registrations. -->
## OAuth for the app's MCP endpoint

Enable the optional `server` feature on `mote-auth`. It uses the app's PostgreSQL pool and adds no dependencies. It can run with `tls` when the app signs in with an external OpenID Connect provider. Serve the issuer and MCP endpoint over HTTPS, with plain HTTP allowed only on loopback for development.

Add `mote_auth::oauth::SCHEMA` as the next application migration. If you also ship a build without `server`, copy `crates/mote-auth/oauth.sql` into an application migration so both builds have the same history. Pass the public origin as the issuer and the canonical MCP URL as the resource. Use the same values in `mote_mcp::Auth` so clients can discover both metadata documents. `OAuth::handle` owns the authorization server metadata, dynamic registration, authorization, token and revocation routes.

The login path receives `return_to`. Use `OAuth::login_return(r.query)` to decode it on entry, store it with the app's login state, and validate it with `OAuth::return_to` before redirecting after sign-in. The OAuth flow verifies the client and redirect again when the browser returns. The consent page requires an explicit same-origin decision and displays the client's self-reported name and the callback destination. Keep consent CSS in trusted application configuration. The page has a mobile viewport and allows fonts served from the app origin. CSS can target `main.oauth-consent` and its `h1`, the `.oauth-client`, `.oauth-destination`, and `.oauth-scope` paragraphs, and the `form` buttons with `value="allow"` and `value="deny"`.

To move the four protocol endpoints below a path, use `let oauth = OAuth::new(config)?.mount("/oauth")?;` and route `/oauth/*` to `handle`. The public issuer, resource URL, login path, and `/.well-known/oauth-authorization-server` stay unchanged. Use `oauth.mounted_login_return(r.query)` and `oauth.mounted_return_to(value)` where you validate the login continuation; they check the configured mount.

The server issues tokens for one resource and one scope. At authorization, token exchange and refresh, an omitted `resource` parameter defaults to the configured resource. It uses S256 PKCE, returns `iss` on authorization redirects, and checks the original redirect URI when an older client supplies it again at the token endpoint. Dynamic registration always returns the public `none` authentication method and issues no client secret. Explicit grant and response type lists must include `authorization_code` and `code`, respectively. The server drops unsupported values and registers refresh tokens when the client requests the `refresh_token` grant type. This implements the dynamic registration mechanism in the July 2026 MCP specification. Clients that only support Client ID Metadata Documents need a separate registration mechanism.

Access tokens last an hour. Codes are one-use and expire after 60 seconds. A second click on the consent page within ten seconds gives the same code, if it has not been redeemed. A used code presented with its original client and proof revokes its token family. Refresh tokens rotate and have a 90-day absolute lifetime and a limit of 10,000 rotations per grant. A retry of the previous token within ten seconds returns the same pair if its successor is still current. This covers a dropped response or concurrent refresh while limiting how long an old credential can retrieve a successor. Outside that case, reuse revokes the family. The database holds credential hashes and random salts. The old refresh token itself is required to derive the retry response, and only the salt of the last rotation is kept.

Registration allows up to 100 new clients per issuer per minute and 10,000 stored clients per issuer. At capacity, a new registration can replace the oldest unused client after ten minutes. Clients with a connection or a pending consent keep their registration. One person can have 100 connected clients and 32 sign-ins of each; the one unused for longest, or the oldest sign-in, makes room for a new one. The first permitted registration in a new minute cleans up expired records and unused clients older than 24 hours. An app with little registration traffic can call `OAuth::prune` from a scheduled job. After a refusal, a process refuses further registrations for five seconds without asking the database. A client whose registration is gone hears `invalid_client` from the token endpoint and can register again. The limit of 100 is shared by everybody, so somebody who keeps registering can keep new clients out: turn on the limit per address below. Keep request queries, form bodies and response locations out of proxy logs on the OAuth routes.

Use `OAuth::connections(subject, visit)` in a signed-in account page and `OAuth::disconnect(subject, client_id)` in a same-origin action. Always take the subject from the session. Disconnect removes that subject's pending decisions, codes and tokens for the client and resource. `OAuth::check` looks up the token and updates the connected client's last-used time at most once per hour in one database statement.

For a bounded list of current grants, call `oauth.active_connections(subject, 50, |row| { /* use row.connection and row.expires */ }).await?`. It lists up to 100 connections (newest first) with a redeemed, unexpired grant for this issuer, resource, and scope. `expires` is the latest grant expiry, not a particular access token's expiry, expressed in microseconds since 2000-01-01 UTC. `check` already binds access tokens to the exact issuer, resource, and scope.

### A limit per visitor address

```rust
// Caddy, nginx or HAProxy on this machine, with nothing in front of it. Other cases are in the table below.
const PROXY: Proxy = Proxy { header: "x-forwarded-for", from_end: 1, peers: &[] };

let oauth = OAuth::new(config)?.limit_registrations(PROXY);
```

Then each address can register 5 clients at once and 10 a minute, and hears 429 with `Retry-After: 6` beyond that, before anything is parsed or the database asked. It is off unless you name the proxy, because the app cannot see who the visitor is: behind a proxy every connection comes from the proxy, and a header can be written by anybody.

**Which address counts.** `header` is one that the proxy sets on every request, and `from_end` says which address in it, counted from the end, across several lines of that name too. The last address was written by the proxy next to the app, and what stands before those of your proxies came from outside. So the count is the number of your own proxies that add an address, and it is 1 for a header that the proxy overwrites. The header is believed only on connections from this machine and from the addresses in `peers`, where a proxy on another machine or in another container belongs, with a fixed address.

| In front of the app | In the proxy | `header`, `from_end` |
| --- | --- | --- |
| Caddy | nothing | `x-forwarded-for`, 1 |
| nginx | `proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;` | `x-forwarded-for`, 1 |
| HAProxy | `option forwardfor` | `x-forwarded-for`, 1 |
| another proxy, then Caddy | see below | `x-client-ip`, 1 |
| another proxy, then nginx or HAProxy, set as above | nobody may reach the second but through the first | `x-forwarded-for`, 2 |

Caddy behind Cloudflare or another proxy has to be told whom to believe, and then finds the visitor itself:

```caddy
{
	servers {
		# Who connects to Caddy: 127.0.0.1 for a tunnel on this machine, else Cloudflare's published ranges.
		trusted_proxies static 127.0.0.1/32 ::1/128
		# Without this line Caddy takes the first address in X-Forwarded-For, which anybody can write.
		trusted_proxies_strict
	}
}
app.example.com {
	reverse_proxy 127.0.0.1:8080 {
		header_up X-Client-IP {client_ip}
	}
}
```

`client_ip_headers CF-Connecting-IP` in the place of `trusted_proxies_strict` works as well when the proxy in front overwrites that header, as Cloudflare documents. A request that reaches Caddy past the first proxy counts for the address it comes from.

**When it is set wrongly:**

- The address cannot be read (no header, fewer addresses than `from_end`, a port or other text, a connection from a proxy that is not listed, or the address of a proxy itself, as with Caddy behind another proxy that it was not told of): all these requests share one limit, 5 at once and 10 a minute together, so nobody gets around it and new clients are soon refused. The log says `visitor address unknown, so these requests share one limit` and why, at most once a minute. Look for that line after a deploy, with a request from another machine; one from this machine always causes it.
- `from_end` is too high, or the proxy passes on a header that it does not set: everybody can write an address of their choice, and there is no limit but the shared one. The log shows it only through ordinary requests, which lack the header.
- `from_end` is too low: visitors count together for each address of your outer proxy. The log cannot tell, unless that proxy is on this machine or listed.
- To check: send 6 registrations at once with `X-Forwarded-For: 203.0.113.`*n*` and `X-Client-IP` the same, another *n* each time. The sixth must get 429, and one from another network must not.

An IPv6 visitor is a whole /64, and an IPv4 address written as IPv6 is the same as without. The process keeps 256 addresses in 6 KB. When more come, the one that used least is forgotten and starts anew, so a crowd locks nobody out. Several copies of the app count each for itself, so an address gets that many times more. People behind one address, such as an office or a service that registers for all its users, share its limit. Somebody with ten addresses or more, which includes most IPv6 networks, can still use up the shared limit of 100.

**For a route of your own**, such as the login, the same limit works without the OAuth server, with `features = ["limit"]`:

```rust
static LOGIN: Limit = Limit::new(20, 10, PROXY); // 20 a minute, 10 at once

("GET", "/auth/login") if !LOGIN.allow(r, c) => Reply { status: 429, ctype: "text/plain", extra: "retry-after: 3\r\n", body: Body::Static(b"too many requests") },
```

There it has no shared limit behind it: somebody with more than 256 addresses is not held back, so do not rely on it alone to protect a password.

### Protected MCP endpoint

Mount these routes in the app with the sign-in flow above. Run the migrations at startup. The existing sign-in callback saves the session via `Sessions::start` and supplies the validated login destination and session cookie to `signed_in`.

<!-- file: examples/oauth.rs -->
```rust
//! Mount this protected MCP endpoint beside the app's sign-in routes.
use mote::http::{Body, Ctx, Reply, Req};
use mote_auth::{OAuth, Sessions, oauth};
use mote_mcp::{Auth, Call, Check, Checking, Hints, Server, Tool, ToolResult};
use mote_pg as pg;
use std::sync::OnceLock;

// Give these consecutive versions in the app's migration history.
pub const MIGRATIONS: &[(i64, &str)] = &[(1, mote_auth::SCHEMA), (2, oauth::SCHEMA)];
const SESSIONS: Sessions = Sessions::DEFAULT;
const SCOPE: &str = "whoami";
static APP: OnceLock<(OAuth, Server)> = OnceLock::new();

static TOOLS: [Tool; 1] = [Tool {
    name: "whoami",
    title: "Current account",
    description: "Returns the subject of the person who authorized this client.",
    input: r#"{"type":"object","properties":{}}"#,
    output: None,
    hints: Hints::READ,
    streams: false,
    run: |call: Call| Box::pin(async move {
        let Some(subject) = call.subject else { return ToolResult::error("sign in required") };
        let mut out = b"{\"subject\":".to_vec();
        mote::json::str(&mut out, subject.as_bytes());
        out.push(b'}');
        ToolResult::json(out)
    }),
}];

/// Call during startup with the app's external origin. Configure the pool before serving.
pub fn install(public: &str) -> Result<(), &'static str> {
    let resource = format!("{public}/mcp");
    let oauth = OAuth::new(oauth::Config {
        public_url: public.into(),
        resource_url: resource.clone(),
        scope: SCOPE.into(),
        app_name: "Example app".into(),
        login_path: "/auth/login".into(),
        consent_css: "main { max-width: 40rem; margin: 3rem auto; padding: 1rem; }".into(),
    })?;
    let mcp = Server::new("example", "1", &TOOLS).allow_origin(public).protect(Auth {
        resource,
        authorization_servers: vec![public.into()],
        scopes: vec![SCOPE.into()],
        check,
    });
    APP.set((oauth, mcp)).map_err(|_| "MCP endpoint already installed")
}

pub async fn migrate() -> Result<(), pg::Error> {
    pg::migrate(&mut *pg::get().await?, MIGRATIONS).await?;
    Ok(())
}

fn check(token: String) -> Checking {
    Box::pin(async move {
        match APP.get().unwrap().0.check(&token).await {
            Ok(Some(identity)) => Check::Allow(identity.subject),
            Ok(None) => Check::Invalid,
            Err(_) => Check::Unavailable,
        }
    })
}

/// Call this from the app's router before its fallback routes. The existing sign-in
/// handler owns /auth/login and must retain login_destination(r) through sign-in.
pub async fn route(r: &Req<'_>, c: &mut Ctx) -> Option<Reply> {
    let (oauth, mcp) = APP.get().unwrap();
    if let Some(reply) = oauth.handle(r, c, async |r| SESSIONS.user(r.header("cookie")).await).await {
        return Some(reply)
    }
    if r.path == "/mcp" || mcp.metadata_path() == Some(r.path) {
        return Some(mcp.handle(r, c).await)
    }
    None
}

/// Preserve this value in the existing sign-in flow, bound to its validated OIDC state.
pub fn login_destination(r: &Req<'_>) -> Option<String> { OAuth::login_return(r.query) }

/// Call after the app's callback validates sign-in and creates the session. The app supplies
/// the destination from the completed flow and sets its returned session cookie on this reply.
pub fn signed_in(c: &mut Ctx, destination: Option<&str>, session_cookie: &str) -> Reply {
    let target = destination.and_then(OAuth::return_to).unwrap_or("/");
    c.header("Location", target);
    c.header("Set-Cookie", session_cookie);
    Reply { status: 303, ctype: "text/plain", extra: "Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\n", body: Body::Static(b"") }
}

#[test]
fn endpoint_wiring() {
    pg::test::run(async |schema| {
        pg::configure(schema.url().to_owned().leak(), 2);
        install("https://app.example").unwrap();
        migrate().await?;
        let (oauth, mcp) = APP.get().unwrap();
        assert_eq!(mcp.metadata_path(), Some("/.well-known/oauth-protected-resource/mcp"));
        assert!(oauth.check("unknown").await?.is_none());
        assert!(matches!(check("unknown".into()).await, Check::Invalid));
        assert_eq!(OAuth::login_return("return_to=%2Fauthorize%3Fclient_id%3Ddemo").as_deref(), Some("/authorize?client_id=demo"));
        assert!(OAuth::login_return("return_to=%2F%2Fother.example").is_none());
        Ok(())
    });
}
```
