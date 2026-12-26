//! Whatever order Claude's rows come, change and go in, the nodes are the
//! ones a run from nothing makes: `World` checks that after each change.

use std::collections::BTreeSet;

use datalib_etl_claude::{ids, ingest::schema_raw::full_ddl};
use datalib_etl_claude_render::organize::Claude;
use datalib_etl_organize_replay::World;
use serde_json::{json, Value};

const ORG: &str = "o-1701";
const STAFF: &str = "p-staff";

async fn world() -> World<Claude> {
    let source = Claude {
        source_id: "tng".into(),
        files_in: "tng/ingest".into(),
        max_project_doc_bytes: Some(1024),
    };
    World::new(source, &full_ddl()).await
}

/// A row of `table` in the column `of`, which names what it is in.
fn put(table: &str, id: &str, of: (&str, &str), payload: Value) -> String {
    let payload = payload.to_string().replace('\'', "''");
    let (column, value) = of;
    format!(
        "INSERT OR REPLACE INTO {table} (id, {column}, payload) \
         VALUES ('{id}', '{value}', jsonb('{payload}'))"
    )
}

fn org(name: &str) -> String {
    put("orgs", ORG, ("name", name), json!({}))
}

fn user(email: &str) -> String {
    put("users", "u-1", ("email", email), json!({}))
}

/// A message by `sender`, `minute` minutes in, after `parent`.
fn said(id: &str, sender: &str, minute: u8, parent: Option<&str>, content: Value) -> Value {
    json!({"uuid": id, "sender": sender, "content": content, "parent_message_uuid": parent,
           "created_at": format!("2369-04-14T10:{minute:02}:00Z")})
}

fn text(text: &str) -> Value {
    json!([{"type": "text", "text": text}])
}

fn chat(leaf: &str, project: Option<&str>, messages: Vec<Value>) -> String {
    let payload = json!({
        "uuid": "c-1", "name": "Warp drill", "model": "claude-opus",
        "created_at": "2369-04-14T10:00:00Z", "current_leaf_message_uuid": leaf,
        "project": project.map(|p| json!({"uuid": p})), "chat_messages": messages,
    });
    put("conversations", "c-1", ("org_uuid", ORG), payload)
}

fn project(payload: Value) -> String {
    put("projects", STAFF, ("org_uuid", ORG), payload)
}

fn doc(id: &str, name: &str, created_at: Option<&str>) -> String {
    let payload = json!({"file_name": name, "content": format!("What {name} says."),
                         "created_at": created_at});
    put("project_docs", id, ("project_uuid", STAFF), payload)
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

/// A conversation is in a project before the store holds the project, and
/// after it no longer does: there it is a place with no name, kept while a
/// conversation is in it.
#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_is_in_its_project_whatever_the_store_holds_of_it() {
    let world = world().await;
    let messages = || vec![said("m-1", "human", 0, None, text("Status?"))];
    let tree = world
        .after(&[
            &chat("m-1", Some(STAFF), messages()),
            &user("picard@ncc.test"),
        ])
        .await;
    let nameless = [
        "Claude Organization o-1701",
        "Project p-staff < o-1701",
        "Chat Warp drill < nothing held",
        "User Input m-1 < Warp drill",
    ];
    assert_eq!(tree, set(nameless));

    let staff = json!({"name": "Senior staff", "description": "Who sits where."});
    let tree = world.after(&[&project(staff), &org("Enterprise")]).await;
    let named = [
        "Claude Organization Enterprise",
        "Project Senior staff < Enterprise",
        "Project Description p-staff < Senior staff",
        "Chat Warp drill < Senior staff",
        "User Input m-1 < Warp drill",
    ];
    assert_eq!(tree, set(named));

    let tree = world.after(&["DELETE FROM projects"]).await;
    assert!(tree.contains("Project p-staff < Enterprise"), "{tree:?}");
    world.after(&[&user("locutus@borg.test")]).await;
    let tree = world.after(&[&chat("m-1", None, messages())]).await;
    let left = [
        "Claude Organization Enterprise",
        "Chat Warp drill < Enterprise",
        "User Input m-1 < Warp drill",
    ];
    assert_eq!(tree, set(left));
    let tree = world.after(&["DELETE FROM conversations"]).await;
    assert_eq!(tree, BTreeSet::new());
}

/// A turn's thoughts and tool calls come before its answer, and a version
/// left behind is folded in where the one shown replaced it.
#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_reads_down_the_branch_last_seen() {
    let world = world().await;
    let steps = json!([
        {"type": "text", "text": "I'll read the log."},
        {"type": "tool_use", "id": "t-1", "name": "Read",
         "input": {"file_path": "log.txt"}},
        {"type": "tool_result", "tool_use_id": "t-1", "name": "Read",
         "content": "Warp 9."},
        {"type": "text", "text": "We were at warp nine."},
    ]);
    let messages = vec![
        said("m-3", "human", 2, None, text("How fast, exactly?")),
        said("m-1", "human", 0, None, text("How fast?")),
        said("m-4", "assistant", 3, Some("m-3"), steps),
        said("m-2", "assistant", 1, Some("m-1"), text("Quite fast.")),
    ];
    world.after(&[&chat("m-4", None, messages.clone())]).await;
    let page = || world.page(&ids::conversation("tng", "c-1").uuid);
    let shown = [
        "How fast?",
        "Quite fast.",
        "How fast, exactly?",
        "I'll read the log.",
        "Tool use: Read",
        "Warp 9.",
        "We were at warp nine.",
    ];
    in_order(&page(), &shown);
    let folded = page().find("<details").unwrap() < page().find("Quite fast.").unwrap();
    assert!(folded, "{}", page());

    // Going back to the first question shows that branch, after the other.
    world.after(&[&chat("m-2", None, messages)]).await;
    in_order(&page(), &["How fast, exactly?", "How fast?", "Quite fast."]);
}

