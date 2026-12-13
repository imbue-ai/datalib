//! What SQLite's planner does with a search's statements, and the limits
//! a long one reaches, as docs/dev/search.md states them: one test each, so a new SQLite that moves
//! one says which. Most on a table of their own, in a grid index's file.

use sqlx::sqlite::SqlitePool;

use crate::dolt_backend_integration::{explain, unique_db_path, writer};
use datalib_sql::{test_sql, test_sql_id, Sql};

const BY_SOURCE: &str = "CREATE INDEX by_source ON t (source, stamp, flag, id)";
const BY_CHANNEL: &str = "CREATE INDEX by_channel ON t (channel, stamp, flag, id)";

const GROUPED: &str =
    "SELECT author, count(*) FROM t WHERE source = 'a' AND channel = 'b' GROUP BY 1";

async fn table(indexes: &[&str]) -> SqlitePool {
    let root = unique_db_path().parent().unwrap().to_path_buf();
    let db = writer(&root).await;
    run(
        &db,
        "CREATE TABLE t (id TEXT NOT NULL PRIMARY KEY, source, channel, flag, stamp, author)",
    )
    .await;
    for ddl in indexes {
        run(&db, ddl).await;
    }
    db
}

/// The grid's own tables as SQLite plans them with nothing said of them.
async fn unranked() -> SqlitePool {
    let db = table(&[]).await;
    run(&db, "DELETE FROM sqlite_stat1").await;
    run(&db, "ANALYZE sqlite_schema").await;
    db
}

async fn run(db: &SqlitePool, sql: &str) {
    Sql::dynamic(test_sql_id!(), sql)
        .query()
        .execute(db)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// A thousand rows in twenty sources, fifty each; a tenth of them in ten
/// channels, ten each, and the rest in none.
async fn fill(db: &SqlitePool) {
    run(
        db,
        "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 999) \
         INSERT INTO t (id, source, channel, flag, stamp) \
         SELECT i, 's' || (i % 20), CASE WHEN i % 10 = 0 THEN 'c' || (i / 100) END, i % 2, i FROM n",
    )
    .await;
}

async fn starts_at(db: &SqlitePool, sql: &str) -> String {
    let plan = explain(db, sql, &[]).await;
    plan.iter()
        .find(|d| d.starts_with("SEARCH t "))
        .and_then(|d| d.split("INDEX ").nth(1)?.split_whitespace().next())
        .unwrap_or_else(|| panic!("no index of t: {plan:?}"))
        .to_string()
}

#[tokio::test]
async fn with_no_statistics_two_equalities_tie_and_the_order_of_the_indexes_decides() {
    let source_first = table(&[BY_SOURCE, BY_CHANNEL]).await;
    let channel_first = table(&[BY_CHANNEL, BY_SOURCE]).await;
    assert_ne!(
        starts_at(&source_first, GROUPED).await,
        starts_at(&channel_first, GROUPED).await
    );
}

#[tokio::test]
async fn a_likelihood_on_one_equality_makes_the_other_the_start() {
    let weighed = GROUPED.replace("source = 'a'", "likelihood(source = 'a', 0.1)");
    for indexes in [[BY_SOURCE, BY_CHANNEL], [BY_CHANNEL, BY_SOURCE]] {
        let db = table(&indexes).await;
        assert_eq!(starts_at(&db, &weighed).await, "by_channel");
    }
}

/// So a key most rows leave empty is rated wider than a source, and the
/// search starts at the source.
#[tokio::test]
async fn analyze_counts_the_rows_with_no_value_as_one_value() {
    let db = table(&[BY_CHANNEL, BY_SOURCE]).await;
    fill(&db).await;
    run(&db, "ANALYZE t").await;
    let per_value = |index: &'static str| {
        let db = db.clone();
        async move {
            let stat: String = test_sql!("SELECT stat FROM sqlite_stat1 WHERE idx = ?")
                .query_scalar()
                .bind(index)
                .fetch_one(&db)
                .await
                .unwrap();
            let second = stat.split(' ').nth(1).unwrap();
            second.parse::<i64>().unwrap()
        }
    };
    assert_eq!(per_value("by_source").await, 50);
    assert_eq!(
        per_value("by_channel").await,
        91,
        "ten rows, or none at all"
    );
    assert_eq!(starts_at(&db, GROUPED).await, "by_source");
}

/// With `STAT4` the planner would look at the value bound, and tell a big
/// source from a small one.
#[tokio::test]
async fn our_sqlite_keeps_only_an_average_per_column() {
    let db = table(&[]).await;
    let options: Vec<String> = test_sql!("PRAGMA compile_options")
        .query_scalar()
        .fetch_all(&db)
        .await
        .unwrap();
    assert!(!options.iter().any(|o| o.contains("STAT4")), "{options:?}");
}

/// Statistics are rows of a table we may write. The planner believes them
/// over the table itself, so an empty store plans as a full one does.
#[tokio::test]
async fn declared_statistics_are_believed_whatever_the_table_holds() {
    for full in [false, true] {
        for indexes in [[BY_SOURCE, BY_CHANNEL], [BY_CHANNEL, BY_SOURCE]] {
            let db = table(&indexes).await;
            if full {
                fill(&db).await;
            }
            run(&db, "ANALYZE sqlite_schema").await;
            run(
                &db,
                "INSERT INTO sqlite_stat1 (tbl, idx, stat) VALUES \
                 ('t', 'by_source', '1000000 10000 2 2 1'), \
                 ('t', 'by_channel', '1000000 100 2 2 1')",
            )
            .await;
            run(&db, "ANALYZE sqlite_schema").await;
            assert_eq!(starts_at(&db, GROUPED).await, "by_channel", "full: {full}");
        }
    }
}

