use super::*;
use crate::{IndexDoc, IndexSection};
use datalib_sql::{sql, sql_id, Sql};

const SENTENCE: &str = "the quarterly budget review moved to thursday afternoon";

fn doc(uuid: &str, hash: &str, title: &str, sections: &[(Option<&str>, &str)]) -> IndexDoc {
    IndexDoc {
        source_id: "mail".into(),
        document_uuid: uuid.into(),
        key: crate::IndexKey::drawn_now(hash),
        title: title.into(),
        head: None,
        context: String::new(),
        sections: sections
            .iter()
            .enumerate()
            .map(|(i, (uuid, text))| IndexSection {
                order_key: format!("{i:06}"),
                parts: Vec::new(),
                uuid: uuid.map(str::to_string),
                text: text.to_string(),
                lead: None,
            })
            .collect(),
    }
}

fn thread(hash: &str) -> IndexDoc {
    doc(
        "d1",
        hash,
        "Planning",
        &[
            (None, "# Planning\n"),
            (Some("m1"), "lunch on friday\n"),
            (Some("m2"), &format!("{SENTENCE}\n")),
        ],
    )
}

async fn open() -> (tempfile::TempDir, Index) {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::open(&dir.path().join("search_index/index.sqlite"))
        .await
        .unwrap();
    (dir, index)
}

/// Each matching row as (document, message), a title first.
async fn hits(index: &Index, query: &str) -> Vec<(String, Option<String>)> {
    sql!(
        "search_index.test.list_fts_hits",
        "SELECT d.document_uuid, nullif(n.uuid, d.document_uuid) FROM search_fts f \
           JOIN search_nodes n ON n.node_id = f.rowid \
           JOIN search_documents d ON d.doc_id = n.doc_id \
          WHERE search_fts MATCH ? ORDER BY d.document_uuid, n.order_key"
    )
    .query_as()
    .bind(query)
    .fetch_all(index.pool())
    .await
    .unwrap()
}

/// Rows of the keyword index itself that match, whether or not a section
/// still names them: a posting left behind would be found again by a
/// section that reuses its rowid.
async fn postings(index: &Index, query: &str) -> i64 {
    sql!(
        "search_index.test.count_fts_postings",
        "SELECT count(*) FROM search_fts WHERE search_fts MATCH ?"
    )
    .query_scalar()
    .bind(query)
    .fetch_one(index.pool())
    .await
    .unwrap()
}

async fn count(index: &Index, table: &str) -> i64 {
    Sql::dynamic(
        sql_id!("search_index.test.count_table_rows"),
        format!("SELECT count(*) FROM {table}"),
    )
    .query_scalar()
    .fetch_one(index.pool())
    .await
    .unwrap()
}

fn hit(d: &str, m: Option<&str>) -> (String, Option<String>) {
    (d.to_string(), m.map(str::to_string))
}

#[tokio::test]
async fn a_word_lands_on_the_message_that_says_it() {
    let (_dir, index) = open().await;
    index.put(&[thread("h1")]).await.unwrap();
    assert_eq!(hits(&index, "thursday").await, [hit("d1", Some("m2"))]);
    assert_eq!(hits(&index, "lunch").await, [hit("d1", Some("m1"))]);
    assert_eq!(
        hits(&index, "title : planning").await,
        [hit("d1", None)],
        "the title is indexed once, as the document's"
    );
}

/// A symbol parts words and is none itself, whatever year it is from: `🤣`
/// typed against a word left the word unfound, and `🛰️` between two kept
/// them from being a phrase.
#[tokio::test]
async fn a_newer_symbol_is_no_part_of_a_word() {
    let (_dir, index) = open().await;
    let d = doc(
        "d1",
        "h1",
        "Sweep \u{1f6f0}\u{fe0f} *complete*",
        &[(Some("m1"), "engage\u{1f923} for \u{20bf}500\n")],
    );
    index
        .put(&[IndexDoc {
            context: "ten\u{1f973}forward".into(),
            ..d
        }])
        .await
        .unwrap();
    let (title, message) = (hit("d1", None), hit("d1", Some("m1")));
    for (query, found) in [
        ("title : \"sweep complete\"", vec![title.clone()]),
        ("body : engage", vec![message.clone()]),
        ("body : 500", vec![message.clone()]),
        ("context : \"ten forward\"", vec![title, message]),
    ] {
        assert_eq!(hits(&index, query).await, found, "{query}");
    }
}

