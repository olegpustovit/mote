//! `mote docs api`: every public item of the crates an app may depend on, as signatures and doc
//! comments without bodies. It is read from the sources this command was built from, so it cannot
//! fall behind them.
//!
//! This is not a Rust parser. It knows items, their visibility and their brackets, which is enough
//! for code that compiles.
use std::fmt::Write as _;

include!(concat!(env!("OUT_DIR"), "/sources.rs"));

pub const CRATES: [&str; 8] = ["mote", "mote-pg", "mote-sqlite", "mote-tls", "mote-s3", "mote-mcp", "mote-auth", "mote-files"];

/// The public API of one of [`CRATES`].
pub fn text(krate: &str) -> String {
    let files: Vec<(&str, &str)> = SOURCES.iter().filter(|s| s.0 == krate).map(|s| (s.1, s.2)).collect();
    render(krate, &files)
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Word,
    Punct,
    Literal,
    /// `///`
    Doc,
    /// `//!`
    Inner,
}

#[derive(Clone, Copy, Debug)]
struct Token<'a> {
    kind: Kind,
    text: &'a str,
    start: usize,
}

impl Token<'_> {
    fn is(&self, text: &str) -> bool {
        matches!(self.kind, Kind::Word | Kind::Punct) && self.text == text
    }
    fn end(&self) -> usize {
        self.start + self.text.len()
    }
}

/// Tokens without ordinary comments, so that no bracket inside one or inside a string is counted.
fn lex(source: &str) -> Vec<Token<'_>> {
    let bytes = source.as_bytes();
    let word = |b: u8| b == b'_' || b.is_ascii_alphanumeric() || b >= 0x80;
    let past = |from: usize, ok: &dyn Fn(u8) -> bool| from + bytes[from..].iter().take_while(|&&b| ok(b)).count();
    // The index after the quote that closes a string starting at `from`, escapes passed over.
    let quoted = |from: usize, quote: u8| {
        let mut i = from + 1;
        while i < bytes.len() && bytes[i] != quote {
            i += if bytes[i] == b'\\' { 2 } else { 1 };
        }
        (i + 1).min(bytes.len())
    };
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &source[i..];
        let (kind, end) = if rest.starts_with("//") {
            let end = rest.find('\n').map_or(bytes.len(), |n| i + n);
            let kind = if rest.starts_with("//!") {
                Some(Kind::Inner)
            } else {
                (rest.starts_with("///") && !rest.starts_with("////")).then_some(Kind::Doc)
            };
            (kind, end)
        } else if rest.starts_with("/*") {
            let (mut end, mut depth) = (i + 2, 1);
            while end < bytes.len() && depth > 0 {
                let two = &bytes[end..(end + 2).min(bytes.len())];
                depth = match two {
                    b"/*" => depth + 1,
                    b"*/" => depth - 1,
                    _ => depth,
                };
                end += if two == b"/*" || two == b"*/" { 2 } else { 1 };
            }
            let kind = if rest.starts_with("/*!") {
                Some(Kind::Inner)
            } else {
                (rest.starts_with("/**") && end - i > 4).then_some(Kind::Doc)
            };
            (kind, end)
        } else if bytes[i].is_ascii_whitespace() {
            (None, i + 1)
        } else if bytes[i] == b'"' {
            (Some(Kind::Literal), quoted(i, b'"'))
        } else if bytes[i] == b'\'' {
            // A lifetime has no closing quote; a character does.
            let name = past(i + 1, &word);
            if name > i + 1 && bytes.get(name) != Some(&b'\'') { (Some(Kind::Word), name) } else { (Some(Kind::Literal), quoted(i, b'\'')) }
        } else if word(bytes[i]) {
            let end = past(i, &word);
            let prefix = &source[i..end];
            let hashes = past(end, &|b| b == b'#');
            if matches!(prefix, "r" | "br" | "cr") && bytes.get(hashes) == Some(&b'"') {
                let close = format!("\"{}", &source[end..hashes]);
                let after = source[hashes + 1..].find(&close).map_or(bytes.len(), |n| hashes + 1 + n + close.len());
                (Some(Kind::Literal), after)
            } else if matches!(prefix, "b" | "c") && matches!(bytes.get(end), Some(b'"' | b'\'')) {
                (Some(Kind::Literal), quoted(end, bytes[end]))
            } else {
                (Some(Kind::Word), end)
            }
        } else {
            (Some(Kind::Punct), i + 1)
        };
        if let Some(kind) = kind {
            tokens.push(Token { kind, text: source[i..end].trim_end(), start: i });
        }
        i = end;
    }
    tokens
}

