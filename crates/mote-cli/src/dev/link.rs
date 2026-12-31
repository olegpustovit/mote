//! Pick a linker for local app links and test harnesses without changing Cargo fingerprints.
use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
};

const APP: &str = "_MOTE_DEV_CRATE";
const COMPILER: &str = "_MOTE_DEV_RUSTC";
const LLD: &str = "_MOTE_DEV_LLD";
const TEST: &str = "_MOTE_DEV_TEST";

pub(crate) struct Linker {
    compiler: OsString,
    bundled: Option<PathBuf>,
}

impl Linker {
    pub(crate) fn find(root: &Path) -> Option<Self> {
        if ["RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER", "CARGO_BUILD_RUSTC_WRAPPER", "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER"]
            .into_iter()
            .any(|key| env::var_os(key).is_some())
            || cargo_configs(root).any(|text| configured_compiler(&text))
        {
            return None;
        }
        let rustc = env::var_os("RUSTC").or_else(|| env::var_os("CARGO_BUILD_RUSTC")).unwrap_or_else(|| "rustc".into());
        let compiler = Path::new(&rustc).file_name()?.to_owned();
        let info = Command::new(rustc).arg("--print=target-libdir").current_dir(root).output().ok()?;
        if !info.status.success() {
            return None;
        }
        let target = Path::new(std::str::from_utf8(&info.stdout).ok()?.trim()).parent()?;
        let host = target.file_name()?.to_str()?;
        let musl = matches!(host, "x86_64-unknown-linux-musl" | "aarch64-unknown-linux-musl");
        if !musl && !matches!(host, "x86_64-unknown-linux-gnu" | "aarch64-unknown-linux-gnu") {
            return None;
        }
        let linker_env = format!("CARGO_TARGET_{}_LINKER", host.to_ascii_uppercase().replace('-', "_"));
        if env::var_os(linker_env).is_some() || cargo_configs(root).any(|text| target_linker(&text, host)) {
            return None;
        }
        let bundled = target.join("bin/rust-lld");
        if musl && bundled.is_file() {
            Some(Self { compiler, bundled: Some(bundled) })
        } else if Command::new("ld.lld").arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success()) {
            Some(Self { compiler, bundled: None })
        } else {
            None
        }
    }

    pub(crate) fn configure(&self, command: &mut Command, mote: &Path, app: &str, tests: bool) {
        command
            .env("RUSTC_WRAPPER", mote)
            .env(APP, app.replace('-', "_")).env(TEST, if tests { "1" } else { "0" })
            .env(COMPILER, &self.compiler)
            .env(LLD, self.bundled.as_deref().map_or_else(|| OsStr::new(""), Path::as_os_str));
    }
}

fn cargo_configs(root: &Path) -> impl Iterator<Item = String> {
    let home = env::var_os("CARGO_HOME").map(PathBuf::from).or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".cargo")));
    root.ancestors()
        .map(|p| p.join(".cargo"))
        .chain(home)
        .flat_map(|dir| ["config", "config.toml"].into_iter().filter_map(move |name| fs::read_to_string(dir.join(name)).ok()))
}

fn configured_compiler(text: &str) -> bool {
    // Leave custom compiler and wrapper settings alone. Decline to install the wrapper when
    // configuration includes another file, since it may also select a compiler or wrapper.
    text.lines().map(str::trim_start).any(|line| !line.starts_with('#') && (line.contains("rustc") || line.contains("include")))
}

fn target_linker(text: &str, host: &str) -> bool {
    fn matching(selector: &str, host: &str) -> bool {
        // A cfg expression may apply to this host. Let Cargo act on it without a wrapper.
        let selector = selector.trim().trim_matches(['\'', '"']);
        selector == host || selector.starts_with("cfg(")
    }

    // Avoid even spawning a wrapper when the active target has an ordinary linker setting.
    // Rustc's arguments still guard the final link against settings expressed in other forms.
    let mut target = false;
    for line in text.lines().map(str::trim) {
        if let Some(header) = line.strip_prefix('[') {
            target = header.split_once(']').and_then(|(key, _)| key.trim().strip_prefix("target.")).is_some_and(|key| matching(key, host));
        } else if let Some((key, _)) = line.split_once('=') {
            let key = key.trim();
            if target && key.trim_matches(['\'', '"']) == "linker" {
                return true;
            }
            if key.strip_prefix("target.").and_then(|key| key.strip_suffix(".linker")).is_some_and(|key| matching(key, host)) {
                return true;
            }
        }
    }
    false
}

fn value<'a>(args: &'a [OsString], flag: &str) -> Option<&'a OsStr> {
    args.windows(2).find(|pair| pair[0] == flag).map(|pair| pair[1].as_os_str())
}

