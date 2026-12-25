use crate::{Answer, Info, fault, header_value, json::Object, status};
use mote::{hash::sha256, json as j};
use std::{borrow::Cow, fmt::Write, ops::Range};

/// A static UTF-8 resource. The URI is matched as written, without normalization.
pub struct Resource {
    pub uri: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub mime: &'static str,
    pub text: &'static str,
}

/// A single-file skill and the Markdown body of its SKILL.md. The server writes the frontmatter.
pub struct Skill {
    pub name: &'static str,
    pub description: &'static str,
    pub text: &'static str,
}

pub(super) struct Catalog {
    entries: Vec<Entry>,
    resources: Vec<u8>,
    skills: Vec<u8>,
    // Installed by the builders so a tools-only app can link without the dispatcher.
    pub answer: fn(&Catalog, Query<'_, '_>, &mut Vec<u8>) -> Option<Answer>,
}

impl Default for Catalog {
    fn default() -> Self {
        Self { entries: Vec::new(), resources: Vec::new(), skills: Vec::new(), answer: Self::answer }
    }
}

struct Entry {
    uri: Cow<'static, str>,
    read: Box<[u8]>,
    // The skill's JSON entry within the prepared skills list. Empty for a plain resource.
    skill: Range<usize>,
}

impl Catalog {
    pub(super) fn add_resource(&mut self, r: &Resource) {
        let scheme = scheme(r.uri).expect("mcp: a resource needs a valid absolute URI");
        assert!(!scheme.eq_ignore_ascii_case("skill"), "mcp: use skills() for skill:// resources");
        assert!(!r.name.trim().is_empty(), "mcp: a resource needs a name");
        assert!(valid_mime(r.mime), "mcp: a resource needs a valid MIME type");
        self.add(r.uri.into(), r.name, r.description, r.mime, r.text, 0..0);
    }

