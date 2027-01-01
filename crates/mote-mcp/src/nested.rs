//! The opt-in JSON Schema subset. Compile declarations once; borrow the arguments while checking them.
use crate::{args::{kind, kinds, NAMES}, json};
use mote::json::{self as j, Val};
use std::fmt::{self, Write};

pub(crate) struct Schema(Box<[Node]>);

#[derive(Default)]
struct Node {
    types: u8,
    values: Option<Vec<Val<'static>>>,
    object: Option<Box<Object>>,
    items: Option<usize>,
    reference: Option<usize>,
}

struct Object { fields: Vec<(String, usize)>, required: Vec<String>, extra: Extra }
enum Extra { Allow, Reject, Check(usize) }

impl Schema {
    pub(crate) fn read(raw: &'static str) -> Option<Self> {
        let root = json::object(raw)?;
        let defs = match root.get("$defs") {
            None => None,
            Some(_) => Some(json::object(root.nested("$defs")?)?),
        };
        let names = defs.iter().flat_map(|d| d.members().map(|(name, _)| name.as_str())).collect::<Vec<_>>();
        let mut nodes: Vec<_> = (0..=names.len()).map(|_| Node::default()).collect();
        nodes[0] = Node::read(&root, &names, &mut nodes)?;
        if let Some(defs) = &defs {
            for (i, (_, value)) in defs.members().enumerate() {
                let Val::Raw(raw) = value else { return None };
                nodes[i + 1] = Node::read(&json::object(raw)?, &names, &mut nodes)?;
            }
        }
        // References may recur through a child, but following only references must make progress.
        for n in &nodes {
            let mut reference = n.reference;
            for _ in 0..names.len() {
                let Some(i) = reference else { break };
                reference = nodes[i].reference;
            }
            if reference.is_some() { return None }
        }
        Some(Self(nodes.into_boxed_slice()))
    }

    pub(crate) fn check(&self, args: &str) -> Result<(), String> {
        self.value(0, &Val::Raw(args.trim_ascii_start()), &Path::Root, &mut args.len().saturating_mul(16).max(64))
    }

    fn value(&self, mut i: usize, v: &Val<'_>, path: &Path<'_>, left: &mut usize) -> Result<(), String> {
        loop {
            // A schema with overlapping recursive constraints can revisit the same input many times.
            *left = left.checked_sub(1).ok_or_else(|| format!("{path} exceeds the schema validation limit"))?;
            let n = &self.0[i];
            if n.types != 0 && n.types & kinds(v) == 0
                && !(n.types & 2 != 0 && matches!(v, Val::Num(raw) if integer(raw)))
            {
                let names: Vec<_> = NAMES.iter().enumerate().filter(|(i, _)| n.types >> i & 1 == 1).map(|(_, n)| *n).collect();
                return Err(format!("{path} must be {}", names.join(" or ")));
            }
            if n.values.as_ref().is_some_and(|values| !values.iter().any(|e| equal(v, e))) {
                return Err(format!("{path} must be one of the enumerated values"));
            }
            if let Val::Raw(raw) = v {
                if let Some(o) = &n.object && raw.starts_with('{') {
                    let fields = json::arguments(raw).ok_or_else(|| format!("{path} must be an object without repeated names"))?;
                    for required in &o.required {
                        if fields.get(required).is_none() { return Err(format!("{path} is missing required property {required:?}")) }
                    }
                    for (name, value) in fields.members() {
                        let field = Path::Field(path, name);
                        if let Some(&(_, child)) = o.fields.iter().find(|(k, _)| name == k) {
                            self.value(child, value, &field, left)?;
                        } else {
                            match o.extra {
                                Extra::Allow => {},
                                Extra::Reject => return Err(format!("{field} is not an allowed property")),
                                Extra::Check(child) => self.value(child, value, &field, left)?,
                            }
                        }
                    }
                } else if let Some(child) = n.items && raw.starts_with('[') {
                    let mut at = 0;
                    let mut result = Ok(());
                    if j::array(raw.as_bytes(), |v| {
                        result = self.value(child, &v, &Path::Index(path, at), left);
                        at += 1;
                        result.is_ok()
                    }).is_none() {
                        return result.and_then(|()| Err(format!("{path} must be an array")));
                    }
                }
            }
            match n.reference { Some(next) => i = next, None => return Ok(()) }
        }
    }
}

