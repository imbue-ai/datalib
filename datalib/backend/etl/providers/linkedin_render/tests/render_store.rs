//! Whatever order an export's rows come, change and go in, the nodes are
//! the ones a run from nothing makes: `World` checks that after each change.

use std::collections::BTreeSet;

use datalib_etl_linkedin_render::{ids, organize::Linkedin};
use datalib_etl_organize_replay::World;
use serde_json::{json, Value};

const PICARD: (&str, &str) = ("Jean-Luc Picard", "https://www.linkedin.com/in/jlpicard");
const RIKER: (&str, &str) = ("William Riker", "https://www.linkedin.com/in/wriker");
const POST: &str = "https://www.linkedin.com/feed/update/urn%3Ali%3AugcPost%3A1701";
/// `POST`, as its links and comments name it.
const URN: &str = "urn:li:ugcPost:1701";

/// A store whose exports held these CSVs.
async fn world(tables: &[&str]) -> World<Linkedin> {
    let source = Linkedin {
        source_id: "tng".into(),
    };
    let ddl: Vec<String> = tables.iter().map(|t| table(t)).collect();
    World::new(source, &ddl).await
}

fn table(name: &str) -> String {
    format!("CREATE TABLE {name} (id TEXT PRIMARY KEY, payload BLOB NULL)")
}

fn row(table: &str, id: &str, said: Value) -> String {
    let said = said.to_string().replace('\'', "''");
    format!("INSERT OR REPLACE INTO {table} (id, payload) VALUES ('{id}', jsonb('{said}'))")
}

type Who = (&'static str, &'static str);

fn message(id: &str, chat: &str, (from, to): (Who, Who), at: &str, text: &str) -> String {
    let said = json!({
        "CONVERSATION ID": chat, "CONVERSATION TITLE": "",
        "FROM": from.0, "SENDER PROFILE URL": from.1,
        "TO": to.0, "RECIPIENT PROFILE URLS": to.1,
        "DATE": at, "CONTENT": text,
    });
    row("messages", id, said)
}

fn share(link: &str, at: &str, text: &str) -> String {
    let said = json!({"Date": at, "ShareLink": link, "ShareCommentary": text});
    row("shares", link, said)
}

fn comment(id: &str, link: &str, at: &str, text: &str) -> String {
    row(
        "comments",
        id,
        json!({"Date": at, "Link": link, "Message": text}),
    )
}

fn skill(name: &str) -> String {
    row("skills", name, json!({ "Name": name }))
}

fn delete(table: &str, id: &str) -> String {
    format!("DELETE FROM {table} WHERE id = '{id}'")
}

async fn after(world: &World<Linkedin>, change: &[String]) -> BTreeSet<String> {
    let change: Vec<&str> = change.iter().map(String::as_str).collect();
    world.after(&change).await
}

/// `page` says all of `said`, in that order, under its title.
fn in_order(page: &str, said: &[&str]) {
    let (_, page) = page.split_once("</h1>").expect("a title");
    let at: Vec<Option<usize>> = said.iter().map(|text| page.find(text)).collect();
    assert!(
        at.iter().all(Option::is_some) && at.is_sorted(),
        "{said:?} at {at:?} in {page}"
    );
}

fn chat(world: &World<Linkedin>, table: &str, id: &str) -> String {
    world.page(&ids::conversation("tng", table, id).uuid)
}

fn post(world: &World<Linkedin>, post: &str) -> String {
    world.page(&ids::post("tng", post).uuid)
}

