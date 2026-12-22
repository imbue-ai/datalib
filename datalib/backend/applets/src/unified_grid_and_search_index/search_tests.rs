//! Free-text searches through the applet's handlers, against the TNG
//! fixture's grid and search indexes and the real embedding model: the
//! rank order and paging, the structured terms narrowing the ranking, and
//! what a search says when the index cannot answer.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use super::tests::{groups, index_over, search, search_part, search_within, uuids, Part};
use super::warm::Warming;
use super::*;
use datalib_sql::test_sql;
use sqlx::{ConnectOptions, Connection};

/// A word the fixture's corpus uses across several sources.
const QUERY: &str = "the enterprise";
/// A word several of the fixture's Slack messages say, as do other
/// sources' (the Slack messages never say [`QUERY`]).
const SLACK_QUERY: &str = "captain";

/// The fixture's root: its rendered documents, grid and search indexes,
/// vectors and embedding model.
pub(super) fn fixture_root() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    datalib_search_fixture::materialize_root(root.path());
    root
}

fn scores(r: &SearchResponse) -> Vec<f64> {
    r.rows
        .iter()
        .map(|row| row.score.expect("every free-text row has a score"))
        .collect()
}

fn search_error(r: &SearchResponse) -> Option<&str> {
    r.query_echo["search_error"].as_str()
}

fn search_index_missing(r: &SearchResponse) -> bool {
    r.query_echo["search_index_missing"]
        .as_bool()
        .expect("query_echo always says whether the search index is missing")
}

/// A free-text search comes best first by its score, and its pages are
/// consecutive slices of that one ranking; each row shows the words its
/// hit matched.
#[tokio::test]
async fn free_text_pages_follow_the_rank_and_show_the_matched_words() {
    let root = fixture_root();
    let s = index_over(root.path()).await;

    let whole = search(&s, QUERY, None, 1_000, None).await;
    assert_eq!(search_error(&whole), None);
    assert!(!search_index_missing(&whole));
    assert!(whole.errors.is_empty(), "{:?}", whole.errors);
    let ranked = scores(&whole);
    assert!(
        ranked.windows(2).all(|w| w[0] >= w[1]),
        "not best first: {ranked:?}"
    );
    assert!(
        ranked.first() > ranked.last(),
        "every score ties, so the order is untested: {ranked:?}"
    );

    let first = search(&s, QUERY, None, 5, None).await;
    assert_eq!(first.total, whole.total);
    assert_eq!(first.next_offset, Some(5));
    let second = search(&s, QUERY, first.next_offset, 5, None).await;
    assert_eq!(second.at, first.at);
    let paged: Vec<&str> = uuids(&first).into_iter().chain(uuids(&second)).collect();
    assert_eq!(paged, uuids(&whole)[..10]);
    assert!(first.rows.iter().all(|row| !row.snippet.is_empty()));
}

/// Structured terms narrow the hits, over the whole ranking rather than
/// one page of it, and a sort reorders what is left.
#[tokio::test]
async fn structured_terms_narrow_the_ranking_and_a_sort_reorders_it() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let everything = search(&s, SLACK_QUERY, None, 1_000, None).await;

    let narrowed = format!("{SLACK_QUERY} source:slack");
    let slack = search(&s, &narrowed, None, 1_000, None).await;
    assert!(slack.total > 0, "the fixture's slack source matches");
    assert!(
        slack.total < everything.total,
        "the filter narrowed nothing"
    );
    assert!(slack.rows.iter().all(|row| row.source_id == "slack"));

    // A person's card has no date, and goes last whichever way the dates
    // run.
    let oldest = search(&s, &narrowed, None, 1_000, Some("created_at:asc")).await;
    let newest = search(&s, &narrowed, None, 1_000, Some("created_at:desc")).await;
    let dated = |r: &SearchResponse| -> (Vec<String>, Vec<bool>) {
        (
            r.rows
                .iter()
                .filter(|row| row.created_at.is_some())
                .map(|row| row.uuid.clone())
                .collect(),
            r.rows.iter().map(|row| row.created_at.is_some()).collect(),
        )
    };
    let (oldest_dated, oldest_has_date) = dated(&oldest);
    let (mut newest_dated, newest_has_date) = dated(&newest);
    newest_dated.reverse();
    assert_eq!(oldest_dated, newest_dated);
    for has_date in [&oldest_has_date, &newest_has_date] {
        assert!(
            has_date.windows(2).all(|w| w[0] || !w[1]),
            "an undated row comes before a dated one: {has_date:?}"
        );
    }
    assert!(
        oldest_has_date.contains(&false),
        "no undated row, so where one goes is untested"
    );
    assert_ne!(uuids(&oldest), uuids(&slack), "the sort changed nothing");

    let worst_first = search(&s, &narrowed, None, 1_000, Some("score:asc")).await;
    let mut best_first = uuids(&slack);
    best_first.reverse();
    assert_eq!(uuids(&worst_first), best_first);
}

/// Warming reads every vector before anyone searches, so the first search
/// does not wait for them.
#[tokio::test]
async fn warming_reads_what_the_first_searches_would_wait_for() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    assert_eq!(s.held_vectors.held().await, 0);

    let warming = super::warm::warm_once(&s).await;

    assert!(matches!(warming, Warming::Done { .. }), "{warming:?}");
    assert!(s.held_vectors.held().await > 0, "no vector was read");
}

