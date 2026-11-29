//! Golden of what a reader gets of each TNG source's containers: every
//! `nodes` row with the grid row written for it, every level of the tree
//! as `GET /places/{uuid}` lists it from the source's top, and what `at:`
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
fn library(index: &Path) -> Arc<PathBuf> {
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
    let sources: Vec<String> = test_sql!("SELECT DISTINCT source_id FROM nodes ORDER BY source_id")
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
            "SELECT n.*, g.markdown_uuid AS row_markdown_uuid, g.is_document AS row_is_document, \
                    g.kind AS row_kind, g.provider AS row_provider, \
                    g.source_label AS row_source_label, g.conversation_name AS row_name, \
                    g.parent_uuid AS row_parent_uuid, g.place_uuid AS row_place_uuid, \
                    g.read_uuid AS row_read_uuid \
               FROM nodes n LEFT JOIN grid_rows g ON g.uuid = n.uuid \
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

        writeln!(out, "\n# GET /places, level by level").unwrap();
        let mut levels = vec![format!("source:{source}")];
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

/// The sources that emit each container once rather than copy it into
/// every document under it, or whose containers are documents of their
/// own. Each of their nodes is one `data_nodes` row; a source that copies
/// has more rows than nodes, as each of these but the first six did
/// before it moved (claude-code 8 rows for 5 nodes, tng_contacts 27 for
/// 16). ChatGPT is left out: its projects and custom GPTs are still
/// copied into each conversation.
const EMITTED_ONCE: &[&str] = &[
    "discord",
    "google-drive",
    "notion",
    "slack",
    "tng_email",
    "tng_pdfs",
    "claude-api",
    "claude-code",
    "codex",
    "github",
    "gitlab",
    "tng_calendar",
    "tng_contacts",
];

/// `(source, rows, nodes)` of `data_nodes` for each of `sources`.
async fn rows_and_nodes(index: &Path, sources: &[&str]) -> Vec<(String, i64, i64)> {
    let pool = open_readonly(index).await;
    let mut out = Vec::new();
    for source in sources {
        let (rows, nodes): (i64, i64) =
            test_sql!("SELECT count(*), count(DISTINCT uuid) FROM data_nodes WHERE source_id = ?")
                .query_as()
                .bind(source)
                .fetch_one(&pool)
                .await
                .expect("count the nodes");
        assert!(rows > 0, "{source} has no nodes in {}", index.display());
        out.push((source.to_string(), rows, nodes));
    }
    pool.close().await;
    out
}

/// Guards against a moved source copying a container into its documents
/// again: the tree would still answer the same, from more rows.
#[tokio::test(flavor = "multi_thread")]
async fn a_source_that_emits_its_containers_stores_each_node_once() {
    let lightroom = lightroom_index_path();
    let mut counts = rows_and_nodes(&fixture_db_path(), EMITTED_ONCE).await;
    counts.extend(rows_and_nodes(&lightroom, &["tng_lightroom"]).await);
    let copied: Vec<_> = counts
        .iter()
        .filter(|(_, rows, nodes)| rows != nodes)
        .collect();
    assert!(copied.is_empty(), "(source, rows, nodes): {copied:?}");
}