/// The index after the bracket that closes the one at `open`.
fn group(tokens: &[Token], open: usize) -> usize {
    let mut depth = 0usize;
    for (i, t) in tokens.iter().enumerate().skip(open) {
        if t.is("(") || t.is("[") || t.is("{") {
            depth += 1;
        } else if t.is(")") || t.is("]") || t.is("}") {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return i + 1;
            }
        }
    }
    tokens.len()
}

/// The first of `ends` from `from` on that is inside no bracket, angle brackets included.
fn find(tokens: &[Token], from: usize, ends: &[&str]) -> usize {
    let mut angle = 0usize;
    let mut i = from;
    while i < tokens.len() {
        let t = &tokens[i];
        if angle == 0 && ends.iter().any(|e| t.is(e)) {
            return i;
        }
        if t.is("(") || t.is("[") || t.is("{") {
            i = group(tokens, i);
            continue;
        }
        if t.is("<") {
            angle += 1;
        } else if t.is(">") && !(i > 0 && (tokens[i - 1].is("-") || tokens[i - 1].is("="))) {
            angle = angle.saturating_sub(1);
        }
        i += 1;
    }
    tokens.len()
}

#[derive(Clone, Default)]
struct Item<'a> {
    what: &'a str,
    name: &'a str,
    public: bool,
    docs: Vec<&'a str>,
    /// Feature gates and derives worth showing, as written.
    notes: Vec<String>,
    /// From the first token of the item to its body or its `;`.
    head: Vec<Token<'a>>,
    /// What is between the braces, or a tuple struct's parentheses.
    body: Vec<Token<'a>>,
}

/// The items of a file or of a braced body. What only tests compile, and what is hidden, is left out.
fn items<'a>(tokens: &[Token<'a>]) -> Vec<Item<'a>> {
    let mut all = Vec::new();
    let mut item = Item::default();
    let mut skip = false;
    let mut i = 0;
    while i < tokens.len() {
        let t = tokens[i];
        match () {
            () if t.kind == Kind::Doc => item.docs.push(t.text),
            () if t.is("#") => {
                let open = if tokens.get(i + 1).is_some_and(|t| t.is("!")) { i + 2 } else { i + 1 };
                let end = group(tokens, open);
                let inside: String = tokens.get(open + 1..end.saturating_sub(1)).unwrap_or_default().iter().map(|t| t.text).collect();
                if open == i + 1 {
                    skip |= inside == "cfg(test)" || inside.starts_with("cfg(not(") || inside == "doc(hidden)";
                    if let Some(feature) = inside.split("feature=\"").nth(1).filter(|_| inside.starts_with("cfg(")) {
                        item.notes.push(format!("#[cfg(feature = \"{}\")]", feature.split('"').next().unwrap_or("")));
                    } else if let Some(derived) = inside.strip_prefix("derive(") {
                        let kept: Vec<&str> = derived.trim_end_matches(')').split(',').filter(|d| matches!(*d, "Clone" | "Copy" | "Default")).collect();
                        if !kept.is_empty() {
                            item.notes.push(format!("#[derive({})]", kept.join(", ")));
                        }
                    }
                }
                i = end;
                continue;
            }
            () if t.is("pub") => {
                item.head.push(t);
                if tokens.get(i + 1).is_some_and(|t| t.is("(")) {
                    i = group(tokens, i + 1);
                    continue;
                }
                item.public = true;
            }
            () if t.is("async") || t.is("unsafe") || t.is("extern") || t.kind == Kind::Literal => item.head.push(t),
            () if t.is("const") && tokens.get(i + 1).is_some_and(|t| t.is("fn") || t.is("unsafe") || t.is("async")) => item.head.push(t),
            () if ["fn", "struct", "enum", "trait", "impl", "mod", "use", "const", "static", "type"].iter().any(|k| t.is(k)) => {
                item.what = t.text;
                item.name = tokens.get(i + 1).map_or("", |t| t.text);
                let ends: &[&str] = match t.text {
                    "struct" => &["{", "(", ";"],
                    "use" | "const" | "static" | "type" => &[";"],
                    _ => &["{", ";"],
                };
                // A `use` has braces of its own, and a constant may.
                let mut end = if t.text == "use" || t.text == "const" || t.text == "static" {
                    let mut at = i;
                    while at < tokens.len() && !tokens[at].is(";") {
                        at = if tokens[at].is("{") || tokens[at].is("(") || tokens[at].is("[") { group(tokens, at) } else { at + 1 };
                    }
                    at
                } else {
                    find(tokens, i + 1, ends)
                };
                item.head.extend_from_slice(&tokens[i..end.min(tokens.len())]);
                if tokens.get(end).is_some_and(|t| t.is("{") || t.is("(")) {
                    let after = group(tokens, end);
                    item.body = tokens[end..after].to_vec();
                    // A tuple struct goes on to its `;`.
                    end = if tokens[end].is("(") { find(tokens, after, &[";"]) } else { after - 1 };
                }
                if !std::mem::take(&mut skip) {
                    all.push(std::mem::take(&mut item));
                }
                item = Item::default();
                i = end + 1;
                continue;
            }
            // A macro: its definition or a call such as `thread_local!`.
            () if t.kind == Kind::Word && tokens.get(i + 1).is_some_and(|t| t.is("!")) => {
                let mut open = i + 2;
                while open < tokens.len() && !(tokens[open].is("{") || tokens[open].is("(") || tokens[open].is("[")) {
                    open += 1;
                }
                (item, skip, i) = (Item::default(), false, group(tokens, open));
                continue;
            }
            () => (item, skip) = (Item::default(), false),
        }
        i += 1;
    }
    all
}