/// An index an upgrade is about to build again is not a failure: the app
/// says an upgrade is on, and warming waits for the step to finish.
#[tokio::test]
async fn warming_waits_for_an_index_in_another_shape() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let mut conn = datalib_sqlite_open::file(&datalib_runtime::layout::grid_index_db(root.path()))
        .connect()
        .await
        .unwrap();
    test_sql!("UPDATE _datalib_meta SET value = 'older' WHERE key = 'schema_hash'")
        .query()
        .execute(&mut conn)
        .await
        .unwrap();
    conn.close().await.unwrap();

    let warming = super::warm::warm_once(&s).await;

    assert!(matches!(warming, Warming::Refused(_)), "{warming:?}");
    assert_eq!(s.held_vectors.held().await, 0);
}

/// A source the search index holds and the grid does not, as a turned-off
/// one is once its render store falls behind a change of shape: a search
/// ranks nothing of it.
#[tokio::test]
async fn a_search_reads_only_the_sources_the_grid_holds() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let plain = parse_query(QUERY);
    let gone = search(&s, QUERY, None, 1_000, None).await.rows[0]
        .source_id
        .clone();
    let named = parse_query(&format!("source:{gone} {QUERY}"));
    assert!(
        !words_ranking(&s, &named).await.unwrap().is_empty(),
        "the source has hits to lose"
    );

    let db = datalib_runtime::layout::grid_index_db(root.path());
    let pool = datalib_etl_render::grid_index::open_index(&db)
        .await
        .unwrap();
    test_sql!("DELETE FROM datalib_nodes WHERE source_id = ?")
        .query()
        .bind(&gone)
        .execute(&pool)
        .await
        .unwrap();
    test_sql!("UPDATE store_generation SET generation = generation + 1")
        .query()
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;

    let hits = words_ranking(&s, &plain).await.unwrap();
    assert!(!hits.is_empty(), "the other sources still answer");
    let documents: Vec<String> = hits.iter().map(|(d, _)| d.clone()).collect();
    let missing = s.repo.missing_rows(&documents).await.unwrap();
    assert!(missing.is_empty(), "no row for {missing:?}");
    assert!(
        words_ranking(&s, &named).await.unwrap().is_empty(),
        "naming the source reads no more of it"
    );

    let fresh = index_over(root.path()).await;
    let near = meaning_ranking(&fresh, &plain).await.unwrap().text;
    assert!(!near.is_empty(), "the other sources answer by meaning");
}

/// A hit on a message the grid no longer holds opens its document: the
/// match is still there to find.
#[tokio::test]
async fn a_hit_on_a_message_gone_from_the_grid_opens_its_document() {
    let root = fixture_root();
    let words = format!("{QUERY} semantic:off");
    let before = search(&index_over(root.path()).await, &words, None, 1_000, None).await;
    assert!(before.rows.iter().any(|r| !r.is_document));

    let db = datalib_runtime::layout::grid_index_db(root.path());
    let pool = datalib_etl_render::grid_index::open_index(&db)
        .await
        .unwrap();
    test_sql!("DELETE FROM datalib_nodes WHERE is_document = 0")
        .query()
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;

    let after = search(&index_over(root.path()).await, &words, None, 1_000, None).await;
    assert_eq!(after.total, before.total);
    assert!(after.rows.iter().all(|r| r.is_document));
}

/// `source:` scopes the ranking, not only the rows the grid keeps: a
/// source whose hits rank below another source's still answers in full.
#[tokio::test]
async fn source_id_scopes_the_ranking() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let ranked = search(&s, QUERY, None, 1_000, None).await;
    let leader = &ranked.rows[0].source_id;
    let other = &ranked
        .rows
        .iter()
        .find(|r| &r.source_id != leader)
        .expect("the fixture's hits span sources")
        .source_id;

    let scoped = search(&s, &format!("{QUERY} source:{other}"), None, 1, None).await;
    assert_eq!(scoped.rows.len(), 1, "{:?}", scoped.errors);
    assert_eq!(&scoped.rows[0].source_id, other);
}

/// A free-text search groups the rows it ranked, and nothing else: the
/// groups' counts add up to the ranking, and a group's rows are its own.
#[tokio::test]
async fn free_text_groups_the_ranked_rows() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let ranked = search(&s, QUERY, None, 1_000, None).await;

    let by_source = groups(&s, QUERY, "source_ref").await;
    assert_eq!(by_source.search_error, None);
    assert!(by_source.groups.len() > 1, "the hits span sources");
    let counted: u64 = by_source.groups.iter().map(|g| g.count).sum();
    assert_eq!(counted, ranked.total);

    let group = &by_source.groups[0];
    let source = group.values[0]
        .clone()
        .expect("a source group names its source");
    let within = serde_json::json!([["source_ref", source]]).to_string();
    let rows = search_within(&s, QUERY, &within, 1_000).await;
    assert_eq!(rows.total, group.count);
    assert!(rows.rows.iter().all(|r| r.source_id == source));
    assert!(
        rows.rows.iter().all(|r| r.score.is_some()),
        "a group keeps the ranking's scores"
    );
}

/// The embedding map lights up the documents behind the same hits.
#[tokio::test]
async fn the_map_matches_the_documents_the_grid_finds() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let params = map::MatchParams {
        q: Some(QUERY.to_string()),
    };
    let matched = map::matches_handler(State(s.clone()), Query(params))
        .await
        .0;
    assert!(matched.errors.is_empty(), "{:?}", matched.errors);
    assert!(!matched.document_uuids.is_empty());

    let grid = search(&s, QUERY, None, 1_000, None).await;
    let found: HashSet<&str> = grid
        .rows
        .iter()
        .filter_map(|row| row.document_uuid.as_deref())
        .collect();
    for doc in &matched.document_uuids {
        assert!(
            found.contains(doc.as_str()),
            "{doc} is lit on the map but not in the grid"
        );
    }
}

