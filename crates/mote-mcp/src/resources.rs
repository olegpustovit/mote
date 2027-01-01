use crate::{Answer, Info, fault, header_value, json::Object, status};
use mote::{hash::Sha256, json as j};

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

pub(super) struct Catalog<P: 'static> {
    batches: Vec<Batch>,
    // Installed by the builders so a tools-only app can link without the dispatcher.
    pub answer: fn(&Catalog<P>, Query<'_, '_>, &mut Vec<u8>) -> Option<Answer<P>>,
}

impl<P: 'static> Default for Catalog<P> {
    fn default() -> Self { Self { batches: Vec::new(), answer: Self::answer } }
}

enum Batch {
    Resources(&'static [Resource]),
    Skills(&'static [Skill], Box<[Manifest]>),
}
struct Manifest { digest: [u8; 32], size: usize }

#[derive(Clone, Copy)]
enum Entry<'a> { Resource(&'static Resource), Skill(&'static Skill, &'a Manifest) }
impl Entry<'_> {
    fn identity(self, o: &mut Vec<u8>) {
        o.extend_from_slice(b"{\"uri\":");
        let mime = match self {
            Self::Resource(r) => { j::str(o, r.uri.as_bytes()); r.mime }
            Self::Skill(s, _) => { skill_uri(o, s.name); "text/markdown" }
        };
        o.extend_from_slice(b",\"mimeType\":"); j::str(o, mime.as_bytes());
    }

    fn describe(self, o: &mut Vec<u8>) {
        self.identity(o);
        let (name, description, size) = match self {
            Self::Resource(r) => (r.name, r.description, r.text.len()),
            Self::Skill(s, m) => (s.name, s.description, m.size),
        };
        o.extend_from_slice(b",\"name\":"); j::str(o, name.as_bytes());
        o.extend_from_slice(b",\"description\":"); j::str(o, description.as_bytes());
        o.extend_from_slice(b",\"size\":"); j::num(o, size as i64, 1);
        o.push(b'}');
    }

    fn read(self, o: &mut Vec<u8>) {
        o.extend_from_slice(b"\"contents\":[");
        self.identity(o);
        o.extend_from_slice(b",\"text\":");
        match self {
            Self::Resource(r) => { o.reserve(r.text.len() + 5); j::str(o, r.text.as_bytes()); }
            Self::Skill(s, m) => {
                o.reserve(m.size + 5);
                o.push(b'"');
                frontmatter(s, |bytes| j::str_contents(o, bytes));
                j::str_contents(o, s.text.as_bytes());
                o.push(b'"');
            }
        }
        o.extend_from_slice(b"}]");
    }
}

