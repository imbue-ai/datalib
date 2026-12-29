//! Whatever order a workspace's rows come, change and go in, the nodes are
//! the ones a run from nothing makes: `World` checks that after each change.

use std::collections::BTreeSet;

use datalib_etl_organize_replay::{costs_the_same_in_a_larger_store, World, ADDS_UP};
use datalib_etl_slack::ingest::schema_raw::full_ddl;
use datalib_etl_slack_render::{ids, organize::Slack};
use serde_json::{json, Value};

const ROOT: &str = "12604000100.000100";
const REPLY: &str = "12604000200.000100";

async fn world() -> World<Slack> {
    let source = Slack {
        source_id: "tng".into(),
        files_in: "tng/ingest".into(),
    };
    World::new(source, &full_ddl()).await
}

fn quoted(v: &Value) -> String {
    v.to_string().replace('\'', "''")
}

/// The account is Picard, `U1`.
fn login() -> String {
    let said = json!({"team_id": "T1", "team": "Enterprise", "user_id": "U1",
                      "url": "https://enterprise-d.slack.com/"});
    let said = quoted(&said);
    format!("INSERT INTO workspaces (id, payload) VALUES ('T1', jsonb('{said}'))")
}

fn user(id: &str, team: &str, name: &str) -> String {
    let said = quoted(&json!({ "real_name": name }));
    format!(
        "INSERT OR REPLACE INTO users (id, team_id, payload) \
         VALUES ('{id}', '{team}', jsonb('{said}'))"
    )
}

fn channel(id: &str, name: &str) -> String {
    format!("INSERT OR REPLACE INTO channels (id, payload, name) VALUES ('{id}', jsonb('{{}}'), '{name}')")
}

fn dm(id: &str, with: &str) -> String {
    format!(
        "INSERT OR REPLACE INTO channels (id, payload, is_dm, dm_user_ids) \
         VALUES ('{id}', jsonb('{{}}'), 1, '{with}')"
    )
}

/// `said` by `user` in `place`, a team and a channel, in the thread `root`.
fn message(place: &str, ts: &str, root: &str, user: &str, said: Value) -> String {
    let (team, channel) = place.split_once('#').unwrap();
    let (top, said) = (i32::from(ts == root), quoted(&said));
    format!(
        "INSERT OR REPLACE INTO messages \
           (id, payload, team_id, channel_id, ts, thread_ts, is_top_level, user_id, thread_key) \
         VALUES ('{place}#{ts}', jsonb('{said}'), '{team}', '{channel}', '{ts}', '{root}', {top}, \
                 nullif('{user}', ''), '{place}#{root}')"
    )
}

fn says(ts: &str, root: &str, user: &str, text: &str) -> String {
    message("T1#C1", ts, root, user, json!({ "text": text }))
}

async fn after(world: &World<Slack>, change: &[String]) -> BTreeSet<String> {
    let change: Vec<&str> = change.iter().map(String::as_str).collect();
    world.after(&change).await
}

fn page(world: &World<Slack>, channel: &str, ts: &str) -> String {
    world.page(&ids::thread("tng", "T1", channel, ts).uuid)
}

fn set(of: &[&str]) -> BTreeSet<String> {
    of.iter().map(|s| s.to_string()).collect()
}

/// A thread is in its channel and that in its workspace. Every DM and group
/// DM is under one `DMs`, as on a real workspace they outnumber the channels.
/// A workspace that is not the login's has its id for a name, not the
/// login's, and a channel no message is in is not there.
#[tokio::test(flavor = "multi_thread")]
async fn every_thread_has_its_place() {
    let world = world().await;
    let start = [
        login(),
        channel("C1", "bridge"),
        channel("C9", "holodeck"),
        dm("D1", "U2"),
        dm("G1", "U1,U2,U3"),
        user("U2", "T1", "Will Riker"),
        says(ROOT, ROOT, "U2", "Status?"),
        says(REPLY, ROOT, "U1", "Nominal."),
        message("T1#D1", ROOT, ROOT, "U2", json!({"text": "A word?"})),
        message("T1#G1", ROOT, ROOT, "U2", json!({"text": "Dinner?"})),
        message("T2#C2", ROOT, ROOT, "U2", json!({"text": "Hail."})),
    ];
    let made = after(&world, &start).await;
    let mut want = set(&[
        "Slack Workspace Enterprise",
        "Slack Workspace T2",
        "Slack DMs DMs < Enterprise",
        "Slack Channel bridge < Enterprise",
        "Slack Channel C2 < T2",
        "Slack DM Will Riker < DMs",
        "Slack DM Will Riker, U3 < DMs",
        "Slack Thread Status? < bridge",
        "Slack Thread A word? < Will Riker",
        "Slack Thread Dinner? < Will Riker, U3",
        "Slack Thread Hail. < C2",
        "People People < Enterprise",
        "Contact Will Riker < People",
    ]);
    let is_message = |n: &&String| n.starts_with("Slack Message");
    assert_eq!(made.iter().filter(is_message).count(), 5, "{made:?}");
    want.extend(made.iter().filter(is_message).cloned());
    assert_eq!(made, want);

    let gone = "DELETE FROM messages WHERE channel_id IN ('D1', 'G1', 'C2')";
    let left = after(&world, &[gone.to_string()]).await;
    let dms = |n: &String| n.contains("DM") || n.contains("T2");
    assert!(!left.iter().any(dms), "{left:?}");
}

