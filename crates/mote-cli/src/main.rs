//! `mote`: create, generate, test, build and check mote apps.
mod api;
mod build;
mod check;
mod dev;
mod docs;
mod json;
mod new;
mod page;
mod pg;
mod project;
mod sql;
mod test;
mod ui;

use std::{io::{self, Write}, process::ExitCode};

const HELP: &str = "usage: mote <command>

  new <name> [--path <mote checkout>] [--no-ui] [--resource <slug|none>]
                        write a new app that builds, runs and passes its tests
  dev [vite options]    rebuild and restart on Rust, SQL, migration and plain HTML changes; Vite for React
  sql [--check]         generate src/db.rs from src/sql/*.sql and migrations/
                        (--check --previous <commit>: test rollback marks against it)
  t [cargo args] [filter]
                        run tests, killing any case over 2 s
  ui                    build ui/ with bun and embed it compressed (assets/, src/ui.rs)
  ui test [filter]      run matching page suites in ui/test/
  ui save               print the optional browser save queue module
  build [--target aarch64|x86_64] [--shipping] [--local|--podman] [-- cargo args]
                        one static binary in dist/ using the app's Cargo release profile
  check                 format, clippy, sql --check, tests, budgets
                        (--previous <commit>: the deployed one, for sql --check)
  docs [page [section|all]]   list the pages, print a short guide, or expand it
  docs api [crate]      every public signature of the engine's crates, with its doc comment
";

/// A command either succeeds or explains itself; the exit code is 1.
type Result<T = ()> = std::result::Result<T, String>;

fn main() -> ExitCode {
    if let Some(code) = dev::link::wrap() {
        return code;
    }
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut command = if args.is_empty() { String::new() } else { args.remove(0) };
    // `mote build --help` asks about build, it is not an argument of it.
    if matches!(args.first().map(String::as_str), Some("-h" | "--help")) {
        command = "help".into();
    }
    let done = match command.as_str() {
        "new" => new::run(&args),
        "dev" => dev::run(&args),
        "sql" => sql::run(&args),
        // `t` reports its own result: its exit code tells a failure from a timeout.
        "t" => return ExitCode::from(test::run(&args)),
        "ui" if args.first().is_some_and(|s| s == "test") => page::run(&args[1..]),
        "ui" if args == ["save"] => {
            print!("{}", include_str!("../page/save.mjs"));
            Ok(())
        }
        "ui" => no_args(&args).and_then(|()| ui::run()),
        "build" => build::run(&args),
        "docs" => docs::run(&args),
        "check" => check::run(&args),
        "help" | "-h" | "--help" => write_stdout(|out| out.write_all(HELP.as_bytes())),
        "-V" | "--version" => {
            println!("mote {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => {
            eprint!("{HELP}");
            return ExitCode::from(2);
        }
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("mote {command}: {why}");
            ExitCode::FAILURE
        }
    }
}

fn no_args(args: &[String]) -> Result {
    args.first().map_or(Ok(()), |a| Err(format!("unexpected argument {a}")))
}

/// A pipe reader such as head may leave before the command finishes writing.
fn write_stdout(write: impl FnOnce(&mut io::StdoutLock<'_>) -> io::Result<()>) -> Result {
    let mut out = io::stdout().lock();
    match write(&mut out).and_then(|()| out.flush()) {
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        result => result.map_err(|e| e.to_string()),
    }
}
