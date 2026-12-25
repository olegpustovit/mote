//! A partial update in one statement, and keyset paging with an opaque cursor.
use mote::{
    http::{Body, Ctx, Reply, Req},
    json::{self, Val},
    log::{self, F},
};
use mote_pg::{self as pg, Error, Param, Row};
use std::borrow::Cow;

const MIGRATIONS: &[(i64, &str)] = &[(
    1,
    "CREATE TABLE tasks (
        id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        title text NOT NULL,
        note text,
        created_at timestamptz NOT NULL DEFAULT now());
     CREATE INDEX tasks_page ON tasks (created_at DESC, id DESC)",
)];

async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply {
    let status = match (r.method, r.path) {
        ("GET", "/api/tasks") => list(r.query, &mut c.out).await,
        ("PATCH", path) => match path.strip_prefix("/api/tasks/").and_then(|id| id.parse().ok()) {
            Some(id) => update(id, r.body, &mut c.out).await,
            None => Ok(404),
        },
        _ => Ok(404),
    };
    let status = status.unwrap_or_else(|e| {
        log::event("error", "request failed", &[("error", F::S(&e.to_string()))]);
        c.out.clear();
        500
    });
    Reply { status, ctype: "application/json", extra: "", body: Body::Out }
}

/// What a PATCH asks for. A member that is absent leaves its column alone; `"note": null` empties it.
#[derive(Default)]
struct Patch<'a> {
    title: Option<Cow<'a, str>>,
    note: Option<Option<Cow<'a, str>>>,
}

/// None for anything else: an unknown or repeated member, a wrong type, `null` for a required column.
fn patch(body: &[u8]) -> Option<Patch<'_>> {
    let mut p = Patch::default();
    json::object(body, |key, value| match (key, value) {
        ("title", Val::Str(s)) if p.title.is_none() && !s.trim().is_empty() && !s.contains('\0') => {
            p.title = Some(s);
            true
        }
        ("note", Val::Str(s)) if p.note.is_none() && !s.contains('\0') => {
            p.note = Some(Some(s));
            true
        }
        ("note", Val::Null) if p.note.is_none() => {
            p.note = Some(None);
            true
        }
        _ => false,
    })?;
    Some(p)
}

async fn update(id: i64, body: &[u8], out: &mut Vec<u8>) -> Result<u16, Error> {
    let Some(p) = patch(body) else { return Ok(400) };
    let title = p.title.as_deref().map_or(Param::Null, Param::Text);
    // Two parameters for a column that can be NULL: whether to set it, and what to.
    let set_note = Param::Bool(p.note.is_some());
    let note = p.note.iter().flatten().next().map_or(Param::Null, |s| Param::Text(s));
    let sql = "UPDATE tasks SET title = coalesce($2, title), note = CASE WHEN $3 THEN $4 ELSE note END
               WHERE id = $1 RETURNING id, title, note, created_at";
    let found = pg::get().await?.query(sql, &[Param::Int8(id), title, set_note, note], |mut row| _ = write(out, &mut row)).await?;
    Ok(if found == 1 { 200 } else { 404 })
}

/// One task as JSON. Returns where it stands in the order of the list.
fn write(out: &mut Vec<u8>, row: &mut Row<'_>) -> Option<(i64, i64)> {
    let (id, title, note, created) = (row.int8().ok()??, row.text().ok()??, row.text().ok()?, row.timestamptz().ok()??);
    out.extend_from_slice(b"{\"id\":");
    json::num(out, id, 1);
    out.extend_from_slice(b",\"title\":");
    json::str(out, title.as_bytes());
    out.extend_from_slice(b",\"note\":");
    match note {
        Some(note) => json::str(out, note.as_bytes()),
        None => out.extend_from_slice(b"null"),
    }
    out.extend_from_slice(b",\"created_at\":");
    json::timestamp(out, &created.to_be_bytes());
    out.push(b'}');
    Some((created, id))
}

/// Opaque to clients: where the last task of a page stands. Paging by position in the order, not by
/// offset, stays fast and neither skips nor repeats when tasks are added meanwhile.
fn cursor((created, id): (i64, i64)) -> String {
    format!("{created:016x}{id:016x}")
}

