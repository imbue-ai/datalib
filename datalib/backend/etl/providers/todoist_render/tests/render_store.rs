//! Whatever order an account's rows come, change and go in, the nodes are
//! the ones a run from nothing makes: `World` checks that after each change.

use std::collections::BTreeSet;

use datalib_etl_organize_replay::World;
use datalib_etl_todoist::ingest::schema_raw::full_ddl;
use datalib_etl_todoist_render::{ids, organize::Todoist};
use serde_json::{json, Value};

const REFIT: &str = "6RefitProject";

fn row(table: &str, says: Value) -> String {
    let id = says["id"].as_str().unwrap().to_string();
    let says = says.to_string().replace('\'', "''");
    format!("INSERT OR REPLACE INTO {table} (id, payload) VALUES ('{id}', jsonb('{says}'))")
}

/// `says` with each of `more`'s fields.
fn with(mut says: Value, more: Value) -> Value {
    let fields = more.as_object().unwrap().clone();
    says.as_object_mut().unwrap().extend(fields);
    says
}

fn project(id: &str, more: Value) -> String {
    let says = json!({"id": id, "name": "Enterprise refit", "is_deleted": false,
                      "created_at": "2026-03-02T09:00:00Z"});
    row("projects", with(says, more))
}

fn section(id: &str, name: &str, order: i64, more: Value) -> String {
    let says = json!({"id": id, "name": name, "project_id": REFIT, "section_order": order,
                      "is_deleted": false});
    row("sections", with(says, more))
}

fn item(id: &str, content: &str, more: Value) -> Value {
    let says = json!({"id": id, "project_id": REFIT, "content": content, "child_order": 1,
                      "added_by_uid": "1701", "checked": false, "is_deleted": false,
                      "added_at": "2026-09-20T08:00:00.000000Z"});
    with(says, more)
}

fn task(id: &str, content: &str, more: Value) -> String {
    row("items", item(id, content, more))
}

fn completed(id: &str, content: &str, more: Value) -> String {
    row("completed_items", item(id, content, more))
}

fn note(id: &str, task: &str, says: &str, at: &str) -> String {
    let says = json!({"id": id, "posted_uid": "1702", "item_id": task, "content": says,
                      "is_deleted": false, "posted_at": at});
    row("notes", says)
}

fn account() -> [String; 2] {
    [
        row(
            "user",
            json!({"id": "1701", "email": "picard@enterprise.test",
                              "full_name": "Jean-Luc Picard"}),
        ),
        row(
            "collaborators",
            json!({"id": "1702", "email": "laforge@enterprise.test",
                                       "full_name": "Geordi La Forge"}),
        ),
    ]
}

/// The refit: engineering before the bridge, whatever order they came in.
fn refit() -> Vec<String> {
    let engineering = json!({"section_id": "engineering"});
    let mut rows = account().to_vec();
    rows.extend([
        project(REFIT, json!({})),
        section("bridge", "Bridge", 2, json!({})),
        section("engineering", "Engineering", 1, json!({})),
        task("coils", "Recalibrate the coils", engineering.clone()),
        task(
            "conduit",
            "Replace the conduit",
            with(engineering, json!({"parent_id": "coils"})),
        ),
        note(
            "n1",
            "coils",
            "The coils need a day.",
            "2026-09-20T09:00:00Z",
        ),
    ]);
    rows
}

async fn world() -> World<Todoist> {
    let source = Todoist {
        source_id: "tng".into(),
    };
    World::new(source, &full_ddl()).await
}

async fn after(world: &World<Todoist>, change: &[String]) -> BTreeSet<String> {
    let change: Vec<&str> = change.iter().map(String::as_str).collect();
    world.after(&change).await
}

fn page(world: &World<Todoist>, project: &str) -> String {
    world.page(&ids::project("tng", project).uuid)
}

/// `page` says all of `said`, in that order.
fn in_order(page: &str, said: &[&str]) {
    let at: Vec<Option<usize>> = said.iter().map(|text| page.find(text)).collect();
    assert!(
        at.iter().all(Option::is_some) && at.is_sorted(),
        "{said:?} at {at:?} in {page}"
    );
}

fn has(made: &BTreeSet<String>, node: &str) {
    assert!(made.contains(node), "no {node:?} in {made:#?}");
}

