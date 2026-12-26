//! Whatever order ChatGPT's rows come, change and go in, the nodes are the
//! ones a run from nothing makes: `World` checks that after each change.

use std::collections::BTreeSet;

use datalib_etl_chatgpt::{ids, ingest::schema_raw::full_ddl};
use datalib_etl_chatgpt_render::organize::Chatgpt;
use datalib_etl_organize_replay::{costs_the_same_in_a_larger_store, World};
use serde_json::{json, Value};

const PROJECT: &str = "g-p-bridge";
const GPT: &str = "g-counselor";

async fn world() -> World<Chatgpt> {
    let source = Chatgpt {
        source_id: "tng".into(),
        files_in: "tng/ingest".into(),
    };
    World::new(source, &full_ddl()).await
}

fn put(table: &str, id: &str, payload: Value) -> String {
    let payload = payload.to_string().replace('\'', "''");
    format!("INSERT OR REPLACE INTO {table} (id, payload) VALUES ('{id}', jsonb('{payload}'))")
}

/// A message by `role`, `minute` minutes in where it has a time.
fn said(role: &str, minute: Option<u32>, content: Value) -> Value {
    let at = minute.map(|m| 12_648_384_000.5 + f64::from(m * 60));
    json!({"author": {"role": role}, "create_time": at, "content": content,
           "metadata": {"model_slug": "gpt-5"}})
}

fn text(text: &str) -> Value {
    json!({"content_type": "text", "parts": [text]})
}

/// The conversation `id` with `messages`, each the `(id, parent)` of its
/// node and what it says, read down to `leaf`.
fn chat(
    id: &str,
    title: &str,
    gizmo: Option<&str>,
    leaf: &str,
    messages: &[(&str, &str, Value)],
) -> String {
    let nodes = messages.iter().map(|(id, parent, message)| {
        let mut message = message.clone();
        message["id"] = json!(id);
        let node = json!({"id": id, "parent": parent, "message": message});
        (id.to_string(), node)
    });
    let payload = json!({
        "conversation_id": id, "title": title, "create_time": 12_648_384_000.0,
        "gizmo_id": gizmo, "current_node": leaf,
        "mapping": nodes.collect::<serde_json::Map<_, _>>(),
    });
    put("conversations", id, payload)
}

/// A conversation that is one question.
fn asks(id: &str, title: &str, gizmo: Option<&str>) -> String {
    let question = said("user", Some(0), text("Status?"));
    chat(id, title, gizmo, "m-1", &[("m-1", "root", question)])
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

fn set<const N: usize>(tree: [&str; N]) -> BTreeSet<String> {
    tree.map(String::from).into()
}

/// A project or a custom GPT is a place, there as long as a conversation
/// is in it. One held in neither is its own place.
#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_sits_in_its_project_or_gpt() {
    let world = world().await;
    let tree = world
        .after(&[
            &asks("c-1", "Warp drill", Some(PROJECT)),
            &asks("c-2", "Dilithium", Some(PROJECT)),
            &asks("c-3", "Shore leave", Some(GPT)),
            &asks("c-4", "Tea", None),
        ])
        .await;
    let places = [
        "ChatGPT Project g-p-bridge",
        "Chat Warp drill < nothing held",
        "User Input c-1#m-1 < Warp drill",
        "Chat Dilithium < nothing held",
        "User Input c-2#m-1 < Dilithium",
        "Custom GPT g-counselor",
        "Chat Shore leave < nothing held",
        "User Input c-3#m-1 < Shore leave",
        "Chat Tea",
        "User Input c-4#m-1 < Tea",
    ];
    assert_eq!(tree, set(places));

    let account = |email: &str| put("account", "user-1", json!({"email": email}));
    world.after(&[&account("picard@ncc.test")]).await;
    world.after(&[&account("locutus@borg.test")]).await;
    let tree = world
        .after(&[
            &asks("c-1", "Warp drill", Some(GPT)),
            "DELETE FROM conversations WHERE id IN ('c-3', 'c-4')",
        ])
        .await;
    assert!(tree.contains("ChatGPT Project g-p-bridge"), "{tree:?}");
    let tree = world
        .after(&["DELETE FROM conversations WHERE id = 'c-2'"])
        .await;
    let moved = [
        "Custom GPT g-counselor",
        "Chat Warp drill < nothing held",
        "User Input c-1#m-1 < Warp drill",
    ];
    assert_eq!(tree, set(moved));
    let tree = world.after(&["DELETE FROM conversations"]).await;
    assert_eq!(tree, BTreeSet::new());
}

