//! A render's problems, filed as nodes and indexed: the main grid finds
//! them by their kind and by what only a problem has.

use std::path::PathBuf;
use std::sync::Arc;

use datalib_etl_render::kinds::PROBLEM;
use datalib_schema::problems::{Outcome, Problem, ProblemRow, Reason, Scope, Stage};
use datalib_unified_grid_and_search_index::dolt_repo::DoltRepo;
use datalib_unified_grid_and_search_index::grid_columns::GridColumn;
use datalib_unified_grid_and_search_index::keys;
use datalib_unified_grid_and_search_index::query::{parse_query, ParsedQuery};
use datalib_unified_grid_and_search_index::repo::IndexRepo;
use datalib_unified_grid_and_search_index::search::SearchRow;
use datalib_unified_grid_and_search_index::view;

use crate::dolt_backend_integration::unique_db_path;
use crate::places::{channel, row, stamp, sync, thread_in, workspace, SOURCE};

fn found(document: &str, item: &str, outcome: Outcome, problem: Problem) -> ProblemRow {
    ProblemRow::new(
        SOURCE,
        Stage::Render,
        Scope::Markdown(document),
        Some(item),
        outcome,
        problem,
        None,
    )
}

/// Thread `t1` holds message `m1`, which lost its time and a piece of its
/// text; thread `t2` would not render at all.
async fn library() -> DoltRepo {
    library_at(&fresh_root()).await
}

fn fresh_root() -> Arc<PathBuf> {
    Arc::new(unique_db_path().parent().unwrap().to_path_buf())
}

async fn library_at(root: &Arc<PathBuf>) -> DoltRepo {
    let mut t1 = thread_in("ws", "bridge", "t1", 1);
    t1.rows.push(row("m1", "t1", "t1", &stamp(10)));
    t1.problems = vec![
        found(
            "t1",
            "m1",
            Outcome::Nulled,
            Problem::field("sent", Reason::CoercionFailed, "yesterday"),
        ),
        found(
            "t1",
            "m1",
            Outcome::Nulled,
            Problem::lossy("no_emoji", Some("text".into()), "warp"),
        ),
    ];
    let mut t2 = thread_in("ws", "bridge", "t2", 2);
    t2.problems = vec![found(
        "t2",
        "t2",
        Outcome::Dropped,
        Problem::record(Reason::RenderFailed, "no warp field"),
    )];
    sync(
        root,
        vec![workspace("ws"), channel("ws", "bridge")],
        vec![t1, t2],
        vec![],
    )
    .await;
    DoltRepo::open(root.clone()).await.expect("open the repo")
}

async fn rows(repo: &DoltRepo, query: &str) -> Vec<SearchRow> {
    let parsed = read(repo, query).await;
    assert_eq!(parsed.refusal(), None, "{query}");
    repo.search(&parsed, 100)
        .await
        .unwrap_or_else(|e| panic!("search {query}: {e}"))
}

/// `query` read against the library, as the applet reads it.
async fn read(repo: &DoltRepo, query: &str) -> ParsedQuery {
    repo.read_values(parse_query(query))
        .await
        .unwrap_or_else(|e| panic!("read {query}: {e}"))
}

/// The codes of the problems `query` finds, or the uuid of what else it does.
async fn codes(repo: &DoltRepo, query: &str) -> Vec<String> {
    let mut codes: Vec<String> = rows(repo, query)
        .await
        .into_iter()
        .map(|r| r.code.unwrap_or(r.uuid))
        .collect();
    codes.sort();
    codes
}

