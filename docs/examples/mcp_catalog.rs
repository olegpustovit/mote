use mote_mcp::{Resource, Server, Skill};

static RESOURCES: [Resource; 1] = [Resource {
    uri: "guide:/notes",
    name: "Notes guide",
    description: "Where to keep working notes.",
    mime: "text/plain",
    text: "Keep one note per topic.\n",
}];

static SKILLS: [Skill; 1] = [Skill {
    name: "review-notes",
    description: "Review notes before sharing them.",
    text: "# Review notes\n\nCheck facts and remove private details before sharing.\n",
}];

fn server() -> Server {
    Server::new("notes", "1.0.0", &[]).resources(&RESOURCES).skills(&SKILLS)
}

#[test]
fn static_catalog() {
    let _ = server();
}