/// Structured terms alone light up the map without a search index, which
/// a root no keyword pass has run on shows.
#[tokio::test]
async fn the_map_matches_structured_terms_without_a_search_index() {
    let root = tempfile::tempdir().unwrap();
    datalib_search_fixture::copy_grid_index(root.path());
    let s = index_over(root.path()).await;
    let params = map::MatchParams {
        q: Some("source:slack".to_string()),
    };
    let matched = map::matches_handler(State(s), Query(params)).await.0;
    assert!(matched.errors.is_empty(), "{:?}", matched.errors);
    assert!(!matched.document_uuids.is_empty());
}

/// A root no sync has built a search index for answers its filters, a
/// pasted address among them, and says words are missing: no rows and
/// `search_index_missing`, on the grid and its groups, a state the grid
/// explains, not a failure it shows as an error, and not an empty result
/// that reads as "no matches". The map says why in its errors.
#[tokio::test]
async fn free_text_without_a_search_index_says_it_is_not_built() {
    let root = tempfile::tempdir().unwrap();
    datalib_search_fixture::copy_grid_index(root.path());
    let s = index_over(root.path()).await;

    let pasted = search(&s, "riker@enterprise.starfleet", None, 10, None).await;
    assert!(
        !pasted.rows.is_empty(),
        "a filter answers without the index"
    );
    assert!(!search_index_missing(&pasted), "{:?}", pasted.query_echo);

    const NOWHERE: &str = "xyzzyplugh";
    let r = search(&s, NOWHERE, None, 10, None).await;
    assert!(r.rows.is_empty());
    assert!(search_index_missing(&r), "{:?}", r.query_echo);
    assert_eq!(search_error(&r), None);
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    let g = groups(&s, NOWHERE, "kind").await;
    assert!(g.groups.is_empty());
    assert!(g.search_index_missing);
    assert_eq!(g.search_error, None);

    let structured = search(&s, "is:document", None, 10, None).await;
    assert!(!structured.rows.is_empty());
    assert!(!search_index_missing(&structured));

    let params = map::MatchParams {
        q: Some(NOWHERE.to_string()),
    };
    let matched = map::matches_handler(State(s.clone()), Query(params))
        .await
        .0;
    assert!(matched.document_uuids.is_empty());
    assert_eq!(matched.errors.len(), 1, "{:?}", matched.errors);
}

/// Each part of a search answers the same words its own way: words by BM25
/// over the search index's messages, best first; meaning from its vectors
/// alone.
#[tokio::test]
async fn each_part_answers_free_text_its_own_way() {
    let root = fixture_root();
    let s = index_over(root.path()).await;

    let words = search_part(&s, QUERY, Part::Words, 0, 1_000).await;
    assert_eq!(search_error(&words), None);
    let ranked = scores(&words);
    assert!(
        ranked.windows(2).all(|w| w[0] >= w[1]),
        "not best first: {ranked:?}"
    );
    assert!(
        ranked.first() > ranked.last(),
        "every score ties: {ranked:?}"
    );

    let meaning = search_part(&s, QUERY, Part::Meaning, 0, 1_000).await;
    assert_eq!(search_error(&meaning), None);
    assert!(!meaning.rows.is_empty());
    assert_ne!(uuids(&words), uuids(&meaning), "two parts gave one answer");
}

/// A pasted address finds the emails it was copied on, not only the ones
/// it wrote: a filter on every term a row answers to. A label is in the
/// text the words search, so a word of it finds its emails.
#[tokio::test]
async fn an_address_finds_the_emails_it_received_and_a_label_its_emails() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let rows = |r: SearchResponse| -> HashSet<String> {
        assert!(r.errors.is_empty() && r.refused.is_empty(), "{r:?}");
        uuids(&r).into_iter().map(String::from).collect()
    };
    let address = "riker@enterprise.starfleet";
    let pasted = rows(search(&s, address, None, 1_000, None).await);
    for key in ["from", "cc"] {
        let by_key = rows(search(&s, &format!("{key}:{address}"), None, 1_000, None).await);
        assert!(!by_key.is_empty(), "{key}: the fixture has such rows");
        assert!(
            by_key.is_subset(&pasted),
            "{key}: {:?}",
            by_key.difference(&pasted)
        );
    }

    let labelled = search(&s, "label:Inbox", None, 1_000, None).await;
    let labelled: HashSet<String> = labelled
        .rows
        .iter()
        .filter_map(|row| row.document_uuid.clone())
        .collect();
    assert!(
        !labelled.is_empty(),
        "the fixture files emails in the Inbox"
    );
    let by_word = documents_of(&search(&s, "inbox semantic:off", None, 1_000, None).await);
    assert!(
        labelled.is_subset(&by_word),
        "{:?}",
        labelled.difference(&by_word)
    );
}

/// `calendar:` keeps a calendar and its events by the calendar's name,
/// as `channel:` keeps a channel and its messages: `calendar:Bridge`
/// holds the Bridge calendar's events and not Engineering's.
#[tokio::test]
async fn a_calendar_keeps_its_events_by_its_name() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let r = search(&s, "calendar:Bridge", None, 1_000, None).await;
    assert!(r.errors.is_empty() && r.refused.is_empty(), "{r:?}");
    let names: HashSet<&str> = r
        .rows
        .iter()
        .filter_map(|row| row.name.as_deref())
        .collect();
    assert!(
        names.contains("Reception for the Klingon delegation"),
        "{names:?}"
    );
    assert!(!names.contains("Warp core maintenance"), "{names:?}");
    let labels: HashSet<&str> = r.rows.iter().map(|row| row.source.as_str()).collect();
    assert_eq!(labels, HashSet::from(["Calendar"]));

    let worded = search(&s, "calendar:Bridge klingon semantic:off", None, 10, None).await;
    assert!(
        worded.errors.is_empty() && worded.refused.is_empty(),
        "{worded:?}"
    );
    let first = worded.rows.first().and_then(|row| row.name.as_deref());
    assert_eq!(first, Some("Reception for the Klingon delegation"));
}