#[tokio::test]
async fn an_or_of_two_keys_beside_a_flag_reads_the_flags_index() {
    let db = unranked().await;
    let or = "SELECT uuid FROM datalib_nodes WHERE likelihood(is_document = 1, 0.5) \
         AND (place_uuid = 'a' OR document_uuid IN \
              (SELECT uuid FROM datalib_nodes WHERE uuid = 'a' AND is_document = 1)) \
         ORDER BY touched_at_utc DESC";
    let plan = explain(&db, or, &[]).await;
    let reads_every_document =
        |plan: &[String]| plan.iter().any(|d| d.contains("nodes_by_is_document"));
    assert!(reads_every_document(&plan), "{plan:?}");
    let set = "SELECT uuid FROM datalib_nodes WHERE likelihood(is_document = 1, 0.5) \
         AND rowid IN (SELECT rowid FROM datalib_nodes WHERE place_uuid = 'a' \
              UNION SELECT rowid FROM datalib_nodes WHERE document_uuid IN \
              (SELECT uuid FROM datalib_nodes WHERE uuid = 'a' AND is_document = 1)) \
         ORDER BY touched_at_utc DESC";
    let plan = explain(&db, set, &[]).await;
    assert!(!reads_every_document(&plan), "{plan:?}");
}

/// Every member of one set with every member of the other. A `+` takes the
/// column away from the index, and leaves its set to test.
#[tokio::test]
async fn two_sets_one_index_covers_are_tried_in_pairs() {
    let db = unranked().await;
    let pairs = "SELECT document_uuid FROM datalib_nodes INDEXED BY nodes_by_author \
         WHERE source_id = 'x' AND document_uuid IN (SELECT document_uuid FROM node_filings) \
         AND author_handle IN (SELECT value FROM json_each('[\"a\"]'))";
    let plan = explain(&db, pairs, &[]).await;
    assert!(
        plan[0].ends_with("(author_handle=? AND source_id=? AND document_uuid=?)"),
        "{plan:?}"
    );
    let tested = pairs.replace("AND author_handle IN", "AND +author_handle IN");
    let plan = explain(&db, &tested, &[]).await;
    assert!(plan[0].starts_with("SCAN "), "{plan:?}");
}

const BY_STAMP: &str = "CREATE INDEX by_stamp ON t (stamp)";

async fn answer(db: &SqlitePool, sql: &str) -> Result<i64, String> {
    Sql::dynamic(test_sql_id!(), sql)
        .query_scalar::<i64>()
        .fetch_one(db)
        .await
        .map_err(|e| e.to_string())
}

/// So a statement with one `SELECT` per item of a list, joined by `UNION
/// ALL`, works for a short list and fails for a long one: a places map
/// tile did, with one `SELECT` per range of cells.
#[tokio::test]
async fn one_statement_joins_at_most_500_selects() {
    let db = table(&[]).await;
    let joined = |n: usize| {
        let arms = vec!["SELECT 1 AS one"; n].join(" UNION ALL ");
        format!("SELECT count(*) FROM ({arms})")
    };
    assert_eq!(answer(&db, &joined(500)).await, Ok(500));
    let refused = answer(&db, &joined(501)).await.unwrap_err();
    assert!(
        refused.contains("too many terms in compound SELECT"),
        "{refused}"
    );
}

/// So a filter written as one `OR` per range has a limit too: `place:`,
/// `near:` and `bbox:` write theirs that way, and stay well under it.
#[tokio::test]
async fn one_expression_nests_at_most_1000_deep() {
    let db = table(&[BY_STAMP]).await;
    let ored = |n: i64| {
        let any = (0..n)
            .map(|k| format!("stamp BETWEEN {} AND {}", 2 * k, 2 * k))
            .collect::<Vec<_>>()
            .join(" OR ");
        format!("SELECT count(*) FROM t WHERE {any}")
    };
    assert_eq!(answer(&db, &ored(999)).await, Ok(0));
    let refused = answer(&db, &ored(1000)).await.unwrap_err();
    assert!(
        refused.contains("Expression tree is too large (maximum depth 1000)"),
        "{refused}"
    );
}

/// Ranges bound as one JSON array of `[first, last]` pairs, read as a table
/// of their own and joined first, are one walk of the index each, for any
/// number of them.
#[tokio::test]
async fn ranges_bound_as_one_array_are_each_a_walk_of_the_index() {
    let db = table(&[BY_STAMP]).await;
    fill(&db).await;
    let spans: Vec<[i64; 2]> = (0..5000).map(|k| [2 * k, 2 * k]).collect();
    let spans = serde_json::to_string(&spans).unwrap();
    let sql = "WITH spans(span_first, span_last) AS (\
               SELECT json_extract(value, '$[0]'), json_extract(value, '$[1]') \
               FROM json_each(?)) \
               SELECT count(*) FROM spans CROSS JOIN t WHERE stamp BETWEEN span_first AND span_last";
    let plan = explain(&db, sql, std::slice::from_ref(&spans)).await;
    assert!(
        plan.iter()
            .any(|d| d == "SEARCH t USING COVERING INDEX by_stamp (stamp>? AND stamp<?)"),
        "{plan:?}"
    );
    assert!(plan.iter().all(|d| !d.starts_with("SCAN t")), "{plan:?}");
    let counted = Sql::dynamic(test_sql_id!(), sql)
        .query_scalar::<i64>()
        .bind(spans)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(counted, 500, "the even stamps of 0 to 999");
}
