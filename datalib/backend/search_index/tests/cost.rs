//! What the search index does to file a change follows the change, not
//! the document: a message appended to a conversation of 1,000 messages
//! writes what one appended to a conversation of 10 does, in the keyword
//! index and in the inference cache. And a search for a rare word beside a
//! common one costs what the rare one does. Counted by `datalib_sql_work`,
//! each statement by its name.

use std::path::PathBuf;

use datalib_search_index::chunk::four_bytes_a_token;
use datalib_search_index::{
    ChangedNodes, ChunkedDoc, FiledImage, Index, IndexDoc, IndexKey, IndexSection, InferenceCache,
    MessageHit, Reader, Term, WordCounts, OWN_PICTURE,
};
use datalib_sql_work::ByTag;

/// A conversation of `n` messages under a heading that is no message's.
fn chat(n: usize) -> IndexDoc {
    let mut sections = vec![IndexSection {
        order_key: String::new(),
        parts: Vec::new(),
        uuid: None,
        text: "# Ten Forward\n".into(),
        lead: None,
    }];
    sections.extend((0..n).map(|i| IndexSection {
        order_key: format!("{i:06}"),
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
    let mut doc = chat(n + 1);
    doc.sections.drain(..=n);
    let uuids = vec![format!("m{n}")];
    let appended = [ChangedNodes { doc, uuids }];
    let (put, counted) = datalib_sql_work::counted(index.put_nodes(&appended)).await;
    put.unwrap();
    index.close().await;
    counted.expect("this test counts").statements
}

/// The rows each statement changed or answered, and the rows it walked.
fn rows(by: &ByTag) -> Vec<(String, u64, u64)> {
    by.iter()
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

/// What filing one picture again did, by name, in a cache holding
/// `others` pictures besides it.
async fn filing_a_picture_among(others: usize) -> ByTag {
    datalib_sql_work::budget::start_counting();
    let dir = tempfile::tempdir().unwrap();
    let cache = InferenceCache::open(&dir.path().join("cache.sqlite"))
        .await
        .unwrap();
    let photos: Vec<FiledImage> = (0..=others)
        .map(|i| FiledImage {
            node_uuid: format!("p{i}"),
            picture: OWN_PICTURE.into(),
            document_uuid: format!("p{i}"),
            render: "r".into(),
            embedded: Ok(format!("h{i}")),
        })
        .collect();
    cache.file_images("images", "lr", &photos).await.unwrap();
    let (filed, counted) =
        datalib_sql_work::counted(cache.file_images("images", "lr", &photos[..1])).await;
    filed.unwrap();
    cache.close().await;
    counted.expect("this test counts").statements
}

/// Filing a batch of pictures read every picture filed for the model once
/// for each in the batch: 2 seconds for 32 beside 120,000, longer than
/// embedding them took.
#[tokio::test]
async fn filing_a_picture_costs_the_same_in_a_full_cache() {
    let alone = filing_a_picture_among(0).await;
    let crowded = filing_a_picture_among(2_000).await;
    assert!(alone.contains_key("search_index.images.count_filed_again"));
    assert_eq!(
        rows(&crowded),
        rows(&alone),
        "\nalone:\n{}\nbeside 2,000:\n{}",
        datalib_sql_work::budget::table(&alone),
        datalib_sql_work::budget::table(&crowded)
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

/// A page about the warp core, whose heading and rows say it between them.
fn page(uuid: &str, texts: &[&str]) -> IndexDoc {
    IndexDoc {
        document_uuid: uuid.into(),
        title: uuid.into(),
        sections: texts
            .iter()
            .enumerate()
            .map(|(i, text)| IndexSection {
                order_key: format!("{i:06}"),
                parts: Vec::new(),
                uuid: (i > 0).then(|| format!("{uuid}-{i}")),
                text: format!("{text}\n"),
                lead: None,
            })
            .collect(),
        ..chat(0)
    }
}

/// What the pages holding `words` are, and the nodes looked up by the
/// statements that found them, beside `others` pages holding only the
/// common ones.
async fn searching_beside(others: usize, words: &[&str]) -> (Vec<MessageHit>, u64) {
    let dir = tempfile::tempdir().unwrap();
    let library = library_of(dir.path(), others).await;
    let (hits, ran) = library.search(words, &WordCounts::default()).await;
    (
        hits,
        rows_read(&ran, |plan| {
            !plan.contains("search_fts") && !plan.contains("VIRTUAL TABLE")
        }),
    )
}

/// Two pages holding "dilithium", beside `others` holding only the common
/// words.
async fn library_of(dir: &std::path::Path, others: usize) -> Library {
    let (index, cache) = (dir.join("index.sqlite"), dir.join("cache.sqlite"));
    let mut docs = vec![
        page("log", &["the ship", "a dilithium crystal", "the the crew"]),
        page("list", &["dilithium", "a crew"]),
    ];
    docs.extend((0..others).map(|i| page(&format!("other{i}"), &["the ship", "a crew"])));
    let writer = Index::open(&index).await.unwrap();
    writer.put(&docs).await.unwrap();
    writer.close().await;
    InferenceCache::open(&cache).await.unwrap().close().await;
    Library { index, cache }
}

struct Library {
    index: PathBuf,
    cache: PathBuf,
}

impl Library {
    /// One search of the pages, by a reader of its own as each search has.
    async fn search(&self, words: &[&str], counts: &WordCounts) -> (Vec<MessageHit>, ByTag) {
        datalib_sql_work::budget::start_counting();
        let reader = Reader::open(&self.index, &self.cache).await.unwrap();
        let reader = reader.unwrap().counting_in(counts);
        let terms: Vec<Term> = words.iter().map(|w| format!("\"{w}\"").into()).collect();
        let (hits, counted) =
            datalib_sql_work::counted(reader.page_words(&terms, None, None)).await;
        reader.close().await;
        let ran = counted.expect("this test counts").statements;
        (hits.unwrap(), ran)
    }
}

/// The rows read by the loops `of` picks, by their plans.
fn rows_read(ran: &ByTag, of: impl Fn(&str) -> bool) -> u64 {
    ran.values()
        .flat_map(|w| w.loops.iter())
        .filter(|(plan, _)| of(plan))
        .map(|(_, rows)| rows)
        .sum()
}

/// Every search counted the rows holding each of its words again, to weigh
/// them: over half its time on a library of 1.4 million rows, and all but
/// invisible, since FTS5 counted them inside one step.
#[tokio::test]
async fn a_word_is_counted_once_until_the_index_is_written() {
    const COUNTING: &str = "search_index.read.count_rows_matching";
    let dir = tempfile::tempdir().unwrap();
    let library = library_of(dir.path(), 10).await;
    let counts = WordCounts::default();
    let (first, ran) = library.search(&["the", "dilithium"], &counts).await;
    assert!(ran[COUNTING].runs > 0);
    let (again, ran) = library.search(&["dilithium", "the"], &counts).await;
    assert!(!ran.contains_key(COUNTING), "{:?}", ran[COUNTING]);
    assert_eq!(first, again);

    let writer = Index::open(&library.index).await.unwrap();
    writer.put(&[page("new", &["the crew"])]).await.unwrap();
    writer.close().await;
    let (after, ran) = library.search(&["the", "dilithium"], &counts).await;
    assert!(ran[COUNTING].runs > 0, "the index holds other rows now");
    let (afresh, _) = library
        .search(&["the", "dilithium"], &WordCounts::default())
        .await;
    assert_eq!(after, afresh);
    assert_ne!(after[0].score, first[0].score);
}

/// "the" was read through, every row that holds it, to find it in the two
/// pages a rarer word had left.
#[tokio::test]
async fn a_few_pages_are_asked_for_a_common_word_and_its_list_is_not_read() {
    let mut read = Vec::new();
    for others in [3_000, 6_000] {
        let dir = tempfile::tempdir().unwrap();
        let library = library_of(dir.path(), others).await;
        let counts = WordCounts::default();
        library.search(&["the", "dilithium"], &counts).await;
        let (hits, ran) = library.search(&["dilithium", "the"], &counts).await;
        assert_eq!(hits.len(), 1);
        read.push(rows_read(&ran, |plan| {
            plan.contains("search_fts VIRTUAL TABLE")
        }));
    }
    assert!(read[0] > 0 && read[0] < 50, "{read:?}");
    assert_eq!(read[0], read[1]);
}

/// "the" is in most of a library. A search typing it first looked up every
/// row that holds it, once for each such word, though the rare word beside
/// it left two pages to look in.
#[tokio::test]
async fn a_common_word_is_looked_for_only_where_the_rare_one_is() {
    let typed = ["the", "a", "dilithium", "crew"];
    let (_, few) = searching_beside(10, &typed).await;
    let (hits, many) = searching_beside(1_000, &typed).await;
    assert_eq!(hits.len(), 1, "one page holds every word: {hits:?}");
    assert_eq!(hits[0].document_uuid, "log");
    assert!(few > 0, "nothing was counted");
    assert_eq!(
        many, few,
        "rows looked up beside 1,000 pages, and beside 10"
    );
}

/// The order words are looked for in is not the order they are scored in.
#[tokio::test]
async fn the_order_words_are_typed_in_changes_no_hit() {
    let (typed, _) = searching_beside(50, &["a", "crew", "dilithium"]).await;
    assert_eq!(typed.len(), 2);
    for words in [["dilithium", "crew", "a"], ["crew", "a", "dilithium"]] {
        let (hits, _) = searching_beside(50, &words).await;
        let places = |hits: &[MessageHit]| -> Vec<(String, Option<String>)> {
            hits.iter()
                .map(|h| (h.document_uuid.clone(), h.uuid.clone()))
                .collect()
        };
        assert_eq!(places(&hits), places(&typed), "{words:?}");
        for (a, b) in hits.iter().zip(&typed) {
            assert!((a.score - b.score).abs() < 1e-9, "{a:?} {b:?}");
        }
    }
}
