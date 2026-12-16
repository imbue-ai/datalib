//! `GET /api/manage/rows` assembles the Manage screen's tree: one row
//! per entry in the config file, with status read off the loop's
//! `steps` table.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use datalib_http::{router, AppState};
use std::collections::HashMap;
use std::path::Path;
use tower::ServiceExt;

use crate::support::{state, TEST_TOKEN};
use datalib_sql::{test_sql_id, Sql};

async fn get_rows(root: &Path) -> serde_json::Value {
    rows_of(state(root).await).await
}

async fn rows_of(state: AppState) -> serde_json::Value {
    rows_at(state, "/api/manage/rows").await
}

async fn rows_at(state: AppState, uri: &str) -> serde_json::Value {
    rows_by(state, "GET", uri).await
}

async fn rows_by(state: AppState, method: &str, uri: &str) -> serde_json::Value {
    let app = router(state);
    let resp = app
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("x-datalib-token", TEST_TOKEN)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn by_key(v: &serde_json::Value) -> HashMap<String, serde_json::Value> {
    v["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["key"].as_str().unwrap().to_string(), r.clone()))
        .collect()
}

const CONFIG: &str = r#"
[[groups]]
id = "slack"
name = "Work Slack"
type = "slack"

[[steps]]
id = "slack/ingest"
command = "datalib-step run ingest slack"

[[steps]]
id = "slack/render_markdown"
command = "datalib-step run render_markdown slack"
inputs = ["slack/ingest"]
reads = "pinned"

[[groups]]
id = "unified_grid_and_search_index"

[[steps]]
id = "unified_grid_and_search_index/unified_grid_and_search_index"
command = "datalib-step run unified_grid_and_search_index"
config_entries = true
inputs = ["slack/render_markdown"]
reads = "pinned"

[[applets]]
id = "unified_grid_and_search_index"
group = "unified_grid_and_search_index"
command = "datalib-applet unified_grid_and_search_index"
"#;

async fn write_root(root: &Path, config: &str, state_json: Option<&str>) {
    std::fs::create_dir_all(root.join("system")).unwrap();
    std::fs::write(root.join("config.toml"), config).unwrap();
    if let Some(j) = state_json {
        crate::record_json::write(root, j).await;
    }
}

/// What a chip naming a group's or a step's node resolves to: the name
/// the config gives it now (a step under its group's), its mark and its
/// status. A node of no group or step the config has, a retired
/// `datalib:group/` name and a handle are absent.
#[tokio::test]
async fn entities_answer_a_chip_for_a_group_and_a_step() {
    use datalib_uri::library::{group_name, step_name};
    let tmp = tempfile::tempdir().unwrap();
    write_root(tmp.path(), CONFIG, None).await;
    let app = router(state(tmp.path()).await);
    let (slack, ingest) = (group_name("slack"), step_name("slack/ingest"));
    let body = serde_json::json!({
        "entities": [
            slack,
            ingest,
            group_name("nowhere"),
            "datalib:group/slack",
            "mailto:riker@enterprise.org",
        ]
    });
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/entities")
                .header("x-datalib-token", TEST_TOKEN)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    let got: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let entities = got["entities"].as_object().unwrap();
    let mut answered: Vec<&String> = entities.keys().collect();
    answered.sort();
    let mut want = vec![&slack, &ingest];
    want.sort();
    assert_eq!(answered, want);
    let group = &entities[&slack];
    assert_eq!(group["label"], "Work Slack");
    assert_eq!(group["icon"], "slack");
    assert_eq!(group["status"]["key"], "never_run");
    let step = &entities[&ingest];
    assert_eq!(step["label"], "Work Slack · Ingest");
    assert_eq!(step["icon"], "step:ingest");
    // Each carries its row of the Sources table, whose actions are the
    // chip's menu.
    assert_eq!(group["row"]["id"], "slack");
    assert_eq!(group["row"]["kind"], "group");
    assert_eq!(step["row"]["id"], "slack/ingest");
    let actions: Vec<&str> = step["row"]["actions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["id"].as_str().unwrap())
        .collect();
    assert!(actions.contains(&"sync"), "{actions:?}");
}

/// A group or a step asked for by its config id, as a typed `source:`
/// term names it, comes back by that id with its node's name; an id the
/// config lacks is absent.
#[tokio::test]
async fn entities_answer_a_group_and_a_step_by_id_with_their_nodes() {
    use datalib_uri::library::{group_name, step_name};
    let tmp = tempfile::tempdir().unwrap();
    write_root(tmp.path(), CONFIG, None).await;
    let app = router(state(tmp.path()).await);
    let body = serde_json::json!({
        "groups": ["slack", "nowhere"],
        "steps": ["slack/ingest"],
    });
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/entities")
                .header("x-datalib-token", TEST_TOKEN)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    let got: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let groups = got["groups"].as_object().unwrap();
    assert_eq!(groups.keys().collect::<Vec<_>>(), ["slack"]);
    assert_eq!(groups["slack"]["row"]["node"], group_name("slack"));
    assert_eq!(groups["slack"]["label"], "Work Slack");
    assert_eq!(
        got["steps"]["slack/ingest"]["row"]["node"],
        step_name("slack/ingest")
    );
    assert_eq!(got["entities"], serde_json::json!({}));
}

/// The tree: a row per group, its steps and applets under it by
/// `path`, in config order — and the names each row shows.
#[tokio::test]
async fn a_fresh_root_is_a_tree_of_never_run_rows() {
    let tmp = tempfile::tempdir().unwrap();
    write_root(tmp.path(), CONFIG, None).await;

    let got = get_rows(tmp.path()).await;
    assert_eq!(got["ok"], true, "{got}");
    assert_eq!(got["run"], serde_json::Value::Null);
    assert_eq!(got["tree"], true);
    let types: Vec<&str> = got["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        types,
        [
            "identity",
            "actions",
            "status",
            "timeseries",
            "timeseries",
            "timestamp",
            "timestamp",
            "timeseries"
        ]
    );
    // The problem counts ride in the Name cell rather than a column.
    assert_eq!(got["columns"][0]["badges"], "problems", "{got}");
    let rows = by_key(&got);
    assert_eq!(rows.len(), 8, "{got}");
    // Nothing has counted its problems, so no row draws a count.
    // Nothing has counted its items either, so no row claims a zero
    // there — an empty store and a store nobody has looked in read the
    // same to a person, and only one of them is true.
    for (key, row) in &rows {
        assert_eq!(row["problems"], serde_json::json!([]), "{key}: {row}");
        let items = &row["items"]["value"];
        assert_eq!(items, &serde_json::Value::Null, "{key}: {row}");
    }

    // `system/` is a group the config never named, with the run log
    // under it: both take disk, the log is browsable, nothing syncs.
    let system = &rows["system"];
    assert_eq!(system["kind"], "system");
    assert_eq!(system["path"], serde_json::json!(["system"]));
    assert_eq!(system["name"]["label"], "System");
    assert_eq!(system["name"]["icon"], "system");
    assert_eq!(system["type"], serde_json::Value::Null);
    assert_eq!(system["status"]["key"], "");
    let actions = system["actions"].as_array().unwrap();
    assert_eq!(actions[0]["id"], "browse");
    assert_eq!(actions[0]["enabled"], false);
    assert_eq!(actions[1]["id"], "sync");
    assert_eq!(actions[1]["enabled"], false);
    let logs = &rows["system/runs"];
    assert_eq!(logs["kind"], "system");
    assert_eq!(logs["path"], serde_json::json!(["system", "system/runs"]));
    assert_eq!(logs["name"]["label"], "Logs");
    assert_eq!(logs["actions"][0]["id"], "browse");
    assert_eq!(logs["actions"][0]["enabled"], true);
    assert_eq!(logs["actions"][1]["enabled"], false);
    assert_eq!(logs["seeds"], serde_json::json!([]));
    let keys: Vec<&str> = got["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["key"].as_str().unwrap())
        .collect();
    assert_eq!(
        &keys[keys.len() - 2..],
        ["system", "system/runs"],
        "the system rows come after everything the config declares"
    );

    let slack = &rows["group:slack"];
    assert_eq!(slack["kind"], "group");
    assert_eq!(slack["name"]["label"], "Work Slack");
    assert_eq!(slack["name"]["id"], "slack");
    assert_eq!(slack["type"]["id"], "slack");
    assert_eq!(slack["type"]["label"], "Slack");
    assert_eq!(slack["type"]["icon"], "slack");
    // The Name cell leads with the type's mark; its label is the hover.
    assert_eq!(slack["name"]["icon"], "slack");
    assert_eq!(slack["name"]["detail"], "Slack");
    assert_eq!(slack["path"], serde_json::json!(["group:slack"]));
    assert_eq!(slack["status"]["key"], "never_run");
    assert_eq!(slack["status"]["from"], serde_json::Value::Null);
    assert_eq!(slack["seeds"], serde_json::json!(["slack/ingest"]));
    // Browse first, then Sync: a source with a render step has rows.
    assert_eq!(slack["actions"][0]["id"], "browse");
    assert_eq!(slack["actions"][0]["label"], "Browse this data");
    assert_eq!(slack["actions"][0]["enabled"], true);
    assert_eq!(slack["actions"][1]["id"], "sync");
    assert_eq!(slack["actions"][1]["enabled"], true);
    // Then the dashboard, on a group and on each step filed under one.
    assert_eq!(slack["actions"][2]["id"], "dashboard");
    assert_eq!(slack["actions"][2]["enabled"], true);
    assert_eq!(slack["disk"]["value"], serde_json::Value::Null);
    assert_eq!(slack["disk"]["unit"], "bytes");

    let ingest = &rows["slack/ingest"];
    assert_eq!(
        ingest["path"],
        serde_json::json!(["group:slack", "slack/ingest"])
    );
    assert_eq!(ingest["phase"], "ingest");
    assert_eq!(ingest["type"]["label"], "Slack");
    assert_eq!(ingest["name"]["label"], "Ingest");
    assert_eq!(ingest["name"]["icon"], "step:ingest");
    assert_eq!(ingest["seeds"], serde_json::json!(["slack/ingest"]));

    let render = &rows["slack/render_markdown"];
    assert_eq!(render["name"]["label"], "Render markdown");
    // A step's Browse is its group's: the same button, just as enabled.
    assert_eq!(render["actions"][0], slack["actions"][0]);
    assert_eq!(ingest["actions"][0], slack["actions"][0]);
    assert_eq!(ingest["actions"][2]["id"], "dashboard");
    // An applet has no sync to show.
    let has_dashboard = |row: &serde_json::Value| {
        row["actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == "dashboard")
    };
    assert!(
        !has_dashboard(&rows["unified_grid_and_search_index"]),
        "the applet"
    );
    // A render that has never run is out of date: Sync reruns it alone,
    // and says which source to sync for fresh data.
    assert_eq!(
        render["seeds"],
        serde_json::json!(["slack/render_markdown"])
    );
    assert_eq!(render["actions"][1]["enabled"], true, "{render}");
    assert!(render["actions"][1]["hint"]
        .as_str()
        .unwrap()
        .contains("sync slack/ingest"));

    // The applet shares its group's id; the group's key keeps them apart.
    let applet = &rows["unified_grid_and_search_index"];
    assert_eq!(applet["kind"], "applet");
    assert_eq!(
        applet["path"],
        serde_json::json!([
            "group:unified_grid_and_search_index",
            "unified_grid_and_search_index"
        ])
    );
    // Its health is the supervisor's word, not the runner's: up, or —
    // here, with no `datalib-applet` on the PATH — failed to start.
    // Either way it has no history, so no timestamp.
    let label = applet["status"]["label"].as_str().unwrap();
    assert!(label == "Up" || label == "Failed to start", "{applet}");
    assert_eq!(applet["status"]["at"], serde_json::Value::Null);
    assert_eq!(applet["last_synced"], serde_json::Value::Null);
    assert_eq!(applet["name"]["label"], "Grid and Search Index (Applet)");
    assert_eq!(applet["name"]["icon"], "applet");
    assert_eq!(applet["type"]["label"], "unified_grid_and_search_index");
    // The group reads a failed applet as its own failure, else its
    // last step, which has never run.
    let index = &rows["group:unified_grid_and_search_index"];
    if label == "Up" {
        assert_eq!(index["status"]["key"], "never_run");
        assert_eq!(
            index["status_from"],
            "unified_grid_and_search_index/unified_grid_and_search_index"
        );
    } else {
        assert_eq!(index["status"]["key"], "failed");
        assert_eq!(index["status_from"], "unified_grid_and_search_index");
    }
    // The index group browses as the projection over every source.
    assert_eq!(index["actions"][0]["label"], "Browse every source");
    assert_eq!(index["actions"][0]["enabled"], true);
    // With no source step, the index group syncs its own steps, which
    // have never run.
    assert_eq!(index["actions"][1]["enabled"], true, "{index}");
    assert!(index["actions"][1]["hint"]
        .as_str()
        .unwrap()
        .contains("out-of-date steps"));
    assert!(applet["actions"][0]["disabled_reason"]
        .as_str()
        .unwrap()
        .contains("no rows of its own"));
    // The index group mirrors nothing, so it has no type; its mark is
    // the search it serves.
    assert_eq!(index["type"], serde_json::Value::Null);
    assert_eq!(index["name"]["icon"], "search");
}

/// A finished sync: the step rows read the loop's `steps` table, and the
/// group reads its last step — the failed render — with the child named in
/// the detail, and "last synced" from its ingest step.
#[tokio::test]
async fn a_finished_run_reaches_the_rows() {
    let tmp = tempfile::tempdir().unwrap();
    write_root(
        tmp.path(),
        CONFIG,
        Some(
            r#"{
              "steps": {
                "slack/ingest": {
                  "succeeded": true,
                  "last_run": {
                    "invocation_id": "i1",
                    "requests": ["r1"],
                    "started_at": "2026-08-31T10:00:00+01:00",
                    "finished_at": "2026-08-31T10:00:09+01:00",
                    "status": "succeeded",
                    "attempts": 1
                  },
                  "last_success_at": "2026-08-31T10:00:09+01:00"
                },
                "slack/render_markdown": {
                  "succeeded": false,
                  "last_success_at": "2026-08-24T10:00:11+01:00",
                  "last_run": {
                    "invocation_id": "i2",
                    "requests": ["r1"],
                    "started_at": "2026-08-31T10:00:09+01:00",
                    "finished_at": "2026-08-31T10:00:11+01:00",
                    "status": "failed",
                    "attempts": 2,
                    "error": "bad json at line 3"
                  }
                }
              },
              "requests": [{"id": "r1", "roots": ["slack/ingest"], "closed": true}]
            }"#,
        ),
    )
    .await;

    let got = get_rows(tmp.path()).await;
    assert_eq!(got["run"]["run_id"], "r1");
    let rows = by_key(&got);

    let ingest = &rows["slack/ingest"];
    assert_eq!(ingest["status"]["key"], "succeeded");
    assert_eq!(ingest["last_synced"], "2026-08-31T10:00:09+01:00");
    assert_eq!(ingest["last_success"], "2026-08-31T10:00:09+01:00");
    assert_eq!(ingest["last_run_id"], "r1");
    assert_eq!(ingest["live_run_id"], serde_json::Value::Null);

    // The error itself is a log line, not the hover: the hover says
    // where to read it.
    let render = &rows["slack/render_markdown"];
    assert_eq!(render["status"]["key"], "failed");
    assert_eq!(render["last_synced"], "2026-08-31T10:00:11+01:00");
    assert_eq!(render["last_success"], "2026-08-24T10:00:11+01:00");
    assert_eq!(
        render["status"]["detail"],
        "double-click to open the log at the error"
    );

    let slack = &rows["group:slack"];
    assert_eq!(slack["status"]["key"], "failed");
    assert_eq!(slack["status_from"], "slack/render_markdown");
    assert_eq!(
        slack["status"]["detail"],
        "slack/render_markdown: double-click to open the log at the error"
    );
    assert_eq!(slack["last_synced"], "2026-08-31T10:00:09+01:00");
    // The status is the render's; the last success is still the
    // ingest step's, not the failed render's older one.
    assert_eq!(slack["last_success"], "2026-08-31T10:00:09+01:00");
    assert_eq!(
        slack["status"]["last_success_at"],
        "2026-08-31T10:00:09+01:00"
    );
}

/// A running group said only "Running": which of its steps, and how far
/// the sync had got through the group, were left to the tooltip.
#[tokio::test]
async fn a_running_group_names_its_step_and_counts_what_is_complete() {
    let tmp = tempfile::tempdir().unwrap();
    write_root(
        tmp.path(),
        CONFIG,
        Some(
            r#"{
              "requests": [{"id": "q1", "roots": ["slack/ingest"]}],
              "steps": {
                "slack/ingest": {"succeeded": true, "last_run": {
                  "invocation_id": "i1", "requests": ["q1"],
                  "started_at": "2026-08-31T11:00:00+01:00",
                  "finished_at": "2026-08-31T11:00:05+01:00",
                  "status": "succeeded"
                }},
                "slack/render_markdown": {"state": "running", "requests": ["q1"], "last_run": {
                  "invocation_id": "i2", "requests": ["q1"],
                  "started_at": "2026-08-31T11:00:06+01:00"
                }}
              }
            }"#,
        ),
    )
    .await;

    let rows = by_key(&get_rows(tmp.path()).await);
    let slack = &rows["group:slack"];
    assert_eq!(slack["status"]["key"], "running");
    assert_eq!(slack["status_from"], "slack/render_markdown");
    assert_eq!(
        slack["status"]["label"],
        "Running: Render markdown \u{b7} 1/2 complete"
    );
    // The step's own row keeps its plain word.
    assert_eq!(rows["slack/render_markdown"]["status"]["label"], "Running");
}

/// Rows written into the root's grid index as `unified_grid_and_search_index` would copy
/// them in.
async fn index_problems(root: &Path, rows: &[&datalib_problems::ProblemRow]) {
    use datalib_problems::ProblemRow;
    use datalib_table::BulkUpsertable;

    let index =
        datalib_etl_render::grid_index::open_index(&datalib_core::layout::grid_index_db(root))
            .await
            .unwrap();
    let columns: Vec<&str> = std::iter::once(ProblemRow::ID_COLUMN)
        .chain(ProblemRow::TYPED_COLUMNS.iter().copied())
        .collect();
    let sql = Sql::dynamic(
        test_sql_id!(),
        format!(
            "INSERT INTO problems ({}) VALUES ({})",
            columns.join(", "),
            vec!["?"; columns.len()].join(", ")
        ),
    );
    for row in rows {
        row.bind_into(sql.query()).execute(&index).await.unwrap();
    }
    datalib_etl_render::grid_index::seal(&datalib_etl_render::grid_index::WriteLock::for_index(
        index.clone(),
    ))
    .await
    .unwrap();
    index.close().await;
}

fn chips_of(rows: &HashMap<String, serde_json::Value>, key: &str) -> Vec<(String, String)> {
    rows[key]["problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["kind"].as_str().unwrap().to_string(),
                c["text"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn chip(kind: &str, text: &str) -> (String, String) {
    (kind.to_string(), text.to_string())
}

/// The red and yellow numbers after a row's name are the grid index's
/// error and warning rows the step found, less the muted ones, and never
/// what the step reported of itself: a count that is not rows opened an
/// empty list. Each row carries the problems grid's query for exactly
/// those rows. A group sums its steps; the index's own rows are the
/// grid index step's; a mute whose problem is gone counts nothing; and
/// before there is an index nothing is drawn.
#[tokio::test]
async fn problem_counts_are_the_index_rows_less_the_muted_ones() {
    use datalib_problems::{Outcome, Problem, ProblemRow, Reason, Scope, Severity, Stage};

    let tmp = tempfile::tempdir().unwrap();
    write_root(tmp.path(), CONFIG, None).await;
    {
        let w =
            datalib_runs::LoopWriter::start(tmp.path(), None, datalib_runs::Retention::default())
                .unwrap();
        let metric = |step: &str, labels: &str, value: i64| datalib_runs::InvocationMetricRow {
            invocation_id: "i1".into(),
            step: step.into(),
            name: datalib_problems::METRIC.into(),
            labels: labels.into(),
            value,
            updated_at_utc: "2026-08-31T09:00:00+00:00".into(),
            tz_offset: None,
        };
        w.metric(metric("slack/render_markdown", "severity=error", 5));
        w.metric(metric("slack/render_markdown", "severity=warning", 5));
        w.metric(metric("slack/ingest", "severity=warning", 5));
    }
    let rows = by_key(&get_rows(tmp.path()).await);
    for key in ["slack/render_markdown", "slack/ingest", "group:slack"] {
        assert_eq!(chips_of(&rows, key), vec![], "{key}: no index, no count");
        assert!(rows[key]["problems_query"].is_null(), "{key}");
    }

    let problem = |stage, key: &str, severity| {
        ProblemRow::new(
            "slack",
            stage,
            Scope::Entity(key),
            None,
            Outcome::Dropped,
            Problem::record(Reason::Undeserializable, key).severity(severity),
            None,
        )
    };
    let render_error = problem(Stage::Parse, "messages:1", Severity::Error);
    let fetch_warning = problem(Stage::Fetch, "messages:2", Severity::Warning);
    let other_fetch_warning = problem(Stage::Fetch, "messages:3", Severity::Warning);
    let render_info = problem(Stage::Render, "messages:4", Severity::Info);
    let unreadable = problem(
        Stage::Render,
        datalib_problems::INDEX_OWN_SCOPE_KEY,
        Severity::Warning,
    );
    index_problems(
        tmp.path(),
        &[
            &render_error,
            &fetch_warning,
            &other_fetch_warning,
            &render_info,
            &unreadable,
        ],
    )
    .await;
    let store = datalib_problem_mutes::store_path(tmp.path());
    std::fs::create_dir_all(store.parent().unwrap()).unwrap();
    let mutes = datalib_etl::doltlite_raw::open_curated(
        &store,
        datalib_problem_mutes::DDL,
        datalib_store_meta::StoreKind::ProblemMutes,
        datalib_problem_mutes::LADDER,
    )
    .await
    .unwrap();
    datalib_problem_mutes::mute(
        &mutes,
        &[
            render_error.problem_uuid.clone(),
            fetch_warning.problem_uuid.clone(),
            "a-problem-fixed-since".to_string(),
        ],
        datalib_decided_how::DecidedHow::Manual,
        None,
        &datalib_time::split_stamp("2026-08-31T10:00:00+01:00"),
    )
    .await
    .unwrap();
    datalib_etl::doltlite_raw::commit_run(&mutes, "mute three")
        .await
        .unwrap();

    let rows = by_key(&get_rows(tmp.path()).await);
    assert_eq!(
        chips_of(&rows, "slack/render_markdown"),
        vec![],
        "its one error is muted, its info row is in no count, and its report is not read"
    );
    assert!(rows["slack/render_markdown"]["problems_query"].is_null());
    assert_eq!(
        chips_of(&rows, "slack/ingest"),
        vec![chip("warning", "1")],
        "one of its two warnings is muted; the fixed one takes nothing off"
    );
    let title = rows["slack/ingest"]["problems"][0]["title"]
        .as_str()
        .unwrap();
    assert!(title.contains("and 1 more you muted"), "{title}");
    assert_eq!(
        rows["slack/ingest"]["problems_query"],
        "source:slack stage:fetch -doc:render_store -severity:info muted:no"
    );
    assert_eq!(chips_of(&rows, "group:slack"), vec![chip("warning", "1")]);
    assert_eq!(
        rows["group:slack"]["problems_query"],
        "source:slack -stage:time_series -stage:occurrences -doc:render_store \
         -severity:info muted:no"
    );
    assert_eq!(
        chips_of(
            &rows,
            "unified_grid_and_search_index/unified_grid_and_search_index"
        ),
        vec![chip("warning", "1")],
        "the index's own row is its step's, whichever source it names"
    );
    assert_eq!(
        rows["group:unified_grid_and_search_index"]["problems_query"],
        "scope:entity doc:render_store -severity:info muted:no"
    );

    datalib_problem_mutes::unmute(&mutes, std::slice::from_ref(&render_error.problem_uuid))
        .await
        .unwrap();
    datalib_etl::doltlite_raw::commit_run(&mutes, "unmute one")
        .await
        .unwrap();
    let rows = by_key(&get_rows(tmp.path()).await);
    assert_eq!(
        chips_of(&rows, "slack/render_markdown"),
        vec![chip("error", "1")],
        "unmuted, it counts again"
    );
    assert_eq!(
        rows["slack/render_markdown"]["problems_query"],
        "source:slack -stage:fetch -stage:time_series -stage:occurrences -doc:render_store \
         -severity:info muted:no"
    );
    assert_eq!(
        chips_of(&rows, "group:slack"),
        vec![chip("error", "1"), chip("warning", "1")],
        "a group is its steps' rows together, each kind summed"
    );
    assert_eq!(
        rows["group:slack"]["problems_query"],
        "source:slack -stage:time_series -stage:occurrences -doc:render_store \
         -severity:info muted:no"
    );
    mutes.close().await;
}

/// A streaming process that failed and was started again is not a problem
/// row, so it is grey and apart from the yellow number, where a
/// double-click could list nothing for it.
#[tokio::test]
async fn a_failed_pass_is_grey_and_not_a_warning() {
    let tmp = tempfile::tempdir().unwrap();
    write_root(tmp.path(), CONFIG, None).await;
    {
        let w =
            datalib_runs::LoopWriter::start(tmp.path(), None, datalib_runs::Retention::default())
                .unwrap();
        w.metric(datalib_runs::InvocationMetricRow {
            invocation_id: "i1".into(),
            step: "slack/ingest".into(),
            name: datalib_metrics::FAILED_PROCESSES.into(),
            labels: String::new(),
            value: 2,
            updated_at_utc: "2026-08-31T09:00:00+00:00".into(),
            tz_offset: None,
        });
    }
    index_problems(tmp.path(), &[]).await;
    let rows = by_key(&get_rows(tmp.path()).await);
    assert_eq!(chips_of(&rows, "slack/ingest"), vec![chip("metric", "2")]);
    assert!(rows["slack/ingest"]["problems_query"].is_null());
    assert_eq!(chips_of(&rows, "group:slack"), vec![chip("metric", "2")]);
}

/// A stopped sync's queue is emptied as it ends, and nothing on the row
/// said what it had not got to. The `owed` its run left reaches the row
/// of a step at rest, with the run it is from, and the group shows it by
/// the step's name; a step that owes nothing shows nothing.
#[tokio::test]
async fn what_a_step_owes_reaches_its_row_and_its_group() {
    let tmp = tempfile::tempdir().unwrap();
    write_root(tmp.path(), CONFIG, None).await;
    {
        let w =
            datalib_runs::LoopWriter::start(tmp.path(), None, datalib_runs::Retention::default())
                .unwrap();
        let owed = |step: &str, value: i64| datalib_runs::InvocationMetricRow {
            invocation_id: "i1".into(),
            step: step.into(),
            name: datalib_metrics::OWED.into(),
            labels: String::new(),
            value,
            updated_at_utc: "2026-08-31T09:00:00+00:00".into(),
            tz_offset: None,
        };
        w.metric(owed("slack/ingest", 1412));
        w.metric(owed("slack/render_markdown", 0));
    }

    let rows = by_key(&get_rows(tmp.path()).await);
    let ingest = &rows["slack/ingest"]["owed"];
    assert_eq!(ingest["value"], 1412, "{ingest}");
    assert_eq!(ingest["unit"], "count");
    assert!(
        ingest["detail"].as_str().unwrap().starts_with(
            "1,412 the step saw waiting and did not get to before invocation i1 ended"
        ),
        "{ingest}"
    );
    assert_eq!(
        rows["slack/render_markdown"]["owed"]["value"],
        serde_json::Value::Null,
        "owes nothing: nothing drawn"
    );
    let group = &rows["group:slack"]["owed"];
    assert_eq!(group["value"], 1412, "{group}");
    assert!(
        group["detail"]
            .as_str()
            .unwrap()
            .starts_with("Ingest: 1,412 the step"),
        "{group}"
    );
    assert_eq!(
        rows["group:unified_grid_and_search_index"]["owed"]["value"],
        serde_json::Value::Null
    );
}

/// The dashboard reads one run — a request — for a group: each step one
/// of its invocations served it, with every series it reported and its
/// warning and error lines counted up, and a step that did not, marked
/// absent — in config order.
#[tokio::test]
async fn a_groups_dashboard_charts_the_run_its_steps_took_part_in() {
    let tmp = tempfile::tempdir().unwrap();
    write_root(
        tmp.path(),
        CONFIG,
        Some(r#"{"requests": [{"id": "r1", "roots": ["slack/ingest"], "closed": true}]}"#),
    )
    .await;
    {
        let w =
            datalib_runs::LoopWriter::start(tmp.path(), None, datalib_runs::Retention::default())
                .unwrap();
        w.invocation(datalib_runs::InvocationRow {
            invocation_id: "i1".into(),
            step: "slack/ingest".into(),
            state: "succeeded".into(),
            attempt: 1,
            started_at_utc: "2026-08-31T09:00:01.000000+00:00".into(),
            finished_at_utc: Some("2026-08-31T09:00:09.000000+00:00".into()),
            updated_at_utc: "2026-08-31T09:00:09.000000+00:00".into(),
            ..Default::default()
        });
        w.served("i1", &["r1".to_string()]);
        w.metric(datalib_runs::InvocationMetricRow {
            invocation_id: "i1".into(),
            step: "slack/ingest".into(),
            name: "api_requests_total".into(),
            labels: String::new(),
            value: 7,
            updated_at_utc: "2026-08-31T09:00:05.000000+00:00".into(),
            tz_offset: None,
        });
        for (level, ts) in [("warn", "02"), ("error", "03"), ("warn", "04")] {
            w.log(datalib_runs::LogRow {
                invocation_id: Some("i1".into()),
                step: Some("slack/ingest".into()),
                level: level.into(),
                ts_utc: format!("2026-08-31T09:00:{ts}.000000+00:00"),
                msg: "made up".into(),
                ..Default::default()
            });
        }
    }

    let got = rows_of_at(tmp.path(), "/api/manage/groups/slack/dashboard").await;
    assert_eq!(got["run"]["run_id"], "r1", "{got}");
    assert_eq!(got["runs"].as_array().unwrap().len(), 1);
    let steps = got["steps"].as_array().unwrap();
    let ids: Vec<&str> = steps.iter().map(|s| s["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["slack/ingest", "slack/render_markdown"]);
    let ingest = &steps[0];
    assert_eq!(ingest["in_run"], true);
    assert_eq!(ingest["state"], "succeeded");
    assert_eq!(ingest["series"][0]["name"], "api_requests_total");
    assert_eq!(ingest["series"][0]["points"][0]["value"], 7);
    let last = |k: &str| ingest[k].as_array().unwrap().last().unwrap()["value"].clone();
    assert_eq!(last("warnings"), 2);
    assert_eq!(last("errors"), 1);
    assert_eq!(steps[1]["in_run"], false);

    // A group none of whose steps ever ran has no run to show.
    let idx = rows_of_at(
        tmp.path(),
        "/api/manage/groups/unified_grid_and_search_index/dashboard",
    )
    .await;
    assert_eq!(idx["run"], serde_json::Value::Null);
}

/// `GET /metrics` serves the run store's series in Prometheus's text
/// format, typed by name, labelled by step and group, and only for
/// steps the config still declares — and like every route, only with
/// the token.
#[tokio::test]
async fn metrics_are_served_in_prometheus_text_format() {
    let tmp = tempfile::tempdir().unwrap();
    write_root(tmp.path(), CONFIG, None).await;
    {
        let w =
            datalib_runs::LoopWriter::start(tmp.path(), None, datalib_runs::Retention::default())
                .unwrap();
        for (step, name, labels, value) in [
            ("slack/ingest", "api_requests_total", "", 7),
            ("slack/ingest", "rows_upserted_total", "table=messages", 12),
            ("slack/render_markdown", "items", "", 26),
            ("removed/step", "items", "", 1),
        ] {
            w.metric(datalib_runs::InvocationMetricRow {
                invocation_id: "i1".into(),
                step: step.into(),
                name: name.into(),
                labels: labels.into(),
                value,
                updated_at_utc: "2026-08-31T09:00:05.000000+00:00".into(),
                tz_offset: None,
            });
        }
    }

    let app = router(state(tmp.path()).await);
    let get = |auth: bool| {
        let mut req = Request::builder().uri("/metrics");
        if auth {
            req = req.header("authorization", format!("Bearer {TEST_TOKEN}"));
        }
        req.body(Body::empty()).unwrap()
    };
    let refused = app.clone().oneshot(get(false)).await.unwrap();
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);

    let resp = app.oneshot(get(true)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(resp.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/plain; version=0.0.4"));
    let body = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    let text = String::from_utf8(body.to_vec()).unwrap();
    for line in [
        "# TYPE datalib_step_api_requests_total counter",
        "datalib_step_api_requests_total{step=\"slack/ingest\",group=\"slack\"} 7",
        "datalib_step_rows_upserted_total{step=\"slack/ingest\",group=\"slack\",table=\"messages\"} 12",
        "# TYPE datalib_step_items gauge",
        "datalib_step_items{step=\"slack/render_markdown\",group=\"slack\"} 26",
    ] {
        assert!(text.lines().any(|l| l == line), "no line {line:?} in:\n{text}");
    }
    assert!(!text.contains("removed/step"), "{text}");
}

async fn rows_of_at(root: &Path, uri: &str) -> serde_json::Value {
    rows_at(state(root).await, uri).await
}

/// An entry the loader drops still has a row — it is still in the
/// file — and its status says so, outranking whatever the loop's store
/// says of it. The group it is under is not dropped with it.
/// A source that renders nothing has no rows at all, so its Browse is
/// disabled and says so, rather than opening an empty grid onto a
/// source that looks broken.
#[tokio::test]
async fn a_download_only_source_cannot_be_browsed() {
    let tmp = tempfile::tempdir().unwrap();
    let config = format!(
        "{CONFIG}
[[groups]]
id = \"photos\"
type = \"media\"

[[steps]]
id = \"photos/ingest\"
command = \"datalib-step run ingest media\"
"
    );
    write_root(tmp.path(), &config, None).await;

    let got = get_rows(tmp.path()).await;
    assert_eq!(got["ok"], true, "{got}");
    let rows = by_key(&got);
    let photos = &rows["group:photos"];
    assert_eq!(photos["actions"][0]["id"], "browse");
    assert_eq!(photos["actions"][0]["enabled"], false);
    assert!(photos["actions"][0]["disabled_reason"]
        .as_str()
        .unwrap()
        .contains("no render step"));
    // Its step says the same, not something of its own.
    assert_eq!(rows["photos/ingest"]["actions"][0], photos["actions"][0]);
}

/// A download step's row names its raw store once the file exists —
/// what Browse opens in the desktop app — and no other row names one.
#[tokio::test]
async fn a_download_step_names_its_raw_store_once_it_exists() {
    let tmp = tempfile::tempdir().unwrap();
    write_root(tmp.path(), CONFIG, None).await;
    let ingest = tmp.path().join("slack/ingest");
    std::fs::create_dir_all(&ingest).unwrap();
    std::fs::create_dir_all(tmp.path().join("slack/render_markdown")).unwrap();
    std::fs::write(
        tmp.path()
            .join("slack/render_markdown/indexed_markdown.doltlite_db"),
        b"CTLD",
    )
    .unwrap();
    let uri = "/api/manage/rows/refresh";

    let before = by_key(&rows_by(state(tmp.path()).await, "POST", uri).await);
    assert_eq!(
        before["slack/ingest"]["raw_store_path"],
        serde_json::Value::Null
    );

    std::fs::write(ingest.join("entities.doltlite_db"), b"CTLD").unwrap();
    let rows = by_key(&rows_by(state(tmp.path()).await, "POST", uri).await);
    let named: Vec<(&String, &serde_json::Value)> = rows
        .iter()
        .filter(|(_, r)| !r["raw_store_path"].is_null())
        .collect();
    assert_eq!(named.len(), 1, "{named:?}");
    assert_eq!(named[0].0, "slack/ingest");
    assert_eq!(
        Path::new(named[0].1["raw_store_path"].as_str().unwrap()),
        ingest.join("entities.doltlite_db")
    );
}

#[tokio::test]
async fn a_dropped_entry_keeps_its_row_and_says_why() {
    let tmp = tempfile::tempdir().unwrap();
    let config = CONFIG.replace(
        "command = \"datalib-step run render_markdown slack\"\n",
        "command = \"datalib-step run render_markdown slack\"\ntitle = \"not a key\"\n",
    );
    write_root(tmp.path(), &config, None).await;

    let got = get_rows(tmp.path()).await;
    assert_eq!(got["ok"], true, "{got}");
    let rows = by_key(&got);
    let render = &rows["slack/render_markdown"];
    assert_eq!(render["status"]["key"], "config_rejected");
    assert_eq!(render["status"]["label"], "Not loaded");
    assert!(
        render["dropped"]["message"]
            .as_str()
            .unwrap()
            .contains("title"),
        "{render}"
    );
    assert!(render["actions"][1]["disabled_reason"]
        .as_str()
        .unwrap()
        .starts_with("Not in the pipeline"));
    // The fan-in that read it is blocked by it, and says so.
    let index = &rows["unified_grid_and_search_index/unified_grid_and_search_index"];
    assert_eq!(index["status"]["key"], "config_blocked");
    // The group itself still loads and still runs from its ingest step.
    let slack = &rows["group:slack"];
    assert_eq!(slack["dropped"], serde_json::Value::Null);
    assert_eq!(slack["seeds"], serde_json::json!(["slack/ingest"]));
}

/// A config warning drops nothing, so no entry's row showed it, and it
/// reached only `datalib-pipeline check`. The System row carries the count,
/// and every warning's words on hover, with nothing on any other row.
/// An applet filed under no group sits under the Applets heading, after
/// every group and before System — not at the top level, where it read
/// as part of whichever group came last. One filed under a group stays
/// there. (A root with no such applet has no heading: the fresh-root
/// test counts its rows.)
#[tokio::test]
async fn an_applet_outside_any_group_is_filed_under_applets() {
    let tmp = tempfile::tempdir().unwrap();
    let config =
        format!("{CONFIG}\n[[applets]]\nid = \"photos\"\ncommand = \"datalib-applet photos\"\n");
    write_root(tmp.path(), &config, None).await;
    let got = get_rows(tmp.path()).await;
    let rows = by_key(&got);

    let applets = &rows["section:applets"];
    assert_eq!(applets["kind"], "section", "{got}");
    assert_eq!(applets["path"], serde_json::json!(["section:applets"]));
    assert_eq!(applets["name"]["label"], "Applets");
    assert_eq!(applets["actions"], serde_json::json!([]));
    assert_eq!(
        rows["photos"]["path"],
        serde_json::json!(["section:applets", "photos"])
    );
    assert_eq!(rows["photos"]["group"], serde_json::Value::Null);
    assert_eq!(
        rows["unified_grid_and_search_index"]["path"],
        serde_json::json!([
            "group:unified_grid_and_search_index",
            "unified_grid_and_search_index"
        ])
    );
    let keys: Vec<&str> = got["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["key"].as_str().unwrap())
        .collect();
    assert_eq!(
        &keys[keys.len() - 4..],
        ["section:applets", "photos", "system", "system/runs"],
        "{got}"
    );
}

#[tokio::test]
async fn config_warnings_reach_the_system_row() {
    let tmp = tempfile::tempdir().unwrap();
    let config = CONFIG.to_string()
        + "\n[[programs]]\ncommand = \"datalib-step\"\nverbs = [\"reset\", \"prepair\"]\n"
        + "\n[[groups]]\nid = \"lonely\"\n";
    write_root(tmp.path(), &config, None).await;

    let got = get_rows(tmp.path()).await;
    assert_eq!(got["ok"], true, "{got}");
    let rows = by_key(&got);
    let chips = rows["system"]["problems"].as_array().unwrap();
    assert_eq!(chips.len(), 1, "{}", rows["system"]);
    assert_eq!(chips[0]["kind"], "warning");
    assert_eq!(chips[0]["text"], "2");
    let title = chips[0]["title"].as_str().unwrap();
    assert!(title.contains("\"prepair\" is not a verb"), "{title}");
    assert!(title.contains("\"lonely\" has no steps"), "{title}");
    // A warning is not a dropped entry: the step still loads, and its
    // own row carries no count it did not earn.
    let ingest = &rows["slack/ingest"];
    assert_eq!(ingest["dropped"], serde_json::Value::Null, "{ingest}");
    assert_eq!(ingest["problems"], serde_json::json!([]));
    assert_eq!(rows["system/runs"]["problems"], serde_json::json!([]));
}

/// A file that is not TOML has no rows to show and says so, rather
/// than 500ing or returning an empty table that reads as "no sources".
#[tokio::test]
async fn a_file_that_is_not_toml_is_an_error_not_an_empty_table() {
    let tmp = tempfile::tempdir().unwrap();
    write_root(tmp.path(), "[[steps", None).await;
    let got = get_rows(tmp.path()).await;
    assert_eq!(got["ok"], false);
    assert!(got["error"].as_str().is_some_and(|e| !e.is_empty()));
    assert_eq!(got["rows"].as_array().unwrap().len(), 0);
}

/// The Items cell reads the `items` metric the render step reports,
/// whole store, with the series across runs behind it and the document
/// count in its hover: the source's own row and the group above it show
/// it, and every step that never reported it stays blank.
#[tokio::test]
async fn item_counts_and_their_history_reach_the_rows_from_the_run_store() {
    let tmp = tempfile::tempdir().unwrap();
    write_root(tmp.path(), CONFIG, None).await;
    // Stamps measured back from now, so the samples stay inside the
    // cell's window whatever day the test runs.
    let ago = |hours: i64| {
        datalib_time::IsoOffsetTimestamp::now_local()
            .bump_micros(-hours * 3_600_000_000)
            .to_utc_and_offset()
            .0
    };
    for (run, stamp, items, documents) in
        [("r1", ago(30), 1000, 1100), ("r2", ago(2), 48_210, 1204)]
    {
        let w =
            datalib_runs::LoopWriter::start(tmp.path(), None, datalib_runs::Retention::default())
                .unwrap();
        let metric = |name: &str, value: i64| datalib_runs::InvocationMetricRow {
            invocation_id: run.into(),
            step: "slack/render_markdown".into(),
            name: name.into(),
            labels: String::new(),
            value,
            updated_at_utc: stamp.clone(),
            tz_offset: None,
        };
        w.metric(metric(datalib_metrics::ITEMS, items));
        w.metric(metric(datalib_metrics::DOCUMENTS, documents));
    }

    let rows = by_key(&get_rows(tmp.path()).await);
    let render = &rows["slack/render_markdown"]["items"];
    assert_eq!(render["value"], 48_210);
    assert_eq!(render["detail"], "48,210 items in 1,204 documents");
    let history: Vec<i64> = render["samples"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["value"].as_i64().unwrap())
        .collect();
    assert_eq!(history, [1000, 48_210]);
    assert_eq!(
        rows["group:slack"]["items"], *render,
        "the group shows its render step's"
    );
    for key in [
        "slack/ingest",
        "unified_grid_and_search_index/unified_grid_and_search_index",
        "system",
    ] {
        assert_eq!(
            rows[key]["items"]["value"],
            serde_json::Value::Null,
            "{key}: never counted is blank, not zero"
        );
    }
}

/// The Modal spend cell sums what each invocation of `embed` came to,
/// with the total climbing one by one behind it: the step's row and its group's
/// show it, and a step that never used Modal stays blank.
#[tokio::test]
async fn modal_spend_adds_up_over_runs_and_reaches_the_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let config = format!(
        "{CONFIG}\n[[steps]]\ngroup = \"slack\"\nfunction = \"embed\"\n\
         inputs = [\"unified_grid_and_search_index/unified_grid_and_search_index\"]\n"
    );
    write_root(tmp.path(), &config, None).await;
    let ago = |hours: i64| {
        datalib_time::IsoOffsetTimestamp::now_local()
            .bump_micros(-hours * 3_600_000_000)
            .to_utc_and_offset()
            .0
    };
    for (run, stamp, micro_usd, sandboxes) in
        [("r1", ago(30), 30_000, 2), ("r2", ago(2), 8_250_000, 121)]
    {
        let w =
            datalib_runs::LoopWriter::start(tmp.path(), None, datalib_runs::Retention::default())
                .unwrap();
        w.invocation(datalib_runs::InvocationRow {
            invocation_id: run.into(),
            step: "slack/embed".into(),
            state: "succeeded".into(),
            started_at_utc: stamp.clone(),
            updated_at_utc: stamp.clone(),
            ..Default::default()
        });
        let metric = |name: &str, value: i64| datalib_runs::InvocationMetricRow {
            invocation_id: run.into(),
            step: "slack/embed".into(),
            name: name.into(),
            labels: "gpu=T4".into(),
            value,
            updated_at_utc: stamp.clone(),
            tz_offset: None,
        };
        w.metric(metric(datalib_metrics::MODAL_COST, micro_usd));
        w.metric(metric(datalib_metrics::MODAL_SANDBOXES, sandboxes));
        w.metric(metric(datalib_metrics::MODAL_SANDBOX_SECONDS, 38_000));
        w.flush().await;
    }

    let got = get_rows(tmp.path()).await;
    let column = got["columns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["field"] == "spend")
        .cloned()
        .unwrap();
    assert_eq!(column["hide_when_uniform"], true, "{column}");
    let rows = by_key(&got);
    let embed = &rows["slack/embed"]["spend"];
    assert_eq!(embed["value"], 8_280_000, "{embed}");
    assert_eq!(embed["unit"], "micro_usd");
    let totals: Vec<i64> = embed["samples"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["value"].as_i64().unwrap())
        .collect();
    assert_eq!(totals, [30_000, 8_280_000]);
    let detail = embed["detail"].as_str().unwrap();
    assert!(
        detail.starts_with("about $8.28 at Modal's list price over the 2 invocations"),
        "{detail}"
    );
    assert!(
        detail.contains("The latest: $8.25, 121 T4 Sandboxes"),
        "{detail}"
    );
    assert_eq!(
        rows["group:slack"]["spend"], *embed,
        "the group shows its embed's"
    );
    for key in ["slack/render_markdown", "slack/ingest", "system"] {
        assert_eq!(
            rows[key]["spend"]["value"],
            serde_json::Value::Null,
            "{key}"
        );
    }
}

/// The contacts app's rows are its own, and so are the time-series
/// index's, so their rows' Browse is on (the UI opens their views); any
/// other applet serves endpoints and has none.
#[tokio::test]
async fn the_contacts_and_time_series_apps_can_be_browsed_and_another_applet_cannot() {
    let tmp = tempfile::tempdir().unwrap();
    let config = format!(
        "{CONFIG}\n[[applets]]\nid = \"datalib_contacts\"\ngroup = \"unified_grid_and_search_index\"\n\
         command = \"datalib-applet datalib_contacts\"\n\
         [[applets]]\nid = \"unified_time_series_index\"\ngroup = \"unified_grid_and_search_index\"\n\
         command = \"datalib-applet unified_time_series_index\"\n"
    );
    write_root(tmp.path(), &config, None).await;
    let rows = by_key(&get_rows(tmp.path()).await);
    let browse = |key: &str| {
        rows[key]["actions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"] == "browse")
            .cloned()
            .unwrap()
    };
    let contacts = browse("datalib_contacts");
    assert_eq!(contacts["enabled"], true, "{contacts}");
    assert_eq!(contacts["label"], "Browse your contacts");
    let time_series = browse("unified_time_series_index");
    assert_eq!(time_series["enabled"], true, "{time_series}");
    assert_eq!(time_series["label"], "Browse time series");
    assert_eq!(browse("unified_grid_and_search_index")["enabled"], false);
}

/// A Manage refresh opened the store of a download that was writing it,
/// on every poll, and each reopen of a large store took seconds. While
/// a step runs, its count is what its running invocation reported of its store,
/// less what was muted; its store is not opened. Once it has ended, its
/// store's rows are the count again.
#[tokio::test]
async fn a_running_steps_count_is_its_report_and_its_store_is_not_opened() {
    use datalib_problems::{Outcome, Problem, ProblemRow, Reason, Scope, Severity, Stage};
    use datalib_table::BulkUpsertable;

    let tmp = tempfile::tempdir().unwrap();
    let running = r#"{
      "requests": [{"id": "q1", "roots": ["slack/ingest"]}],
      "steps": {"slack/ingest": {"state": "running", "requests": ["q1"], "last_run": {
        "invocation_id": "i2", "requests": ["q1"],
        "started_at": "2026-08-31T11:00:00+01:00"
      }}}
    }"#;
    write_root(tmp.path(), CONFIG, Some(running)).await;
    let store = tmp.path().join("slack/ingest/entities.doltlite_db");
    std::fs::create_dir_all(store.parent().unwrap()).unwrap();
    let pool = datalib_etl::doltlite_raw::open(&store, &[]).await.unwrap();
    let row = ProblemRow::new(
        "slack",
        Stage::Fetch,
        Scope::Entity("messages:1"),
        None,
        Outcome::Dropped,
        Problem::record(Reason::Undeserializable, "messages:1").severity(Severity::Warning),
        None,
    );
    row.bind_into(Sql::dynamic(test_sql_id!(), datalib_table::insert_sql::<ProblemRow>()).query())
        .execute(&pool)
        .await
        .unwrap();
    datalib_etl::doltlite_raw::commit_run(&pool, "seal")
        .await
        .unwrap();
    {
        let w =
            datalib_runs::LoopWriter::start(tmp.path(), None, datalib_runs::Retention::default())
                .unwrap();
        for (labels, value) in [("severity=error", 0), ("severity=warning", 3)] {
            w.metric(datalib_runs::InvocationMetricRow {
                invocation_id: "i2".into(),
                step: "slack/ingest".into(),
                name: datalib_problems::METRIC.into(),
                labels: labels.into(),
                value,
                updated_at_utc: "2026-08-31T10:00:00+00:00".into(),
                tz_offset: None,
            });
        }
    }

    let rows = by_key(&get_rows(tmp.path()).await);
    assert_eq!(
        chips_of(&rows, "slack/ingest"),
        vec![chip("warning", "3")],
        "what its running invocation reported"
    );
    assert_eq!(datalib_step_problems::times_opened(&store), 0);

    write_root(
        tmp.path(),
        CONFIG,
        Some(r#"{"steps": {"slack/ingest": {"succeeded": true}}}"#),
    )
    .await;
    let rows = by_key(&get_rows(tmp.path()).await);
    pool.close().await;
    assert_eq!(
        chips_of(&rows, "slack/ingest"),
        vec![chip("warning", "1")],
        "at rest, the store's rows"
    );
    assert_eq!(datalib_step_problems::times_opened(&store), 1);
}
