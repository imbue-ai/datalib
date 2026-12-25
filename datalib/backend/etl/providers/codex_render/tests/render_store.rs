//! Whatever order a thread's lines come, change and go in, the nodes are
//! the ones a run from nothing makes: `World` checks that after each change.

use std::collections::BTreeSet;

use datalib_etl_codex::{ids, ingest::schema_raw::full_ddl};
use datalib_etl_codex_render::organize::Codex;
use datalib_etl_organize_replay::World;
use serde_json::{json, Value};

const DISH: &str = "41b8781c-6a77-7fbf-9c78-8125d1a37f24";
const DATA: &str = "0959dd40-b9f1-7ec2-b3d8-643ac3857878";
const PNG: &str = "4c4b6a3be1314ab86138bef4314dde022e600960d8689a2c8f8631802d20dab6";

async fn world() -> World<Codex> {
    let source = Codex::new("tng".into(), "tng/ingest".into(), 1024);
    World::new(source, &full_ddl()).await
}

fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

fn thread(id: &str, title: &str, spawned_from: Option<&str>) -> String {
    let parent = spawned_from.map_or("NULL".to_string(), quoted);
    format!(
        "INSERT OR REPLACE INTO transcripts (id, payload, title, cwd, parent_thread_id, rel_path) \
         VALUES ('{id}', jsonb('{{}}'), {}, '/src/enterprise', {parent}, '{id}.jsonl')",
        quoted(title)
    )
}

fn line(thread: &str, n: i64, second: u32, kind: &str, payload: Value) -> String {
    let at = format!("2364-04-11T10:00:{second:02}.000Z");
    let line = json!({"timestamp": at, "type": kind, "payload": payload}).to_string();
    format!(
        "INSERT OR REPLACE INTO records (id, transcript_id, line_no, payload) \
         VALUES ('{thread}#{n}', '{thread}', {n}, jsonb({}))",
        quoted(&line)
    )
}

fn message(role: &str, text: &str) -> Value {
    json!({"type": "message", "role": role, "content": [{"type": "input_text", "text": text}]})
}

fn model(name: &str) -> Value {
    json!({ "model": name })
}