/// A person is found where they were only blind-copied or mentioned:
/// Troi on the log Picard sent her a Bcc of, Geordi where an email
/// @-mentions him, Riker (by his number) where a Signal message does.
#[tokio::test]
async fn a_person_is_found_where_they_were_blind_copied_or_mentioned() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let rows = |r: SearchResponse| -> HashSet<String> {
        assert!(r.errors.is_empty() && r.refused.is_empty(), "{r:?}");
        uuids(&r).into_iter().map(String::from).collect()
    };
    for (pasted, key) in [
        ("troi@enterprise.starfleet", "bcc"),
        ("laforge@enterprise.starfleet", "mention"),
        ("+17015550101", "mention"),
    ] {
        let by_key = rows(search(&s, &format!("{key}:{pasted}"), None, 1_000, None).await);
        assert!(!by_key.is_empty(), "{key}:{pasted}: the fixture has one");
        let found = rows(search(&s, pasted, None, 1_000, None).await);
        assert!(
            by_key.is_subset(&found),
            "{pasted}: {:?}",
            by_key.difference(&found)
        );
    }
}

/// The words find an item by a word of its labels, beside `label:`, which
/// matches a label exactly: the index text draws an item's labels
/// (`search_index/src/text.rs`; the addresses it draws are pinned there).
#[tokio::test]
async fn the_words_find_an_item_by_its_labels() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let found = tests::search_part(&s, "patrol", tests::Part::Words, 0, 1_000).await;
    assert!(
        found.rows.iter().any(|r| r.source_id == "google-takeout"
            && r.document_uuid.as_deref() == Some("00000000-0000-8911-b4f4-e7022a921136")),
        "{:?}",
        found
            .rows
            .iter()
            .map(|r| (&r.source_id, &r.document_uuid))
            .collect::<Vec<_>>()
    );
}

/// A hit lands on the message holding the words, whatever the document's
/// file draws around its messages: the index names the item it matched,
/// and its own text, drawn without the file's front matter and folded tool
/// steps, gives no place in the file. The Cowork task's narration sits
/// among several of those.
#[tokio::test]
async fn a_hit_lands_on_the_message_that_says_it() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let narration = "0b75b509-f5c0-8c72-9d36-0da912ada9d9";
    let rows = |found: &SearchResponse| -> Vec<(String, String)> {
        found
            .rows
            .iter()
            .map(|r| (r.uuid.clone(), r.snippet.clone()))
            .collect()
    };
    let words = tests::search_part(&s, "the crew list first", tests::Part::Words, 0, 10).await;
    assert_eq!(
        words.rows.first().map(|r| r.uuid.as_str()),
        Some(narration),
        "{:?}",
        rows(&words)
    );
    // A Meaning hit is a chunk, and lands on the first message it covers:
    // in this short task, the prompt that opens it.
    let meaning = tests::search_part(&s, "the crew list first", tests::Part::Meaning, 0, 10).await;
    let task = &words.rows[0].document_uuid;
    assert_eq!(
        meaning.rows.first().map(|r| &r.document_uuid),
        Some(task),
        "{:?}",
        rows(&meaning)
    );
}

/// Guards the fixture's pictures reaching search: a cat is found among the
/// pictures first at the two rows that carry spot.png, the TNG cat (the
/// Discord message that posts it, and the note about Spot), not at the
/// rows carrying the fixture's other pictures.
#[tokio::test]
async fn a_picture_is_found_by_what_it_shows() {
    const SPOT: [&str; 2] = [
        "018f343d-8c80-80a0-8cba-2322c2061911",
        "00000000-0000-848e-824e-8be851f24e1a",
    ];
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let found = search_part(&s, "a cat", Part::Pictures, 0, 10).await;
    assert_eq!(search_error(&found), None);
    let first: HashSet<&str> = found.rows.iter().take(2).map(|r| r.uuid.as_str()).collect();
    assert_eq!(
        first,
        HashSet::from(SPOT),
        "{:?}",
        found.rows.iter().map(|r| &r.uuid).collect::<Vec<_>>()
    );
}

/// With meaning left out, a search is scoped by `source:` like any other,
/// and its groups count the same rows its pages list.
#[tokio::test]
async fn a_search_narrows_and_groups_with_meaning_left_out() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let words = format!("{SLACK_QUERY} semantic:off");
    let slack = search(&s, &format!("{words} source:slack"), None, 1_000, None).await;
    assert!(slack.total > 0, "the fixture's slack source has the words");
    assert!(slack.rows.iter().all(|r| r.source_id == "slack"));

    let all = search(&s, &words, None, 1_000, None).await;
    let by_source = groups(&s, &words, "source_ref").await;
    let counted: u64 = by_source.groups.iter().map(|g| g.count).sum();
    assert_eq!(counted, all.total);
}

