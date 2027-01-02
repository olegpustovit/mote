//! `mote build`: one static release binary for the server, in `dist/`.
//!
//! With the musl target installed, and a C compiler for it if the app has C code (`ring`, for TLS), it
//! is plain cargo. Otherwise the same cargo command runs in a podman container that has both musl
//! targets and a C cross compiler, with the host's downloaded crates mounted, so private git
//! dependencies work and the container needs no network.
use crate::{Result, json, project};
use std::{
    collections::BTreeSet,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const IMAGE: &str = "FROM docker.io/library/rust:1-alpine
RUN apk add -q --no-cache musl-dev clang llvm \\
 && rustup -q target add x86_64-unknown-linux-musl aarch64-unknown-linux-musl \\
 && for a in x86_64 aarch64; do mkdir -p /sysroot/$a && apk add -q --no-cache --root /sysroot/$a --arch $a --initdb --no-scripts --keys-dir /usr/share/apk/keys/$a $(sed 's/^/-X /' /etc/apk/repositories) musl-dev linux-headers || exit 1; done
";

const STATIC: &str = "-C relocation-model=static -C target-feature=+crt-static";

/// A load address that only this build knows. A program that the kernel can load anywhere has to patch its tables of
/// pointers at every start, and those pages are then private memory. At an address fixed here they stay clean.
/// It stays the same while the target directory exists, because other flags would compile everything again.
fn base(target_dir: &Path, arch: &str) -> Result<u64> {
    let file = target_dir.join(format!("base-{arch}"));
    if let Some(base) = std::fs::read_to_string(&file).ok().and_then(|t| t.trim().parse().ok()).filter(|b| allowed(*b, arch)) {
        return Ok(base);
    }
    let mut random = [0; 8];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut random)).map_err(|e| format!("/dev/urandom: {e}"))?;
    let (pages, size) = pages(arch);
    let base = (pages.start + u64::from_le_bytes(random) % (pages.end - pages.start)) * size;
    std::fs::create_dir_all(target_dir).and_then(|()| std::fs::write(&file, base.to_string())).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(base)
}
/// Static code for x86-64 reaches the first 2 GB, for AArch64 4 GB. A quarter of a GB is left for the program.
/// Some AArch64 kernels have pages of 64 KB.
fn pages(arch: &str) -> (std::ops::Range<u64>, u64) {
    let (end, size) = if arch == "x86_64" { (0x7000_0000, 4 << 10) } else { (0xf000_0000, 64 << 10) };
    (0x1000_0000 / size..end / size, size)
}
fn allowed(base: u64, arch: &str) -> bool {
    let (pages, size) = pages(arch);
    base.is_multiple_of(size) && pages.contains(&(base / size))
}

/// Runs cargo with the image's own Rust. A rust-toolchain file in the app would make rustup download
/// that version, and the container has no network. Asked in /, where no such file is.
const CARGO: &str = r#"RUSTUP_TOOLCHAIN=$(cd / && rustup show active-toolchain) || exit
export RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN%% *}"
exec cargo "$@""#;

/// Which toolchain the command line asks for.
#[derive(Clone, Copy)]
pub enum Toolchain {
    /// The local one if it can do it, else the container.
    Either,
    Local,
    Container,
}

pub fn run(args: &[String]) -> Result {
    let (mut arch, mut extra, mut toolchain, mut profile) = (None, &[][..], Toolchain::Either, Profile::Release);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--target" => {
                arch = Some(args.get(i + 1).ok_or("--target needs aarch64 or x86_64")?.clone());
                i += 1;
            }
            "--local" => toolchain = Toolchain::Local,
            "--podman" => toolchain = Toolchain::Container,
            "--shipping" => profile = Profile::Shipping,
            "--" => {
                extra = &args[i + 1..];
                break;
            }
            other => return Err(format!("unexpected argument {other}; cargo arguments go after --")),
        }
        i += 1;
    }
    let project = project::Project::find()?;
    let arch = arch.unwrap_or_else(|| project.get("target").unwrap_or(std::env::consts::ARCH).to_owned());
    let binary = build(&project, &arch, toolchain, profile, extra)?;
    let size = std::fs::metadata(&binary).map_err(|e| e.to_string())?.len();
    println!("{} ({} KB, static {arch})", binary.display(), size.div_ceil(1024));
    Ok(())
}

