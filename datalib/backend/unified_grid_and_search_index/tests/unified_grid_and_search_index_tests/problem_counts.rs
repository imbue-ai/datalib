//! A node's problems counted by severity, from the rows one search keeps,
//! as `POST /library/problems` counts them.

use std::sync::Arc;

use datalib_etl_render::problem::{ProblemNode, Severity};
use datalib_schema::providers::Provider;
use datalib_schema::search_terms::SearchTermKind;
use datalib_unified_grid_and_search_index::dolt_repo::DoltRepo;
use datalib_unified_grid_and_search_index::query::parse_query;
use datalib_unified_grid_and_search_index::repo::IndexRepo;

use crate::dolt_backend_integration::unique_db_path;
use crate::places::{row, stamp, sync, thread_in};

/// A node with no row of its own, as a step's is.
const STEP: &str = "00000000-0000-8000-8000-0000000000aa";

fn problem(
    parent: &str,
    code: &str,
    severity: Severity,
    document: &str,
) -> datalib_schema::datalib_nodes::DatalibNode {
    ProblemNode {
        parent_uuid: parent.into(),
        step_id: "slack/ingest".into(),
        code: code.into(),
        severity,
        message: format!("{code} on {parent}"),
        upstream: None,
        first_seen: stamp(30),
        changed: stamp(31),
    }
    .row(Provider::Slack, "Slack", Some(document))
    .expect("a valid problem row")
}

/// `t1` in `bridge` holds message `m1`, with an error under `m1` and a
/// warning under `t1`. `t9`, in `ops`, carries a warning filed under
/// `STEP`: until a run's problems are written on their own, a row of a
/// document is the one way into the index.
async fn seeded() -> DoltRepo {
    let root = Arc::new(unique_db_path().parent().unwrap().to_path_buf());
    let mut t1 = thread_in("ws", "bridge", "t1", 1);
    t1.rows.push(row("m1", "t1", "t1", &stamp(10)));
    t1.rows
        .push(problem("m1", "fetch_failed", Severity::Error, "t1"));
    t1.rows
        .push(problem("t1", "render_partial", Severity::Warning, "t1"));
    let mut t9 = thread_in("ws", "ops", "t9", 2);
    t9.rows
        .push(problem(STEP, "restarted", Severity::Warning, "t9"));
    sync(&root, vec![], vec![t1, t9], vec![]).await;
    DoltRepo::open(root).await.expect("open the repo")
}

async fn counts(repo: &DoltRepo, query: &str) -> Vec<(String, u64)> {
    repo.term_counts_among(&parse_query(query), SearchTermKind::Severity)
        .await
        .unwrap_or_else(|e| panic!("count {query}: {e}"))
}

fn of(errors: u64, warnings: u64) -> Vec<(String, u64)> {
    [("error", errors), ("warning", warnings)]
        .into_iter()
        .filter(|(_, n)| *n > 0)
        .map(|(v, n)| (v.to_string(), n))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_nodes_problems_are_counted_by_severity() {
    let repo = seeded().await;
    assert_eq!(counts(&repo, "kind:Problem node:bridge").await, of(1, 1));
    assert_eq!(counts(&repo, "kind:Problem node:m1").await, of(1, 0));
    assert_eq!(counts(&repo, "kind:Problem source:slack").await, of(1, 2));
    assert_eq!(
        counts(&repo, &format!("kind:Problem node:{STEP}")).await,
        of(0, 1),
        "a node with no row keeps what is filed under it"
    );
    assert_eq!(
        counts(&repo, &format!("kind:Problem source:slack -node:{STEP}")).await,
        of(1, 1)
    );
    assert_eq!(
        counts(&repo, "kind:Problem severity:warning").await,
        of(0, 2)
    );
    assert_eq!(
        counts(&repo, "kind:Problem node:ops -node:t9").await,
        of(0, 0)
    );
}
