//! Golden of what a reader gets from the TNG Lightroom source's index:
//! every container's `nodes` row and the grid row written for it, every
//! level of its tree as `GET /places/{uuid}` lists it, what `at:` finds at
//! each container, and the two tables the photos applet reads. Recorded
//! before Lightroom stopped carrying each photo's whole chain of
//! containers on every photo's document, and unchanged by it. Beside it,
//! the rule that change brought in: the index holds each container once.

use std::fmt::Write;
use std::path::PathBuf;
use std::sync::Arc;

use datalib_store_dump::open_readonly;
use datalib_unified_grid_and_search_index::dolt_repo::DoltRepo;
use datalib_unified_grid_and_search_index::places::{Key, Parent};
use datalib_unified_grid_and_search_index::query::parse_query;
use datalib_unified_grid_and_search_index::repo::IndexRepo;
use sqlx::Row;

use crate::dolt_backend_integration::unique_db_path;
use crate::fixture_terms_snapshot::lightroom_index_path;
use datalib_sql::test_sql;

const SOURCE: &str = "tng_lightroom";

/// A data root holding a copy of the Lightroom fixture's grid index, where
/// the applet reads it.
fn library() -> Arc<PathBuf> {
    let root = unique_db_path().parent().unwrap().to_path_buf();
    let index = datalib_core::layout::grid_index_db(&root);
    std::fs::create_dir_all(index.parent().unwrap()).expect("make the index's directory");
    std::fs::copy(lightroom_index_path(), &index).expect("copy the fixture's index");
    Arc::new(root)
}

/// Every column of each row as `name=value`, nulls left out.
fn line(row: &sqlx::sqlite::SqliteRow) -> String {
    use sqlx::Column;
    row.columns()
        .iter()
        .filter_map(|c| {
            let v = datalib_store_dump::cell_value(row, c.name(), false);
            (!v.is_null()).then(|| format!("{}={v}", c.name()))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[tokio::test(flavor = "multi_thread")]
async fn lightroom_containers_answer_as_recorded() {
    let root = library();
    let pool = open_readonly(&datalib_core::layout::grid_index_db(&root)).await;
    let mut out = String::new();

    writeln!(out, "# nodes, and the grid row each has").unwrap();
    let nodes = test_sql!(
        "SELECT n.*, g.markdown_uuid AS row_markdown_uuid, g.kind AS row_kind, \
                g.provider AS row_provider, g.source_label AS row_source_label, \
                g.conversation_name AS row_name, g.parent_uuid AS row_parent_uuid, \
                g.place_uuid AS row_place_uuid, g.read_uuid AS row_read_uuid \
           FROM nodes n LEFT JOIN grid_rows g ON g.uuid = n.uuid \
          WHERE n.source_id = ? ORDER BY n.uuid"
    )
    .query()
    .bind(SOURCE)
    .fetch_all(&pool)
    .await
    .expect("read the nodes");
    let uuids: Vec<String> = nodes.iter().map(|r| r.get("uuid")).collect();
    for row in &nodes {
        writeln!(out, "{}", line(row)).unwrap();
    }

    writeln!(
        out,
        "\n# source_photos, and when each photo's row was touched"
    )
    .unwrap();
    let photos = test_sql!(
        "SELECT sp.*, g.touched_at_utc FROM source_photos sp \
           JOIN grid_rows g ON g.uuid = sp.photo_uuid \
          WHERE sp.source_id = ? ORDER BY sp.photo_uuid"
    )
    .query()
    .bind(SOURCE)
    .fetch_all(&pool)
    .await
    .expect("read source_photos");
    assert!(!photos.is_empty(), "the fixture holds photos");
    for row in &photos {
        writeln!(out, "{}", line(row)).unwrap();
    }
    pool.close().await;

    let repo = DoltRepo::open(root).await.expect("open the repo");
    writeln!(out, "\n# GET /places, level by level").unwrap();
    let mut levels = vec![format!("source:{SOURCE}")];
    while let Some(parent) = levels.pop() {
        let page = repo
            .places(&Parent::parse(&parent), &Key::default(), 10_000)
            .await
            .unwrap_or_else(|e| panic!("places in {parent}: {e}"));
        assert_eq!(page.after, None, "{parent}: one page holds the level");
        writeln!(out, "{parent}").unwrap();
        for p in page.places.iter().rev() {
            if p.places_below {
                levels.push(p.uuid.clone());
            }
        }
        for p in &page.places {
            writeln!(
                out,
                "  {} {:?} {} sort_key={:?} markdown_uuid={:?} places_below={}",
                p.uuid, p.name, p.kind, p.sort_key, p.markdown_uuid, p.places_below
            )
            .unwrap();
        }
    }

    writeln!(out, "\n# at:<node>").unwrap();
    for uuid in &uuids {
        let q = parse_query(&format!("at:{uuid}"));
        assert_eq!(q.refusal(), None, "at:{uuid}");
        let mut found = repo
            .ordered_uuids(&q, &[], &[])
            .await
            .unwrap_or_else(|e| panic!("at:{uuid}: {e}"))
            .uuids;
        found.sort();
        writeln!(out, "at:{uuid} -> {}", found.join(" ")).unwrap();
    }

    insta::assert_snapshot!(out);
}

/// Lightroom renders its whole catalog as one unit, so a container is
/// carried by one document, not by every photo under it: a deep folder
/// tree once cost a `data_nodes` row per photo per folder above it.
#[tokio::test]
async fn each_lightroom_container_is_carried_once() {
    let pool = open_readonly(&lightroom_index_path()).await;
    let (rows, containers): (i64, i64) =
        test_sql!("SELECT COUNT(*), COUNT(DISTINCT uuid) FROM data_nodes WHERE source_id = ?")
            .query_as()
            .bind(SOURCE)
            .fetch_one(&pool)
            .await
            .expect("count data_nodes");
    let nodes: i64 = test_sql!("SELECT COUNT(*) FROM nodes WHERE source_id = ?")
        .query_scalar()
        .bind(SOURCE)
        .fetch_one(&pool)
        .await
        .expect("count nodes");
    pool.close().await;
    assert_eq!(containers, nodes, "every node is carried");
    assert_eq!(rows, containers, "each by one document");
}