/// A conversation of `n` messages, each an item drawn with an envelope,
/// under a heading that is no message's.
fn chat(hash: &str, n: usize) -> IndexDoc {
    let mut d = doc("c1", hash, "Ten Forward", &[(None, "# Ten Forward\n")]);
    d.sections.extend((0..n).map(|i| IndexSection {
        order_key: format!("m{i:06}"),
        parts: Vec::new(),
        uuid: Some(format!("m{i}")),
        text: format!("Riker\n\nmessage {i} about the warp core\n\n"),
        lead: Some("Riker".into()),
    }));
    d
}

/// A message appended to a long conversation writes its own row and
/// nothing else, one that changed is replaced, one that is gone goes, and
/// the index ends as filing the whole document leaves it.
#[tokio::test]
async fn the_pieces_that_changed_are_filed_alone() {
    let (_a_dir, index) = open().await;
    let (_b_dir, whole) = open().await;
    index.put(&[chat("h1", 50)]).await.unwrap();
    let before = held(&index).await.1;

    let mut now = chat("h2", 51);
    now.sections.remove(4);
    now.sections[8].text = "Riker\n\nbelay that\n\n".into();
    let changed = now.sections[8].uuid.clone().unwrap();
    let uuids = vec!["m3".to_string(), changed.clone(), "m50".to_string()];
    let mut doc = now.clone();
    doc.sections
        .retain(|s| s.uuid.as_ref().is_some_and(|u| uuids.contains(u)));
    index
        .put_nodes(&[ChangedNodes {
            doc,
            uuids: uuids.clone(),
        }])
        .await
        .unwrap();
    whole.put(&[now]).await.unwrap();

    let after = held(&index).await.1;
    let kept: Vec<_> = before
        .iter()
        .filter(|(_, _, uuid, _)| !uuids.contains(uuid))
        .collect();
    assert_eq!(kept.len(), before.len() - 2);
    assert!(kept.iter().all(|row| after.contains(row)), "none rewritten");
    let pieces = |rows: Vec<(i64, i64, String, Option<String>)>| {
        let mut out: Vec<_> = rows.into_iter().map(|(_, _, u, k)| (k, u)).collect();
        out.sort();
        out
    };
    assert_eq!(pieces(after), pieces(held(&whole).await.1));
    for query in ["belay", "50", "3", "warp", "title : forward"] {
        assert_eq!(hits(&index, query).await, hits(&whole, query).await);
    }
    assert_eq!(hits(&index, "belay").await, [hit("c1", Some(&changed))]);
    assert_eq!(postings(&index, "3").await, 0, "the message that went");
    assert_eq!(
        index.indexed("mail").await.unwrap(),
        BTreeMap::from([("c1".to_string(), crate::IndexKey::drawn_now("h2"))])
    );
}

/// A page is a conversation while one of its pieces is a message.
#[tokio::test]
async fn a_page_is_a_conversation_while_it_has_a_comment() {
    let (_dir, index) = open().await;
    let is_conversation = || async { held(&index).await.0[0].3 };
    let page = chat("h1", 0);
    index.put(std::slice::from_ref(&page)).await.unwrap();
    assert!(!is_conversation().await);
    let mut doc = chat("h2", 1);
    doc.sections.remove(0);
    let uuids = vec!["m0".to_string()];
    index
        .put_nodes(&[ChangedNodes {
            doc,
            uuids: uuids.clone(),
        }])
        .await
        .unwrap();
    assert!(is_conversation().await);
    let mut doc = chat("h3", 0);
    doc.sections.clear();
    index
        .put_nodes(&[ChangedNodes { doc, uuids }])
        .await
        .unwrap();
    assert!(!is_conversation().await);
}

#[tokio::test]
async fn a_document_with_no_text_is_found_by_its_title() {
    let (_dir, index) = open().await;
    index
        .put(&[doc("d2", "h1", "Offsite agenda", &[])])
        .await
        .unwrap();
    assert_eq!(hits(&index, "offsite").await, [hit("d2", None)]);
}

