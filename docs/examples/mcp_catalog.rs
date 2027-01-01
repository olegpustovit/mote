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
