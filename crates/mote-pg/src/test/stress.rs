use crate::{Pg, migrate, rt};
use super::{Schema, database_url, fixture, run};
use std::{cell::Cell, rc::Rc};

#[test]
#[ignore = "creates 100 large PostgreSQL schemas on 24 concurrent workers"]
fn large_schemas_stay_below_the_lock_budget() {
    run(async |outer| {
        let ddl = Rc::new((0..50).map(|id| format!(
            "CREATE TABLE t{id} (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, message text); CREATE INDEX ON t{id} (message);"
        )).collect::<String>());
        let finished = Rc::new(Cell::new(0));
        let failed = Rc::new(Cell::new(0));
        let mut monitor = outer.connect().await?;
        let mut peak = 0;
        for worker in 0..24 {
            let (ddl, finished, failed) = (ddl.clone(), finished.clone(), failed.clone());
            rt::spawn(async move {
                for n in (worker..100).step_by(24) {
                    let result = async {
                        let schema = Schema::create(&database_url()).await?;
                        let mut pg = Pg::connect(schema.url()).await?;
                        let load = if n % 2 == 0 { migrate(&mut pg, &[(1, &ddl)]).await.map(drop) }
                            else { fixture(&mut pg, &ddl).await };
                        drop(pg);
                        let cleanup = schema.drop_schema().await;
                        load.and(cleanup)
                    }.await;
                    if let Err(e) = result { eprintln!("schema {n}: {e}"); failed.set(failed.get() + 1); }
                    finished.set(finished.get() + 1);
                }
            });
        }
        while finished.get() < 100 {
            monitor.query("SELECT count(*) FROM pg_catalog.pg_locks WHERE NOT fastpath
                AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
                &[], |mut row| peak = peak.max(row.int8().unwrap().unwrap())).await?;
        }
        eprintln!("peak non-fast-path pg_locks: {peak}");
        assert_eq!(failed.get(), 0);
        assert!(peak < 3200, "peak {peak} exceeds half the default nominal budget");
        Ok(())
    });
}