/// Sections and tasks are in Todoist's order, a task's comments are before
/// its subtasks, and a subtask is in its task.
#[tokio::test(flavor = "multi_thread")]
async fn a_project_is_its_sections_and_their_tasks_in_todoists_order() {
    let world = world().await;
    let made = after(&world, &refit()).await;
    has(&made, "Todoist Section Engineering < Enterprise refit");
    let order = [
        "## Engineering",
        "### ☐ Recalibrate the coils",
        "The coils need a day.",
        "#### ☐ Replace the conduit",
        "## Bridge",
    ];
    in_order(&page(&world, REFIT), &order);

    // Before the task that was first, and in no section before both.
    let earlier = json!({"section_id": "engineering", "child_order": 0});
    let change = [
        task("matrix", "Check the matrix", earlier),
        task("tea", "Tea, Earl Grey, hot", json!({"child_order": 9})),
    ];
    after(&world, &change).await;
    let order = [
        "### ☐ Tea, Earl Grey, hot",
        "## Engineering",
        "### ☐ Check the matrix",
        "### ☐ Recalibrate the coils",
    ];
    in_order(&page(&world, REFIT), &order);

    // The sections change places, and the tasks go with theirs.
    let change = [section("engineering", "Engineering", 3, json!({}))];
    after(&world, &change).await;
    let order = ["## Bridge", "## Engineering", "#### ☐ Replace the conduit"];
    in_order(&page(&world, REFIT), &order);

    // One that is gone leaves its tasks to the project.
    let gone = json!({"is_deleted": true});
    after(&world, &[section("engineering", "Engineering", 3, gone)]).await;
    let said = page(&world, REFIT);
    assert!(!said.contains("Engineering"), "{said}");
    in_order(&said, &["### ☐ Recalibrate the coils", "## Bridge"]);
}

/// A completed task is folded with its comments, the last completed first,
/// and its open subtask is one of the section's own.
#[tokio::test(flavor = "multi_thread")]
async fn completed_tasks_are_folded_under_their_section() {
    let world = world().await;
    after(&world, &refit()).await;
    let checked = json!({"section_id": "engineering", "checked": true,
                         "completed_at": "2026-09-25T10:00:00Z"});
    let listed = |at: &str| json!({"section_id": "engineering", "completed_at": at});
    let change = [
        task("coils", "Recalibrate the coils", checked),
        completed("core", "Eject the core", listed("2026-09-26T10:00:00Z")),
        completed("old", "Seal the hatch", listed("2026-09-01T10:00:00Z")),
    ];
    let made = after(&world, &change).await;
    has(&made, "Part Completed < Engineering");
    let order = [
        "## Engineering",
        "### ☐ Replace the conduit",
        "<summary>✓ Completed</summary>",
        "### ☑ Eject the core",
        "### ☑ Recalibrate the coils",
        "The coils need a day.",
        "### ☑ Seal the hatch",
        "</details>",
        "## Bridge",
    ];
    in_order(&page(&world, REFIT), &order);

    // Opened again: the sync's row wins over the completed list's.
    let again = json!({"section_id": "engineering"});
    after(&world, &[task("core", "Eject the core", again)]).await;
    in_order(&page(&world, REFIT), &["### ☐ Eject the core", "<summary>"]);
    let gone = |id: &str| format!("DELETE FROM completed_items WHERE id = '{id}'");
    let open = json!({"section_id": "engineering"});
    let change = [gone("old"), task("coils", "Recalibrate the coils", open)];
    after(&world, &change).await;
    let said = page(&world, REFIT);
    assert!(!said.contains("<summary>"), "{said}");
}

/// A task moved to another project takes its comments; a subtask left
/// behind is one of the project's own.
#[tokio::test(flavor = "multi_thread")]
async fn a_task_is_where_it_was_moved_to() {
    let world = world().await;
    let mut rows = refit();
    rows.push(project("6Inbox", json!({"name": "Inbox"})));
    after(&world, &rows).await;
    let moved = json!({"project_id": "6Inbox"});
    after(&world, &[task("coils", "Recalibrate the coils", moved)]).await;
    in_order(
        &page(&world, "6Inbox"),
        &["### ☐ Recalibrate the coils", "The coils need a day."],
    );
    let said = page(&world, REFIT);
    assert!(!said.contains("coils"), "{said}");
    in_order(&said, &["## Engineering", "\n### ☐ Replace the conduit"]);

    let gone = json!({"is_deleted": true});
    after(&world, &[task("coils", "Recalibrate the coils", gone)]).await;
    let said = page(&world, "6Inbox");
    assert!(!said.contains("coils"), "{said}");
}

