//! `mote docs`: the pages of docs/, as they were when this command was built, so they match the engine version it uses.

const PAGES: &[(&str, &str, &str)] = &[
    ("mote", "routes, replies, streaming, JSON, settings, logging, HTTP client", include_str!("../../../docs/mote.md")),
    ("mote-pg", "queries, transactions, errors, notifications, jobs, tests", include_str!("../../../docs/mote-pg.md")),
    ("mote-tls", "HTTPS to other services", include_str!("../../../docs/mote-tls.md")),
    ("mote-mcp", "MCP server: tools, argument checks, bearer tokens, rate limit", include_str!("../../../docs/mote-mcp.md")),
    ("mote-auth", "sign-in with OpenID Connect, sessions, cross-site refusal", include_str!("../../../docs/mote-auth.md")),
    ("mote-files", "uploads to disk, forms with files, downloads", include_str!("../../../docs/mote-files.md")),
    ("cli", "the mote command, SQL files, types, budgets", include_str!("../../../docs/cli.md")),
    ("patterns", "AI relay, webhooks, job state, PATCH, paging, uploads, files of any size", include_str!("../../../docs/patterns.md")),
];

pub fn run(args: &[String]) -> crate::Result {
    match args {
        [] => {
            for (name, about, _) in PAGES {
                println!("mote docs {name:<10}{about}");
            }
            Ok(())
        }
        [name] => match PAGES.iter().find(|p| p.0 == name.trim_end_matches(".md")) {
            Some(page) => {
                print!("{}", page.2);
                Ok(())
            }
            None => Err(format!("no page {name}; `mote docs` lists them")),
        },
        _ => Err("one page at a time".into()),
    }
}