/// A changed document drops its old words and sections.
#[tokio::test]
async fn a_changed_hash_replaces_a_document() {
    let (_dir, index) = open().await;
    index.put(&[thread("h1")]).await.unwrap();
    let changed = doc(
        "d1",
        "h2",
        "Planning",
        &[(Some("m3"), "dinner on saturday")],
    );
    index.put(&[changed]).await.unwrap();
    assert_eq!(
        count(&index, "search_nodes").await,
        2,
        "a title and a piece"
    );
    assert_eq!(postings(&index, "thursday").await, 0);
    assert_eq!(hits(&index, "dinner").await, [hit("d1", Some("m3"))]);
    assert_eq!(
        index.indexed("mail").await.unwrap(),
        BTreeMap::from([("d1".to_string(), crate::IndexKey::drawn_now("h2"))])
    );
}

#[tokio::test]
async fn a_removed_document_leaves_nothing_behind() {
    let (_dir, index) = open().await;
    let other = doc("d2", "h1", "Other", &[(Some("m9"), "budget again")]);
    index.put(&[thread("h1"), other]).await.unwrap();
    index.remove(&["d1".to_string()]).await.unwrap();
    assert_eq!(hits(&index, "budget").await, [hit("d2", Some("m9"))]);
    assert_eq!(postings(&index, "lunch").await, 0);
    assert_eq!(count(&index, "search_documents").await, 1);
    assert_eq!(
        count(&index, "search_nodes").await,
        2,
        "a title and a piece"
    );
}

#[tokio::test]
async fn indexed_names_only_its_own_source() {
    let (_dir, index) = open().await;
    let mut chat = doc("c1", "h9", "", &[(Some("x"), "hello")]);
    chat.source_id = "chat".into();
    index.put(&[thread("h1"), chat]).await.unwrap();
    assert_eq!(
        index.indexed("chat").await.unwrap(),
        BTreeMap::from([("c1".to_string(), crate::IndexKey::drawn_now("h9"))])
    );
}

/// The point of the index: the words are searchable and the text is not
/// in any of its files.
#[tokio::test]
async fn the_files_hold_no_copy_of_the_text() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("index.sqlite");
    let index = Index::open(&path).await.unwrap();
    index.put(&[thread("h1")]).await.unwrap();
    assert_eq!(hits(&index, "afternoon").await.len(), 1);
    index.close().await;
    for entry in std::fs::read_dir(dir.path()).unwrap() {
        let bytes = std::fs::read(entry.unwrap().path()).unwrap();
        assert!(!bytes
            .windows(SENTENCE.len())
            .any(|w| w == SENTENCE.as_bytes()));
    }
}

/// A write that changes what the index holds raises its generation; a put
/// of what it already holds does not, so a reader keeps what it read.
#[tokio::test]
async fn only_a_change_raises_the_generation() {
    let (_dir, index) = open().await;
    let generation = || async {
        sql!(
            "search_index.test.read_generation",
            "SELECT generation FROM search_state"
        )
        .query_scalar::<i64>()
        .fetch_one(index.pool())
        .await
        .unwrap()
    };
    let start = generation().await;
    index.put(&[thread("h1")]).await.unwrap();
    let put = generation().await;
    assert!(put > start);
    index.put(&[thread("h1")]).await.unwrap();
    assert_eq!(generation().await, put);
    index.remove(&["d1".to_string()]).await.unwrap();
    assert!(generation().await > put);
}

/// A source taken out of the config leaves the index.
#[tokio::test]
async fn a_source_no_longer_configured_leaves() {
    let (_dir, index) = open().await;
    let mut chat = doc("c1", "h9", "Chat", &[(Some("x"), "hello there")]);
    chat.source_id = "chat".into();
    index.put(&[thread("h1"), chat]).await.unwrap();
    assert_eq!(index.keep_sources(&["mail".to_string()]).await.unwrap(), 1);
    assert!(index.indexed("chat").await.unwrap().is_empty());
    assert_eq!(index.indexed("mail").await.unwrap().len(), 1);
}

