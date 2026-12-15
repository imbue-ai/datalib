//! What the store keeps for good outlives a schema change. A table that
//! is recreated, or that appears in a store that had others, clears the
//! store-wide cursors (`etl/README.md` §"The migration ladder"); the
//! window a first run chose and the record of the one-time FIT repair
//! are not cursors, and were lost with them.

use datalib_etl_garmin::ingest::daily_path;
use datalib_sql::{test_sql, Sql};

use crate::prune_gate::{status, Account, TODAY};

const DISPLAY_NAME: &str = "jean-luc.picard";

/// An upgrade whose DDL no longer matches an empty `garmin_devices`:
/// the next open recreates it.
async fn recreate_a_table(a: &Account) {
    a.exec(test_sql!("DELETE FROM garmin_devices")).await;
    a.exec(test_sql!(
        "ALTER TABLE garmin_devices ADD COLUMN retired INTEGER NULL"
    ))
    .await;
}

/// `the_default_window_stays_where_the_first_run_put_it`, with a table
/// recreated between the runs. The window moved to a year before the
/// later run, so the failed first day fell out of it and was never
/// asked for again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_default_window_stays_put_when_a_table_is_recreated() {
    let mut a = Account::tng();
    let first_day = "2369-04-03";
    let first_run =
        datalib_time::parse_day(first_day).unwrap() + jiff::SignedDuration::from_hours(24 * 365);
    a.spec["since"] = first_day.into();
    a.resynthesize();
    a.api.since = None;
    a.api.until = Some(datalib_time::format_day(TODAY));
    a.api.metrics = Some(vec!["sleep".into()]);
    a.answer(
        &daily_path("sleep", DISPLAY_NAME, first_day),
        status(500, "upstream fell over"),
    );
    let s1 = a.run_on(first_run).await;
    assert_eq!(s1.errors, 1, "{}", s1.line());

    recreate_a_table(&a).await;
    a.resynthesize();
    let s2 = a
        .run_on(first_run + jiff::SignedDuration::from_hours(24 * 3))
        .await;
    assert_eq!(s2.errors, 0, "{}", s2.line());
    assert_eq!(
        a.count(test_sql!(
            "SELECT COUNT(*) FROM garmin_daily_bookkeeping \
             WHERE id = 'sleep#2369-04-03' AND last_error IS NULL AND fetched_at_utc IS NOT NULL"
        ))
        .await,
        1,
        "the failed first day is still in the window, and was fetched again"
    );
}

const SHARE_THE_RIDES_FIT: Sql = test_sql!(
    "UPDATE garmin_activity_files SET blake3 = \
     (SELECT blake3 FROM garmin_activity_files WHERE owner_id = '17010414002')"
);

/// Two activities that share a FIT after the repair really share it.
/// Repairing again after a table was recreated fetched both again, and
/// would after every later schema change.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repaired_store_is_not_repaired_again_when_a_table_is_recreated() {
    let a = Account::tng();
    let s = a.run().await;
    assert_eq!(s.activity_files, 2, "{}", s.line());

    a.exec(SHARE_THE_RIDES_FIT).await;
    recreate_a_table(&a).await;
    let s = a.run().await;
    assert_eq!(s.errors, 0, "{}", s.line());
    assert_eq!(
        s.activity_files,
        0,
        "the repair ran once, before the table was recreated: {}",
        s.line()
    );
}
