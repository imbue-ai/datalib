//! What the search index does to file a change follows the change, not
//! the document: a message appended to a conversation of 1,000 messages
//! writes what one appended to a conversation of 10 does, in the keyword
//! index and in the inference cache. Counted by `datalib_sql_work`, each
//! statement by its name.

use datalib_search_index::chunk::four_bytes_a_token;
use datalib_search_index::{ChunkedDoc, Index, IndexDoc, IndexKey, IndexSection, InferenceCache};
use datalib_sql_work::ByTag;

/// A conversation of `n` messages under a heading that is no message's.
fn chat(n: usize) -> IndexDoc {
    let mut sections = vec![IndexSection {
        parts: Vec::new(),
        uuid: None,
        text: "# Ten Forward\n".into(),
        lead: None,
    }];
    sections.extend((0..n).map(|i| IndexSection {
        parts: Vec::new(),
        uuid: Some(format!("m{i}")),
        text: format!("Riker\n\nmessage {i} about the warp core\n\n"),
        lead: Some("Riker".into()),
    }));
    IndexDoc {
        source_id: "chat".into(),
        document_uuid: "c1".into(),
        key: IndexKey::drawn_now(format!("h{n}")),
        title: "Ten Forward".into(),
        head: None,
        context: String::new(),
        sections,
    }
}

/// What the statements did to file one message appended to a
/// conversation of `n`, by name.
async fn appending_one_to(n: usize) -> ByTag {
    datalib_sql_work::budget::start_counting();
    let dir = tempfile::tempdir().unwrap();
    let index = Index::open(&dir.path().join("index.sqlite")).await.unwrap();
    index.put(&[chat(n)]).await.unwrap();
    let (put, counted) = datalib_sql_work::counted(index.put(&[chat(n + 1)])).await;
    put.unwrap();
    index.close().await;
    counted.expect("this test counts").statements
}

/// The statement that reads the hashes held for the document's nodes, to
/// compare each node's against: one small row per node.
const HELD_HASHES: &str = "search_index.store.find_nodes_of_batch";

/// The rows each statement changed or answered, and the rows it walked,
/// but [`HELD_HASHES`]'.
fn rows(by: &ByTag) -> Vec<(String, u64, u64)> {
    by.iter()
        .filter(|(name, _)| *name != HELD_HASHES)
        .map(|(name, w)| (name.clone(), w.rows, w.rows_scanned))
        .collect()
}

#[tokio::test]
async fn an_appended_message_costs_the_same_in_a_long_conversation() {
    let short = appending_one_to(10).await;
    let long = appending_one_to(1_000).await;
    assert!(!short.is_empty(), "nothing was counted");
    assert_eq!(
        rows(&long),
        rows(&short),
        "\n10 messages:\n{}\n1,000 messages:\n{}",
        datalib_sql_work::budget::table(&short),
        datalib_sql_work::budget::table(&long)
    );
    assert_eq!(long[HELD_HASHES].rows, 1_001, "one row per node held");
}

/// What cutting and filing one message appended to a conversation of `n`
/// did, by name.
async fn cutting_one_appended_to(n: usize) -> ByTag {
    datalib_sql_work::budget::start_counting();
    let dir = tempfile::tempdir().unwrap();
    let cache = InferenceCache::open(&dir.path().join("cache.sqlite"))
        .await
        .unwrap();
    let model = datalib_search_index::model_key();
    let first = ChunkedDoc::cut(&chat(n), &four_bytes_a_token).unwrap();
    cache.file_chunks(&model, &[first]).await.unwrap();
    let grown = chat(n + 1);
    let ((), counted) = datalib_sql_work::counted(async {
        let filed = cache
            .cut_nodes(&model, std::slice::from_ref(&grown.document_uuid))
            .await
            .unwrap();
        let cut = ChunkedDoc::cut_changed(&grown, &filed["c1"], &four_bytes_a_token).unwrap();
        assert_eq!(cut.chunks.len(), 1, "one message, one chunk");
        cache.file_chunks(&model, &[cut]).await.unwrap();
    })
    .await;
    cache.close().await;
    counted.expect("this test counts").statements
}

/// The statements that read the nodes filed for the document, one small
/// row per node: to decide which to cut, and in the filing, to find the
/// nodes the document no longer has.
const CUT_HASHES: [&str; 2] = [
    "search_index.chunks.list_cut_nodes_of_documents",
    "search_index.chunks.list_cut_nodes_of_document",
];

#[tokio::test]
async fn an_appended_message_is_cut_alone_in_a_long_conversation() {
    let short = cutting_one_appended_to(10).await;
    let long = cutting_one_appended_to(1_000).await;
    let but_the_hashes = |by: &ByTag| -> Vec<(String, u64, u64)> {
        by.iter()
            .filter(|(name, _)| !CUT_HASHES.contains(&name.as_str()))
            .map(|(name, w)| (name.clone(), w.rows, w.rows_scanned))
            .collect()
    };
    assert_eq!(
        but_the_hashes(&long),
        but_the_hashes(&short),
        "\n10 messages:\n{}\n1,000 messages:\n{}",
        datalib_sql_work::budget::table(&short),
        datalib_sql_work::budget::table(&long)
    );
    for name in CUT_HASHES {
        assert_eq!(long[name].rows, 1_001, "{name}: one row per node filed");
    }
}

