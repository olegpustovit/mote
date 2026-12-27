//! Calling what `mote sql` generated from `app/src/sql/notes.sql`.
#[path = "app/src/db.rs"]
mod db;

use db::notes;
use mote_pg::{self as pg, Error};

/// Adds a note, then answers with the newest ones as a JSON array.
async fn add_and_list(title: &str) -> Result<Vec<u8>, Error> {
    let mut conn = pg::get().await?;
    let mut id = 0;
    notes::add(&mut conn, title, None, |row| id = row.id).await?;
    let mut out = b"[".to_vec();
    notes::page(&mut conn, None, 20, |row| {
        if out.len() > 1 {
            out.push(b',');
        }
        row.write_json(&mut out);
    })
    .await?;
    out.push(b']');
    Ok(out)
}

#[test]
fn example() {
    pg::test::run(async |schema| {
        pg::configure(schema.url().to_owned().leak(), 2);
        pg::migrate(&mut *pg::get().await?, db::MIGRATIONS).await?;
        let json = String::from_utf8(add_and_list("first").await?).unwrap();
        assert!(json.starts_with(r#"[{"id":1,"title":"first","body":null,"created_at":""#), "{json}");
        Ok(())
    });
}

#[test]
fn timestamps_are_ordered() {
    fn ordered<T: Copy + Ord + std::fmt::Debug>(early: T, late: T) {
        assert_eq!(early, early);
        assert!(early < late);
        assert_eq!(late.cmp(&early), std::cmp::Ordering::Greater);
    }
    ordered(db::Timestamp(-1), db::Timestamp(0));
}
