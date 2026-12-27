//! Keeps `node_descendants` (`datalib_schema::data_nodes::DESCENDANTS_DDL`)
//! true to the rows and filings the index holds, after a write and in its
//! transaction. Only the rows a write touched are walked up again. Only
//! the ones whose ancestors came out different have their descendants
//! walked again too. So a channel whose time moves costs one walk, and a
//! channel moved to another workspace costs one for each row under it.
//! `node_counts` (`datalib_schema::data_nodes::COUNTS_DDL`) is kept in the
//! same follow: a node's `items` is the sum of the `own` of every node it
//! is an ancestor of, so a pair that goes takes its node's `own` from the
//! ancestor and a pair that comes gives it, and a node whose `own` changed
//! gives the difference to each of its ancestors. `bytes`, `searched` and
//! `unembedded` are kept from their own the same way, in the same statements.
//! What search holds of a document is written apart from its rows, by the
//! keyword pass and by its source's `embed`, so each of those notes the
//! documents it wrote and [`count_searched`] counts them again.
//! The two tables are a part of the file of their own (`Part::Descendants`):
//! a build that changes them empties them alone, and the next pass fills
//! them from the rows the index holds ([`fill_when_empty`]).

use anyhow::{Context, Result};
use datalib_sql::sql;
use sqlx::SqliteConnection;

/// The rows one round follows, as the terms take them.
const PART: usize = 10_000;

/// Follow the rows in `touched`: rows written or gone, and documents whose
/// filings were written. A uuid may be named twice, and may be a row inside
/// a document, which has no ancestors of its own.
pub(super) async fn follow(conn: &mut SqliteConnection, touched: &[String]) -> Result<()> {
    start(conn).await?;
    for part in touched.chunks(PART) {
        follow_part(conn, part)
            .await
            .context("place the rows written under their ancestors")?;
    }
    settle_own(conn)
        .await
        .context("count the rows each node written holds")
}

/// Count again what search holds of up to [`PART`] of the documents noted
/// in `search_uncounted`. How many it counted.
pub(super) async fn count_searched(conn: &mut SqliteConnection) -> Result<u64> {
    start(conn).await?;
    let counted = sql!(
        "etl.render.counts.take_uncounted",
        "INSERT INTO temp.counts_candidates (uuid) \
         SELECT document_uuid FROM search_uncounted LIMIT ?"
    )
    .query()
    .bind(PART as i64)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if counted == 0 {
        return Ok(0);
    }
    settle_own(conn).await?;
    sql!(
        "etl.render.counts.forget_counted",
        "DELETE FROM search_uncounted \
          WHERE document_uuid IN (SELECT uuid FROM temp.counts_candidates)"
    )
    .query()
    .execute(&mut *conn)
    .await?;
    Ok(counted)
}

async fn start(conn: &mut SqliteConnection) -> Result<()> {
    create_staging(conn).await?;
    for sql in [
        sql!(
            "etl.render.descendants.empty_walked",
            "DELETE FROM temp.descendants_walked"
        ),
        sql!(
            "etl.render.counts.empty_candidates",
            "DELETE FROM temp.counts_candidates"
        ),
        sql!(
            "etl.render.counts.empty_touched",
            "DELETE FROM temp.counts_touched"
        ),
    ] {
        sql.query().execute(&mut *conn).await?;
    }
    Ok(())
}

/// Fill the table from every row and filing the index holds, when it is
/// empty and they are not: after a build added it or changed its shape.
/// Whether it did.
pub(super) async fn fill_when_empty(
    conn: &mut SqliteConnection,
    filling: impl FnOnce(),
) -> Result<bool> {
    let empty: bool = sql!(
        "etl.render.descendants.is_empty_beside_rows",
        "SELECT NOT EXISTS (SELECT 1 FROM node_descendants) \
            AND EXISTS (SELECT 1 FROM datalib_nodes)"
    )
    .query_scalar()
    .fetch_one(&mut *conn)
    .await?;
    if !empty {
        return Ok(false);
    }
    filling();
    create_staging(conn).await?;
    empty_staging(conn).await?;
    sql!(
        "etl.render.descendants.walk_every_row",
        "INSERT INTO temp.descendants_from (uuid) \
         SELECT uuid FROM datalib_nodes WHERE document_uuid IS NULL OR document_uuid = uuid"
    )
    .query()
    .execute(&mut *conn)
    .await?;
    walk_up(conn).await?;
    sql!(
        "etl.render.descendants.insert_every_row",
        "INSERT INTO node_descendants (ancestor_uuid, node_uuid) \
         SELECT ancestor_uuid, node_uuid FROM temp.descendants_fresh"
    )
    .query()
    .execute(&mut *conn)
    .await?;
    empty_staging(conn).await?;
    sql!(
        "etl.render.counts.own_every_node",
        "INSERT INTO node_counts (node_uuid, own, items, own_bytes, bytes, \
             own_searched, searched, own_unembedded, unembedded) \
         SELECT n.uuid, CASE WHEN n.document_uuid IS NULL THEN 1 ELSE (\
           SELECT count(*) FROM datalib_nodes d INDEXED BY nodes_by_document \
            WHERE d.document_uuid = n.uuid) END, 0, \
           CASE WHEN n.document_uuid IS NULL THEN coalesce(n.size_bytes, 0) ELSE (\
           SELECT coalesce(sum(d.size_bytes), 0) FROM datalib_nodes d INDEXED BY nodes_by_document \
            WHERE d.document_uuid = n.uuid) END, 0, \
           (SELECT count(*) FROM (SELECT 1 FROM search_documents s \
             JOIN search_nodes p INDEXED BY sqlite_autoindex_search_nodes_1 ON p.doc_id = s.doc_id \
            WHERE s.document_uuid = n.uuid AND p.order_key IS NOT NULL GROUP BY p.uuid)), 0, \
           (SELECT count(*) FROM (SELECT 1 FROM search_documents s \
             JOIN search_nodes p INDEXED BY search_nodes_not_embedded ON p.doc_id = s.doc_id \
            WHERE s.document_uuid = n.uuid AND p.order_key IS NOT NULL AND p.embedded = 0 GROUP BY p.uuid)), 0 \
           FROM datalib_nodes n \
          WHERE n.document_uuid IS NULL OR n.document_uuid = n.uuid"
    )
    .query()
    .execute(&mut *conn)
    .await?;
    sql!(
        "etl.render.counts.items_every_node",
        "INSERT INTO node_counts (node_uuid, own, items, own_bytes, bytes, \
             own_searched, searched, own_unembedded, unembedded) \
         SELECT a.ancestor_uuid, 0, sum(c.own), 0, sum(c.own_bytes), \
                0, sum(c.own_searched), 0, sum(c.own_unembedded) FROM node_descendants a \
           JOIN node_counts c ON c.node_uuid = a.node_uuid \
          WHERE true GROUP BY a.ancestor_uuid \
         ON CONFLICT (node_uuid) DO UPDATE SET items = excluded.items, bytes = excluded.bytes, \
             searched = excluded.searched, unembedded = excluded.unembedded"
    )
    .query()
    .execute(&mut *conn)
    .await?;
    Ok(true)
}

