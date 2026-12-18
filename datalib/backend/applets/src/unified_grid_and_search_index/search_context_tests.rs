//! What a node is handed by the nodes above it, searched: its thread's
//! subject, its page's author and time, who is in its chat. Each search is
//! of the TNG fixture, by words alone unless it says otherwise. A test that
//! is expected to panic is a search that finds too little today
//! (`docs/dev/search.md` §"What a node is handed"); it fails once the gap
//! is closed, and its `should_panic` goes then.

use std::collections::BTreeSet;

use super::search_tests::fixture_root;
use super::tests::{index_over, search};
use super::*;

/// One row found: its kind, and its name or else its author.
type Found = (String, String);

async fn by_words(s: &Index, q: &str) -> BTreeSet<Found> {
    let q = format!("{q} semantic:off");
    let answer = search(s, &q, None, 1_000, None).await;
    shown(&q, answer)
}

fn shown(q: &str, answer: SearchResponse) -> BTreeSet<Found> {
    assert_eq!(answer.query_echo["search_error"].as_str(), None, "{q}");
    assert!(answer.refused.is_empty(), "{q}: {:?}", answer.refused);
    answer
        .rows
        .into_iter()
        .map(|r| (r.kind, r.name.unwrap_or(r.author)))
        .collect()
}

fn one(kind: &str, called: &str) -> BTreeSet<Found> {
    BTreeSet::from([(kind.to_string(), called.to_string())])
}

/// Picard wrote `Captain's log`, and two comments in it. Its text is under
/// headings, which name no author: beside `from:` they were dropped for the
/// comments it kept, and the page was searched only where its author had
/// made none. What others say in it is still theirs.
#[tokio::test]
async fn a_pages_text_is_its_authors_though_they_commented_in_it() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let log = "source:google-drive from:picard@enterprise.starfleet";
    assert_eq!(
        by_words(&s, &format!("{log} per the away team protocols")).await,
        one("Heading", "Away team")
    );
    assert_eq!(
        by_words(&s, &format!("{log} stun watching")).await,
        BTreeSet::new()
    );
    assert_eq!(
        by_words(&s, &format!("{log} -security per the away team protocols")).await,
        BTreeSet::new(),
        "the other filters still test the heading itself"
    );
    assert_eq!(
        by_words(
            &s,
            "source:google-drive -from:picard@enterprise.starfleet per the away team protocols"
        )
        .await,
        BTreeSet::new(),
        "what is left when the author's is taken out"
    );
}

/// The log was last changed on the 12th, when Troi commented in it: a
/// heading has no time, and beside a day that keeps both it was dropped.
#[tokio::test]
async fn a_pages_text_is_of_its_time_though_a_comment_is_too() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let q = |day: &str, next: &str| {
        format!("source:google-drive after:{day} before:{next} security lieutenant worf")
    };
    assert_eq!(
        by_words(&s, &q("2369-04-12T00:00:00Z", "2369-04-13T00:00:00Z")).await,
        one("Heading", "Away team")
    );
    assert_eq!(
        by_words(&s, &q("2369-04-10T00:00:00Z", "2369-04-11T00:00:00Z")).await,
        BTreeSet::new(),
        "a day of comments alone"
    );
}

/// Data is in the poker thread for a reaction, which says nothing. Beside
/// `with:` the reaction was all the thread was searched by.
#[tokio::test]
async fn a_thread_is_searched_by_all_it_says_beside_someone_in_it() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    assert_eq!(
        by_words(&s, "source:slack with:slack:T_NCC1701D/U_DATA appeal earth").await,
        one("Slack Message", "Worf")
    );
}

/// The index files a subject with its thread's first email, and La Forge
/// only replied. An email that says the words comes before one whose
/// subject does.
#[tokio::test]
async fn a_reply_is_found_by_its_subjects_words() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let laforge = one("Email", "Geordi La Forge");
    let from = "source:tng_email from:laforge@enterprise.starfleet";
    for q in ["mission briefing", "\"Mission Briefing\""] {
        assert_eq!(by_words(&s, &format!("{from} {q}")).await, laforge, "{q}");
    }
}

/// `-"two words"` leaves out what `"two words"` can find: a thread so
/// called, and every email in it.
#[tokio::test]
async fn a_subject_left_out_leaves_out_its_emails() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let uuids = async |q: &str| -> BTreeSet<String> {
        let rows = search(&s, q, None, 1_000, None).await.rows;
        rows.into_iter().map(|r| r.uuid).collect()
    };
    let mail = uuids("source:tng_email").await;
    let thread = uuids("source:tng_email subject:\"Mission Briefing — Sector 001\"").await;
    assert!(thread.len() >= 4, "a thread and its emails: {thread:?}");
    let rest: BTreeSet<String> = mail.difference(&thread).cloned().collect();
    assert_eq!(uuids("source:tng_email -\"Mission Briefing\"").await, rest);
}

const PICARD_WITH_RIKER: &str =
    "source:discord from:discord:170100000000000001 with:discord:170100000000000002";

/// Who is in a chat is on the chat, and who wrote a message on the message.
#[tokio::test]
async fn a_chats_people_are_with_each_message_searched() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    assert_eq!(
        by_words(&s, &format!("{PICARD_WITH_RIKER} chair suits")).await,
        one("Discord Message", "Jean-Luc Picard")
    );
}

/// A listing tests what a row shows of itself, and no one row is from one
/// and with the other.
#[tokio::test]
#[should_panic(expected = "what Picard said in a chat Riker is in")]
async fn a_chats_people_are_with_each_message_listed() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    let listed = search(&s, PICARD_WITH_RIKER, None, 1_000, None).await;
    assert!(
        !shown(PICARD_WITH_RIKER, listed).is_empty(),
        "what Picard said in a chat Riker is in"
    );
}

/// "Starbase" is in an email of the thread called "Mission Briefing": the
/// words are looked for in one message and its title only when it is the
/// first.
#[tokio::test]
#[should_panic(expected = "a word of the subject and a word of a reply")]
async fn a_subjects_word_and_an_emails_are_found_together() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    assert_eq!(
        by_words(&s, "source:tng_email mission briefing starbase").await,
        one("Email", "Geordi La Forge"),
        "a word of the subject and a word of a reply"
    );
}

/// The keyword index holds documents, and a channel is none.
#[tokio::test]
#[should_panic(expected = "a channel by a word of its name")]
async fn a_channel_is_found_by_a_word_of_its_name() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    assert!(
        !by_words(&s, "kind:\"Slack Channel\" bridge")
            .await
            .is_empty(),
        "a channel by a word of its name"
    );
}

/// What went wrong is a problem's name, which no document says.
#[tokio::test]
#[should_panic(expected = "a problem by a word of what went wrong")]
async fn a_problem_is_found_by_a_word_of_what_went_wrong() {
    let root = fixture_root();
    let s = index_over(root.path()).await;
    assert!(
        !by_words(&s, "kind:Problem identity").await.is_empty(),
        "a problem by a word of what went wrong"
    );
}
