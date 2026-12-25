//! Migrations, queries, a transaction, a unique violation and notifications.
use mote_pg::{self as pg, Error, Feed, Param};

const MIGRATIONS: &[(i64, &str)] = &[(
    1,
    "CREATE TABLE products (
        id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        name text NOT NULL CONSTRAINT products_name_key UNIQUE,
        price numeric(10, 2) NOT NULL,
        sold_from date
    )",
)];

/// What the caller can act on; everything else is a server error.
#[derive(Debug, PartialEq)]
enum Added {
    Id(i64),
    NameTaken,
}

async fn add(name: &str, price: &str) -> Result<Added, Error> {
    let mut db = pg::get().await?;
    let mut tx = db.transaction().await?;
    let mut id = 0;
    // The statement must be a &'static str: it is prepared once per connection.
    let inserted = tx
        .query(
            "INSERT INTO products (name, price) VALUES ($1, $2) RETURNING id",
            &[Param::Text(name), Param::Numeric(price)],
            // One accessor per column, in order. NULL is None; the wrong accessor is an error.
            |mut row| id = row.int8().ok().flatten().unwrap_or_default(),
        )
        .await;
    match inserted {
        Ok(_) => {
            tx.notify("changes", &id.to_string()).await?; // sent at commit
            tx.commit().await?;
            Ok(Added::Id(id))
        }
        // Answer 409. Rolling back keeps the connection; dropping the transaction would close it.
        Err(e) if e.constraint() == Some("products_name_key") => {
            tx.rollback().await?;
            Ok(Added::NameTaken)
        }
        Err(e) => Err(e),
    }
}

async fn names_below(price: &str) -> Result<Vec<String>, Error> {
    let mut names = Vec::new();
    let mut read = Ok(());
    pg::get()
        .await?
        .query("SELECT name, price FROM products WHERE price < $1 ORDER BY name", &[Param::Numeric(price)], |mut row| {
            // The row borrows the connection's buffer: copy what must outlive the callback.
            let columns = (|| Ok::<_, std::io::Error>((row.text()?, row.numeric()?)))();
            match columns {
                Ok((Some(name), Some(price))) => names.push(format!("{name} {price}")),
                Ok(_) => {}
                Err(e) => read = Err(e),
            }
        })
        .await?;
    read?;
    Ok(names)
}

#[test]
fn example() {
    pg::test::run(async |schema| {
        // An app calls these once at startup, with its database URL.
        pg::configure(schema.url().to_owned().leak(), 2);
        pg::migrate(&mut *pg::get().await?, MIGRATIONS).await?;
        // One per thread. It listens while it has a subscriber, on a connection of its own.
        let mut changes = Feed::new("changes").subscribe();
        assert_eq!(changes.next().await.as_deref(), Some("")); // listening: load now

        let Added::Id(id) = add("tea", "4.50").await? else { panic!("expected a new product") };
        assert_eq!(add("tea", "9.00").await?, Added::NameTaken);
        assert_eq!(names_below("5").await?, ["tea 4.50"]);
        assert_eq!(changes.next().await.as_deref(), Some(id.to_string().as_str()));

        let error = pg::get().await?.batch("SELECT nothing").await.unwrap_err();
        assert_eq!((error.sqlstate(), error.position()), (Some("42703"), Some(8)));
        Ok(())
    });
}