    pub(super) fn add_skill(&mut self, s: &Skill) {
        let n = s.name;
        assert!((1..=64).contains(&n.len()) && !n.starts_with('-') && !n.ends_with('-') && !n.contains("--")
            && n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'), "mcp: bad skill name {n:?}");
        assert!(!s.description.trim().is_empty() && s.description.chars().count() <= 1024, "mcp: bad description for skill {n}");
        // Both discovery and resources/read describe these same UTF-8 bytes.
        let mut text = String::from("---\nname: ");
        yaml_string(&mut text, n);
        text.push_str("\ndescription: ");
        yaml_string(&mut text, s.description);
        text.push_str("\n---\n");
        text.push_str(s.text);
        let uri = format!("skill://{n}/SKILL.md");
        let mut digest = String::from("sha256:");
        for b in sha256(text.as_bytes()) { write!(digest, "{b:02x}").unwrap() }

        let o = &mut self.skills;
        let start = list_start(o);
        o.extend_from_slice(b"{\"uri\":"); j::str(o, uri.as_bytes());
        o.extend_from_slice(b",\"frontmatter\":{\"name\":"); j::str(o, n.as_bytes());
        o.extend_from_slice(b",\"description\":"); j::str(o, s.description.as_bytes());
        o.extend_from_slice(b"},\"resources\":[{\"uri\":"); j::str(o, uri.as_bytes());
        o.extend_from_slice(b",\"digest\":"); j::str(o, digest.as_bytes());
        o.extend_from_slice(b",\"size\":"); j::num(o, text.len() as i64, 1);
        o.extend_from_slice(b"}]}");
        let skill = start..o.len();
        o.push(b']');
        self.add(uri.into(), n, s.description, "text/markdown", &text, skill);
    }

    fn add(&mut self, uri: Cow<'static, str>, name: &str, description: &str, mime: &str, text: &str, skill: Range<usize>) {
        assert!(self.entries.iter().all(|e| e.uri != uri), "mcp: two resources with URI {uri}");
        let mut read = b"\"contents\":[".to_vec();
        let start = read.len();
        read.extend_from_slice(b"{\"uri\":");
        j::str(&mut read, uri.as_bytes());
        read.extend_from_slice(b",\"mimeType\":"); j::str(&mut read, mime.as_bytes());
        let o = &mut self.resources;
        list_start(o);
        o.extend_from_slice(&read[start..]);
        o.extend_from_slice(b",\"name\":"); j::str(o, name.as_bytes());
        o.extend_from_slice(b",\"description\":"); j::str(o, description.as_bytes());
        o.extend_from_slice(b",\"size\":"); j::num(o, text.len() as i64, 1);
        o.extend_from_slice(b"}]");
        read.extend_from_slice(b",\"text\":"); j::str(&mut read, text.as_bytes());
        read.extend_from_slice(b"}]");
        self.entries.push(Entry { uri, read: read.into_boxed_slice(), skill });
    }

    pub(super) fn capabilities(&self, o: &mut Vec<u8>) {
        o.extend_from_slice(b",\"resources\":{}");
        if !self.skills.is_empty() {
            o.extend_from_slice(b",\"extensions\":{\"io.modelcontextprotocol/skills\":{}}")
        }
    }

    #[cold]
    fn answer(&self, q: Query<'_, '_>, o: &mut Vec<u8>) -> Option<Answer> {
        let Query { info, id, method, params, modern, protected, header } = q;
        let bad = |o: &mut Vec<u8>, message| Some(fault(o, 200, Some(id), -32602, message, None));
        let (field, body): (&[u8], &[u8]) = match method {
            "resources/list" => (b"\"resources\":", &self.resources),
            "resources/templates/list" => (b"\"resourceTemplates\":", b"[]"),
            "skills/list" if !self.skills.is_empty() => (b"\"skills\":", &self.skills),
            "resources/read" | "skills/get" if method == "resources/read" || !self.skills.is_empty() => {
                let Some(uri) = params.str("uri") else { return bad(o, "uri is required") };
                if modern && method == "resources/read" && header("mcp-name").and_then(header_value).as_deref() != Some(uri) {
                    return Some(fault(o, 400, Some(id), -32020, "Mcp-Name header does not match the body", None));
                }
                let Some(entry) = self.entries.iter().find(|e| e.uri == uri) else { return bad(o, "Unknown resource URI") };
                if method == "skills/get" {
                    if entry.skill.is_empty() { return bad(o, "Unknown skill URI") }
                    (b"\"skill\":", &self.skills[entry.skill.clone()])
                } else {
                    (b"", &entry.read)
                }
            }
            _ => return None,
        };
        if method.ends_with("/list") && params.get("cursor").is_some() { return bad(o, "invalid cursor") }
        let skill = method.starts_with("skills/");
        info.open(o, id, modern);
        if skill && !modern { o.extend_from_slice(b"\"resultType\":\"complete\",") }
        o.extend_from_slice(field);
        o.extend_from_slice(body);
        if modern || skill { super::cache(o, protected) }
        o.extend_from_slice(b"}}");
        Some(status(200))
    }
}

pub(super) struct Query<'a, 'r> {
    pub info: Info,
    pub id: &'a str,
    pub method: &'a str,
    pub params: &'a Object<'a>,
    pub modern: bool,
    pub protected: bool,
    pub header: &'a dyn Fn(&str) -> Option<&'r str>,
}

/// Opens a list or replaces the closing bracket so another entry can be appended.
fn list_start(o: &mut Vec<u8>) -> usize {
    if o.is_empty() { o.push(b'[') } else { *o.last_mut().unwrap() = b',' }
    o.len()
}

fn scheme(uri: &str) -> Option<&str> {
    let (scheme, rest) = uri.split_once(':')?;
    if !scheme.starts_with(|c: char| c.is_ascii_alphabetic()) || !scheme.bytes().all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b)) { return None }
    let mut bytes = rest.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            if bytes.by_ref().take(2).filter(u8::is_ascii_hexdigit).count() != 2 { return None }
        } else if !b.is_ascii_alphanumeric() && !b"-._~:/?#[]@!$&'()*+,;=".contains(&b) {
            return None;
        }
    }
    Some(scheme)
}

fn valid_mime(mime: &str) -> bool {
    let token = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
    !mime.chars().any(char::is_control) && mime.split(';').next().and_then(|t| t.trim_end().split_once('/')).is_some_and(|(a, b)| token(a) && token(b))
}

/// Quote even simple strings to keep YAML from inferring types or treating line breaks as folding.
fn yaml_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' | '\\' => { out.push('\\'); out.push(c) }
            '\u{2028}' | '\u{2029}' | '\u{feff}' | '\u{fffe}' | '\u{ffff}' => write!(out, "\\u{:04x}", c as u32).unwrap(),
            c if c.is_control() => write!(out, "\\u{:04x}", c as u32).unwrap(),
            c => out.push(c),
        }
    }
    out.push('"');
}
