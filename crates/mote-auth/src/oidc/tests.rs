use super::*;
use std::{cell::RefCell, pin::pin, task::{Context, Poll, Waker}};

const ISSUER: &str = "https://id.example";
const NOW: i64 = 1_800_000_000;

fn now<T>(f: impl Future<Output = T>) -> T {
    match pin!(f).poll(&mut Context::from_waker(Waker::noop())) { Poll::Ready(v) => v, Poll::Pending => panic!("pending") }
}

/// A provider in memory. It does not forget codes, so replay refusal is the client's own.
struct Fake {
    discovery: String,
    /// Claims of the next token; `NONCE` is replaced by the one from the authorization request.
    claims: String,
    status: u16,
    nonce: RefCell<String>,
    challenge: RefCell<String>,
    token_requests: RefCell<Vec<(String, String)>>,
}
fn claims() -> String { format!(r#"{{"iss":"{ISSUER}","aud":"app","exp":{},"sub":"user-1","nonce":"NONCE","email":"a@example.com","email_verified":true,"name":"Ann \u00e9"}}"#, NOW + 300) }
fn fake() -> Fake {
    Fake {
        discovery: format!(r#"{{"issuer":"{ISSUER}","authorization_endpoint":"{ISSUER}/authorize","token_endpoint":"{ISSUER}/token","code_challenge_methods_supported":["plain","S256"]}}"#),
        claims: claims(), status: 200, nonce: RefCell::default(), challenge: RefCell::default(), token_requests: RefCell::default(),
    }
}
impl Transport for Fake {
    async fn send(&self, to: &str, headers: &str, form: Option<&str>) -> io::Result<(u16, Vec<u8>)> {
        if to == format!("{ISSUER}/.well-known/openid-configuration") { return Ok((200, self.discovery.clone().into_bytes())) }
        let form = form.expect("a token request");
        assert_eq!(to, format!("{ISSUER}/token"));
        let verifier = param(form, "code_verifier").unwrap().unwrap();
        assert_eq!(base64url(&sha256(verifier.as_bytes())), *self.challenge.borrow(), "PKCE");
        self.token_requests.borrow_mut().push((headers.to_owned(), form.to_owned()));
        let jwt = format!("{}.{}.sig", base64url(br#"{"alg":"RS256"}"#), base64url(self.claims.replace("NONCE", &self.nonce.borrow()).as_bytes()));
        Ok((self.status, format!(r#"{{"access_token":"a","id_token":"{jwt}","token_type":"Bearer"}}"#).into_bytes()))
    }
}

fn provider(secret: Option<&str>) -> Provider {
    Provider::new(Config { issuer: ISSUER.into(), client_id: "app".into(), client_secret: secret.map(Into::into), redirect_uri: "https://app.example/auth/callback".into() }).unwrap()
}
/// The browser visits the provider and comes back: the callback query and the cookie it holds.
fn visit(p: &Provider, f: &Fake) -> (String, String) {
    let b = now(p.begin_via(f)).unwrap();
    let query = b.location.split_once('?').unwrap().1;
    let get = |n| param(query, n).unwrap().unwrap();
    assert_eq!((get("response_type").as_str(), get("client_id").as_str(), get("redirect_uri").as_str(), get("scope").as_str(), get("code_challenge_method").as_str()),
        ("code", "app", "https://app.example/auth/callback", "openid email profile", "S256"));
    *f.nonce.borrow_mut() = get("nonce");
    *f.challenge.borrow_mut() = get("code_challenge");
    assert!(b.cookie.starts_with("__Host-oidc=") && b.cookie.ends_with("; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=600"), "{}", b.cookie);
    (format!("code=the%20code&state={}", get("state")), b.cookie.split_once(';').unwrap().0.to_owned())
}
fn sign_in(p: &Provider, f: &Fake, query: &str, cookie: &str) -> Result<Identity, Error> { now(p.finish_via(f, query, Some(cookie), NOW)) }
#[track_caller]
fn refused(r: Result<Identity, Error>, why: &str) {
    let e = r.expect_err(why).to_string();
    assert!(e.contains(why), "{e} instead of {why}");
}

#[test]
fn signs_in() {
    for secret in [None, Some("s3cr:t")] {
        let (p, f) = (provider(secret), fake());
        let (query, cookie) = visit(&p, &f);
        let who = sign_in(&p, &f, &query, &format!("other=1; {cookie}")).unwrap();
        assert_eq!((who.issuer(), who.subject(), who.email(), who.name()), (ISSUER, "user-1", Some("a@example.com"), Some("Ann é")));
        let (headers, form) = f.token_requests.borrow()[0].clone();
        assert!(form.starts_with("grant_type=authorization_code&code=the%20code&redirect_uri=https%3A%2F%2Fapp.example%2Fauth%2Fcallback&code_verifier="), "{form}");
        // app:s3cr%3At
        assert_eq!(headers.contains("authorization: Basic YXBwOnMzY3IlM0F0\r\n"), secret.is_some(), "{headers}");
        assert_eq!(form.contains("client_id=app"), secret.is_none());
    }
}

#[test]
fn post_authentication_when_that_is_all_the_provider_takes() {
    let p = provider(Some("s"));
    let mut f = fake();
    f.discovery = f.discovery.replace('}', r#","token_endpoint_auth_methods_supported":["client_secret_post"]}"#);
    let (query, cookie) = visit(&p, &f);
    sign_in(&p, &f, &query, &cookie).unwrap();
    let (headers, form) = f.token_requests.borrow()[0].clone();
    assert!(form.ends_with("&client_id=app&client_secret=s") && !headers.contains("authorization"), "{form}");
}

#[test]
fn state_binds_the_callback_to_the_browser() {
    let (p, f) = (provider(None), fake());
    let (query, cookie) = visit(&p, &f);
    let (other_query, other_cookie) = visit(&p, &f);
    refused(sign_in(&p, &f, &query, &other_cookie), "state does not match");
    refused(sign_in(&p, &f, &other_query, &cookie), "state does not match");
    refused(sign_in(&p, &f, "code=c&state=", &cookie), "state does not match");
    refused(sign_in(&p, &f, "code=c", &cookie), "state does not match");
    refused(sign_in(&p, &f, &format!("{query}&state=x"), &cookie), "malformed callback");
    refused(now(p.finish_via(&f, &query, None, NOW)), "no sign-in was started");
    refused(sign_in(&p, &f, &query, "__Host-oidc=a.b"), "damaged cookie");
    refused(sign_in(&p, &f, &query, &format!("{cookie}; {other_cookie}")), "no sign-in was started");
    assert!(f.token_requests.borrow().is_empty(), "no code may be spent on a refused callback");
}

#[test]
fn a_callback_works_once() {
    let (p, f) = (provider(None), fake());
    let (query, cookie) = visit(&p, &f);
    sign_in(&p, &f, &query, &cookie).unwrap();
    refused(sign_in(&p, &f, &query, &cookie), "already used");
    refused(sign_in(&p, &f, &query.replace("the%20code", "another"), &cookie), "already used");
    assert_eq!(f.token_requests.borrow().len(), 1);
}

#[test]
fn id_token_claims_are_checked() {
    let fresh = claims();
    for (from, to, why) in [
        (r#""nonce":"NONCE""#, r#""nonce":"stolen""#, "wrong nonce"),
        (r#""nonce":"NONCE","#, "", "wrong nonce"),
        ("1800000300", "1799999940", "expired"),
        (r#""exp":1800000300,"#, "", "no expiry"),
        (r#""iss":"https://id.example""#, r#""iss":"https://id.example/""#, "wrong issuer"),
        (r#""iss":"https://id.example""#, r#""iss":"https://evil.example""#, "wrong issuer"),
        (r#""aud":"app""#, r#""aud":"other""#, "wrong audience"),
        (r#""aud":"app""#, r#""aud":["app","other"]"#, "wrong audience"),
        (r#""aud":"app""#, r#""aud":[]"#, "wrong audience"),
        (r#""aud":"app""#, r#""aud":"app","azp":"other""#, "wrong authorized party"),
        (r#""aud":"app""#, r#""aud":"other","aud":"app""#, "not one object"),
        (r#""sub":"user-1""#, r#""sub":"""#, "no subject"),
    ] {
        let (p, mut f) = (provider(None), fake());
        assert!(fresh.contains(from), "{from}");
        f.claims = fresh.replace(from, to);
        let (query, cookie) = visit(&p, &f);
        refused(sign_in(&p, &f, &query, &cookie), why);
    }
    // One audience in an array, and expiry within the clock leeway, are fine.
    let (p, mut f) = (provider(None), fake());
    f.claims = fresh.replace(r#""aud":"app""#, r#""aud":["app"],"azp":"app""#).replace("1800000300", "1799999941").replace("\"email_verified\":true", "\"email_verified\":false");
    let (query, cookie) = visit(&p, &f);
    assert_eq!(sign_in(&p, &f, &query, &cookie).unwrap().email(), None);
    for junk in ["", "a.b", "a.b.c.d", "a.!.c", "a.W10.c"] { assert!(p.claims(junk, "n", NOW).is_err(), "{junk}"); }
}

#[test]
fn provider_errors_and_issuer_identification() {
    let (p, mut f) = (provider(None), fake());
    f.status = 400;
    let (query, cookie) = visit(&p, &f);
    refused(sign_in(&p, &f, &query, &cookie), "refused the code");
    let (query, cookie) = visit(&p, &f);
    let state = query.split_once("state=").unwrap().1;
    refused(sign_in(&p, &f, &format!("error=access_denied&state={state}"), &cookie), "denied by the provider: access_denied");
    refused(sign_in(&p, &f, &format!("{query}&iss=https%3A%2F%2Fevil.example"), &cookie), "another issuer");

    let (p, mut f) = (provider(None), fake());
    f.discovery = f.discovery.replace('}', r#","authorization_response_iss_parameter_supported":true}"#);
    let (query, cookie) = visit(&p, &f);
    refused(sign_in(&p, &f, &query, &cookie), "does not name its issuer");
    sign_in(&p, &f, &format!("{query}&iss=https%3A%2F%2Fid.example"), &cookie).unwrap();
}

#[test]
fn discovery_must_name_the_issuer_and_stay_on_https() {
    for (from, to) in [
        (r#""issuer":"https://id.example""#, r#""issuer":"https://id.example/""#),
        ("https://id.example/token", "http://id.example/token"),
        ("https://id.example/token", "http://127.0.0.1/token"),
        ("https://id.example/authorize", "javascript:alert(1)"),
        ("https://id.example/authorize", "https://id.example/a\\r\\nset-cookie:x"),
        (r#"["plain","S256"]"#, r#"["plain"]"#),
    ] {
        let (p, mut f) = (provider(None), fake());
        f.discovery = f.discovery.replace(from, to);
        assert!(matches!(now(p.begin_via(&f)), Err(Error::Provider(_))), "{to}");
    }
}

#[test]
fn only_https_or_loopback_addresses() {
    let config = |issuer: &str, redirect: &str| Provider::new(Config { issuer: issuer.into(), client_id: "app".into(), client_secret: None, redirect_uri: redirect.into() }).is_ok();
    for good in ["https://id.example", "https://id.example:8443/tenant", "http://127.0.0.1:9000", "http://[::1]:9000"] { assert!(config(good, "http://localhost:8080/cb"), "{good}"); }
    for bad in ["http://id.example", "http://localhost", "http://127.0.0.1.evil.example", "http://127.0.0.1@evil.example", "https://user@id.example", "https://id.example/?a=1", "https://id.example/#f", "https://id example", "ftp://x", "https://", "https://x:port"] {
        assert!(!config(bad, "https://app.example/cb"), "{bad}");
    }
    assert!(!config("https://id.example", "http://app.example/cb"));
}
