//! Golden of what a reader gets of each TNG source's containers: every
//! row, every level of the tree as the Library tree's route lists it from
//! the source's top, and what `at:`
//! finds at each place. One snapshot per source, over `:ingested_tng` and
//! the Lightroom fixture. Recorded before documents stopped carrying a
//! copy of every container above them, so its diff is what that changed.

use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use datalib_store_dump::open_readonly;
use datalib_unified_grid_and_search_index::dolt_repo::DoltRepo;
use datalib_unified_grid_and_search_index::places::Key;
use datalib_unified_grid_and_search_index::query::parse_query;
use datalib_unified_grid_and_search_index::repo::IndexRepo;
use datalib_uri::library::source_data_uuid;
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
                Some(id) => source_data_uuid(id),
                None => parent.clone(),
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

/// A row inside a document is named like any node: `under:`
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
        assert_eq!(found(format!("under:{uuid}")).await, below);
        let in_document = found(format!("under:{document}")).await;
        let missing: Vec<&String> = below.iter().filter(|u| !in_document.contains(u)).collect();
        assert!(missing.is_empty(), "{document} lacks {missing:?}");
    }
    pool.close().await;
}

/// A document filed under a place is under every place above that one too:
/// a search from a folder of albums finds the photos filed in its albums,
/// and one from a keyword the photos of the keywords inside it. The walk
/// once followed only each node's parent, and found the albums but none of
/// their photos.
async fn filed_documents_are_under_every_place_above(index: &Path, deeper: &str) {
    let root = library(index);
    let pool = open_readonly(&datalib_core::layout::grid_index_db(&root)).await;
    let filings = test_sql!(
        "WITH RECURSIVE above(start, filed, uuid) AS ( \
           SELECT under_uuid, node_uuid, under_uuid FROM node_filings \
           UNION SELECT above.start, above.filed, n.parent_uuid FROM datalib_nodes n \
             JOIN above ON n.uuid = above.uuid WHERE n.parent_uuid IS NOT NULL) \
         SELECT above.uuid, above.filed, a.kind FROM above \
           JOIN datalib_nodes a ON a.uuid = above.uuid ORDER BY above.uuid, above.filed"
    )
    .query()
    .fetch_all(&pool)
    .await
    .expect("list each filed document with every node above its filing");
    assert!(
        filings.iter().any(|f| f.get::<String, _>("kind") == deeper),
        "the fixture files a document under a place inside a {deeper}"
    );
    let repo = DoltRepo::open(root.clone()).await.expect("open the repo");
    let mut missing = Vec::new();
    for filing in &filings {
        let start: String = filing.get("uuid");
        let filed: String = filing.get("filed");
        let rows: Vec<String> =
            test_sql!("SELECT uuid FROM datalib_nodes WHERE uuid = ?1 OR document_uuid = ?1")
                .query_scalar()
                .bind(&filed)
                .fetch_all(&pool)
                .await
                .expect("list the filed document's rows");
        assert!(!rows.is_empty(), "{filed} has rows");
        let q = parse_query(&format!("under:{start}"));
        assert_eq!(q.refusal(), None, "under:{start}");
        let found = repo
            .ordered_uuids(&q, &[], &[])
            .await
            .unwrap_or_else(|e| panic!("under:{start}: {e}"))
            .uuids;
        missing.extend(
            rows.iter()
                .filter(|r| !found.contains(r))
                .map(|r| format!("under:{start} lacks {r} (filed {filed})")),
        );
    }
    assert!(missing.is_empty(), "{}", missing.join("\n"));
    pool.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tng_filed_documents_are_under_every_place_above() {
    filed_documents_are_under_every_place_above(&fixture_db_path(), "Apple Photos Folder").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn lightroom_filed_documents_are_under_every_place_above() {
    filed_documents_are_under_every_place_above(&lightroom_index_path(), "Lightroom Collection")
        .await;
}

/// `under:` keeps what is under a place, whatever else a query asks: the
/// Library scopes a search to a place and then narrows it by time, by
/// person, to documents or to the rows inside them. For every place of
/// the TNG library that holds anything, and each source's top node (the
/// one the Library names a source's data by), `under:<place> <filter>`
/// is the rows a walk down the tree reaches that `<filter>` alone keeps,
/// and a source's top keeps what `source:` does, the config's own rows
/// aside. `under:` is read off
/// `node_descendants`, which the index's writer keeps; the walk here reads
/// only the rows and filings.
#[tokio::test(flavor = "multi_thread")]
async fn under_a_place_keeps_what_the_tree_puts_there_whatever_else_is_asked() {
    let root = library(&fixture_db_path());
    let pool = open_readonly(&datalib_core::layout::grid_index_db(&root)).await;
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
    let middle: String = test_sql!(
        "SELECT substr(touched_at_utc, 1, 10) FROM datalib_nodes \
          WHERE touched_at_utc IS NOT NULL ORDER BY touched_at_utc \
          LIMIT 1 OFFSET (SELECT count(touched_at_utc) / 2 FROM datalib_nodes)"
    )
    .query_scalar()
    .fetch_one(&pool)
    .await
    .expect("find the middle of the library's times");
    let filters = [
        String::new(),
        "is:document".to_string(),
        "-is:document".to_string(),
        format!("after:{middle}"),
        format!("before:{middle}"),
        "with:riker".to_string(),
        format!("is:document after:{middle} with:riker"),
    ];
    let mut kept_by = Vec::new();
    for filter in &filters {
        kept_by.push(if filter.is_empty() {
            test_sql!("SELECT uuid FROM datalib_nodes ORDER BY uuid")
                .query_scalar()
                .fetch_all(&pool)
                .await
                .expect("list every row")
        } else {
            found(filter.clone()).await
        });
    }
    assert!(
        kept_by.iter().all(|k| !k.is_empty()),
        "every filter keeps a row of the library"
    );

    let places: Vec<String> = test_sql!(
        "SELECT p.uuid FROM datalib_nodes p \
          WHERE (p.document_uuid IS NULL OR p.document_uuid = p.uuid) \
            AND (EXISTS (SELECT 1 FROM datalib_nodes c WHERE c.parent_uuid = p.uuid) \
              OR EXISTS (SELECT 1 FROM node_filings f WHERE f.under_uuid = p.uuid)) \
          ORDER BY p.uuid"
    )
    .query_scalar()
    .fetch_all(&pool)
    .await
    .expect("list the places that hold anything");
    let sources: Vec<String> = test_sql!(
        "SELECT DISTINCT source_id FROM datalib_nodes \
          WHERE source_id IS NOT NULL AND provider <> 'datalib' ORDER BY 1"
    )
    .query_scalar()
    .fetch_all(&pool)
    .await
    .expect("list the sources");
    assert!(
        places.len() > 20 && sources.len() > 5,
        "the library holds places"
    );

    let mut wrong = Vec::new();
    let mut check = |q: String, want: Vec<String>, got: Vec<String>| {
        if want != got {
            let lacks: Vec<&String> = want.iter().filter(|u| !got.contains(u)).collect();
            let extra: Vec<&String> = got.iter().filter(|u| !want.contains(u)).collect();
            wrong.push(format!("{q}: lacks {lacks:?}, has besides {extra:?}"));
        }
    };
    for place in &places {
        let under: Vec<String> = test_sql!(
            "WITH RECURSIVE below(uuid) AS (SELECT ?1 \
               UNION SELECT c.uuid FROM datalib_nodes c JOIN below ON c.parent_uuid = below.uuid \
               UNION SELECT f.node_uuid FROM node_filings f JOIN below ON f.under_uuid = below.uuid) \
             SELECT uuid FROM datalib_nodes \
              WHERE uuid IN (SELECT uuid FROM below) OR document_uuid IN (SELECT uuid FROM below) \
              ORDER BY uuid"
        )
        .query_scalar()
        .bind(place)
        .fetch_all(&pool)
        .await
        .expect("walk down from the place");
        for (filter, kept) in filters.iter().zip(&kept_by) {
            let want: Vec<String> = under.iter().filter(|u| kept.contains(u)).cloned().collect();
            let q = format!("under:{place} {filter}");
            let got = found(q.clone()).await;
            check(q, want, got);
        }
    }
    // A group's own rows, its Source and Steps, carry its id but sit in
    // *Manage*, not under its data, and so does what went wrong with a
    // step's run, which is under the step.
    let config_rows: Vec<String> = test_sql!(
        "SELECT uuid FROM datalib_nodes WHERE provider = 'datalib' \
            OR parent_uuid IN (SELECT uuid FROM datalib_nodes \
                                WHERE provider = 'datalib' AND kind = 'Step')"
    )
    .query_scalar()
    .fetch_all(&pool)
    .await
    .expect("list the config's rows");
    assert!(
        !config_rows.is_empty(),
        "the library is indexed with its config"
    );
    let of_the_source = |uuids: Vec<String>| -> Vec<String> {
        uuids
            .into_iter()
            .filter(|u| !config_rows.contains(u))
            .collect()
    };
    for source in &sources {
        let top = datalib_uri::library::source_data_uuid(source);
        for filter in &filters {
            let q = format!("under:{top} {filter}");
            let want = of_the_source(found(format!("source:{source} {filter}")).await);
            assert!(
                !want.is_empty() || !filter.is_empty(),
                "source:{source} keeps a row"
            );
            let got = of_the_source(found(q.clone()).await);
            check(q, want, got);
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    pool.close().await;
}

/// The Library's count beside every node of the TNG library, a source's
/// data included, is how many rows are below it: what a walk down the tree
/// reaches, less the node itself, and for a source's data every row of the
/// source but the config's own and the problems under its steps; and its
/// bytes are those rows' sizes, its own included. The counts are read off
/// `node_counts`, which the index's writer keeps; the walk reads only the
/// rows and filings.
#[tokio::test(flavor = "multi_thread")]
async fn each_nodes_count_is_the_rows_below_it() {
    let root = library(&fixture_db_path());
    let pool = open_readonly(&datalib_core::layout::grid_index_db(&root)).await;
    let repo = DoltRepo::open(root.clone()).await.expect("open the repo");
    let nodes: Vec<String> = test_sql!(
        "SELECT uuid FROM datalib_nodes \
          WHERE document_uuid IS NULL OR document_uuid = uuid ORDER BY uuid"
    )
    .query_scalar()
    .fetch_all(&pool)
    .await
    .expect("list the nodes outside documents");
    let sources: Vec<String> = test_sql!(
        "SELECT DISTINCT source_id FROM datalib_nodes \
          WHERE source_id IS NOT NULL AND provider <> 'datalib' ORDER BY 1"
    )
    .query_scalar()
    .fetch_all(&pool)
    .await
    .expect("list the sources");
    let mut want: Vec<(String, i64)> = Vec::new();
    let mut want_bytes: Vec<(String, i64)> = Vec::new();
    for node in &nodes {
        let (below, bytes): (i64, i64) = test_sql!(
            "WITH RECURSIVE below(uuid) AS (SELECT ?1 \
               UNION SELECT c.uuid FROM datalib_nodes c JOIN below ON c.parent_uuid = below.uuid \
               UNION SELECT f.node_uuid FROM node_filings f JOIN below ON f.under_uuid = below.uuid) \
             SELECT count(*) - 1, coalesce(sum(size_bytes), 0) FROM datalib_nodes \
              WHERE uuid IN (SELECT uuid FROM below) OR document_uuid IN (SELECT uuid FROM below)"
        )
        .query_as()
        .bind(node)
        .fetch_one(&pool)
        .await
        .expect("walk down from the node");
        want.push((node.clone(), below));
        want_bytes.push((node.clone(), bytes));
    }
    for source in &sources {
        let rows: i64 = test_sql!(
            "SELECT count(*) FROM datalib_nodes WHERE source_id = ? AND provider <> 'datalib' \
                AND (parent_uuid IS NULL OR parent_uuid NOT IN (SELECT uuid FROM datalib_nodes \
                      WHERE provider = 'datalib' AND kind = 'Step'))"
        )
        .query_scalar()
        .bind(source)
        .fetch_one(&pool)
        .await
        .expect("count the source's rows");
        let top = datalib_uri::library::source_data_uuid(source);
        let walked = want.iter().find(|(u, _)| *u == top).map(|(_, n)| *n);
        assert_eq!(
            walked,
            Some(rows),
            "every row of {source} is below its data"
        );
    }
    assert!(
        want.iter().any(|(_, n)| *n > 100) && sources.len() > 5,
        "the library holds nodes with much below them"
    );
    let asked: Vec<String> = want.iter().map(|(u, _)| u.clone()).collect();
    let got = repo.below(&asked).await.expect("read the counts");
    let wrong: Vec<String> = want
        .iter()
        .filter(|(u, n)| got.get(u).map(|b| b.items) != Some(*n))
        .map(|(u, n)| format!("{u}: counted {:?}, {n} below", got.get(u)))
        .chain(
            want_bytes
                .iter()
                .filter(|(u, b)| got.get(u).map(|g| g.bytes) != Some(*b))
                .map(|(u, b)| format!("{u}: summed {:?}, {b} bytes", got.get(u))),
        )
        .collect();
    assert!(
        want_bytes.iter().any(|(_, b)| *b > 10_000),
        "the library holds nodes with much text below them"
    );
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    pool.close().await;
}