/// The messages of a conversation are in time order, one with no date
/// first, and it is called its title, else after its people. Two CSVs may
/// each have a conversation of one id.
#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_is_its_messages_and_is_named_for_its_people() {
    let world = world(&["messages", "guide_messages"]).await;
    let coach = json!({"CONVERSATION ID": "c1", "CONVERSATION TITLE": "Coaching",
                       "FROM": "Guide", "CONTENT": "Welcome aboard."});
    let start = [
        message(
            "m1",
            "c1",
            (PICARD, RIKER),
            "2369-04-10 09:06:30 UTC",
            "Make it so.",
        ),
        message(
            "m2",
            "c1",
            (PICARD, RIKER),
            "2369-04-10 09:00:00 UTC",
            "The bridge is yours.",
        ),
        message("m3", "c1", (RIKER, PICARD), "", "Aye."),
        row("guide_messages", "g1", coach),
    ];
    let made = after(&world, &start).await;
    assert!(made.contains("LinkedIn Chat Coaching"), "{made:?}");
    let both = "LinkedIn Chat Jean-Luc Picard, William Riker";
    assert!(made.contains(both), "{made:?}");
    in_order(
        &chat(&world, "messages", "c1"),
        &["Aye.", "The bridge is yours.", "Make it so."],
    );
    assert!(chat(&world, "guide_messages", "c1").contains("Welcome aboard."));

    // One before the first by key, from the other of them.
    let earlier = message(
        "m0",
        "c1",
        (RIKER, PICARD),
        "2369-04-09 08:00:00 UTC",
        "Sir?",
    );
    let made = after(&world, &[earlier]).await;
    let both = "LinkedIn Chat William Riker, Jean-Luc Picard";
    assert!(made.contains(both), "{made:?}");
    let titled = "UPDATE messages SET payload = \
                  jsonb_set(payload, '$.\"CONVERSATION TITLE\"', 'Bridge') WHERE id = 'm0'";
    let made = after(&world, &[titled.into()]).await;
    assert!(made.contains("LinkedIn Chat Bridge"), "{made:?}");
    let made = after(&world, &["DELETE FROM messages".into()]).await;
    assert_eq!(made.len(), 2, "{made:?}");
}

/// A comment is on its post by the link they both name. Where the export
/// leaves the post out, being someone else's, its page says so, dated by
/// the first comment, until an export holds it.
#[tokio::test(flavor = "multi_thread")]
async fn what_was_said_on_a_post_is_on_its_page() {
    let world = world(&["comments"]).await;
    let start = [
        comment("a", POST, "2369-05-08 09:30:00", "And again."),
        comment("b", POST, "2369-05-08 09:00:00", "Following up."),
    ];
    let made = after(&world, &start).await;
    assert!(
        made.contains("LinkedIn Post Comment: And again."),
        "{made:?}"
    );
    let page = post(&world, URN);
    in_order(
        &page,
        &[
            "not included in the LinkedIn",
            "Following up.",
            "And again.",
        ],
    );
    assert_eq!(page.matches("2369-05-08T09:00:00").count(), 2, "{page}");

    let held = [
        table("shares"),
        share(POST, "2369-05-07 16:41:18", "Engage."),
    ];
    let made = after(&world, &held).await;
    assert!(made.contains("LinkedIn Post Post: Engage."), "{made:?}");
    let page = post(&world, URN);
    in_order(&page, &["Engage.", "Following up.", "And again."]);
    assert!(!page.contains("not included"), "{page}");

    let made = after(&world, &[delete("comments", "a"), delete("comments", "b")]).await;
    assert_eq!(made.len(), 2, "{made:?}");
    assert!(after(&world, &[delete("shares", POST)]).await.is_empty());
}

/// A row that gives no link is on a post of its own.
#[tokio::test(flavor = "multi_thread")]
async fn what_names_no_post_is_a_page_of_its_own() {
    let world = world(&["shares", "comments"]).await;
    let other = "https://www.linkedin.com/feed/update/urn%3Ali%3Ashare%3A1702";
    let start = [
        share(POST, "2369-01-01 00:00:00", "One."),
        share(other, "2369-01-02 00:00:00", "Two."),
        comment("a", "", "2369-01-03 00:00:00", "Three."),
        comment("b", "", "", "Four."),
    ];
    let made = after(&world, &start).await;
    let posts = made
        .iter()
        .filter(|n| n.starts_with("LinkedIn Post ") && !n.contains(" < "));
    assert_eq!(posts.count(), 4, "{made:?}");
    assert!(post(&world, "comments:b").contains("(no timestamp)"));
}

