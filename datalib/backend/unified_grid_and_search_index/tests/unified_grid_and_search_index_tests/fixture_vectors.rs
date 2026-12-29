//! The document vectors the TNG fixture's search index holds, and the
//! joins the embedding map depends on: each vector names a document the
//! grid knows, and a filter on the map matches the documents its terms do.

use std::collections::BTreeSet;
use std::sync::Arc;

use datalib_runtime::layout::{grid_index_db, inference_cache_db};
use datalib_search_index::{model_key, Reader};
use datalib_sql::test_sql;
use datalib_store_dump::open_readonly;
use datalib_unified_grid_and_search_index::dolt_repo::DoltRepo;
use datalib_unified_grid_and_search_index::query::parse_query;
use datalib_unified_grid_and_search_index::repo::IndexRepo;

async fn document_uuids_of(repo: &DoltRepo) -> BTreeSet<String> {
    repo.document_rows()
        .await
        .expect("document rows")
        .into_iter()
        .map(|r| r.document_uuid)
        .collect()
}

#[tokio::test]
async fn every_embedded_document_has_one_unit_vector_and_a_datalib_node() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    datalib_search_fixture::materialize_root(root);

    let reader = Reader::open(&grid_index_db(root), &inference_cache_db(root))
        .await
        .expect("open the search index")
        .expect("the fixture has a search index");
    let model = model_key();
    let held = reader.held(&model).await.expect("held vectors");
    let (documents, embedded) = reader.coverage(&model).await.expect("coverage");
    reader.close().await;

    assert_eq!(held.dim, 768, "embeddinggemma's width");
    let (ids, vectors) = held.document_vectors();
    assert!(!ids.is_empty(), "the fixture embeds its documents");
    assert_eq!(vectors.len(), ids.len() * held.dim);
    let distinct: BTreeSet<&String> = ids.iter().collect();
    assert_eq!(distinct.len(), ids.len(), "a document appears once");
    assert_eq!(embedded, documents, "the fixture embeds everything");
    assert_eq!(ids.len() as u64, embedded);

    for (i, v) in vectors.chunks(held.dim).enumerate() {
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-4, "{}: norm {norm}", ids[i]);
    }

    let repo = DoltRepo::open(Arc::new(root.to_path_buf()))
        .await
        .expect("open the grid");
    let grid = document_uuids_of(&repo).await;
    let orphans: Vec<&String> = ids.iter().filter(|id| !grid.contains(*id)).collect();
    assert!(
        orphans.is_empty(),
        "vectors with no document row: {orphans:?}"
    );
}

/// The Library says of every node how much of what search holds under it
/// is embedded: in the fixture, which embeds everything, all of it.
#[tokio::test]
async fn each_node_counts_what_is_embedded_under_it() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    datalib_search_fixture::materialize_root(root);
    let pool = open_readonly(&grid_index_db(root)).await;
    let want: Vec<(String, i64)> = test_sql!(
        "SELECT a.ancestor_uuid, count(*) FROM node_descendants a \
           JOIN search_documents s ON s.document_uuid = a.node_uuid \
           JOIN (SELECT DISTINCT doc_id, uuid FROM search_nodes WHERE order_key IS NOT NULL) n \
             ON n.doc_id = s.doc_id GROUP BY a.ancestor_uuid"
    )
    .query_as()
    .fetch_all(&pool)
    .await
    .expect("count what search holds under each node");
    pool.close().await;
    assert!(want.iter().any(|(_, n)| *n > 100), "{want:?}");
    let repo = DoltRepo::open(Arc::new(root.to_path_buf()))
        .await
        .expect("open the grid");
    let nodes: Vec<String> = want.iter().map(|(node, _)| node.clone()).collect();
    let got = repo.below(&nodes).await.expect("read the counts");
    for (node, n) in want {
        let below = got[&node];
        assert_eq!((below.searched, below.embedded), (n, n), "{node}");
    }
}

/// A filter on the map is answered by `matching_documents`: the
/// documents behind every row the structured terms match, and nothing
/// else.
#[tokio::test]
async fn matching_documents_follows_the_structured_terms() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    datalib_search_fixture::copy_grid_index(root);
    let repo = DoltRepo::open(Arc::new(root.to_path_buf()))
        .await
        .expect("open the grid");
    let docs = repo.document_rows().await.expect("document rows");
    let source = docs
        .iter()
        .find(|d| d.source_id != "datalib")
        .expect("a document from a source")
        .source_id
        .clone();

    let all = repo
        .matching_documents(&parse_query(""))
        .await
        .expect("match all");
    for d in &docs {
        assert!(
            all.contains(&d.document_uuid),
            "{} unmatched",
            d.document_uuid
        );
    }

    let only = repo
        .matching_documents(&parse_query(&format!("source:{source}")))
        .await
        .expect("match one source");
    assert!(!only.is_empty());
    for d in &docs {
        assert_eq!(
            only.contains(&d.document_uuid),
            d.source_id == source,
            "{} under source:{source}",
            d.document_uuid
        );
    }
}
