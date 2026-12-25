//! The part of a tool's input schema that is enforced before the tool runs: which members there are,
//! which must be there, and the JSON type of each. Anything else in the schema is left to the tool.
use crate::json;
use mote::json::{self as j, Val};

const NAMES: [&str; 7] = ["string", "integer", "number", "boolean", "object", "array", "null"];

pub(crate) struct Shape {
    /// Each declared member and the types it may have, a bit for each of `NAMES`; none set means any.
    members: Vec<(String, u8)>,
    required: Vec<String>,
    /// `additionalProperties` says that other members are welcome.
    open: bool,
}

/// The strings of a schema member that is an array of them.
fn strings(raw: &str) -> Option<Vec<String>> {
    let mut all = Vec::new();
    j::array(raw.as_bytes(), |v| match v { Val::Str(s) => { all.push(s.into_owned()); true } _ => false })?;
    Some(all)
}

fn kind(name: &str) -> Option<u8> { NAMES.iter().position(|n| *n == name).map(|i| 1 << i) }

fn types(property: &str) -> Option<u8> {
    let property = json::object(property)?;
    match property.get("type") {
        None => Some(0),
        Some(Val::Str(s)) => kind(s),
        Some(Val::Raw(list)) => strings(list)?.iter().try_fold(0, |all, s| Some(all | kind(s)?)),
        Some(_) => None,
    }
}

/// The bits of `NAMES` that a value satisfies.
fn kinds(v: &Val) -> u8 {
    match v {
        Val::Str(_) => 1,
        // A whole number that fits an i64 is also an integer.
        Val::Num(n) => if n.parse::<i64>().is_ok() { 2 | 4 } else { 4 },
        Val::Bool(_) => 8,
        Val::Raw(r) if r.starts_with('{') => 16,
        Val::Raw(_) => 32,
        Val::Null => 64,
    }
}

impl Shape {
    /// None when the schema says something about these facts that cannot be enforced.
    pub fn read(schema: &str) -> Option<Shape> {
        let schema = json::object(schema)?;
        let mut members = Vec::new();
        if schema.get("properties").is_some() {
            let mut good = true;
            j::object(schema.nested("properties")?.as_bytes(), |name, v| {
                match v { Val::Raw(p) => match types(p) { Some(t) => members.push((name.to_owned(), t)), None => good = false }, _ => good = false }
                true
            })?;
            if !good { return None }
        }
        let required = match schema.get("required") { None => Vec::new(), Some(Val::Raw(list)) => strings(list)?, Some(_) => return None };
        let open = match schema.get("additionalProperties") { None | Some(Val::Bool(false)) => false, Some(Val::Bool(true)) => true, Some(Val::Raw(r)) => r.starts_with('{'), Some(_) => return None };
        let shape = Shape { members, required, open };
        // A required member that would be refused as unknown could never be called.
        (shape.open || shape.required.iter().all(|r| shape.members.iter().any(|m| m.0 == *r))).then_some(shape)
    }

    /// Every way `args` differs from the schema, worded for the model that sent them.
    pub fn check(&self, args: &str) -> Result<(), String> {
        let Some(args) = json::object(args) else { return Err("arguments must be an object without repeated names".into()) };
        let mut wrong: Vec<String> = self.required.iter().filter(|r| args.get(r).is_none()).map(|r| format!("missing argument {r:?}")).collect();
        for (name, value) in args.members() {
            match self.members.iter().find(|m| m.0 == *name) {
                None if !self.open => wrong.push(format!("unknown argument {name:?}")),
                Some((_, allowed)) if *allowed != 0 && allowed & kinds(value) == 0 => {
                    let names: Vec<&str> = NAMES.iter().enumerate().filter(|(i, _)| allowed >> i & 1 == 1).map(|n| *n.1).collect();
                    wrong.push(format!("argument {name:?} must be {}", names.join(" or ")));
                }
                _ => {}
            }
        }
        if wrong.is_empty() { Ok(()) } else { Err(wrong.join("; ")) }
    }
}
