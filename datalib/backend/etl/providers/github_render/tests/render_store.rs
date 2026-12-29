//! Whatever order pull requests, their comments and their reviews come,
//! change and go in, the nodes are the ones a run from nothing makes:
//! `World` checks that after each change.

use std::collections::BTreeSet;

use datalib_etl_forge_render_common::organize::Forge;
use datalib_etl_github::{
    ids,
    ingest::schema_raw::{self, full_ddl},
};
use datalib_etl_github_render::raw::GITHUB;
use datalib_etl_organize_replay::{costs_the_same_in_a_larger_store, World};
use serde_json::{json, Value};

const REPO: &str = "enterprise-d/warp";
const OPENED: &str = "2364-04-11T09:00:00Z";

async fn world() -> World<Forge> {
    let source = Forge {
        profile: &GITHUB,
        source_id: "gh".into(),
        files_in: "gh/ingest".into(),
    };
    World::new(source, &full_ddl()).await
}

fn jsonb(says: &Value) -> String {
    format!("jsonb('{}')", says.to_string().replace('\'', "''"))
}

/// Pull request 7 of `repo`, which GitHub knows by one id whatever it is
/// called, saying `more` too.
fn pr(repo: &str, number: i64, more: Value) -> String {
    let mut says = json!({
        "id": 1_701_000 + number,
        "title": "Realign the nacelles",
        "state": "open",
        "html_url": format!("https://github.com/{repo}/pull/{number}"),
        "created_at": OPENED,
        "user": {"login": "geordi"},
        "head": {"ref": "nacelles"},
        "base": {"ref": "main", "repo": {"id": 1701}},
    });
    let more = more.as_object().cloned().unwrap_or_default();
    says.as_object_mut().unwrap().extend(more);
    format!(
        "INSERT OR REPLACE INTO pull_requests (id, repo_full_name, pr_number, payload) \
         VALUES ('{repo}#{number}', '{repo}', {number}, {})",
        jsonb(&says)
    )
}

/// Comment `id` of `table` on pull request 7.
fn on_seven(table: &str, id: i64, mut says: Value) -> String {
    says["id"] = json!(id);
    format!(
        "INSERT OR REPLACE INTO {table} (id, repo_full_name, pr_number, payload) \
         VALUES ('{id}', '{REPO}', 7, {})",
        jsonb(&says)
    )
}

fn inline(id: i64, at: &str, line: i64, reply_to: Option<i64>) -> String {
    let says = json!({
        "body": format!("inline {id}"),
        "user": {"login": "data"},
        "created_at": at,
        "updated_at": at,
        "path": "coils.rs",
        "line": line,
        "in_reply_to_id": reply_to,
    });
    on_seven("pr_review_comments", id, says)
}

/// Pull request 7's page, without its front matter.
fn page(world: &World<Forge>) -> String {
    let page = world.page(&ids::pull_request("gh", 1_701_007, Some(OPENED)).uuid);
    page.split_once("\n---\n")
        .expect("front matter")
        .1
        .to_string()
}

fn strings<const N: usize>(of: [&str; N]) -> BTreeSet<String> {
    of.map(String::from).into()
}

/// The bodies of a reply and of what it answers.
fn question(reply: &str) -> Vec<&str> {
    let bodies = reply.split("{\"markdown\":\"").skip(1);
    bodies.filter_map(|b| b.split('"').next()).collect()
}