/// A search is one list, however it matched: what the words find is in it,
/// and what is near in meaning joins it above the cutoff. Every document has
/// some similarity, so without a cutoff every search finds them all.
#[tokio::test]
async fn the_cutoff_decides_what_meaning_adds_to_the_words() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let total = |q: String| {
        let s = &s;
        async move {
            let r = search(s, &q, None, 1_000, None).await;
            assert_eq!(search_error(&r), None, "{q}");
            assert!(r.refused.is_empty(), "{q}: {:?}", r.refused);
            r.total
        }
    };
    let off = total(format!("{QUERY} semantic:off")).await;
    let strict = total(format!("{QUERY} semantic:1")).await;
    let default = total(QUERY.to_string()).await;
    let everything = total(format!("{QUERY} semantic:0")).await;
    assert!(off > 0, "the words find something");
    assert_eq!(
        strict, off,
        "nothing is that near, so only the words answer"
    );
    assert!(default >= off, "the words stay whatever the cutoff");
    assert!(
        default < everything,
        "the default cutoff drops the far documents: {default} of {everything}"
    );

    let echoed = search(&s, &format!("{QUERY} semantic:0.4"), None, 1, None).await;
    assert_eq!(echoed.query_echo["semantic_cutoff"], 0.4);
    let echoed = search(&s, &format!("{QUERY} semantic:off"), None, 1, None).await;
    assert_eq!(
        echoed.query_echo["semantic_cutoff"],
        serde_json::Value::Null
    );
}

/// Words nothing holds are not near anything either: the search says it
/// found nothing rather than list the library.
#[tokio::test]
async fn nonsense_finds_little_rather_than_everything() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let everything = search(&s, "xyzzy plugh semantic:0", None, 1_000, None).await;
    let default = search(&s, "xyzzy plugh", None, 1_000, None).await;
    assert!(
        default.total * 4 < everything.total,
        "{} of {}",
        default.total,
        everything.total
    );
}

/// Until the first sync of a source searched by meaning downloads the
/// embedding model, a search must not lose its word matches to it, nor
/// hide why meaning is missing.
#[tokio::test]
async fn a_search_keeps_its_words_when_meaning_cannot_answer_and_says_so() {
    let root = fixture_root();
    let mut s = index_over(root.path()).await;
    let elsewhere = tempfile::tempdir().unwrap();
    s.local_embedder = std::sync::Arc::new(super::local_embedder::LocalEmbedder::new(
        std::sync::Arc::new(super::models::ModelGate::new(
            elsewhere.path(),
            Ok(elsewhere.path().join("models")),
        )),
        std::time::Duration::from_millis(1),
    ));

    let r = search(&s, QUERY, None, 1_000, None).await;
    assert_eq!(search_error(&r), None);
    assert!(!r.rows.is_empty(), "the words still answer");
    let partial = r.query_echo["partial"].as_str().expect("and it says so");
    assert!(partial.contains("could not answer"), "{partial}");
    assert!(
        super::unanswered(&r).iter().any(|why| why == partial),
        "and a script hears it"
    );

    let off = search(&s, &format!("{QUERY} semantic:off"), None, 1_000, None).await;
    assert_eq!(off.query_echo["partial"], serde_json::Value::Null);
    assert_eq!(off.total, r.total, "the same words, with nothing missing");
}

/// A script still naming a tab is told, not handed a different list.
#[tokio::test]
async fn a_search_naming_a_tab_is_refused() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let params = super::SearchParams {
        q: Some(QUERY.to_string()),
        limit: Some(1),
        offset: None,
        sort: None,
        through: None,
        among: None,
        within: None,
        tab: Some("words".to_string()),
        rankings: None,
    };
    let r = super::answer_search(&s, params).await;
    assert!(r.rows.is_empty());
    assert!(r.refused[0].contains("semantic:off"), "{:?}", r.refused);
}

/// `rankings=` answers each ranking the search fused, as fusion read it,
/// so a fusion can be tried offline: every row the search answers is in
/// one of them, each is in rank order, and only the words ranking says
/// which of its queries found a document.
#[tokio::test]
async fn a_search_asked_for_its_rankings_answers_each_one_fused() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let params = super::SearchParams {
        q: Some(format!("{QUERY} semantic:0")),
        limit: Some(1_000),
        offset: None,
        sort: None,
        through: None,
        among: None,
        within: None,
        tab: None,
        rankings: Some(1_000),
    };
    let r = super::answer_search(&s, params).await;
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    let rankings = r.rankings.expect("asked for, and the query has free text");
    assert!(!rankings.words.is_empty() && !rankings.text.is_empty());
    for (name, ranking) in [
        ("words", &rankings.words),
        ("text", &rankings.text),
        ("pictures", &rankings.pictures),
    ] {
        let places: Vec<usize> = ranking.iter().map(|x| x.rank).collect();
        assert_eq!(places, (1..=ranking.len()).collect::<Vec<_>>(), "{name}");
        assert!(
            ranking.windows(2).all(|w| w[0].score >= w[1].score),
            "{name} is not best first"
        );
        assert!(
            ranking
                .iter()
                .all(|x| x.words.is_some() == (name == "words")),
            "{name}: a tier where there should be none, or none where there should be"
        );
    }
    let ranked: HashSet<&str> = [&rankings.words, &rankings.text, &rankings.pictures]
        .into_iter()
        .flatten()
        .map(|x| x.document_uuid.as_str())
        .collect();
    for row in &r.rows {
        let document = row.document_uuid.as_deref().unwrap_or(&row.uuid);
        assert!(ranked.contains(document), "{document} is in no ranking");
    }

    let plain = search(&s, QUERY, None, 10, None).await;
    assert!(plain.rankings.is_none(), "only when asked");
}