fn page(world: &World<Codex>, thread: &str) -> String {
    world.page(&ids::thread("tng", thread).uuid)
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

/// Every thing a line takes from another comes after it, changes and goes.
#[tokio::test(flavor = "multi_thread")]
async fn a_line_takes_from_the_others_however_they_came() {
    let world = world().await;
    let output = json!({"type": "function_call_output", "call_id": "c1", "output": "nominal"});
    world
        .after(&[
            &line(
                DISH,
                2,
                1,
                "response_item",
                message("user", "<dish> drifts"),
            ),
            &line(DISH, 10, 9, "response_item", output),
            &line(
                DISH,
                11,
                9,
                "response_item",
                message("assistant", "Aligned."),
            ),
        ])
        .await;
    let tree = world.after(&[&thread(DISH, "Deflector dish", None)]).await;
    has(&tree, &format!("Harness Message {DISH}#2 < Deflector dish"));
    let before = page(&world, DISH);
    in_order(&before, &["<summary>dish</summary>", "Tool result: tool"]);
    assert!(!before.contains("gpt"));

    let typed = json!({"type": "user_message", "message": "<dish> drifts"});
    let call = json!({"type": "function_call", "name": "shell", "call_id": "c1"});
    let tree = world
        .after(&[
            &line(DISH, 3, 1, "event_msg", typed),
            &line(DISH, 4, 1, "turn_context", model("gpt-5.3-codex")),
            &line(DISH, 5, 8, "response_item", call),
        ])
        .await;
    has(&tree, &format!("User Input {DISH}#2 < Deflector dish"));
    in_order(
        &page(&world, DISH),
        &[
            "drifts",
            "gpt-5.3-codex",
            "Tool call: shell",
            "Tool result: shell",
            "gpt-5.3-codex",
            "Aligned.",
        ],
    );

    world
        .after(&[&line(DISH, 4, 1, "turn_context", model("gpt-5.6-terra"))])
        .await;
    assert!(!page(&world, DISH).contains("gpt-5.3-codex"));

    // A line written before the one above it was is still after it.
    world
        .after(&[
            &line(DISH, 12, 2, "response_item", message("assistant", "Done.")),
            &line(DISH, 13, 30, "response_item", message("user", "Engage")),
        ])
        .await;
    in_order(&page(&world, DISH), &["Aligned.", "Done.", "Engage"]);

    world
        .after(&[&format!("DELETE FROM records WHERE id = '{DISH}#5'")])
        .await;
    assert!(page(&world, DISH).contains("Tool result: tool"));
    let tree = world
        .after(&["DELETE FROM transcripts", "DELETE FROM records"])
        .await;
    assert_eq!(tree, BTreeSet::new());
}

/// A sub-agent's thread is a document in the one it was spawned from, in
/// their project, and named after it.
#[tokio::test(flavor = "multi_thread")]
async fn a_sub_agent_sits_in_its_thread_in_its_project() {
    let world = world().await;
    let said = |thread| line(thread, 1, 1, "response_item", message("user", "Scan"));
    let tree = world
        .after(&[&thread(DATA, "Data", Some(DISH)), &said(DATA)])
        .await;
    // The thread it was spawned from is not held, so it is only a place in
    // the tree.
    has(&tree, "Codex Project enterprise");
    let lost = ids::thread("tng", DISH).natural_key;
    has(&tree, &format!("Codex Thread {lost} < enterprise"));
    has(&tree, "Codex Thread Data — sub-agent < nothing held");
    has(&tree, &format!("User Input {DATA}#1 < Data — sub-agent"));

    let tree = world
        .after(&[&thread(DISH, "Deflector dish", None), &said(DISH)])
        .await;
    has(&tree, "Codex Thread Deflector dish < enterprise");
    let agent = "Data — sub-agent of Deflector dish";
    has(&tree, &format!("Codex Thread {agent} < Deflector dish"));
    has(&tree, &format!("User Input {DATA}#1 < {agent}"));
    assert_eq!(tree.len(), 5, "{tree:#?}");

    let tree = world.after(&[&thread(DISH, "Warp core", None)]).await;
    has(
        &tree,
        "Codex Thread Data — sub-agent of Warp core < Warp core",
    );
    let gone = format!("DELETE FROM transcripts WHERE id = '{DISH}'");
    let tree = world.after(&[&gone]).await;
    has(&tree, &format!("Codex Thread {lost} < enterprise"));
}

/// An image is linked by its key; one the blob store has lost, and a line
/// that is not JSON, are problems, and the rest is shown.
#[tokio::test(flavor = "multi_thread")]
async fn what_does_not_read_is_a_problem() {
    let world = world().await;
    let image = format!("{DISH}#1/image0");
    let prompt = json!({"type": "message", "role": "user", "content": [
        {"type": "input_text", "text": "Is it aligned?"},
        {"type": "input_image", "image_url": {"datalib_ref": image, "media_type": "image/png"}},
    ]});
    let bad = format!("INSERT INTO records VALUES ('{DISH}#2', 'not JSON', '{DISH}', 2)");
    let edge =
        format!("INSERT INTO record_blobs VALUES ('{DISH}#{image}', '{DISH}', '{image}', NULL)");
    world
        .after(&[
            &thread(DISH, "Deflector dish", None),
            &line(DISH, 1, 1, "response_item", prompt),
            &line(DISH, 3, 2, "response_item", message("assistant", "Aye.")),
            &bad,
            &edge,
        ])
        .await;
    let unread = format!("undeserializable of records:{DISH}#2");
    assert_eq!(world.problems().await, BTreeSet::from([unread.clone()]));
    in_order(
        &page(&world, DISH),
        &["Is it aligned?", "record_blobs", "Aye."],
    );
    world
        .after(&[&format!("UPDATE record_blobs SET blake3 = '{PNG}'")])
        .await;
    let document = ids::thread("tng", DISH).uuid;
    let lost = format!("blob_missing of {document}");
    assert_eq!(world.problems().await, BTreeSet::from([unread, lost]));
}
