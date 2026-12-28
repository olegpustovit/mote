//! `mote new <name>`: a complete app from the template embedded here.
use crate::{Result, project, sql, ui};
use std::path::{Path, PathBuf};

const REPOSITORY: &str = "https://github.com/olegpustovit/mote";

macro_rules! template {
    ($($to:literal <- $from:literal),+ $(,)?) => {
        &[$(($to, include_str!(concat!("../template/", $from)))),+]
    };
}

const FILES: &[(&str, &str)] = template!(
    ".gitignore" <- "gitignore",
    "AGENTS.md" <- "AGENTS.md.in",
    "Cargo.toml" <- "Cargo.toml.in",
    "build.sh" <- "build.sh.in",
    "start.sh" <- "start.sh.in",
    "mote.toml" <- "mote.toml.in",
    "clippy.toml" <- "clippy.toml",
    "rustfmt.toml" <- "rustfmt.toml",
    "src/main.rs" <- "src/main.rs",
    "src/ui.rs" <- "src/ui_plain.rs",
);

const RESOURCE: &[(&str, &str)] = template!(
    "migrations/0001_init.sql" <- "migrations/0001_init.sql",
    "src/{{resource_id}}.rs" <- "src/items.rs",
    "src/web.rs" <- "src/web.rs",
    "src/sql/{{resource_id}}.sql" <- "src/sql/items.sql",
    "src/db.rs" <- "src/db.rs",
    "tests/api.rs" <- "tests/api.rs.in",
    "web/index.html" <- "plain/index.html.in",
);

const EMPTY: &[(&str, &str)] = template!(
    "src/db.rs" <- "src/db_empty.rs",
    "tests/api.rs" <- "empty-test.rs.in",
    "web/index.html" <- "plain/empty.html.in",
);

const REACT: &[(&str, &str)] = template!(
    "ui/package.json" <- "ui/package.json.in",
    "ui/bun.lock" <- "ui/bun.lock.in",
    "ui/vite.config.ts" <- "ui/vite.config.ts",
    "ui/tsconfig.json" <- "ui/tsconfig.json",
    "ui/index.html" <- "ui/index.html.in",
    "ui/scripts/check-size.ts" <- "ui/scripts/check-size.ts",
    "ui/src/main.tsx" <- "ui/src/main.tsx",
    "ui/src/router.tsx" <- "ui/src/router.tsx",
    "ui/src/index.css" <- "ui/src/index.css",
    "ui/src/routes/__root.tsx" <- "ui/src/routes/__root.tsx.in",
    "ui/src/lib/api.ts" <- "ui/src/lib/api.ts",
    "ui/src/lib/live.ts" <- "ui/src/lib/live.ts",
    "ui/src/lib/stale.ts" <- "ui/src/lib/stale.ts",
);

const REACT_RESOURCE: &[(&str, &str)] = template!(
    "ui/src/routes/index.tsx" <- "ui/src/routes/index.tsx",
    "ui/src/routes/{{resource}}.$id.tsx" <- "ui/src/routes/items.$id.tsx",
    "ui/src/features/{{resource}}/queries.ts" <- "ui/src/features/items/queries.ts",
);
const REACT_EMPTY: &[(&str, &str)] = template!("ui/src/routes/index.tsx" <- "ui/src/routes/empty.tsx.in");