impl Node {
    fn read(o: &json::Object<'static>, names: &[&str], nodes: &mut Vec<Node>) -> Option<Self> {
        let reference = match o.get("$ref") {
            None => None,
            Some(Val::Str(p)) => {
                let key = p.strip_prefix("#/$defs/")?;
                if key.contains('/') { return None }
                let key = key.replace("~1", "/").replace("~0", "~");
                Some(names.iter().position(|name| *name == key)? + 1)
            }
            _ => return None,
        };
        let types = match o.get("type") {
            None => 0,
            Some(Val::Str(s)) => kind(s)?,
            Some(Val::Raw(list)) => {
                let mut types = 0;
                j::array(list.as_bytes(), |v| {
                    let Val::Str(v) = v else { return false };
                    let Some(k) = kind(&v) else { return false };
                    types |= k;
                    true
                })?;
                if types == 0 { return None }
                types
            }
            _ => return None,
        };
        let mut child = |v: &Val<'static>| {
            let Val::Raw(raw) = v else { return None };
            let node = Self::read(&json::object(raw)?, names, nodes)?;
            let i = nodes.len();
            nodes.push(node);
            Some(i)
        };
        let items = match o.get("items") { Some(v) => Some(child(v)?), None => None };
        let mut values = None;
        if let Some(v) = o.get("enum") {
            let Val::Raw(raw) = v else { return None };
            let mut list = Vec::new();
            j::array(raw.as_bytes(), |v| { list.push(v); true })?;
            if list.is_empty() { return None }
            values = Some(list);
        }
        let mut fields = Vec::new();
        if o.get("properties").is_some() {
            let properties = json::object(o.nested("properties")?)?;
            for (name, value) in properties.members() { fields.push((name.clone(), child(value)?)); }
        }
        let required = match o.get("required") {
            None => Vec::new(),
            Some(Val::Raw(list)) => crate::args::strings(list)?,
            _ => return None,
        };
        let extra = match o.get("additionalProperties") {
            None | Some(Val::Bool(true)) => Extra::Allow,
            Some(Val::Bool(false)) => Extra::Reject,
            Some(v) => Extra::Check(child(v)?),
        };
        let object = (!fields.is_empty() || !required.is_empty() || !matches!(extra, Extra::Allow))
            .then(|| Box::new(Object { fields, required, extra }));
        Some(Self { types, values, object, items, reference })
    }
}

enum Path<'a> { Root, Field(&'a Path<'a>, &'a str), Index(&'a Path<'a>, usize) }
impl fmt::Display for Path<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Root => f.write_str("arguments"),
            Self::Index(parent, i) => write!(f, "{parent}/{i}"),
            Self::Field(parent, field) => {
                write!(f, "{parent}/")?;
                for c in field.chars() {
                    match c { '~' => f.write_str("~0")?, '/' => f.write_str("~1")?, c => f.write_char(c)? }
                }
                Ok(())
            }
        }
    }
}

fn parts(n: &str) -> (&str, &str) {
    n.split_once(['e', 'E']).unwrap_or((n, "0"))
}

fn integer(n: &str) -> bool {
    let (mantissa, exponent) = parts(n);
    if exponent == "0" && !mantissa.contains('.') { return true }
    let digits = mantissa.bytes().filter(u8::is_ascii_digit);
    if digits.clone().all(|d| d == b'0') { return true }
    let trailing = digits.rev().take_while(|d| *d == b'0').count() as i64;
    let decimals = mantissa.split_once('.').map_or(0, |(_, d)| d.len() as i64);
    // An exponent too large for i64 is beyond the number of digits the request could contain.
    exponent.parse::<i64>().map_or(!exponent.starts_with('-'), |e| e >= decimals - trailing)
}

fn digits(s: &str) -> impl DoubleEndedIterator<Item = u8> + Clone + '_ {
    s.bytes().filter(u8::is_ascii_digit)
}

fn significant(s: &str) -> impl Iterator<Item = u8> + '_ {
    let digits = digits(s).skip_while(|&b| b == b'0');
    let end = digits.clone().enumerate().filter_map(|(i, b)| (b != b'0').then_some(i + 1)).last().unwrap_or(0);
    digits.take(end)
}

fn number_eq(a: &str, b: &str) -> bool {
    if a == b { return true }
    let (a, ea) = parts(a);
    let (b, eb) = parts(b);
    let (da, db) = (digits(a), digits(b));
    let (za, zb) = (da.clone().all(|d| d == b'0'), db.clone().all(|d| d == b'0'));
    if za || zb { return za && zb }
    if a.starts_with('-') != b.starts_with('-') { return false }
    let adjust = |s: &str| digits(s).rev().take_while(|&b| b == b'0').count() as i64 - s.split_once('.').map_or(0, |(_, d)| d.len() as i64);
    let (sa, sb) = (adjust(a), adjust(b));
    if !if sa == sb && ea == eb { true } else {
        // shortcut: enormous enum exponents must match lexically if the shift differs, revisit if a caller needs them.
        matches!((ea.parse::<i64>(), eb.parse::<i64>()), (Ok(ea), Ok(eb)) if i128::from(ea) + i128::from(sa) == i128::from(eb) + i128::from(sb))
    } { return false }
    significant(a).eq(significant(b))
}

fn equal(a: &Val<'_>, b: &Val<'_>) -> bool {
    match (a, b) {
        (Val::Str(a), Val::Str(b)) => a == b,
        (Val::Num(a), Val::Num(b)) => number_eq(a, b),
        (Val::Bool(a), Val::Bool(b)) => a == b,
        (Val::Null, Val::Null) => true,
        (Val::Raw(a), Val::Raw(b)) if a.starts_with('{') && b.starts_with('{') => {
            let (Some(a), Some(b)) = (json::arguments(a), json::arguments(b)) else { return false };
            a.members().count() == b.members().count() && a.members().all(|(k, v)| b.get(k).is_some_and(|v2| equal(v, v2)))
        }
        (Val::Raw(a), Val::Raw(b)) if a.starts_with('[') && b.starts_with('[') => {
            let mut want = Vec::new();
            if j::array(b.as_bytes(), |v| { want.push(v); true }).is_none() { return false }
            let mut want = want.into_iter();
            j::array(a.as_bytes(), |v| want.next().is_some_and(|e| equal(&v, &e))).is_some() && want.next().is_none()
        }
        _ => false,
    }
}
