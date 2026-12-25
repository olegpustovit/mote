use super::*;

const LIB: &str = r####"//! A crate to read.
mod hidden;
pub mod open;
#[cfg(feature = "extra")]
pub mod gated;
pub use hidden::{Shown, make};

/* A brace in a comment: { */
/// A thing.
#[derive(Debug, Clone)]
pub struct Thing {
    /// Its size.
    pub size: usize,
    secret: u8,
}
impl Thing {
    /// Makes one. }
    pub fn new(size: usize) -> Self {
        let _: (&'static str, &str, char) = ("} pub fn in_a_string() {", r#"}"#, '}');
        Self { size, secret: b'{' }
    }
    fn private(&self) {}
    pub(crate) fn crate_only(&self) {}
}
pub(crate) fn inside() {}
thread_local!(static NOT_AN_ITEM: u8 = const { 0 });
#[cfg(test)]
mod tests {
    pub fn in_a_test() {}
}
#[doc(hidden)]
pub fn unlisted() {}
pub const LIMIT: usize = 4 * 1024;
pub struct Pair(pub u8, u16);
pub enum Sort {
    /// The first.
    One,
    Two { n: u8 },
}
pub trait Wire: Sized {
    /// Sends.
    fn send(&mut self, b: &[u8]) -> Result<(), Box<dyn Fn() -> u8>> {
        Ok(())
    }
    fn size(&self) -> usize;
}
pub async fn serve<H: AsyncFn(&Thing) -> u8>(
    h: &'static H,
) -> std::io::Result<()>
where
    H: 'static,
{
    Ok(())
}
"####;

const HIDDEN: &str = r#"
pub struct Shown;
impl std::ops::Deref for Shown {
    type Target = super::Thing;
    fn deref(&self) -> &super::Thing { todo!() }
}
impl Drop for Shown {
    fn drop(&mut self) {}
}
pub fn make() -> Shown { Shown }
pub fn not_used() {}
"#;

const EXPECTED: &str = r#"# my-crate

## my_crate
//! A crate to read.

pub struct Shown;
impl std::ops::Deref for Shown {
    type Target = super::Thing;
}

pub fn make() -> Shown;

/// A thing.
#[derive(Clone)]
pub struct Thing {
    /// Its size.
    pub size: usize,
    ..
}
impl Thing {
    /// Makes one. }
    pub fn new(size: usize) -> Self;
}

pub const LIMIT: usize = 4 * 1024;

pub struct Pair(pub u8, _);

pub enum Sort {
    /// The first.
    One,
    Two { n: u8 },
}

pub trait Wire: Sized {
    /// Sends.
    fn send(&mut self, b: &[u8]) -> Result<(), Box<dyn Fn() -> u8>>;
    fn size(&self) -> usize;
}

pub async fn serve<H: AsyncFn(&Thing) -> u8>(h: &'static H) -> std::io::Result<()> where H: 'static;

## my_crate::open
//! An open module.

pub fn hello();

## my_crate::gated  (feature "extra")

pub fn extra();

"#;

#[test]
fn keeps_what_an_app_can_use_and_only_that() {
    let files = [("lib.rs", LIB), ("hidden.rs", HIDDEN), ("open.rs", "//! An open module.\npub fn hello() {}"), ("gated.rs", "pub fn extra() {}")];
    assert_eq!(render("my-crate", &files), EXPECTED);
}

/// The names declared `pub fn` in a source, up to its tests. Cruder than the reader on purpose.
fn declared(source: &str) -> impl Iterator<Item = &str> {
    let code = source.split("#[cfg(test)]").next().unwrap_or("");
    code.lines().filter_map(|line| {
        let line = line.trim_start().strip_prefix("pub ")?;
        let line = line.strip_prefix("const ").unwrap_or(line);
        let line = line.strip_prefix("async ").unwrap_or(line);
        let line = line.strip_prefix("unsafe ").unwrap_or(line);
        let name = line.strip_prefix("fn ")?;
        name.split(|c: char| !c.is_alphanumeric() && c != '_').next()
    })
}

#[test]
fn misses_no_public_function_of_the_engine() {
    // Public inside a module or type that is private or hidden, so not for apps.
    const PRIVATE: [&str; 4] = ["mote/head.rs", "mote-mcp/args.rs", "mote-mcp/json.rs", "mote-auth/encode.rs"];
    const HIDDEN: [&str; 4] = ["mote/hash.rs: hash", "mote/http.rs: send_by", "mote/http.rs: duplicate", "mote/http.rs: descriptors"];
    let mut missing = Vec::new();
    for krate in CRATES {
        let api = text(krate);
        assert!(api.contains("fn "), "{krate}: {api}");
        assert!(!api.contains("pub(crate)"), "{krate} shows what is not public");
        for (_, path, source) in SOURCES.iter().filter(|s| s.0 == krate) {
            let file = format!("{krate}/{path}");
            for name in declared(source).filter(|_| !PRIVATE.contains(&file.as_str())) {
                let listed = api.contains(&format!("fn {name}(")) || api.contains(&format!("fn {name}<"));
                if !listed && !HIDDEN.contains(&format!("{file}: {name}").as_str()) {
                    missing.push(format!("{file}: {name}"));
                }
            }
        }
    }
    assert!(missing.is_empty(), "not in `mote docs api`: {missing:#?}");
}