#[derive(Clone, Copy)]
pub enum Profile {
    Release,
    Shipping,
}

pub fn build(project: &project::Project, arch: &str, toolchain: Toolchain, profile: Profile, extra: &[String]) -> Result<PathBuf> {
    let machine = match arch {
        "x86_64" => 62,
        "aarch64" => 183,
        _ => return Err(format!("unknown target {arch}: use aarch64 or x86_64")),
    };
    let triple = format!("{arch}-unknown-linux-musl");
    let target_dir = project.target_dir().join("mote-musl");
    let upper = triple.to_uppercase().replace('-', "_");
    // rustc ships lld, which links musl for either architecture and takes a load address.
    let linker = format!("CARGO_TARGET_{upper}_LINKER");
    let flags_with_base = || base(&target_dir, arch).map(|base| format!("{STATIC} -C link-self-contained=yes -C link-arg=--image-base={base}"));
    let (profile, flags): (_, &[_]) = match profile {
        Profile::Release => ("release", &["--release"]),
        Profile::Shipping => ("shipping", &["--profile", "shipping"]),
    };
    let arguments: Vec<String> = ["build"].into_iter().chain(flags.iter().copied())
        .chain(["--target", &triple]).chain(extra.iter().map(String::as_str)).map(String::from).collect();

    // The C compiler's settings for a local build, or None to build in the container.
    let local = match toolchain {
        Toolchain::Container => None,
        Toolchain::Local if !installed(&triple) => return Err(format!("--local needs the Rust target: rustup target add {triple}{}", this_machine(arch))),
        Toolchain::Local => Some(c_compiler(project, arch, &triple, extra)?),
        Toolchain::Either if !installed(&triple) => None,
        Toolchain::Either => match c_compiler(project, arch, &triple, extra) {
            Ok(settings) => Some(settings),
            Err(why) if project::found("podman") => {
                eprintln!("mote build: {why}; building with podman instead");
                None
            }
            Err(why) => return Err(format!("{why}, or install podman")),
        },
    };
    if let Some(settings) = local {
        let mut cargo = project.cargo();
        cargo.args(&arguments).env("CARGO_TARGET_DIR", &target_dir).envs(settings);
        let chosen = std::env::var_os(&linker).is_some();
        if !chosen && (arch != std::env::consts::ARCH || has_lld()) {
            cargo.env(linker, "rust-lld").env("RUSTFLAGS", flags_with_base()?);
        } else {
            eprintln!("mote build: not linking with rust-lld, so the program loads at the linker's usual address, which anyone can look up");
            cargo.env("RUSTFLAGS", STATIC);
        }
        project::exec(&mut cargo)?;
    } else {
        in_container(project, &triple, &arguments, &target_dir, linker, flags_with_base()?)?;
    }

    let name = project.name()?;
    let built = target_dir.join(&triple).join(profile).join(name);
    let bytes = std::fs::read(&built).map_err(|e| format!("{}: {e}", built.display()))?;
    check_static(&bytes, machine).map_err(|why| format!("{}: {why}", built.display()))?;
    let out = project.root.join("dist").join(format!("{name}-{arch}"));
    std::fs::create_dir_all(project.root.join("dist")).map_err(|e| e.to_string())?;
    // Renamed into place: a binary that is running cannot be written over.
    let new = out.with_extension("new");
    std::fs::copy(&built, &new).and_then(|_| std::fs::rename(&new, &out)).map_err(|e| format!("{}: {e}", out.display()))?;
    Ok(out)
}