fn app_link(args: &[OsString], app: &OsStr, tests: bool) -> bool {
    let app = value(args, "--crate-name") == Some(app) && value(args, "--crate-type") == Some(OsStr::new("bin"));
    let harness = tests && args.iter().any(|arg| arg == "--test");
    if (!app && !harness) || args.iter().any(|arg| arg == "--target" || arg.as_encoded_bytes().starts_with(b"--target="))
        || !args.iter().any(|a| a.as_encoded_bytes().strip_prefix(b"--emit=").is_some_and(|kinds| kinds.split(|&b| b == b',').any(|k| k == b"link")))
    {
        return false;
    }
    let mut args = args.iter().map(|a| a.as_encoded_bytes());
    while let Some(arg) = args.next() {
        let flag = if matches!(arg, b"-C" | b"--codegen") { args.next() } else { arg.strip_prefix(b"-C").or_else(|| arg.strip_prefix(b"--codegen=")) };
        if let Some(flag) = flag.and_then(|flag| flag.split(|&b| b == b'=').next())
            && (flag.starts_with(b"linker") || matches!(flag, b"link-self-contained" | b"link-arg" | b"link-args"))
        {
            return false;
        }
    }
    true
}

// Cargo calls RUSTC_WRAPPER as wrapper, rustc, flags. Use args_os for paths that aren't UTF-8.
pub(crate) fn wrap() -> Option<ExitCode> {
    let app = env::var_os(APP)?;
    let expected = env::var_os(COMPILER)?;
    let lld = env::var_os(LLD)?;
    let tests = env::var_os(TEST).is_some_and(|v| v == "1");
    let mut args = env::args_os().skip(1);
    let rustc = args.next()?;
    if Path::new(&rustc).file_name()? != expected {
        return None;
    }
    let args: Vec<_> = args.collect();
    let mut command = Command::new(rustc);
    command.args(&args).env_remove(APP).env_remove(COMPILER).env_remove(LLD).env_remove(TEST).env_remove("RUSTC_WRAPPER");
    if env::var_os("CARGO_PRIMARY_PACKAGE").is_some() && app_link(&args, &app, tests) {
        let mut fast = Command::new(command.get_program());
        fast.args(command.get_args()).env_remove(APP).env_remove(COMPILER).env_remove(LLD).env_remove(TEST).env_remove("RUSTC_WRAPPER");
        if lld.is_empty() {
            fast.args(["-C", "link-arg=-fuse-ld=lld"]);
        } else {
            fast.args(["-C", "linker-flavor=ld.lld", "-C", "link-arg=--threads=1", "-C"]);
            let mut linker = OsString::from("linker=");
            linker.push(lld);
            fast.arg(linker);
        }
        // Missing or incompatible linkers must be silent. Retry with stock flags if linking fails.
        if let Ok(output) = fast.output() {
            let link_error = |needle: &[u8]| output.stderr.windows(needle.len()).any(|part| part == needle);
            if output.status.success() || (!link_error(b"linking with ") && !link_error(b"linker ")) {
                let _ = io::stdout().write_all(&output.stdout);
                let _ = io::stderr().write_all(&output.stderr);
                return Some(ExitCode::from(output.status.code().unwrap_or(1) as u8));
            }
        }
    }
    eprintln!("{}", command.exec());
    Some(ExitCode::FAILURE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_target_link_uses_plain_cargo() {
        let host = "x86_64-unknown-linux-gnu";
        assert!(target_linker("[target.x86_64-unknown-linux-gnu]\nlinker = 'cc'", host));
        assert!(target_linker("target.'x86_64-unknown-linux-gnu'.linker = 'cc'", host));
        assert!(target_linker("[target.'cfg(unix)']\nlinker = 'cc'", host));
        assert!(!target_linker("[target.aarch64-unknown-linux-musl]\nlinker = 'cc'", host));
        assert!(!target_linker("[target.x86_64-unknown-linux-gnu]\n# linker = 'cc'", host));
    }

    #[test]
    fn recognizes_a_test_harness_without_crate_type_bin() {
        let args: Vec<OsString> = ["--crate-name", "integration", "--emit=dep-info,link", "--test"].into_iter().map(Into::into).collect();
        assert!(app_link(&args, OsStr::new("an_app"), true));
        assert!(!app_link(&args, OsStr::new("an_app"), false));
    }

    #[test]
    fn wraps_only_the_app_link_and_respects_cargo_linker_flags() {
        let base: Vec<OsString> = ["--crate-name", "an_app", "--crate-type", "bin", "--emit=dep-info,link"].into_iter().map(Into::into).collect();
        assert!(app_link(&base, OsStr::new("an_app"), false));
        assert!(!app_link(&base, OsStr::new("another_app"), false));
        for extra in [
            &["-C", "linker=cc"][..],
            &["-Clinker=cc"],
            &["--codegen=linker-flavor=gcc"],
            &["-C", "link-arg=-fuse-ld=bfd"],
            &["--target", "aarch64-unknown-linux-musl"],
        ] {
            let mut args = base.clone();
            args.extend(extra.iter().map(|arg| OsString::from(*arg)));
            assert!(!app_link(&args, OsStr::new("an_app"), false));
        }
        let mut check = base;
        *check.last_mut().unwrap() = "--emit=dep-info,metadata".into();
        assert!(!app_link(&check, OsStr::new("an_app"), false));
    }
}
