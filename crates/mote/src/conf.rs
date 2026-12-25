//! Typed settings from prefixed environment variables, read once at startup.
//!
//! ```ignore
//! let cfg = conf::load("APP_", |env| Settings {
//!     database: env.secret("DATABASE_URL"),
//!     listen: env.text_or("LISTEN", "127.0.0.1:8080"),
//!     db_max: env.parse_or("DB_MAX", 2),
//! })?;
//! ```
//!
//! A missing or malformed value does not stop the reading: the field gets a placeholder, and
//! [`load`] returns one [`Error`] naming every problem instead of the settings.
//! Text values are leaked, so they are `&'static str` and cost nothing to use afterwards.
use std::{ffi::OsString, fmt, str::FromStr};

/// A value that never prints. Errors about it never quote it.
#[derive(Clone, Copy, Default)]
pub struct Secret(&'static str);
impl Secret {
    pub fn expose(self) -> &'static str { self.0 }
}
impl fmt::Debug for Secret { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("Secret(***)") } }
impl fmt::Display for Secret { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("***") } }

/// Every problem found, one per line. Values are never included.
pub struct Error(Vec<String>);
impl Error { pub fn problems(&self) -> &[String] { &self.0 } }
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("configuration:")?;
        self.0.iter().try_for_each(|p| write!(f, "\n  {p}"))
    }
}
impl fmt::Debug for Error { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { fmt::Display::fmt(self, f) } }
impl std::error::Error for Error {}

/// The variables under one prefix. Names are given without it. An empty value counts as unset.
pub struct Env<'a> { prefix: &'a str, get: &'a dyn Fn(&str) -> Option<OsString>, problems: Vec<String> }

/// Reads settings from the environment: `load("APP_", |e| e.text("LISTEN"))` reads `APP_LISTEN`, and `load("", ..)`
/// reads names as they are. Every missing or unreadable setting is listed in one error.
pub fn load<T>(prefix: &str, f: impl FnOnce(&mut Env) -> T) -> Result<T, Error> { load_from(prefix, &|k| std::env::var_os(k), f) }

/// [`load`] from any source, for tests.
pub fn load_from<T>(prefix: &str, get: &dyn Fn(&str) -> Option<OsString>, f: impl FnOnce(&mut Env) -> T) -> Result<T, Error> {
    let mut env = Env { prefix, get, problems: Vec::new() };
    let settings = f(&mut env);
    if env.problems.is_empty() { Ok(settings) } else { Err(Error(env.problems)) }
}

impl Env<'_> {
    /// Records a problem the types cannot express, such as two settings that disagree.
    pub fn fail(&mut self, name: &str, why: &str) { self.problems.push(format!("{}{name} {why}", self.prefix)) }
    fn raw(&mut self, name: &str) -> Option<String> {
        let v = (self.get)(&format!("{}{name}", self.prefix)).filter(|v| !v.is_empty())?;
        v.into_string().map_err(|_| self.fail(name, "is not valid UTF-8")).ok()
    }
    fn required(&mut self, name: &str) -> Option<String> {
        let before = self.problems.len();
        let v = self.raw(name);
        if v.is_none() && self.problems.len() == before { self.fail(name, "is required") }
        v
    }
    fn read<T: FromStr>(&mut self, name: &str, v: &str) -> Option<T> {
        v.parse().map_err(|_| self.fail(name, &format!("is not a valid {}", std::any::type_name::<T>()))).ok()
    }

    pub fn opt(&mut self, name: &str) -> Option<&'static str> { self.raw(name).map(leak) }
    /// A setting that must be there.
    pub fn text(&mut self, name: &str) -> &'static str { self.required(name).map_or("", leak) }
    pub fn text_or(&mut self, name: &str, default: &'static str) -> &'static str { self.opt(name).unwrap_or(default) }
    /// [`Env::text`] as a value that does not print itself.
    pub fn secret(&mut self, name: &str) -> Secret { Secret(self.text(name)) }
    pub fn secret_opt(&mut self, name: &str) -> Option<Secret> { self.opt(name).map(Secret) }
    /// A required number, bool or other [`FromStr`] value.
    pub fn parse<T: FromStr + Default>(&mut self, name: &str) -> T { self.required(name).and_then(|v| self.read(name, &v)).unwrap_or_default() }
    /// The default when unset; a problem when set to something unreadable.
    pub fn parse_or<T: FromStr>(&mut self, name: &str, default: T) -> T { self.raw(name).and_then(|v| self.read(name, &v)).unwrap_or(default) }
}
fn leak(s: String) -> &'static str { Box::leak(s.into_boxed_str()) }

#[cfg(test)]
mod tests {
    use super::*;
    fn source(k: &str) -> Option<OsString> {
        Some(match k { "T_URL" => "postgres://u:hunter2@h/d", "T_N" => "7", "T_BAD" => "hunter2", "T_EMPTY" => "", _ => return None }.into())
    }
    #[test]
    fn reads_values_and_defaults() {
        let c = load_from("T_", &source, |e| (e.secret("URL"), e.parse::<u16>("N"), e.parse_or("M", 3usize), e.text_or("EMPTY", "d"), e.opt("NONE"))).unwrap();
        assert_eq!((c.0.expose(), c.1, c.2, c.3, c.4), ("postgres://u:hunter2@h/d", 7, 3, "d", None));
        assert_eq!(format!("{:?} {}", c.0, c.0), "Secret(***) ***");
    }
    #[test]
    fn lists_every_problem_without_values() {
        let e = load_from("T_", &source, |e| (e.text("MISSING"), e.parse::<u16>("BAD"), e.parse_or("URL", 1u8), e.secret("EMPTY"))).err().unwrap();
        assert_eq!(e.problems(), ["T_MISSING is required", "T_BAD is not a valid u16", "T_URL is not a valid u8", "T_EMPTY is required"]);
        assert!(!format!("{e} {e:?}").contains("hunter2"));
    }
}
