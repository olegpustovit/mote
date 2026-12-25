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
