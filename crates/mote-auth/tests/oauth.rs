//! Two actual HTTP servers on one isolated PostgreSQL schema. No external provider is contacted.
#![cfg(feature = "server")]
mod common;

use mote::{client, http::{self, Body, Ctx, Reply, Req}, json::{self, Val}};
use mote_auth::{OAuth, Proxy, Sessions, oauth::{Config, SCHEMA}};
use mote_pg::{self as pg, Param};
use std::{future::{Future, poll_fn}, io, net::SocketAddr, pin::pin, process::{Child, Command, Stdio}, sync::OnceLock, task::Poll, time::Duration};

const ISSUER: &str = "https://app.example";
const RESOURCE: &str = "https://app.example/mcp";
const RESOURCE_PARAM: &str = "resource=https%3A%2F%2Fapp.example%2Fmcp";
const SESSIONS: Sessions = Sessions::DEFAULT;
const PROOF: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
const CALLBACK: &str = "http%3A%2F%2Flocalhost%3A9061%2Fcb%3Fx%3D1";
const REGISTER: &str = r#"{"client_name":"<img src=x>'&","token_endpoint_auth_method":"none","redirect_uris":["http://localhost:9000/cb?x=1"],"grant_types":["authorization_code","refresh_token"]}"#;
static APP: OnceLock<OAuth> = OnceLock::new();

fn config(resource: &str) -> Config {
    Config { public_url: ISSUER.into(), resource_url: resource.into(), scope: "tools".into(),
        app_name: "Example & Co".into(), login_path: "/login".into(), consent_css: "main { color: green }".into() }
}

async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply {
    APP.get().unwrap().handle(r, c, async |r| SESSIONS.user(r.header("cookie")).await).await
        .unwrap_or(Reply { status: 404, ctype: "text/plain", extra: "", body: Body::Static(b"missing") })
}

#[test]
fn oauth_replica_process() {
    let (Ok(url), Ok(addr)) = (std::env::var("MOTE_OAUTH_REPLICA_DB"), std::env::var("MOTE_OAUTH_REPLICA_ADDR")) else { return };
    common::run(async move {
        pg::configure(url.leak(), 2);
        let mut app = OAuth::new(config(RESOURCE)).unwrap();
        if let Ok(prefix) = std::env::var("MOTE_OAUTH_REPLICA_MOUNT") { app = app.mount(&prefix).unwrap(); }
        if std::env::var_os("MOTE_OAUTH_REPLICA_LIMIT").is_some() { app = app.limit_registrations(Proxy { header: "x-forwarded-for", from_end: 1, peers: &[] }) }
        assert!(APP.set(app).is_ok());
        http::serve(&addr, &route).await.unwrap();
    });
}

fn base64url(b: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    b.chunks(3).flat_map(|c| { let n = c.iter().fold(0u32, |n, &b| n << 8 | u32::from(b)) << (8 * (3 - c.len())); (0..=c.len()).map(move |i| A[(n >> (18 - 6 * i) & 63) as usize] as char) }).collect()
}

struct Replica { process: Child, at: SocketAddr }
impl Replica {
    fn start(url: &str) -> Self { Self::with(url, &[]) }
    fn limited(url: &str) -> Self { Self::with(url, &[("MOTE_OAUTH_REPLICA_LIMIT", "1")]) }
    fn with(url: &str, env: &[(&str, &str)]) -> Self {
        let at = mote::test::address();
        let process = Command::new(std::env::current_exe().unwrap()).args(["--exact", "oauth_replica_process"]).envs(env.iter().copied())
            .env("MOTE_OAUTH_REPLICA_DB", url).env("MOTE_OAUTH_REPLICA_ADDR", at.to_string())
            .stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        Self { process, at }
    }
}
impl Drop for Replica {
    fn drop(&mut self) { let _ = self.process.kill(); let _ = self.process.wait(); }
}

struct Response { status: u16, location: Option<String>, csp: Option<String>, referrer: Option<String>, retry: Option<String>, body: Vec<u8> }
impl Response {
    fn expect(&self, status: u16) {
        // Token and redirect replies can carry live credentials. Report only status and an OAuth error if present.
        assert_eq!(self.status, status, "OAuth error: {:?}", self.field("error"));
    }
    fn field(&self, key: &str) -> Option<String> {
        let mut value = None;
        json::object(&self.body, |k, v| { if k == key && let Val::Str(s) = v { value = Some(s.into_owned()); } true });
        value
    }
    fn hidden(&self, key: &str) -> &str {
        std::str::from_utf8(&self.body).unwrap().split_once(&format!("name={key} value=\"")).unwrap().1.split('"').next().unwrap()
    }
}

