//! Every key of the search bar takes a value the library can match, or is
//! refused naming the values there are; and folds case as its row of the
//! key table says. `kind:photo` once found nothing beside `kind:Photo`'s
//! forty rows, and `channel:` a name no channel has found nothing, with no
//! word why.

use std::sync::Arc;

use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::kinds::{Kind, NodeKey};
use datalib_unified_grid_and_search_index::dolt_repo::DoltRepo;
use datalib_unified_grid_and_search_index::query::parse_query;
use datalib_unified_grid_and_search_index::repo::IndexRepo;

use crate::dolt_backend_integration::unique_db_path;
use crate::places::{row, stamp, sync, thread_in, workspace, SOURCE};

/// A workspace `ws` holding the channel `Bridge` (uuid `bridge`), which
/// holds thread `t1`, whose messages are `m1` and `m2`.
async fn library() -> DoltRepo {
    let root = Arc::new(unique_db_path().parent().unwrap().to_path_buf());
    let bridge = DataNodeRow::new(
        "bridge",
        SOURCE,
        Kind::new("Slack Channel").found_by(NodeKey::Channel),
    )
    .named(Some("Bridge".to_string()))
    .place()
    .under(&Lineage::top().below(&workspace("ws")));
    let mut t1 = thread_in("ws", "bridge", "t1", 1);
    t1.rows.push(row("m1", "t1", "t1", &stamp(10)));
    t1.rows.push(row("m2", "t1", "t1", &stamp(11)));
    sync(&root, vec![workspace("ws"), bridge], vec![t1], vec![]).await;
    DoltRepo::open(root).await.expect("open the repo")
}

/// The uuids `query` finds, sorted, as the applet reads it; or its refusal.
async fn found(repo: &DoltRepo, query: &str) -> Result<Vec<String>, String> {
    let parsed = repo
        .read_values(parse_query(query))
        .await
        .unwrap_or_else(|e| panic!("read {query}: {e}"));
    if let Some(why) = parsed.refusal() {
        return Err(why);
    }
    let mut uuids: Vec<String> = repo
        .search(&parsed, 100)
        .await
        .unwrap_or_else(|e| panic!("search {query}: {e}"))
        .into_iter()
        .map(|r| r.uuid)
        .collect();
    uuids.sort();
    Ok(uuids)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_kind_is_found_whatever_its_case() {
    let repo = library().await;
    let messages = Ok(vec!["m1".to_string(), "m2".to_string()]);
    for query in [
        "kind:Message",
        "kind:message",
        "kind:MESSAGE",
        "-kind:\"slack THREAD\" kind:message",
    ] {
        assert_eq!(found(&repo, query).await, messages, "{query}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_value_the_library_does_not_hold_is_refused_naming_what_it_does() {
    let repo = library().await;
    let why = found(&repo, "kind:Mesage")
        .await
        .expect_err("no kind is Mesage");
    assert!(
        why.contains("`kind:Mesage`") && why.contains("Message") && why.contains("Slack Thread"),
        "{why}"
    );
    let why = found(&repo, "-channel:Nowhere")
        .await
        .expect_err("no channel is Nowhere");
    assert!(
        why.contains("`channel:Nowhere`") && why.contains("Bridge"),
        "{why}"
    );
    assert_eq!(
        found(&repo, "channel:bridge").await,
        Ok(["bridge", "m1", "m2", "t1"].map(String::from).to_vec()),
        "a channel's name folds case too"
    );
}
