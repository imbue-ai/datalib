//! The reader against an index and cache the writers filled.

use std::collections::HashMap;
use std::sync::Arc;

use datalib_search_index::{
    chunk::{chunk_hash, four_bytes_a_token},
    ChunkedDoc, FiledImage, Index, IndexDoc, IndexSection, InferenceCache, Kept, KeptDocuments,
    Reader, WordsQuery,
};
use datalib_sql::{test_sql_id, Sql};

fn doc(source: &str, uuid: &str, sections: &[(Option<&str>, &str)]) -> IndexDoc {
    IndexDoc {
        source_id: source.into(),
        document_uuid: uuid.into(),
        key: datalib_search_index::IndexKey::drawn_now(format!("hash-{uuid}")),
        title: "Ten Forward".into(),
        head: None,
        context: String::new(),
        sections: sections
            .iter()
            .map(|(uuid, text)| IndexSection {
                parts: Vec::new(),
                uuid: uuid.map(str::to_string),
                text: text.to_string(),
                lead: None,
            })
            .collect(),
    }
}

fn thread() -> IndexDoc {
    doc(
        "mail",
        "thread",
        &[
            (None, "# Ten Forward\n"),
            (Some("m1"), "the warp core is stable\n"),
            (Some("m2"), "deck twelve reports a coolant leak\n"),
        ],
    )
}

struct Fixture {
    dir: tempfile::TempDir,
    reader: Reader,
}

impl Fixture {
    fn index_path(&self) -> std::path::PathBuf {
        self.dir.path().join("index.sqlite")
    }

    fn cache_path(&self) -> std::path::PathBuf {
        self.dir.path().join("cache.sqlite")
    }

    /// Indexes `docs`, cuts them as their `embed` would, and caches
    /// `vectors`, as a sync does after the reader has read.
    async fn sync(&self, docs: &[IndexDoc], vectors: &[(String, Vec<f32>)]) {
        let index = Index::open(&self.index_path()).await.unwrap();
        index.put(docs).await.unwrap();
        index.close().await;
        let cache = InferenceCache::open(&self.cache_path()).await.unwrap();
        cache
            .file_chunks(&datalib_search_index::model_key(), &cut(docs))
            .await
            .unwrap();
        cache
            .put(&datalib_search_index::model_key(), vectors)
            .await
            .unwrap();
        cache.close().await;
    }
}

fn cut(docs: &[IndexDoc]) -> Vec<ChunkedDoc> {
    docs.iter()
        .map(|d| ChunkedDoc::cut(d, &four_bytes_a_token).unwrap())
        .collect()
}

/// The hash of `doc`'s one chunk.
fn only_chunk(doc: &IndexDoc) -> String {
    let prompted = doc.prompted(&four_bytes_a_token).unwrap();
    assert_eq!(prompted.len(), 1, "{} is one chunk", doc.document_uuid);
    prompted[0].hash.clone()
}

/// `docs` in the keyword index, each cut into chunks as its `embed` cuts
/// it, and `vectors` cached.
async fn fixture(docs: &[IndexDoc], vectors: &[(String, Vec<f32>)]) -> Fixture {
    fixture_cut(docs, docs, vectors).await
}

/// [`fixture`] with only `cut` cut into chunks: a document its `embed`
/// has not reached, or one cut from another rendering.
async fn fixture_cut(
    docs: &[IndexDoc],
    cut: &[IndexDoc],
    vectors: &[(String, Vec<f32>)],
) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let index_path = dir.path().join("index.sqlite");
    let cache_path = dir.path().join("cache.sqlite");
    let index = Index::open(&index_path).await.unwrap();
    index.put(docs).await.unwrap();
    index.close().await;
    let cache = InferenceCache::open(&cache_path).await.unwrap();
    cache
        .file_chunks(&datalib_search_index::model_key(), &self::cut(cut))
        .await
        .unwrap();
    cache
        .put(&datalib_search_index::model_key(), vectors)
        .await
        .unwrap();
    cache.close().await;
    let reader = Reader::open(&index_path, &cache_path)
        .await
        .unwrap()
        .unwrap();
    Fixture { dir, reader }
}

/// `v` as search holds it: in half precision.
fn half(v: &[f32]) -> Vec<u16> {
    v.iter()
        .map(|x| datalib_search_index::half::from_f32(*x))
        .collect()
}

fn terms(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| format!("\"{w}\"")).collect()
}

/// Every word, each whole, in one message.
fn all_of(words: &[&str]) -> WordsQuery {
    WordsQuery::every(&terms(words)).unwrap()
}

fn ids(hits: &[datalib_search_index::MessageHit]) -> Vec<&str> {
    hits.iter().map(|h| h.document_uuid.as_str()).collect()
}

/// A hit is a message holding every word, and names that message: a
/// thread that says the words in different messages is not one.
#[tokio::test]
async fn a_hit_is_a_message_holding_every_word() {
    let t = thread();
    let both = doc(
        "mail",
        "both",
        &[
            (Some("b0"), "tea\n"),
            (Some("b1"), "the warp core coolant\n"),
        ],
    );
    let f = fixture(&[t, both], &[]).await;
    let spread = f
        .reader
        .words(&all_of(&["warp", "coolant"]), None, None)
        .await
        .unwrap();
    assert_eq!(ids(&spread), ["both"]);
    let one = f
        .reader
        .words(&all_of(&["coolant"]), None, None)
        .await
        .unwrap();
    let thread_hit = one.iter().find(|h| h.document_uuid == "thread").unwrap();
    assert_eq!(
        thread_hit.uuid.as_deref(),
        Some("m2"),
        "the message saying it"
    );
    f.reader.close().await;
}