/// A comment waits for its pull request, and a reply is in the thread its
/// first comment began, at that one's line, whichever comes first. The
/// parts of the page are there for as long as something is in them.
#[tokio::test(flavor = "multi_thread")]
async fn a_thread_is_where_its_first_comment_is() {
    let world = world().await;
    let reply = inline(2, "2364-04-11T10:00:00Z", 99, Some(1));
    assert_eq!(world.after(&[&reply]).await, BTreeSet::new());

    let of_pr = "GitHub PR Realign the nacelles (warp#7)";
    let own = [
        "GitHub Repository enterprise-d/warp",
        "GitHub PR Realign the nacelles (warp#7) < enterprise-d/warp",
    ];
    let list = "Part Inline comments < Realign the nacelles (warp#7)";
    let alone = [
        list,
        "Part coils.rs:99 < Inline comments",
        "GitHub Review Comment 2 < coils.rs:99",
    ];
    let made = world.after(&[&pr(REPO, 7, json!({}))]).await;
    assert_eq!(
        made,
        [&own[..], &alone]
            .concat()
            .into_iter()
            .map(String::from)
            .collect()
    );
    assert_eq!(world.replies().await, BTreeSet::new());

    let first = inline(1, "2364-04-11T09:30:00Z", 3, None);
    let made = world.after(&[&first]).await;
    let thread = [
        list,
        "Part coils.rs:3 < Inline comments",
        "GitHub Review Comment 1 < coils.rs:3",
        "GitHub Review Comment 2 < coils.rs:3",
    ];
    assert_eq!(
        made,
        [&own[..], &thread]
            .concat()
            .into_iter()
            .map(String::from)
            .collect()
    );
    let answers = world.replies().await;
    let [answer] = answers.iter().collect::<Vec<_>>()[..] else {
        panic!("one answer, not {answers:?}");
    };
    assert!(question(answer) == ["inline 2", "inline 1"], "{answer}");
    let says = page(&world);
    assert!(says.find("inline 1") < says.find("inline 2"), "{says}");

    let made = world
        .after(&[&inline(1, "2364-04-11T09:30:00Z", 4, None)])
        .await;
    assert!(
        made.contains("GitHub Review Comment 2 < coils.rs:4"),
        "{made:?}"
    );

    let made = world.after(&["DELETE FROM pr_review_comments"]).await;
    assert_eq!(made, strings(own));
    let made = world.after(&["DELETE FROM pull_requests", &first]).await;
    assert_eq!(made, BTreeSet::new(), "{of_pr} took its repository with it");
}

/// The page is the description, the reviews, the conversation and the
/// inline threads, each in the order it was written. A review its author
/// has not submitted has no time, comes first, and is no problem.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_reads_in_order() {
    let world = world().await;
    let said = |body: &str, at: &str| json!({"body": body, "user": {"login": "data"}, "created_at": at, "submitted_at": at});
    let mut approval = said("", "2364-04-13T09:00:00Z");
    approval["state"] = json!("APPROVED");
    let mut pending = said("not yet sent", "");
    pending["submitted_at"] = Value::Null;
    pending["state"] = json!("PENDING");
    world
        .after(&[
            &inline(1, "2364-04-11T10:00:00Z", 3, None),
            &on_seven("issue_comments", 10, said("second", "2364-04-12T09:00:00Z")),
            &on_seven("issue_comments", 9, said("third", "2364-04-13T09:00:00Z")),
            &on_seven("issue_comments", 11, said("first", "2364-04-11T09:00:00Z")),
            // A review and a comment of one number are two things.
            &on_seven("pr_reviews", 10, approval),
            &on_seven("pr_reviews", 12, pending),
            &pr(REPO, 7, json!({"body": "Aligns them"})),
        ])
        .await;
    let says = page(&world);
    let mut from = 0;
    for next in [
        "Realign the nacelles (warp#7) <a",
        "*open* — [geordi](datalib:handle/github/geordi",
        "## Description",
        "Aligns them",
        "## Reviews",
        "PENDING</span> <span class=\"msg-ts\">(no timestamp)</span>",
        "not yet sent",
        "APPROVED",
        "## General discussion",
        "first",
        "second",
        "third",
        "## Inline comments",
        "### `coils.rs:3`",
        "inline 1",
    ] {
        let at = says[from..].find(next);
        from += at.unwrap_or_else(|| panic!("{next} is not next in {}", &says[from..]));
    }
    assert_eq!(world.problems().await, BTreeSet::new());
    assert!(world.after(&[&pr(REPO, 7, json!({}))]).await.len() > 5);
    assert!(page(&world).contains("*(no description)*"));
}

/// A repository is one place by GitHub's id for it, whatever its pull
/// requests say it is called.
#[tokio::test(flavor = "multi_thread")]
async fn a_renamed_repository_is_the_same_place() {
    let world = world().await;
    let places = |tree: BTreeSet<String>| {
        let places = tree
            .into_iter()
            .filter(|n| n.starts_with("GitHub Repository"));
        places.collect::<Vec<_>>()
    };
    let old = world.after(&[&pr(REPO, 7, json!({}))]).await;
    assert_eq!(places(old), ["GitHub Repository enterprise-d/warp"]);
    let renamed = pr("enterprise-d/warp-core", 8, json!({}));
    let both = world.after(&[&renamed]).await;
    assert!(both.contains("GitHub PR Realign the nacelles (warp#7) < enterprise-d/warp-core"));
    assert_eq!(places(both), ["GitHub Repository enterprise-d/warp-core"]);
}

