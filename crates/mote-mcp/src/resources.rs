use crate::{Answer, Info, fault, header_value, json::Object, method_not_found, status};
use mote::{hash::{Sha256, sha256}, json as j};
use std::{future::Future, pin::Pin};

/// A static UTF-8 resource. The URI is matched as written, without normalization.
pub struct Resource {
    pub uri: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub mime: &'static str,
    pub text: &'static str,
}

/// A named prompt returning one user text message. The second input is the JSON arguments object.
pub struct Prompt<P = String> {
    pub name: &'static str,
    pub description: &'static str,
    pub get: fn(Option<&P>, &str) -> Result<String, CatalogError>,
}

/// The discovery entry for a dynamically read resource.
pub struct ResourceInfo {
    pub uri: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub mime: &'static str,
}

/// A URI template advertised to clients. The reader matches the expanded URI itself.
pub struct ResourceTemplate {
    pub uri_template: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub mime: &'static str,
}

/// UTF-8 text returned for the requested resource URI.
pub struct ResourceText { pub mime: &'static str, pub text: Vec<u8> }

/// A prompt or resource the app could not supply. Messages are sent to the client.
pub enum CatalogError { NotFound, PermissionDenied(String), Failed(String) }

pub type Reading<'a> = Pin<Box<dyn Future<Output = Result<ResourceText, CatalogError>> + 'a>>;
pub type ResourceReader<P> = for<'a> fn(Option<&'a P>, &'a str) -> Reading<'a>;

struct Dynamic<P> { entries: &'static [ResourceInfo], templates: &'static [ResourceTemplate], read: ResourceReader<P> }

/// A single-file skill and the Markdown body of its SKILL.md. The server writes the frontmatter.
pub struct Skill {
    pub name: &'static str,
    pub description: &'static str,
    pub text: &'static str,
}

/// A skill and its exact UTF-8 files. The manifest uses the declared name and description;
/// keep them in sync with the frontmatter in SKILL.md.
pub struct SkillBundle {
    pub name: &'static str,
    pub description: &'static str,
    pub files: &'static [SkillFile],
}

/// One file in a skill. Paths are relative, with slash-separated unreserved URI segments.
pub struct SkillFile {
    pub path: &'static str,
    pub mime: &'static str,
    pub text: &'static str,
}

/// Which clients may share a cached skills/list or skills/get reply.
#[derive(Clone, Copy)]
pub enum CacheScope { Private, Public }

const MAIN: &str = "SKILL.md";

type Dispatch<P> = for<'a> fn(&Catalog<P>, Query<'_, '_, 'a, P>, &'a mut Vec<u8>) -> Response<'a, P>;

pub(super) struct Catalog<P: 'static> {
    batches: Vec<Batch>,
    prompts: Vec<&'static [Prompt<P>]>,
    dynamic: Option<Dynamic<P>>,
    pub skills_cache: Option<(u32, CacheScope)>,
    pub skills_once: bool,
    // Installed by the builders so a tools-only app can link without the dispatcher.
    pub answer: Dispatch<P>,
}

impl<P: 'static> Default for Catalog<P> {
    fn default() -> Self { Self { batches: Vec::new(), prompts: Vec::new(), dynamic: None, skills_cache: None, skills_once: false, answer: Self::answer } }
}

