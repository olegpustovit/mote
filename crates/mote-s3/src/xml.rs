//! The little XML that S3 speaks: flat elements without attributes that matter.

/// What is between the first `<name>` and its end, and what comes after it.
fn element<'a>(text: &'a str, name: &str) -> Option<(&'a str, &'a str)> {
    let mut rest = text;
    loop {
        rest = &rest[rest.find('<')? + 1..];
        let Some(after) = rest.strip_prefix(name) else { continue };
        // The outermost element carries a namespace.
        if !after.starts_with([' ', '>', '/']) { continue }
        let at = after.find('>')?;
        if after[..at].ends_with('/') { return Some(("", &after[at + 1..])) }
        let (inner, close) = (&after[at + 1..], format!("</{name}>"));
        let end = inner.find(&close)?;
        return Some((&inner[..end], &inner[end + close.len()..]));
    }
}
pub(crate) fn raw<'a>(text: &'a str, name: &str) -> Option<&'a str> { element(text, name).map(|(inner, _)| inner) }
pub(crate) fn text(text: &str, name: &str) -> Option<String> { unescape(raw(text, name)?) }
/// Every element of that name, in order.
pub(crate) fn each<'a>(mut text: &'a str, name: &'a str) -> impl Iterator<Item = &'a str> {
    std::iter::from_fn(move || { let (inner, rest) = element(text, name)?; text = rest; Some(inner) })
}
/// None for an entity that XML does not define.
fn unescape(mut s: &str) -> Option<String> {
    let mut out = String::with_capacity(s.len());
    while let Some(at) = s.find('&') {
        out.push_str(&s[..at]);
        let (name, rest) = s[at + 1..].split_once(';')?;
        out.push(match name {
            "amp" => '&', "lt" => '<', "gt" => '>', "quot" => '"', "apos" => '\'',
            _ => {
                let n = name.strip_prefix('#')?;
                char::from_u32(match n.strip_prefix('x') { Some(hex) => u32::from_str_radix(hex, 16).ok()?, None => n.parse().ok()? })?
            }
        });
        s = rest;
    }
    out.push_str(s);
    Some(out)
}
pub(crate) fn escape(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"), '<' => out.push_str("&lt;"), '>' => out.push_str("&gt;"),
            c if c < ' ' => { let _ = std::fmt::Write::write_fmt(out, format_args!("&#{};", c as u32)); }
            c => out.push(c),
        }
    }
}

#[test]
fn elements_entities_and_cut_off_input() {
    let list = "<?xml version=\"1.0\"?><List xmlns=\"x\"><KeyMarker/><Key>a&amp;b&#x21;&#33;</Key><Keys>no</Keys><Key>c</Key></List>";
    assert_eq!(text(list, "Key").unwrap(), "a&b!!");
    assert_eq!(text(list, "KeyMarker").unwrap(), "");
    assert_eq!(each(list, "Key").collect::<Vec<_>>(), ["a&amp;b&#x21;&#33;", "c"]);
    assert!(raw(list, "List").unwrap().starts_with("<KeyMarker/>"));
    for bad in ["", "<", "<Key", "<Key>a", "<Key>&nope;</Key>", "<Key>&#xD800;</Key>", "<Key>&amp</Key>"] { assert_eq!(text(bad, "Key"), None, "{bad}") }
    let mut out = String::new();
    escape(&mut out, "a<&>\n");
    assert_eq!(out, "a&lt;&amp;&gt;&#10;");
    assert_eq!(unescape(&out).unwrap(), "a<&>\n");
}