async fn create_staging(conn: &mut SqliteConnection) -> Result<()> {
    for sql in [
        sql!(
            "etl.render.descendants.create_from",
            "CREATE TEMP TABLE IF NOT EXISTS descendants_from (uuid TEXT PRIMARY KEY) WITHOUT ROWID"
        ),
        sql!(
            "etl.render.descendants.create_touched",
            "CREATE TEMP TABLE IF NOT EXISTS descendants_touched (uuid TEXT PRIMARY KEY) WITHOUT ROWID"
        ),
        sql!(
            "etl.render.descendants.create_fresh",
            "CREATE TEMP TABLE IF NOT EXISTS descendants_fresh (node_uuid TEXT NOT NULL, \
             ancestor_uuid TEXT NOT NULL, PRIMARY KEY (node_uuid, ancestor_uuid)) WITHOUT ROWID"
        ),
        sql!(
            "etl.render.descendants.create_redo",
            "CREATE TEMP TABLE IF NOT EXISTS descendants_redo (uuid TEXT PRIMARY KEY) WITHOUT ROWID"
        ),
        // The rows this follow has walked up: every row is written before
        // it starts, so what one part walked, a later part has no need to.
        sql!(
            "etl.render.descendants.create_walked",
            "CREATE TEMP TABLE IF NOT EXISTS descendants_walked (uuid TEXT PRIMARY KEY) WITHOUT ROWID"
        ),
        // The nodes whose `own` may have changed: those written or gone,
        // and the documents of the rows written.
        sql!(
            "etl.render.counts.create_candidates",
            "CREATE TEMP TABLE IF NOT EXISTS counts_candidates (uuid TEXT PRIMARY KEY) WITHOUT ROWID"
        ),
        // The nodes whose `items` went down: one that comes to hold
        // nothing, and has no row, goes.
        sql!(
            "etl.render.counts.create_touched",
            "CREATE TEMP TABLE IF NOT EXISTS counts_touched (uuid TEXT PRIMARY KEY) WITHOUT ROWID"
        ),
        sql!(
            "etl.render.counts.create_own",
            "CREATE TEMP TABLE IF NOT EXISTS counts_own (uuid TEXT PRIMARY KEY, \
             was INTEGER NOT NULL, now INTEGER NOT NULL, \
             was_bytes INTEGER NOT NULL, now_bytes INTEGER NOT NULL, \
             was_searched INTEGER NOT NULL, now_searched INTEGER NOT NULL, \
             was_unembedded INTEGER NOT NULL, now_unembedded INTEGER NOT NULL) WITHOUT ROWID"
        ),
    ] {
        sql.query().execute(&mut *conn).await?;
    }
    Ok(())
}

async fn empty_staging(conn: &mut SqliteConnection) -> Result<()> {
    for sql in [
        sql!(
            "etl.render.descendants.empty_from",
            "DELETE FROM temp.descendants_from"
        ),
        sql!(
            "etl.render.descendants.empty_touched",
            "DELETE FROM temp.descendants_touched"
        ),
        sql!(
            "etl.render.descendants.empty_fresh",
            "DELETE FROM temp.descendants_fresh"
        ),
        sql!(
            "etl.render.descendants.empty_redo",
            "DELETE FROM temp.descendants_redo"
        ),
    ] {
        sql.query().execute(&mut *conn).await?;
    }
    Ok(())
}