/// The fixture's documents whose keyword index holds `fts` (an FTS5
/// query) in some piece's own title or body, or, with `every_piece`, in
/// every one of them: what a quoted phrase or a `-word` asks of a piece.
/// Every piece's context holds the places above it, `Enterprise-D` among
/// them.
async fn documents_holding(
    root: &std::path::Path,
    fts: &str,
    every_piece: bool,
) -> HashSet<String> {
    let mut grid = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(datalib_runtime::layout::grid_index_db(root))
        .read_only(true)
        .connect()
        .await
        .unwrap();
    let held: Vec<String> = test_sql!(
        "WITH hold AS (SELECT n.doc_id, count(*) AS n FROM search_fts f \
                         JOIN search_sections s ON s.section_id = f.rowid \
                         JOIN search_nodes n ON n.node_id = s.node_id \
                        WHERE search_fts MATCH ?1 GROUP BY n.doc_id), \
              pieces AS (SELECT n.doc_id, count(*) AS n FROM search_sections s \
                           JOIN search_nodes n ON n.node_id = s.node_id GROUP BY n.doc_id) \
         SELECT d.document_uuid FROM hold JOIN pieces USING (doc_id) \
           JOIN search_documents d USING (doc_id) \
          WHERE NOT ?2 OR hold.n = pieces.n"
    )
    .query_scalar()
    .bind(format!("{{title body}} : ({fts})"))
    .bind(every_piece)
    .fetch_all(&mut grid)
    .await
    .unwrap();
    sqlx::Connection::close(grid).await.unwrap();
    held.into_iter().collect()
}

fn documents_of(r: &SearchResponse) -> HashSet<String> {
    r.rows
        .iter()
        .map(|row| {
            row.document_uuid
                .clone()
                .expect("a ranked row is in a document")
        })
        .collect()
}

/// Repro (#1887): a quoted phrase is required only of the words matcher.
/// Meaning embeds the phrase without its quotes and adds every document
/// near it, so `"warp core"` lists documents that never say it.
#[tokio::test]
async fn a_quoted_phrase_is_held_by_every_document_found() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let holding = documents_holding(root.path(), "\"warp core\"", false).await;
    assert!(!holding.is_empty(), "the fixture says it");

    let found = search(&s, "\"warp core\"", None, 1_000, None).await;
    assert_eq!(search_error(&found), None);
    let lacking: Vec<String> = documents_of(&found).difference(&holding).cloned().collect();
    assert!(
        lacking.is_empty(),
        "{} of {} documents found never say \"warp core\": {lacking:?}",
        lacking.len(),
        found.rows.len()
    );
}

/// Repro (#1887): `-word` is applied by the words matcher alone, to one
/// message at a time. Meaning drops it before it embeds, so a document
/// every piece of which says the word is still found.
#[tokio::test]
async fn an_excluded_word_keeps_out_a_document_that_says_it_everywhere() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let saturated = documents_holding(root.path(), "enterprise", true).await;
    assert!(!saturated.is_empty(), "the fixture has such documents");

    let found = search(&s, "starship -enterprise", None, 1_000, None).await;
    assert_eq!(search_error(&found), None);
    let leaked: Vec<String> = documents_of(&found)
        .intersection(&saturated)
        .cloned()
        .collect();
    assert!(
        leaked.is_empty(),
        "{} documents that say `enterprise` in every piece came back: {leaked:?}",
        leaked.len()
    );
}

/// The index files a document's title with its first message's text, and
/// that message does not say the title: `"art of"` is in the name of the
/// book `The Art of Diplomacy`, and in none of its notes. It opens the book,
/// and `-"art of"` leaves out the book and its notes.
#[tokio::test]
async fn a_title_is_the_documents_words_and_not_its_first_messages() {
    const BOOK: &str = "00000000-0000-842f-b9a6-cc14dbeb0fbc";
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let kept = async |words: &str| -> Vec<String> {
        let found = search(&s, &format!("under:{BOOK} {words}"), None, 50, None).await;
        assert_eq!(search_error(&found), None);
        found.rows.into_iter().map(|r| r.uuid).collect()
    };
    let everything = kept("").await;
    assert!(everything.len() > 2, "the book has notes: {everything:?}");
    assert_eq!(kept("\"art of\"").await, [BOOK]);
    assert_eq!(kept("-\"art of\"").await, Vec::<String>::new());
}

/// A page of one chat's messages gives each the places above it once: they
/// were once repeated on each row for every row of the chat beside it, so a
/// page of 2,000 was 646 MB.
#[tokio::test]
async fn a_page_of_one_chat_gives_each_row_its_path_once() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let found = search(&s, "source:discord -is:document", None, 1_000, None).await;
    assert_eq!(search_error(&found), None);
    let mut beside: BTreeMap<&str, usize> = BTreeMap::new();
    for row in &found.rows {
        *beside
            .entry(row.document_uuid.as_deref().unwrap_or_default())
            .or_default() += 1;
        let above: BTreeSet<&str> = row.above.iter().map(|a| a.uuid.as_str()).collect();
        assert_eq!(above.len(), row.above.len(), "above {}", row.uuid);
        assert!(
            row.above_ref.len() <= row.above.len(),
            "the In column of {} names {} places, of {} above it",
            row.uuid,
            row.above_ref.len(),
            row.above.len()
        );
    }
    let most = beside.values().max();
    assert!(
        most > Some(&10),
        "a chat with many rows on the page: {beside:?}"
    );
    assert!(found.rows.iter().any(|r| !r.above_ref.is_empty()));
}