/// Two tasks each under the other, which no page can draw, are still shown.
#[tokio::test(flavor = "multi_thread")]
async fn tasks_under_each_other_are_both_shown() {
    let world = world().await;
    let change = [
        project(REFIT, json!({})),
        task("a", "Raise shields", json!({"parent_id": "b"})),
        task("b", "Lower shields", json!({"parent_id": "a"})),
        task("c", "Hail them", json!({"parent_id": "c"})),
    ];
    after(&world, &change).await;
    let said = page(&world, REFIT);
    for task in ["Raise shields", "Lower shields", "Hail them"] {
        assert!(said.contains(task), "no {task:?} in {said}");
    }
}

/// The project's own comments are under a heading that is there only while
/// one is.
#[tokio::test(flavor = "multi_thread")]
async fn a_projects_own_comments_come_first() {
    let world = world().await;
    after(&world, &refit()).await;
    let comment = |more: Value| {
        let says = json!({"id": "p1", "posted_uid": 1701, "project_id": REFIT,
                          "content": "The refit begins at Utopia Planitia.",
                          "posted_at": "2026-09-19T09:00:00Z",
                          "file_attachment": {"file_name": "plans.pdf",
                                              "file_url": "https://files.todoist.test/plans.pdf"}});
        row("project_notes", with(says, more))
    };
    let made = after(&world, &[comment(json!({}))]).await;
    has(&made, "Part Comments on the project < Enterprise refit");
    let order = [
        "## Comments on the project",
        "The refit begins at Utopia Planitia.",
        "📎 [plans.pdf](https://files.todoist.test/plans.pdf)",
        "## Engineering",
    ];
    in_order(&page(&world, REFIT), &order);
    after(&world, &[comment(json!({"is_deleted": true}))]).await;
    let said = page(&world, REFIT);
    assert!(!said.contains("Comments on the project"), "{said}");
}

/// What a task says beside its text: a description is markdown its author
/// wrote, and a person is named by their address.
#[tokio::test(flavor = "multi_thread")]
async fn a_task_says_when_it_is_due_and_whose_it_is() {
    let world = world().await;
    let more = json!({"priority": 4, "labels": ["warp", "urgent"], "responsible_uid": "1702",
                      "description": "Steep <b>three</b> minutes & serve.",
                      "due": {"date": "2026-10-03", "string": "Oct 3", "is_recurring": false}});
    let mut change = account().to_vec();
    change.extend([
        project(REFIT, json!({})),
        task("tea", "Tea, Earl Grey, hot", more),
    ]);
    let made = after(&world, &change).await;
    has(&made, "Contact Geordi La Forge < People");
    has(&made, "Contact Jean-Luc Picard < People");
    let order = [
        "p1 · due <time",
        "@warp @urgent",
        "assigned to ",
        "laforge@enterprise.test",
        "Steep <b>three</b> minutes & serve.",
    ];
    in_order(&page(&world, REFIT), &order);

    // One who left, whom nothing names now.
    after(&world, &["DELETE FROM collaborators".into()]).await;
    in_order(&page(&world, REFIT), &["assigned to Todoist user 1702"]);
}

/// A project the sync did not send is a document while a task names it; a
/// deleted one is only a place, and only for a project in it.
#[tokio::test(flavor = "multi_thread")]
async fn a_project_that_is_missing_or_deleted() {
    let world = world().await;
    let away = json!({"project_id": "6Away", "completed_at": "2026-04-01T15:00:00Z"});
    after(
        &world,
        &[completed("old", "Decommission the Stargazer", away)],
    )
    .await;
    let order = [
        "Project 6Away",
        "did not send this project",
        "### ☑ Decommission the Stargazer",
    ];
    in_order(&page(&world, "6Away"), &order);

    let mut change = refit();
    change.extend([
        project(REFIT, json!({"parent_id": "6Mid"})),
        project("6Mid", json!({"name": "Fleet", "parent_id": "6Top"})),
        project("6Top", json!({"name": "Starfleet"})),
    ]);
    let made = after(&world, &change).await;
    has(&made, "Todoist Project Enterprise refit < Fleet");
    let gone = |id: &str, more: Value| project(id, with(more, json!({"is_deleted": true})));
    let change = [
        gone("6Mid", json!({"name": "Fleet", "parent_id": "6Top"})),
        gone("6Top", json!({"name": "Starfleet"})),
    ];
    let made = after(&world, &change).await;
    has(&made, "Todoist Project Fleet < Starfleet");
    let made = after(&world, &[gone(REFIT, json!({"parent_id": "6Mid"}))]).await;
    let left: Vec<&String> = made
        .iter()
        .filter(|node| node.starts_with("Todoist"))
        .collect();
    assert_eq!(left.len(), 2, "the missing project and its task: {left:#?}");
}
