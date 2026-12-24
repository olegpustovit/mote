//! Enough of a JSON reader for `EXPLAIN (FORMAT JSON)` and `cargo metadata`.

#[derive(Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    List(Vec<Json>),
    Map(Vec<(String, Json)>),
}

impl Json {
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Map(m) => m.iter().find(|e| e.0 == key).map(|e| &e.1),
            _ => None,
        }
    }
    pub fn str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn list(&self) -> &[Json] {
        match self {
            Json::List(l) => l,
            _ => &[],
        }
    }
}

pub fn parse(text: &str) -> Option<Json> {
    let mut at = 0;
    let value = value(text, &mut at, 0)?;
    text[at..].trim().is_empty().then_some(value)
}

fn skip(text: &str, at: &mut usize) {
    while text.as_bytes().get(*at).is_some_and(u8::is_ascii_whitespace) {
        *at += 1;
    }
}

fn eat(text: &str, at: &mut usize, byte: u8) -> bool {
    skip(text, at);
    let hit = text.as_bytes().get(*at) == Some(&byte);
    *at += usize::from(hit);
    hit
}

fn value(text: &str, at: &mut usize, depth: u32) -> Option<Json> {
    skip(text, at);
    if depth > 200 {
        return None;
    }
    match *text.as_bytes().get(*at)? {
        b'"' => string(text, at).map(Json::Str),
        open @ (b'[' | b'{') => {
            *at += 1;
            let close = if open == b'[' { b']' } else { b'}' };
            let (mut list, mut map) = (Vec::new(), Vec::new());
            while !eat(text, at, close) {
                if open == b'[' {
                    list.push(value(text, at, depth + 1)?);
                } else {
                    skip(text, at);
                    let key = string(text, at)?;
                    eat(text, at, b':').then_some(())?;
                    map.push((key, value(text, at, depth + 1)?));
                }
                if !eat(text, at, b',') {
                    eat(text, at, close).then_some(())?;
                    break;
                }
            }
            Some(if open == b'[' { Json::List(list) } else { Json::Map(map) })
        }
        _ => {
            let rest = &text[*at..];
            let end = rest.find(|c: char| c.is_whitespace() || ",]}".contains(c)).unwrap_or(rest.len());
            *at += end;
            match &rest[..end] {
                "null" => Some(Json::Null),
                "true" => Some(Json::Bool(true)),
                "false" => Some(Json::Bool(false)),
                n => n.parse::<f64>().ok().map(|_| Json::Num(n.to_owned())),
            }
        }
    }
}

fn string(text: &str, at: &mut usize) -> Option<String> {
    let mut chars = text.get(*at..)?.strip_prefix('"')?.char_indices();
    let mut out = String::new();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => {
                *at += i + 2;
                return Some(out);
            }
            '\\' => match chars.next()?.1 {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                'b' => out.push('\u{8}'),
                'f' => out.push('\u{c}'),
                'u' => {
                    let mut hex = || {
                        let h: String = (0..4).filter_map(|_| chars.next().map(|c| c.1)).collect();
                        u32::from_str_radix(&h, 16).ok()
                    };
                    let mut code = hex()?;
                    if (0xD800..0xDC00).contains(&code) {
                        (chars.next()?.1 == '\\' && chars.next()?.1 == 'u').then_some(())?;
                        let mut hex = || {
                            let h: String = (0..4).filter_map(|_| chars.next().map(|c| c.1)).collect();
                            u32::from_str_radix(&h, 16).ok()
                        };
                        code = 0x10000 + ((code - 0xD800) << 10) + hex()?.checked_sub(0xDC00)?;
                    }
                    out.push(char::from_u32(code)?);
                }
                c => out.push(c),
            },
            c => out.push(c),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_nested_values() {
        let j = parse(r#" [{"a":{"b":["x\n\u00e9\ud83d\ude00",1.5,true,null]}, "c":{}}] "#).unwrap();
        let b = j.list()[0].get("a").and_then(|a| a.get("b")).unwrap().list();
        assert_eq!(b[0].str(), Some("x\n\u{e9}\u{1f600}"));
        assert_eq!(b[1..], [Json::Num("1.5".into()), Json::Bool(true), Json::Null]);
        for bad in ["", "[", "{\"a\"}", "[1]x", "nope"] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }
}