/// A large put commits in parts, each about `PUT_BYTES` of text, so the
/// file's other writers wait between them rather than for the whole batch;
/// a document larger than that is still one part, never split.
#[tokio::test]
async fn a_large_put_commits_in_parts() {
    let (_dir, index) = open().await;
    let generation = || async {
        sql!(
            "search_index.test.read_generation_by_id",
            "SELECT generation FROM search_state WHERE id = 1"
        )
        .query_scalar::<i64>()
        .fetch_one(&index.pool)
        .await
        .unwrap()
    };
    let before = generation().await;
    let big = "warp ".repeat(PUT_BYTES / 5 * 3 / 5);
    let docs: Vec<IndexDoc> = (0..3)
        .map(|i| doc(&format!("d{i}"), "h", "T", &[(Some("m"), big.as_str())]))
        .collect();
    index.put(&docs).await.unwrap();
    assert_eq!(generation().await - before, 3, "one commit per part");
    assert_eq!(count(&index, "search_documents").await, 3);
}

/// The search index writes the grid index's file too, so its connection
/// cuts the `-wal` back as the grid's does.
#[tokio::test]
async fn the_search_index_cuts_the_files_wal_back() {
    let (_dir, index) = open().await;
    let limit: i64 = sql!(
        "search_index.test.read_journal_size_limit",
        "PRAGMA journal_size_limit"
    )
    .query_scalar()
    .fetch_one(index.pool())
    .await
    .unwrap();
    assert_eq!(
        limit.to_string(),
        datalib_runtime::plain_sqlite::WAL_SIZE_LIMIT_BYTES
    );
    index.close().await;
}

/// What the index holds of each source is read by the source, once per
/// source on every pass. Asked as `?1 IS NULL OR source_id = ?1`, each
/// source's read walked every document of every source.
#[tokio::test]
async fn a_sources_documents_are_read_by_its_index() {
    let (_dir, index) = open().await;
    // Audited: a constant statement of this crate.
    let explain = Sql::dynamic(
        sql_id!("search_index.test.explain_held_documents"),
        format!(
            "EXPLAIN QUERY PLAN {}",
            crate::read::held_documents_sql(Some("mail"))
        ),
    );
    let plan: Vec<String> = explain
        .query_as::<(i64, i64, i64, String)>()
        .bind("mail")
        .fetch_all(index.pool())
        .await
        .unwrap()
        .into_iter()
        .map(|(_, _, _, detail)| detail)
        .collect();
    assert!(
        plan.iter().any(|d| d.starts_with(
            "SEARCH search_documents USING INDEX search_documents_by_source (source_id=?)"
        )),
        "{plan:?}"
    );
    index.close().await;
}

/// What the index's tables hold, ids and all, and where each word lands.
async fn held(
    index: &Index,
) -> (
    Vec<(i64, String, String, bool)>,
    Vec<(i64, i64, String, Option<String>)>,
    Vec<Vec<(String, Option<String>)>>,
) {
    let docs = sql!(
        "search_index.test.list_documents_whole",
        "SELECT doc_id, document_uuid, text_hash_blake3, conversation FROM search_documents \
          ORDER BY doc_id"
    )
    .query_as()
    .fetch_all(index.pool())
    .await
    .unwrap();
    let nodes = sql!(
        "search_index.test.list_nodes_whole",
        "SELECT node_id, doc_id, uuid, order_key FROM search_nodes ORDER BY node_id"
    )
    .query_as()
    .fetch_all(index.pool())
    .await
    .unwrap();
    let mut words = Vec::new();
    for word in ["planning", "lunch", "thursday", "warp", "nothing"] {
        words.push(hits(index, word).await);
    }
    (docs, nodes, words)
}