/// A search with words is grouped by the rows it shows. Grouped by each
/// document's own row, one whose own row the filters drop was in no group,
/// and a group's count was not its page's.
#[tokio::test]
async fn a_search_with_words_groups_the_rows_it_shows() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let q = "warp semantic:off -is:document";
    let shown = search(&s, q, None, 1_000, None).await;
    assert_eq!(search_error(&shown), None);
    assert!(shown.rows.len() > 2, "the fixture says it");
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    for row in &shown.rows {
        *kinds.entry(row.kind.clone()).or_default() += 1;
    }
    let grouped = groups(&s, q, "kind").await;
    let counted: BTreeMap<String, usize> = grouped
        .groups
        .iter()
        .map(|g| (g.values[0].clone().unwrap(), g.count as usize))
        .collect();
    assert_eq!(counted, kinds);
    for (kind, n) in kinds {
        let within = serde_json::json!([["kind", kind]]).to_string();
        let page = search_within(&s, q, &within, 1_000).await;
        assert_eq!(page.rows.len(), n, "the page of {kind}");
    }
}

/// An email's subject is its thread's title, and its sender is its own. A
/// quoted phrase of the subject kept the thread's row alone, `from:` the
/// email's alone, and the two together nothing. `"Mission Briefing"` is in
/// the subject of three senders' emails and in none of their texts.
#[tokio::test]
async fn a_phrase_of_a_subject_is_found_beside_a_person() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let found = async |q: &str| -> Vec<(String, String, String)> {
        let found = search(&s, q, None, 50, None).await;
        assert_eq!(search_error(&found), None, "{q}");
        let shown = |r: SearchRow| (r.kind, r.author, r.name.unwrap_or_default());
        found.rows.into_iter().map(shown).collect()
    };
    let email = |author: &str| ("Email".to_string(), author.to_string(), String::new());

    let threads = found("source:tng_email \"Mission Briefing\"").await;
    assert_eq!(
        threads.iter().map(|(kind, _, _)| kind).collect::<Vec<_>>(),
        ["Email Thread"],
        "with no one named, the thread's own row says it"
    );
    for (key, author) in [
        ("from:command@starfleet.gov", "Starfleet Command"),
        (
            "from:command@starfleet.gov semantic:off",
            "Starfleet Command",
        ),
        ("from:laforge@enterprise.starfleet", "Geordi La Forge"),
        (
            "to:riker@enterprise.starfleet from:picard@enterprise.starfleet",
            "Jean-Luc Picard",
        ),
    ] {
        let q = format!("{key} \"Mission Briefing\"");
        assert_eq!(found(&q).await, [email(author)], "{q}");
    }
    assert!(found("from:hello@risa.tourism \"Mission Briefing\"")
        .await
        .is_empty());
    // One phrase is the subject's, the other the email's own.
    let q = "from:laforge@enterprise.starfleet \"Mission Briefing\" \"coolant cycle\"";
    assert_eq!(found(q).await, [email("Geordi La Forge")], "{q}");
}

/// A document is found by its picture: a picture whose vector is the
/// query's own is the first the pictures' ranking finds, at the picture's
/// row, and the whole search finds its document; `semantic:off` reads no
/// picture. The picture is filed after the index first held its vectors,
/// so it is also read again when the cache moves.
#[tokio::test]
async fn a_document_is_found_at_its_picture() {
    const SEEN: &str = "a bowl of ramen noodles with chopsticks";
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let before = search_part(&s, SEEN, Part::Pictures, 0, 10).await;
    assert_eq!(search_error(&before), None);
    assert!(before.rows.is_empty(), "the fixture holds no picture");

    let words = search_part(&s, QUERY, Part::Words, 0, 1).await;
    let row = words.rows.first().expect("a row to give a picture");
    let document = row.document_uuid.clone().expect("a row in a document");
    let finds_it = |r: &SearchResponse| {
        r.rows
            .iter()
            .any(|r| r.document_uuid.as_deref() == Some(document.as_str()))
    };
    assert!(
        !finds_it(&search(&s, SEEN, None, 50, None).await),
        "the search finds the document without its picture"
    );
    let vector = s.local_embedder.embed(SEEN).unwrap();
    let images = datalib_search_index::image_key();
    let cache = datalib_search_index::InferenceCache::open(
        &datalib_runtime::layout::inference_cache_db(root.path()),
    )
    .await
    .unwrap();
    cache
        .put(&images, &[("seen".into(), vector)])
        .await
        .unwrap();
    cache
        .file_images(
            &images,
            &row.source_id,
            &[datalib_search_index::FiledImage {
                node_uuid: row.uuid.clone(),
                picture: "the blob's blake3".into(),
                document_uuid: document.clone(),
                render: "a picture".into(),
                embedded: Ok("seen".into()),
            }],
        )
        .await
        .unwrap();
    cache.close().await;

    let pictures = search_part(&s, SEEN, Part::Pictures, 0, 10).await;
    assert_eq!(search_error(&pictures), None);
    let found: Vec<(&str, Option<&str>)> = pictures
        .rows
        .iter()
        .map(|r| (r.uuid.as_str(), r.document_uuid.as_deref()))
        .collect();
    assert_eq!(found, [(row.uuid.as_str(), Some(document.as_str()))]);

    assert!(
        finds_it(&search(&s, SEEN, None, 50, None).await),
        "the fused search lost the picture's document"
    );
    let off = search_part(&s, &format!("{SEEN} semantic:off"), Part::Pictures, 0, 10).await;
    assert!(off.rows.is_empty());
}

