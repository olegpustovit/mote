use mote_mcp::{CacheScope, Resource, Server, SkillBundle, SkillFile};

static RESOURCES: [Resource; 1] = [Resource {
    uri: "guide:/notes",
    name: "Notes guide",
    description: "Where to keep working notes.",
    mime: "text/plain",
    text: "Keep one note per topic.\n",
}];

static FILES: [SkillFile; 2] = [
    SkillFile {
        path: "SKILL.md",
        mime: "text/markdown",
        text: "---\nname: review-notes\ndescription: Check notes before sharing.\n---\nSee roles/reviewer.md.\n",
    },
    SkillFile {
        path: "roles/reviewer.md",
        mime: "text/markdown",
        text: "Check facts and remove private details before sharing.\n",
    },
];
static SKILLS: [SkillBundle; 1] = [SkillBundle {
    name: "review-notes",
    description: "Check notes before sharing.",
    files: &FILES,
}];

fn server() -> Server {
    Server::new("notes", "1.0.0", &[])
        .resources(&RESOURCES)
        .skill_bundles(&SKILLS)
        .skills_cache(3_600_000, CacheScope::Public)
}

#[test]
fn static_catalog() {
    let _ = server();
}

#[derive(Clone, Copy)]
struct Reader { user: &'static str, may_read: bool }

static TOOLS: [mote_mcp::Tool<Reader>; 1] = [mote_mcp::Tool {
    name: "owner", title: "Owner", description: "Return the caller's name.",
    input: r#"{"type":"object","additionalProperties":false}"#,
    output: None, hints: mote_mcp::Hints::READ, streams: false,
    run: |call| Box::pin(async move {
        match call.subject {
            Some(who) => mote_mcp::ToolResult::text(who.user),
            None => mote_mcp::ToolResult::error("Sign in first"),
        }
    }),
}];
static PROMPTS: [mote_mcp::Prompt<Reader>; 1] = [mote_mcp::Prompt {
    name: "outline", description: "Make a notes outline",
    get: |who, _| Ok(format!("Outline the notes for {}.", checked(who)?.user)),
}];
static TEMPLATES: [mote_mcp::ResourceTemplate; 1] = [mote_mcp::ResourceTemplate {
    uri_template: "guide:/notes/{owner}", name: "Notes", description: "Notes for the signed-in user", mime: "text/plain",
}];

fn checked(who: Option<&Reader>) -> Result<&Reader, mote_mcp::CatalogError> {
    who.filter(|who| who.may_read).ok_or_else(|| mote_mcp::CatalogError::PermissionDenied("Ask for notes:read".into()))
}

fn read<'a>(who: Option<&'a Reader>, uri: &'a str) -> mote_mcp::Reading<'a> {
    Box::pin(async move {
        let who = checked(who)?;
        if uri.strip_prefix("guide:/notes/") != Some(who.user) { return Err(mote_mcp::CatalogError::NotFound) }
        Ok(mote_mcp::ResourceText { mime: "text/plain", text: b"Your notes go here.".to_vec() })
    })
}

fn protected_server() -> Server<Reader> {
    use mote_mcp::{Auth, Check, ToolDenied, ToolRequest};
    Server::new_nested("notes", "1.0.0", &TOOLS)
        .tool_policy(|who, _, request| {
            if checked(who).is_ok() { return Ok(()) }
            Err(match request {
                ToolRequest::List => ToolDenied::Unknown,
                ToolRequest::Call => ToolDenied::Message("Ask for notes:read".into()),
            })
        })
        .prompts(&PROMPTS).dynamic_resources(&[], &TEMPLATES, read)
        .protect(Auth {
            resource: "https://notes.example/mcp".into(), authorization_servers: vec![], scopes: vec!["notes:read".into()],
            // Look up and validate your bearer token here. This example denies every token.
            check: |_| Box::pin(async { Check::Invalid }),
        })
}

#[test]
fn typed_catalog() {
    assert!(protected_server().metadata_path().unwrap().ends_with("/mcp"));
}
