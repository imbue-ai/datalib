//! Every key of the search bar takes a value the library can match, or is
//! refused naming the values there are; and folds case as its row of the
//! key table says. `kind:photo` once found nothing beside `kind:Photo`'s
//! forty rows, and `channel:` a name no channel has found nothing, with no
//! word why.

use std::sync::Arc;

use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::kinds::{Kind, NodeKey};
use datalib_unified_grid_and_search_index::dolt_repo::DoltRepo;
use datalib_unified_grid_and_search_index::keys::Configured;
use datalib_unified_grid_and_search_index::query::parse_query;
use datalib_unified_grid_and_search_index::repo::IndexRepo;

use crate::dolt_backend_integration::unique_db_path;
use crate::places::{row, stamp, sync, thread_in, workspace, SOURCE};

/// A library and the config it is read under.
struct Library {
    repo: DoltRepo,
    configured: Configured,
}

/// A workspace `ws` holding the channel `Bridge` (uuid `bridge`), which
/// holds thread `t1`, whose messages are `m1` and `m2`.
async fn library() -> Library {
    let root = Arc::new(unique_db_path().parent().unwrap().to_path_buf());
    synced(&root).await;
    Library {
        repo: DoltRepo::open(root).await.expect("open the repo"),
        configured: Configured::default(),
    }
}

/// [`library`], under a config of two sources, `slack` (whose rows those
/// are) and `notion`, which has none yet, each with a step. No sync has
/// run since, so the index holds no node for either.
async fn configured() -> Library {
    Library {
        configured: Configured {
            groups: vec![SOURCE.to_string(), "notion".to_string()],
            steps: vec![
                format!("{SOURCE}/render_markdown"),
                "notion/ingest".to_string(),
            ],
        },
        ..library().await
    }
}

async fn synced(root: &std::path::Path) {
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
    sync(root, vec![workspace("ws"), bridge], vec![t1], vec![]).await;
}

/// The uuids `query` finds, sorted, as the applet reads it; or its refusal.
async fn found(library: &Library, query: &str) -> Result<Vec<String>, String> {
    let repo = &library.repo;
    let parsed = repo
        .read_values(parse_query(query), &library.configured)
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

/// A value of a set the build or the config defines finds nothing while
/// no row has it, and is not refused: the problems' count asks for
/// `kind:Problem` in a library with none, and a source's own view for
/// `source:<id>` before its first sync, which a streaming sync's grid
/// opens on. A value outside the set is refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_value_the_build_or_the_config_defines_finds_nothing_until_a_row_has_it() {
    let repo = configured().await;
    for query in [
        "kind:Problem",
        "kind:problem",
        "source:notion is:document",
        "source:NOTION is:document",
        "step:notion/ingest",
        "code:fetch_failed",
        "change:modified",
    ] {
        assert_eq!(found(&repo, query).await, Ok(Vec::new()), "{query}");
    }
    assert_eq!(
        found(&repo, "source:slack kind:message").await,
        Ok(["m1", "m2"].map(String::from).to_vec())
    );
    for (query, naming) in [
        ("kind:Problme", "Problem"),
        ("source:notoin", "notion"),
        ("step:notion/ingset", "notion/ingest"),
        ("code:fetch_faild", "fetch_failed"),
    ] {
        let why = found(&repo, query)
            .await
            .expect_err("no such value is defined");
        assert!(
            why.starts_with(&format!("`{query}` matches nothing")) && why.contains(naming),
            "{query}: {why}"
        );
    }
    let why = found(&repo, "change:moved")
        .await
        .expect_err("no such change");
    assert_eq!(
        why,
        "`change:` takes one of added, removed, modified, unchanged, not `moved`"
    );
}

/// An id names one thing, so one the index does not hold finds nothing and
/// is not refused: the Library lists a source before its first sync and
/// opens it on `under:` its data, and a link to a thing since deleted is
/// still a link.
#[tokio::test(flavor = "multi_thread")]
async fn an_id_the_library_does_not_hold_finds_nothing() {
    let library = configured().await;
    let unsynced = datalib_uri::library::source_data_uuid("notion");
    for query in [
        format!("under:{unsynced} is:document"),
        format!("under:{unsynced} shields"),
        format!("id:{unsynced}"),
        "id:M-ncc1701-0042".to_string(),
    ] {
        assert_eq!(found(&library, &query).await, Ok(Vec::new()), "{query}");
    }
    assert_eq!(
        found(&library, &format!("-under:{unsynced} kind:message")).await,
        Ok(["m1", "m2"].map(String::from).to_vec()),
        "leaving out what is not there leaves everything"
    );
    assert_eq!(
        found(&library, "under:t1").await,
        Ok(["m1", "m2", "t1"].map(String::from).to_vec())
    );
}
