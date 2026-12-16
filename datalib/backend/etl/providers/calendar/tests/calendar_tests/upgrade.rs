//! The rungs of `schema_raw::LADDER`, on stores an older build wrote.
//!
//! Rung 1, on a store from before it: one
//! with a `dav_unstored` table of objects it could not store, and no
//! `listed_dav_resources` listing of what the server had. Opened under this
//! build, it lists in `listed_dav_resources` every object it holds from a
//! server, held at its etag, and owes the objects `dav_unstored` named.

use datalib_etl::bulk::bulk_upsert_in_tx;
use datalib_etl::doltlite_raw as dr;
use datalib_etl_calendar::ingest::schema_raw::{full_ddl, CalendarRow, IcsObjectRow};
use datalib_etl_calendar::ingest::{db_path_for, RawDb};
use datalib_etl_web::dav::state;
use datalib_sql::{test_sql, Sql};

const OLD_UNSTORED_DDL: &str = "CREATE TABLE IF NOT EXISTS dav_unstored (
    collection TEXT NOT NULL, href TEXT NOT NULL, detail TEXT NOT NULL,
    PRIMARY KEY (collection, href))";

const ICS: &str =
    "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:tng-staff\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

async fn strings(pool: &sqlx::SqlitePool, sql: Sql) -> Vec<String> {
    sql.query_scalar::<String>().fetch_all(pool).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_from_before_the_listing_opens_holding_what_it_had_and_owing_the_rest() {
    let d = tempfile::tempdir().unwrap();
    let path = db_path_for(d.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    {
        let mut ddl: Vec<String> = full_ddl()
            .into_iter()
            .filter(|d| !d.contains("listed_dav_resources"))
            .collect();
        ddl.push(OLD_UNSTORED_DDL.to_string());
        let ddl: Vec<&str> = ddl.iter().map(String::as_str).collect();
        let pool = dr::open(&path, &ddl).await.unwrap();
        let now = datalib_time::IsoOffsetTimestamp::now_local();
        let mut tx = pool.begin().await.unwrap();
        bulk_upsert_in_tx(
            &mut tx,
            &[
                IcsObjectRow::new(
                    "bridge",
                    "tng-staff",
                    Some("/c/bridge/staff.ics".into()),
                    Some("\"s1\"".into()),
                    ICS,
                ),
                // An `.ics` file's event: an href but no etag.
                IcsObjectRow::new("Bridge", "tng-riker", Some("Bridge.ics".into()), None, ICS),
            ],
            &now,
        )
        .await
        .unwrap();
        test_sql!("INSERT INTO dav_unstored (collection, href, detail) VALUES (?, ?, ?)")
            .query()
            .bind("bridge")
            .bind("/c/bridge/reception.ics")
            .bind("the calendar listed this object, but did not return it when asked")
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        dr::commit_run(&pool, "an earlier build").await.unwrap();
        pool.close().await;
    }

    let db = RawDb::open(&path).await.expect("the rung carries it");
    let pool = db.pool();
    let listed: Vec<(String, String, Option<String>)> =
        test_sql!("SELECT collection, href, version FROM listed_dav_resources ORDER BY href")
            .query_as()
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(
        listed,
        [
            ("bridge".into(), "/c/bridge/reception.ics".into(), None),
            (
                "bridge".into(),
                "/c/bridge/staff.ics".into(),
                Some("\"s1\"".into())
            ),
        ],
        "a server's objects are listed; a file's is not"
    );
    let held: Vec<(String, bool, Option<String>)> = test_sql!(
        "SELECT id, fetched_at_utc IS NOT NULL, held_version \
         FROM listed_dav_resources_bookkeeping ORDER BY id"
    )
    .query_as()
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(
        held,
        [
            (
                state::resource_id("bridge", "/c/bridge/reception.ics"),
                false,
                None
            ),
            (
                state::resource_id("bridge", "/c/bridge/staff.ics"),
                true,
                Some("\"s1\"".into())
            ),
        ]
    );
    let owed: Vec<String> = state::owed(pool, "bridge")
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.href)
        .collect();
    assert_eq!(owed, ["/c/bridge/reception.ics"]);
    assert!(strings(
        pool,
        test_sql!("SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'dav_unstored'")
    )
    .await
    .is_empty());
    assert_eq!(
        strings(
            pool,
            test_sql!("SELECT value FROM _datalib_meta WHERE key = 'schema_version'")
        )
        .await,
        [datalib_etl_calendar::ingest::schema_raw::LADDER
            .len()
            .to_string()]
    );
    db.close().await;
}

/// Earlier builds dropped the confirmed occurrences of a cancelled
/// series, and a sync token never names them again. Rung 4 clears every
/// Google calendar's token, so the next run lists it whole; a CalDAV
/// calendar keeps its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_google_calendar_is_listed_whole_once_after_the_fourth_rung() {
    let d = tempfile::tempdir().unwrap();
    let path = db_path_for(d.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let calendar = |id: &str, account: &str| CalendarRow {
        id: id.into(),
        account_id: account.into(),
        ..Default::default()
    };
    let db = RawDb::open(&path).await.unwrap();
    db.upsert_calendars(
        &[
            calendar("picard@enterprise.test", "google"),
            calendar("bridge", "caldav.enterprise.test"),
        ],
        &datalib_time::IsoOffsetTimestamp::now_local(),
    )
    .await
    .unwrap();
    let mut tx = db.pool().begin().await.unwrap();
    for id in ["picard@enterprise.test", "bridge"] {
        RawDb::set_sync_token(&mut tx, id, Some("tok"))
            .await
            .unwrap();
    }
    test_sql!("UPDATE _datalib_meta SET value = '3' WHERE key = 'schema_version'")
        .query()
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    dr::commit_run(db.pool(), "an earlier build").await.unwrap();
    db.close().await;

    let db = RawDb::open(&path).await.unwrap();
    assert_eq!(db.sync_token("picard@enterprise.test").await.unwrap(), None);
    assert_eq!(
        db.sync_token("bridge").await.unwrap().as_deref(),
        Some("tok")
    );
    // The token the whole listing leaves is kept: the rung runs once.
    let mut tx = db.pool().begin().await.unwrap();
    RawDb::set_sync_token(&mut tx, "picard@enterprise.test", Some("next"))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    dr::commit_run(db.pool(), "a whole listing").await.unwrap();
    db.close().await;
    let db = RawDb::open(&path).await.unwrap();
    assert_eq!(
        db.sync_token("picard@enterprise.test")
            .await
            .unwrap()
            .as_deref(),
        Some("next")
    );
    db.close().await;
}
