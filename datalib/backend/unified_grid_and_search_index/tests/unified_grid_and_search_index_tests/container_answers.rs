//! Golden of what a reader gets of each TNG source's containers: every
//! `nodes` row with the grid row written for it, every level of the tree
//! as the Library tree's route lists it from the source's top, and what `at:`
//! finds at each place. One snapshot per source, over `:ingested_tng` and
//! the Lightroom fixture. Recorded before documents stopped carrying a
//! copy of every container above them, so its diff is what that changed.

use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use datalib_store_dump::open_readonly;
use datalib_unified_grid_and_search_index::dolt_repo::DoltRepo;
use datalib_unified_grid_and_search_index::places::{Key, Parent};
use datalib_unified_grid_and_search_index::query::parse_query;
use datalib_unified_grid_and_search_index::repo::IndexRepo;
use sqlx::Row;

use crate::dolt_backend_integration::unique_db_path;
use crate::fixture_db_snapshot::fixture_db_path;
use crate::fixture_terms_snapshot::lightroom_index_path;
use datalib_sql::test_sql;

/// A data root holding a copy of `index`, where the applet reads it.
pub(crate) fn library(index: &Path) -> Arc<PathBuf> {
    let root = unique_db_path().parent().unwrap().to_path_buf();
    let to = datalib_core::layout::grid_index_db(&root);
    std::fs::create_dir_all(to.parent().unwrap()).expect("make the index's directory");
    std::fs::copy(index, &to).expect("copy the fixture's index");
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

async fn answers(index: &Path, prefix: &str) {
    let root = library(index);
    let pool = open_readonly(&datalib_core::layout::grid_index_db(&root)).await;
    let sources: Vec<String> =
        test_sql!("SELECT DISTINCT source_id FROM data_nodes ORDER BY source_id")
            .query_scalar()
            .fetch_all(&pool)
            .await
            .expect("list the sources with nodes");
    assert!(!sources.is_empty(), "the index holds nodes");
    let repo = DoltRepo::open(root.clone()).await.expect("open the repo");
    for source in sources {
        let mut out = String::new();
        writeln!(out, "# nodes, and the grid row each has").unwrap();
        let nodes = test_sql!(
            "SELECT n.*, g.document_uuid AS row_document_uuid, g.is_document AS row_is_document, \
                    g.kind AS row_kind, g.provider AS row_provider, \
                    g.source_label AS row_source_label, g.conversation_name AS row_name, \
                    g.parent_uuid AS row_parent_uuid, g.place_uuid AS row_place_uuid, \
                    g.read_uuid AS row_read_uuid \
               FROM data_nodes n LEFT JOIN grid_rows g ON g.uuid = n.uuid \
              WHERE n.source_id = ? ORDER BY n.uuid"
        )
        .query()
        .bind(&source)
        .fetch_all(&pool)
        .await
        .expect("read the nodes");
        let mut places: Vec<String> = Vec::new();
        for row in &nodes {
            if row.get::<bool, _>("is_place") {
                places.push(row.get("uuid"));
            }
            writeln!(out, "{}", line(row)).unwrap();
        }

        writeln!(out, "\n# The Library tree's places, level by level").unwrap();
        let mut levels = vec![format!("source:{source}")];
        while let Some(parent) = levels.pop() {
            let of = match parent.strip_prefix("source:") {
                Some(id) => Parent::SourceTop(id.to_string()),
                None => Parent::Node(parent.clone()),
            };
            let page = repo
                .places(&of, &Key::default(), 10_000)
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
                    "  {} {:?} {} sort_key={:?} document_uuid={:?} places_below={}",
                    p.uuid, p.name, p.kind, p.sort_key, p.document_uuid, p.places_below
                )
                .unwrap();
            }
        }

        writeln!(out, "\n# at:<place>").unwrap();
        for uuid in &places {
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
        insta::assert_snapshot!(format!("{prefix}__{source}"), out);
    }
    pool.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn every_sources_containers_answer_as_recorded() {
    answers(&fixture_db_path(), "containers").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn lightroom_containers_answer_as_recorded() {
    answers(&lightroom_index_path(), "lightroom_containers").await;
}

/// `(source, rows, nodes)` of `data_nodes` for every source in `index`.
async fn rows_and_nodes(index: &Path) -> Vec<(String, i64, i64)> {
    let pool = open_readonly(index).await;
    let out: Vec<(String, i64, i64)> = test_sql!(
        "SELECT source_id, count(*), count(DISTINCT uuid) FROM data_nodes \
         GROUP BY source_id ORDER BY source_id"
    )
    .query_as()
    .fetch_all(&pool)
    .await
    .expect("count the nodes");
    pool.close().await;
    assert!(!out.is_empty(), "{} has no nodes", index.display());
    out
}

/// Every node is one `data_nodes` row: a container is emitted once or is
/// a document of its own, and no document carries a copy of one. Before
/// the containers moved, a source that copied them had more rows than
/// nodes (claude-code 8 rows for 5 nodes, tng_contacts 27 for 16).
#[tokio::test(flavor = "multi_thread")]
async fn every_source_stores_each_node_once() {
    let mut counts = rows_and_nodes(&fixture_db_path()).await;
    counts.extend(rows_and_nodes(&lightroom_index_path()).await);
    let copied: Vec<_> = counts
        .iter()
        .filter(|(_, rows, nodes)| rows != nodes)
        .collect();
    assert!(copied.is_empty(), "(source, rows, nodes): {copied:?}");
}
