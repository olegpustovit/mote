//! Sign-in without passwords: OpenID Connect, sessions in PostgreSQL, and cross-site request refusal.
//!
//! - `Provider` runs the code flow with PKCE and returns an `Identity`. It is the only way to get one.
//! - `Sessions` keeps a random token in a `__Host-` cookie and only its SHA-256 in the database.
//! - `same_origin` refuses state-changing requests made by other sites' pages.
//!
//! The ID token's signature is not checked. It is only ever read from the token endpoint's reply to this
//! process's own request, so OpenID Connect Core 3.1.3.7 (6) lets TLS server validation stand in for it.
//! That is why nothing here accepts a token from a caller, and why providers must be `https` (plain
//! `http` only to 127.0.0.1 or [::1], for development).
mod csrf;
mod encode;
#[cfg(feature = "limit")]
mod limit;
mod oidc;
mod session;
#[cfg(feature = "server")]
pub mod oauth;
#[cfg(feature = "server")]
pub use oauth::OAuth;

pub use csrf::same_origin;
#[cfg(feature = "limit")]
pub use limit::{Limit, Proxy};
pub use oidc::{Begin, Config, Error, Identity, Provider};
pub use session::{SCHEMA, Sessions};

/// The value of the one cookie called `name`. Two of them would make it ambiguous, so give none.
fn cookie<'a>(header: Option<&'a str>, name: &str) -> Option<&'a str> {
    let mut found = header?.split(';').filter_map(|c| c.trim().split_once('=')).filter(|c| c.0 == name);
    let first = found.next()?.1;
    found.next().is_none().then_some(first)
}

fn set_cookie(name: &str, value: &str, max_age: u32) -> String {
    format!("{name}={value}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age={max_age}")
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_one_cookie() {
        use super::cookie;
        assert_eq!(cookie(Some("a=1; __Host-s=x=y; b=2"), "__Host-s"), Some("x=y"));
        for h in [None, Some(""), Some("__Host-sx=1"), Some("x__Host-s=1"), Some("__Host-s=1; __Host-s=2")] { assert_eq!(cookie(h, "__Host-s"), None, "{h:?}"); }
    }
}
