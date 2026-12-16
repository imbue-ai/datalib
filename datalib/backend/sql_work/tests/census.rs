//! The census on a real store: each statement is recorded once however often
//! it runs, a scan of three rows as scanned and a lookup by index as not. The
//! census folder is read from the environment once, as a step reads it, so
//! the test runs again as a child of itself with the folder set on the
//! child's command.

use std::path::Path;

use datalib_sql::test_sql;
use sqlx::sqlite::SqlitePoolOptions;

fn recorded(dir: &Path) -> Vec<serde_json::Value> {
    std::fs::read_dir(dir)
        .unwrap()
        .flat_map(|f| {
            std::fs::read_to_string(f.unwrap().path())
                .unwrap()
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect::<Vec<_>>()
        })
        .collect()
}

const TEST: &str = "each_statement_is_recorded_once_with_whether_it_scanned";

#[test]
fn each_statement_is_recorded_once_with_whether_it_scanned() {
    if let Some(census) = std::env::var_os(datalib_sql_work::CENSUS_ENV) {
        let census = std::path::PathBuf::from(census);
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(recorded_with_census(&census));
        return;
    }
    let census = tempfile::tempdir().unwrap();
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST, "--nocapture", "--test-threads=1"])
        .env(datalib_sql_work::CENSUS_ENV, census.path())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&child.stdout);
    assert!(
        child.status.success(),
        "{said}{}",
        String::from_utf8_lossy(&child.stderr)
    );
    // A filter that matches nothing passes too.
    assert!(said.contains("1 passed"), "the child ran no test: {said}");
}

async fn recorded_with_census(census: &Path) {
    datalib_sql_work::install();

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.doltlite_db");
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect_with(datalib_sqlite_open::file(&path).create_if_missing(true))
        .await
        .unwrap();
    for sql in [
        test_sql!("CREATE TABLE t (k INTEGER PRIMARY KEY, v TEXT)"),
        test_sql!("INSERT INTO t VALUES (1, 'a'), (2, 'b'), (3, 'c')"),
    ] {
        sql.query().execute(&pool).await.unwrap();
    }
    let scan = test_sql!("SELECT k FROM t WHERE v = ?");
    let lookup = test_sql!("SELECT v FROM t WHERE k = ?");
    for _ in 0..2 {
        let k: i64 = scan
            .query_scalar()
            .bind("c")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(k, 3);
        let v: String = lookup
            .query_scalar()
            .bind(3)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(v, "c");
    }
    pool.close().await;

    let rows = recorded(census);
    let of = |sql: &str| -> Vec<&serde_json::Value> {
        rows.iter().filter(|r| r["statement"] == sql).collect()
    };
    let scans = of(scan.as_str());
    assert_eq!(scans.len(), 1, "{rows:#?}");
    assert_eq!(scans[0]["scanned"], true, "{rows:#?}");
    let lookups = of(lookup.as_str());
    assert_eq!(lookups.len(), 1, "{rows:#?}");
    assert_eq!(lookups[0]["scanned"], false, "{rows:#?}");
    let file = scans[0]["file"].as_str().unwrap();
    assert!(file.ends_with("store.doltlite_db"), "{file}");
}
