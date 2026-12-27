//! Read one string and write it into a JSON reply without interpolating it.
use mote::json::{self, Val};
use std::borrow::Cow;

fn read_name(body: &[u8]) -> Option<Cow<'_, str>> {
    let mut name = None;
    json::object(body, |key, value| {
        if let ("name", Val::Str(text)) = (key, value)
            && name.is_none() && !text.is_empty() && text.len() <= 80 && !text.contains('\0')
        {
            name = Some(text);
            return true;
        }
        false // Reject repeated, unknown or invalid fields.
    })?;
    name
}

fn write_name(out: &mut Vec<u8>, name: &str) {
    out.extend_from_slice(br#"{"name":"#);
    json::str(out, name.as_bytes());
    out.push(b'}');
}

#[test]
fn borrowed_and_escaped_strings() {
    assert!(matches!(read_name(br#"{"name":"Ada"}"#), Some(Cow::Borrowed("Ada"))));
    let input = br#"{"name":"Ada\n\"B\""}"#;
    let name = read_name(input).unwrap();
    assert!(matches!(&name, Cow::Owned(s) if s == "Ada\n\"B\""));
    let mut out = Vec::new();
    write_name(&mut out, &name);
    assert_eq!(out, input);
    assert_eq!(read_name(br#"{"name":"a","name":"b"}"#), None);
}