pub fn run(args: &[String]) -> Result {
    let usage = "usage: mote new <name> [--path <mote checkout>] [--no-ui] [--resource <slug|none>]";
    let (mut name, mut checkout, mut react, mut slug) = (None, None, true, "items");
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--path" => checkout = Some(args.next().ok_or(usage)?),
            "--no-ui" => react = false,
            "--resource" => slug = args.next().ok_or(usage)?,
            a if !a.starts_with('-') && name.is_none() => name = Some(a),
            _ => return Err(usage.into()),
        }
    }
    let name = name.ok_or(usage)?;
    check_name(name)?;
    let resource = resource(slug)?;
    let id = resource.as_deref().unwrap_or("none");
    let root = PathBuf::from(name);
    if std::fs::read_dir(&root).is_ok_and(|mut d| d.next().is_some()) || root.is_file() {
        return Err(format!("{name} already exists"));
    }
    let (mote, mote_pg) = dependencies(checkout.map(Path::new))?;
    let db = name.replace('-', "_");
    let (read, resource_notes, module, dispatch) = if resource.is_some() {
        (format!("/api/{slug}"), format!("The /api/{slug} example is in src/{id}.rs and src/sql/{id}.sql."),
            format!("mod {id};\n"), format!("{id}::route(r, c).await.unwrap_or_else(not_found)"))
    } else {
        ("/healthz".into(), "There is no example resource.".into(), String::new(), "not_found()".into())
    };
    let pairs = [
        ("{{name}}", name), ("{{db}}", &db), ("{{mote}}", &mote), ("{{mote_pg}}", &mote_pg),
        ("{{resource}}", slug), ("{{resource_id}}", id), ("{{read_path}}", &read), ("{{resource_notes}}", &resource_notes),
        ("{{resource_before_ui}}", &module),
        ("{{resource_after_ui}}", if resource.is_some() { "mod web;\n" } else { "" }),
        ("{{api_dispatch}}", &dispatch),
        ("{{write_notes}}", if resource.is_some() { " Finish each write with finish(tx, done) to notify in the same transaction." } else { "" }),
        ("{{ui_notes}}", if react { "- Use mote dev for the app and Vite. Run mote ui to regenerate web/ and src/ui.rs.\n- One file and chunk per route. Commit the generated routeTree.gen.ts and leave edits to the router plugin. See mote docs cli ui for data loaders, search params, size limits and shadcn." } else { "- Use mote dev to rebuild on Rust, SQL, migration and web/index.html edits. No Bun needed." }),
    ];
    let chosen = if resource.is_some() { RESOURCE } else { EMPTY };
    let ui = if !react { &[][..] } else if resource.is_some() { REACT_RESOURCE } else { REACT_EMPTY };
    for (path, text) in FILES.iter().chain(chosen).chain(react.then_some(REACT).into_iter().flatten()).chain(ui) {
        let target = root.join(render(path, &pairs));
        project::write(&target, render(text, &pairs))?;
        if matches!(*path, "build.sh" | "start.sh") {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755))
                .map_err(|e| format!("{}: {e}", target.display()))?;
        }
    }
    // The width of a name changes where rustfmt wraps the generated Rust, including db.rs.
    if resource.is_some() && slug != "items" {
        let status = project::cargo().arg("fmt").current_dir(&root).status().map_err(|e| format!("cargo fmt: {e}"))?;
        if !status.success() { return Err("cargo fmt failed".into()); }
    }

    let react_ready = react && project::found("bun");
    if react_ready {
        ui::build(&root)?;
    } else if react {
        println!("Bun is unavailable. The binary serves the plain page until you run mote ui.");
    }
    let launch = if !react || react_ready { "mote dev" } else { "./build.sh && ./start.sh" };
    println!("\nCreated {name}. Next:\n  cd {name}\n  # Set APP_DATABASE_URL for your PostgreSQL server.\n  mote t\n  {launch}");
    Ok(())
}

/// Substitute template keys once, so a checkout path may contain literal braces.
fn render(mut text: &str, pairs: &[(&str, &str)]) -> String {
    let mut result = String::with_capacity(text.len());
    while let Some(at) = text.find("{{") {
        result.push_str(&text[..at]);
        text = &text[at..];
        if let Some((key, value)) = pairs.iter().find(|(key, _)| text.starts_with(key)) {
            result.push_str(value);
            text = &text[key.len()..];
        } else {
            result.push_str("{{");
            text = &text[2..];
        }
    }
    result.push_str(text);
    result
}

/// A URL slug and JSON key, with hyphens mapped to underscores for Rust and PostgreSQL.
fn resource(slug: &str) -> Result<Option<String>> {
    if slug == "none" { return Ok(None); }
    let shape = slug.starts_with(|c: char| c.is_ascii_lowercase()) && slug.len() <= 32
        && slug.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        && !slug.ends_with('-') && !slug.contains("--");
    if !shape { return Err(format!("{slug:?} is not a resource slug: use lowercase words joined by hyphens, or none")); }
    let id = slug.replace('-', "_");
    // PostgreSQL 18 pg_get_keywords categories R (reserved) and T (can't name a table).
    const SQL: &str = "all analyse analyze and any array as asc asymmetric authorization binary both case cast check collate collation column concurrently constraint create cross current_catalog current_date current_role current_schema current_time current_timestamp current_user default deferrable desc distinct do else end except false fetch for foreign freeze from full grant group having ilike in initially inner intersect into is isnull join lateral leading left like limit localtime localtimestamp natural not notnull null offset on only or order outer overlaps placing primary references returning right select session_user similar some symmetric system_user table tablesample then to trailing true union unique user using variadic verbose when where window with";
    let starter = matches!(id.as_str(), "api" | "assets" | "conf" | "db" | "events" | "healthz" | "http" | "index"
        | "log" | "main" | "mcp" | "mote" | "mote_pg" | "next" | "pg" | "rt" | "std" | "ui" | "web");
    let rust = matches!(id.as_str(), "macro_rules" | "raw" | "safe") || sql::ident(&id).as_deref() != Some(&id);
    if starter || rust || id.starts_with("pg_") || SQL.split_ascii_whitespace().any(|w| w == id) {
        return Err(format!("{slug:?} is reserved; choose another resource name"));
    }
    Ok(Some(id))
}

