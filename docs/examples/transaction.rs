//! Roll back an early return and propagate a failed PostgreSQL statement.
use mote_pg::{self as pg, Error, Param, Pg};

async fn add(db: &mut Pg, id: i64, publish: bool) -> Result<bool, Error> {
    let mut tx = db.transaction().await?;
    tx.query("INSERT INTO items VALUES ($1)", &[Param::Int8(id)], |_| {}).await?;
    if !publish {
        tx.rollback().await?;
        return Ok(false);
    }
    // A statement error returns through ? and drops the unfinished transaction.
    tx.query("INSERT INTO published VALUES ($1)", &[Param::Int8(id)], |_| {}).await?;
    tx.commit().await?;
    Ok(true)
}

#[test]
fn only_the_committed_item_remains() {
    pg::test::run(async |schema| {
        let mut db = schema.connect().await?;
        db.batch("CREATE TABLE items (id bigint PRIMARY KEY); CREATE TABLE published (id bigint PRIMARY KEY); INSERT INTO published VALUES (2)").await?;
        assert!(!add(&mut db, 1, false).await?);
        assert!(add(&mut db, 2, true).await.is_err());
        // A dropped transaction can close its Pg connection. Get another before reading.
        let mut db = schema.connect().await?;
        assert!(add(&mut db, 3, true).await?);
        let mut ids = Vec::new();
        db.query("SELECT id FROM items ORDER BY id", &[], |mut row| ids.push(row.int8().unwrap().unwrap())).await?;
        assert_eq!(ids, [3]);
        Ok(())
    });
}