/// One put of a batch indexes what putting its documents one at a time
/// does, over an index that already holds some of them: a changed one
/// keeps its id and has its rows replaced, an unchanged one
/// is left alone, and new ones are added.
#[tokio::test]
async fn a_batch_indexes_what_its_documents_one_at_a_time_do() {
    let before = [
        thread("h1"),
        doc(
            "d2",
            "h1",
            "Warp core",
            &[(None, "the warp core is stable\n")],
        ),
    ];
    let batch = [
        thread("h2"),
        doc(
            "d2",
            "h1",
            "Warp core",
            &[(None, "the warp core is stable\n")],
        ),
        doc("d3", "h1", "Lunch", &[(Some("m3"), "lunch is at noon\n")]),
        doc("d4", "h1", "", &[]),
    ];
    let (_a_dir, batched) = open().await;
    let (_b_dir, single) = open().await;
    for index in [&batched, &single] {
        index.put(&before).await.unwrap();
    }
    batched.put(&batch).await.unwrap();
    for d in &batch {
        single.put(std::slice::from_ref(d)).await.unwrap();
    }
    let (docs, nodes, words) = held(&batched).await;
    assert_eq!((docs.clone(), nodes, words.clone()), held(&single).await);
    assert_eq!(docs.len(), 4);
    assert_eq!(docs[0].0, 1, "the changed thread keeps its id");
    let found = [
        hit("d1", Some("m1")),
        hit("d3", None),
        hit("d3", Some("m3")),
    ];
    assert_eq!(words[1], found, "a title and a message");
}

/// Emptied and filled again, the index holds what one filled from nothing
/// does, so no word only the old text said is found.
#[tokio::test]
async fn an_emptied_index_holds_nothing_of_what_it_held() {
    let older = |mut d: IndexDoc| {
        d.key.text_version -= 1;
        d.title.push_str(", drawn otherwise");
        d
    };
    let warp = |text: &str| doc("d2", "h1", "Warp core", &[(None, text)]);
    let now = [thread("h1"), warp("the warp core is stable\n")];
    let (_a_dir, emptied) = open().await;
    let (_b_dir, fresh) = open().await;
    emptied
        .put(&[older(warp("lunch by the warp core\n")), older(thread("h1"))])
        .await
        .unwrap();
    let at = ReadAt {
        commit: "c1".into(),
        tree: None,
        text_version: crate::text::INDEX_TEXT_VERSION - 1,
    };
    emptied.set_read_at("mail", Some(&at)).await.unwrap();
    assert!(emptied.every_document_drawn_otherwise().await.unwrap());
    let generation = || async {
        sql!(
            "search_index.test.read_generation_of_emptied",
            "SELECT generation FROM search_state"
        )
        .query_scalar::<i64>()
        .fetch_one(emptied.pool())
        .await
        .unwrap()
    };
    let before = generation().await;
    emptied.empty().await.unwrap();
    assert!(generation().await > before, "a reader drops what it held");
    assert_eq!(postings(&emptied, "lunch").await, 0);
    assert_eq!(emptied.read_at("mail").await.unwrap(), None);

    for index in [&emptied, &fresh] {
        index.put(&now).await.unwrap();
    }
    assert_eq!(held(&emptied).await, held(&fresh).await);
    assert_eq!(postings(&emptied, "lunch").await, 1);
}

/// One document in this build's drawing is work a rebuild has done, and an
/// index with no documents has none to rewrite.
#[tokio::test]
async fn only_an_index_this_version_drew_none_of_is_drawn_otherwise() {
    let (_dir, index) = open().await;
    assert!(!index.every_document_drawn_otherwise().await.unwrap());
    let mut older = thread("h1");
    older.key.text_version -= 1;
    index.put(&[older]).await.unwrap();
    assert!(index.every_document_drawn_otherwise().await.unwrap());
    index
        .put(&[doc("d2", "h1", "Warp core", &[(None, "stable\n")])])
        .await
        .unwrap();
    assert!(!index.every_document_drawn_otherwise().await.unwrap());
}

/// A source's names replace the ones it had, and go with the source.
#[tokio::test]
async fn a_source_has_the_names_it_was_last_given() {
    let (_dir, index) = open().await;
    let named = |name: &str| -> crate::Names {
        [("discord:1702".to_string(), name.to_string())]
            .into_iter()
            .collect()
    };
    for (source, name) in [("comms", "Will Riker"), ("bridge", "Number One")] {
        index.set_names(source, &named(name)).await.unwrap();
    }
    assert_eq!(index.names("comms").await.unwrap(), named("Will Riker"));
    index.set_names("comms", &named("Bill")).await.unwrap();
    assert_eq!(index.names("comms").await.unwrap(), named("Bill"));
    index.keep_sources(&["comms".to_string()]).await.unwrap();
    assert!(index.names("bridge").await.unwrap().is_empty());
    assert_eq!(index.names("comms").await.unwrap(), named("Bill"));
}
