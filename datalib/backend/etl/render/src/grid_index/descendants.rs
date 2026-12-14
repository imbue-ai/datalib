//! Keeps `node_descendants` (`datalib_schema::data_nodes::DESCENDANTS_DDL`)
//! true to the rows and filings the index holds, after a write and in its
//! transaction. Only the rows a write touched are walked up again. Only
//! the ones whose ancestors came out different have their descendants
//! walked again too. So a channel whose time moves costs one walk, and a
//! channel moved to another workspace costs one for each row under it.
//! The table is a part of the file of its own (`Part::Descendants`): a
//! build that changes it empties it alone, and the next pass fills it
//! from the rows the index holds ([`fill_when_empty`]).

use anyhow::{Context, Result};
use datalib_sql::sql;
use sqlx::SqliteConnection;

/// The rows one round follows, as the terms take them.
const PART: usize = 10_000;

/// Follow the rows in `touched`: rows written or gone, and documents whose
/// filings were written. A uuid may be named twice, and may be a row inside
/// a document, which has no ancestors of its own.
pub(super) async fn follow(conn: &mut SqliteConnection, touched: &[String]) -> Result<()> {
    create_staging(conn).await?;
    sql!(
        "etl.render.descendants.empty_walked",
        "DELETE FROM temp.descendants_walked"
    )
    .query()
    .execute(&mut *conn)
    .await?;
    for part in touched.chunks(PART) {
        follow_part(conn, part)
            .await
            .context("place the rows written under their ancestors")?;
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
    let sources: Vec<String> = sql!(
        "etl.render.descendants.sources_walked",
        "SELECT DISTINCT n.source_id FROM datalib_nodes n \
         INDEXED BY sqlite_autoindex_datalib_nodes_1 \
          WHERE n.uuid IN (SELECT uuid FROM temp.descendants_from) AND n.source_id IS NOT NULL"
    )
    .query_scalar()
    .fetch_all(&mut *conn)
    .await?;
    let tops: Vec<(String, String)> = sources
        .into_iter()
        .map(|s| {
            let top = datalib_uri::library::source_data_uuid(&s);
            (s, top)
        })
        .collect();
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
         SELECT node_uuid, ancestor_uuid FROM up \
         UNION SELECT n.uuid, top.value ->> 1 \
           FROM datalib_nodes n INDEXED BY sqlite_autoindex_datalib_nodes_1 \
           JOIN json_each(?) top ON top.value ->> 0 = n.source_id \
          WHERE n.uuid IN (SELECT uuid FROM temp.descendants_from) \
            AND (n.document_uuid IS NULL OR n.document_uuid = n.uuid)"
    )
    .query()
    .bind(serde_json::to_string(&tops)?)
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
        RenderedNode, WriteLock,
    };

    fn place(uuid: &str, parent: Option<&str>) -> RenderedNode {
        let mut node = DataNodeRow::new(uuid, "src", Kind::new("Test Place"));
        node.parent_uuid = parent.map(str::to_string);
        RenderedNode::new(node, Provider::Test, "Test", "unit", 1)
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
        test_sql!("DELETE FROM node_descendants")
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
    }
}
