//! Cross-site request forgery, refused by what the browser says about a request; no tokens.
use mote::http::Req;

/// Whether this request may change state. True for `GET`, `HEAD` and `OPTIONS` (which must not), for
/// pages of `origin` (`https://app.example.com`), and for clients that are not browsers. Call it before
/// every handler that reads the session cookie.
pub fn same_origin(r: &Req<'_>, origin: &str) -> bool { allowed(r.method, r.header("sec-fetch-site"), r.header("origin"), origin) }

fn allowed(method: &str, site: Option<&str>, from: Option<&str>, origin: &str) -> bool {
    if matches!(method, "GET" | "HEAD" | "OPTIONS") { return true }
    // Every current browser sends Sec-Fetch-Site, and a page cannot set it. `none` is the user's own doing.
    if let Some(site) = site { return matches!(site, "same-origin" | "none") }
    // Older browsers send Origin on such requests; a client that sends neither carries no one's cookies for them.
    from.is_none_or(|f| f == origin)
}

#[cfg(test)]
mod tests {
    use super::allowed;
    #[test]
    fn cross_site_posts_are_refused() {
        let me = "https://app.example";
        for site in ["cross-site", "same-site", "", "Same-Origin"] { assert!(!allowed("POST", Some(site), Some(me), me), "{site}"); }
        for from in ["https://evil.example", "http://app.example", "https://app.example:8443", "https://app.example.evil", "null"] { assert!(!allowed("POST", None, Some(from), me), "{from}"); }
        for method in ["PUT", "DELETE", "PATCH", "post", "BREW"] { assert!(!allowed(method, Some("cross-site"), None, me), "{method}"); }
        assert!(allowed("POST", Some("same-origin"), Some(me), me));
        assert!(allowed("POST", Some("none"), None, me));
        assert!(allowed("POST", None, Some(me), me));
        assert!(allowed("POST", None, None, me));
        assert!(allowed("GET", Some("cross-site"), Some("https://evil.example"), me));
    }
}
