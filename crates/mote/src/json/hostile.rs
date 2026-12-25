//! The reader and writer against serde_json.
use super::*;
use crate::fuzz::{Rng, cases};
use serde_json::{Map, Number, Value};

fn text(r: &mut Rng) -> String { (0..r.below(8)).map(|_| r.pick(&['a', '"', '\\', '/', '\n', '\t', '\0', '\x1f', '\x7f', 'é', '\u{2028}', '😀', '\u{ffff}', '{', ']', ','])).collect() }
fn value(r: &mut Rng, depth: usize) -> Value {
    match r.below(if depth == 0 { 5 } else { 7 }) {
        0 => Value::Null, 1 => Value::Bool(r.one_in(2)), 2 => Value::String(text(r)),
        3 => Value::Number((r.next() as i64 >> r.below(64)).into()),
        4 => Number::from_f64(f64::from_bits(r.next())).map_or(Value::Null, Value::Number),
        5 => (0..r.below(4)).map(|_| value(r, depth - 1)).collect(),
        _ => Value::Object((0..r.below(4)).map(|_| (text(r), value(r, depth - 1))).collect()),
    }
}
/// What our reader saw, with its raw parts read by serde_json. Panics if a raw part is not JSON.
fn read(b: &[u8]) -> Option<Map<String, Value>> {
    let mut m = Map::new();
    object(b, |k, v| {
        let raw = |s: &str| serde_json::from_str(s).unwrap_or_else(|e| panic!("handed out {s:?}: {e}"));
        m.insert(k.to_owned(), match v { Val::Str(s) => Value::String(s.into_owned()), Val::Bool(b) => Value::Bool(b), Val::Null => Value::Null, Val::Num(s) | Val::Raw(s) => raw(s) });
        true
    }).map(|()| m)
}
/// serde_json's verdict on an object. Numbers beyond f64 are valid JSON, which only its parser refuses.
fn agree(b: &[u8]) {
    let theirs = serde_json::from_slice::<Value>(b);
    if theirs.as_ref().is_err_and(|e| e.to_string().starts_with("number out of range")) { return }
    assert_eq!(valid(b), theirs.is_ok(), "{:?}", String::from_utf8_lossy(b));
    let theirs = match theirs { Ok(Value::Object(m)) => Some(m), _ => None };
    assert_eq!(read(b), theirs, "{:?}", String::from_utf8_lossy(b));
}

#[test]
fn refuses_what_is_not_json() {
    for v in ["+1", "01", "-", "1.", ".5", "1e", "1e+", "--1", "1.2.3", "0x1", "-01", "\"\\u+123\"", "\"\\ud800\"", "\"\\udc00\"", "\"\\ud800\\u0041\"", "[}", "[1 2]", "[1,]", "[,]", "{\"a\"}", "{1:2}", "[tru]", "[\"\\q\"]", "[1", "{\"a\":1,}", "[[[}]]"] {
        assert!(read(format!("{{\"k\":{v}}}").as_bytes()).is_none(), "{v}");
    }
    for v in ["0", "-0", "-0.0e-0", "10E+5", "[]", "[ ]", "{ }", "[1 , {\"a\" : [ null ] } ]", "\"\\/\\u0041\""] { agree(format!("{{\"k\": {v} }}").as_bytes()); }
}

#[test]
fn nesting_is_bounded() {
    let nest = |n: usize| format!("{{\"k\":{}{}}}", "[".repeat(n), "]".repeat(n));
    assert!(read(nest(100).as_bytes()).is_some());
    for n in [200, 500_000] { assert!(object(nest(n).as_bytes(), |_, _| true).is_none()); }
    assert!(object(format!("{{\"k\":{}", "[{\"a\":".repeat(100_000)).as_bytes(), |_, _| true).is_none());
}

#[test]
fn timestamps_at_the_edges() {
    let stamp = |us: i64| { let mut o = Vec::new(); timestamp(&mut o, &us.to_be_bytes()); String::from_utf8(o).unwrap() };
    assert_eq!((stamp(i64::MAX), stamp(i64::MIN)), ("\"infinity\"".into(), "\"-infinity\"".into()));
    assert_eq!(stamp(0), "\"2000-01-01T00:00:00.000000Z\"");
    // The last microsecond PostgreSQL can store.
    assert_eq!(stamp(9_223_371_331_199_999_999), "\"294276-12-31T23:59:59.999999Z\"");
}

#[test]
fn agrees_with_serde_json() {
    cases(4000, |r| {
        let v = Value::Object((0..r.below(5)).map(|_| (text(r), value(r, 3))).collect());
        let mut b = if r.one_in(2) { serde_json::to_vec(&v) } else { serde_json::to_vec_pretty(&v) }.unwrap();
        assert!(read(&b).is_some());
        agree(&b);
        r.mutate(&mut b, b"{}[]\",:\\u0019-+.eE tfn\n\xe9");
        agree(&b);
    });
}

#[test]
fn written_strings_and_numbers_read_back() {
    cases(4000, |r| {
        let (s, n) = (text(r), r.next() as i64 >> r.below(64));
        let mut o = Vec::new(); str(&mut o, s.as_bytes());
        assert_eq!(serde_json::from_slice::<String>(&o).unwrap(), s);
        o.clear(); num(&mut o, n, 0);
        assert_eq!(o, n.to_string().as_bytes());
        o.clear(); rfc3339(&mut o, n);
        assert!(o.ends_with(b"Z") && o.is_ascii());
    });
}