fn position(cursor: &str) -> Option<(i64, i64)> {
    if cursor.len() != 32 || !cursor.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let part = |s| u64::from_str_radix(s, 16).ok().map(|n| n as i64);
    Some((part(&cursor[..16])?, part(&cursor[16..])?))
}

/// `?limit=20&cursor=...` answers `{"items":[...],"next":"..."}`, newest first; `next` is null at the end.
async fn list(query: &str, out: &mut Vec<u8>) -> Result<u16, Error> {
    let (mut limit, mut after) = (20, None);
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        match pair.split_once('=') {
            Some(("limit", n)) => match n.parse() {
                Ok(n @ 1..=100) => limit = n,
                _ => return Ok(400),
            },
            Some(("cursor", c)) => match position(c) {
                Some(p) => after = Some(p),
                None => return Ok(400),
            },
            _ => return Ok(400),
        }
    }
    let (created, id) = after.map_or((Param::Null, Param::Null), |(c, i)| (Param::TimestampTz(c), Param::Int8(i)));
    // The comparison of pairs uses the index; the first page starts above every row.
    let sql = "SELECT id, title, note, created_at FROM tasks
               WHERE (created_at, id) < (coalesce($1::timestamptz, 'infinity'), coalesce($2::int8, 9223372036854775807))
               ORDER BY created_at DESC, id DESC LIMIT $3";
    out.extend_from_slice(b"{\"items\":[");
    let (mut sent, mut last, mut more) = (0, None, false);
    // One row more than asked for only says that there is a next page.
    pg::get()
        .await?
        .query(sql, &[created, id, Param::Int8(limit + 1)], |mut row| {
            if sent == limit {
                more = true;
                return;
            }
            if sent > 0 {
                out.push(b',');
            }
            last = write(out, &mut row);
            sent += 1;
        })
        .await?;
    out.extend_from_slice(b"],\"next\":");
    match last.filter(|_| more) {
        Some(at) => json::str(out, cursor(at).as_bytes()),
        None => out.extend_from_slice(b"null"),
    }
    out.push(b'}');
    Ok(200)
}

#[test]
fn example() {
    pg::test::run(async |schema| {
        pg::configure(schema.url().to_owned().leak(), 1);
        pg::migrate(&mut *pg::get().await?, MIGRATIONS).await?;
        // Three rows of one instant: the id decides their order.
        pg::get().await?.batch("INSERT INTO tasks (title, note, created_at) VALUES ('a', 'x', '2001-01-01Z'), ('b', NULL, '2001-01-01Z'), ('c', NULL, '2001-01-01Z')").await?;
        let text = |out: &mut Vec<u8>| String::from_utf8(std::mem::take(out)).unwrap();
        let mut out = Vec::new();

        assert_eq!(update(1, br#"{"title":"A"}"#, &mut out).await?, 200);
        assert!(text(&mut out).contains(r#""title":"A","note":"x""#), "an absent member is left alone");
        assert_eq!(update(1, br#"{"note":null}"#, &mut out).await?, 200);
        assert!(text(&mut out).contains(r#""title":"A","note":null"#));
        assert_eq!(update(1, br#"{"note":"y"}"#, &mut out).await?, 200);
        assert!(text(&mut out).contains(r#""title":"A","note":"y""#));
        for bad in [r#"{"title":null}"#, r#"{"titel":"x"}"#, r#"{"note":1}"#, "[]"] {
            assert_eq!(update(1, bad.as_bytes(), &mut out).await?, 400, "{bad}");
        }
        assert_eq!(update(9, b"{}", &mut out).await?, 404);

        out.clear();
        assert_eq!(list("limit=2", &mut out).await?, 200);
        let first = text(&mut out);
        assert!(first.contains(r#""title":"c""#) && first.contains(r#""title":"b""#) && !first.contains(r#""title":"A""#), "{first}");
        let next = first.split_once(r#""next":""#).unwrap().1.trim_end_matches(r#""}"#);
        assert_eq!(list(&format!("limit=2&cursor={next}"), &mut out).await?, 200);
        let second = text(&mut out);
        assert!(second.contains(r#""title":"A""#) && !second.contains(r#""title":"b""#) && second.ends_with(r#""next":null}"#), "{second}");
        for bad in ["limit=0", "limit=101", "cursor=zz", "page=2"] {
            assert_eq!(list(bad, &mut out).await?, 400, "{bad}");
        }
        let _ = route;
        Ok(())
    });
}