async fn send(at: SocketAddr, method: &str, path: &str, headers: &str, body: &str) -> Response {
    let req = format!("{method} {path} HTTP/1.1\r\nhost: app.example\r\nconnection: close\r\n{headers}content-length: {}\r\n\r\n{body}", body.len());
    let io = mote::rt::timeout(Duration::from_millis(500), async {
        loop {
            match client::dial(&at.ip().to_string(), at.port()).await {
                Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
                    let mut yielded = false;
                    poll_fn(|cx| {
                        if std::mem::replace(&mut yielded, true) { return Poll::Ready(()) }
                        cx.waker().wake_by_ref();
                        Poll::Pending
                    }).await;
                }
                r => break r.unwrap(),
            }
        }
    }).await.expect("OAuth replica did not start");
    let mut res = client::send(io, req.as_bytes()).await.unwrap();
    assert_eq!(res.header("cache-control"), Some("no-store"));
    let mut answer = Response { status: res.status, location: res.header("location").map(str::to_owned),
        csp: res.header("content-security-policy").map(str::to_owned), referrer: res.header("referrer-policy").map(str::to_owned), retry: res.header("retry-after").map(str::to_owned), body: Vec::new() };
    while let Some(bytes) = res.next().await.unwrap() { answer.body.extend_from_slice(bytes); }
    answer
}

async fn post(at: SocketAddr, path: &str, headers: &str, body: &str) -> Response {
    send(at, "POST", path, &format!("content-type: application/x-www-form-urlencoded\r\n{headers}"), body).await
}

async fn together(a: impl Future<Output = Response>, b: impl Future<Output = Response>) -> (Response, Response) {
    let (mut a, mut b) = (pin!(a), pin!(b));
    let (mut left, mut right) = (None, None);
    poll_fn(|cx| {
        if left.is_none() && let Poll::Ready(r) = a.as_mut().poll(cx) { left = Some(r); }
        if right.is_none() && let Poll::Ready(r) = b.as_mut().poll(cx) { right = Some(r); }
        if left.is_some() && right.is_some() { Poll::Ready((left.take().unwrap(), right.take().unwrap())) }
        else { Poll::Pending }
    }).await
}

fn authorize(id: &str, callback: &str) -> String {
    format!("/authorize?client_id={id}&redirect_uri={callback}&code_challenge={CHALLENGE}&code_challenge_method=S256&response_type=code&scope=tools&{RESOURCE_PARAM}&state=a%2Bb%26c")
}

fn decision(id: &str, page: &Response, action: &str) -> String {
    format!("client_id={id}&consent={}&decision={action}", page.hidden("consent"))
}

fn query_field<'a>(location: &'a str, key: &str) -> Option<&'a str> {
    location.split_once('?')?.1.split('&').filter_map(|s| s.split_once('=')).find_map(|(k, v)| (k == key).then_some(v))
}

fn exchange(id: &str, code: &str, proof: &str, resource: &str) -> String {
    format!("grant_type=authorization_code&client_id={id}&code={code}&code_verifier={proof}&{resource}")
}

fn refresh(id: &str, token: &str) -> String {
    format!("grant_type=refresh_token&client_id={id}&refresh_token={token}&{RESOURCE_PARAM}")
}

async fn session(subject: &str) -> Result<String, pg::Error> {
    let set = SESSIONS.start(None, subject).await?;
    Ok(format!("cookie: {}\r\n", set.split(';').next().unwrap()))
}

async fn age(sql: &'static str) -> Result<(), pg::Error> {
    pg::get().await?.query(sql, &[], |_| {}).await?;
    Ok(())
}

#[test]
fn mounted_routes_preserve_issuer_and_complete_the_token_lifecycle() {
    pg::test::run(async |schema| {
        let prefix = "/oauth";
        let app = OAuth::new(config(RESOURCE)).unwrap().mount(prefix).unwrap();
        for bad in ["oauth", "//oauth", "/oauth/", "/oauth//nested", "/oauth/..", "/o%61uth"] {
            assert!(OAuth::new(config(RESOURCE)).unwrap().mount(bad).is_err());
        }
        let mut colliding = config(RESOURCE);
        colliding.login_path = "/oauth/authorize".into();
        assert!(OAuth::new(colliding).unwrap().mount(prefix).is_err());
        assert!(app.mounted_return_to("/authorize?x=1").is_none());
        assert!(app.mounted_return_to("/oauthx/authorize?x=1").is_none());
        assert!(app.mounted_return_to("/oauth/authorize?x=1").is_some());
        pg::configure(schema.url().to_owned().leak(), 2);
        pg::migrate(&mut *pg::get().await?, &[(1, mote_auth::SCHEMA), (2, SCHEMA)]).await?;
        let a = Replica::with(schema.url(), &[("MOTE_OAUTH_REPLICA_MOUNT", prefix)]);
        let metadata = send(a.at, "GET", "/.well-known/oauth-authorization-server", "", "").await;
        assert_eq!(metadata.field("issuer").as_deref(), Some(ISSUER));
        assert_eq!(metadata.field("authorization_endpoint").as_deref(), Some("https://app.example/oauth/authorize"));
        let registered = send(a.at, "POST", "/oauth/register", "content-type: application/json\r\n", REGISTER).await;
        registered.expect(201);
        let id = registered.field("client_id").unwrap();
        let url = format!("{prefix}{}", authorize(&id, CALLBACK));
        let login = send(a.at, "GET", &url, "", "").await;
        login.expect(303);
        let back = login.location.unwrap();
        assert!(app.mounted_login_return(back.split_once('?').unwrap().1).as_deref() == Some(url.as_str()));
        let alice = session("alice").await?;
        let page = send(a.at, "GET", &url, &alice, "").await;
        page.expect(200);
        assert!(std::str::from_utf8(&page.body).unwrap().contains("action=\"/oauth/authorize\""));
        let form = decision(&id, &page, "allow");
        let allow = post(a.at, "/oauth/authorize", &format!("{alice}origin: {ISSUER}\r\n"), &form).await;
        allow.expect(303);
        let location = allow.location.unwrap();
        let code = query_field(&location, "code").unwrap();
        let issued = post(a.at, "/oauth/token", "", &exchange(&id, code, PROOF, RESOURCE_PARAM)).await;
        issued.expect(200);
        let first = issued.field("refresh_token").unwrap();
        let rotated = post(a.at, "/oauth/token", "", &refresh(&id, &first)).await;
        rotated.expect(200);
        let current = rotated.field("refresh_token").unwrap();
        post(a.at, "/oauth/revoke", "", &format!("client_id={id}&token={current}")).await.expect(200);
        let refused = post(a.at, "/oauth/token", "", &refresh(&id, &current)).await;
        refused.expect(400);
        assert_eq!(refused.field("error").as_deref(), Some("invalid_grant"));
        Ok(())
    });
}

