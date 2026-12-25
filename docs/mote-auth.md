# mote-auth

Sign-in without passwords: OpenID Connect, sessions in PostgreSQL, and refusal of cross-site requests. It works with any provider that has discovery and the authorization code flow, such as Google or a Microapps-style provider that gives you an issuer, a client ID and a client secret.

```toml
# "tls" for an https issuer, which every real provider is
mote-auth = { git = "https://github.com/olegpustovit/mote", tag = "v0.2.0", features = ["tls"] }
```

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
```

## Rules

- **Cross-site:** call `same_origin` before every route a session cookie can reach. There are no CSRF tokens. It lets `GET`, `HEAD` and `OPTIONS` through, so those must change nothing.
- **Session:** a route for signed-in users starts with `Sessions::user`, and limits its queries to that subject.
- Key accounts on the subject (with more than one provider, issuer and subject), never on the email.
- Send `Provider::CLEAR_COOKIE` with every answer to the callback.
- Put `SCHEMA` in the migrations of every build of the app: `migrate` refuses a database with a version the binary lacks.
- The cookies are `__Host-` and `Secure`: serve the app over HTTPS. An `http` issuer is accepted only on 127.0.0.1, for tests.
- The ID token's signature is not checked. It is only read from the token endpoint's reply to this process's own request, where TLS vouches for it. No function accepts a token from a caller.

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

/// Stands in for the identity provider, on this machine. Plain http is accepted for 127.0.0.1 only.
mod provider {
    use mote::http::{Body, Ctx, Reply, Req};
    use std::cell::RefCell;

    thread_local!(pub static ISSUER: RefCell<String> = RefCell::default());
    thread_local!(pub static NONCE: RefCell<String> = RefCell::default());

    fn base64url(data: &[u8]) -> String {
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for c in data.chunks(3) {
            let n = c.iter().enumerate().fold(0, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
            (0..=c.len()).for_each(|i| out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char));
        }
        out
    }

    pub async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply {
        let issuer = ISSUER.with_borrow(String::clone);
        let json = if r.path == "/token" {
            let exp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() + 300;
            let claims = NONCE.with_borrow(|nonce| format!(r#"{{"iss":"{issuer}","aud":"app","sub":"ann","exp":{exp},"nonce":"{nonce}"}}"#));
            format!(r#"{{"id_token":"e30.{}.signature"}}"#, base64url(claims.as_bytes()))
        } else {
            format!(r#"{{"issuer":"{issuer}","authorization_endpoint":"{issuer}/authorize","token_endpoint":"{issuer}/token"}}"#)
        };
        c.out.extend_from_slice(json.as_bytes());
        Reply { status: 200, ctype: "application/json", extra: "", body: Body::Out }
    }
}

#[test]
fn example() {
    pg::test::run(async |schema| {
        let free = || std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map(|a| a.port());
        let (port, provider_port) = (free()?, free()?);
        let issuer = format!("http://127.0.0.1:{provider_port}");
        let env = [("APP_DATABASE_URL", schema.url().to_owned()), ("APP_LISTEN", format!("127.0.0.1:{port}")), ("APP_PUBLIC_URL", "https://app.example".into()),
            ("APP_OIDC_ISSUER", issuer.clone()), ("APP_OIDC_CLIENT_ID", "app".into()), ("APP_OIDC_CLIENT_SECRET", "secret".into())];
        let settings = conf::load_from("APP_", &|name| env.iter().find(|e| e.0 == name).map(|e| e.1.clone().into()), settings).unwrap();
        install(&settings).unwrap();
        rt::spawn(async move { serve(settings.listen).await.unwrap() });
        provider::ISSUER.set(issuer);
        let fake: &'static str = format!("127.0.0.1:{provider_port}").leak();
        rt::spawn(async move { http::serve(fake, &provider::route).await.unwrap() });

        // What a browser does, with the reply's head kept so that its cookies can be read.
        let send = async |line: &str, headers: &str| {
            let io = loop {
                match mote::client::dial("127.0.0.1", port).await {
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
        provider::NONCE.set(param("nonce="));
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
