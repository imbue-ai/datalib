//! What is GitLab's own in how its merge requests read, each change to them
//! checked against a run from nothing by `World`. What every forge shares
//! is tested on GitHub's.

use std::collections::BTreeSet;

use datalib_etl_forge_render_common::organize::Forge;
use datalib_etl_gitlab::{ids, ingest::schema_raw::full_ddl};
use datalib_etl_gitlab_render::raw::GITLAB;
use datalib_etl_organize_replay::World;
use serde_json::{json, Value};

const PROJECT: &str = "starfleet/enterprise";
const OPENED: &str = "2369-04-11T09:00:00.000Z";

async fn world() -> World<Forge> {
    let source = Forge {
        profile: &GITLAB,
        source_id: "gl".into(),
        files_in: "gl/ingest".into(),
    };
    World::new(source, &full_ddl()).await
}

fn jsonb(says: &Value) -> String {
    format!("jsonb('{}')", says.to_string().replace('\'', "''"))
}

fn mr(project: &str, iid: i64) -> String {
    let says = json!({
        "id": 1_701_000 + iid,
        "project_id": 1701,
        "title": "Route plasma",
        "description": "![plan](/uploads/0123456789abcdef0123456789abcdef/plan.png)",
        "web_url": format!("https://gitlab.com/{project}/-/merge_requests/{iid}"),
        "created_at": OPENED,
        "author": {"username": "glaforge", "name": "Geordi La Forge"},
    });
    format!(
        "INSERT INTO merge_requests (id, project_full_path, mr_iid, payload) \
         VALUES ('{project}!{iid}', '{project}', {iid}, {})",
        jsonb(&says)
    )
}

/// A discussion on merge request 7.
fn discussion(id: &str, alone: bool, notes: Value) -> String {
    let says = json!({"id": id, "individual_note": alone, "notes": notes});
    format!(
        "INSERT OR REPLACE INTO discussions \
         (id, project_full_path, mr_iid, discussion_id, payload) \
         VALUES ('{PROJECT}!7#{id}', '{PROJECT}', 7, '{id}', {})",
        jsonb(&says)
    )
}

/// A note, at `line` of the diff where it is on one.
fn note(id: i64, line: Option<i64>) -> Value {
    json!({
        "id": id,
        "body": format!("note {id}"),
        "author": {"username": "data", "name": "Data"},
        "created_at": format!("2369-04-12T09:00:0{}.000Z", id % 10),
        "position": line.map(|line| json!({"new_path": "plasma.rs", "new_line": line})),
    })
}

/// A discussion's notes are each a node, and reply to the first a person
/// wrote; GitLab's own are none. One on a line of the diff is inline, but
/// not where it is no discussion.
#[tokio::test(flavor = "multi_thread")]
async fn a_discussion_is_its_notes() {
    let world = world().await;
    let mut label = note(1, None);
    label["system"] = json!(true);
    let thread = discussion(
        "a",
        false,
        json!([label, note(2, Some(3)), note(3, Some(9))]),
    );
    let alone = discussion("b", true, json!([note(4, Some(3))]));
    world.after(&[&thread, &alone]).await;
    let made = world.after(&[&mr(PROJECT, 7)]).await;
    let on = "Route plasma (enterprise!7)";
    let want = [
        "GitLab Project starfleet/enterprise".to_string(),
        format!("GitLab MR {on} < starfleet/enterprise"),
        format!("Part Description < {on}"),
        format!("Part General discussion < {on}"),
        "GitLab Discussion Note 4 < General discussion".into(),
        format!("Part Inline comments < {on}"),
        "Part plasma.rs:3 < Inline comments".into(),
        "GitLab Inline Note 2 < plasma.rs:3".into(),
        "GitLab Inline Note 3 < plasma.rs:3".into(),
    ];
    assert_eq!(made, want.into());
    let answers = world.replies().await;
    assert!(
        answers
            .iter()
            .all(|a| a.ends_with(r#""markdown":"note 2"}]"#)),
        "{answers:?}"
    );
    assert_eq!(answers.len(), 1);

    let says = world.page(&ids::merge_request("gl", 1_701_007, Some(OPENED)).uuid);
    for want in [
        "/data/gl/ingest/ref/gitlab_attachments/",
        "https://gitlab.com/starfleet/enterprise/-/merge_requests/7#note_4",
        "[Data](datalib:handle/gitlab/",
    ] {
        assert!(says.contains(want), "{want} is not in {says}");
    }

    let made = world
        .after(&[&discussion("a", false, json!([label]))])
        .await;
    assert!(!made.iter().any(|n| n.contains("nline")), "{made:?}");
}

/// A project is one place by GitLab's id for it, wherever it is moved to.
#[tokio::test(flavor = "multi_thread")]
async fn a_moved_project_is_the_same_place() {
    let world = world().await;
    world.after(&[&mr(PROJECT, 7)]).await;
    let made = world.after(&[&mr("utopia-planitia/enterprise", 8)]).await;
    let places = made.iter().filter(|n| n.starts_with("GitLab Project"));
    let places: BTreeSet<&str> = places.map(String::as_str).collect();
    assert_eq!(places, ["GitLab Project utopia-planitia/enterprise"].into());
}

/// The signed-in user is a card, by the instance they are signed in to.
#[tokio::test(flavor = "multi_thread")]
async fn the_account_is_a_card() {
    let world = world().await;
    let me = json!({
        "id": 7,
        "username": "jlpicard",
        "name": "Jean-Luc Picard",
        "web_url": "https://gitlab.com/jlpicard",
    });
    let account = format!(
        "INSERT INTO account (id, payload) VALUES ('7', {})",
        jsonb(&me)
    );
    let made = world.after(&[&account]).await;
    assert!(
        made.contains("Contact Jean-Luc Picard < People"),
        "{made:?}"
    );
}
