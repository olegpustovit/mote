//! The app in the current directory: its root, its `mote.toml`, and helpers for running tools.
use crate::{Result, json};
use std::{
    ffi::OsStr,
    io::Write,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub struct Project {
    pub root: PathBuf,
    entries: Vec<(String, String)>,
}

impl Project {
    /// The nearest directory at or above the current one that holds `mote.toml`.
    pub fn find() -> Result<Self> {
        let here = std::env::current_dir().map_err(|e| e.to_string())?;
        let root = here.ancestors().find(|d| d.join("mote.toml").is_file());
        let root = root.ok_or("no mote.toml here or above: run this inside an app made by `mote new`")?;
        let text = read(&root.join("mote.toml"))?;
        Ok(Self { root: root.to_owned(), entries: parse(&text)? })
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.iter().find(|e| e.0 == key).map(|e| e.1.as_str())
    }

    pub fn name(&self) -> Result<&str> {
        self.get("name").ok_or_else(|| "mote.toml has no `name`".into())
    }

    /// `APP_DATABASE_URL`, or `database` in mote.toml.
    pub fn database_url(&self) -> Result<String> {
        std::env::var("APP_DATABASE_URL")
            .ok()
            .filter(|v| !v.is_empty())
            .or_else(|| self.get("database").map(str::to_owned))
            .ok_or_else(|| "set APP_DATABASE_URL, or `database` in mote.toml".into())
    }

    pub fn budget(&self, key: &str) -> Result<Option<u64>> {
        self.get(key)
            .map(|v| v.parse().map_err(|_| format!("mote.toml: {key} must be a whole number")))
            .transpose()
    }

    pub fn check_launch(&self) -> Result<CheckLaunch<'_>> {
        let mut launch = CheckLaunch::default();
        if let Some(raw) = self.get("check_args") {
            let bad = || "mote.toml: check_args needs a list of strings".to_owned();
            let Some(json::Json::List(args)) = json::parse(raw) else { return Err(bad()) };
            for arg in args {
                let json::Json::Str(arg) = arg else { return Err(bad()) };
                if arg.contains('\0') { return Err("mote.toml: check_args cannot contain NUL".into()) }
                launch.args.push(arg);
            }
        }
        for (key, value) in &self.entries {
            if let Some(name) = key.strip_prefix("check_env.") {
                if name.is_empty() || matches!(name, "APP_LISTEN" | "PORT" | "APP_DATABASE_URL" | "DATABASE_URL") {
                    return Err(format!("mote.toml: cannot set {key}"));
                }
                launch.env.push((name, value.as_str()));
            }
        }
        Ok(launch)
    }

    pub fn cargo(&self) -> Command {
        let mut c = cargo();
        c.current_dir(&self.root);
        c
    }

    /// Where cargo puts this app's build output.
    pub fn target_dir(&self) -> PathBuf {
        std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| self.root.join("target"), |d| self.root.join(d))
    }
}

#[derive(Default)]
pub struct CheckLaunch<'a> {
    args: Vec<String>,
    env: Vec<(&'a str, &'a str)>,
}

impl CheckLaunch<'_> {
    pub fn is_empty(&self) -> bool { self.args.is_empty() && self.env.is_empty() }

    pub fn command(&self, binary: &Path, database: &str, at: SocketAddr) -> Command {
        let (listen, port) = (at.to_string(), at.port().to_string());
        let mut command = Command::new(binary);
        command.args(&self.args).envs(self.env.iter().map(|&(name, value)| {
            (name, value.replace("{port}", &port).replace("{listen}", &listen))
        }));
        app_env(&mut command, database, &listen);
        command
    }
}

/// Flat `key = value` lines, `#` comments, optional double quotes: a small subset of TOML.
fn parse(text: &str) -> Result<Vec<(String, String)>> {
    let mut entries = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let bad = || format!("mote.toml:{}: expected `key = value`", n + 1);
        let (key, value) = line.split_once('=').ok_or_else(bad)?;
        let value = value.trim();
        let value = if key.trim() == "check_args" {
            let (mut quote, mut escape) = (false, false);
            let end = value.bytes().position(|b| {
                if std::mem::take(&mut escape) { return false }
                match b {
                    b'"' => quote = !quote,
                    b'\\' if quote => escape = true,
                    b'#' if !quote => return true,
                    _ => {}
                }
                false
            });
            value[..end.unwrap_or(value.len())].trim_end()
        } else {
            match value.strip_prefix('"') {
                Some(v) => v.split_once('"').ok_or_else(bad)?.0,
                None => value.split('#').next().unwrap_or("").trim(),
            }
        };
        entries.push((key.trim().to_owned(), value.to_owned()));
    }
    Ok(entries)
}

