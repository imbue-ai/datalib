//! Whatever order a transcript's records come, change and go in, the nodes
//! are the ones a run from nothing makes: `World` checks that after each
//! change.

use std::collections::BTreeSet;

use datalib_etl_claude_code::{ids, ingest::schema_raw::full_ddl};
use datalib_etl_claude_code_render::organize::ClaudeCode;
use datalib_etl_organize_replay::{costs_the_same_in_a_larger_store, World, ADDS_UP};
use serde_json::{json, Value};

const DISH: &str = "91ad7d3f-2915-5956-995d-cba3754abadc";
const TEA: &str = "16e654a6-fc21-5e23-a5a4-def9b696c409";
const SCAN: &str = "91ad7d3f-2915-5956-995d-cba3754abadc#a9";
const PNG: &str = "4c4b6a3be1314ab86138bef4314dde022e600960d8689a2c8f8631802d20dab6";

async fn world() -> World<ClaudeCode> {
    let source = ClaudeCode::new("tng".into(), "tng/ingest".into(), 1024);
    World::new(source, &full_ddl()).await
}

fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// The row of transcript `id`, a session's or one of its sub-agents'.
fn transcript(id: &str, title: &str, meta: Value) -> String {
    let (session, agent) = id.split_once('#').unwrap_or((id, ""));
    format!(
        "INSERT OR REPLACE INTO transcripts \
         (id, payload, session_id, agent_id, title, cwd, started_at, rel_path) \
         VALUES ('{id}', jsonb({}), '{session}', nullif('{agent}', ''), {}, '/src/enterprise', \
                 '2364-04-11T10:00:00.000Z', '{id}.jsonl')",
        quoted(&meta.to_string()),
        quoted(title),
    )
}

/// A record in the file of transcript `file`, `body` with who it is by and
/// when it was.
fn record(file: &str, uuid: &str, second: u32, mut body: Value) -> String {
    let (session, agent) = file.split_once('#').unwrap_or((file, ""));
    let mut put = |key: &str, value: Value| {
        if body.get(key).is_none() {
            body[key] = value;
        }
    };
    put("uuid", json!(uuid));
    put("sessionId", json!(session));
    put(
        "timestamp",
        json!(format!("2364-04-11T10:00:{second:02}.000Z")),
    );
    if !agent.is_empty() {
        put("agentId", json!(agent));
    }
    format!(
        "INSERT OR REPLACE INTO records (id, transcript_id, payload) \
         VALUES ('{uuid}', '{file}', jsonb({}))",
        quoted(&body.to_string())
    )
}

fn prompt(text: &str) -> Value {
    json!({"type": "user", "message": {"content": text}})
}

fn answer(text: &str) -> Value {
    let said = json!([{"type": "text", "text": text}]);
    json!({"type": "assistant", "message": {"model": "claude-opus-5", "content": said}})
}

fn call(tool: &str) -> Value {
    let calls = json!([
        {"type": "text", "text": "Checking."},
        {"type": "tool_use", "id": "t1", "name": tool, "input": {"command": "diag"}},
    ]);
    json!({"type": "assistant", "message": {"model": "claude-opus-5", "content": calls}})
}

fn result() -> Value {
    let results = json!([{"type": "tool_result", "tool_use_id": "t1", "content": "nominal"}]);
    json!({"type": "user", "message": {"content": results}, "sourceToolAssistantUUID": "r2"})
}

fn page(world: &World<ClaudeCode>, transcript: &str) -> String {
    world.page(&ids::transcript_document("tng", transcript).uuid)
}

fn has(tree: &BTreeSet<String>, node: &str) {
    assert!(tree.contains(node), "no {node:?} in {tree:#?}");
}

/// Each of `parts` is on the page, after the one before it.
fn in_order(page: &str, parts: &[&str]) {
    let mut rest = page;
    for part in parts {
        let at = rest.find(part);
        let at = at.unwrap_or_else(|| panic!("no {part:?} left in:\n{page}"));
        rest = &rest[at + part.len()..];
    }
}

/// The call a result is of comes after it, changes and goes.
#[tokio::test(flavor = "multi_thread")]
async fn a_result_names_its_tool_however_they_came() {
    let world = world().await;
    world
        .after(&[
            &record(DISH, "r3", 3, result()),
            &record(DISH, "r4", 4, answer("Aligned.")),
        ])
        .await;
    let titled = |title| transcript(DISH, title, json!({}));
    let tree = world.after(&[&titled("Deflector dish")]).await;
    has(&tree, "Claude Code Project enterprise");
    has(&tree, "Claude Code Session Deflector dish < enterprise");
    has(&tree, "Tool Result r3#t1 < Deflector dish");
    in_order(&page(&world, DISH), &["Tool result: tool", "Aligned."]);

    let tree = world
        .after(&[
            &record(DISH, "r2", 2, call("Bash")),
            &record(DISH, "r1", 1, prompt("Realign the dish")),
        ])
        .await;
    has(&tree, "Tool Call r2#t1 < Deflector dish");
    in_order(
        &page(&world, DISH),
        &[
            "Realign the dish",
            "Tool use: Bash",
            "Checking.",
            "Tool result: Bash",
            "Aligned.",
        ],
    );
    world.after(&[&record(DISH, "r2", 2, call("Grep"))]).await;
    in_order(
        &page(&world, DISH),
        &["Tool use: Grep", "Tool result: Grep"],
    );
    world.after(&["DELETE FROM records WHERE id = 'r2'"]).await;
    in_order(&page(&world, DISH), &["Realign", "Tool result: tool"]);

    let linked = transcript(DISH, "Warp core", json!({"cloud_session_id": "cse_1"}));
    let tree = world.after(&[&linked]).await;
    has(&tree, "Tool Result r3#t1 < Warp core");
    let tree = world
        .after(&["DELETE FROM transcripts", "DELETE FROM records"])
        .await;
    assert_eq!(tree, BTreeSet::new());
}

