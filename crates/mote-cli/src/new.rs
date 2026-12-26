//! `mote new <name>`: a complete app from the template embedded here.
use crate::{Result, project, ui};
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
    "Makefile" <- "Makefile.in",
    "mote.toml" <- "mote.toml.in",
    "clippy.toml" <- "clippy.toml",
    "rustfmt.toml" <- "rustfmt.toml",
    "migrations/0001_init.sql" <- "migrations/0001_init.sql",
    "src/main.rs" <- "src/main.rs",
    "src/items.rs" <- "src/items.rs",
    "src/web.rs" <- "src/web.rs",
    "src/sql/items.sql" <- "src/sql/items.sql",
    "src/db.rs" <- "src/db.rs",
    "tests/api.rs" <- "tests/api.rs.in",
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
    "ui/src/routes/index.tsx" <- "ui/src/routes/index.tsx",
    "ui/src/routes/items.$id.tsx" <- "ui/src/routes/items.$id.tsx",
    "ui/src/features/items/queries.ts" <- "ui/src/features/items/queries.ts",
    "ui/src/lib/api.ts" <- "ui/src/lib/api.ts",
    "ui/src/lib/live.ts" <- "ui/src/lib/live.ts",
    "ui/src/lib/stale.ts" <- "ui/src/lib/stale.ts",
);

pub fn run(args: &[String]) -> Result {
    let usage = "usage: mote new <name> [--path <mote checkout>] [--no-ui]";
    let (mut name, mut checkout, mut build_ui) = (None, None, true);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--path" => checkout = Some(args.next().ok_or(usage)?),
            "--no-ui" => build_ui = false,
            a if !a.starts_with('-') && name.is_none() => name = Some(a),
            _ => return Err(usage.into()),
        }
    }
    let name = name.ok_or(usage)?;
    check_name(name)?;
    let root = PathBuf::from(name);
    if std::fs::read_dir(&root).is_ok_and(|mut d| d.next().is_some()) || root.is_file() {
        return Err(format!("{name} already exists"));
    }
    let (mote, mote_pg) = dependencies(checkout.map(Path::new))?;

    for (path, text) in FILES {
        let text = text
            .replace("{{name}}", name)
            .replace("{{db}}", &name.replace('-', "_"))
            .replace("{{mote}}", &mote)
            .replace("{{mote_pg}}", &mote_pg);
        project::write(&root.join(path), text)?;
    }
    ui::placeholder(&root)?;

    if build_ui && project::found("bun") {
        ui::build(&root)?;
    } else {
        println!("The UI is a placeholder until `mote ui` has run (it needs bun).");
    }
    println!("\nCreated {name}. Next:\n  cd {name}\n  make db    # a local PostgreSQL, unless you have one\n  mote t\n  mote dev");
    Ok(())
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
        assert!(FILES.iter().any(|f| f.0 == "src/db.rs" && f.1.contains("pub mod items")));
    }

    #[test]
    fn checks_names_and_checkouts() {
        assert!(check_name("my-app_2").is_ok());
        for bad in ["", "2a", "A", "a b", "../x", "test", "mote"] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
        assert!(dependencies(Some(Path::new("/nonexistent"))).is_err());
        assert!(dependencies(None).unwrap().0.contains("tag = \"v"));
    }
}
