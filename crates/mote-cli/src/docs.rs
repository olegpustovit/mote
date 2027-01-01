//! `mote docs`: the pages of docs/, as they were when this command was built, so they match the engine
//! version it uses, and the signatures read from its sources.
use crate::{api, write_stdout};
use std::io::{self, Write};

const PAGES: &[(&str, &str, &str)] = &[
    ("mote", "routes, replies, streaming, JSON, settings, logging, shutdown, HTTP client", include_str!("../../../docs/mote.md")),
    ("mote-pg", "queries, transactions, errors, notifications, jobs, tests", include_str!("../../../docs/mote-pg.md")),
    ("mote-sqlite", "SQLite in one file: reads, writes, migrations, a smaller build", include_str!("../../../docs/mote-sqlite.md")),
    ("mote-tls", "HTTPS to other services", include_str!("../../../docs/mote-tls.md")),
    ("mote-s3", "object storage: put, get, list, uploads in parts", include_str!("../../../docs/mote-s3.md")),
    ("mote-mcp", "MCP server: tools, argument checks, bearer tokens, rate limit", include_str!("../../../docs/mote-mcp.md")),
    ("mote-auth", "sign-in with OpenID Connect, sessions, cross-site refusal", include_str!("../../../docs/mote-auth.md")),
    ("mote-files", "uploads to disk, forms with files, downloads", include_str!("../../../docs/mote-files.md")),
    ("cli", "the mote command, settings, tests, build, budgets, SQL files", include_str!("../../../docs/cli.md")),
    ("page", "designing in place, saving edits offline, browser suites", include_str!("../../../docs/page.md")),
    ("patterns", "AI relay, webhooks, job state, PATCH, paging, uploads, files of any size", include_str!("../../../docs/patterns.md")),
];

// Keep the section key stable even when the Markdown heading changes.
fn parts(page: &str) -> (&str, impl Iterator<Item = (&str, &str, &str)> + Clone) {
    let mut parts = page.split("\n<!-- section: ");
    let short = parts.next().unwrap();
    (short, parts.map(|part| {
        let (heading, body) = part.split_once(" -->\n").expect("section marker ends on its own line");
        let (name, about) = heading.split_once(" | ").expect("section has a name and a description");
        (name, about, body)
    }))
}

pub fn run(args: &[String]) -> crate::Result {
    write_stdout(|out| write(out, args))
}

fn write(out: &mut impl Write, args: &[String]) -> io::Result<()> {
    let krate = |name: &str| {
        let name = name.replace('_', "-");
        api::CRATES.into_iter().find(|c| *c == name).ok_or_else(|| io::Error::other(format!("no crate {name}: {}", api::CRATES.join(", "))))
    };
    let kb = |text: &str| text.len().div_ceil(1024);
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => {
            for (name, about, page) in PAGES {
                writeln!(out, "mote docs {name:<11}{:>5} bytes  {about}", parts(page).0.len())?;
            }
            let sizes: Vec<String> = api::CRATES.iter().map(|c| format!("{c} {}", kb(&api::text(c)))).collect();
            writeln!(out, "mote docs api [crate]     every public signature with its doc comment; instead of reading the sources")?;
            writeln!(out, "                          KB: {}", sizes.join(", "))?;
        }
        ["api"] => for c in api::CRATES { write!(out, "{}", api::text(c))?; },
        ["api", name] => write!(out, "{}", api::text(krate(name)?))?,
        [name] | [name, _] => {
            let &(name, _, page) = PAGES.iter().find(|p| p.0 == name.trim_end_matches(".md"))
                .ok_or_else(|| io::Error::other(format!("no page {name}; `mote docs` lists them")))?;
            let (short, sections) = parts(page);
            match args.get(1).map(String::as_str) {
                None => {
                    write!(out, "{short}")?;
                    writeln!(out, "\n## Sections of {name}")?;
                    for (key, about, body) in sections {
                        writeln!(out, "- `mote docs {name} {key}` ({} bytes) — {about}", body.len())?;
                    }
                    writeln!(out, "- `mote docs {name} all` shows the whole page.")?;
                }
                Some("all") => {
                    write!(out, "{short}")?;
                    for (_, _, body) in sections { write!(out, "\n{body}")?; }
                }
                Some(key) => match sections.clone().find(|section| section.0 == key) {
                    Some((_, _, body)) => write!(out, "{body}")?,
                    None => {
                        let valid = sections.map(|s| s.0).chain(["all"]).collect::<Vec<_>>().join(", ");
                        return Err(io::Error::other(format!("no section {key} in {name}; choose {valid}")));
                    }
                },
            }
        }
        _ => return Err(io::Error::other("usage: mote docs [page [section|all]] or mote docs api [crate]")),
    }
    Ok(())
}
