use crate::encode::{base64url, base64url_decode, unpercent};
use mote::json::{self, Val};
use std::net::{Ipv4Addr, Ipv6Addr};

pub(super) const LIMIT: usize = 8192;

pub(super) struct Form(Vec<(String, String)>);
impl Form {
    pub(super) fn parse(raw: &str) -> Option<Self> {
        if raw.len() > LIMIT { return None }
        let mut fields = Vec::new();
        for field in raw.split('&').filter(|f| !f.is_empty()) {
            let (key, value) = field.split_once('=').unwrap_or((field, ""));
            let (key, value) = (unpercent(key)?, unpercent(value)?);
            if key.is_empty() || key.chars().any(char::is_control) || value.chars().any(char::is_control)
                || fields.len() == 32 || fields.iter().any(|(k, _)| *k == key) { return None }
            fields.push((key, value));
        }
        Some(Self(fields))
    }
    pub(super) fn get(&self, key: &str) -> Option<&str> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
}

/// Canonical unpadded base64url encoding of exactly 32 bytes. Also bounds hashing work.
pub(super) fn secret_bytes(s: &str) -> Option<[u8; 32]> {
    if s.len() != 43 { return None }
    let decoded: [u8; 32] = base64url_decode(s)?.try_into().ok()?;
    (base64url(&decoded) == s).then_some(decoded)
}

pub(super) fn secret_shape(s: &str) -> bool {
    s.len() == 43 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
}

pub(super) fn verifier(s: &str) -> bool {
    (43..=128).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
}

pub(super) fn uri_chars(url: &str) -> bool {
    let mut bytes = url.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            if !bytes.next().is_some_and(|b| b.is_ascii_hexdigit()) || !bytes.next().is_some_and(|b| b.is_ascii_hexdigit()) { return false }
        } else if !b.is_ascii_alphanumeric() && !b"-._~:/?[]@!$&'()*+,;=".contains(&b) { return false }
    }
    true
}