/// A version left behind is folded in where the one shown replaced it, and
/// a message with no time of its own reads where the tree has it.
#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_reads_down_the_branch_last_seen() {
    let world = world().await;
    let thoughts = json!({"content_type": "thoughts",
                          "thoughts": [{"summary": "The log.", "content": "It says warp 9."}]});
    let messages = [
        (
            "a-1",
            "q-1",
            said("assistant", Some(1), text("Quite fast.")),
        ),
        ("a-2", "t-2", said("assistant", Some(3), text("Warp nine."))),
        ("q-1", "root", said("user", Some(0), text("How fast?"))),
        (
            "q-2",
            "root",
            said("user", Some(2), text("How fast, exactly?")),
        ),
        ("t-2", "q-2", said("assistant", None, thoughts)),
    ];
    let page = || world.page(&ids::conversation("tng", "c-1").uuid);
    let tree = world
        .after(&[&chat("c-1", "Speed", None, "a-2", &messages)])
        .await;
    let thought = "LLM Thinking c-1#t-2 < Speed";
    assert!(tree.contains(thought), "{tree:?}");
    let shown = [
        "How fast?",
        "Quite fast.",
        "How fast, exactly?",
        "It says warp 9.",
        "Warp nine.",
    ];
    in_order(&page(), &shown);
    let folded = page().find("<details").unwrap() < page().find("Quite fast.").unwrap();
    assert!(folded, "{}", page());

    // Going back to the first question shows that branch, after the other.
    world
        .after(&[&chat("c-1", "Speed", None, "a-1", &messages)])
        .await;
    in_order(
        &page(),
        &[
            "How fast, exactly?",
            "Warp nine.",
            "How fast?",
            "Quite fast.",
        ],
    );
}

/// "Branch in new chat" starts a conversation with the original's messages
/// under the original's ids: each is on both pages, a node of each.
#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_branched_into_a_new_chat_has_its_own_messages() {
    let world = world().await;
    let asked = (
        "m-1",
        "root",
        said("user", Some(0), text("Load Dixon Hill.")),
    );
    let loaded = ("m-2", "m-1", said("assistant", Some(1), text("Loaded.")));
    let then = ("m-3", "m-2", said("user", Some(2), text("Add Whalen.")));
    let branch = [asked.clone(), loaded.clone(), then];
    let tree = world
        .after(&[
            &chat("c-1", "Dixon Hill", None, "m-2", &[asked, loaded]),
            &chat("c-2", "Dixon Hill, branched", None, "m-3", &branch),
        ])
        .await;
    assert_eq!(tree.len(), 2 + 2 + 3, "{tree:?}");
    assert_eq!(world.problems().await, BTreeSet::new());
}

/// A file is on its message by name before and after it is fetched. One
/// whose bytes the blob store has not is a problem, as are content of a
/// kind there is no reading for and a conversation that is none; a thought
/// that says nothing is not shown at all.
#[tokio::test(flavor = "multi_thread")]
async fn what_cannot_be_shown_is_a_problem() {
    let world = world().await;
    let mut look = said("user", Some(0), text("Look."));
    look["metadata"]["attachments"] =
        json!([{"id": "f-1", "name": "viewscreen.png", "mime_type": "image/png"}]);
    let empty = json!({"content_type": "thoughts", "thoughts": []});
    let program = json!({"content_type": "holo_program"});
    let messages = [
        ("m-1", "root", look),
        ("m-2", "m-1", said("assistant", Some(1), empty)),
        ("m-3", "m-2", said("assistant", Some(2), program)),
    ];
    let edge = "INSERT INTO chatgpt_attachments (id, owner_id, name) \
                VALUES ('c-1#f-1', 'c-1', 'f-1')";
    let tree = world
        .after(&[
            &chat("c-1", "Viewscreen", None, "m-3", &messages),
            &put("conversations", "c-2", json!("Q")),
            edge,
        ])
        .await;
    assert!(!tree.iter().any(|n| n.contains("m-2")), "{tree:?}");
    let page = || world.page(&ids::conversation("tng", "c-1").uuid);
    assert!(page().contains("viewscreen.png"), "{}", page());
    let found = world.problems().await;
    let unread = "undeserializable of conversations:c-2";
    assert!(found.contains(unread), "{found:?}");
    let uncovered = |p: &String| p.starts_with("uncovered_type");
    assert!(found.iter().any(uncovered), "{found:?}");

    let lost = "0".repeat(64);
    let lost = format!("UPDATE chatgpt_attachments SET blake3 = '{lost}'");
    world.after(&[&lost]).await;
    let found = world.problems().await;
    let missing = |p: &String| p.starts_with("blob_missing");
    assert!(found.iter().any(missing), "{found:?}");
}

/// One conversation costs what it costs, however many its project holds.
#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_costs_the_same_in_a_larger_store() {
    let held = |i: usize| vec![asks(&format!("c-{i}"), "Warp drill", Some(PROJECT))];
    let change = [asks("c-new", "Dilithium", Some(PROJECT))];
    costs_the_same_in_a_larger_store([world().await, world().await], held, &change, &[]).await;
}