/// A name that works as a directory, a crate, a binary and (with `-` as `_`) a database.
fn check_name(name: &str) -> Result {
    let shape = name.starts_with(|c: char| c.is_ascii_lowercase())
        && name.len() <= 40
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    let taken = ["test", "core", "std", "alloc", "build", "deps", "examples", "incremental", "mote", "mote-pg", "self", "super", "crate"];
    if shape && !taken.contains(&name) {
        Ok(())
    } else {
        Err(format!("{name:?} will not do: use lowercase letters, digits, - and _, starting with a letter"))
    }
}

/// Where Cargo finds `mote` and `mote-pg`: a tag of the repository, or a local checkout.
fn dependencies(checkout: Option<&Path>) -> Result<(String, String)> {
    let Some(checkout) = checkout else {
        let tag = concat!("v", env!("CARGO_PKG_VERSION"));
        let spec = format!("git = \"{REPOSITORY}\", tag = \"{tag}\"");
        return Ok((spec.clone(), spec));
    };
    let checkout = checkout.canonicalize().map_err(|e| format!("{}: {e}", checkout.display()))?;
    let spec = |krate: &str| {
        let dir = checkout.join("crates").join(krate);
        let text = dir.to_str().filter(|t| !t.contains(['"', '\\'])).ok_or("the checkout path cannot go in Cargo.toml")?;
        if dir.join("Cargo.toml").is_file() {
            Ok::<_, String>(format!("path = \"{text}\""))
        } else {
            Err(format!("{} is not a mote checkout: no crates/{krate}", checkout.display()))
        }
    };
    Ok((spec("mote")?, spec("mote-pg")?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_no_placeholder_behind() {
        for (path, text) in FILES {
            let filled = ["name", "db", "mote", "mote_pg"].iter().fold((*text).to_owned(), |t, k| t.replace(&format!("{{{{{k}}}}}"), "x"));
            // rustfmt-style format strings double their braces; the template's placeholders are all names.
            let left = filled.match_indices("{{").any(|(i, _)| filled[i + 2..].split_once("}}").is_some_and(|(k, _)| matches!(k, "name" | "db" | "mote" | "mote_pg")));
            assert!(!left, "{path}");
        }
        assert!(RESOURCE.iter().any(|f| f.0 == "src/db.rs" && f.1.contains("pub mod {{resource_id}}")));
    }

    #[test]
    fn replacements_are_literal() {
        assert_eq!(render("{{mote}} {{resource}} {{42}}", &[("{{mote}}", "{{resource}}"), ("{{resource}}", "logs")]),
            "{{resource}} logs {{42}}");
    }

    #[test]
    fn checks_names_and_checkouts() {
        assert!(check_name("my-app_2").is_ok());
        assert_eq!(resource("job-runs").unwrap().as_deref(), Some("job_runs"));
        assert_eq!(resource("none").unwrap(), None);
        for bad in ["events", "../events", "job/", "UPPER", "jobs-", "a--b", "db", "ui", "web", "main", "mote", "mote-pg",
            "next", "gen", "self", "type", "macro-rules", "select", "current-date", "user", "binary", "pg-class"] {
            assert!(resource(bad).is_err(), "{bad}");
        }
        for bad in ["", "2a", "A", "a b", "../x", "test", "mote"] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
        assert!(dependencies(Some(Path::new("/nonexistent"))).is_err());
        assert!(dependencies(None).unwrap().0.contains("tag = \"v"));
    }
}