/// What a local build needs in the environment to compile the app's C code, which in mote means `ring`,
/// for TLS. Nothing when there is none, or when the user has named a compiler.
fn c_compiler(project: &project::Project, arch: &str, triple: &str, extra: &[String]) -> Result<Vec<(String, String)>> {
    let under = triple.replace('-', "_");
    // By any of the names the `cc` crate reads.
    let named = [format!("CC_{under}"), format!("CC_{triple}"), "TARGET_CC".into(), "CC".into()];
    if named.iter().any(|name| std::env::var_os(name).is_some()) || !compiles_c(project, triple, extra)? {
        return Ok(Vec::new());
    }
    // A musl cross compiler has the right headers for either architecture.
    for prefix in [format!("{arch}-linux-musl"), format!("{arch}-unknown-linux-musl")] {
        let cc = format!("{prefix}-gcc");
        if project::found(&cc) {
            return Ok(vec![(format!("CC_{under}"), cc), (format!("AR_{under}"), format!("{prefix}-ar"))]);
        }
    }
    // For this machine's architecture its own compilers will do.
    if arch == std::env::consts::ARCH {
        if project::found("musl-gcc") {
            let mut settings = vec![(format!("CC_{under}"), "musl-gcc".into())];
            let ar = format!("AR_{under}");
            if [&*ar, &format!("AR_{triple}"), "TARGET_AR", "HOST_AR", "AR"].iter().all(|key| std::env::var_os(key).is_none()) {
                settings.push((ar, musl_archiver(arch, project::found)));
            }
            return Ok(settings);
        }
        if let Some(cc) = ["clang", "gcc"].into_iter().find(|cc| project::found(cc)) {
            // They read glibc's headers, which must not swap in functions that musl lacks.
            let flags = std::env::var(format!("CFLAGS_{under}")).unwrap_or_default();
            return Ok(vec![(format!("CC_{under}"), cc.into()), (format!("CFLAGS_{under}"), format!("{flags} -U_FORTIFY_SOURCE"))]);
        }
    }
    let wanted = if arch == std::env::consts::ARCH { "clang, gcc or musl-gcc".to_owned() } else { format!("a musl cross compiler ({arch}-linux-musl-gcc)") };
    Err(format!("the app compiles C code (ring, for TLS): install {wanted}, or set CC_{under}"))
}

fn musl_archiver(arch: &str, found: impl FnOnce(&str) -> bool) -> String {
    let prefixed = format!("{arch}-linux-musl-ar");
    if found(&prefixed) { prefixed } else { "ar".into() }
}

/// Whether any build script in what the binary depends on uses the `cc` crate.
fn compiles_c(project: &project::Project, triple: &str, extra: &[String]) -> Result<bool> {
    let mut command = project.cargo();
    command.args(["tree", "--target", triple, "--edges", "normal,build", "--prefix", "none"]);
    command.args(feature_arguments(extra));
    Ok(project::output(&mut command)?.lines().any(|line| line.starts_with("cc v")))
}

/// The arguments among `cargo build`'s that change what is depended on.
fn feature_arguments(extra: &[String]) -> Vec<&String> {
    let mut found = Vec::new();
    let mut extra = extra.iter();
    while let Some(argument) = extra.next() {
        if matches!(argument.as_str(), "--features" | "-F") {
            found.push(argument);
            found.extend(extra.next());
        } else if argument.starts_with("--features=") || matches!(argument.as_str(), "--all-features" | "--no-default-features") {
            found.push(argument);
        }
    }
    found
}

/// The way out for someone who did not mean to cross-compile: mote.toml may name the server's architecture.
fn this_machine(arch: &str) -> String {
    let here = std::env::consts::ARCH;
    if arch == here { String::new() } else { format!("; to build for this machine instead: --target {here}") }
}

fn rustlib() -> Option<PathBuf> {
    let sysroot = Command::new("rustc").args(["--print", "sysroot"]).output().ok()?;
    Some(Path::new(String::from_utf8_lossy(&sysroot.stdout).trim()).join("lib/rustlib"))
}
fn installed(triple: &str) -> bool {
    rustlib().is_some_and(|dir| dir.join(triple).join("lib").is_dir())
}
/// Rust from a Linux distribution often comes without it. It lies under the host's own target.
fn has_lld() -> bool {
    let hosts = rustlib().and_then(|dir| std::fs::read_dir(dir).ok());
    hosts.is_some_and(|mut hosts| hosts.any(|host| host.is_ok_and(|host| host.path().join("bin/rust-lld").is_file())))
}