/// The rows `cut_nodes` walked to read one small document's nodes from a
/// cache holding `others` documents besides it.
async fn reading_one_cut_among(others: usize) -> u64 {
    datalib_sql_work::budget::start_counting();
    let dir = tempfile::tempdir().unwrap();
    let cache = InferenceCache::open(&dir.path().join("cache.sqlite"))
        .await
        .unwrap();
    let model = datalib_search_index::model_key();
    let docs: Vec<ChunkedDoc> = (0..=others)
        .map(|i| {
            let doc = IndexDoc {
                document_uuid: format!("d{i}"),
                ..chat(2)
            };
            ChunkedDoc::cut(&doc, &four_bytes_a_token).unwrap()
        })
        .collect();
    cache.file_chunks(&model, &docs).await.unwrap();
    let (filed, counted) =
        datalib_sql_work::counted(cache.cut_nodes(&model, &["d0".to_string()])).await;
    assert_eq!(filed.unwrap()["d0"].len(), 3, "the document's three nodes");
    cache.close().await;
    counted.expect("this test counts").statements["search_index.chunks.list_cut_nodes_of_documents"]
        .rows_scanned
}

/// Reading the nodes cut for a batch of documents walked every document
/// the cache held for the model: 4 seconds a batch of 200 in a cache of
/// 180,000, which an `embed` of a large source pays once a batch.
#[tokio::test]
async fn reading_a_documents_cut_nodes_costs_the_same_in_a_full_cache() {
    let alone = reading_one_cut_among(0).await;
    let crowded = reading_one_cut_among(2_000).await;
    assert_eq!(
        crowded, alone,
        "rows walked beside 2,000 other documents, and alone"
    );
}

/// The steps a sweep's delete took to drop `unnamed` vectors, their
/// documents gone, from a cache where 2,000 documents' chunks name theirs.
async fn sweeping(unnamed: usize) -> u64 {
    datalib_sql_work::budget::start_counting();
    let dir = tempfile::tempdir().unwrap();
    let cache = InferenceCache::open(&dir.path().join("cache.sqlite"))
        .await
        .unwrap();
    let model = datalib_search_index::model_key();
    let docs: Vec<ChunkedDoc> = (0..2_000 + unnamed)
        .map(|i| {
            let mut doc = chat(1);
            doc.document_uuid = format!("d{i:04}");
            doc.sections[1].text = format!("Riker\n\nmessage {i} about the warp core\n\n");
            ChunkedDoc::cut(&doc, &four_bytes_a_token).unwrap()
        })
        .collect();
    cache.file_chunks(&model, &docs).await.unwrap();
    let named = docs
        .iter()
        .flat_map(|d| &d.chunks)
        .map(|c| c.hash.clone())
        .collect::<std::collections::BTreeSet<_>>();
    assert!(named.len() >= docs.len(), "each document names its own");
    let vectors: Vec<(String, Vec<f32>)> =
        named.into_iter().map(|hash| (hash, vec![1.0])).collect();
    cache.put(&model, &vectors).await.unwrap();
    let gone: Vec<String> = docs[2_000..]
        .iter()
        .map(|d| d.document_uuid.clone())
        .collect();
    cache.delete_chunked(&gone).await.unwrap();
    let (gone, counted) =
        datalib_sql_work::counted(cache.sweep(std::slice::from_ref(&model))).await;
    assert_eq!(gone.unwrap(), unnamed as u64);
    cache.close().await;
    counted.expect("this test counts").statements["search_index.chunks.delete_unnamed_vectors"]
        .vm_steps
}

/// The sweep after a change to what is embedded drops most of a cache's
/// vectors. Each one dropped read every vector kept: 800,000 of them
/// beside a million kept was a delete of 13 hours.
#[tokio::test]
async fn a_swept_vector_costs_the_same_whatever_is_kept() {
    let some = sweeping(1_000).await;
    let more = sweeping(1_500).await;
    let each = (more - some) / 500;
    assert!(
        each < 200,
        "{each} steps for each vector swept, beside 2,000 kept"
    );
}

/// The rows each statement of a sweep walked after one short document was
/// edited beside a conversation of `n` messages.
async fn sweeping_after_an_edit_beside(n: usize) -> Vec<(String, u64)> {
    datalib_sql_work::budget::start_counting();
    let dir = tempfile::tempdir().unwrap();
    let cache = InferenceCache::open(&dir.path().join("cache.sqlite"))
        .await
        .unwrap();
    let model = datalib_search_index::model_key();
    let note = |text: &str| {
        let mut doc = chat(1);
        doc.document_uuid = "note".into();
        doc.key = IndexKey::drawn_now(text);
        doc.sections[1].text = text.into();
        ChunkedDoc::cut(&doc, &four_bytes_a_token).unwrap()
    };
    let docs = [
        ChunkedDoc::cut(&chat(n), &four_bytes_a_token).unwrap(),
        note("shore leave"),
    ];
    cache.file_chunks(&model, &docs).await.unwrap();
    let vectors: std::collections::BTreeMap<String, Vec<f32>> = docs
        .iter()
        .flat_map(|d| &d.chunks)
        .map(|c| (c.hash.clone(), vec![1.0]))
        .collect();
    assert!(vectors.len() > n, "each message has a vector of its own");
    cache
        .put(&model, &vectors.into_iter().collect::<Vec<_>>())
        .await
        .unwrap();
    cache
        .file_chunks(&model, &[note("shore leave is cancelled")])
        .await
        .unwrap();
    let (gone, counted) =
        datalib_sql_work::counted(cache.sweep(std::slice::from_ref(&model))).await;
    assert_eq!(gone.unwrap(), 0);
    cache.close().await;
    counted
        .expect("this test counts")
        .statements
        .into_iter()
        .map(|(name, w)| (name, w.rows_scanned))
        .collect()
}

/// Every index step swept the whole cache, 2 to 10 seconds of a library
/// of 2 million chunks, for one message edited or none.
#[tokio::test]
async fn a_sweep_after_an_edit_costs_the_same_in_a_full_cache() {
    assert_eq!(
        sweeping_after_an_edit_beside(1_000).await,
        sweeping_after_an_edit_beside(20).await
    );
}
