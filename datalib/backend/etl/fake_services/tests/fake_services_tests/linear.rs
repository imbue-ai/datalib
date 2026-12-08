//! The Linear download against the fake Linear, whose GraphQL endpoint
//! validates every query against Linear's own public schema.

use std::collections::BTreeMap;

use datalib_etl::store_handle::RawStoreHandle;
use datalib_etl_linear::ingest::{self, FetchOptions, FetchSummary, RawDb};
use datalib_etl_linear::probe::probe;
use datalib_etl_linear_config::{LinearConfig, LinearSync};
use datalib_fake_services::{Fakes, LINEAR};
use datalib_probe::{ProbeAsk, ProbeList};
use datalib_sql::{test_sql, test_sql_id, Sql};
use serde_json::{json, Value};

const TOKEN: &str = "lin_api_fakestarfleettoken";
const PICARD: &str = "picard@enterprise.example";

fn seed() -> Value {
    json!({
        "anchor": "2026-03-21T00:00:00Z",
        "time_shift": "none",
        "rate_limits": "none",
        "tokens": [{"token": TOKEN, "user": PICARD}],
        "organization": {"name": "Starfleet", "url_key": "starfleet"},
        "teams": [
            {"key": "ENG", "name": "Engineering", "states": [
                {"name": "Todo", "type": "unstarted", "position": 1},
                {"name": "In Progress", "type": "started", "position": 2},
                {"name": "Done", "type": "completed", "position": 3},
            ]},
            {"key": "SCI", "name": "Science"},
        ],
        "users": [
            {"name": "Jean-Luc Picard", "email": PICARD, "admin": true},
            {"name": "Geordi La Forge", "email": "laforge@enterprise.example"},
        ],
        "labels": [{"name": "warp-core"}, {"name": "sensors", "team": "SCI"}],
        "projects": [{"name": "Warp core refit", "state": "started", "lead": PICARD}],
        "cycles": [{"team": "ENG", "name": "Cycle 7", "number": 7, "starts_at": "2026-03-16T00:00:00Z", "ends_at": "2026-03-30T00:00:00Z"}],
        "issues": [
            {"identifier": "ENG-1", "team": "ENG", "title": "Recalibrate the deflector array", "state": "Done", "assignee": "laforge@enterprise.example", "creator": PICARD, "project": "Warp core refit", "cycle": "Cycle 7", "labels": ["warp-core"], "estimate": 3, "priority": 2, "created_at": "2026-03-02T09:00:00Z", "updated_at": "2026-03-10T17:00:00Z"},
            {"identifier": "ENG-2", "team": "ENG", "title": "Reroute power to the forward shields", "state": "In Progress", "assignee": "laforge@enterprise.example", "creator": PICARD, "project": "Warp core refit", "created_at": "2026-03-12T09:00:00Z", "updated_at": "2026-03-19T12:00:00Z", "relations": [{"type": "blocked_by", "issue": "ENG-1"}]},
            {"identifier": "SCI-1", "team": "SCI", "title": "Survey the Rigel VII nebula", "state": "started", "creator": PICARD, "labels": ["sensors"], "created_at": "2026-03-15T09:00:00Z"},
        ],
        "comments": [
            {"issue": "ENG-2", "user": "laforge@enterprise.example", "body": "Bisected to the plasma conduits.", "created_at": "2026-03-19T12:00:00Z"},
        ]
    })
}

async fn run(db: &RawDb, sync: LinearSync) -> anyhow::Result<FetchSummary> {
    ingest::fetch(FetchOptions {
        sync,
        ..FetchOptions::new(db.clone())
    })
    .await
}

async fn ids(db: &RawDb, table: &str) -> Vec<String> {
    let sql = Sql::dynamic(
        test_sql_id!(),
        format!("SELECT id FROM {table} WHERE payload IS NOT NULL ORDER BY id"),
    );
    sql.query_scalar().fetch_all(db.pool()).await.unwrap()
}