enum Batch {
    Resources(&'static [Resource]),
    Skills(Box<[SkillRecord]>),
}
struct SkillRecord { name: &'static str, description: &'static str, files: SkillFiles }
enum SkillFiles { Generated(&'static Skill, Manifest), Exact(Box<[ExactFile]>) }
struct Manifest { digest: [u8; 32], size: usize }
struct ExactFile { file: &'static SkillFile, manifest: Manifest }

impl SkillRecord {
    fn file(&self, path: &str) -> Option<Entry<'_>> {
        match &self.files {
            SkillFiles::Generated(s, m) if path == MAIN => Some(Entry::Generated(s, m)),
            SkillFiles::Exact(files) => files.iter().find(|f| f.file.path == path).map(|f| Entry::Exact(self, f)),
            _ => None,
        }
    }

    fn each_file<'a>(&'a self, mut f: impl FnMut(Entry<'a>)) {
        match &self.files {
            SkillFiles::Generated(s, m) => f(Entry::Generated(s, m)),
            SkillFiles::Exact(files) => for file in files { f(Entry::Exact(self, file)); },
        }
    }

    fn describe(&self, o: &mut Vec<u8>) {
        o.extend_from_slice(b"{\"uri\":"); skill_uri(o, self.name, MAIN);
        o.extend_from_slice(b",\"frontmatter\":{\"name\":"); j::str(o, self.name.as_bytes());
        o.extend_from_slice(b",\"description\":"); j::str(o, self.description.as_bytes());
        o.extend_from_slice(b"},\"resources\":[");
        let start = o.len();
        self.each_file(|e| {
            if o.len() != start { o.push(b','); }
            o.extend_from_slice(b"{\"uri\":"); e.uri(o);
            let m = match e { Entry::Generated(_, m) => m, Entry::Exact(_, f) => &f.manifest, _ => unreachable!() };
            o.extend_from_slice(b",\"digest\":\"sha256:");
            let hex = b"0123456789abcdef";
            for b in m.digest { o.push(hex[(b >> 4) as usize]); o.push(hex[(b & 15) as usize]); }
            o.extend_from_slice(b"\",\"size\":"); j::num(o, m.size as i64, 1);
            o.push(b'}');
        });
        o.extend_from_slice(b"]}");
    }
}

#[derive(Clone, Copy)]
enum Entry<'a> { Resource(&'static Resource), Generated(&'static Skill, &'a Manifest), Exact(&'a SkillRecord, &'a ExactFile) }
impl Entry<'_> {
    fn uri(self, o: &mut Vec<u8>) {
        match self {
            Self::Resource(r) => j::str(o, r.uri.as_bytes()),
            Self::Generated(s, _) => skill_uri(o, s.name, MAIN),
            Self::Exact(s, f) => skill_uri(o, s.name, f.file.path),
        }
    }

    fn identity(self, o: &mut Vec<u8>) {
        o.extend_from_slice(b"{\"uri\":"); self.uri(o);
        let mime = match self { Self::Resource(r) => r.mime, Self::Generated(..) => "text/markdown", Self::Exact(_, f) => f.file.mime };
        o.extend_from_slice(b",\"mimeType\":"); j::str(o, mime.as_bytes());
    }

    fn describe(self, o: &mut Vec<u8>, once: bool) {
        self.identity(o);
        o.extend_from_slice(b",\"name\":");
        let (description, size) = match self {
            Self::Resource(r) => { j::str(o, r.name.as_bytes()); (r.description, r.text.len()) }
            Self::Generated(s, m) => { j::str(o, s.name.as_bytes()); (s.description, m.size) }
            Self::Exact(s, f) => { if once { j::str(o, s.name.as_bytes()) } else { skill_path(o, s.name, f.file.path) } (s.description, f.manifest.size) }
        };
        o.extend_from_slice(b",\"description\":"); j::str(o, description.as_bytes());
        o.extend_from_slice(b",\"size\":"); j::num(o, size as i64, 1);
        o.push(b'}');
    }

