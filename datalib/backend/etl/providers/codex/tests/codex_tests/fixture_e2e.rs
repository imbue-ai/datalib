//! Ingest the checked-in TNG fixture — three threads and a sub-agent in
//! the layout `~/.codex` has — then render it and read the documents
//! back. Two of Codex's formats are in there: the 0.115 threads, where
//! a `user_message` event is the only record of what the person typed,
//! and the 0.155 one, where the message tags itself and there are no
//! such events at all.

use std::path::PathBuf;

use datalib_etl::blob_cas::step_of_tree;
use datalib_etl::control::DownloadControl;
use datalib_etl::doltlite_raw::{commit_run, head_commit, open_reader};
use datalib_etl::progress::Progress;
use datalib_etl_codex::ids;
use datalib_etl_codex::ingest::{db_path_for, fetch, FetchOptions, RawDb};
use datalib_etl_codex_render::organize::Codex;
use datalib_etl_files::fingerprint_cache::FingerprintCache;
use datalib_etl_organize::Limits;
use datalib_etl_organize_replay::organize;
use datalib_etl_render::indexed_markdown::{path_for, IndexedMarkdownStore};
use datalib_sql::{test_sql, Sql};

const STANZA: &str = "codex";
const THREAD_1: &str = "41b8781c-6a77-7fbf-9c78-8125d1a37f24";
const THREAD_2: &str = "8233ca2a-6faa-78d9-85d7-170a69389bd3";
const AGENT_1: &str = "0959dd40-b9f1-7ec2-b3d8-643ac3857878";
const THREAD_3: &str = "72fb0cda-0eb6-754e-8bfd-a7dcc8d6c8f4";