async fn follow_part(conn: &mut SqliteConnection, touched: &[String]) -> Result<()> {
    empty_staging(conn).await?;
    sql!(
        "etl.render.descendants.stage_touched",
        "INSERT OR IGNORE INTO temp.descendants_touched (uuid) SELECT value FROM json_each(?)"
    )
    .query()
    .bind(serde_json::to_string(touched)?)
    .execute(&mut *conn)
    .await?;
    sql!(
        "etl.render.descendants.walk_touched",
        "INSERT INTO temp.descendants_from (uuid) SELECT uuid FROM temp.descendants_touched"
    )
    .query()
    .execute(&mut *conn)
    .await?;
    walk_up(conn).await?;
    note_walked(conn).await?;
    sql!(
        "etl.render.counts.stage_candidates",
        "INSERT OR IGNORE INTO temp.counts_candidates (uuid) \
         SELECT uuid FROM temp.descendants_touched \
         UNION SELECT n.document_uuid FROM datalib_nodes n \
           INDEXED BY sqlite_autoindex_datalib_nodes_1 \
          WHERE n.uuid IN (SELECT uuid FROM temp.descendants_touched) \
            AND n.document_uuid IS NOT NULL"
    )
    .query()
    .execute(&mut *conn)
    .await?;
    // A touched row whose pairs came out other than those held: it moved,
    // went, or is new, and what is under it moved with it.
    sql!(
        "etl.render.descendants.find_moved",
        "INSERT OR IGNORE INTO temp.descendants_redo (uuid) \
         SELECT node_uuid FROM (\
           SELECT node_uuid, ancestor_uuid FROM temp.descendants_fresh \
           EXCEPT SELECT a.node_uuid, a.ancestor_uuid \
             FROM node_descendants a INDEXED BY node_descendants_by_node \
            WHERE a.node_uuid IN (SELECT uuid FROM temp.descendants_touched)) \
         UNION SELECT node_uuid FROM (\
           SELECT a.node_uuid, a.ancestor_uuid \
             FROM node_descendants a INDEXED BY node_descendants_by_node \
            WHERE a.node_uuid IN (SELECT uuid FROM temp.descendants_touched) \
           EXCEPT SELECT node_uuid, ancestor_uuid FROM temp.descendants_fresh)"
    )
    .query()
    .execute(&mut *conn)
    .await?;
    sql!(
        "etl.render.descendants.empty_from_again",
        "DELETE FROM temp.descendants_from"
    )
    .query()
    .execute(&mut *conn)
    .await?;
    let below = sql!(
        "etl.render.descendants.stage_below_moved",
        "INSERT OR IGNORE INTO temp.descendants_from (uuid) \
         SELECT a.node_uuid FROM node_descendants a \
          WHERE a.ancestor_uuid IN (SELECT uuid FROM temp.descendants_redo) \
            AND a.node_uuid NOT IN (SELECT uuid FROM temp.descendants_walked)"
    )
    .query()
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if below > 0 {
        walk_up(conn).await?;
        note_walked(conn).await?;
        sql!(
            "etl.render.descendants.redo_below_moved",
            "INSERT OR IGNORE INTO temp.descendants_redo (uuid) SELECT uuid FROM temp.descendants_from"
        )
        .query()
        .execute(&mut *conn)
        .await?;
    }
    sql!(
        "etl.render.counts.note_moved_from",
        "INSERT OR IGNORE INTO temp.counts_touched (uuid) \
         SELECT a.ancestor_uuid FROM node_descendants a INDEXED BY node_descendants_by_node \
          WHERE a.node_uuid IN (SELECT uuid FROM temp.descendants_redo)"
    )
    .query()
    .execute(&mut *conn)
    .await?;
    sql!(
        "etl.render.counts.take_moved_pairs",
        "INSERT INTO node_counts (node_uuid, own, items, own_bytes, bytes, \
             own_searched, searched, own_unembedded, unembedded) \
         SELECT a.ancestor_uuid, 0, -sum(c.own), 0, -sum(c.own_bytes), \
                0, -sum(c.own_searched), 0, -sum(c.own_unembedded) \
           FROM node_descendants a INDEXED BY node_descendants_by_node \
           JOIN node_counts c ON c.node_uuid = a.node_uuid \
          WHERE a.node_uuid IN (SELECT uuid FROM temp.descendants_redo) \
          GROUP BY a.ancestor_uuid \
         ON CONFLICT (node_uuid) DO UPDATE SET items = items + excluded.items, \
             bytes = bytes + excluded.bytes, searched = searched + excluded.searched, \
             unembedded = unembedded + excluded.unembedded"
    )
    .query()
    .execute(&mut *conn)
    .await?;
    sql!(
        "etl.render.descendants.delete_moved",
        "DELETE FROM node_descendants INDEXED BY node_descendants_by_node \
          WHERE node_uuid IN (SELECT uuid FROM temp.descendants_redo)"
    )
    .query()
    .execute(&mut *conn)
    .await?;
    sql!(
        "etl.render.descendants.insert_moved",
        "INSERT INTO node_descendants (ancestor_uuid, node_uuid) \
         SELECT ancestor_uuid, node_uuid FROM temp.descendants_fresh \
          WHERE node_uuid IN (SELECT uuid FROM temp.descendants_redo)"
    )
    .query()
    .execute(&mut *conn)
    .await?;
    sql!(
        "etl.render.counts.give_moved_pairs",
        "INSERT INTO node_counts (node_uuid, own, items, own_bytes, bytes, \
             own_searched, searched, own_unembedded, unembedded) \
         SELECT a.ancestor_uuid, 0, sum(coalesce(c.own, 0)), 0, sum(coalesce(c.own_bytes, 0)), \
                0, sum(coalesce(c.own_searched, 0)), 0, sum(coalesce(c.own_unembedded, 0)) \
           FROM node_descendants a INDEXED BY node_descendants_by_node \
           LEFT JOIN node_counts c ON c.node_uuid = a.node_uuid \
          WHERE a.node_uuid IN (SELECT uuid FROM temp.descendants_redo) \
          GROUP BY a.ancestor_uuid \
         ON CONFLICT (node_uuid) DO UPDATE SET items = items + excluded.items, \
             bytes = bytes + excluded.bytes, searched = searched + excluded.searched, \
             unembedded = unembedded + excluded.unembedded"
    )
    .query()
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Count again the rows of each candidate that is a node, give each of its
/// ancestors the difference, and drop a node left holding nothing. The
/// `CROSS JOIN` keeps the planner from reading every pair in ancestor order
/// to serve the `GROUP BY`. A document's nodes are counted with `GROUP BY`,
/// not `count(DISTINCT)`, whose steps vary by one with where the rows fall
/// in the index: a test compares them exactly.
async fn settle_own(conn: &mut SqliteConnection) -> Result<()> {
    for sql in [
        sql!("etl.render.counts.empty_own", "DELETE FROM temp.counts_own"),
        sql!(
            "etl.render.counts.count_own",
            "INSERT INTO temp.counts_own (uuid, was, now, was_bytes, now_bytes, \
               was_searched, now_searched, was_unembedded, now_unembedded) \
             SELECT k.uuid, coalesce(c.own, 0), CASE \
                 WHEN n.uuid IS NULL THEN 0 \
                 WHEN n.document_uuid IS NULL THEN 1 \
                 WHEN n.document_uuid <> n.uuid THEN 0 \
                 ELSE (SELECT count(*) FROM datalib_nodes d INDEXED BY nodes_by_document \
                        WHERE d.document_uuid = n.uuid) END, \
               coalesce(c.own_bytes, 0), CASE \
                 WHEN n.uuid IS NULL THEN 0 \
                 WHEN n.document_uuid IS NULL THEN coalesce(n.size_bytes, 0) \
                 WHEN n.document_uuid <> n.uuid THEN 0 \
                 ELSE (SELECT coalesce(sum(d.size_bytes), 0) \
                         FROM datalib_nodes d INDEXED BY nodes_by_document \
                        WHERE d.document_uuid = n.uuid) END, \
               coalesce(c.own_searched, 0), CASE WHEN n.uuid IS NULL THEN 0 ELSE \
                 (SELECT count(*) FROM (SELECT 1 FROM search_documents s \
                   JOIN search_nodes p INDEXED BY sqlite_autoindex_search_nodes_1 ON p.doc_id = s.doc_id \
                  WHERE s.document_uuid = n.uuid AND p.order_key IS NOT NULL GROUP BY p.uuid)) END, \
               coalesce(c.own_unembedded, 0), CASE WHEN n.uuid IS NULL THEN 0 ELSE \
                 (SELECT count(*) FROM (SELECT 1 FROM search_documents s \
                   JOIN search_nodes p INDEXED BY search_nodes_not_embedded ON p.doc_id = s.doc_id \
                  WHERE s.document_uuid = n.uuid AND p.order_key IS NOT NULL AND p.embedded = 0 GROUP BY p.uuid)) END \
               FROM temp.counts_candidates k \
               LEFT JOIN datalib_nodes n INDEXED BY sqlite_autoindex_datalib_nodes_1 \
                 ON n.uuid = k.uuid \
               LEFT JOIN node_counts c ON c.node_uuid = k.uuid \
              WHERE n.uuid IS NULL OR n.document_uuid IS NULL OR n.document_uuid = n.uuid \
                 OR c.own > 0"
        ),
        sql!(
            "etl.render.counts.keep_changed_own",
            "DELETE FROM temp.counts_own WHERE now = was AND now_bytes = was_bytes \
                AND now_searched = was_searched AND now_unembedded = was_unembedded"
        ),
        sql!(
            "etl.render.counts.note_own_lowered",
            "INSERT OR IGNORE INTO temp.counts_touched (uuid) \
             SELECT uuid FROM temp.counts_own WHERE now < was"
        ),
        sql!(
            "etl.render.counts.give_own_change",
            "INSERT INTO node_counts (node_uuid, own, items, own_bytes, bytes, \
             own_searched, searched, own_unembedded, unembedded) \
             SELECT a.ancestor_uuid, 0, sum(o.now - o.was), 0, sum(o.now_bytes - o.was_bytes), \
                    0, sum(o.now_searched - o.was_searched), \
                    0, sum(o.now_unembedded - o.was_unembedded) \
               FROM temp.counts_own o \
              CROSS JOIN node_descendants a INDEXED BY node_descendants_by_node \
              WHERE a.node_uuid = o.uuid GROUP BY a.ancestor_uuid \
             ON CONFLICT (node_uuid) DO UPDATE SET items = items + excluded.items, \
                 bytes = bytes + excluded.bytes, searched = searched + excluded.searched, \
                 unembedded = unembedded + excluded.unembedded"
        ),
        sql!(
            "etl.render.counts.set_own",
            "INSERT INTO node_counts (node_uuid, own, items, own_bytes, bytes, \
             own_searched, searched, own_unembedded, unembedded) \
             SELECT uuid, now, 0, now_bytes, 0, now_searched, 0, now_unembedded, 0 \
               FROM temp.counts_own WHERE true \
             ON CONFLICT (node_uuid) DO UPDATE SET own = excluded.own, \
                 own_bytes = excluded.own_bytes, own_searched = excluded.own_searched, \
                 own_unembedded = excluded.own_unembedded"
        ),
        sql!(
            "etl.render.counts.drop_empty",
            "DELETE FROM node_counts \
              WHERE node_uuid IN (SELECT uuid FROM temp.counts_touched) \
                AND own = 0 AND items = 0"
        ),
    ] {
        sql.query().execute(&mut *conn).await?;
    }
    Ok(())
}

async fn note_walked(conn: &mut SqliteConnection) -> Result<()> {
    sql!(
        "etl.render.descendants.note_walked",
        "INSERT OR IGNORE INTO temp.descendants_walked (uuid) SELECT uuid FROM temp.descendants_from"
    )
    .query()
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Every pair of each row in `descendants_from` that is not inside a
/// document, read from the rows and filings as they are now, into
/// `descendants_fresh`. A document is filed by a filing of its own uuid, which
/// the document carries. `UNION` keeps a pair reached two ways once, and
/// so ends a walk that comes back on itself.
async fn walk_up(conn: &mut SqliteConnection) -> Result<()> {
    sql!(
        "etl.render.descendants.walk_up",
        "INSERT OR IGNORE INTO temp.descendants_fresh (node_uuid, ancestor_uuid) \
         WITH RECURSIVE up(node_uuid, ancestor_uuid) AS (\
           SELECT n.uuid, n.uuid FROM datalib_nodes n INDEXED BY sqlite_autoindex_datalib_nodes_1 \
            WHERE n.uuid IN (SELECT uuid FROM temp.descendants_from) \
              AND (n.document_uuid IS NULL OR n.document_uuid = n.uuid) \
           UNION SELECT up.node_uuid, p.parent_uuid FROM up \
             JOIN datalib_nodes p INDEXED BY sqlite_autoindex_datalib_nodes_1 \
               ON p.uuid = up.ancestor_uuid \
            WHERE p.parent_uuid IS NOT NULL \
           UNION SELECT up.node_uuid, f.under_uuid FROM up \
             JOIN node_filings f ON f.document_uuid = up.ancestor_uuid \
              AND f.node_uuid = up.ancestor_uuid) \
         SELECT node_uuid, ancestor_uuid FROM up"
    )
    .query()
    .execute(&mut *conn)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use datalib_schema::data_nodes::DataNodeRow;
    use datalib_schema::kinds::Kind;
    use datalib_schema::node_filings::FilingRow;
    use datalib_schema::providers::Provider;
    use datalib_sql::test_sql;
    use sqlx::SqlitePool;

    use crate::grid_index::source_cursor_tests::doc;
    use crate::grid_index::{
        apply_nodes, apply_one, close_index, delete_documents, open_index, seal, RenderedDocument,
        WriteLock,
    };

    fn place(uuid: &str, parent: Option<&str>) -> crate::node_parts::NodeParts {
        let mut node = DataNodeRow::new(uuid, "src", Kind::new("Test Place"));
        node.parent_uuid = parent.map(str::to_string);
        crate::node_parts::NodeParts::place(&node, Provider::Test, "Test").unwrap()
    }

    fn thread(uuid: &str, parent: &str) -> RenderedDocument {
        let mut md = doc("src", uuid, "text");
        md.rows[0].parent_uuid = Some(parent.to_string());
        md
    }

    async fn below(pool: &SqlitePool, ancestor: &str) -> Vec<String> {
        test_sql!("SELECT node_uuid FROM node_descendants WHERE ancestor_uuid = ? ORDER BY 1")
            .query_scalar()
            .bind(ancestor)
            .fetch_all(pool)
            .await
            .unwrap()
    }

    /// A pass writes only what changed, so the table follows what each
    /// write touched: a channel moved to another workspace takes its
    /// threads, which were not written, along; a label a thread gains
    /// without its row changing files it there; a thread that goes leaves
    /// every node above it. And every node of a source is under the
    /// source's top node, which has no row.
    #[tokio::test]
    async fn the_table_follows_each_write() {
        let dir = tempfile::tempdir().unwrap();
        let pool = open_index(&dir.path().join("db.sqlite")).await.unwrap();
        let lock = WriteLock::for_index(pool.clone());
        let top = datalib_uri::library::source_data_uuid("src");
        let s = |v: &[&str]| v.iter().map(|u| u.to_string()).collect::<Vec<_>>();

        let places = [
            place("ws-a", None),
            place("ws-b", None),
            place("ch", Some("ws-a")),
            place("label", None),
        ];
        apply_nodes(&lock, &places).await.unwrap();
        apply_one(&lock, &thread("t1", "ch")).await.unwrap();
        apply_one(&lock, &thread("t2", "ch")).await.unwrap();
        seal(&lock).await.unwrap();
        assert_eq!(below(&pool, "ch").await, s(&["ch", "t1", "t2"]));
        assert_eq!(below(&pool, "ws-a").await, s(&["ch", "t1", "t2", "ws-a"]));
        assert_eq!(below(&pool, "ws-b").await, s(&["ws-b"]));
        assert_eq!(
            below(&pool, &top).await,
            s(&["ch", "label", "t1", "t2", "ws-a", "ws-b"])
        );

        apply_nodes(&lock, &[place("ch", Some("ws-b"))])
            .await
            .unwrap();
        seal(&lock).await.unwrap();
        assert_eq!(below(&pool, "ws-a").await, s(&["ws-a"]));
        assert_eq!(below(&pool, "ws-b").await, s(&["ch", "t1", "t2", "ws-b"]));

        let mut filed = thread("t1", "ch");
        filed.filings = vec![FilingRow::new("t1", "t1", "label")];
        apply_one(&lock, &filed).await.unwrap();
        seal(&lock).await.unwrap();
        assert_eq!(below(&pool, "label").await, s(&["label", "t1"]));

        delete_documents(&lock, &["t2".to_string()]).await.unwrap();
        seal(&lock).await.unwrap();
        assert_eq!(below(&pool, "ws-b").await, s(&["ch", "t1", "ws-b"]));
        assert_eq!(
            below(&pool, &top).await,
            s(&["ch", "label", "t1", "ws-a", "ws-b"])
        );
        let left: i64 = test_sql!("SELECT count(*) FROM node_descendants WHERE node_uuid = 't2'")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(left, 0);
        close_index(pool).await.unwrap();
    }

    /// An index whose table a build emptied fills it from the rows and
    /// filings it holds, as the writes would have.
    #[tokio::test]
    async fn an_empty_table_fills_from_the_rows() {
        let dir = tempfile::tempdir().unwrap();
        let pool = open_index(&dir.path().join("db.sqlite")).await.unwrap();
        let lock = WriteLock::for_index(pool.clone());
        apply_nodes(&lock, &[place("ws", None), place("label", None)])
            .await
            .unwrap();
        let mut filed = thread("t1", "ws");
        filed.filings = vec![FilingRow::new("t1", "t1", "label")];
        apply_one(&lock, &filed).await.unwrap();
        seal(&lock).await.unwrap();
        let written =
            test_sql!("SELECT ancestor_uuid, node_uuid FROM node_descendants ORDER BY 1, 2");
        let as_written: Vec<(String, String)> = written.query_as().fetch_all(&pool).await.unwrap();
        assert!(as_written.len() > 3, "{as_written:?}");
        let counted = counts(&pool).await;
        assert!(!counted.is_empty());
        test_sql!("DELETE FROM node_descendants; DELETE FROM node_counts")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        let conn = &mut *pool.acquire().await.unwrap();
        assert!(super::fill_when_empty(conn, || {}).await.unwrap());
        assert!(!super::fill_when_empty(conn, || {}).await.unwrap());
        let filled: Vec<(String, String)> =
            test_sql!("SELECT ancestor_uuid, node_uuid FROM node_descendants ORDER BY 1, 2")
                .query_as()
                .fetch_all(&mut *conn)
                .await
                .unwrap();
        assert_eq!(filled, as_written);
        let refilled: Vec<Counts> =
            test_sql!("SELECT node_uuid, own, items, own_bytes, bytes FROM node_counts ORDER BY 1")
                .query_as()
                .fetch_all(&mut *conn)
                .await
                .unwrap();
        assert_eq!(refilled, counted);
    }

    fn with_messages(uuid: &str, parent: &str, messages: &[&str]) -> RenderedDocument {
        let mut md = thread(uuid, parent);
        for m in messages {
            let mut row = md.rows[0].clone();
            row.uuid = (*m).to_string();
            row.is_document = false;
            row.parent_uuid = Some(uuid.to_string());
            md.rows.push(row);
        }
        md
    }

    /// A node, its `own` and `items`, and its `own_bytes` and `bytes`.
    type Counts = (String, i64, i64, i64, i64);

    async fn counts(pool: &SqlitePool) -> Vec<Counts> {
        test_sql!("SELECT node_uuid, own, items, own_bytes, bytes FROM node_counts ORDER BY 1")
            .query_as()
            .fetch_all(pool)
            .await
            .unwrap()
    }

    /// What `node_counts` should hold, counted from nothing: each node's
    /// rows and their bytes, and those of every node it is an ancestor of.
    async fn recounted(pool: &SqlitePool) -> Vec<Counts> {
        test_sql!(
            "WITH own(uuid, own, own_bytes) AS (\
               SELECT n.uuid, CASE WHEN n.document_uuid IS NULL THEN 1 ELSE \
                 (SELECT count(*) FROM datalib_nodes d WHERE d.document_uuid = n.uuid) END, \
                 CASE WHEN n.document_uuid IS NULL THEN coalesce(n.size_bytes, 0) ELSE \
                 (SELECT coalesce(sum(d.size_bytes), 0) FROM datalib_nodes d \
                   WHERE d.document_uuid = n.uuid) END \
                 FROM datalib_nodes n \
                WHERE n.document_uuid IS NULL OR n.document_uuid = n.uuid) \
             SELECT a.ancestor_uuid, coalesce((SELECT own FROM own WHERE uuid = a.ancestor_uuid), 0), \
                    sum(o.own), \
                    coalesce((SELECT own_bytes FROM own WHERE uuid = a.ancestor_uuid), 0), \
                    sum(o.own_bytes) \
               FROM node_descendants a JOIN own o ON o.uuid = a.node_uuid \
              GROUP BY a.ancestor_uuid ORDER BY 1"
        )
        .query_as()
        .fetch_all(pool)
        .await
        .unwrap()
    }

    async fn items(pool: &SqlitePool, node: &str) -> i64 {
        test_sql!("SELECT items FROM node_counts WHERE node_uuid = ?")
            .query_scalar()
            .bind(node)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    /// A node of its own that becomes a row of a document is counted there
    /// and no longer beside it: a problem is filed under its source until
    /// its document is rendered.
    #[tokio::test]
    async fn a_node_that_goes_into_a_document_is_counted_once() {
        let dir = tempfile::tempdir().unwrap();
        let pool = open_index(&dir.path().join("db.sqlite")).await.unwrap();
        let lock = WriteLock::for_index(pool.clone());
        apply_nodes(&lock, &[place("ch", None), place("m1", None)])
            .await
            .unwrap();
        seal(&lock).await.unwrap();
        assert_eq!(counts(&pool).await, recounted(&pool).await);

        delete_documents(&lock, &["m1".to_string()]).await.unwrap();
        apply_one(&lock, &with_messages("t1", "ch", &["m1"]))
            .await
            .unwrap();
        seal(&lock).await.unwrap();
        assert_eq!(counts(&pool).await, recounted(&pool).await);
        close_index(pool).await.unwrap();
    }

    /// The counts follow each kind of write as a count from nothing would
    /// have them: messages that come and go inside a thread, a channel
    /// moved to another workspace, a thread filed under a label, a message
    /// moved from one thread to another by a later run, and a thread
    /// deleted.
    #[tokio::test]
    async fn the_counts_follow_each_write() {
        let dir = tempfile::tempdir().unwrap();
        let pool = open_index(&dir.path().join("db.sqlite")).await.unwrap();
        let lock = WriteLock::for_index(pool.clone());
        let top = datalib_uri::library::source_data_uuid("src");
        apply_nodes(
            &lock,
            &[
                place("ws-a", None),
                place("ws-b", None),
                place("ch", Some("ws-a")),
                place("label", None),
            ],
        )
        .await
        .unwrap();
        apply_one(&lock, &with_messages("t1", "ch", &["m1", "m2"]))
            .await
            .unwrap();
        apply_one(&lock, &with_messages("t2", "ch", &["m3"]))
            .await
            .unwrap();
        seal(&lock).await.unwrap();
        assert_eq!(counts(&pool).await, recounted(&pool).await);
        // ch, t1 and its two messages, t2 and its one.
        assert_eq!(items(&pool, "ch").await, 6);
        assert_eq!(items(&pool, "ws-a").await, 7);
        assert_eq!(items(&pool, &top).await, 9);

        apply_one(&lock, &with_messages("t1", "ch", &["m2", "m4", "m5"]))
            .await
            .unwrap();
        seal(&lock).await.unwrap();
        assert_eq!(counts(&pool).await, recounted(&pool).await);
        assert_eq!(items(&pool, "ws-a").await, 8);

        apply_nodes(&lock, &[place("ch", Some("ws-b"))])
            .await
            .unwrap();
        seal(&lock).await.unwrap();
        assert_eq!(counts(&pool).await, recounted(&pool).await);
        assert_eq!(items(&pool, "ws-a").await, 1);
        assert_eq!(items(&pool, "ws-b").await, 8);

        let mut filed = with_messages("t2", "ch", &["m3"]);
        filed.filings = vec![FilingRow::new("t2", "t2", "label")];
        apply_one(&lock, &filed).await.unwrap();
        seal(&lock).await.unwrap();
        assert_eq!(counts(&pool).await, recounted(&pool).await);
        assert_eq!(items(&pool, "label").await, 3);

        let later = WriteLock::for_index(pool.clone());
        apply_one(
            &later,
            &with_messages("t1", "ch", &["m2", "m4", "m5", "m3"]),
        )
        .await
        .unwrap();
        seal(&later).await.unwrap();
        assert_eq!(counts(&pool).await, recounted(&pool).await);
        assert_eq!(items(&pool, "label").await, 2);

        delete_documents(&later, &["t1".to_string()]).await.unwrap();
        seal(&later).await.unwrap();
        assert_eq!(counts(&pool).await, recounted(&pool).await);
        assert_eq!(items(&pool, "ws-b").await, 3);
        close_index(pool).await.unwrap();
    }

    async fn bytes(pool: &SqlitePool, node: &str) -> i64 {
        test_sql!("SELECT bytes FROM node_counts WHERE node_uuid = ?")
            .query_scalar()
            .bind(node)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    /// `messages` under a thread, each with the size given, and the
    /// thread's own row with `own`.
    fn sized(uuid: &str, parent: &str, own: i64, messages: &[(&str, i64)]) -> RenderedDocument {
        let names: Vec<&str> = messages.iter().map(|(m, _)| *m).collect();
        let mut md = with_messages(uuid, parent, &names);
        md.rows[0].size_bytes = Some(own);
        for (row, (_, size)) in md.rows[1..].iter_mut().zip(messages) {
            row.size_bytes = Some(*size);
        }
        md
    }

    /// A subtree's bytes follow each write as a sum from nothing would
    /// have them, a message whose text changes but whose count does not
    /// included.
    #[tokio::test]
    async fn the_bytes_follow_each_write() {
        let dir = tempfile::tempdir().unwrap();
        let pool = open_index(&dir.path().join("db.sqlite")).await.unwrap();
        let lock = WriteLock::for_index(pool.clone());
        let top = datalib_uri::library::source_data_uuid("src");
        apply_nodes(
            &lock,
            &[
                place("ws-a", None),
                place("ws-b", None),
                place("ch", Some("ws-a")),
            ],
        )
        .await
        .unwrap();
        apply_one(&lock, &sized("t1", "ch", 2, &[("m1", 5), ("m2", 7)]))
            .await
            .unwrap();
        apply_one(&lock, &sized("t2", "ch", 0, &[("m3", 11)]))
            .await
            .unwrap();
        seal(&lock).await.unwrap();
        assert_eq!(counts(&pool).await, recounted(&pool).await);
        assert_eq!(bytes(&pool, "ch").await, 2 + 5 + 7 + 11);
        assert_eq!(bytes(&pool, &top).await, 25);

        apply_one(&lock, &sized("t1", "ch", 2, &[("m1", 5), ("m2", 70)]))
            .await
            .unwrap();
        seal(&lock).await.unwrap();
        assert_eq!(counts(&pool).await, recounted(&pool).await);
        assert_eq!(items(&pool, "ws-a").await, 7);
        assert_eq!(bytes(&pool, "ws-a").await, 2 + 5 + 70 + 11);

        apply_nodes(&lock, &[place("ch", Some("ws-b"))])
            .await
            .unwrap();
        seal(&lock).await.unwrap();
        assert_eq!(counts(&pool).await, recounted(&pool).await);
        assert_eq!(bytes(&pool, "ws-a").await, 0);
        assert_eq!(bytes(&pool, "ws-b").await, 88);

        delete_documents(&lock, &["t1".to_string()]).await.unwrap();
        seal(&lock).await.unwrap();
        assert_eq!(counts(&pool).await, recounted(&pool).await);
        assert_eq!(bytes(&pool, "ws-b").await, 11);
        close_index(pool).await.unwrap();
    }

    /// A node, and its `searched` and `unembedded`.
    type Searched = (String, i64, i64);

    async fn searched(pool: &SqlitePool) -> Vec<Searched> {
        test_sql!(
            "SELECT node_uuid, searched, unembedded FROM node_counts \
              WHERE searched > 0 OR unembedded > 0 ORDER BY 1"
        )
        .query_as()
        .fetch_all(pool)
        .await
        .unwrap()
    }

    /// What [`searched`] should be, counted from nothing.
    async fn searched_recounted(pool: &SqlitePool) -> Vec<Searched> {
        test_sql!(
            "SELECT a.ancestor_uuid, count(*), sum(1 - p.embedded) FROM node_descendants a \
               JOIN search_documents s ON s.document_uuid = a.node_uuid \
               JOIN (SELECT doc_id, uuid, min(embedded) AS embedded FROM search_nodes \
                      WHERE order_key IS NOT NULL GROUP BY doc_id, uuid) p \
                 ON p.doc_id = s.doc_id \
              GROUP BY a.ancestor_uuid ORDER BY 1"
        )
        .query_as()
        .fetch_all(pool)
        .await
        .unwrap()
    }

    fn words(uuid: &str, messages: &[&str]) -> datalib_search_index::IndexDoc {
        datalib_search_index::IndexDoc {
            source_id: "src".into(),
            document_uuid: uuid.into(),
            key: datalib_search_index::IndexKey::drawn_now(messages.concat()),
            title: String::new(),
            head: None,
            context: String::new(),
            sections: messages
                .iter()
                .enumerate()
                .map(|(i, m)| datalib_search_index::IndexSection {
                    order_key: format!("{i:03}"),
                    parts: Vec::new(),
                    uuid: Some((*m).to_string()),
                    text: format!("{m}\n"),
                    lead: Some("**Data** wrote".into()),
                })
                .collect(),
        }
    }

    /// What search holds under a node follows what the keyword index and
    /// an embed write, and what moves in the tree, as a count from nothing
    /// would have it; and a build that empties the counts gets the same.
    #[tokio::test]
    async fn what_search_holds_follows_each_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db.sqlite");
        let pool = open_index(&path).await.unwrap();
        let lock = WriteLock::for_index(pool.clone());
        let nodes = [
            place("ws-a", None),
            place("ws-b", None),
            place("ch", Some("ws-a")),
        ];
        apply_nodes(&lock, &nodes).await.unwrap();
        for (thread, messages) in [("t1", ["m1", "m2"]), ("t2", ["m3", "m4"])] {
            apply_one(&lock, &with_messages(thread, "ch", &messages))
                .await
                .unwrap();
        }
        seal(&lock).await.unwrap();
        assert_eq!(searched(&pool).await, []);

        let search = datalib_search_index::Index::open(&path).await.unwrap();
        let docs = [words("t1", &["m1", "m2"]), words("t2", &["m3", "m4"])];
        search.put(&docs).await.unwrap();
        super::super::count_searched(&pool).await.unwrap();
        let of = |node: &str, all: &[Searched]| {
            let found = all.iter().find(|(n, _, _)| n == node);
            found.map(|(_, s, e)| (*s, *e))
        };
        let now = searched(&pool).await;
        assert_eq!(now, searched_recounted(&pool).await);
        assert_eq!(of("t1", &now), Some((2, 2)));
        assert_eq!(of("ws-a", &now), Some((4, 4)));

        search.set_embedded(&["t1".into()], true).await.unwrap();
        super::super::count_searched(&pool).await.unwrap();
        let now = searched(&pool).await;
        assert_eq!(now, searched_recounted(&pool).await);
        assert_eq!(of("t1", &now), Some((2, 0)));
        assert_eq!(of("ws-a", &now), Some((4, 2)));

        apply_nodes(&lock, &[place("ch", Some("ws-b"))])
            .await
            .unwrap();
        seal(&lock).await.unwrap();
        let now = searched(&pool).await;
        assert_eq!(now, searched_recounted(&pool).await);
        assert_eq!(of("ws-a", &now), None);
        assert_eq!(of("ws-b", &now), Some((4, 2)));

        // A message whose words changed is embedded no longer.
        let mut edited = words("t1", &["m1", "m2"]);
        edited.sections[1].text = "engage\n".into();
        edited.key = datalib_search_index::IndexKey::drawn_now("edited");
        let changed = datalib_search_index::ChangedNodes {
            uuids: vec!["m2".into()],
            doc: datalib_search_index::IndexDoc {
                sections: edited.sections.split_off(1),
                ..edited
            },
        };
        search.put_nodes(&[changed]).await.unwrap();
        search.remove(&["t2".to_string()]).await.unwrap();
        super::super::count_searched(&pool).await.unwrap();
        let now = searched(&pool).await;
        assert_eq!(now, searched_recounted(&pool).await);
        assert_eq!(of("ws-b", &now), Some((2, 1)));

        test_sql!("DELETE FROM node_descendants; DELETE FROM node_counts")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        let conn = &mut *pool.acquire().await.unwrap();
        assert!(super::fill_when_empty(conn, || {}).await.unwrap());
        assert_eq!(
            test_sql!(
                "SELECT node_uuid, searched, unembedded FROM node_counts \
                  WHERE searched > 0 OR unembedded > 0 ORDER BY 1"
            )
            .query_as::<Searched>()
            .fetch_all(&mut *conn)
            .await
            .unwrap(),
            now
        );
        search.close().await;
    }
}