    fn read(self, o: &mut Vec<u8>) {
        o.extend_from_slice(b"\"contents\":[");
        self.identity(o);
        o.extend_from_slice(b",\"text\":");
        match self {
            Self::Resource(r) => resource_text(o, r.text),
            Self::Exact(_, f) => resource_text(o, f.file.text),
            Self::Generated(s, m) => {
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

fn resource_text(o: &mut Vec<u8>, text: &str) { o.reserve(text.len() + 5); j::str(o, text.as_bytes()); }

impl<P: 'static> Catalog<P> {
    pub(super) fn add_prompts(&mut self, prompts: &'static [Prompt<P>]) {
        for (i, p) in prompts.iter().enumerate() {
            assert!(!p.name.trim().is_empty(), "mcp: a prompt needs a name");
            assert!(self.prompts.iter().flat_map(|ps| *ps).chain(&prompts[..i]).all(|other| other.name != p.name), "mcp: two prompts named {}", p.name);
        }
        self.prompts.push(prompts);
    }

    pub(super) fn add_dynamic(&mut self, entries: &'static [ResourceInfo], templates: &'static [ResourceTemplate], read: ResourceReader<P>) {
        assert!(self.dynamic.is_none(), "mcp: only one dynamic resource reader can be installed");
        for (i, r) in entries.iter().enumerate() {
            self.check_resource(r.uri, r.name, r.mime);
            assert!(entries[..i].iter().all(|other| other.uri != r.uri), "mcp: two resources with URI {}", r.uri);
        }
        for (i, t) in templates.iter().enumerate() {
            let prefix = t.uri_template.split_once('{').map_or(t.uri_template, |(prefix, _)| prefix);
            assert!(scheme(prefix).is_some_and(|s| !s.eq_ignore_ascii_case("skill")) && !t.name.trim().is_empty() && valid_mime(t.mime), "mcp: invalid resource template {}", t.uri_template);
            assert!(templates[..i].iter().all(|other| other.uri_template != t.uri_template), "mcp: two resource templates for {}", t.uri_template);
        }
        self.dynamic = Some(Dynamic { entries, templates, read });
    }

    fn check_resource(&self, uri: &str, name: &str, mime: &str) {
        let scheme = scheme(uri).expect("mcp: a resource needs a valid absolute URI");
        assert!(!scheme.eq_ignore_ascii_case("skill"), "mcp: use skills() for skill:// resources");
        assert!(!name.trim().is_empty(), "mcp: a resource needs a name");
        assert!(valid_mime(mime), "mcp: a resource needs a valid MIME type");
        assert!(self.find(uri).is_none() && self.dynamic.as_ref().is_none_or(|d| d.entries.iter().all(|r| r.uri != uri)), "mcp: two resources with URI {uri}");
    }

    pub(super) fn add_resources(&mut self, resources: &'static [Resource]) {
        for (i, r) in resources.iter().enumerate() {
            self.check_resource(r.uri, r.name, r.mime);
            assert!(resources[..i].iter().all(|other| other.uri != r.uri), "mcp: two resources with URI {}", r.uri);
        }
        self.batches.push(Batch::Resources(resources));
    }

    pub(super) fn add_skills(&mut self, skills: &'static [Skill]) {
        let records = skills.iter().enumerate().map(|(i, s)| {
            self.check_skill(s.name, s.description, skills[..i].iter().map(|s| s.name));
            let mut hash = Sha256::default();
            let mut size = s.text.len();
            frontmatter(s, |bytes| { hash.update(bytes); size += bytes.len(); });
            hash.update(s.text.as_bytes());
            let files = SkillFiles::Generated(s, Manifest { digest: hash.finish(), size });
            SkillRecord { name: s.name, description: s.description, files }
        }).collect();
        self.batches.push(Batch::Skills(records));
    }

    pub(super) fn add_bundles(&mut self, bundles: &'static [SkillBundle]) {
        let records = bundles.iter().enumerate().map(|(i, s)| {
            self.check_skill(s.name, s.description, bundles[..i].iter().map(|s| s.name));
            assert!(s.files.iter().any(|f| f.path == MAIN), "mcp: skill {} has no {MAIN}", s.name);
            let files = s.files.iter().enumerate().map(|(i, f)| {
                assert!(valid_path(f.path) && valid_mime(f.mime), "mcp: invalid file {:?} for skill {}", f.path, s.name);
                assert!(s.files[..i].iter().all(|other| other.path != f.path), "mcp: two resources with URI skill://{}/{}", s.name, f.path);
                ExactFile { file: f, manifest: Manifest { digest: sha256(f.text.as_bytes()), size: f.text.len() } }
            }).collect();
            SkillRecord { name: s.name, description: s.description, files: SkillFiles::Exact(files) }
        }).collect();
        self.batches.push(Batch::Skills(records));
    }

    fn check_skill(&self, name: &str, description: &str, mut before: impl Iterator<Item = &'static str>) {
        assert!((1..=64).contains(&name.len()) && !name.starts_with('-') && !name.ends_with('-') && !name.contains("--")
            && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'), "mcp: bad skill name {name:?}");
        assert!(!description.trim().is_empty() && description.chars().count() <= 1024, "mcp: bad description for skill {name}");
        assert!(self.find_skill(name).is_none() && before.all(|other| other != name), "mcp: two resources with URI skill://{name}/{MAIN}");
    }

    fn find_skill(&self, name: &str) -> Option<&SkillRecord> {
        self.batches.iter().find_map(|b| match b {
            Batch::Skills(skills) => skills.iter().find(|s| s.name == name),
            _ => None,
        })
    }

    fn find(&self, uri: &str) -> Option<Entry<'_>> {
        if let Some(path) = uri.strip_prefix("skill://") {
            let (name, path) = path.split_once('/')?;
            return self.find_skill(name)?.file(path);
        }
        self.batches.iter().find_map(|b| match b {
            Batch::Resources(rs) => rs.iter().find(|r| r.uri == uri).map(Entry::Resource),
            _ => None,
        })
    }

    fn has_skills(&self) -> bool { self.batches.iter().any(|b| matches!(b, Batch::Skills(..))) }

    pub(super) fn capabilities(&self, o: &mut Vec<u8>) {
        if !self.prompts.is_empty() { o.extend_from_slice(br#","prompts":{}"#) }
        if !self.batches.is_empty() || self.dynamic.is_some() { o.extend_from_slice(br#","resources":{}"#) }
        if self.has_skills() { o.extend_from_slice(b",\"extensions\":{\"io.modelcontextprotocol/skills\":{}}") }
    }

    #[cold]
    fn answer<'a>(&self, q: Query<'_, '_, 'a, P>, o: &'a mut Vec<u8>) -> Response<'a, P> {
        let Query { info, id, method, params, modern, protected, ttl_ms, header, subject } = q;
        let bad = |o: &mut Vec<u8>, message| Response::Ready(fault(o, 200, Some(id), -32602, message, None));
        if !self.prompts.is_empty() && matches!(method, "prompts/list" | "prompts/get") {
            let a = self.prompt(q, o);
            return Response::Ready(a);
        }
        if self.batches.is_empty() && self.dynamic.is_none() { return Response::Ready(method_not_found(o, id, modern)) }
        let skill = method == "skills/list";
        let entry = match method {
            "resources/list" | "resources/templates/list" => None,
            "skills/list" if self.has_skills() => None,
            "skills/get" if self.has_skills() => {
                let Some(uri) = params.str("uri") else { return bad(o, "uri is required") };
                let Some(s) = uri.strip_prefix("skill://").and_then(|u| u.strip_suffix("/SKILL.md")).and_then(|n| self.find_skill(n)) else {
                    return bad(o, if self.find(uri).is_some() { "Unknown skill URI" } else { "Unknown resource URI" });
                };
                info.open(o, id, modern);
                if !modern { o.extend_from_slice(br#""resultType":"complete","#); }
                o.extend_from_slice(br#""skill":"#); s.describe(o);
                self.cache(o, ttl_ms, protected);
                o.extend_from_slice(b"}}");
                return Response::Ready(status(200));
            }
            "resources/read" => {
                let Some(uri) = params.str("uri") else { return bad(o, "uri is required") };
                if modern && let Some(h) = header && h("mcp-name").and_then(header_value).as_deref() != Some(uri) {
                    return Response::Ready(fault(o, 400, Some(id), -32020, "Mcp-Name header does not match the body", None));
                }
                if let Some(entry) = self.find(uri) {
                    Some(entry)
                } else if let Some(d) = &self.dynamic {
                    if !scheme(uri).is_some_and(|s| !s.eq_ignore_ascii_case("skill")) {
                        return Response::Ready(catalog_error(o, id, CatalogError::NotFound, "Resource not found"));
                    }
                    let (read, uri, id) = (d.read, uri.to_owned(), id.to_owned());
                    return Response::Read(Box::pin(async move {
                        let r = match read(subject, &uri).await {
                            Ok(r) if valid_mime(r.mime) && std::str::from_utf8(&r.text).is_ok() => r,
                            Ok(_) => return catalog_error(o, &id, CatalogError::Failed("Invalid resource content".into()), "Resource not found"),
                            Err(e) => return catalog_error(o, &id, e, "Resource not found"),
                        };
                        info.open(o, &id, modern);
                        o.extend_from_slice(br#""contents":[{"uri":"#); j::str(o, uri.as_bytes());
                        o.extend_from_slice(br#","mimeType":"#); j::str(o, r.mime.as_bytes());
                        o.extend_from_slice(br#","text":"#); j::str(o, &r.text); o.extend_from_slice(b"}]}}");
                        status(200)
                    }));
                } else { return bad(o, "Unknown resource URI") }
            }
            _ => return Response::Ready(method_not_found(o, id, modern)),
        };
        if method.ends_with("/list") && params.get("cursor").is_some() { return bad(o, "invalid cursor") }
        info.open(o, id, modern);
        if skill && !modern { o.extend_from_slice(b"\"resultType\":\"complete\",") }
        match (method, entry) {
            ("resources/templates/list", _) => {
                o.extend_from_slice(br#""resourceTemplates":["#);
                if let Some(d) = &self.dynamic {
                    for (i, t) in d.templates.iter().enumerate() {
                        if i > 0 { o.push(b',') }
                        describe(o, br#"{"uriTemplate":"#, t.uri_template, t.name, t.description, t.mime);
                    }
                }
                o.push(b']');
            }
            ("resources/read", Some(e)) => e.read(o),
            _ => self.list(o, skill),
        }
        if skill { self.cache(o, ttl_ms, protected) } else if modern { super::cache(o, ttl_ms, protected) }
        o.extend_from_slice(b"}}");
        Response::Ready(status(200))
    }

    fn cache(&self, o: &mut Vec<u8>, ttl_ms: u32, protected: bool) {
        if let Some((ttl_ms, scope)) = self.skills_cache {
            o.extend_from_slice(br#","ttlMs":"#); j::num(o, ttl_ms.into(), 1);
            o.extend_from_slice(match scope { CacheScope::Private => br#","cacheScope":"private""#, CacheScope::Public => br#","cacheScope":"public""# });
        } else { super::cache(o, ttl_ms, protected) }
    }

    fn prompt(&self, q: Query<'_, '_, '_, P>, o: &mut Vec<u8>) -> Answer<P> {
        let Query { info, id, method, params, modern, protected, ttl_ms, header, subject } = q;
        let mut prompts = self.prompts.iter().flat_map(|ps| *ps);
        let bad = |o: &mut Vec<u8>, message| fault(o, 200, Some(id), -32602, message, None);
        if method == "prompts/list" {
            if params.get("cursor").is_some() { return bad(o, "invalid cursor") }
            info.open(o, id, modern);
            o.extend_from_slice(br#""prompts":["#);
            for (i, p) in prompts.enumerate() {
                if i > 0 { o.push(b',') }
                o.push(b'{');
                o.extend_from_slice(br#""name":"#); j::str(o, p.name.as_bytes());
                o.extend_from_slice(br#","description":"#); j::str(o, p.description.as_bytes()); o.push(b'}');
            }
            o.push(b']');
            if modern { super::cache(o, ttl_ms, protected); }
        } else {
            let Some(name) = params.str("name") else { return bad(o, "name is required") };
            if modern && let Some(h) = header && h("mcp-name").and_then(header_value).as_deref() != Some(name) {
                return fault(o, 400, Some(id), -32020, "Mcp-Name header does not match the body", None);
            }
            let Some(prompt) = prompts.find(|p| p.name == name) else { return bad(o, "Unknown prompt name") };
            let args = if matches!(params.get("arguments"), None | Some(mote::json::Val::Null)) { Some("{}") } else { params.nested("arguments") };
            let Some(args) = args.filter(|a| crate::json::arguments(a).is_some_and(|o| crate::json::unique_children(&o))) else { return bad(o, "arguments must be an object without repeated names") };
            let text = match (prompt.get)(subject, args) { Ok(text) => text, Err(e) => return catalog_error(o, id, e, "Unknown prompt name") };
            info.open(o, id, modern);
            o.extend_from_slice(br#""messages":[{"role":"user","content":{"type":"text","text":"#);
            j::str(o, text.as_bytes()); o.extend_from_slice(b"}}]");
        }
        o.extend_from_slice(b"}}");
        status(200)
    }

    fn list(&self, o: &mut Vec<u8>, skills_only: bool) {
        o.extend_from_slice(if skills_only { b"\"skills\":[" } else { b"\"resources\":[" });
        let start = o.len();
        let comma = |o: &mut Vec<u8>| { if o.len() != start { o.push(b','); } };
        for b in &self.batches {
            match b {
                Batch::Resources(rs) if !skills_only => for r in *rs { comma(o); Entry::Resource(r).describe(o, false); },
                Batch::Skills(skills) => for s in skills {
                    if skills_only { comma(o); s.describe(o); }
                    else if self.skills_once { if let Some(e) = s.file(MAIN) { comma(o); e.describe(o, true) } }
                    else { s.each_file(|e| { comma(o); e.describe(o, false); }); }
                },
                _ => {}
            }
        }
        if !skills_only && let Some(d) = &self.dynamic {
            for r in d.entries { comma(o); describe(o, br#"{"uri":"#, r.uri, r.name, r.description, r.mime); }
        }
        o.push(b']');
    }
}

fn describe(o: &mut Vec<u8>, first: &[u8], uri: &str, name: &str, description: &str, mime: &str) {
    o.extend_from_slice(first); j::str(o, uri.as_bytes());
    o.extend_from_slice(br#","name":"#); j::str(o, name.as_bytes());
    if !description.is_empty() { o.extend_from_slice(br#","description":"#); j::str(o, description.as_bytes()); }
    o.extend_from_slice(br#","mimeType":"#); j::str(o, mime.as_bytes()); o.push(b'}');
}

fn catalog_error<P>(o: &mut Vec<u8>, id: &str, error: CatalogError, not_found: &str) -> Answer<P> {
    let (code, message) = match &error {
        CatalogError::NotFound => (-32002, not_found),
        CatalogError::PermissionDenied(message) => (-32003, message.as_str()),
        CatalogError::Failed(message) => (-32603, message.as_str()),
    };
    fault(o, 200, Some(id), code, message, None)
}

fn skill_uri(o: &mut Vec<u8>, name: &str, path: &str) {
    o.extend_from_slice(b"\"skill://");
    path_contents(o, name, path);
    o.push(b'"');
}

fn skill_path(o: &mut Vec<u8>, name: &str, path: &str) {
    o.push(b'"'); path_contents(o, name, path); o.push(b'"');
}

fn path_contents(o: &mut Vec<u8>, name: &str, path: &str) {
    o.extend_from_slice(name.as_bytes());
    o.push(b'/');
    o.extend_from_slice(path.as_bytes());
}

fn valid_path(path: &str) -> bool {
    path.split('/').all(|s| !matches!(s, "" | "." | "..") && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b)))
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

pub(super) enum Response<'a, P: 'static> { Ready(Answer<P>), Read(Pin<Box<dyn Future<Output = Answer<P>> + 'a>>) }

#[derive(Clone, Copy)]
pub(super) struct Query<'a, 'r, 'p, P> {
    pub info: Info,
    pub id: &'a str,
    pub method: &'a str,
    pub params: &'a Object<'a>,
    pub modern: bool,
    pub protected: bool,
    pub ttl_ms: u32,
    pub header: Option<super::Headers<'r, 'a>>,
    pub subject: Option<&'p P>,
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