impl<P: 'static> Catalog<P> {
    pub(super) fn add_resources(&mut self, resources: &'static [Resource]) {
        for (i, r) in resources.iter().enumerate() {
            let scheme = scheme(r.uri).expect("mcp: a resource needs a valid absolute URI");
            assert!(!scheme.eq_ignore_ascii_case("skill"), "mcp: use skills() for skill:// resources");
            assert!(!r.name.trim().is_empty(), "mcp: a resource needs a name");
            assert!(valid_mime(r.mime), "mcp: a resource needs a valid MIME type");
            assert!(self.find(r.uri).is_none() && resources[..i].iter().all(|other| other.uri != r.uri), "mcp: two resources with URI {}", r.uri);
        }
        self.batches.push(Batch::Resources(resources));
    }

    pub(super) fn add_skills(&mut self, skills: &'static [Skill]) {
        let info = skills.iter().enumerate().map(|(i, s)| {
            let n = s.name;
            assert!((1..=64).contains(&n.len()) && !n.starts_with('-') && !n.ends_with('-') && !n.contains("--")
                && n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'), "mcp: bad skill name {n:?}");
            assert!(!s.description.trim().is_empty() && s.description.chars().count() <= 1024, "mcp: bad description for skill {n}");
            assert!(self.find_skill(n).is_none() && skills[..i].iter().all(|other| other.name != n), "mcp: two resources with URI skill://{n}/SKILL.md");
            let mut hash = Sha256::default();
            let mut size = s.text.len();
            frontmatter(s, |bytes| { hash.update(bytes); size += bytes.len(); });
            hash.update(s.text.as_bytes());
            Manifest { digest: hash.finish(), size }
        }).collect();
        self.batches.push(Batch::Skills(skills, info));
    }

    fn find_skill(&self, name: &str) -> Option<(&'static Skill, &Manifest)> {
        self.batches.iter().find_map(|b| match b {
            Batch::Skills(skills, info) => skills.iter().zip(info.iter()).find(|(s, _)| s.name == name),
            _ => None,
        })
    }

    fn find(&self, uri: &str) -> Option<Entry<'_>> {
        if let Some(name) = uri.strip_prefix("skill://").and_then(|s| s.strip_suffix("/SKILL.md")) {
            return self.find_skill(name).map(|(s, m)| Entry::Skill(s, m));
        }
        self.batches.iter().find_map(|b| match b {
            Batch::Resources(rs) => rs.iter().find(|r| r.uri == uri).map(Entry::Resource),
            _ => None,
        })
    }

    fn has_skills(&self) -> bool { self.batches.iter().any(|b| matches!(b, Batch::Skills(..))) }

    pub(super) fn capabilities(&self, o: &mut Vec<u8>) {
        o.extend_from_slice(b",\"resources\":{}");
        if self.has_skills() { o.extend_from_slice(b",\"extensions\":{\"io.modelcontextprotocol/skills\":{}}") }
    }

    #[cold]
    fn answer(&self, q: Query<'_, '_>, o: &mut Vec<u8>) -> Option<Answer<P>> {
        let Query { info, id, method, params, modern, protected, header } = q;
        let bad = |o: &mut Vec<u8>, message| Some(fault(o, 200, Some(id), -32602, message, None));
        let skill = method.starts_with("skills/");
        let entry = match method {
            "resources/list" | "resources/templates/list" => None,
            "skills/list" if self.has_skills() => None,
            "resources/read" | "skills/get" if !skill || self.has_skills() => {
                let Some(uri) = params.str("uri") else { return bad(o, "uri is required") };
                if modern && !skill && header("mcp-name").and_then(header_value).as_deref() != Some(uri) {
                    return Some(fault(o, 400, Some(id), -32020, "Mcp-Name header does not match the body", None));
                }
                let Some(entry) = self.find(uri) else { return bad(o, "Unknown resource URI") };
                if skill && matches!(entry, Entry::Resource(_)) { return bad(o, "Unknown skill URI") }
                Some(entry)
            }
            _ => return None,
        };
        if method.ends_with("/list") && params.get("cursor").is_some() { return bad(o, "invalid cursor") }
        info.open(o, id, modern);
        if skill && !modern { o.extend_from_slice(b"\"resultType\":\"complete\",") }
        match (method, entry) {
            ("resources/templates/list", _) => o.extend_from_slice(b"\"resourceTemplates\":[]"),
            ("skills/get", Some(Entry::Skill(s, m))) => { o.extend_from_slice(b"\"skill\":"); skill_entry(o, s, m); }
            ("resources/read", Some(e)) => e.read(o),
            _ => self.list(o, skill),
        }
        if modern || skill { super::cache(o, protected) }
        o.extend_from_slice(b"}}");
        Some(status(200))
    }

    fn list(&self, o: &mut Vec<u8>, skills_only: bool) {
        o.extend_from_slice(if skills_only { b"\"skills\":[" } else { b"\"resources\":[" });
        let start = o.len();
        let comma = |o: &mut Vec<u8>| { if o.len() != start { o.push(b','); } };
        for b in &self.batches {
            match b {
                Batch::Resources(rs) if !skills_only => for r in *rs { comma(o); Entry::Resource(r).describe(o); },
                Batch::Skills(ss, ms) => for (s, m) in ss.iter().zip(ms.iter()) {
                    comma(o);
                    if skills_only { skill_entry(o, s, m); } else { Entry::Skill(s, m).describe(o); }
                },
                _ => {}
            }
        }
        o.push(b']');
    }
}

fn skill_uri(o: &mut Vec<u8>, name: &str) {
    o.extend_from_slice(b"\"skill://");
    o.extend_from_slice(name.as_bytes()); // validated lowercase ASCII
    o.extend_from_slice(b"/SKILL.md\"");
}

fn skill_entry(o: &mut Vec<u8>, s: &Skill, m: &Manifest) {
    o.extend_from_slice(b"{\"uri\":"); skill_uri(o, s.name);
    o.extend_from_slice(b",\"frontmatter\":{\"name\":"); j::str(o, s.name.as_bytes());
    o.extend_from_slice(b",\"description\":"); j::str(o, s.description.as_bytes());
    o.extend_from_slice(b"},\"resources\":[{\"uri\":"); skill_uri(o, s.name);
    o.extend_from_slice(b",\"digest\":\"sha256:");
    let hex = b"0123456789abcdef";
    for b in m.digest { o.push(hex[(b >> 4) as usize]); o.push(hex[(b & 15) as usize]); }
    o.extend_from_slice(b"\",\"size\":"); j::num(o, m.size as i64, 1);
    o.extend_from_slice(b"}]}");
}

fn frontmatter(s: &Skill, mut write: impl FnMut(&[u8])) {
    write(b"---\nname: \"");
    write(s.name.as_bytes()); // validated lowercase ASCII
    write(b"\"\ndescription: \"");
    // Quote YAML strings so line breaks and inferred types cannot change their value.
    let mut start = 0;
    for (i, c) in s.description.char_indices() {
        let escaped = match c {
            '"' => b"\\\"".as_slice(),
            '\\' => b"\\\\",
            '\u{2028}' | '\u{2029}' | '\u{feff}' | '\u{fffe}' | '\u{ffff}' => b"",
            c if c.is_control() => b"",
            _ => continue,
        };
        let text = s.description.as_bytes();
        write(&text[start..i]);
        start = i + c.len_utf8();
        if escaped.is_empty() {
            let hex = b"0123456789abcdef";
            let c = c as usize;
            write(&[b'\\', b'u', hex[c >> 12], hex[(c >> 8) & 15], hex[(c >> 4) & 15], hex[c & 15]]);
        } else { write(escaped); }
    }
    write(&s.description.as_bytes()[start..]);
    write(b"\"\n---\n");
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