/// Hands an app that the command runs its database and address: as `mote new` writes apps,
/// `APP_DATABASE_URL` and `APP_LISTEN`, and as many others read them, `DATABASE_URL` and `PORT`.
pub fn app_env<'a>(command: &'a mut Command, database: &str, listen: &str) -> &'a mut Command {
    command.env("APP_DATABASE_URL", database).env("DATABASE_URL", database).env("APP_LISTEN", listen);
    if let Some((_, port)) = listen.rsplit_once(':') {
        command.env("PORT", port);
    }
    command
}

pub fn cargo() -> Command {
    Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
}

/// Runs to completion with the terminal attached.
pub fn exec(command: &mut Command) -> Result {
    let name = command.get_program().to_string_lossy().into_owned();
    let status = command.status().map_err(|e| format!("cannot start {name}: {e}"))?;
    if status.success() { Ok(()) } else { Err(format!("`{}` failed ({status})", show(command))) }
}

/// Runs and returns standard output; standard error stays on the terminal.
pub fn output(command: &mut Command) -> Result<String> {
    let name = command.get_program().to_string_lossy().into_owned();
    let out = command.stderr(Stdio::inherit()).output().map_err(|e| format!("cannot start {name}: {e}"))?;
    if !out.status.success() {
        return Err(format!("`{}` failed ({})", show(command), out.status));
    }
    String::from_utf8(out.stdout).map_err(|_| format!("{name} wrote something that is not UTF-8"))
}

fn show(command: &Command) -> String {
    let parts = std::iter::once(command.get_program()).chain(command.get_args());
    parts.map(OsStr::to_string_lossy).collect::<Vec<_>>().join(" ")
}

/// Formats generated code: it is committed, so it must satisfy `cargo fmt --check`.
pub fn rustfmt(root: &Path, code: String) -> Result<String> {
    let mut child = Command::new("rustfmt")
        .args(["--edition", "2024"])
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start rustfmt: {e}"))?;
    let mut input = child.stdin.take().ok_or("no pipe to rustfmt")?;
    let writer = std::thread::spawn(move || input.write_all(code.as_bytes()));
    let out = child.wait_with_output().map_err(|e| format!("rustfmt: {e}"))?;
    let _ = writer.join();
    if !out.status.success() {
        return Err("rustfmt rejected the generated code (a bug in mote)".into());
    }
    String::from_utf8(out.stdout).map_err(|_| "rustfmt wrote something that is not UTF-8".into())
}

pub fn found(program: &str) -> bool {
    Command::new(program).arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok()
}

pub fn read(path: &Path) -> Result<String> {
    std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn write(path: &Path, content: impl AsRef<[u8]>) -> Result {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::write(path, content).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn budget_launch_preserves_argument_boundaries_and_env_values() {
        let entries = super::parse(r#"
            check_args = ["--label", "two words # and \"quotes\"", "", "--literal=$(false)"] # comment
            check_env.LOG_LABEL = "a value with # in it"
            check_env.MODE = test
            check_env.BIND = "{listen}"
            check_env.LABEL = "http://{listen}/{other}:{port}/{port} {unclosed"
        "#).unwrap();
        let project = super::Project { root: Default::default(), entries };
        let launch = project.check_launch().unwrap();
        assert!(!launch.is_empty());
        let command = launch.command(std::path::Path::new("app"), "database", "127.0.0.1:12345".parse().unwrap());
        assert_eq!(command.get_args().collect::<Vec<_>>(), ["--label", "two words # and \"quotes\"", "", "--literal=$(false)"]);
        let envs: Vec<_> = command.get_envs().map(|(k, v)| (k.to_str().unwrap(), v.unwrap().to_str().unwrap())).collect();
        assert_eq!(envs, [
            ("APP_DATABASE_URL", "database"), ("APP_LISTEN", "127.0.0.1:12345"), ("BIND", "127.0.0.1:12345"),
            ("DATABASE_URL", "database"), ("LABEL", "http://127.0.0.1:12345/{other}:12345/12345 {unclosed"),
            ("LOG_LABEL", "a value with # in it"), ("MODE", "test"), ("PORT", "12345"),
        ]);
        for bad in ["check_args = 7", "check_args = [null]", "check_env.PORT = 1"] {
            let project = super::Project { root: Default::default(), entries: super::parse(bad).unwrap() };
            assert!(project.check_launch().is_err());
        }
        let project = super::Project { root: Default::default(), entries: Vec::new() };
        assert!(project.check_launch().unwrap().is_empty());
    }

    #[test]
    fn reads_quoted_values_and_comments() {
        let got = super::parse("# c\nname = \"a#b\" # tail\nn=12 # kb\n").unwrap();
        assert_eq!(got, [("name".into(), "a#b".into()), ("n".into(), "12".into())]);
        assert!(super::parse("nonsense").is_err());
    }
}
