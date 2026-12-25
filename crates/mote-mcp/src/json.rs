//! Objects with the strictness that a protocol needs on top of mote's borrowing reader.
use mote::json::{self as j, Val};
pub use mote::json::valid;

const MEMBERS: usize = 64;

/// The members of one object. A repeated name is refused: two readers could each pick a different one.
pub struct Object<'a>(Vec<(String, Val<'a>)>);
pub fn object(json: &str) -> Option<Object<'_>> {
    let mut all: Vec<(String, Val)> = Vec::new();
    j::object(json.as_bytes(), |k, v| {
        if all.len() == MEMBERS || all.iter().any(|m| m.0 == k) { return false }
        all.push((k.to_owned(), v));
        true
    })?;
    Some(Object(all))
}
impl<'a> Object<'a> {
    pub fn get(&self, name: &str) -> Option<&Val<'a>> { self.0.iter().find(|m| m.0 == name).map(|m| &m.1) }
    pub fn members(&self) -> impl Iterator<Item = (&String, &Val<'a>)> { self.0.iter().map(|m| (&m.0, &m.1)) }
    pub fn str(&self, name: &str) -> Option<&str> { match self.get(name) { Some(Val::Str(s)) => Some(s), _ => None } }
    /// The raw text of a member that is itself an object.
    pub fn nested(&self, name: &str) -> Option<&'a str> { match self.get(name) { Some(Val::Raw(r)) if r.starts_with('{') => Some(r), _ => None } }
    /// A string or whole number, written back as JSON: what request ids and progress tokens may be.
    pub fn scalar(&self, name: &str) -> Option<String> {
        match self.get(name)? {
            Val::Str(s) => { let mut o = Vec::new(); j::str(&mut o, s.as_bytes()); String::from_utf8(o).ok() }
            Val::Num(n) if n.strip_prefix('-').unwrap_or(n).bytes().all(|b| b.is_ascii_digit()) => Some((*n).to_owned()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_json_and_nothing_else() {
        for good in ["{}", " [1,-0.5e+2,true,false,null] ", r#"{"a":{"b":["\u00e9\ud83d\ude00\n\/"]}}"#, "0", r#""""#] { assert!(valid(good.as_bytes()), "{good}"); }
        for bad in ["", "{", "{]", "[1,]", "{a:1}", "{\"a\":1,}", "{\"a\" 1}", "01", "1.", ".5", "+1", "1e", "--1", "tru", "\"\x01\"", "\"\\q\"", r#""\u+12f""#, r#""\ud800""#, r#""\udc00""#, "{} {}", "{\"a\":{abc}}"] {
            assert!(!valid(bad.as_bytes()), "{bad}");
        }
        assert!(!valid(b"\"\xff\""));
        assert!(valid(format!("{}{}", "[".repeat(33), "]".repeat(33)).as_bytes()));
        assert!(!valid(format!("{}{}", "[".repeat(100_000), "]".repeat(100_000)).as_bytes()));
    }
    #[test]
    fn repeated_names_are_refused() {
        assert!(object(r#"{"method":"a","method":"b"}"#).is_none());
        assert!(object(r#"{"a":1,"\u0061":2}"#).is_none());
        assert_eq!(object(r#"{"id":7}"#).unwrap().scalar("id").unwrap(), "7");
        for bad in [r#"{"id":1.5}"#, r#"{"id":null}"#, r#"{"id":[1]}"#] { assert!(object(bad).unwrap().scalar("id").is_none()); }
    }
}