#[tokio::test(flavor = "multi_thread")]
async fn a_problem_is_found_by_what_only_a_problem_has() {
    let repo = library().await;
    let all = ["coercion_failed", "no_emoji", "render_failed"];
    for (query, wanted) in [
        ("kind:Problem", &all[..]),
        ("severity:*", &all),
        ("step:slack/render_markdown", &all),
        ("severity:error", &all[2..]),
        ("severity:warning", &all[..2]),
        ("code:no_emoji", &all[1..2]),
        ("kind:Problem -severity:error", &all[..2]),
        ("severity:warning -code:no_emoji", &all[..1]),
        ("under:m1 severity:*", &all[..2]),
        ("under:t2 severity:*", &all[2..]),
        ("under:bridge severity:*", &all),
        ("code:NO_EMOJI", &all[1..2]),
        // A reason no problem here gives is a code all the same.
        ("code:fetch_failed", &[]),
        ("step:SLACK/render_markdown", &all),
        // What no problem is has no severity to be told apart by.
        ("-severity:*", &["bridge", "m1", "t1", "t2", "ws"]),
    ] {
        assert_eq!(codes(&repo, query).await, wanted, "{query}");
    }
    let refusal = parse_query("severity:bad").refusal();
    assert_eq!(
        refusal.as_deref(),
        Some("`severity:` takes one of error, warning, not `bad`")
    );
    let refusal = read(&repo, "code:nothing_such").await.refusal();
    assert!(
        refusal.as_deref().is_some_and(|why| why.starts_with(
            "`code:nothing_such` matches nothing in the library; the most common are \
             coercion_failed, no_emoji, render_failed, undeserializable, no_identity,"
        )),
        "{refusal:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_problems_row_says_what_it_is_and_what_it_is_about() {
    let repo = library().await;
    let [failed] = &rows(&repo, "severity:error").await[..] else {
        panic!("one error");
    };
    assert_eq!(failed.kind, PROBLEM.label());
    assert_eq!(failed.severity.as_deref(), Some("error"));
    assert_eq!(failed.step_id.as_deref(), Some("slack/render_markdown"));
    assert_eq!(failed.document_uuid.as_deref(), Some("t2"));
    assert_eq!(failed.above_uuid.as_deref(), Some("t2"));
    assert_eq!(
        failed.name.as_deref(),
        Some("This record could not be rendered: no warp field")
    );
    let [message] = &rows(&repo, "under:m1 -kind:Problem").await[..] else {
        panic!("the message alone");
    };
    assert_eq!((&message.severity, &message.code), (&None, &None));
}

/// The search bar suggests the values the query's rows hold, and the grid
/// sorts and groups by them, the rows with none together.
#[tokio::test(flavor = "multi_thread")]
async fn a_problems_values_are_counted_sorted_and_grouped() {
    let repo = library().await;
    let counted = |q: &'static str, key: &'static str, typed: &'static str| {
        let repo = &repo;
        async move {
            let key = keys::grid().find(key).expect("a key");
            repo.key_values(&parse_query(q), key, typed)
                .await
                .expect("count the values")
        }
    };
    let some = |v: &str, n: u64| (v.to_string(), Some(n));
    // Then the codes no problem here has, which find nothing.
    assert_eq!(
        counted("", "code", "").await[..4],
        [
            some("coercion_failed", 1),
            some("no_emoji", 1),
            some("render_failed", 1),
            some("undeserializable", 0)
        ]
    );
    assert_eq!(
        counted("", "code", "FAILED").await,
        [
            some("coercion_failed", 1),
            some("render_failed", 1),
            some("fetch_failed", 0)
        ]
    );
    assert_eq!(
        counted("severity:warning", "step", "").await,
        [some("slack/render_markdown", 2)]
    );

    let by = [view::group_value::<GridColumn>("severity").unwrap()];
    let mut groups: Vec<(Option<String>, u64)> = repo
        .group_counts(&parse_query(""), &by, None)
        .await
        .expect("group by severity")
        .groups
        .into_iter()
        .map(|g| (g.values[0].clone(), g.count))
        .collect();
    groups.sort();
    assert_eq!(
        groups,
        [
            (None, 5),
            (Some("error".to_string()), 1),
            (Some("warning".to_string()), 2)
        ]
    );
    let within = |value: Option<&str>| {
        [datalib_unified_grid_and_search_index::group::Within {
            by: by[0],
            value: value.map(String::from),
        }]
    };
    for (value, wanted) in [(Some("error"), 1), (Some("warning"), 2), (None, 5)] {
        let listed = repo
            .ordered_uuids(&parse_query(""), &[], &within(value))
            .await
            .expect("list one group");
        assert_eq!(listed.uuids.len(), wanted, "{value:?}");
    }

    let order = view::order::<GridColumn>("code:desc").unwrap();
    let listed = repo
        .ordered_uuids(&parse_query("kind:Problem"), &order, &[])
        .await
        .expect("sort by code");
    let sorted: Vec<Option<String>> = repo
        .rows_by_uuids(&listed.uuids)
        .await
        .expect("read the rows")
        .into_iter()
        .map(|r| r.code)
        .collect();
    assert_eq!(
        sorted,
        ["render_failed", "no_emoji", "coercion_failed"].map(|c| Some(c.to_string()))
    );
}

/// A document rendered again without its problem takes the problem with
/// it, from the store and from the index.
#[tokio::test(flavor = "multi_thread")]
async fn a_problem_goes_with_what_it_was_about() {
    let root = fresh_root();
    let repo = library_at(&root).await;
    sync(
        &root,
        vec![],
        vec![thread_in("ws", "bridge", "t2", 2)],
        vec!["t1"],
    )
    .await;
    assert_eq!(codes(&repo, "severity:*").await, Vec::<String>::new());
    assert_eq!(codes(&repo, "kind:Problem").await, Vec::<String>::new());
    assert_eq!(codes(&repo, "").await, ["bridge", "t2", "ws"]);
}

/// A pass after the first copies only what changed, the problems'
/// severities and codes included.
#[tokio::test(flavor = "multi_thread")]
async fn a_problem_found_later_reaches_the_index_with_what_only_it_has() {
    let root = fresh_root();
    let repo = library_at(&root).await;
    let mut t2 = thread_in("ws", "bridge", "t2", 2);
    t2.problems = vec![found(
        "t2",
        "t2",
        Outcome::Nulled,
        Problem::lossy("no_table", None, "a star chart"),
    )];
    sync(&root, vec![], vec![t2], vec![]).await;
    assert_eq!(codes(&repo, "code:no_table").await, ["no_table"]);
    assert_eq!(codes(&repo, "severity:error").await, Vec::<String>::new());
    assert_eq!(
        codes(&repo, "severity:warning").await,
        ["coercion_failed", "no_emoji", "no_table"]
    );
}