/// What someone is called is on their card and in the names of threads and
/// DMs; a message names them by handle, that of their own workspace for
/// someone from another. A bot has no card, and its message says its name.
#[tokio::test(flavor = "multi_thread")]
async fn people_and_bots_are_renamed() {
    let world = world().await;
    let start = [
        login(),
        channel("C1", "bridge"),
        user("U2", "T1", "Will Riker"),
        user("U3", "T_ROMULAN", "Tomalak"),
        says(ROOT, ROOT, "U3", "Hail <@U2>"),
        message(
            "T1#C1",
            REPLY,
            ROOT,
            "",
            json!({"text": "Shields up", "bot_id": "B1"}),
        ),
        "INSERT INTO bots (id, payload, name) VALUES ('B1', jsonb('{}'), 'Red Alert')".to_string(),
    ];
    let made = after(&world, &start).await;
    assert!(
        made.contains("Slack Thread Hail @Will Riker < bridge"),
        "{made:?}"
    );
    assert!(made.contains("Contact Tomalak < People"), "{made:?}");
    let thread = page(&world, "C1", ROOT);
    for want in [
        "Tomalak (slack:T_ROMULAN/U3)",
        "Will Riker (slack:T1/U2)",
        "Red Alert",
    ] {
        assert!(thread.contains(want), "no {want} in {thread}");
    }

    let renamed = [
        user("U2", "T1", "Number One"),
        user("U3", "T_ROMULAN", "Commander Tomalak"),
        "UPDATE bots SET name = 'Yellow Alert'".to_string(),
        channel("C1", "main bridge"),
    ];
    let made = after(&world, &renamed).await;
    let named = "Slack Thread Hail @Number One < main bridge";
    assert!(made.contains(named), "{made:?}");
    let thread = page(&world, "C1", ROOT);
    for want in [
        "Commander Tomalak",
        "Number One (slack:T1/U2)",
        "Yellow Alert",
    ] {
        assert!(thread.contains(want), "no {want} in {thread}");
    }
}

/// Someone the store holds no profile of is who the message says they are,
/// and by their card once that comes.
#[tokio::test(flavor = "multi_thread")]
async fn someone_with_no_card_is_named_by_what_they_posted_as() {
    let world = world().await;
    let posted = json!({"text": "Report.", "username": "Lt. Barclay"});
    let start = [
        login(),
        message("T1#C1", ROOT, ROOT, "U7", posted),
        says(REPLY, ROOT, "U8", "Aye, <@U7>."),
    ];
    after(&world, &start).await;
    let thread = page(&world, "C1", ROOT);
    for want in ["## [Lt. Barclay](", "## [U8](", "[@U7]("] {
        assert!(thread.contains(want), "no {want} in {thread}");
    }
    after(&world, &[user("U7", "T1", "Reginald Barclay")]).await;
    let thread = page(&world, "C1", ROOT);
    assert!(thread.contains("## [Reginald Barclay]("), "{thread}");
    assert!(!thread.contains("U7]("), "{thread}");
}

/// A thread is the one its replies say it is whether its root is held or
/// not, and named for its root once that is.
#[tokio::test(flavor = "multi_thread")]
async fn a_thread_whose_root_comes_late_is_the_same_thread() {
    let world = world().await;
    let made = after(&world, &[login(), says(REPLY, ROOT, "U1", "Nominal.")]).await;
    assert!(made.contains("Slack Thread Nominal. < C1"), "{made:?}");
    page(&world, "C1", ROOT);
    let made = after(&world, &[says(ROOT, ROOT, "U1", "Status?")]).await;
    assert!(made.contains("Slack Thread Status? < C1"), "{made:?}");
    assert!(!made.contains("Slack Thread Nominal. < C1"), "{made:?}");
}