fn fixture_dir() -> PathBuf {
    if let Ok(d) = std::env::var("CODEX_FIXTURE_DIR") {
        return PathBuf::from(d);
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/codex_tng")
}

async fn count(pool: &sqlx::SqlitePool, sql: Sql) -> i64 {
    sql.query_scalar().fetch_one(pool).await.unwrap()
}

/// What `sql`, given one uuid, lists of the render store.
async fn listed(pool: &sqlx::SqlitePool, sql: Sql, uuid: String) -> Vec<String> {
    let found = sql.query_scalar().bind(uuid).fetch_all(pool);
    found.await.unwrap()
}

/// The hashes of the files `md` links by their `record_blobs` key, each
/// looked up in the edges the download wrote.
fn linked_blobs(
    md: &str,
    blob_of: &std::collections::HashMap<String, String>,
) -> std::collections::BTreeSet<String> {
    md.split("](")
        .skip(1)
        .filter_map(|rest| rest.split(')').next())
        .filter_map(datalib_blob_store::parse_ref_address)
        .filter(|key| key.edge == "record_blobs")
        .filter_map(|key| blob_of.get(&key.r).cloned())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_tng_fixture_ingests_and_renders() {
    let td = tempfile::tempdir().unwrap();
    let root = td.path();
    let raw_path = root.join(STANZA).join("raw");
    std::fs::create_dir_all(&raw_path).unwrap();
    let db = RawDb::open(&db_path_for(&raw_path)).await.unwrap();
    let cache = FingerprintCache::open(&root.join("fp.sqlite"))
        .await
        .unwrap();
    let opts = || FetchOptions {
        db: db.clone(),
        input_path: fixture_dir(),
        cache: cache.clone(),
        progress: Progress::default(),
        control: DownloadControl::default(),
        now: datalib_time::IsoOffsetTimestamp::now_local(),
    };

    let s = fetch(opts()).await.unwrap();
    assert_eq!(
        (s.files, s.files_read),
        (4, 4),
        "three threads under sessions/ and one under archived_sessions/; history.jsonl is not under either"
    );
    assert_eq!((s.transcripts, s.subagents), (4, 1));
    assert_eq!(s.malformed_lines, 1, "the non-JSON line is stepped over");
    assert_eq!((s.not_transcripts, s.unreadable), (0, 0));
    assert_eq!(s.records, 35 - 1 + 11 + 14 + 31);
    // The screenshot attached to a prompt is held twice, in the message
    // and in its `user_message` event; the picture `view_image` returned
    // once, in the call's output.
    assert_eq!(s.images, 3, "every inline image moves to the blob store");
    let pool = db.pool();
    let png = datalib_etl::blob_cas::blake3_hex(b"\x89PNG\r\n\x1a\n");
    let gif = datalib_etl::blob_cas::blake3_hex(b"GIF89a");
    let blob_of: std::collections::HashMap<String, String> =
        test_sql!("SELECT name, blake3 FROM record_blobs")
            .query_as()
            .fetch_all(pool)
            .await
            .unwrap()
            .into_iter()
            .collect();
    let edges: Vec<(String, String, String)> = test_sql!(
        "SELECT owner_id, substr(name, instr(name, '/') + 1), blake3 \
         FROM record_blobs ORDER BY owner_id, name"
    )
    .query_as()
    .fetch_all(pool)
    .await
    .unwrap();
    let mut want = vec![
        (THREAD_2.to_string(), "image0".to_string(), png.clone()),
        (THREAD_2.to_string(), "image0".to_string(), png.clone()),
        (THREAD_3.to_string(), "image0".to_string(), gif.clone()),
    ];
    want.sort();
    assert_eq!(edges, want);
    for hash in [&png, &gif] {
        assert!(
            db.cas().get(hash).await.unwrap().is_some(),
            "{hash} is stored"
        );
    }
    assert_eq!(
        count(
            pool,
            test_sql!("SELECT COUNT(*) FROM records WHERE instr(json(payload), ';base64,') > 0")
        )
        .await,
        0,
        "no line keeps a data URL"
    );
    assert_eq!(
        count(pool, test_sql!("SELECT COUNT(*) FROM transcripts")).await,
        4
    );
    // Every line is a row; its type is read off the payload.
    assert_eq!(
        count(
            pool,
            test_sql!("SELECT COUNT(*) FROM records WHERE payload->>'$.type' = 'session_meta'")
        )
        .await,
        4
    );
    // The line types only the newer Codex writes are stored like any
    // other; nothing renders them.
    for (kind, n) in [("world_state", 2), ("token_usage_record", 2)] {
        let got: i64 = test_sql!("SELECT COUNT(*) FROM records WHERE payload->>'$.type' = ?")
            .query_scalar()
            .bind(kind)
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(got, n, "{kind}");
    }
    assert_eq!(
        count(
            pool,
            test_sql!(
                "SELECT COUNT(*) FROM records WHERE payload->>'$.payload.type' = 'function_call'"
            )
        )
        .await,
        4
    );
    let (title, cwd, parent, rel): (Option<String>, Option<String>, Option<String>, String) =
        test_sql!("SELECT title, cwd, parent_thread_id, rel_path FROM transcripts WHERE id = ?")
            .query_as()
            .bind(THREAD_1)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(
        title.as_deref(),
        Some("The deflector dish drifts 0.3 degrees every hour. Find out why and fix it."),
        "a thread is titled by the first prompt the person typed"
    );
    assert_eq!(cwd.as_deref(), Some("/Users/picard/src/enterprise"));
    assert_eq!(parent, None);
    assert!(rel.starts_with("sessions/2364/04/11/rollout-"), "{rel}");
    let (agent_title, agent_parent, agent_records): (Option<String>, Option<String>, i64) =
        test_sql!(
            "SELECT t.title, t.parent_thread_id, \
             (SELECT COUNT(*) FROM records r WHERE r.transcript_id = t.id) \
             FROM transcripts t WHERE t.id = ?"
        )
        .query_as()
        .bind(AGENT_1)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(
        agent_title.as_deref(),
        Some("Data"),
        "a sub-agent is titled by its nickname"
    );
    assert_eq!(agent_parent.as_deref(), Some(THREAD_1));
    assert_eq!(agent_records, 11);
    let (rel2,): (String,) = test_sql!("SELECT rel_path FROM transcripts WHERE id = ?")
        .query_as()
        .bind(THREAD_2)
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(rel2.starts_with("archived_sessions/"), "{rel2}");
    // Payloads are JSONB; `json()` gives the text back.
    let meta: (String,) = test_sql!("SELECT json(payload) FROM transcripts WHERE id = ?")
        .query_as()
        .bind(THREAD_1)
        .fetch_one(pool)
        .await
        .unwrap();
    let meta: serde_json::Value = serde_json::from_str(&meta.0).unwrap();
    assert_eq!(meta["cli_version"], "0.115.0");
    assert_eq!(meta["git_branch"], "main");
    assert_eq!(meta["title_source"], "prompt");
    assert_eq!(meta["turns"], 2);
    assert_eq!(meta["models"], serde_json::json!(["gpt-5.3-codex"]));
    assert_eq!(meta["item_counts"]["custom_tool_call"], 1);

    // The 0.155 thread has no `user_message` event to take a title
    // from; the message's own `user.text` tag is what names it.
    let (title3, cli3): (Option<String>, Option<String>) =
        test_sql!("SELECT title, json(payload)->>'$.cli_version' FROM transcripts WHERE id = ?")
            .query_as()
            .bind(THREAD_3)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(
        title3.as_deref(),
        Some("Audit the warp core containment logs and tell me what you find.")
    );
    assert_eq!(cli3.as_deref(), Some("0.155.1"));
    assert_eq!(
        count(
            pool,
            test_sql!(
                "SELECT COUNT(*) FROM records WHERE payload->>'$.payload.type' = 'user_message'"
            )
        )
        .await,
        4,
        "two turns in thread 1, one each in the sub-agent and thread 2; \
         the 0.155 thread carries none"
    );

    // A second run reads nothing.
    let again = fetch(opts()).await.unwrap();
    assert_eq!((again.files, again.files_read), (4, 0));

    commit_run(pool, "fixture ingest").await.unwrap();
    let at = head_commit(pool).await.unwrap().expect("a commit");
    db.close().await;

    let store = root.join(STANZA).join("organized");
    let source = Codex::new(STANZA.into(), step_of_tree(&raw_path), 16 * 1024);
    let raw_db = db_path_for(&raw_path);
    organize(&source, &raw_db, &at, &store, Limits::default())
        .await
        .unwrap();
    let rendered = IndexedMarkdownStore::open_for_reading(&store, None);
    let rendered = rendered.unwrap().expect("a render store");
    let page = |thread: &str| {
        let text = rendered.document_text(&ids::thread(STANZA, thread).uuid);
        text.unwrap().expect("a document")
    };
    let reader = open_reader(&path_for(&store), None).await.unwrap();
    let reader = reader.expect("a render store");
    let kinds = |thread: &str| {
        listed(
            reader.pool(),
            test_sql!("SELECT kind FROM datalib_nodes WHERE document_uuid = ?"),
            ids::thread(STANZA, thread).uuid,
        )
    };

    let md = page(THREAD_1);
    assert!(md.contains("Tool call: shell"), "{md}");
    assert!(md.contains("Tool call: apply_patch"), "{md}");
    assert!(
        md.contains("Tool result: shell"),
        "the output names the tool it answers"
    );
    assert!(md.contains("phase variance: 0.31 deg"));
    assert!(
        !md.contains("exit_code"),
        "the wrapped shell output is unwrapped, not printed as JSON"
    );
    assert!(
        md.contains("<details class=\"tool-group\""),
        "tool traffic folds"
    );
    assert!(md.contains("Lowered the realignment threshold"));
    assert!(md.contains("Checking the emitter alignment first"));
    assert!(
        !md.contains("total_token_usage"),
        "event lines are not rendered"
    );
    let made = kinds(THREAD_1).await;
    for k in [
        "User Input",
        "Harness Message",
        "LLM Thinking",
        "Tool Call",
        "Tool Result",
        "LLM Response",
    ] {
        assert!(made.iter().any(|m| m == k), "missing {k} in {made:?}");
    }
    assert_eq!(
        made.iter().filter(|m| *m == "User Input").count(),
        2,
        "two typed prompts; the AGENTS.md and turn_aborted injections are harness messages"
    );
    let project = test_sql!(
        "SELECT p.name FROM datalib_nodes n JOIN datalib_nodes p ON p.uuid = n.parent_uuid \
          WHERE n.uuid = ?"
    );
    let thread_1 = ids::thread(STANZA, THREAD_1).uuid;
    assert_eq!(
        listed(reader.pool(), project, thread_1).await,
        ["enterprise"],
        "the session sits under its project"
    );

    let name = test_sql!("SELECT name FROM datalib_nodes WHERE uuid = ?");
    let agent = ids::thread(STANZA, AGENT_1).uuid;
    let name = listed(reader.pool(), name, agent).await.remove(0);
    assert!(
        name.starts_with("Data — sub-agent of The deflector dish"),
        "{name}"
    );
    let md = page(AGENT_1);
    assert!(md.contains("Tool call: shell"));
    assert!(md.contains("aft-sensors.log"));

    // The 0.155 thread: the tags decide what the person typed, the
    // `exec` tool's JavaScript is the call, and a list of content items
    // is its output.
    let md = page(THREAD_3);
    let made = kinds(THREAD_3).await;
    assert!(md.contains("Tool result: view_image"), "{md}");
    assert_eq!(
        linked_blobs(&md, &blob_of),
        [gif.clone()].into(),
        "the picture view_image returned is linked by its key: {md}"
    );
    assert!(md.contains("Tool call: exec"), "{md}");
    assert!(md.contains("tools.exec_command"));
    assert!(md.contains("Tool result: exec"));
    assert!(md.contains("containment 0.94"));
    assert!(md.contains("Two events crossed 0.9"));
    assert!(
        !md.contains("Reasoning"),
        "an encrypted reasoning with no summary renders nothing"
    );
    assert!(
        !md.contains("token_usage_record") && !md.contains("world_state"),
        "the newer line types are stored, not rendered"
    );
    assert_eq!(
        made.iter().filter(|m| *m == "User Input").count(),
        2,
        "two typed prompts — one of them opening with a tag, which only \
         `user.text` tells from an injection — and the AGENTS.md under \
         the same role is not one of them"
    );
    assert!(
        md.contains("readings look wrong to me"),
        "the prompt that looks injected is still a prompt"
    );
    assert!(
        made.iter().any(|m| m == "Harness Message"),
        "and it is there as one"
    );
    let authors = test_sql!(
        "SELECT author FROM datalib_nodes WHERE document_uuid = ? AND author IS NOT NULL"
    );
    let thread_3 = ids::thread(STANZA, THREAD_3).uuid;
    let authors = listed(reader.pool(), authors, thread_3).await;
    assert!(authors.iter().any(|a| a == "gpt-5.6-terra"), "{authors:?}");

    let md = page(THREAD_2);
    assert!(md.contains("Tool result: shell (error)"));
    assert_eq!(
        linked_blobs(&md, &blob_of),
        [png.clone()].into(),
        "the screenshot is linked by its key: {md}"
    );
    assert!(!md.contains("/blob/"), "{md}");
    assert!(!md.contains("not shown"), "{md}");
    assert!(md.contains("gpt-5.2-codex"));
    assert!(md.contains("context compacted"), "{md}");
    reader.close().await;
    rendered.close();
}