/// What a person wrote is on the page as they wrote it, each in a box of its
/// own, but for an image, which names its key in the blob store. A name of
/// anything is text.
#[tokio::test(flavor = "multi_thread")]
async fn a_body_is_as_written_and_a_name_is_text() {
    let world = world().await;
    let upload = "https://github.com/user-attachments/assets/0a1b2c3d-1701-4d4d-8e8e-0a1b2c3d4e5f";
    let markup = "<script>x</script> & co";
    let says = json!({
        "title": format!("{markup} {}", "Recalibrate the deflector ".repeat(6)),
        "state": markup,
        "body": format!(
            "**Engage** <div style=\"display:none\"> ![a]({upload}) \
             ![b](https://cdn.example/b.png) [l](https://cdn.example/l.png)"
        ),
    });
    let made = world.after(&[&pr(REPO, 7, says)]).await;
    let node = made.iter().find(|n| n.starts_with("GitHub PR"));
    assert!(node.is_some_and(|n| n.contains("(warp#7)")), "{made:?}");
    let says = page(&world);
    assert!(
        says.contains("**Engage** <div style=\"display:none\">"),
        "{says}"
    );
    assert!(!says.contains("<script>"), "{says}");
    assert!(
        says.contains("*&lt;script&gt;x&lt;/script&gt; &amp; co*"),
        "{says}"
    );
    assert!(says.contains("… (warp#7) <a"), "{says}");
    assert!(says.contains("[l](https://cdn.example/l.png)"), "{says}");
    for edge in ["github_attachments", "github_remote_media"] {
        assert!(
            says.contains(&format!("](/data/gh/ingest/ref/{edge}/")),
            "{says}"
        );
    }
}

/// The signed-in user is a card under People, and a row that does not read
/// is a problem that leaves the rest as they are.
#[tokio::test(flavor = "multi_thread")]
async fn the_account_is_a_card() {
    let world = world().await;
    let me = json!({"id": 42, "login": "jlpicard", "name": "Jean-Luc Picard"});
    let account = format!(
        "INSERT INTO account (id, payload) VALUES ('42', {})",
        jsonb(&me)
    );
    let bad = "INSERT INTO pull_requests (id, repo_full_name, pr_number, payload) \
               VALUES ('enterprise-d/warp#8', 'enterprise-d/warp', 8, '{')";
    let made = world.after(&[&account, bad]).await;
    assert!(
        made.contains("Contact Jean-Luc Picard < People"),
        "{made:?}"
    );
    let unread = "undeserializable of pull_requests:enterprise-d/warp#8";
    assert_eq!(world.problems().await, strings([unread]));
}

/// A pull request's id holds a number its raw key lacks, so what could not
/// be downloaded of it finds it by the raw row its page is made from.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_download_is_filed_on_its_pull_request() {
    let world = world().await;
    let made = world.after(&[&pr(REPO, 7, json!({}))]).await;
    let page = made.iter().find(|n| n.contains("#7"));
    let page = page.unwrap_or_else(|| panic!("{made:?}"));
    for (table, record) in [
        ("pull_requests", "enterprise-d/warp#7"),
        (schema_raw::ATTACHMENTS, "enterprise-d/warp#7#file-1"),
    ] {
        let over = world.filed_under(table, record).await;
        assert!(
            page.contains(&over) && over.contains("#7"),
            "{over} of {page}"
        );
    }
    let over = world
        .filed_under("pull_requests", "enterprise-d/warp#8")
        .await;
    assert!(!over.contains('#'), "a pull request not held: {over}");
}

/// One comment costs what it costs, however many pull requests there are.
#[tokio::test(flavor = "multi_thread")]
async fn a_comment_costs_the_same_among_more_pull_requests() {
    let held = |i: usize| vec![pr(REPO, i as i64, json!({}))];
    let change = [inline(1, "2364-04-11T10:00:00Z", 9, None)];
    costs_the_same_in_a_larger_store([world().await, world().await], held, &change, &[]).await;
}
