//! Sign-in with any OpenID Connect provider, when `APP_OIDC_ISSUER` is set.
use crate::{fail, internal, json};
use mote::{http::{Body, Ctx, Reply, Req}, json as j, log::{self, F}};
use mote_auth::{Config, Provider, Sessions, same_origin};
use std::sync::LazyLock;

const SESSIONS: Sessions = Sessions::DEFAULT;
struct SignIn { origin: String, provider: Provider }

/// None when sign-in is not configured. Wrong configuration stops the app at startup.
static SIGN_IN: LazyLock<Option<SignIn>> = LazyLock::new(|| {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let issuer = env("APP_OIDC_ISSUER")?;
    let origin = env("APP_PUBLIC_URL").expect("APP_OIDC_ISSUER needs APP_PUBLIC_URL").trim_end_matches('/').to_owned();
    let provider = Provider::new(Config {
        issuer,
        client_id: env("APP_OIDC_CLIENT_ID").expect("APP_OIDC_ISSUER needs APP_OIDC_CLIENT_ID"),
        client_secret: env("APP_OIDC_CLIENT_SECRET"),
        redirect_uri: format!("{origin}/auth/callback"),
    });
    Some(SignIn { origin, provider: provider.unwrap_or_else(|e| panic!("{e}")) })
});

pub fn configure() { LazyLock::force(&SIGN_IN); }

fn redirect(c: &mut Ctx, status: u16, to: &str) -> Reply {
    c.header("location", to);
    Reply { status, ctype: "text/plain", extra: "cache-control: no-store\r\n", body: Body::Static(b"") }
}

/// The sign-in routes, and the cross-site check in front of everything that changes state.
pub async fn route(r: &Req<'_>, c: &mut Ctx) -> Option<Reply> {
    let s = SIGN_IN.as_ref()?;
    // /mcp has its own Origin rule and reads no cookies.
    if r.path != "/mcp" && !same_origin(r, &s.origin) { return Some(fail(403, r#"{"error":"cross_site"}"#)) }
    let cookies = r.header("cookie");
    Some(match (r.method, r.path) {
        ("GET", "/auth/login") => match s.provider.begin().await {
            Ok(b) => { c.header("set-cookie", &b.cookie); redirect(c, 302, &b.location) }
            Err(e) => internal(&e),
        },
        ("GET", "/auth/callback") => {
            c.header("set-cookie", Provider::CLEAR_COOKIE);
            match s.provider.finish(r.query, cookies).await {
                Ok(who) => match SESSIONS.start(cookies, who.subject()).await {
                    Ok(cookie) => { c.header("set-cookie", &cookie); redirect(c, 303, "/") }
                    Err(e) => internal(&e),
                },
                Err(e) => { log::event("warn", "sign-in failed", &[("error", F::S(&e.to_string()))]); fail(403, r#"{"error":"sign_in_failed"}"#) }
            }
        }
        ("POST", "/auth/logout") => match SESSIONS.end(cookies).await {
            Ok(cookie) => { c.header("set-cookie", &cookie); redirect(c, 303, "/") }
            Err(e) => internal(&e),
        },
        ("GET", "/api/me") => match SESSIONS.user(cookies).await {
            Ok(Some(subject)) => { c.out.extend_from_slice(b"{\"subject\":"); j::str(&mut c.out, subject.as_bytes()); c.out.push(b'}'); json(200) }
            Ok(None) => fail(401, r#"{"error":"signed_out"}"#),
            Err(e) => internal(&e),
        },
        _ => return None,
    })
}