/// A sub-agent's transcript is a document in the session it ran in, in
/// their project, and named after it.
#[tokio::test(flavor = "multi_thread")]
async fn a_sub_agent_sits_in_its_session_in_its_project() {
    let world = world().await;
    let mut brief = prompt("Scan the logs");
    brief["isSidechain"] = json!(true);
    let tree = world
        .after(&[
            &transcript(SCAN, "Scan", json!({})),
            &record(SCAN, "a1", 1, brief),
        ])
        .await;
    // The session is not held, so it is only a place in the tree.
    has(&tree, &format!("Claude Code Session {DISH} < enterprise"));
    has(&tree, "Agent Prompt a1 < Scan — subagent");

    let titled = |title| transcript(DISH, title, json!({}));
    let said = record(DISH, "r1", 1, prompt("Realign"));
    let tree = world.after(&[&titled("Deflector dish"), &said]).await;
    let agent = "Scan — subagent of Deflector dish";
    has(&tree, "Claude Code Session Deflector dish < enterprise");
    has(
        &tree,
        &format!("Claude Code Session {agent} < Deflector dish"),
    );
    has(&tree, &format!("Agent Prompt a1 < {agent}"));
    has(&tree, "User Input r1 < Deflector dish");
    assert_eq!(tree.len(), 5, "{tree:#?}");

    let tree = world.after(&[&titled("Warp core")]).await;
    let agent = "Scan — subagent of Warp core";
    has(&tree, &format!("Claude Code Session {agent} < Warp core"));
    let gone = format!("DELETE FROM transcripts WHERE id = '{DISH}'");
    let tree = world.after(&[&gone]).await;
    has(&tree, &format!("Claude Code Session {DISH} < enterprise"));
    assert!(!tree.iter().any(|n| n.starts_with("User Input")));
}

/// A record can name another session than the one whose file it is in. It
/// is that session's where the store holds it, else the file's: a render
/// that looked only for the first left such a record out.
#[tokio::test(flavor = "multi_thread")]
async fn a_record_of_another_session_is_shown_in_one_of_the_two() {
    let world = world().await;
    let mut other = prompt("Tea, Earl Grey, hot");
    other["sessionId"] = json!(TEA);
    let mut undated = answer("At once.");
    undated["timestamp"] = Value::Null;
    let tree = world
        .after(&[
            &transcript(DISH, "Deflector dish", json!({})),
            &record(DISH, "r1", 1, other),
            &record(DISH, "r2", 2, undated),
        ])
        .await;
    has(&tree, "User Input r1 < Deflector dish");
    // One with no stamp takes the transcript's first.
    in_order(&page(&world, DISH), &["At once.", "Earl Grey"]);
    let tea = transcript(TEA, "Replicator", json!({}));
    let tree = world.after(&[&tea]).await;
    has(&tree, "User Input r1 < Replicator");
    let gone = format!("DELETE FROM transcripts WHERE id = '{TEA}'");
    let tree = world.after(&[&gone]).await;
    has(&tree, "User Input r1 < Deflector dish");
}

/// An image is linked by its key; one the blob store has lost, and a
/// record that is not JSON, are problems, and the rest is shown.
#[tokio::test(flavor = "multi_thread")]
async fn what_does_not_read_is_a_problem() {
    let world = world().await;
    let image =
        json!({"type": "image", "source": {"datalib_ref": "r1/image0", "media_type": "image/png"}});
    let pasted = json!([{"type": "text", "text": "Is it aligned?"}, image]);
    let pasted = json!({"type": "user", "message": {"content": pasted}});
    let edge = format!(
        "INSERT INTO record_blobs VALUES ('{DISH}#r1/image0', '{DISH}', 'r1/image0', NULL)"
    );
    let bad =
        format!("INSERT INTO records (id, transcript_id, payload) VALUES ('r2', '{DISH}', 'no')");
    world
        .after(&[
            &transcript(DISH, "Deflector dish", json!({})),
            &record(DISH, "r1", 1, pasted),
            &record(DISH, "r3", 3, answer("Aye.")),
            &edge,
            &bad,
        ])
        .await;
    let unread = "undeserializable of records:r2".to_string();
    assert_eq!(world.problems().await, BTreeSet::from([unread.clone()]));
    in_order(
        &page(&world, DISH),
        &["Is it aligned?", "record_blobs", "Aye."],
    );
    world
        .after(&[&format!("UPDATE record_blobs SET blake3 = '{PNG}'")])
        .await;
    let document = ids::transcript_document("tng", DISH).uuid;
    let lost = format!("blob_missing of {document}");
    assert_eq!(world.problems().await, BTreeSet::from([unread, lost]));
}

/// One record costs what it costs, however many transcripts there are and
/// however long its own is.
#[tokio::test(flavor = "multi_thread")]
async fn a_record_costs_the_same_in_a_larger_store() {
    let held = |i: usize| {
        let other = format!("91ad7d3f-0000-5956-995d-{i:012}");
        let rows = [
            transcript(&other, "Tea", json!({})),
            record(&other, &format!("o{i}"), 1, prompt("Earl Grey.")),
            record(DISH, &format!("d{i:05}"), 1, prompt("Align it.")),
        ];
        let first = transcript(DISH, "Deflector dish", json!({}));
        let first = (i == 0).then_some(first);
        first.into_iter().chain(rows).collect()
    };
    let change = [record(DISH, "r-new", 9, answer("Aligned."))];
    costs_the_same_in_a_larger_store([world().await, world().await], held, &change, ADDS_UP).await;
}
