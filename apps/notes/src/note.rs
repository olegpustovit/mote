use crate::{fail, json, internal, CHANGES};
use mote::{http::{Ctx, Reply, Req}, json as j};
use mote_pg::{self as pg, Row};

fn write(o: &mut Vec<u8>, mut r: Row) {
    o.extend_from_slice(b"{\"id\":"); j::str(o, r.col().unwrap_or(b""));
    o.extend_from_slice(b",\"title\":"); j::str(o, r.col().unwrap_or(b""));
    o.extend_from_slice(b",\"body\":"); j::str(o, r.col().unwrap_or(b""));
    o.extend_from_slice(b",\"createdAt\":"); j::timestamp(o, r.col().unwrap_or(b""));
    o.push(b'}');
}
static LIST: &str = "SELECT id, title, body, created_at FROM notes ORDER BY created_at DESC, id LIMIT 20";
static GET: &str = "SELECT id, title, body, created_at FROM notes WHERE id = $1";
static CREATE: &str = "INSERT INTO notes (id, title, body) VALUES (uuidv7()::text, $1, $2) RETURNING id, title, body, created_at";

pub async fn write_list(o: &mut Vec<u8>) -> Result<(), pg::Error> {
    let mut db = pg::get().await?;
    o.push(b'['); let from = o.len();
    db.query(LIST, &[], |r| { if o.len() > from { o.push(b',') } write(o, r) }).await?;
    o.push(b']'); Ok(())
}
pub async fn list(c: &mut Ctx) -> Reply { match write_list(&mut c.out).await { Ok(()) => json(200), Err(e) => internal(&e) } }
pub async fn get(id: &str, c: &mut Ctx) -> Reply {
    let r = async { pg::get().await?.query(GET, &[Some(id.as_bytes())], |r| write(&mut c.out, r)).await }.await;
    match r { Ok(0) => fail(404, r#"{"error":"note_not_found"}"#), Ok(_) => json(200), Err(e) => internal(&e) }
}
pub async fn create(r: &Req<'_>, c: &mut Ctx) -> Reply {
    let (mut title, mut body) = (None, None);
    let ok = j::object(r.body, |k, v| match (k, v) { ("title", j::Val::Str(s)) => { title = Some(s); true } ("body", j::Val::Str(s)) => { body = Some(s); true } _ => false });
    let (Some(()), Some(t), Some(b)) = (ok, title, body) else { return fail(400, r#"{"error":"invalid_json"}"#) };
    if t.trim().is_empty() { return fail(400, r#"{"error":"invalid_note"}"#) }
    let r = async { pg::get().await?.query(CREATE, &[Some(t.as_bytes()), Some(b.as_bytes())], |r| write(&mut c.out, r)).await }.await;
    match r { Ok(_) => { CHANGES.with(|t| t.publish(b"event: notes\ndata: changed\n\n")); json(201) } Err(e) => internal(&e) }
}