/// A 64-bit ELF for the right machine that asks for no dynamic loader.
fn check_static(elf: &[u8], machine: u16) -> Result {
    let number = |at: usize, n: usize| elf.get(at..at + n).map(|b| b.iter().rev().fold(0u64, |v, &x| v << 8 | u64::from(x)));
    let bad = || "not a 64-bit ELF file".to_owned();
    if !elf.starts_with(b"\x7fELF\x02\x01") {
        return Err(bad());
    }
    if number(18, 2) != Some(machine.into()) {
        return Err("built for another architecture".into());
    }
    let (offset, size, count) = (number(32, 8).ok_or_else(bad)?, number(54, 2).ok_or_else(bad)?, number(56, 2).ok_or_else(bad)?);
    for i in 0..count {
        let at = usize::try_from(offset + i * size).map_err(|_| bad())?;
        if number(at, 4).ok_or_else(bad)? == 3 {
            return Err("it needs a dynamic loader, so it is not static".into());
        }
    }
    Ok(())
}

fn in_container(project: &project::Project, triple: &str, arguments: &[String], target_dir: &Path, linker: String, flags: String) -> Result {
    if !project::found("podman") {
        let arch = triple.split('-').next().unwrap_or_default();
        return Err(format!("install the {triple} Rust target (rustup target add {triple}) or podman{}", this_machine(arch)));
    }
    let image = format!("localhost/mote-builder:{:016x}", hash(IMAGE));
    let exists = Command::new("podman").args(["image", "exists", &image]).status().is_ok_and(|s| s.success());
    if !exists {
        eprintln!("mote build: making the builder image (once, needs the network)");
        create_image(&image)?;
    }

    // The host downloads, with the user's own git access; the container only compiles.
    project::exec(project.cargo().args(["fetch", "--target", triple]))?;
    let metadata = project::output(project.cargo().args(["metadata", "--format-version", "1", "--filter-platform", triple]))?;
    let metadata = json::parse(&metadata).ok_or("cannot read cargo metadata")?;
    let mut mounts = BTreeSet::new();
    for package in metadata.get("packages").map_or(&[][..], json::Json::list) {
        // Path dependencies, such as a local mote checkout, have no source.
        if package.get("source") == Some(&json::Json::Null)
            && let Some(dir) = package.get("manifest_path").and_then(json::Json::str).and_then(|m| Path::new(m).parent())
        {
            let workspace = dir.ancestors().find(|a| project::read(&a.join("Cargo.toml")).is_ok_and(|t| t.lines().any(|l| l.trim() == "[workspace]")));
            mounts.insert(workspace.unwrap_or(dir).to_owned());
        }
    }

    let home = std::env::var_os("CARGO_HOME").map(PathBuf::from);
    let home = home.or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".cargo"))).ok_or("set HOME or CARGO_HOME")?;
    let root = project.root.display().to_string();
    let mut podman = Command::new("podman");
    // label=disable: mount without relabeling the user's files for SELinux.
    podman.args(["run", "--rm", "--pull=never", "--network=none", "--security-opt", "label=disable", "-w", &root]);
    for dir in mounts.iter().filter(|d| !d.starts_with(&project.root)) {
        podman.arg("-v").arg(format!("{0}:{0}:ro", dir.display()));
    }
    podman.arg("-v").arg(format!("{root}:{root}"));
    // With CARGO_TARGET_DIR elsewhere, the output must still land on the host.
    if !target_dir.starts_with(&project.root) {
        std::fs::create_dir_all(target_dir).map_err(|e| format!("{}: {e}", target_dir.display()))?;
        podman.arg("-v").arg(format!("{0}:{0}", target_dir.display()));
    }
    for cache in ["registry", "git"] {
        let dir = home.join(cache);
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        podman.arg("-v").arg(format!("{}:/usr/local/cargo/{cache}", dir.display()));
    }
    let under = triple.replace('-', "_");
    let mut env = vec![
        ("RUSTFLAGS".into(), flags),
        (linker, "rust-lld".into()),
        ("CARGO_TARGET_DIR".into(), target_dir.display().to_string()),
        (format!("CC_{under}"), "clang".into()),
        (format!("AR_{under}"), "llvm-ar".into()),
    ];
    let arch = triple.split('-').next().unwrap_or_default();
    if arch != std::env::consts::ARCH {
        env.push((format!("CFLAGS_{under}"), format!("--sysroot=/sysroot/{arch}")));
    }
    for (key, value) in env {
        podman.arg("-e").arg(format!("{key}={value}"));
    }
    if ["rust-toolchain.toml", "rust-toolchain"].iter().any(|name| project.root.join(name).exists()) {
        eprintln!("mote build: the container builds with its own Rust, not the version in rust-toolchain");
    }
    podman.arg(&image).args(["sh", "-c", CARGO, "cargo"]).args(arguments).arg("--offline");
    project::exec(&mut podman)
}