/// A Markdown note is found section by section: a word in one section,
/// the `date::` written under a heading, or the `geo:` place under it
/// finds that heading's row and no other part of the note. TNG's `Medical
/// log` opens with a heading that says so again, dated and placed in San
/// Francisco, and has a `## Follow-up`, dated a week later and placed in
/// Paris. `under:` the note finds both, and `under:` its title's heading
/// that heading alone, as what follows it sits in the note.
#[tokio::test]
async fn a_notes_sections_are_found_by_their_words_dates_and_places() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let headings = search(&s, "source:tng_notes kind:Heading", None, 100, None).await;
    let uuid_of = |name: &str| {
        headings
            .rows
            .iter()
            .find(|r| r.name.as_deref() == Some(name))
            .map(|r| r.uuid.clone())
            .unwrap_or_else(|| panic!("no heading {name:?} in {:?}", headings.rows))
    };
    let log = uuid_of("Medical log");
    let follow_up = uuid_of("Follow-up");
    let diagnostics = uuid_of("Diagnostics");
    let found = |r: &SearchResponse| -> BTreeSet<String> {
        assert_eq!(search_error(r), None);
        r.rows.iter().map(|row| row.uuid.clone()).collect()
    };
    let only = |uuid: &str| BTreeSet::from([uuid.to_string()]);

    for (words, section) in [
        ("convalescence", &follow_up),
        ("\"dilithium matrix\"", &diagnostics),
    ] {
        let q = format!("source:tng_notes {words}");
        let hit = search_part(&s, &q, Part::Words, 0, 100).await;
        assert_eq!(found(&hit), only(section), "{q}");
    }

    for (day, section) in [("2364-04-14", &log), ("2364-04-20", &follow_up)] {
        let q = format!("source:tng_notes after:{day}T00:00:00+00:00 before:{day}T23:59:59+00:00");
        assert_eq!(
            found(&search(&s, &q, None, 100, None).await),
            only(section),
            "{q}"
        );
    }

    let san_francisco = datalib_h3::locate(37.8022, -122.4486).unwrap();
    let paris = datalib_h3::locate(48.8566, 2.3522).unwrap();
    let city = |cell: datalib_h3::CellIndex| cell.parent(datalib_h3::Resolution::Seven).unwrap();
    for (cell, section) in [
        (san_francisco, &log),
        (paris, &follow_up),
        (city(paris), &follow_up),
    ] {
        let q = format!("source:tng_notes h3:{:x}", u64::from(cell));
        assert_eq!(
            found(&search(&s, &q, None, 100, None).await),
            only(section),
            "{q}"
        );
    }
    for (point, section) in [("37.8022,-122.4486", &log), ("48.8566,2.3522", &follow_up)] {
        let q = format!("source:tng_notes near:{point},1km");
        assert_eq!(
            found(&search(&s, &q, None, 100, None).await),
            only(section),
            "{q}"
        );
    }

    let q = "source:tng_notes kind:Note subject:\"Medical log\"";
    let notes = search(&s, q, None, 100, None).await;
    let [note] = &notes.rows[..] else {
        panic!("one note called that: {:?}", notes.rows)
    };
    for (node, holds) in [(&note.uuid, vec![&log, &follow_up]), (&log, vec![&log])] {
        let q = format!("under:{node} kind:Heading");
        assert_eq!(
            found(&search(&s, &q, None, 100, None).await),
            holds.into_iter().cloned().collect(),
            "{q}"
        );
    }
}

/// A Google Doc and a Notion page are found heading by heading: a phrase
/// in one heading's part finds that heading's row, and `under:` on a
/// heading keeps the headings below it, and in a Doc the comment thread
/// made in its part.
#[tokio::test]
async fn a_docs_and_a_pages_headings_are_found_by_their_words() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let heading = |source: &'static str, name: &'static str| {
        let s = &s;
        async move {
            let q = format!("source:{source} kind:Heading");
            let rows = search(s, &q, None, 100, None).await.rows;
            rows.iter()
                .find(|r| r.name.as_deref() == Some(name))
                .map(|r| r.uuid.clone())
                .unwrap_or_else(|| panic!("no heading {name:?} in {source}: {rows:?}"))
        }
    };
    let away = heading("google-drive", "Away team").await;
    let overview = heading("notion", "Mission Overview").await;
    let roster = heading("notion", "Crew Roster").await;
    let alpha = heading("notion", "Alpha shift").await;
    let found = |r: &SearchResponse| -> BTreeSet<String> {
        assert_eq!(search_error(r), None);
        r.rows.iter().map(|row| row.uuid.clone()).collect()
    };

    for (q, section) in [
        ("source:google-drive \"Away team protocols\"", &away),
        ("source:notion \"bridge handoff\"", &roster),
        ("source:notion \"Cardassian envoy\"", &alpha),
    ] {
        let hit = search_part(&s, q, Part::Words, 0, 100).await;
        assert_eq!(found(&hit), BTreeSet::from([section.clone()]), "{q}");
    }

    let under = |uuid: &str| format!("under:{uuid}");
    let kinds = |r: &SearchResponse| -> BTreeSet<(String, Option<String>)> {
        r.rows
            .iter()
            .map(|row| (row.kind.clone(), row.name.clone()))
            .collect()
    };
    let in_away = search(&s, &under(&away), None, 100, None).await;
    assert_eq!(
        kinds(&in_away),
        BTreeSet::from([
            ("Heading".to_string(), Some("Away team".to_string())),
            (
                "Google Doc Comment".to_string(),
                Some("Phaser on stun".to_string())
            ),
            // The text that goes on after the thread is a node of its own.
            (
                "Part".to_string(),
                Some("Beam down Report to the bridge".to_string())
            ),
        ]),
    );
    let in_overview = search(&s, &under(&overview), None, 100, None).await;
    let names: BTreeSet<_> = in_overview
        .rows
        .iter()
        .filter_map(|r| r.name.clone())
        .collect();
    assert_eq!(
        names,
        [
            "Mission Overview",
            "Crew Roster",
            "Standing Orders",
            "Reference Material"
        ]
        .map(String::from)
        .into(),
    );
}
