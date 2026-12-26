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