fn hostname(host: &str) -> bool {
    host.len() <= 253 && host.split('.').all(|label| {
        !label.is_empty() && label.len() <= 63 && !label.starts_with('-') && !label.ends_with('-')
            && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn ipv6(host: &str) -> Option<Ipv6Addr> { host.strip_prefix('[')?.strip_suffix(']')?.parse().ok() }

pub(super) struct Uri<'a> {
    pub scheme: &'a str,
    pub authority: &'a str,
    pub host: &'a str,
    pub tail: &'a str,
    loopback: bool,
}
impl<'a> Uri<'a> {
    pub(super) fn parse(url: &'a str) -> Option<Self> {
        if !uri_chars(url) { return None }
        let (scheme, rest) = url.split_once(':')?;
        let web = scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http");
        if !web && !(scheme.contains('.') && scheme.starts_with(|c: char| c.is_ascii_alphabetic()) && hostname(scheme)) { return None }
        let Some(rest) = rest.strip_prefix("//") else {
            return (!web && rest.starts_with('/')).then_some(Self { scheme, authority: "", host: "", tail: rest, loopback: false })
        };
        let (authority, tail) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
        let (host, port, loopback) = if authority.starts_with('[') {
            let (host, port) = authority.split_at(authority.find(']')? + 1);
            let ip = ipv6(host)?;
            (host, port, ip.is_loopback())
        } else {
            let (host, port) = authority.split_at(authority.find(':').unwrap_or(authority.len()));
            if !hostname(host) { return None }
            let ipv4 = host.parse::<Ipv4Addr>().ok();
            // Refuse the browser's alternate IPv4 spellings, including numeric final DNS labels.
            let last = host.rsplit('.').next()?;
            if ipv4.is_none() && (last.bytes().all(|b| b.is_ascii_digit()) || last.to_ascii_lowercase().strip_prefix("0x").is_some_and(|s| s.bytes().all(|b| b.is_ascii_hexdigit()))) { return None }
            (host, port, host.eq_ignore_ascii_case("localhost") || ipv4.is_some_and(|ip| ip.is_loopback()))
        };
        if !port.is_empty() && !port.strip_prefix(':').is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok_and(|n| n > 0)) { return None }
        if scheme.eq_ignore_ascii_case("http") && !loopback { return None }
        Some(Self { scheme, authority, host, tail, loopback: web && loopback })
    }

    pub(super) fn redirect(url: &'a str) -> Option<Self> {
        if url.len() > 2048 { return None }
        let uri = Self::parse(url)?;
        if let Some((_, query)) = uri.tail.split_once('?') {
            let fields = Form::parse(query)?;
            for k in ["code", "state", "iss", "error", "error_description", "error_uri"] {
                if fields.get(k).is_some() { return None }
            }
        }
        Some(uri)
    }

    pub(super) fn matches_redirect(&self, registered: &str, requested: &str) -> bool {
        registered == requested || (self.loopback && Uri::redirect(registered).is_some_and(|r| {
            r.loopback && r.scheme == self.scheme && r.host == self.host && r.tail == self.tail
        }))
    }

    pub(super) fn web(&self) -> bool { self.scheme.eq_ignore_ascii_case("https") || self.scheme.eq_ignore_ascii_case("http") }

    pub(super) fn same_origin(&self, other: &Self) -> bool {
        fn port(uri: &Uri<'_>) -> u16 {
            uri.authority[uri.host.len()..].strip_prefix(':').and_then(|p| p.parse().ok())
                .unwrap_or(if uri.scheme.eq_ignore_ascii_case("https") { 443 } else { 80 })
        }
        let host_matches = self.host.eq_ignore_ascii_case(other.host)
            || ipv6(self.host).is_some_and(|ip| ipv6(other.host) == Some(ip));
        self.web() && other.web() && self.tail.is_empty() && other.tail.is_empty()
            && self.scheme.eq_ignore_ascii_case(other.scheme) && host_matches && port(self) == port(other)
    }
}

pub(super) struct Registration {
    pub name: String,
    pub redirects: Vec<String>,
    pub refresh: bool,
}

fn strings(v: Val<'_>, limit: usize) -> Option<Vec<String>> {
    let Val::Raw(raw) = v else { return None };
    let mut values = Vec::new();
    json::array(raw.as_bytes(), |v| {
        let Val::Str(s) = v else { return false };
        if values.len() == limit || values.iter().any(|x| x == &*s) { return false }
        values.push(s.into_owned());
        true
    })?;
    (!values.is_empty()).then_some(values)
}

impl Registration {
    pub(super) fn parse(body: &[u8]) -> Result<Self, &'static str> {
        const BAD: &str = "invalid_client_metadata";
        if body.len() > LIMIT { return Err(BAD) }
        let (mut name, mut redirects, mut grants, mut responses, mut auth, mut application) = (None, None, None, None, None, None);
        json::object(body, |key, value| {
            let field = match key {
                "client_name" => &mut name, "redirect_uris" => &mut redirects, "grant_types" => &mut grants,
                "response_types" => &mut responses, "token_endpoint_auth_method" => &mut auth,
                "application_type" => &mut application,
                _ => return true,
            };
            field.replace(value).is_none()
        }).ok_or(BAD)?;
        if !matches!(auth, Some(Val::Str(s)) if s == "none") { return Err(BAD) }
        let name = match name {
            None => "Unnamed client".to_owned(),
            Some(Val::Str(s)) if !s.trim().is_empty() && s.len() <= 120 && !s.chars().any(|c| c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')) => s.into_owned(),
            _ => return Err(BAD),
        };
        let redirects = redirects.and_then(|v| strings(v, 8)).ok_or("invalid_redirect_uri")?;
        if redirects.iter().any(|u| Uri::redirect(u).is_none()) { return Err("invalid_redirect_uri") }
        if let Some(v) = responses && !strings(v, 1).is_some_and(|r| r == ["code"]) { return Err(BAD) }
        if let Some(v) = application && !matches!(v, Val::Str(s) if s == "native" || s == "web") { return Err(BAD) }
        let refresh = match grants {
            None => false,
            Some(v) => {
                let grants = strings(v, 2).ok_or(BAD)?;
                if !grants.iter().any(|g| g == "authorization_code") || grants.iter().any(|g| g != "authorization_code" && g != "refresh_token") { return Err(BAD) }
                grants.len() == 2
            }
        };
        Ok(Self { name, redirects, refresh })
    }
}

#[cfg(test)]
#[test]
fn consent_compares_the_origin_a_browser_serializes() {
    let app = Uri::parse("https://app.example:443").unwrap();
    assert!(app.same_origin(&Uri::parse("https://app.example").unwrap()));
    for other in ["https://app.example:8443", "https://app.example.evil", "https://app.example/", "https://app.example?a=b"] {
        assert!(!app.same_origin(&Uri::parse(other).unwrap()));
    }
    let local = Uri::parse("http://[0:0:0:0:0:0:0:1]:80").unwrap();
    assert!(local.same_origin(&Uri::parse("http://[::1]").unwrap()));
    assert!(!local.same_origin(&Uri::parse("https://[::1]:80").unwrap()));
}