struct Module<'a> {
    path: String,
    name: &'a str,
    public: bool,
    docs: Vec<&'a str>,
    notes: Vec<String>,
    source: &'a str,
    items: Vec<Item<'a>>,
    children: Vec<Module<'a>>,
}

/// A module from the tokens of its file or its braces, with the modules it declares.
/// `dir` is where the files of those are.
fn module<'a>(files: &[(&str, &'a str)], source: &'a str, tokens: &[Token<'a>], dir: &str, path: String, name: &'a str) -> Module<'a> {
    let docs = tokens.iter().filter(|t| t.kind == Kind::Inner).map(|t| t.text).collect();
    let mut module_items = items(tokens);
    let mut children = Vec::new();
    for item in module_items.iter().filter(|i| i.what == "mod") {
        let path = format!("{path}::{}", item.name);
        let inner = format!("{dir}{}/", item.name);
        let mut child = if item.body.is_empty() {
            let found = [format!("{dir}{}.rs", item.name), format!("{inner}mod.rs")].into_iter().find_map(|f| files.iter().find(|s| s.0 == f));
            let Some(&(_, file)) = found else { continue };
            module(files, file, &lex(file), &inner, path, item.name)
        } else {
            module(files, source, &item.body[1..item.body.len() - 1], &inner, path, item.name)
        };
        child.public = item.public;
        child.notes.extend(item.notes.iter().cloned());
        child.docs.splice(0..0, item.docs.iter().copied());
        children.push(child);
    }
    module_items.retain(|i| i.what != "mod");
    Module { path, name, public: true, docs, notes: Vec::new(), source, items: module_items, children }
}

/// Every module of the tree, private ones included, with the gates on the way to it.
fn walk<'m, 'a>(module: &'m Module<'a>, gates: &[String], all: &mut Vec<(&'m Module<'a>, Vec<String>)>) {
    let mut gates = gates.to_vec();
    gates.extend(module.notes.iter().cloned());
    all.push((module, gates.clone()));
    for child in &module.children {
        walk(child, &gates, all);
    }
}

/// Source text on one line, as far as it was written on several.
fn squeeze(source: &str, tokens: &[Token]) -> String {
    let mut out = String::new();
    let mut after = None;
    for t in tokens.iter().filter(|t| t.kind != Kind::Doc) {
        if let Some(end) = after.filter(|&end| end < t.start) {
            let gap = &source[end..t.start];
            let tight = gap.contains('\n') && (out.ends_with(['(', '[']) || matches!(t.text, ")" | "]" | "."));
            if !tight {
                out.push(' ');
            } else if out.ends_with(',') {
                out.pop();
            }
        }
        out.push_str(t.text);
        after = Some(t.end());
    }
    out
}

fn lines(out: &mut String, indent: &str, lines: impl IntoIterator<Item = impl AsRef<str>>) {
    for line in lines {
        let _ = writeln!(out, "{indent}{}", line.as_ref().trim_end());
    }
}

/// Gates and derives, each said once.
fn notes<'n>(out: &mut String, indent: &str, all: impl IntoIterator<Item = &'n String>) {
    let mut said: Vec<&String> = Vec::new();
    for note in all {
        if !said.contains(&note) {
            said.push(note);
        }
    }
    lines(out, indent, said);
}

struct Krate<'m, 'a> {
    modules: Vec<(&'m Module<'a>, Vec<String>)>,
}