fn create_image(image: &str) -> Result {
    let context = std::env::temp_dir().join(format!("mote-image-{}", std::process::id()));
    std::fs::create_dir_all(&context).map_err(|e| e.to_string())?;
    let built = Command::new("podman")
        .args(["build", "-q", "-t", image, "-f", "-"])
        .arg(&context)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .and_then(|mut child| {
            child.stdin.take().map(|mut i| i.write_all(IMAGE.as_bytes())).transpose()?;
            child.wait()
        });
    let _ = std::fs::remove_dir(&context);
    match built {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("podman build failed ({status})")),
        Err(e) => Err(format!("podman build: {e}")),
    }
}

/// FNV-1a: a new image whenever its recipe changes, and names of a fixed length from longer ones.
pub fn hash(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
}

#[cfg(test)]
mod tests {
    #[test]
    fn passes_on_the_arguments_that_choose_features() {
        let extra: Vec<String> = ["--features", "tls", "--locked", "-F", "a", "--no-default-features", "--features=b", "-v"].map(String::from).into();
        assert_eq!(super::feature_arguments(&extra), ["--features", "tls", "-F", "a", "--no-default-features", "--features=b"]);
    }

    #[test]
    fn the_container_uses_its_own_rust_when_the_app_pins_another() {
        // Stand-ins: rustup names the pinned version inside the app and the image's own elsewhere.
        let stubs = r#"rustup() { if [ "$PWD" = / ]; then echo '1.2.3-host (default)'; else echo '9.9.9-pinned (file)'; fi; }
            "#;
        let script = format!("{stubs}{}", super::CARGO.replace("exec", r#"echo "$RUSTUP_TOOLCHAIN""#));
        let ran = std::process::Command::new("sh").args(["-c", &script, "cargo", "build", "a b"]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&ran.stdout), "1.2.3-host cargo build a b\n");
    }

    #[test]
    fn uses_plain_ar_for_a_system_with_musl_gcc_but_no_musl_ar() {
        assert_eq!(super::musl_archiver("x86_64", |_| false), "ar");
        assert_eq!(super::musl_archiver("aarch64", |tool| tool == "aarch64-linux-musl-ar"), "aarch64-linux-musl-ar");
    }

    #[test]
    fn the_load_address_is_random_fits_and_stays_with_the_target_directory() {
        let dir = std::env::temp_dir().join(format!("mote-base-{}", std::process::id()));
        for arch in ["x86_64", "aarch64"] {
            let first = super::base(&dir, arch).unwrap();
            assert!(super::allowed(first, arch));
            assert_eq!(super::base(&dir, arch), Ok(first));
            // A wrong file is replaced. Two draws in a row can be equal once in some ten thousand, not five.
            let new: std::collections::BTreeSet<_> = ["", "1", "4097", "18446744073709551615", "x"].map(|bad| {
                std::fs::write(dir.join(format!("base-{arch}")), bad).unwrap();
                super::base(&dir, arch).unwrap()
            }).into();
            assert!(new.len() > 1 && new.iter().all(|base| super::allowed(*base, arch)));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn accepts_only_static_binaries_for_the_machine() {
        let mut elf = vec![0u8; 64 + 56];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        (elf[18], elf[32], elf[54], elf[56], elf[64]) = (183, 64, 56, 1, 1);
        assert_eq!(super::check_static(&elf, 183), Ok(()));
        assert!(super::check_static(&elf, 62).is_err());
        elf[64] = 3;
        assert!(super::check_static(&elf, 183).is_err());
        assert!(super::check_static(b"#!/bin/sh", 62).is_err());
    }
}