/// A document answers once, at its best message, and the cut counts
/// documents; `among` and an excluded word narrow what is ranked.
#[tokio::test]
async fn a_document_answers_once_at_its_best_message() {
    let many = doc(
        "mail",
        "many",
        &[
            (Some("m1"), "warp\n"),
            (Some("m2"), "warp warp warp\n"),
            (Some("m3"), "warp and a breach\n"),
        ],
    );
    let other = doc("mail", "other", &[(Some("o1"), "warp drive\n")]);
    let f = fixture(&[many.clone(), other], &[]).await;
    let hits = f
        .reader
        .words(&all_of(&["warp"]), None, None)
        .await
        .unwrap();
    let mut found = ids(&hits);
    found.sort();
    assert_eq!(found, ["many", "other"]);
    let best = hits.iter().find(|h| h.document_uuid == "many").unwrap();
    assert_eq!(best.uuid.as_deref(), Some("m2"), "warp warp warp");
    let kept = only_document("other");
    let narrowed = f
        .reader
        .words(&all_of(&["warp"]), None, Some(&kept))
        .await
        .unwrap();
    assert_eq!(ids(&narrowed), ["other"]);
    let not_breach = f
        .reader
        .words(
            &WordsQuery {
                anywhere: "{title body} : (\"breach\" NOT \"warp\")".into(),
                title: "{title} : (\"breach\" NOT \"warp\")".into(),
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(not_breach.is_empty(), "the breach is said with warp");
    f.reader.close().await;
}

#[tokio::test]
async fn a_source_left_out_is_not_matched() {
    let other = doc("slack", "chat", &[(Some("c1"), "warp drive online\n")]);
    let f = fixture(&[thread(), other], &[]).await;
    let only_slack = ["slack".to_string()];
    let found = f
        .reader
        .words(&all_of(&["warp"]), Some(&only_slack), None)
        .await
        .unwrap();
    assert_eq!(ids(&found), ["chat"]);
    f.reader.close().await;
}

/// A chunk with a cached vector is held, unit length, with the messages it
/// covers; one the cache lacks is not, and neither is a document left with
/// no chunk.
#[tokio::test]
async fn held_vectors_are_the_cached_chunks_with_their_messages() {
    let t = thread();
    let text: String = t.sections.iter().map(|s| s.text.as_str()).collect();
    let hash = chunk_hash(&t.title, &text);
    let unembedded = doc("mail", "draft", &[(Some("d1"), "not yet embedded\n")]);
    let f = fixture(&[t, unembedded], &[(hash, vec![3.0, 4.0])]).await;
    let held = f
        .reader
        .held(&datalib_search_index::model_key())
        .await
        .unwrap();
    assert_eq!(held.dim, 2);
    let embedded: Vec<_> = held.embedded().collect();
    assert_eq!(embedded.len(), 1);
    let d = embedded[0];
    assert_eq!(d.document_uuid, "thread");
    assert_eq!(held.vector(d, 0), half(&[0.6, 0.8]));
    let covered: Vec<&str> = d.covered(0).collect();
    assert_eq!(covered, ["m1", "m2"]);
    let other_model = f.reader.held("another-model").await.unwrap();
    assert!(other_model.docs.is_empty());
    f.reader.close().await;
}

/// Reading again after a sync reads only the documents that changed: one
/// whose rendering has not moved is the one held, though its vector in the
/// cache now says otherwise, where a full read takes the cache's.
#[tokio::test]
async fn a_reload_reads_only_the_documents_that_changed() {
    let t = thread();
    let chat = doc("chat", "chat", &[(Some("c1"), "tea, Earl Grey\n")]);
    let (thread_hash, chat_hash) = (only_chunk(&t), only_chunk(&chat));
    let model = datalib_search_index::model_key();
    let f = fixture(
        std::slice::from_ref(&t),
        &[(thread_hash.clone(), vec![3.0, 4.0])],
    )
    .await;
    let before = f.reader.held(&model).await.unwrap();
    f.sync(
        &[chat],
        &[(thread_hash, vec![4.0, 3.0]), (chat_hash, vec![0.0, 2.0])],
    )
    .await;
    let after = f.reader.held_after(&model, Some(&before)).await.unwrap();
    assert!(Arc::ptr_eq(&before.docs["thread"], &after.docs["thread"]));
    assert_eq!(
        after.vector(&after.docs["thread"], 0),
        half(&[0.6, 0.8]),
        "not read"
    );
    assert_eq!(
        after.vector(&after.docs["chat"], 0),
        half(&[0.0, 1.0]),
        "read: it is new"
    );
    let full = f.reader.held(&model).await.unwrap();
    assert_eq!(
        full.vector(&full.docs["thread"], 0),
        half(&[0.8, 0.6]),
        "a full read reads it"
    );
    f.reader.close().await;
}

/// A conversation that grows by a message is drawn again: both its
/// chunks are held, each from the slot the cache names now.
#[tokio::test]
async fn a_grown_conversation_holds_every_chunk() {
    let model = datalib_search_index::model_key();
    let mut chat = doc("chat", "chat", &[]);
    chat.sections = vec![message("m1", "warp core")];
    let mut grown = chat.clone();
    grown.key = datalib_search_index::IndexKey::drawn_now("a later rendering");
    grown.sections.push(message("m2", "coolant leak"));
    let first = chat.prompted(&four_bytes_a_token).unwrap()[0].hash.clone();
    let both = grown.prompted(&four_bytes_a_token).unwrap();
    assert_eq!(both.len(), 2, "a message starts a chunk of its own");
    assert_eq!(both[0].hash, first, "the first chunk did not move");
    let f = fixture(
        std::slice::from_ref(&chat),
        &[(first.clone(), vec![3.0, 4.0])],
    )
    .await;
    let before = f.reader.held(&model).await.unwrap();
    f.sync(&[grown], &[(both[1].hash.clone(), vec![0.0, 2.0])])
        .await;
    let after = f.reader.held_after(&model, Some(&before)).await.unwrap();
    let d = &after.docs["chat"];
    assert_eq!(d.chunks.len(), 2);
    assert_eq!(after.vector(d, 0), half(&[0.6, 0.8]));
    assert_eq!(after.vector(d, 1), half(&[0.0, 1.0]), "read: it is new");
    assert_eq!(after, f.reader.held(&model).await.unwrap());
    f.reader.close().await;
}

/// What a reload holds is what reading everything again holds: a document
/// gone, one drawn again into a new chunk, one added, one not embedded
/// yet, and one whose chunk was waiting for a vector that has now come.
#[tokio::test]
async fn a_reload_holds_what_a_full_read_holds() {
    let model = datalib_search_index::model_key();
    let thread = thread();
    let gone = doc("mail", "gone", &[(Some("g1"), "a shuttle departs\n")]);
    let chat = doc("chat", "chat", &[(Some("c1"), "tea, Earl Grey\n")]);
    let waiting = doc("chat", "waiting", &[(Some("w1"), "red alert\n")]);
    let first = [&thread, &gone, &chat].map(|d| (only_chunk(d), vec![1.0, 2.0]));
    let f = fixture(
        &[thread.clone(), gone, chat.clone(), waiting.clone()],
        &first,
    )
    .await;
    let before = f.reader.held(&model).await.unwrap();
    let embedded = |held: &datalib_search_index::Held| -> Vec<String> {
        held.embedded().map(|d| d.document_uuid.clone()).collect()
    };
    assert_eq!(embedded(&before), ["chat", "gone", "thread"]);

    let index = Index::open(&f.index_path()).await.unwrap();
    index.remove(&["gone".to_string()]).await.unwrap();
    index.close().await;
    let cache = InferenceCache::open(&f.cache_path()).await.unwrap();
    cache.delete_chunked(&["gone".to_string()]).await.unwrap();
    assert_eq!(cache.sweep(std::slice::from_ref(&model)).await.unwrap(), 1);
    cache.close().await;
    let mut redrawn = chat.clone();
    redrawn.key = datalib_search_index::IndexKey::drawn_now("a later rendering");
    redrawn.sections[0].text = "tea, Earl Grey, hot\n".into();
    let fresh = doc("mail", "fresh", &[(Some("f1"), "engage\n")]);
    let owed = doc("mail", "owed", &[(Some("o1"), "not yet embedded\n")]);
    f.sync(
        &[redrawn.clone(), fresh.clone(), owed],
        &[
            (only_chunk(&redrawn), vec![0.0, 3.0]),
            (only_chunk(&fresh), vec![5.0, 0.0]),
            (only_chunk(&waiting), vec![0.0, 1.0]),
        ],
    )
    .await;

    let after = f.reader.held_after(&model, Some(&before)).await.unwrap();
    let full = f.reader.held(&model).await.unwrap();
    assert_eq!(embedded(&full), ["chat", "fresh", "thread", "waiting"]);
    assert_eq!(after, full);
    assert!(Arc::ptr_eq(&before.docs["thread"], &after.docs["thread"]));
    f.reader.close().await;
}

/// A full read takes the cache's slots a page at a time: one past the
/// first page is held too.
#[tokio::test]
async fn a_full_read_reads_past_the_first_page() {
    let n = usize::try_from(datalib_search_index::read::SCAN_PAGE).unwrap() + 5;
    let docs: Vec<IndexDoc> = (0..n)
        .map(|i| {
            doc(
                "mail",
                &format!("d{i}"),
                &[(Some("m"), &format!("note {i}\n"))],
            )
        })
        .collect();
    let vectors: Vec<(String, Vec<f32>)> = docs
        .iter()
        .map(|d| (only_chunk(d), vec![1.0, 0.0]))
        .collect();
    let f = fixture(&docs, &vectors).await;
    let held = f
        .reader
        .held(&datalib_search_index::model_key())
        .await
        .unwrap();
    assert_eq!(held.chunks(), n);
    f.reader.close().await;
}

/// The full read walks the primary key in order, and nothing else: no
/// sort, and no detour through the keys' index to the rows.
#[tokio::test]
async fn a_full_read_walks_the_vectors_in_key_order() {
    let f = fixture(&[thread()], &[]).await;
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect_with(sqlx::sqlite::SqliteConnectOptions::new().filename(f.cache_path()))
        .await
        .unwrap();
    let explain = Sql::dynamic(
        test_sql_id!(),
        format!(
            "EXPLAIN QUERY PLAN {}",
            datalib_search_index::read::SCAN_SQL
        ),
    );
    // A constant statement of the crate under test.
    let plan: Vec<(i64, i64, i64, String)> = explain
        .query_as()
        .bind("m")
        .bind("")
        .bind(1)
        .fetch_all(&pool)
        .await
        .unwrap();
    pool.close().await;
    let plan: Vec<String> = plan.into_iter().map(|(.., d)| d).collect();
    assert_eq!(
        plan,
        ["SEARCH vectors USING PRIMARY KEY (model=? AND hash>?)"],
        "{plan:?}"
    );
    f.reader.close().await;
}

/// A reload that builds a few documents reads their slots by key, and
/// holds what a full read, one pass over the table, holds.
#[tokio::test]
async fn a_few_documents_read_by_key_hold_what_a_full_read_holds() {
    let model = datalib_search_index::model_key();
    let docs: Vec<IndexDoc> = (0..6)
        .map(|i| {
            doc(
                "mail",
                &format!("d{i}"),
                &[(Some("m"), &format!("note {i}\n"))],
            )
        })
        .collect();
    let vectors: Vec<(String, Vec<f32>)> = docs
        .iter()
        .enumerate()
        .map(|(i, d)| (only_chunk(d), vec![i as f32, 1.0]))
        .collect();
    let f = fixture(&docs, &vectors).await;
    let before = f.reader.held(&model).await.unwrap();
    let mut redrawn = docs[2].clone();
    redrawn.key = datalib_search_index::IndexKey::drawn_now("a later rendering");
    redrawn.sections[0].text = "a later note\n".into();
    f.sync(
        std::slice::from_ref(&redrawn),
        &[(only_chunk(&redrawn), vec![3.0, -4.0])],
    )
    .await;
    let after = f.reader.held_after(&model, Some(&before)).await.unwrap();
    let full = f.reader.held(&model).await.unwrap();
    assert_eq!(after.vector(&after.docs["d2"], 0), half(&[0.6, -0.8]));
    assert_eq!(after, full);
    f.reader.close().await;
}

/// A document is embedded when every chunk of it has a vector; one the
/// index does not hold is not answered, and the whole index is counted.
#[tokio::test]
async fn a_document_is_embedded_when_every_chunk_has_a_vector() {
    let t = thread();
    let text: String = t.sections.iter().map(|s| s.text.as_str()).collect();
    let hash = chunk_hash(&t.title, &text);
    let unembedded = doc("mail", "draft", &[(Some("d1"), "not yet embedded\n")]);
    let f = fixture(&[t, unembedded], &[(hash, vec![3.0, 4.0])]).await;
    let model = datalib_search_index::model_key();
    let asked = ["thread", "draft", "never-indexed"].map(String::from);
    let states = f.reader.states(&model, &asked).await.unwrap();
    assert_eq!(states.len(), 2, "{states:?}");
    assert!(states["thread"]);
    assert!(!states["draft"]);
    assert_eq!(f.reader.coverage(&model).await.unwrap(), (2, 1));
    assert_eq!(f.reader.coverage("another-model").await.unwrap(), (2, 0));
    f.reader.close().await;
}

/// A document counts as embedded only when its chunks were cut from the
/// rendering the keyword index holds: one its `embed` has not reached,
/// or reached at an older rendering, is neither held nor embedded,
/// though the old chunk's vector is cached.
#[tokio::test]
async fn only_chunks_cut_from_the_indexed_rendering_count() {
    let t = thread();
    let text: String = t.sections.iter().map(|s| s.text.as_str()).collect();
    let vector = (chunk_hash(&t.title, &text), vec![3.0, 4.0]);
    let mut older = t.clone();
    older.key = datalib_search_index::IndexKey::drawn_now("an older rendering");
    let model = datalib_search_index::model_key();
    let asked = ["thread".to_string()];
    for cut in [vec![], vec![older]] {
        let f = fixture_cut(
            std::slice::from_ref(&t),
            &cut,
            std::slice::from_ref(&vector),
        )
        .await;
        assert!(f.reader.held(&model).await.unwrap().docs.is_empty());
        assert_eq!(
            f.reader.states(&model, &asked).await.unwrap(),
            HashMap::from([("thread".to_string(), false)])
        );
        assert_eq!(f.reader.coverage(&model).await.unwrap(), (1, 0));
        f.reader.close().await;
    }
    let f = fixture(&[t], std::slice::from_ref(&vector)).await;
    assert_eq!(f.reader.coverage(&model).await.unwrap(), (1, 1));
    f.reader.close().await;
}

/// A message of `text`, drawn with an envelope: it starts a chunk of its
/// own.
fn message(uuid: &str, text: &str) -> IndexSection {
    IndexSection {
        parts: Vec::new(),
        uuid: Some(uuid.into()),
        text: format!("{text}\n"),
        lead: Some(format!("**{uuid}** wrote")),
    }
}

/// A document is embedded only once every chunk of it has a vector, not
/// when some do; and every source's documents are answered and counted.
#[tokio::test]
async fn a_document_is_embedded_only_once_every_chunk_is() {
    let mut two = doc("mail", "two", &[]);
    two.sections = vec![message("m1", "warp core"), message("m2", "coolant leak")];
    let halves = two.prompted(&four_bytes_a_token).unwrap();
    assert_eq!(halves.len(), 2, "a message starts a chunk of its own");
    let chat = doc("chat", "chat", &[(Some("c1"), "tea, Earl Grey\n")]);
    let chat_chunk = chat.prompted(&four_bytes_a_token).unwrap()[0].hash.clone();
    let model = datalib_search_index::model_key();
    let asked = ["two", "chat"].map(String::from);

    let first = (halves[0].hash.clone(), vec![1.0, 0.0]);
    let tea = (chat_chunk, vec![0.0, 1.0]);
    let f = fixture(&[two.clone(), chat.clone()], &[first.clone(), tea.clone()]).await;
    let states = f.reader.states(&model, &asked).await.unwrap();
    assert_eq!(
        states,
        HashMap::from([("two".to_string(), false), ("chat".to_string(), true)])
    );
    assert_eq!(f.reader.coverage(&model).await.unwrap(), (2, 1));
    f.reader.close().await;

    let second = (halves[1].hash.clone(), vec![0.6, 0.8]);
    let f = fixture(&[two, chat], &[first, second, tea]).await;
    let states = f.reader.states(&model, &asked).await.unwrap();
    assert!(states.values().all(|embedded| *embedded), "{states:?}");
    assert_eq!(f.reader.coverage(&model).await.unwrap(), (2, 2));
    f.reader.close().await;
}

/// A page's rows can ask about more documents than one statement binds:
/// those past the first batch are answered too.
#[tokio::test]
async fn states_are_answered_past_the_first_batch() {
    let held = ["held-a", "held-b"];
    let docs: Vec<IndexDoc> = held
        .iter()
        .map(|u| doc("mail", u, &[(Some("m"), "warp\n")]))
        .collect();
    let f = fixture(&docs, &[]).await;
    let mut asked: Vec<String> = (0..10_005).map(|i| format!("absent-{i}")).collect();
    asked.extend(held.map(String::from));
    let states = f
        .reader
        .states(&datalib_search_index::model_key(), &asked)
        .await
        .unwrap();
    assert_eq!(
        states,
        HashMap::from([("held-a".to_string(), false), ("held-b".to_string(), false)])
    );
    f.reader.close().await;
}

#[tokio::test]
async fn no_index_reads_as_none() {
    let dir = tempfile::tempdir().unwrap();
    let reader = Reader::open(&dir.path().join("a"), &dir.path().join("b"))
        .await
        .unwrap();
    assert!(reader.is_none());
}

/// The grid index's file holds the keyword index's tables before any
/// keyword pass has run: the reader takes it as no index yet, not as an
/// error, until a pass starts the index's generation.
#[tokio::test]
async fn a_grid_index_no_keyword_pass_has_run_on_is_no_index_yet() {
    let dir = tempfile::tempdir().unwrap();
    let grid = dir.path().join("db.sqlite");
    let opts = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&grid)
        .create_if_missing(true);
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect_with(opts)
        .await
        .unwrap();
    for ddl in datalib_search_index::KEYWORD_DDL {
        Sql::dynamic(test_sql_id!(), ddl)
            .query()
            .execute(&pool)
            .await
            .unwrap();
    }
    pool.close().await;
    let cache = dir.path().join("cache.sqlite");
    assert!(Reader::open(&grid, &cache).await.unwrap().is_none());
    datalib_search_index::Index::open(&grid)
        .await
        .unwrap()
        .close()
        .await;
    assert!(Reader::open(&grid, &cache).await.unwrap().is_some());
}

fn page_terms(words: &[&str]) -> Vec<String> {
    terms(words)
}

/// A page's heading and its rows: no one piece says every word.
fn page(uuid: &str) -> IndexDoc {
    doc(
        "airvisual",
        uuid,
        &[
            (None, "# Air quality\n"),
            (Some("kitchen"), "Kitchen: 12 µg/m³\n"),
            (Some("bedroom"), "Bedroom: 8 µg/m³ air\n"),
        ],
    )
}

/// The same words said as messages, each with its envelope.
fn conversation() -> IndexDoc {
    let mut c = page("chat");
    c.source_id = "slack".into();
    for s in &mut c.sections {
        s.lead = Some("Data — Tue 3 Mar 2026 14:05".into());
    }
    c
}

/// A page holds the words between its pieces, and lands on the piece
/// holding the most of them; a
/// conversation that says them in different messages is not found.
#[tokio::test]
async fn a_page_holds_the_words_between_its_pieces() {
    let f = fixture(&[page("page"), conversation()], &[]).await;
    let hits = f
        .reader
        .page_words(&page_terms(&["bedroom", "air", "quality"]), None, None)
        .await
        .unwrap();
    assert_eq!(ids(&hits), ["page"]);
    assert_eq!(hits[0].uuid.as_deref(), Some("bedroom"));
    let missing = f
        .reader
        .page_words(&page_terms(&["bedroom", "tribble"]), None, None)
        .await
        .unwrap();
    assert!(missing.is_empty(), "a page lacking a word: {missing:?}");
    f.reader.close().await;
}

/// The rows a search keeps, and `sources`, narrow the pages read.
#[tokio::test]
async fn the_kept_rows_and_the_sources_narrow_the_pages() {
    let f = fixture(&[page("page"), page("other")], &[]).await;
    let terms = page_terms(&["bedroom", "quality"]);
    let kept = only_document("other");
    let narrowed = f
        .reader
        .page_words(&terms, None, Some(&kept))
        .await
        .unwrap();
    assert_eq!(ids(&narrowed), ["other"]);
    let elsewhere = f
        .reader
        .page_words(&terms, Some(&["slack".to_string()]), None)
        .await
        .unwrap();
    assert!(elsewhere.is_empty(), "{elsewhere:?}");
    f.reader.close().await;
}

/// A page's heading is no row's, so it is the page's own row: a filter
/// that keeps that row and one of the page's rows finds the page by its
/// heading's words, and one that keeps only the other row does not.
/// Before, any filter that kept one of a page's rows lost the words of
/// every piece that was no row's, such as a Drive file's whole text.
#[tokio::test]
async fn a_piece_that_is_no_rows_is_its_documents_row() {
    let f = fixture(&[page("page")], &[]).await;
    for (rows, found) in [
        (vec!["bedroom", "page"], vec!["page"]),
        (vec!["bedroom"], vec![]),
    ] {
        let kept = only_rows("page", &rows);
        let heading = f
            .reader
            .words(&all_of(&["quality"]), None, Some(&kept))
            .await
            .unwrap();
        assert_eq!(ids(&heading), found, "words, keeping {rows:?}");
        let across = f
            .reader
            .page_words(&page_terms(&["bedroom", "quality"]), None, Some(&kept))
            .await
            .unwrap();
        assert_eq!(ids(&across), found, "page words, keeping {rows:?}");
    }
    f.reader.close().await;
}

/// What a search keeps when its filters keep `document` whole and
/// nothing else.
fn only_document(document: &str) -> KeptDocuments {
    [(document.to_string(), Kept::Whole)].into()
}

/// What a search keeps when its filters keep `rows` of `document` and
/// nothing else.
fn only_rows(document: &str, rows: &[&str]) -> KeptDocuments {
    let rows = rows.iter().map(|r| r.to_string()).collect();
    [(document.to_string(), Kept::Sections(rows))].into()
}

/// A document's place is the direction its chunks share, at unit
/// length; one whose chunks cancel out has none and is left off, and so
/// is one with no chunk embedded yet.
#[tokio::test]
async fn a_document_is_the_mean_of_its_chunks() {
    let two = |uuid: &str| {
        let mut d = doc("chat", uuid, &[]);
        d.sections = vec![
            message("m1", &format!("{uuid} one")),
            message("m2", &format!("{uuid} two")),
        ];
        d
    };
    let (a, c) = (two("a"), two("c"));
    let b = doc("chat", "b", &[(Some("b1"), "b alone\n")]);
    let d = doc("chat", "d", &[(Some("d1"), "not yet embedded\n")]);
    let chunks = |d: &IndexDoc| -> Vec<String> {
        d.prompted(&four_bytes_a_token)
            .unwrap()
            .into_iter()
            .map(|p| p.hash)
            .collect()
    };
    let (ac, cc) = (chunks(&a), chunks(&c));
    let vectors = vec![
        (ac[0].clone(), vec![1.0, 0.0]),
        (ac[1].clone(), vec![0.0, 1.0]),
        (only_chunk(&b), vec![0.0, 1.0]),
        (cc[0].clone(), vec![1.0, 0.0]),
        (cc[1].clone(), vec![-1.0, 0.0]),
    ];
    let f = fixture(&[a, b, c, d], &vectors).await;
    let held = f
        .reader
        .held(&datalib_search_index::model_key())
        .await
        .unwrap();
    let (ids, vectors) = held.document_vectors();
    assert_eq!(ids, ["a", "b"]);
    let h = std::f32::consts::FRAC_1_SQRT_2;
    assert!((vectors[0] - h).abs() < 1e-6 && (vectors[1] - h).abs() < 1e-6);
    assert_eq!(&vectors[2..], [0.0, 1.0]);
    f.reader.close().await;
}

/// The best chunk of each document is the one nearest the query among
/// those the filter keeps, found by walking the slots in file order: a
/// document left out has none, a chunk not kept is passed over, two
/// documents naming one vector both find it, and of tied chunks the last
/// wins.
#[tokio::test]
async fn each_document_ranks_by_its_best_kept_chunk() {
    let mut a = doc("chat", "a", &[]);
    a.sections = vec![
        message("a1", "warp core"),
        message("a2", "coolant leak"),
        message("a3", "tea"),
    ];
    let same = doc("chat", "same", &[(Some("s1"), "shared text\n")]);
    let mut twin = same.clone();
    twin.document_uuid = "twin".into();
    let out = doc("mail", "out", &[(Some("o1"), "left out\n")]);
    let ah: Vec<String> = a
        .prompted(&four_bytes_a_token)
        .unwrap()
        .into_iter()
        .map(|p| p.hash)
        .collect();
    // Cached in an order unlike the documents', so the file's order is not
    // theirs.
    let vectors = vec![
        (only_chunk(&out), vec![1.0, 0.0]),
        (ah[2].clone(), vec![1.0, 0.0]),
        (only_chunk(&same), vec![0.6, 0.8]),
        (ah[0].clone(), vec![1.0, 0.0]),
        (ah[1].clone(), vec![0.0, 1.0]),
    ];
    let f = fixture(&[a, same, twin, out], &vectors).await;
    let held = f
        .reader
        .held(&datalib_search_index::model_key())
        .await
        .unwrap();
    let best = |not_a3: bool| -> Vec<(String, f32, usize)> {
        let ranked = held.best_chunks(&[1.0, 0.0], |d| {
            (d.source_id == "chat")
                .then_some(move |c: usize| !(not_a3 && d.covered(c).any(|m| m == "a3")))
        });
        ranked
            .into_iter()
            .map(|(d, score, c)| (d.document_uuid.clone(), score, c))
            .collect()
    };
    let to = |s: f32| datalib_search_index::half::to_f32(datalib_search_index::half::from_f32(s));
    assert_eq!(
        best(false),
        [
            ("a".to_string(), 1.0, 2),
            ("same".to_string(), to(0.6), 0),
            ("twin".to_string(), to(0.6), 0),
        ],
        "a's first and last chunks tie, and the last wins"
    );
    assert_eq!(best(true)[0], ("a".to_string(), 1.0, 0), "a3 is not kept");
    f.reader.close().await;
}

/// A sweep that leaves fewer than half the file's slots named compacts it
/// into a new generation: a reader still holding the old one reads it as
/// before, and its next reload builds every document again from the new
/// one and holds what a full read holds.
#[tokio::test]
async fn a_compaction_moves_every_held_vector_to_the_new_file() {
    let model = datalib_search_index::model_key();
    let docs: Vec<IndexDoc> = (0..6)
        .map(|i| {
            doc(
                "mail",
                &format!("d{i}"),
                &[(Some("m"), &format!("note {i}\n"))],
            )
        })
        .collect();
    let vectors: Vec<(String, Vec<f32>)> = docs
        .iter()
        .enumerate()
        .map(|(i, d)| (only_chunk(d), vec![i as f32, 1.0]))
        .collect();
    let f = fixture(&docs, &vectors).await;
    let before = f.reader.held(&model).await.unwrap();
    let gone: Vec<String> = (0..4).map(|i| format!("d{i}")).collect();
    let index = Index::open(&f.index_path()).await.unwrap();
    index.remove(&gone).await.unwrap();
    index.close().await;
    let cache = InferenceCache::open(&f.cache_path()).await.unwrap();
    cache.delete_chunked(&gone).await.unwrap();
    assert_eq!(cache.sweep(std::slice::from_ref(&model)).await.unwrap(), 4);
    cache.close().await;
    let file = |g: i64| datalib_search_index::vector_file::path(&f.cache_path(), &model, g);
    assert!(!file(1).exists() && file(2).exists(), "compacted");

    let d5 = &before.docs["d5"];
    assert_eq!(
        before.vector(d5, 0),
        half(&[5.0 / 26f32.sqrt(), 1.0 / 26f32.sqrt()])
    );
    let after = f.reader.held_after(&model, Some(&before)).await.unwrap();
    let full = f.reader.held(&model).await.unwrap();
    assert_eq!(after, full);
    assert!(
        !Arc::ptr_eq(&before.docs["d5"], &after.docs["d5"]),
        "built again"
    );
    assert_eq!(after.vector(&after.docs["d5"], 0), before.vector(d5, 0));
    assert_eq!(
        after.vector(&after.docs["d4"], 0),
        before.vector(&before.docs["d4"], 0)
    );
    assert_eq!(after.chunks(), 2);
    f.reader.close().await;
}

/// Each embedded picture is held as a chunk of its photo's document,
/// covering the photo's own row, in the image model's file; a picture the
/// model did not take, or one under another model, is not held.
#[tokio::test]
async fn held_images_are_each_picture_at_its_document() {
    let f = fixture(&[], &[]).await;
    let images = datalib_search_index::image_key();
    let cache_path = f.dir.path().join("cache.sqlite");
    let cache = InferenceCache::open(&cache_path).await.unwrap();
    let picture = |node: &str, document: &str, embedded: Result<&str, &str>| FiledImage {
        node_uuid: node.into(),
        picture: datalib_search_index::OWN_PICTURE.into(),
        document_uuid: document.into(),
        render: format!("render of {node}"),
        embedded: embedded.map(str::to_string).map_err(str::to_string),
    };
    cache
        .put(
            &images,
            &[("ha".into(), vec![3.0, 4.0]), ("hb".into(), vec![0.0, 2.0])],
        )
        .await
        .unwrap();
    cache
        .file_images(
            &images,
            "lr",
            &[
                picture("p1", "roll", Ok("ha")),
                picture("p2", "roll", Ok("hb")),
                picture("p3", "single", Err("a WebP")),
            ],
        )
        .await
        .unwrap();
    cache.close().await;

    let held = f.reader.held_images(&images).await.unwrap();
    assert_eq!(held.dim, 2);
    assert_eq!(held.chunks(), 2);
    let embedded: Vec<_> = held.embedded().collect();
    assert_eq!(embedded.len(), 1, "a picture not embedded is not held");
    let roll = embedded[0];
    assert_eq!(
        (roll.document_uuid.as_str(), roll.source_id.as_str()),
        ("roll", "lr")
    );
    assert_eq!(roll.covered(0).collect::<Vec<_>>(), ["p1"]);
    assert_eq!(roll.covered(1).collect::<Vec<_>>(), ["p2"]);
    assert_eq!(held.vector(roll, 0), half(&[0.6, 0.8]));
    assert_eq!(held.vector(roll, 1), half(&[0.0, 1.0]));
    assert!(f
        .reader
        .held_images(&datalib_search_index::model_key())
        .await
        .unwrap()
        .docs
        .is_empty());
    f.reader.close().await;
}

/// A title is filed with its document's first message and says its words
/// for every row of the document: a filter that drops that message still
/// finds the document by its title, on no message, and on the one that says
/// the words itself where one does.
#[tokio::test]
async fn a_title_is_its_documents_whatever_message_is_dropped() {
    let mut chat = doc(
        "slack",
        "chat",
        &[
            (Some("first"), "Risa?\n"),
            (
                Some("says"),
                "Two days of shore leave, and Commander Riker has them booked.\n",
            ),
            (Some("last"), "Aye.\n"),
        ],
    );
    chat.title = "Shore leave".into();
    for s in &mut chat.sections {
        s.lead = Some("Data — Tue 3 Mar 2026 14:05".into());
    }
    let f = fixture(&[chat], &[]).await;
    for (rows, found) in [
        (vec!["chat", "last"], vec![None]),
        (vec!["chat", "first", "last"], vec![Some("first")]),
        (vec!["last"], vec![None]),
        (vec!["last", "says"], vec![Some("says")]),
    ] {
        let kept = only_rows("chat", &rows);
        let hits = f
            .reader
            .words(&all_of(&["shore", "leave"]), None, Some(&kept))
            .await
            .unwrap();
        let at: Vec<Option<&str>> = hits.iter().map(|h| h.uuid.as_deref()).collect();
        assert_eq!(at, found, "keeping {rows:?}");
    }
    f.reader.close().await;
}

/// A Slack thread titled "Holodeck three" in `#ten-forward`: only its
/// title and the names above it say so; its messages say what they say.
fn holodeck_thread() -> IndexDoc {
    let mut d = doc("slack", "holodeck", &[]);
    d.title = "Holodeck three".into();
    d.context = "Holodeck three\nEnterprise-D\nten-forward".into();
    d.sections = vec![
        message("h1", "The program is ready."),
        message("h2", "Who is playing the detective?"),
        message("h3", "Moriarty has left the program."),
    ];
    d
}

/// A page in the folder `Engineering › Warp core`, whose title and
/// sections never say "warp".
fn engineering_report() -> IndexDoc {
    let mut d = doc(
        "notes",
        "report",
        &[
            (None, "# Weekly report\n"),
            (Some("r2"), "Dilithium matrix realigned.\n"),
            (Some("r3"), "Plasma injectors cleaned.\n"),
        ],
    );
    d.title = "Weekly report".into();
    d.context = "Weekly report\nEngineering\nWarp core".into();
    d
}

/// A word only in the thread's title and a word only in a later message
/// find that message.
#[tokio::test]
async fn a_title_word_and_a_message_word_find_the_message() {
    let f = fixture(&[holodeck_thread()], &[]).await;
    let hits = f
        .reader
        .words(&all_of(&["holodeck", "moriarty"]), None, None)
        .await
        .unwrap();
    assert_eq!(ids(&hits), ["holodeck"]);
    assert_eq!(hits[0].uuid.as_deref(), Some("h3"));
    let channel = f
        .reader
        .words(&all_of(&["forward", "detective"]), None, None)
        .await
        .unwrap();
    assert_eq!(
        channel[0].uuid.as_deref(),
        Some("h2"),
        "by the channel's name"
    );
    f.reader.close().await;
}

/// A word only in a page's folder and a word only in its third section
/// find that section.
#[tokio::test]
async fn a_folder_word_and_a_section_word_find_the_section() {
    let f = fixture(&[engineering_report()], &[]).await;
    let hits = f
        .reader
        .words(&all_of(&["warp", "plasma"]), None, None)
        .await
        .unwrap();
    assert_eq!(ids(&hits), ["report"]);
    assert_eq!(hits[0].uuid.as_deref(), Some("r3"));
    let across = f
        .reader
        .page_words(&page_terms(&["warp", "dilithium", "plasma"]), None, None)
        .await
        .unwrap();
    assert_eq!(ids(&across), ["report"], "a page's pieces and its folder");
    f.reader.close().await;
}

/// The title's words alone find the thread by its first message, which
/// holds the title, or by the title itself where that message is left
/// out, never a later message by its context; and words only the names
/// above a document say find none of it: the place is what they name.
#[tokio::test]
async fn words_only_above_a_piece_do_not_find_it() {
    let f = fixture(&[holodeck_thread(), engineering_report()], &[]).await;
    let title = f
        .reader
        .words(&all_of(&["holodeck"]), None, None)
        .await
        .unwrap();
    assert_eq!(ids(&title), ["holodeck"]);
    assert_eq!(title[0].uuid.as_deref(), Some("h1"));
    for words in [&["holodeck"][..], &["holodeck", "three"]] {
        let later = f
            .reader
            .words(
                &all_of(words),
                None,
                Some(&only_rows("holodeck", &["h2", "h3"])),
            )
            .await
            .unwrap();
        assert!(
            later.iter().all(|h| h.uuid.is_none()),
            "{words:?} found a later message: {later:?}"
        );
    }
    let folder = f
        .reader
        .words(&all_of(&["warp", "core"]), None, None)
        .await
        .unwrap();
    assert!(folder.is_empty(), "the folder's name alone: {folder:?}");
    let folder_across = f
        .reader
        .page_words(&page_terms(&["warp", "core"]), None, None)
        .await
        .unwrap();
    assert!(folder_across.is_empty(), "{folder_across:?}");
    f.reader.close().await;
}
