//! `mote docs`: the pages of docs/, as they were when this command was built, so they match the engine
//! version it uses, and the signatures read from its sources.
use crate::api;

const PAGES: &[(&str, &str, &str)] = &[
    ("mote", "routes, replies, streaming, JSON, settings, logging, shutdown, HTTP client", include_str!("../../../docs/mote.md")),
    ("mote-pg", "queries, transactions, errors, notifications, jobs, tests", include_str!("../../../docs/mote-pg.md")),
    ("mote-tls", "HTTPS to other services", include_str!("../../../docs/mote-tls.md")),
    ("mote-mcp", "MCP server: tools, argument checks, bearer tokens, rate limit", include_str!("../../../docs/mote-mcp.md")),
    ("mote-auth", "sign-in with OpenID Connect, sessions, cross-site refusal", include_str!("../../../docs/mote-auth.md")),
    ("mote-files", "uploads to disk, forms with files, downloads", include_str!("../../../docs/mote-files.md")),
    ("cli", "the mote command, settings, tests, build, budgets, SQL files", include_str!("../../../docs/cli.md")),
    ("page", "designing in place, saving edits offline, browser suites", include_str!("../../../docs/page.md")),
    ("patterns", "AI relay, webhooks, job state, PATCH, paging, uploads, files of any size", include_str!("../../../docs/patterns.md")),
];

pub fn run(args: &[String]) -> crate::Result {
    let krate = |name: &str| {
        let name = name.replace('_', "-");
        api::CRATES.into_iter().find(|c| *c == name).ok_or_else(|| format!("no crate {name}: {}", api::CRATES.join(", ")))
    };
    let kb = |text: &str| text.len().div_ceil(1024);
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => {
            for (name, about, page) in PAGES {
                println!("mote docs {name:<11}{:>3} KB  {about}", kb(page));
            }
            let sizes: Vec<String> = api::CRATES.iter().map(|c| format!("{c} {}", kb(&api::text(c)))).collect();
            println!("mote docs api [crate]     every public signature with its doc comment; instead of reading the sources");
            println!("                          KB: {}", sizes.join(", "));
        }
        ["api"] => api::CRATES.iter().for_each(|c| print!("{}", api::text(c))),
        ["api", name] => print!("{}", api::text(krate(name)?)),
        [name] => match PAGES.iter().find(|p| p.0 == name.trim_end_matches(".md")) {
            Some(page) => print!("{}", page.2),
            None => return Err(format!("no page {name}; `mote docs` lists them")),
        },
        _ => return Err("one page at a time".into()),
    }
    Ok(())
}
