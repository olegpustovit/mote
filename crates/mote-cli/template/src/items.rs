//! The items resource. SQL is in sql/items.sql; `mote sql` turns it into db.rs.
use crate::{CHANGES, db::items as sql, error, internal, json, not_found};
use mote::{
    http::{Ctx, Reply, Req},
    json::{self as j, Val},
};
use mote_pg as pg;
use std::borrow::Cow;

struct Input<'a> {
    title: Cow<'a, str>,
    done: bool,
}

/// `{"title": "...", "done": false}`, where `done` is optional.
fn input(body: &[u8]) -> Option<Input<'_>> {
    let (mut title, mut done) = (None, false);
    j::object(body, |key, value| match (key, value) {
        ("title", Val::Str(s)) => {
            title = Some(s);
            true
        }
        ("done", Val::Bool(b)) => {
            done = b;
            true
        }
        _ => false,
    })?;
    let title = title?;
    // PostgreSQL text cannot hold NUL.
    let fits = !title.trim().is_empty() && title.chars().count() <= 200 && !title.contains('\0');
    fits.then_some(Input { title, done })
}

fn invalid() -> Reply {
    error(400, r#"{"error":"invalid_item"}"#)
}

pub async fn list(c: &mut Ctx) -> Reply {
    let out = &mut c.out;
    out.push(b'[');
    let start = out.len();
    let found = async {
        let mut db = pg::get().await?;
        sql::list(&mut db, |item| {
            if out.len() > start {
                out.push(b',');
            }
            item.write_json(out);
        })
        .await
    }
    .await;
    out.push(b']');
    match found {
        Ok(_) => json(200),
        Err(e) => internal(e),
    }
}

pub async fn create(r: &Req<'_>, c: &mut Ctx) -> Reply {
    let Some(new) = input(r.body) else { return invalid() };
    // The write and its announcement commit together.
    let saved = async {
        let mut db = pg::get().await?;
        let mut tx = db.transaction().await?;
        sql::create(&mut tx, &new.title, new.done, |item| item.write_json(&mut c.out)).await?;
        tx.notify(CHANGES, "").await?;
        tx.commit().await
    }
    .await;
    match saved {
        Ok(()) => json(201),
        Err(e) => internal(e),
    }
}

/// GET, PUT and DELETE on /api/items/{id}.
pub async fn one(id: &str, r: &Req<'_>, c: &mut Ctx) -> Reply {
    let Ok(id) = id.parse::<i64>() else { return not_found() };
    let new = match r.method {
        "GET" | "DELETE" => None,
        "PUT" => match input(r.body) {
            Some(new) => Some(new),
            None => return invalid(),
        },
        _ => return error(405, r#"{"error":"method_not_allowed"}"#),
    };
    let out = &mut c.out;
    let found = async {
        let mut db = pg::get().await?;
        if r.method == "GET" {
            return sql::get(&mut db, id, |item| item.write_json(out)).await;
        }
        let mut tx = db.transaction().await?;
        let rows = match new {
            Some(new) => sql::update(&mut tx, id, &new.title, new.done, |item| item.write_json(out)).await?,
            None => sql::delete(&mut tx, id, |gone| gone.write_json(out)).await?,
        };
        if rows > 0 {
            tx.notify(CHANGES, "").await?;
        }
        tx.commit().await?;
        Ok(rows)
    }
    .await;
    match found {
        Ok(0) => not_found(),
        Ok(_) => json(200),
        Err(e) => internal(e),
    }
}

#[cfg(test)]
mod tests {
    use super::{input, pg, sql};

    /// Queries against a real PostgreSQL, in a schema that is dropped afterwards.
    #[test]
    fn stores_changes_and_removes_an_item() {
        mote_pg::test::run(async |schema| {
            let mut db = schema.connect().await?;
            pg::migrate(&mut db, crate::db::MIGRATIONS).await?;
            let mut id = 0;
            sql::create(&mut db, "a", false, |item| id = item.id).await?;
            sql::update(&mut db, id, "b", true, |_| {}).await?;
            let found = sql::get(&mut db, id, |item| assert!(item.title == "b" && item.done)).await?;
            assert_eq!(found, 1);
            assert_eq!(sql::delete(&mut db, id, |_| {}).await?, 1);
            assert_eq!(sql::list(&mut db, |_| {}).await?, 0);
            Ok(())
        });
    }

    #[test]
    fn accepts_a_titled_item_only() {
        assert!(input(br#"{"title":"a"}"#).is_some_and(|i| i.title == "a" && !i.done));
        assert!(input(br#"{"title":"a","done":true}"#).is_some_and(|i| i.done));
        let long = format!(r#"{{"title":"{}"}}"#, "x".repeat(201));
        for bad in [
            "",
            "{}",
            r#"{"title":" "}"#,
            r#"{"title":1}"#,
            r#"{"title":"a","x":1}"#,
            r#"{"title":"\u0000"}"#,
            long.as_str(),
        ] {
            assert!(input(bad.as_bytes()).is_none(), "{bad}");
        }
    }
}