impl<'m, 'a> Krate<'m, 'a> {
    /// One item with its docs; a type is followed by its `impl` blocks.
    fn item(&self, out: &mut String, module: &'m Module<'a>, item: &Item<'a>, gates: &[String]) {
        lines(out, "", &item.docs);
        notes(out, "", gates.iter().chain(&item.notes));
        let source = module.source;
        let head = squeeze(source, &item.head);
        match item.what {
            "fn" => _ = writeln!(out, "{};", head.trim_end_matches(',')),
            "const" | "static" | "type" => {
                let long = head.len() > 600;
                let shown = if long { head.split_once(" = ").map_or(head.as_str(), |h| h.0) } else { &head };
                let _ = writeln!(out, "{shown}{};", if long { " = .." } else { "" });
            }
            "struct" => self.structure(out, source, item, &head),
            "enum" => {
                // As written, one level less indented than in the file if it was nested.
                let (from, to) = (item.body.first().map_or(0, |t| t.start), item.body.last().map_or(0, Token::end));
                let _ = writeln!(out, "{head} {}", &source[from..to]);
            }
            "trait" => {
                let _ = writeln!(out, "{head} {{");
                for inner in items(&item.body[1..item.body.len().saturating_sub(1)]) {
                    lines(out, "    ", &inner.docs);
                    let _ = writeln!(out, "    {};", squeeze(source, &inner.head).trim_end_matches(','));
                }
                out.push_str("}\n");
            }
            _ => _ = writeln!(out, "{head};"),
        }
        if matches!(item.what, "struct" | "enum" | "type" | "trait") {
            self.impls(out, module, item);
        }
        out.push('\n');
    }

    /// The public fields; `..` stands for the rest.
    fn structure(&self, out: &mut String, source: &str, item: &Item<'a>, head: &str) {
        let Some(open) = item.body.first() else {
            let _ = writeln!(out, "{head};");
            return;
        };
        let inside = &item.body[1..item.body.len().saturating_sub(1)];
        let tuple = open.is("(");
        let mut fields = Vec::new();
        let mut from = 0;
        while from < inside.len() {
            let end = find(inside, from, &[","]);
            fields.push(&inside[from..end]);
            from = end + 1;
        }
        let public = |f: &[Token]| {
            let at = f.iter().position(|t| t.is("pub"))?;
            (!f.get(at + 1).is_some_and(|t| t.is("("))).then_some(at)
        };
        if tuple {
            let types: Vec<String> = fields.iter().map(|f| public(f).map_or_else(|| "_".into(), |at| squeeze(source, &f[at..]))).collect();
            let types = if fields.iter().all(|f| public(f).is_none()) { "..".into() } else { types.join(", ") };
            let _ = writeln!(out, "{head}({types});");
            return;
        }
        let shown: Vec<_> = fields.iter().filter_map(|f| public(f).map(|at| (f, at))).collect();
        if shown.is_empty() {
            let _ = writeln!(out, "{head} {{ .. }}");
            return;
        }
        let _ = writeln!(out, "{head} {{");
        for (field, at) in &shown {
            lines(out, "    ", field.iter().filter(|t| t.kind == Kind::Doc).map(|t| t.text));
            let _ = writeln!(out, "    {},", squeeze(source, &field[*at..]));
        }
        if shown.len() < fields.len() {
            out.push_str("    ..\n");
        }
        out.push_str("}\n");
    }