/// What the account posts and comments is under its primary address.
#[tokio::test(flavor = "multi_thread")]
async fn the_accounts_own_words_are_under_its_address() {
    let world = world(&["shares", "comments", "email_addresses"]).await;
    let email = |address: &str, primary: &str| {
        let said = json!({"Email Address": address, "Primary": primary});
        row("email_addresses", address, said)
    };
    let start = [
        share(POST, "2369-05-07 16:41:18", "Engage."),
        comment("a", POST, "2369-05-08 09:00:00", "Make it so."),
        email("a@enterprise.starfleet", "No"),
    ];
    after(&world, &start).await;
    let by = |address: &str| {
        post(&world, URN)
            .matches(&format!("[Me](mailto:{address}"))
            .count()
    };
    assert_eq!(by("a@enterprise.starfleet"), 2);
    after(&world, &[email("picard@enterprise.starfleet", "Yes")]).await;
    assert_eq!(by("picard@enterprise.starfleet"), 2);
}

/// Each connection has a card in the source's one `People`, which is there
/// for as long as there is a connection.
#[tokio::test(flavor = "multi_thread")]
async fn each_connection_is_a_card_in_people() {
    let world = world(&["connections"]).await;
    let connection = |(name, url): Who, company: &str| {
        let (first, last) = name.split_once(' ').unwrap();
        let said = json!({"First Name": first, "Last Name": last, "URL": url,
                          "Company": company, "Connected On": "16 Jun 2369"});
        row("connections", url, said)
    };
    let start = [connection(PICARD, "Stargazer"), connection(RIKER, "Hood")];
    let made = after(&world, &start).await;
    let want = [
        "Contact Jean-Luc Picard < People",
        "Contact William Riker < People",
        "People People",
    ];
    assert_eq!(made, want.map(String::from).into());
    let card = |world: &World<Linkedin>| world.page(&ids::connection("tng", RIKER.1).uuid);
    assert!(card(&world).contains("Hood"));
    after(&world, &[connection(RIKER, "Enterprise")]).await;
    assert!(card(&world).contains("Enterprise"));
    assert!(after(&world, &["DELETE FROM connections".into()])
        .await
        .is_empty());
}

/// The skills are one page, by name, which is there while one is.
#[tokio::test(flavor = "multi_thread")]
async fn the_skills_are_one_page() {
    let world = world(&["skills"]).await;
    let start = [skill("Tactical Analysis"), skill("diplomacy")];
    after(&world, &start).await;
    let page = |world: &World<Linkedin>| world.page(&ids::skills("tng").uuid);
    in_order(&page(&world), &["diplomacy", "Tactical Analysis"]);
    let made = after(&world, &[skill("Command"), delete("skills", "diplomacy")]).await;
    in_order(&page(&world), &["Command", "Tactical Analysis"]);
    let in_page = |n: &&String| n.ends_with(" < LinkedIn skills");
    assert_eq!(made.iter().filter(in_page).count(), 2, "{made:?}");
    assert!(after(&world, &["DELETE FROM skills".into()])
        .await
        .is_empty());
}

/// A row that will not parse, a skill with no name and the rows no page
/// shows are each a problem, and the rest is there.
#[tokio::test(flavor = "multi_thread")]
async fn what_does_not_read_or_is_not_shown_is_a_problem() {
    let world = world(&["messages", "skills", "education"]).await;
    let start = [
        message(
            "m1",
            "c1",
            (PICARD, RIKER),
            "2369-04-10 09:00:00 UTC",
            "Engage.",
        ),
        message(
            "m2",
            "c1",
            (PICARD, RIKER),
            "2369-04-10 09:01:00 UTC",
            "Belay that.",
        ),
        "UPDATE messages SET payload = '{' WHERE id = 'm2'".into(),
        skill("Diplomacy"),
        row("skills", "hash", json!({ "Name": " " })),
        row(
            "education",
            "e1",
            json!({"School Name": "Starfleet Academy"}),
        ),
    ];
    after(&world, &start).await;
    let want = [
        "deliberate_loss of unrendered_tables:all",
        "no_identity of skills:hash",
        "undeserializable of messages:m2",
    ];
    assert_eq!(world.problems().await, want.map(String::from).into());
    let page = chat(&world, "messages", "c1");
    assert!(
        page.contains("Engage.") && !page.contains("Belay"),
        "{page}"
    );

    let shown = "DELETE FROM education; DELETE FROM skills WHERE id = 'hash'; \
                 DELETE FROM messages WHERE id = 'm2'";
    let shown: Vec<String> = shown.split("; ").map(String::from).collect();
    after(&world, &shown).await;
    assert_eq!(world.problems().await, BTreeSet::new());
}