/// A message of the account's own is never unread, one past the mark on
/// what it is in is, and one in a channel with no mark is not.
#[tokio::test(flavor = "multi_thread")]
async fn a_mark_says_what_is_unread() {
    let world = world().await;
    let start = [
        login(),
        says(ROOT, ROOT, "U2", "Status?"),
        says(REPLY, ROOT, "U1", "Nominal."),
        says("12604000300.000100", ROOT, "U2", "Good."),
    ];
    after(&world, &start).await;
    let unread = || page(&world, "C1", ROOT).matches("msg--chat unread").count();
    assert_eq!(unread(), 0, "no mark");
    let mark = |id: &str, ts: &str| {
        format!("INSERT OR REPLACE INTO read_marks (id, read_through) VALUES ('{id}', '{ts}')")
    };
    let thread = format!("T1#C1#{ROOT}");
    after(&world, &[mark("C1", "1.0"), mark(&thread, "1.0")]).await;
    assert_eq!(unread(), 2, "all but the account's own reply");
    after(&world, &[mark("C1", ROOT)]).await;
    assert_eq!(unread(), 1, "the reply, whose mark is the thread's");
}

/// A reply count that is no number is a problem on its root, which then
/// shows none; a row that will not parse is a problem too.
#[tokio::test(flavor = "multi_thread")]
async fn what_does_not_read_is_a_problem() {
    let world = world().await;
    let count = |n: Value| {
        let said = json!({"text": "Status?", "reply_count": n});
        message("T1#C1", ROOT, ROOT, "U1", said)
    };
    after(&world, &[login(), count(json!(3))]).await;
    let line = "3 replies · 3 not mirrored yet";
    assert!(page(&world, "C1", ROOT).contains(line));
    after(&world, &[count(json!("three"))]).await;
    assert!(!page(&world, "C1", ROOT).contains("msg-replies"));
    let odd = "UPDATE messages SET payload = '{\"text\": '".to_string();
    after(&world, &[says(REPLY, REPLY, "U1", "Engage."), odd]).await;
    let found = world.problems().await;
    let unread = format!("undeserializable of messages:T1#C1#{REPLY}");
    assert!(found.contains(&unread), "{found:?}");
}

/// A workspace's own emoji is its `:name:` until its image is held.
#[tokio::test(flavor = "multi_thread")]
async fn a_custom_emoji_is_its_image_once_that_is_held() {
    let world = world().await;
    let url = "https://emoji.example.com/ferengi-dance.gif";
    let said = json!({"text": "Profit :ferengi-dance:",
                      "reactions": [{"name": "ferengi-dance", "users": ["U2"], "count": 5},
                                    {"name": "thinking_face", "count": 3}]});
    let start = [
        login(),
        message("T1#C1", ROOT, ROOT, "U1", said),
        format!("INSERT INTO custom_emoji (id, url) VALUES ('ferengi-dance', '{url}')"),
    ];
    after(&world, &start).await;
    let images = || {
        page(&world, "C1", ROOT)
            .matches("<img class=\"emoji\"")
            .count()
    };
    assert_eq!(images(), 0);
    assert!(page(&world, "C1", ROOT).contains("4 others"));
    assert!(page(&world, "C1", ROOT).contains("🤔 3<"));
    after(&world, &[held(url)]).await;
    assert_eq!(images(), 2, "in the text and on the reaction");
}

fn held(url: &str) -> String {
    use datalib_etl::blob_cas::CasEdgeRow;
    use datalib_etl_slack::ingest::schema_raw::CustomEmojiImageRow;
    let (id, hash) = (
        CustomEmojiImageRow::pk_recipe("ferengi-dance", url),
        "ab".repeat(32),
    );
    format!(
        "INSERT INTO custom_emoji_images (id, owner_id, name, blake3) \
         VALUES ('{id}', 'ferengi-dance', '{url}', '{hash}')"
    )
}

/// One reply costs what it costs, however much the workspace holds and
/// however long its thread is.
#[tokio::test(flavor = "multi_thread")]
async fn a_reply_costs_the_same_in_a_larger_workspace() {
    let held = |i: usize| {
        let ts = format!("126050{i:05}.000100");
        let own = says(&ts, &ts, "U2", "Status?");
        let reply = says(
            &format!("126040{:05}.000200", i + 300),
            ROOT,
            "U2",
            "Nominal.",
        );
        let first = [
            login(),
            channel("C1", "bridge"),
            user("U2", "T1", "Will Riker"),
            says(ROOT, ROOT, "U2", "Status?"),
        ];
        let first = first.into_iter().filter(|_| i == 0);
        first.chain([own, reply]).collect()
    };
    let change = [says("12699000000.000100", ROOT, "U2", "Still nominal.")];
    costs_the_same_in_a_larger_store([world().await, world().await], held, &change, ADDS_UP).await;
}