async fn payloads(db: &RawDb, table: &str) -> Vec<Value> {
    let sql = Sql::dynamic(
        test_sql_id!(),
        format!("SELECT json(payload) FROM {table} WHERE payload IS NOT NULL ORDER BY id"),
    );
    let texts: Vec<String> = sql.query_scalar().fetch_all(db.pool()).await.unwrap();
    texts
        .iter()
        .map(|t| serde_json::from_str(t).unwrap())
        .collect()
}

fn titles(issues: &[Value]) -> BTreeMap<String, String> {
    issues
        .iter()
        .map(|i| {
            (
                i["identifier"].as_str().unwrap().to_string(),
                i["title"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn config() -> LinearConfig {
    LinearConfig {
        api: Some(LinearSync::default()),
        ..LinearConfig::default()
    }
}

#[tokio::test]
async fn a_first_sync_copies_the_workspace_with_queries_linears_schema_accepts() {
    let fakes = Fakes::start(&BTreeMap::from([(LINEAR, seed())])).expect("the fakes serve");
    let dir = tempfile::tempdir().unwrap();
    let db = RawDb::open(&ingest::db_path_for(dir.path())).await.unwrap();

    let summary = run(&db, LinearSync::default())
        .await
        .expect("the download runs");

    let shown = serde_json::to_string(&summary).unwrap();
    let issues = payloads(&db, "issues").await;
    assert_eq!(
        titles(&issues),
        BTreeMap::from([
            (
                "ENG-1".to_string(),
                "Recalibrate the deflector array".to_string()
            ),
            (
                "ENG-2".to_string(),
                "Reroute power to the forward shields".to_string()
            ),
            (
                "SCI-1".to_string(),
                "Survey the Rigel VII nebula".to_string()
            ),
        ])
    );
    assert_eq!(ids(&db, "teams").await.len(), 2, "{shown}");
    assert_eq!(ids(&db, "users").await.len(), 2, "{shown}");
    assert_eq!(ids(&db, "projects").await.len(), 1, "{shown}");
    assert_eq!(ids(&db, "cycles").await.len(), 1, "{shown}");
    assert_eq!(ids(&db, "issue_labels").await.len(), 2, "{shown}");
    assert_eq!(ids(&db, "comments").await.len(), 1, "{shown}");
    assert!(summary.requests > 0, "{shown}");
    // Every request the download made was a query the real API's schema
    // takes, answered 200; none was a write.
    let statuses: Vec<i64> = fakes
        .access_log()
        .iter()
        .map(|line| line["status"].as_i64().unwrap())
        .collect();
    assert!(statuses.iter().all(|s| *s == 200), "{statuses:?}");
    let unsupported = fakes.unsupported_calls();
    assert!(
        !unsupported
            .keys()
            .any(|k| k.starts_with("linear:mutation") || k.starts_with("linear:filter")),
        "{unsupported:?}"
    );
    db.close().await;
}

#[tokio::test]
async fn a_second_sync_over_an_unchanged_workspace_writes_nothing() {
    let fakes = Fakes::start(&BTreeMap::from([(LINEAR, seed())])).expect("the fakes serve");
    let dir = tempfile::tempdir().unwrap();
    let db = RawDb::open(&ingest::db_path_for(dir.path())).await.unwrap();
    fakes.mark_phase("first").unwrap();
    let first = run(&db, LinearSync::default())
        .await
        .expect("the first download runs");
    db.commit_all("first").await.unwrap();

    fakes.mark_phase("second").unwrap();
    let second = run(&db, LinearSync::default())
        .await
        .expect("the second download runs");

    assert_eq!(
        second.written,
        0,
        "{}",
        serde_json::to_string(&second).unwrap()
    );
    assert!(
        second.requests <= first.requests,
        "second {} first {}",
        second.requests,
        first.requests
    );
    db.close().await;
}

#[tokio::test]
async fn an_edit_and_a_new_issue_are_what_a_later_sync_writes() {
    let fakes = Fakes::start(&BTreeMap::from([(LINEAR, seed())])).expect("the fakes serve");
    let dir = tempfile::tempdir().unwrap();
    let db = RawDb::open(&ingest::db_path_for(dir.path())).await.unwrap();
    fakes.mark_phase("first").unwrap();
    run(&db, LinearSync::default())
        .await
        .expect("the first download runs");
    db.commit_all("first").await.unwrap();
    fakes
        .add_records(
            LINEAR,
            &json!({
                "issues": [
                    {"identifier": "ENG-2", "team": "ENG", "title": "Reroute power to the aft shields", "state": "Done", "updated_at": "first+00:00:01"},
                    {"identifier": "ENG-3", "team": "ENG", "title": "Replace the dilithium matrix", "state": "Todo", "creator": PICARD, "created_at": "first+00:00:02"},
                ],
                "comments": [
                    {"issue": "ENG-3", "user": PICARD, "body": "Before the next mission.", "created_at": "first+00:00:03"},
                ]
            }),
            Some("first"),
        )
        .expect("the update lands");

    let second = run(&db, LinearSync::default())
        .await
        .expect("the second download runs");

    let shown = serde_json::to_string(&second).unwrap();
    let issues = payloads(&db, "issues").await;
    assert_eq!(
        titles(&issues)["ENG-2"],
        "Reroute power to the aft shields",
        "{shown}"
    );
    assert_eq!(
        titles(&issues)["ENG-3"],
        "Replace the dilithium matrix",
        "{shown}"
    );
    assert_eq!(ids(&db, "comments").await.len(), 2, "{shown}");
    assert_eq!(second.written, 3, "{shown}");
    db.close().await;
}

/// The workspace the seed holds, whole: what a sync that met faults and
/// retried through them must still end with.
async fn assert_whole(db: &RawDb, summary: &FetchSummary) {
    let shown = serde_json::to_string(summary).unwrap();
    for (table, n) in [
        ("issues", 3),
        ("teams", 2),
        ("users", 2),
        ("projects", 1),
        ("cycles", 1),
        ("issue_labels", 2),
        ("comments", 1),
    ] {
        assert_eq!(ids(db, table).await.len(), n, "{table}: {shown}");
    }
}

/// Every problem the download recorded, as `(scope_key, reason, sample)`.
async fn problems(db: &RawDb) -> Vec<(String, String, String)> {
    test_sql!("SELECT scope_key, reason, sample FROM problems ORDER BY scope_key")
        .query_as()
        .fetch_all(db.pool())
        .await
        .unwrap()
}

/// Linear refuses a caller past its rate limit with a 429, `RATELIMITED`
/// and a Retry-After, and the download waits exactly that long and
/// completes. The fake refuses every fifth request that way, counted
/// rather than timed: its leaky request bucket drains while a slow runner
/// works, so a sync spread thinly enough never fills one (it did not on a
/// loaded CI runner). Each episode lasts 3 s, longer than the retry loop's
/// first backoff (2 s), so a send that did not wait the Retry-After out
/// would be refused again.
#[tokio::test]
async fn a_sync_past_linears_request_limit_waits_out_the_retry_after_and_completes() {
    let fakes = Fakes::start(&BTreeMap::from([(LINEAR, seed())])).expect("the fakes serve");
    fakes
        .mark_faulted_phase(
            "faulted",
            &BTreeMap::from([(
                LINEAR,
                json!({"rate_limit_episode_every": 5, "rate_limit_episode_seconds": 3}),
            )]),
        )
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let db = RawDb::open(&ingest::db_path_for(dir.path())).await.unwrap();

    let summary = run(&db, LinearSync::default())
        .await
        .expect("the download runs");

    assert_whole(&db, &summary).await;
    assert_eq!(problems(&db).await, []);
    let refused = fakes.assert_each_refusal_waited_out(LINEAR);
    assert!(refused >= 1, "{}", fakes.health());
    db.close().await;
}

/// One HTTP 500 `INTERNAL_SERVER_ERROR`, Linear's own failure, on every
/// seventh request: each is sent again once, after a short wait, and
/// answered, and the run ends whole with no problem recorded.
#[tokio::test]
async fn an_internal_server_error_is_sent_again_and_the_sync_completes() {
    let fakes = Fakes::start(&BTreeMap::from([(LINEAR, seed())])).expect("the fakes serve");
    fakes
        .mark_faulted_phase(
            "faulted",
            &BTreeMap::from([(LINEAR, json!({"transient_error_every": 7}))]),
        )
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let db = RawDb::open(&ingest::db_path_for(dir.path())).await.unwrap();

    let summary = run(&db, LinearSync::default())
        .await
        .expect("the download runs");

    assert_whole(&db, &summary).await;
    assert_eq!(problems(&db).await, []);
    let failed = fakes.assert_each_fault_retried("linear:transient_error");
    assert!(failed >= 2, "{}", fakes.health());
    // The retry loop sent each again at once: Linear's download makes one
    // request at a time, so the send after the 500 is the next request.
    for (failure, later) in fakes.resends("linear:transient_error") {
        assert_eq!(later[0]["seq"], failure["seq"].as_u64().unwrap() + 1);
        assert_eq!(later[0]["status"], 200, "{}", later[0]);
    }
    db.close().await;
}

/// An HTML error page with a 503, as an edge in front of Linear answers
/// when it cannot reach the API, on every seventh request: each is sent
/// again and answered, and the run ends whole with no problem recorded.
#[tokio::test]
async fn an_html_error_page_is_sent_again_and_the_sync_completes() {
    let fakes = Fakes::start(&BTreeMap::from([(LINEAR, seed())])).expect("the fakes serve");
    fakes
        .mark_faulted_phase(
            "faulted",
            &BTreeMap::from([(LINEAR, json!({"unreadable_every": 7}))]),
        )
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let db = RawDb::open(&ingest::db_path_for(dir.path())).await.unwrap();

    let summary = run(&db, LinearSync::default())
        .await
        .expect("the download runs");

    assert_whole(&db, &summary).await;
    assert_eq!(problems(&db).await, []);
    let failed = fakes.assert_each_fault_retried("linear:unreadable");
    assert!(failed >= 2, "{}", fakes.health());
    db.close().await;
}

/// A 500 that every send meets is sent three times in all and then handed
/// back, and the download records it as it did before 500s were sent
/// again: one `listing:` row for the walk it cut short, naming Linear's
/// error, with everything before it kept. The failure is put on the sync's last
/// request, counted from a clean sync of the same workspace, so no other
/// request waits on retries.
#[tokio::test]
async fn an_internal_server_error_that_persists_is_given_up_after_three_sends() {
    let fakes = Fakes::start(&BTreeMap::from([(LINEAR, seed())])).expect("the fakes serve");
    let clean_dir = tempfile::tempdir().unwrap();
    let clean_db = RawDb::open(&ingest::db_path_for(clean_dir.path()))
        .await
        .unwrap();
    fakes.mark_phase("clean").unwrap();
    run(&clean_db, LinearSync::default())
        .await
        .expect("the clean download runs");
    clean_db.close().await;
    let clean = fakes.requests_in_phase("clean");
    assert!(clean.iter().all(|line| line["status"] == 200));
    let last = clean.last().expect("the clean sync made requests").clone();

    fakes
        .mark_faulted_phase(
            "failing",
            &BTreeMap::from([(
                LINEAR,
                json!({"after_requests": clean.len() - 1, "transient_error_every": 1}),
            )]),
        )
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let db = RawDb::open(&ingest::db_path_for(dir.path())).await.unwrap();
    let summary = run(&db, LinearSync::default())
        .await
        .expect("the download runs");

    let failing = fakes.requests_in_phase("failing");
    assert_eq!(failing.len(), clean.len() + 2, "{failing:#?}");
    let (served, sent) = failing.split_at(clean.len() - 1);
    assert!(served.iter().all(|line| line["status"] == 200));
    for send in sent {
        assert_eq!(send["status"], 500, "{send}");
        assert_eq!(
            (&send["url"], &send["body"]),
            (&last["url"], &last["body"]),
            "{send}"
        );
    }
    assert_eq!(
        problems(&db).await,
        [(
            "listing:attachments".to_string(),
            "fetch_failed".to_string(),
            "the walk of attachments stopped part-way, so older changes were not looked at; \
             the next run carries on from there: Internal server error [INTERNAL_SERVER_ERROR]"
                .to_string()
        )]
    );
    assert_whole(&db, &summary).await;
    db.close().await;
}

/// A 4xx is the service's last word: a refused credential is sent once,
/// and the run ends saying to sign in again.
#[tokio::test]
async fn a_refused_credential_is_sent_once() {
    let fakes = Fakes::start(&BTreeMap::from([(LINEAR, seed())])).expect("the fakes serve");
    fakes
        .sign_in_as("linear", "Authorization: lin_api_revoked")
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let db = RawDb::open(&ingest::db_path_for(dir.path())).await.unwrap();

    let err = run(&db, LinearSync::default())
        .await
        .expect_err("the download ends on the refusal");

    assert!(
        format!("{err:#}").contains("Linear refused the credential"),
        "{err:#}"
    );
    let log = fakes.access_log();
    assert_eq!(log.len(), 1, "{log:#?}");
    assert_eq!(log[0]["status"], 401, "{log:#?}");
    db.close().await;
}

#[tokio::test]
async fn the_probe_names_the_account_and_lists_teams_and_projects() {
    let _fakes = Fakes::start(&BTreeMap::from([(LINEAR, seed())])).expect("the fakes serve");

    let account = probe(&config(), ProbeAsk::Account, &|_| {})
        .await
        .expect("the probe runs");
    let teams = probe(&config(), ProbeAsk::List(ProbeList::Teams), &|_| {})
        .await
        .expect("the probe runs");
    let projects = probe(&config(), ProbeAsk::List(ProbeList::Projects), &|_| {})
        .await
        .expect("the probe runs");

    assert_eq!(
        account.account.address.as_deref(),
        Some(PICARD),
        "{:?}",
        account.account
    );
    let mut keys: Vec<&str> = teams.items.iter().map(|i| i.path.as_str()).collect();
    keys.sort();
    assert_eq!(keys, ["ENG", "SCI"]);
    assert_eq!(
        projects
            .items
            .iter()
            .map(|i| i.path.as_str())
            .collect::<Vec<_>>(),
        ["Warp core refit"]
    );
}

/// The stored payload of the record whose `key` is `value`.
fn find<'a>(records: &'a [Value], key: &str, value: &str) -> &'a Value {
    records
        .iter()
        .find(|r| r[key] == value)
        .unwrap_or_else(|| panic!("no record with {key} {value}"))
}

/// An issue's labels are stored as the ids of its labels, and a comment
/// names its issue and its parent comment by id: fields the download has
/// always asked for and the fake answered empty until it served them.
#[tokio::test]
async fn issues_keep_their_label_ids_and_comments_their_issue_and_parent() {
    let fakes = Fakes::start(&BTreeMap::from([(LINEAR, seed())])).expect("the fakes serve");
    let dir = tempfile::tempdir().unwrap();
    let db = RawDb::open(&ingest::db_path_for(dir.path())).await.unwrap();

    run(&db, LinearSync::default())
        .await
        .expect("the download runs");

    let labels = payloads(&db, "issue_labels").await;
    let issues = payloads(&db, "issues").await;
    let comments = payloads(&db, "comments").await;
    let label_id = |name: &str| find(&labels, "name", name)["id"].clone();
    assert_eq!(
        find(&issues, "identifier", "ENG-1")["labelIds"],
        json!([label_id("warp-core")])
    );
    assert_eq!(
        find(&issues, "identifier", "SCI-1")["labelIds"],
        json!([label_id("sensors")])
    );
    assert_eq!(find(&issues, "identifier", "ENG-2")["labelIds"], json!([]));
    let comment = find(&comments, "body", "Bisected to the plasma conduits.");
    assert_eq!(
        comment["issueId"],
        find(&issues, "identifier", "ENG-2")["id"],
        "{comment}"
    );
    assert_eq!(comment["parentId"], Value::Null, "{comment}");
    let unsupported = fakes.unsupported_calls();
    for field in [
        "linear:field:Issue.labelIds",
        "linear:field:Comment.issueId",
        "linear:field:Comment.parentId",
    ] {
        assert!(!unsupported.contains_key(field), "{unsupported:?}");
    }
    db.close().await;
}

/// The version the store holds a record of `table` at, and the
/// `updatedAt` its sidecar keeps: `updatedAt` moves without the record
/// being edited, so it stays out of the payload (`schema_raw.rs`).
async fn held(db: &RawDb, table: &str, id: &str) -> (Option<String>, Option<String>) {
    let sql = Sql::dynamic(
        test_sql_id!(),
        format!(
            "SELECT held_version, json_extract(volatile_payload, '$.updatedAt') \
             FROM {table}_bookkeeping WHERE id = ?"
        ),
    );
    sql.query_as().bind(id).fetch_one(db.pool()).await.unwrap()
}

/// A comment on an issue moves the issue's `updatedAt` forward, as on
/// Linear, and nothing else about the issue changes. The later sync walks
/// issues and comments by `updatedAt` from where the first left off, so it
/// stores the comment and reads the issue again, holding it at its new
/// `updatedAt`.
#[tokio::test]
async fn an_issue_that_only_gained_a_comment_is_read_again_by_the_next_sync() {
    let fakes = Fakes::start(&BTreeMap::from([(LINEAR, seed())])).expect("the fakes serve");
    let dir = tempfile::tempdir().unwrap();
    let db = RawDb::open(&ingest::db_path_for(dir.path())).await.unwrap();
    fakes.mark_phase("first").unwrap();
    run(&db, LinearSync::default())
        .await
        .expect("the first download runs");
    db.commit_all("first").await.unwrap();
    let issue = find(&payloads(&db, "issues").await, "identifier", "ENG-1").clone();
    let issue_id = issue["id"].as_str().unwrap().to_string();
    let before = held(&db, "issues", &issue_id).await;
    fakes
        .add_records(
            LINEAR,
            &json!({"comments": [
                {"issue": "ENG-1", "user": PICARD, "body": "Reopening: the array drifted again.", "created_at": "first+00:00:01"},
            ]}),
            Some("first"),
        )
        .expect("the comment lands");

    fakes.mark_phase("second").unwrap();
    let second = run(&db, LinearSync::default())
        .await
        .expect("the second download runs");

    let shown = serde_json::to_string(&second).unwrap();
    let comments = payloads(&db, "comments").await;
    let comment = find(&comments, "body", "Reopening: the array drifted again.");
    assert_eq!(comment["issueId"], issue["id"], "{comment}");
    let created = comment["createdAt"].as_str().map(String::from);
    let after = held(&db, "issues", &issue_id).await;
    assert_eq!(before.1.as_deref(), Some("2026-03-10T17:00:00.000Z"));
    assert_eq!(after, (created.clone(), created), "{shown}");
    assert_eq!(
        find(&payloads(&db, "issues").await, "identifier", "ENG-1"),
        &issue,
        "the issue's own fields did not change"
    );
    db.close().await;
}