#[test]
fn oauth_across_replicas_checks_consent_tokens_replay_and_limits() {
    pg::test::run(async |schema| {
        let app = OAuth::new(config(RESOURCE)).unwrap();
        pg::configure(schema.url().to_owned().leak(), 2);
        pg::migrate(&mut *pg::get().await?, &[(1, mote_auth::SCHEMA), (2, SCHEMA)]).await?;
        let a = Replica::start(schema.url());
        let metadata = send(a.at, "GET", "/.well-known/oauth-authorization-server", "", "").await;
        metadata.expect(200);
        let b = Replica::start(schema.url());
        assert_eq!(metadata.field("issuer").as_deref(), Some(ISSUER));
        assert!(std::str::from_utf8(&metadata.body).unwrap().contains("\"authorization_response_iss_parameter_supported\":true"));

        let ct = "content-type: application/json\r\n";
        for bad in ["javascript:alert(1)", "data:text/html,test", "https://name@evil.example/cb", "https://example.com\\evil", "http://127.1/cb",
            "http://2130706433/cb", "http://localhost.evil.example/cb", "http://example.com/cb", "https://example.com/cb#fragment",
            "https://example.com/cb?%63ode=x", "https://example.com/cb?%ff=x", "https://example.com%2F.evil/cb", "app:/cb"] {
            let reg = REGISTER.replace("http://localhost:9000/cb?x=1", bad);
            let res = send(a.at, "POST", "/register", ct, &reg).await;
            res.expect(400);
            assert!(res.location.is_none());
        }
        for auth in ["", r#", "token_endpoint_auth_method":"client_secret_basic""#,
            r#", "token_endpoint_auth_method":"client_secret_post""#] {
            let reg = format!(r#"{{"redirect_uris":["https://client.example/cb"],
                "response_types":["token","code"], "grant_types":["implicit","authorization_code","refresh_token"]{auth}}}"#);
            let result = send(a.at, "POST", "/register", ct, &reg).await;
            result.expect(201);
            assert_eq!(result.field("token_endpoint_auth_method").as_deref(), Some("none"));
            let body = std::str::from_utf8(&result.body).unwrap();
            assert!(body.contains(r#""response_types":["code"]"#));
            assert!(body.contains(r#""grant_types":["authorization_code","refresh_token"]"#));
            assert!(!body.contains("client_secret"));
        }
        for types in [r#""response_types":["token"]"#, r#""grant_types":["refresh_token"]"#, r#""grant_types":[]"#] {
            let reg = format!(r#"{{"redirect_uris":["https://client.example/cb"],{types}}}"#);
            send(a.at, "POST", "/register", ct, &reg).await.expect(400);
        }
        send(a.at, "POST", "/register", ct, &"x".repeat(8193)).await.expect(400);
        let registered = send(a.at, "POST", "/register", ct, REGISTER).await;
        registered.expect(201);
        let id = registered.field("client_id").unwrap();
        let other = send(a.at, "POST", "/register", ct, REGISTER).await.field("client_id").unwrap();

        let url = authorize(&id, CALLBACK);
        let login = send(b.at, "GET", &url, "", "").await;
        login.expect(303);
        let back = login.location.unwrap();
        assert!(back.starts_with("/login?return_to=%2Fauthorize%3F"));
        assert!(OAuth::login_return(back.split_once('?').unwrap().1).as_deref() == Some(&url));
        assert!(OAuth::return_to(&url).is_some());
        for bad in ["//evil.example", "/authorize%3Fclient=x", "https://app.example/authorize?x=1", "/authorize?x=%0A"] {
            assert!(OAuth::return_to(bad).is_none());
        }
        let alice = session("alice").await?;
        let bob = session("bob").await?;
        let same = format!("{alice}origin: {ISSUER}\r\nsec-fetch-site: same-origin\r\n");
        let wrong_user = format!("{bob}origin: {ISSUER}\r\n");
        let native = "cursor://_native&client/oauth/callback";
        let native_reg = REGISTER.replace("http://localhost:9000/cb?x=1", native);
        let registered = send(a.at, "POST", "/register", ct, &native_reg).await;
        registered.expect(201);
        let native_id = registered.field("client_id").unwrap();
        let native_url = authorize(&native_id, "cursor%3A%2F%2F_native%26client%2Foauth%2Fcallback");
        let page = send(b.at, "GET", &native_url, &alice, "").await;
        page.expect(200);
        assert!(std::str::from_utf8(&page.body).unwrap().contains("cursor://_native&amp;client"));
        assert!(!page.csp.as_ref().unwrap().contains("form-action"));
        let denied = post(a.at, "/authorize", &same, &decision(&native_id, &page, "deny")).await;
        denied.expect(303);
        assert!(denied.location.unwrap().starts_with(&format!("{native}?error=access_denied&")));
        for bad in [authorize(&id, "http%3A%2F%2F127.0.0.1%3A9061%2Fcb%3Fx%3D1"), authorize(&id, "http%3A%2F%2Flocalhost%3A9061%2Fcb%3Fx%3D2"),
            url.replace("S256", "plain"), format!("{url}&%73tate=second")] {
            let res = send(a.at, "GET", &bad, &alice, "").await;
            res.expect(400);
            assert!(res.location.is_none());
        }
        let repeated = format!("{RESOURCE_PARAM}&{RESOURCE_PARAM}");
        let bad_resources = [("resource=", "invalid_target"), ("resource=https%3A%2F%2Fapp.example%2Fother", "invalid_target"),
            (repeated.as_str(), "invalid_request")];
        for (resource, error) in bad_resources {
            let res = send(a.at, "GET", &url.replace(RESOURCE_PARAM, resource), &alice, "").await;
            res.expect(400);
            assert_eq!(res.field("error").as_deref(), Some(error));
            assert!(res.location.is_none());
        }
        let resource_suffix = format!("&{RESOURCE_PARAM}");
        let page = send(b.at, "GET", &url.replace(&resource_suffix, ""), &alice, "").await;
        page.expect(200);
        let html = std::str::from_utf8(&page.body).unwrap();
        assert!(html.contains("&lt;img src=x&gt;&#39;&amp;") && html.contains("http://localhost:9061") && html.contains("Example &amp; Co"));
        assert!(!html.contains("<img") && !html.contains("<script"));
        assert!(html.contains(r#"<meta name=viewport content="width=device-width,initial-scale=1">"#));
        for class in ["oauth-consent", "oauth-client", "oauth-destination", "oauth-scope"] {
            assert!(html.contains(&format!("class={class}>")));
        }
        let csp = page.csp.as_ref().unwrap();
        assert!(csp.contains("default-src 'none'") && csp.contains("frame-ancestors 'none'")
            && csp.contains("font-src 'self';") && csp.contains("style-src 'sha256-"));
        // With no-referrer, browsers would send the form with a null origin.
        assert_eq!(page.referrer.as_deref(), Some("same-origin"));
        let allow = decision(&id, &page, "allow");
        for headers in [alice.clone(), format!("{alice}origin: null\r\n"), format!("{alice}origin: null\r\nsec-fetch-site: cross-site\r\n"), format!("{alice}origin: https://evil.example\r\nsec-fetch-site: same-origin\r\n"),
            format!("{alice}origin: {ISSUER}\r\nsec-fetch-site: same-site\r\n")] {
            post(a.at, "/authorize", &headers, &allow).await.expect(403);
        }
        post(a.at, "/authorize", &wrong_user, &allow).await.expect(400);
        post(a.at, "/authorize", &same, &decision(&other, &page, "allow")).await.expect(400);
        let decided = post(a.at, "/authorize", &same, &allow).await;
        decided.expect(303);
        let location = decided.location.unwrap();
        assert!(location.starts_with("http://localhost:9061/cb?x=1&"));
        assert_eq!(query_field(&location, "iss"), Some("https%3A%2F%2Fapp.example"));
        assert_eq!(query_field(&location, "state"), Some("a%2Bb%26c"));
        // A double click: the browser drops the first answer and shows the second.
        let again = post(b.at, "/authorize", &same, &allow).await;
        again.expect(303);
        assert!(again.location.as_ref() == Some(&location));
        post(b.at, "/authorize", &wrong_user, &allow).await.expect(400);
        let code = query_field(&location, "code").unwrap();
        assert_eq!(app.active_connections("alice", 100, |_| panic!("unused code listed")).await?, 0);
        for form in [exchange(&other, code, PROOF, RESOURCE_PARAM), exchange(&id, code, &"A".repeat(43), RESOURCE_PARAM),
            format!("{}&redirect_uri=http%3A%2F%2Flocalhost%3A9062%2Fcb%3Fx%3D1", exchange(&id, code, PROOF, RESOURCE_PARAM))] {
            post(b.at, "/token", "", &form).await.expect(400);
        }
        for (resource, error) in bad_resources {
            let res = post(b.at, "/token", "", &exchange(&id, code, PROOF, resource)).await;
            res.expect(400);
            assert_eq!(res.field("error").as_deref(), Some(error));
        }
        let form = exchange(&id, code, PROOF, RESOURCE_PARAM);
        let form = form.strip_suffix(&resource_suffix).unwrap();
        let issued = post(b.at, "/token", "", form).await;
        issued.expect(200);
        // Not once the code is spent: the client would present it twice and lose its tokens.
        post(b.at, "/authorize", &same, &allow).await.expect(400);
        let access = issued.field("access_token").unwrap();
        let renew = issued.field("refresh_token").unwrap();
        let who = app.check(&access).await?.unwrap();
        assert!(who.subject == "alice" && who.client_id == id && who.client_name == "<img src=x>'&");
        assert!(app.check(&renew).await?.is_none());
        assert!(OAuth::new(config("https://app.example/other")).unwrap().check(&access).await?.is_none());
        let mut wrong = config(RESOURCE);
        wrong.public_url = "https://other.example".into();
        assert!(OAuth::new(wrong).unwrap().check(&access).await?.is_none());
        let mut first_used = None;
        assert_eq!(app.connections("alice", |c| { assert!(c.id == id); first_used = c.last_used; }).await?, 1);
        assert!(first_used.is_some());
        assert_eq!(app.active_connections("alice", 0, |_| panic!("zero limit")).await?, 0);
        assert_eq!(app.active_connections("alice", 1, |c| {
            assert_eq!(c.connection.id, id);
            assert!(c.expires > c.connection.created);
        }).await?, 1);
        assert_eq!(app.active_connections("bob", 100, |_| panic!("wrong subject")).await?, 0);
        let mut wrong_scope = config(RESOURCE);
        wrong_scope.scope = "other".into();
        assert_eq!(OAuth::new(wrong_scope).unwrap().active_connections("alice", 100, |_| panic!("wrong scope")).await?, 0);
        app.check(&access).await?;
        app.connections("alice", |c| assert_eq!(c.last_used, first_used)).await?;
        age("UPDATE mote_oauth_connections SET last_used = statement_timestamp() - interval '61 minutes'").await?;
        app.check(&access).await?;
        app.connections("alice", |c| assert!(c.last_used > first_used)).await?;
        assert_eq!(app.connections("bob", |_| panic!("wrong subject")).await?, 0);
        let mut stored = false;
        pg::get().await?.query("SELECT 1 FROM mote_oauth_tokens t JOIN mote_oauth_grants g ON g.code_hash = t.grant_hash
            WHERE t.access_hash = sha256(convert_to($1,'UTF8')) AND t.refresh_hash = sha256(convert_to($2,'UTF8'))
            AND g.code_hash = sha256(convert_to($3,'UTF8'))", &[Param::Text(&access),Param::Text(&renew),Param::Text(code)], |_| stored = true).await?;
        assert!(stored);

        let rotate = refresh(&id, &renew);
        for (resource, error) in bad_resources {
            let res = post(b.at, "/token", "", &rotate.replace(RESOURCE_PARAM, resource)).await;
            res.expect(400);
            assert_eq!(res.field("error").as_deref(), Some(error));
        }
        let rotate = rotate.strip_suffix(&resource_suffix).unwrap();
        let (rotated, concurrent) = together(post(a.at, "/token", "", rotate), post(b.at, "/token", "", rotate)).await;
        rotated.expect(200);
        concurrent.expect(200);
        let successor = rotated.field("refresh_token").unwrap();
        let new_access = rotated.field("access_token").unwrap();
        assert!(successor != renew && new_access != access);
        assert!(concurrent.field("refresh_token").as_deref() == Some(&successor) && concurrent.field("access_token").as_deref() == Some(&new_access));
        drop(a);
        let a = Replica::start(schema.url());
        let retry = post(a.at, "/token", "", &refresh(&id, &renew)).await;
        retry.expect(200);
        assert!(retry.field("refresh_token").as_deref() == Some(&successor) && retry.field("access_token").as_deref() == Some(&new_access));
        assert!(app.check(&new_access).await?.is_some());
        post(b.at, "/token", "", form).await.expect(400);
        assert!(app.check(&access).await?.is_none() && app.check(&new_access).await?.is_none());
        post(b.at, "/authorize", &same, &allow).await.expect(400);

        let denied = send(a.at, "GET", &url, &alice, "").await;
        let null = format!("{alice}origin: null\r\nsec-fetch-site: same-origin\r\n");
        let denial = post(b.at, "/authorize", &null, &decision(&id, &denied, "deny")).await;
        denial.expect(303);
        let denied_url = denial.location.unwrap();
        assert_eq!(query_field(&denied_url, "error"), Some("access_denied"));
        assert_eq!(query_field(&denied_url, "iss"), Some("https%3A%2F%2Fapp.example"));
        assert!(query_field(&denied_url, "code").is_none());

        let issue = async || {
            let page = send(a.at, "GET", &url, &alice, "").await;
            let allow = post(b.at, "/authorize", &same, &decision(&id, &page, "allow")).await;
            allow.expect(303);
            let loc = allow.location.unwrap();
            exchange(&id, query_field(&loc, "code").unwrap(), PROOF, RESOURCE_PARAM)
        };
        let page = send(a.at, "GET", &url, &alice, "").await;
        let allowed = post(b.at, "/authorize", &same, &decision(&id, &page, "allow")).await.location.unwrap();
        post(a.at, "/authorize", &same, &decision(&id, &page, "deny")).await.expect(303);
        post(a.at, "/token", "", &exchange(&id, query_field(&allowed, "code").unwrap(), PROOF, RESOURCE_PARAM)).await.expect(400);
        post(a.at, "/authorize", &same, &decision(&id, &page, "allow")).await.expect(400);
        let page = send(a.at, "GET", &url, &alice, "").await;
        post(b.at, "/authorize", &same, &decision(&id, &page, "allow")).await.expect(303);
        age("UPDATE mote_oauth_consent SET expires_at = expires_at - interval '10 seconds'").await?;
        post(a.at, "/authorize", &same, &decision(&id, &page, "allow")).await.expect(400);
        let expired = issue().await;
        age("UPDATE mote_oauth_grants SET code_expires = clock_timestamp() - interval '1 second'").await?;
        post(a.at, "/token", "", &expired).await.expect(400);
        let redeem = issue().await;
        let another = post(a.at, "/token", "", &redeem).await;
        another.expect(200);
        let old = another.field("refresh_token").unwrap();
        age("UPDATE mote_oauth_tokens SET expires_at = statement_timestamp() - interval '1 second'").await?;
        assert!(app.check(&another.field("access_token").unwrap()).await?.is_none());
        let update = post(b.at, "/token", "", &refresh(&id, &old)).await;
        update.expect(200);
        let updated_access = update.field("access_token").unwrap();
        age("UPDATE mote_oauth_tokens SET rotated_at = statement_timestamp() - interval '11 seconds' WHERE rotated_at IS NOT NULL").await?;
        post(a.at, "/token", "", &refresh(&id, &old)).await.expect(400);
        assert!(app.check(&updated_access).await?.is_none());

        let redeem = issue().await;
        let revoked = post(a.at, "/token", "", &redeem).await;
        let a_token = revoked.field("access_token").unwrap();
        let r_token = revoked.field("refresh_token").unwrap();
        post(b.at, "/revoke", "", &format!("client_id={other}&token={r_token}")).await.expect(200);
        assert!(app.check(&a_token).await?.is_some());
        post(b.at, "/revoke", "", &format!("client_id={id}&token={r_token}&token_type_hint=access_token")).await.expect(200);
        assert!(app.check(&a_token).await?.is_none());

        let redeem = issue().await;
        let pending = send(b.at, "GET", &url, &alice, "").await;
        let tokens = post(a.at, "/token", "", &redeem).await;
        let a_token = tokens.field("access_token").unwrap();
        assert!(!app.disconnect("bob", &id).await? && app.check(&a_token).await?.is_some());
        assert!(app.disconnect("alice", &id).await? && app.check(&a_token).await?.is_none());
        post(b.at, "/authorize", &same, &decision(&id, &pending, "allow")).await.expect(400);
        assert_eq!(app.connections("alice", |_| ()).await?, 0);
        assert_eq!(app.active_connections("alice", 100, |_| panic!("disconnected client listed")).await?, 0);

        let redeem = issue().await;
        let (left, right) = together(post(a.at, "/token", "", &redeem), post(b.at, "/token", "", &redeem)).await;
        let (good, replay) = if left.status == 200 { (left, right) } else { (right, left) };
        good.expect(200);
        replay.expect(400);
        assert!(app.check(&good.field("access_token").unwrap()).await?.is_none());
        assert!(app.disconnect("alice", &id).await?);

        let unknown = "A".repeat(43);
        let refused = post(a.at, "/token", "", &refresh(&id, &unknown)).await;
        assert_eq!((refused.status, refused.field("error").as_deref()), (400, Some("invalid_grant")));
        age("UPDATE mote_oauth_clients SET created_at = statement_timestamp() - interval '25 hours'").await?;
        app.prune().await?;
        send(a.at, "GET", &url, &alice, "").await.expect(400);
        // It tells a client to register again. After invalid_grant it would ask the person, who would only see an error.
        for form in [redeem, refresh(&id, &unknown)] {
            let gone = post(a.at, "/token", "", &form).await;
            assert_eq!((gone.status, gone.field("error").as_deref()), (400, Some("invalid_client")));
        }
        age("INSERT INTO mote_oauth_clients (id, issuer, name, redirects, refresh)
            SELECT 'seed-' || i, 'https://app.example', 'seed', ARRAY['https://client.example'], false FROM generate_series(1,100) i").await?;
        send(b.at, "POST", "/register", ct, REGISTER).await.expect(429);
        // The process that heard no does not ask again for a while, so a flood stays away from the database.
        age("DELETE FROM mote_oauth_clients").await?;
        send(b.at, "POST", "/register", ct, REGISTER).await.expect(429);
        send(a.at, "POST", "/register", ct, REGISTER).await.expect(201);
        Ok(())
    });
}

#[test]
fn every_request_has_room_for_these_routes_in_4_kb() {
    // `mote check` names larger ones, and each request of the app would take that much memory. A request cannot be made
    // here, so the sizes are of futures that nobody runs.
    fn size<F>(_: impl FnOnce(&'static OAuth, &'static Req<'static>, &'static mut Ctx) -> F) -> usize { size_of::<F>() }
    let handle = size(|o, r, c| o.handle(r, c, async |r| SESSIONS.user(r.header("cookie")).await));
    let route = size(|_, r, c| route(r, c));
    println!("handle {handle}, route {route}");
    assert!(handle < 3072 && route < 3584, "{handle} {route}");
}

#[test]
fn one_address_cannot_use_up_the_registrations_of_everybody() {
    pg::test::run(async |schema| {
        pg::configure(schema.url().to_owned().leak(), 2);
        pg::migrate(&mut *pg::get().await?, &[(1, SCHEMA)]).await?;
        let a = Replica::limited(schema.url());
        let from = |address: &str, forged: &str| format!("content-type: application/json\r\nx-forwarded-for: {forged}\r\nX-Forwarded-For: {address}\r\n");
        let clients = async || { let mut n = 0; pg::get().await?.query("SELECT count(*) FROM mote_oauth_clients", &[], |mut r| n = r.int8().unwrap().unwrap()).await?; Ok::<_, pg::Error>(n) };
        // A new forged address each time, before what the proxy adds. Garbage counts too, and nothing is read of it.
        for n in 0..20 {
            let answer = send(a.at, "POST", "/register", &from("198.51.100.7", &format!("203.0.113.{n}")), if n == 0 { "{" } else { REGISTER }).await;
            answer.expect(match n { 0 => 400, 1..5 => 201, _ => 429 });
            if n >= 5 { assert_eq!((answer.field("error").as_deref(), answer.retry.as_deref()), (Some("temporarily_unavailable"), Some("6"))); }
        }
        assert_eq!(clients().await?, 4);
        send(a.at, "POST", "/register", &from("198.51.100.8", ""), REGISTER).await.expect(201);
        // Each copy counts for itself.
        let b = Replica::limited(schema.url());
        send(b.at, "POST", "/register", &from("198.51.100.7", ""), REGISTER).await.expect(201);
        // Many addresses still meet the limit that all share.
        age("INSERT INTO mote_oauth_clients (id, issuer, name, redirects, refresh)
            SELECT 'seed-' || i, 'https://app.example', 'seed', ARRAY['https://client.example'], false FROM generate_series(1,93) i").await?;
        send(a.at, "POST", "/register", &from("192.0.2.1", ""), REGISTER).await.expect(201);
        send(a.at, "POST", "/register", &from("192.0.2.2", ""), REGISTER).await.expect(429);
        assert_eq!(clients().await?, 100);
        Ok(())
    });
}

#[test]
fn full_registration_evicts_oldest_unused_clients_across_replicas() {
    pg::test::run(async |schema| {
        pg::configure(schema.url().to_owned().leak(), 2);
        pg::migrate(&mut *pg::get().await?, &[(1, SCHEMA)]).await?;
        age("INSERT INTO mote_oauth_clients (id, issuer, name, redirects, refresh, created_at)
            SELECT id, 'https://app.example', id, ARRAY['https://client.example'], false,
                statement_timestamp() - make_interval(mins => minutes)
            FROM (VALUES ('connected', 50), ('pending', 40), ('oldest', 30), ('next', 20)) AS clients(id, minutes)
            UNION ALL SELECT 'young-' || i, 'https://app.example', 'young', ARRAY['https://client.example'], false,
                statement_timestamp() - interval '5 minutes' FROM generate_series(1, 9996) i").await?;
        age("INSERT INTO mote_oauth_connections (client, resource, subject) VALUES ('connected','https://app.example/mcp','owner')").await?;
        age("INSERT INTO mote_oauth_consent (hash, client, resource, scope, subject, redirect, challenge)
            VALUES ('\\x01','pending','https://app.example/mcp','tools','owner','https://client.example','\\x02')").await?;
        let a = Replica::start(schema.url());
        let ct = "content-type: application/json\r\n";
        send(a.at, "POST", "/register", ct, REGISTER).await.expect(201);
        let remains = |id| async move {
            Ok::<_, pg::Error>(pg::get().await?.query("SELECT 1 FROM mote_oauth_clients WHERE id = $1",
                &[Param::Text(id)], |_| {}).await? == 1)
        };
        assert!(!remains("oldest").await? && remains("next").await?);
        let b = Replica::start(schema.url());
        let (left, right) = together(send(a.at, "POST", "/register", ct, REGISTER), send(b.at, "POST", "/register", ct, REGISTER)).await;
        assert!(matches!((left.status, right.status), (201, 429) | (429, 201)));
        assert!(!remains("next").await? && remains("connected").await? && remains("pending").await? && remains("young-1").await?);
        let mut count = 0;
        pg::get().await?.query("SELECT count(*) FROM mote_oauth_clients", &[], |mut r| count = r.int8().unwrap().unwrap()).await?;
        assert_eq!(count, 10_000);
        Ok(())
    });
}

/// What one person does with a client must not close it, or registration, to the others.
#[test]
fn one_person_cannot_use_up_what_others_need() {
    pg::test::run(async |schema| {
        let app = OAuth::new(config(RESOURCE)).unwrap();
        pg::configure(schema.url().to_owned().leak(), 2);
        pg::migrate(&mut *pg::get().await?, &[(1, mote_auth::SCHEMA), (2, SCHEMA)]).await?;
        let a = Replica::start(schema.url());
        let registered = send(a.at, "POST", "/register", "content-type: application/json\r\n", REGISTER).await;
        registered.expect(201);
        let id = registered.field("client_id").unwrap();
        let (alice, bob) = (session("alice").await?, session("bob").await?);
        let url = authorize(&id, CALLBACK);
        // Some services register once for all of their users. Alice opens the page again and again.
        age("INSERT INTO mote_oauth_consent (hash, client, resource, scope, subject, redirect, challenge)
            SELECT sha256(i::text::bytea), id, 'https://app.example/mcp', 'tools', 'alice', 'https://client.example', '\\x02'
            FROM mote_oauth_clients, generate_series(1, 64) i").await?;
        send(a.at, "GET", &url, &alice, "").await.expect(429);
        send(a.at, "GET", &url, &bob, "").await.expect(200);

        // A person with 100 connected clients and 40 sign-ins of one of them, some being redeemed.
        age("DELETE FROM mote_oauth_consent").await?;
        age("WITH n AS (INSERT INTO mote_oauth_clients (id, issuer, name, redirects, refresh)
                SELECT 'seed-' || i, 'https://app.example', 'seed', ARRAY['https://client.example'], true FROM generate_series(1, 100) i RETURNING id)
            INSERT INTO mote_oauth_connections (client, resource, subject, last_used)
                SELECT id, 'https://app.example/mcp', 'alice', now() - make_interval(hours => right(id, -5)::int) FROM n
                UNION ALL SELECT 'seed-100', 'https://app.example/mcp', 'bob', now() - interval '80 days'").await?;
        age("INSERT INTO mote_oauth_connections (client, resource, subject, last_used) SELECT id, 'https://app.example/mcp', 'alice', now() FROM mote_oauth_clients WHERE id NOT LIKE 'seed-%'").await?;
        age("INSERT INTO mote_oauth_grants (code_hash, connection, scope, redirect, challenge, code_expires, expires_at, used)
            SELECT sha256(i::text::bytea), c.id, 'tools', 'https://client.example', '\\x02', now() - make_interval(hours => i), now() + interval '80 days', true
            FROM mote_oauth_connections c, generate_series(1, 40) i WHERE c.client NOT LIKE 'seed-%'").await?;
        let same = format!("{alice}origin: {ISSUER}\r\n");
        let page = send(a.at, "GET", &url, &alice, "").await;
        let allowed = post(a.at, "/authorize", &same, &decision(&id, &page, "allow")).await;
        allowed.expect(303);
        let location = allowed.location.unwrap();
        let tokens = post(a.at, "/token", "", &exchange(&id, query_field(&location, "code").unwrap(), PROOF, RESOURCE_PARAM)).await;
        tokens.expect(200);
        assert!(app.check(&tokens.field("access_token").unwrap()).await?.is_some());
        // Whoever finds an old refresh token and reads the database must not get from one to the other to the current one.
        let first = tokens.field("refresh_token").unwrap();
        let second = post(a.at, "/token", "", &refresh(&id, &first)).await.field("refresh_token").unwrap();
        let third = post(a.at, "/token", "", &refresh(&id, &second)).await;
        third.expect(200);
        let mut salts = Vec::new();
        pg::get().await?.query("SELECT salt FROM mote_oauth_tokens ORDER BY generation", &[], |mut r| salts.push(r.bytea().unwrap().map(<[u8]>::to_vec))).await?;
        let successor = |old: &str, salt: &[u8]| mote::hash::hmac_sha256(old.as_bytes(), &[&[1], salt].concat());
        let stored = |token: &str| mote::hash::sha256(token.as_bytes());
        assert_eq!(salts.len(), 3);
        assert!(stored(&base64url(&successor(&second, salts[1].as_ref().unwrap()))) == stored(&third.field("refresh_token").unwrap()));
        assert!(base64url(&successor(&first, salts[0].as_ref().unwrap())) != second, "the first link is cut");
        let (mut clients, mut oldest) = (0, false);
        app.connections("alice", |c| { clients += 1; oldest |= c.id == "seed-100"; }).await?;
        assert_eq!((clients, oldest), (100, false), "the one unused for longest makes room");
        assert_eq!(app.connections("bob", |_| ()).await?, 1);
        let mut grants = (0, 0);
        pg::get().await?.query("SELECT count(*), count(*) FILTER (WHERE code_hash = sha256('31')) FROM mote_oauth_grants", &[],
            |mut r| grants = (r.int8().unwrap().unwrap(), r.int8().unwrap().unwrap())).await?;
        assert_eq!(grants, (32, 1));
        Ok(())
    });
}
