//! Golden of what a reader gets of each TNG source's containers: every
//! node's grid row, every level of the tree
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
    let sources: Vec<String> = test_sql!(
        "SELECT DISTINCT source_id FROM datalib_nodes \
          WHERE document_uuid IS NULL OR document_uuid = uuid ORDER BY source_id"
    )
    .query_scalar()
    .fetch_all(&pool)
    .await
    .expect("list the sources with nodes");
    assert!(!sources.is_empty(), "the index holds nodes");
    let repo = DoltRepo::open(root.clone()).await.expect("open the repo");
    for source in sources {
        let mut out = String::new();
        writeln!(out, "# the nodes that are not inside a document").unwrap();
        let nodes = test_sql!(
            "SELECT uuid, source_id, kind, name, search_key, parent_uuid, \
                    sort_key, is_place, place_uuid, \
                    upstream_entity_kind, upstream_id, upstream_account, \
                    document_uuid AS row_document_uuid, is_document AS row_is_document, \
                    provider AS row_provider, source_label AS row_source_label \
               FROM datalib_nodes \
              WHERE (document_uuid IS NULL OR document_uuid = uuid) AND source_id = ? \
              ORDER BY uuid"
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

/// A row inside a document is named like any node: `datalib_node_id:`
/// with a Google Doc comment's uuid finds the comment and its replies,
/// and with the Doc's uuid finds them among the Doc's rows. So for every
/// row inside a document that has rows under it, a Slack message with
/// its reactions among them.
#[tokio::test(flavor = "multi_thread")]
async fn a_row_inside_a_document_is_named_like_any_node() {
    let root = library(&fixture_db_path());
    let pool = open_readonly(&datalib_core::layout::grid_index_db(&root)).await;
    let parents = test_sql!(
        "SELECT DISTINCT p.uuid, p.document_uuid, p.kind FROM datalib_nodes p \
           JOIN datalib_nodes c ON c.parent_uuid = p.uuid \
          WHERE p.document_uuid IS NOT NULL AND p.document_uuid != p.uuid ORDER BY p.uuid"
    )
    .query()
    .fetch_all(&pool)
    .await
    .expect("list the rows inside a document that hold rows");
    assert!(
        parents
            .iter()
            .any(|p| p.get::<String, _>("kind") == "Google Doc Comment"),
        "the fixture holds a Google Doc comment with a reply"
    );
    let reacted_to: Vec<String> =
        test_sql!("SELECT DISTINCT parent_uuid FROM datalib_nodes WHERE kind = 'Slack Reaction'")
            .query_scalar()
            .fetch_all(&pool)
            .await
            .expect("list what the Slack reactions are under");
    assert!(
        !reacted_to.is_empty()
            && reacted_to
                .iter()
                .all(|m| parents.iter().any(|p| p.get::<String, _>("uuid") == *m
                    && p.get::<String, _>("kind") == "Slack Message")),
        "every Slack reaction in the fixture is under its message: {reacted_to:?}"
    );
    let repo = DoltRepo::open(root.clone()).await.expect("open the repo");
    let found = |q: String| {
        let repo = &repo;
        async move {
            let parsed = parse_query(&q);
            assert_eq!(parsed.refusal(), None, "{q}");
            let mut uuids = repo
                .ordered_uuids(&parsed, &[], &[])
                .await
                .unwrap_or_else(|e| panic!("{q}: {e}"))
                .uuids;
            uuids.sort();
            uuids
        }
    };
    for parent in &parents {
        let uuid: String = parent.get("uuid");
        let document: String = parent.get("document_uuid");
        let below: Vec<String> = test_sql!(
            "WITH RECURSIVE below(uuid) AS (SELECT ? UNION \
             SELECT c.uuid FROM datalib_nodes c JOIN below ON c.parent_uuid = below.uuid) \
             SELECT uuid FROM below ORDER BY uuid"
        )
        .query_scalar()
        .bind(&uuid)
        .fetch_all(&pool)
        .await
        .expect("walk down from the row");
        assert!(below.len() > 1, "{uuid} holds a row");
        assert_eq!(found(format!("datalib_node_id:{uuid}")).await, below);
        let in_document = found(format!("datalib_node_id:{document}")).await;
        let missing: Vec<&String> = below.iter().filter(|u| !in_document.contains(u)).collect();
        assert!(missing.is_empty(), "{document} lacks {missing:?}");
    }
    pool.close().await;
}