/// claude.ai sends some thoughts with no words, between two tool calls as
/// anywhere: one was a bare header that split the run of them in two.
#[tokio::test(flavor = "multi_thread")]
async fn a_thought_with_no_words_is_left_out() {
    let world = world().await;
    let call = |id: &str| json!({"type": "tool_use", "id": id, "name": "Read", "input": {}});
    let thought = |words: &str| json!({"type": "thinking", "thinking": words});
    let steps = json!([
        thought("Read it twice."),
        call("t-1"),
        thought(""),
        call("t-2"),
        {"type": "text", "text": "Warp nine."},
    ]);
    let messages = vec![said("m-1", "assistant", 0, None, steps)];
    let tree = world.after(&[&chat("m-1", None, messages)]).await;
    let thoughts = tree.iter().filter(|n| n.starts_with("LLM Thinking"));
    assert_eq!(thoughts.count(), 1, "{tree:?}");
    let page = world.page(&ids::conversation("tng", "c-1").uuid);
    assert!(page.contains("3 tool steps"), "{page}");
}

/// A task's log is read in its own order, not its events' ids'; and an
/// organization only a task is in has its node.
#[tokio::test(flavor = "multi_thread")]
async fn a_cowork_task_is_a_conversation_in_its_organization() {
    let world = world().await;
    let event = |id: &str, seq: u8, kind: &str, text: &str| {
        let payload = json!({"sequence_num": seq.to_string(), "payload": {
            "type": kind, "uuid": format!("m-{id}"),
            "timestamp": format!("2369-04-15T10:00:0{seq}Z"),
            "message": {"content": [{"type": "text", "text": text}]}}});
        put("cowork_events", id, ("session_id", "cse_1"), payload)
    };
    let task = |title: &str| {
        let payload = json!({"id": "cse_1", "title": title});
        put("cowork_sessions", "cse_1", ("org_uuid", ORG), payload)
    };
    let page = || world.page(&ids::conversation("tng", "cse_1").uuid);
    world.after(&[&event("e-9", 1, "user", "List them.")]).await;
    let tree = world.after(&[&task("Roster"), &org("Enterprise")]).await;
    let one = [
        "Claude Organization Enterprise",
        "Chat Roster < Enterprise",
        "User Input m-e-9 < Roster",
    ];
    assert_eq!(tree, set(one));
    world
        .after(&[
            &event("e-1", 3, "assistant", "Riker, Data."),
            &event("e-5", 2, "assistant", "Reading."),
        ])
        .await;
    in_order(&page(), &["List them.", "Reading.", "Riker, Data."]);
    let tree = world.after(&[&task("Senior staff")]).await;
    assert!(tree.contains("Chat Senior staff < Enterprise"), "{tree:?}");
    assert!(page().contains("Riker, Data."));
}

/// A document comes before its project does; one with no date of its own is
/// dated by the project, and reads after what the project says of itself.
#[tokio::test(flavor = "multi_thread")]
async fn a_projects_documents_are_on_its_page_by_date() {
    let world = world().await;
    let undated = doc("d-1", "undated.md", None);
    let later = doc("d-0", "later.md", Some("2369-02-01T00:00:00Z"));
    let earlier = doc("d-9", "earlier.md", Some("2369-01-02T00:00:00Z"));
    let tree = world.after(&[&undated, &later, &earlier]).await;
    assert_eq!(tree, BTreeSet::new());

    let of = |created_at: &str| {
        project(
            json!({"name": "Senior staff", "description": "Who sits where.",
                       "prompt_template": "Be brief.", "created_at": created_at}),
        )
    };
    let page = || world.page(&ids::project("tng", STAFF).uuid);
    let about = ["Who sits where.", "Be brief."];
    world.after(&[&of("2369-01-01T00:00:00Z")]).await;
    let docs = ["What undated.md", "What earlier.md", "What later.md"];
    in_order(&page(), &[&about[..], &docs[..]].concat());

    world.after(&[&of("2369-01-15T00:00:00Z")]).await;
    let moved = ["What undated.md", "What later.md"];
    let moved = [&["What earlier.md"], &about[..], &moved[..]].concat();
    in_order(&page(), &moved);

    world
        .after(&["DELETE FROM project_docs WHERE id = 'd-0'"])
        .await;
    assert!(!page().contains("later.md"));
}

/// A file is on its message by name before and after it is fetched, and
/// one whose bytes the blob store has not is a problem, as is a
/// conversation that is no conversation.
#[tokio::test(flavor = "multi_thread")]
async fn what_cannot_be_shown_is_a_problem() {
    let world = world().await;
    let mut message = said("m-1", "human", 0, None, text("Look."));
    message["files"] = json!([{"file_uuid": "f-1", "file_name": "viewscreen.png",
                               "file_kind": "image"}]);
    world
        .after(&[
            &chat("m-1", None, vec![message]),
            "INSERT INTO claude_attachments (id, owner_id, name) VALUES ('c-1#f-1', 'c-1', 'f-1')",
            &put("conversations", "c-2", ("org_uuid", ORG), json!("Q")),
        ])
        .await;
    let page = || world.page(&ids::conversation("tng", "c-1").uuid);
    assert!(page().contains("viewscreen.png"), "{}", page());
    let unread = "undeserializable of conversations:c-2";
    assert_eq!(world.problems().await, set([unread]));

    let lost = "0".repeat(64);
    let lost = format!("UPDATE claude_attachments SET blake3 = '{lost}'");
    world.after(&[&lost]).await;
    let found = world.problems().await;
    assert!(
        found.iter().any(|p| p.starts_with("blob_missing")),
        "{found:?}"
    );
}
