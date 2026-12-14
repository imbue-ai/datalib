//! A problem's row, as `datalib_etl_render::problem` builds it, rendered
//! and indexed: the search finds it by its kind and its severity, under
//! the node it is about.

use std::sync::Arc;

use datalib_etl_render::problem::{ProblemNode, Severity};
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::providers::Provider;
use datalib_unified_grid_and_search_index::dolt_repo::DoltRepo;
use datalib_unified_grid_and_search_index::query::parse_query;
use datalib_unified_grid_and_search_index::repo::IndexRepo;

use crate::dolt_backend_integration::unique_db_path;
use crate::places::{row, stamp, sync, thread_in};

fn problem(parent: &str, code: &str, severity: Severity) -> ProblemNode {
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
}

fn row_of(p: &ProblemNode, document: &str) -> DatalibNode {
    p.row(Provider::Slack, "Slack", Some(document))
        .expect("a valid problem row")
}

async fn found(repo: &DoltRepo, query: &str) -> Vec<String> {
    let mut uuids: Vec<String> = repo
        .search(&parse_query(query), 100)
        .await
        .unwrap_or_else(|e| panic!("search {query}: {e}"))
        .into_iter()
        .map(|r| r.uuid)
        .collect();
    uuids.sort();
    uuids
}

fn sorted(mut uuids: Vec<String>) -> Vec<String> {
    uuids.sort();
    uuids
}

/// Thread `t1` holds message `m1`, with an error under `m1` and a warning
/// under `t1`.
#[tokio::test(flavor = "multi_thread")]
async fn a_problem_is_found_by_its_kind_and_its_severity() {
    let root = Arc::new(unique_db_path().parent().unwrap().to_path_buf());
    let error = problem("m1", "fetch_failed", Severity::Error);
    let warning = problem("t1", "render_partial", Severity::Warning);
    let mut t1 = thread_in("ws", "bridge", "t1", 1);
    t1.rows.push(row("m1", "t1", "t1", &stamp(10)));
    t1.rows.push(row_of(&error, "t1"));
    t1.rows.push(row_of(&warning, "t1"));
    sync(&root, vec![], vec![t1], vec![]).await;
    let repo = DoltRepo::open(root).await.expect("open the repo");

    assert_eq!(
        found(&repo, "kind:Problem").await,
        sorted(vec![error.uuid(), warning.uuid()])
    );
    assert_eq!(
        found(&repo, "kind:Problem severity:error").await,
        [error.uuid()]
    );
    assert_eq!(found(&repo, "severity:warning").await, [warning.uuid()]);
}