    /// The `impl` blocks of a type, wherever in the crate they are.
    fn impls(&self, out: &mut String, home: &'m Module<'a>, item: &Item<'a>) {
        let unique = self.modules.iter().flat_map(|m| &m.0.items).filter(|i| matches!(i.what, "struct" | "enum" | "type" | "trait") && i.name == item.name).count() == 1;
        // Blocks with the same first line and gates read as one.
        let mut blocks: Vec<(String, String)> = Vec::new();
        for (module, gates) in &self.modules {
            if !unique && !module.path.starts_with(&home.path) {
                continue;
            }
            let gates: Vec<&String> = gates.iter().filter(|_| !(module.public && std::ptr::eq(*module, home))).collect();
            for block in module.items.iter().filter(|i| i.what == "impl") {
                let head = &block.head;
                // Past `impl` and its generics.
                let mut from = head.iter().position(|t| t.is("impl")).map_or(0, |at| at + 1);
                if head.get(from).is_some_and(|t| t.is("<")) {
                    from = find(head, from + 1, &[">"]) + 1;
                }
                let split = find(head, from, &["for"]);
                let (of, target) = if split < head.len() { (Some(&head[from..split]), &head[split + 1..]) } else { (None, &head[from.min(head.len())..]) };
                // The last word of the path, before its own generics.
                let named = |path: &[Token<'a>]| {
                    let end = find(path, 0, &["<", "where"]);
                    path[..end].iter().rev().find(|t| t.kind == Kind::Word).map_or("", |t| t.text)
                };
                if named(target) != item.name {
                    continue;
                }
                let inner = items(&block.body[1..block.body.len().saturating_sub(1)]);
                let source = module.source;
                let mut body = String::new();
                for member in &inner {
                    // In a trait's implementation the signatures are the trait's; only its types say something.
                    if of.is_some() && member.what != "type" || of.is_none() && !member.public {
                        continue;
                    }
                    lines(&mut body, "    ", &member.docs);
                    notes(&mut body, "    ", &member.notes);
                    let signature = squeeze(source, &member.head);
                    // A constant's value is its business; a type's is what the reader asks.
                    let signature = if member.what == "const" { signature.split(" = ").next().unwrap_or("") } else { signature.trim_end_matches(',') };
                    let _ = writeln!(body, "    {signature};");
                }
                match of {
                    Some(of) if matches!(named(of), "Drop" | "Debug" | "Display" | "PartialEq" | "Eq" | "Hash" | "DerefMut") => continue,
                    None if body.is_empty() => continue,
                    _ => {}
                }
                let mut opening = String::new();
                lines(&mut opening, "", &block.docs);
                notes(&mut opening, "", gates.iter().copied().chain(&block.notes));
                opening.push_str(&squeeze(source, head));
                match blocks.iter_mut().find(|b| b.0 == opening) {
                    Some(same) => same.1.push_str(&body),
                    None => blocks.push((opening, body)),
                }
            }
        }
        for (opening, body) in blocks {
            if body.is_empty() {
                let _ = writeln!(out, "{opening} {{}}");
            } else {
                let _ = writeln!(out, "{opening} {{\n{body}}}");
            }
        }
    }

    /// What `pub use` brings into `into`, taken from the private module it names.
    fn used(&self, out: &mut String, into: &Module<'a>, using: &Item<'a>, gates: &[String]) {
        let words: Vec<&str> = using.head.iter().skip_while(|t| !t.is("use")).skip(1).filter(|t| t.kind == Kind::Word || t.is("*")).map(|t| t.text).collect();
        let Some((&first, names)) = words.split_first() else { return };
        let private = into.children.iter().find(|c| c.name == first && !c.public);
        let Some(from) = private else {
            // From another crate, or a second name for something that has its page anyway.
            lines(out, "", &using.docs);
            let _ = writeln!(out, "{};\n", squeeze(into.source, &using.head));
            return;
        };
        let gates: Vec<String> = gates.iter().chain(&from.notes).chain(&using.notes).cloned().collect();
        for item in &from.items {
            if item.what == "use" && item.public && item.head.iter().any(|t| names.contains(&t.text)) {
                self.used(out, from, item, &gates);
            } else if item.public && item.what != "impl" && item.what != "use" && (names.contains(&item.name) || names == ["*"]) {
                self.item(out, from, item, &gates);
            }
        }
    }
}

fn render(krate: &str, files: &[(&str, &str)]) -> String {
    let Some(&(_, lib)) = files.iter().find(|f| f.0 == "lib.rs") else { return String::new() };
    let name = krate.replace('-', "_");
    let root = module(files, lib, &lex(lib), "", name.clone(), "");
    let mut modules = Vec::new();
    walk(&root, &[], &mut modules);
    let krate_of = Krate { modules };
    let mut out = format!("# {krate}\n\n");
    // Public all the way down.
    let mut queue = vec![(&root, Vec::<String>::new())];
    while let Some((module, gates)) = queue.pop() {
        let mut body = String::new();
        for item in module.items.iter().filter(|i| i.public) {
            match item.what {
                "impl" => {}
                "use" => krate_of.used(&mut body, module, item, &[]),
                _ => krate_of.item(&mut body, module, item, &[]),
            }
        }
        if !body.is_empty() {
            // A module's gate holds for all in it.
            let needs: Vec<&str> = gates.iter().filter_map(|g| g.split('"').nth(1)).collect();
            let needs = if needs.is_empty() { String::new() } else { format!("  (feature \"{}\")", needs.join("\", \"")) };
            let _ = writeln!(out, "## {}{needs}", module.path);
            lines(&mut out, "", &module.docs);
            out.push('\n');
            out.push_str(&body);
        }
        for child in module.children.iter().rev().filter(|c| c.public) {
            let gates = gates.iter().chain(&child.notes).cloned().collect();
            queue.push((child, gates));
        }
    }
    out
}

#[cfg(test)]
mod tests;
