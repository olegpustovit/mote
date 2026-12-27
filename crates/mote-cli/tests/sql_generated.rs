//! Compiles and exercises the generated forms from the SQL example app.
#[path = "../../../docs/examples/app/src/db.rs"]
mod db;

use db::notes;
use mote_pg as pg;

#[test]
fn generated_statements_commit_in_a_pipe() {
    pg::test::run(async |schema| {
        pg::configure(schema.url().to_owned().leak(), 2);
        let mut db = pg::get().await?;
        pg::migrate(&mut db, db::MIGRATIONS).await?;
        let tx = db.transaction().await?;
        tx.commit_with(|p| {
            let body = String::from("copied when queued");
            notes::store_pipe(p, "first", Some(&body))?;
            notes::store_pipe(p, "second", None)
        }).await?;

        let tx = db.transaction().await?;
        let error = tx.commit_with(|p| {
            notes::store_pipe(p, "rolled back", None)?;
            notes::store_pipe(p, "first", None)
        }).await.unwrap_err();
        assert_eq!(error.sqlstate(), Some("23505"));
        drop(db);
        let mut db = schema.connect().await?;

        let mut p = db.pipe()?;
        notes::store_pipe(&mut p, "third", None)?;
        p.query("SELECT 7::bigint", &[])?;
        let mut result = None;
        p.run(|i, mut row| result = Some((i, row.int8().unwrap()))).await?;
        assert_eq!(result, Some((1, Some(7))));

        let mut saved = Vec::new();
        notes::page(&mut db, None, 20, |row| saved.push((row.title.to_owned(), row.body.map(str::to_owned)))).await?;
        assert_eq!(saved, [("third".into(), None), ("second".into(), None), ("first".into(), Some("copied when queued".into()))]);
        Ok(())
    });
}

#[test]
fn generated_text_arrays_keep_empty_arrays_and_reject_null_elements() {
    pg::test::run(async |schema| {
        let mut db = schema.connect().await?;
        let mut json = Vec::new();
        db::arrays::tags(&mut db, false, &["a,\n\"", "NULL", ""], None, |row| {
            assert_eq!(row.tags, ["a,\n\"", "NULL", ""]);
            assert_eq!(row.maybe, None);
            row.write_json(&mut json);
        }).await?;
        assert_eq!(json, br#"{"tags":["a,\n\"","NULL",""],"maybe":null}"#);
        json.clear();
        db::arrays::tags(&mut db, false, &[], Some(&[]), |row| {
            assert_eq!(row.tags, Vec::<String>::new());
            assert_eq!(row.maybe, Some(Vec::new()));
            row.write_json(&mut json);
        }).await?;
        assert_eq!(json, br#"{"tags":[],"maybe":[]}"#);
        let e = db::arrays::tags(&mut db, true, &[], None, |_| panic!("a row with a NULL element was accepted")).await.unwrap_err();
        assert!(e.to_string().contains("NULL element in text[]"), "{e}");
        Ok(())
    });
}
