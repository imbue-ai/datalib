//! Whatever order an account's rows come, change and go in, the nodes are
//! the ones a run from nothing makes: `World` checks that after each change.
//! And how one email reads on its page.

use std::collections::BTreeSet;

use datalib_etl::blob_cas::blake3_hex;
use datalib_etl_email::ingest::schema_raw::full_ddl;
use datalib_etl_email_render::render::OutlinkFormat;
use datalib_etl_email_render::{ids, organize::Email};
use datalib_etl_organize_replay::{costs_the_same_in_a_larger_store, World};

const FILES_IN: &str = "tng/ingest";

async fn world(outlink: Option<OutlinkFormat>, only_labels: &[&str]) -> World<Email> {
    let source = Email {
        source_id: "tng".into(),
        files_in: FILES_IN.into(),
        outlink,
        only_labels: only_labels.iter().map(|l| l.to_string()).collect(),
    };
    World::new(source, &full_ddl()).await
}

fn account(name: &str) -> String {
    format!(
        "INSERT OR REPLACE INTO accounts (id, payload, name) VALUES ('A', jsonb('{{}}'), '{name}')"
    )
}

fn mailbox(id: &str, name: &str, parent: &str) -> String {
    format!(
        "INSERT OR REPLACE INTO mailboxes (id, payload, account_id, name, parent_id) \
         VALUES ('{id}', jsonb('{{}}'), 'A', '{name}', nullif('{parent}', ''))"
    )
}

/// An email of 1 January 2369 at `hour`, subject `S <thread>`.
fn email(id: &str, thread: &str, hour: u8, reply_to: &str) -> String {
    format!(
        "INSERT OR REPLACE INTO emails \
           (id, payload, account_id, thread_id, message_id, in_reply_to, received_at, subject) \
         VALUES ('{id}', jsonb('{{}}'), 'A', '{thread}', '<{id}@tng>', nullif('{reply_to}', ''), \
                 '2369-01-01T{hour:02}:00:00Z', 'S {thread}')"
    )
}

fn filed(email: &str, mailbox: &str) -> String {
    format!(
        "INSERT INTO email_mailboxes (id, email_id, mailbox_id) \
         VALUES ('{email}#{mailbox}', '{email}', '{mailbox}')"
    )
}

fn eml(email: &str, blake3: &str) -> String {
    format!(
        "INSERT INTO email_blobs (id, owner_id, name, blake3) \
         VALUES ('{email}#B-{email}', '{email}', 'B-{email}', '{blake3}')"
    )
}

fn read(email: &str, read: u8) -> String {
    format!("INSERT OR REPLACE INTO read_marks (id, read) VALUES ('{email}', {read})")
}

fn keyword(email: &str, keyword: &str) -> String {
    format!(
        "INSERT INTO email_keywords (id, email_id, keyword) \
         VALUES ('{email}#{keyword}', '{email}', '{keyword}')"
    )
}

/// An `.eml` from `from`, whose headers end with `rest`, the first of them.
fn from(from: &str, rest: &str) -> String {
    format!("From: {from}\r\nTo: Data <data@tng.example>\r\nMIME-Version: 1.0\r\n{rest}")
}

fn says(from_whom: &str, body: &str) -> String {
    from(from_whom, &format!("\r\n{body}\r\n"))
}

async fn after(world: &World<Email>, statements: &[String]) -> BTreeSet<String> {
    let statements: Vec<&str> = statements.iter().map(String::as_str).collect();
    world.after(&statements).await
}

fn thread(id: &str) -> String {
    ids::thread("tng", "A", id).uuid
}

fn tree(expected: &[&str]) -> BTreeSet<String> {
    expected.iter().map(|line| line.to_string()).collect()
}

/// The emails of a page, each as the classes of its box say.
fn boxes(page: &str) -> Vec<&str> {
    let classes = page.lines().filter(|l| l.starts_with("<div id=\"m-"));
    classes.filter_map(|l| l.split('"').nth(5)).collect()
}

/// A page of one email, `eml`.
async fn page_of(eml_of_it: &str, outlink: OutlinkFormat) -> String {
    let world = world(Some(outlink), &[]).await;
    let hash = world.keep(eml_of_it.as_bytes(), "message/rfc822").await;
    let rows = [
        account("picard@tng.example"),
        mailbox("M1", "Inbox", ""),
        email("E1", "T1", 9, ""),
        filed("E1", "M1"),
        eml("E1", &hash),
    ];
    after(&world, &rows).await;
    world.page(&thread("T1"))
}

fn part(email: &str, bytes: &[u8]) -> String {
    let part = blake3_hex(bytes);
    format!("/data/{FILES_IN}/ref/email_blobs/B-{email}/part/{part}")
}

#[tokio::test(flavor = "multi_thread")]
async fn mail_follows_what_changes() {
    let world = world(None, &[]).await;
    let riker = says("Will Riker <riker@tng.example>", "Shields up.");
    let worf = says("Worf <worf@tng.example>", "Shields are up.");
    let riker = world.keep(riker.as_bytes(), "message/rfc822").await;
    let worf = world.keep(worf.as_bytes(), "message/rfc822").await;
    // The answer, and what is filed in no mailbox yet, first.
    let answer = [
        email("E2", "T1", 10, "<E1@tng> <E0@tng>"),
        eml("E2", &worf),
        filed("E2", "M2"),
    ];
    assert_eq!(
        after(&world, &answer).await,
        tree(&[
            "Email Account A",
            "Email Thread S T1 < A",
            "Email E2 < S T1",
            "S T1 @ nothing held",
        ])
    );
    let rest = [
        account("picard@tng.example"),
        mailbox("M1", "Inbox", ""),
        mailbox("M2", "Tactical", "M1"),
        email("E1", "T1", 9, ""),
        eml("E1", &riker),
        filed("E1", "M1"),
        filed("E1", "M2"),
        email("E3", "T2", 11, ""),
    ];
    assert_eq!(
        after(&world, &rest).await,
        tree(&[
            "Email Account picard@tng.example",
            "Email Label Inbox < picard@tng.example",
            "Email Label Tactical < Inbox",
            "Email Thread S T1 < picard@tng.example",
            "Email Thread S T2 < picard@tng.example",
            "Email E1 < S T1",
            "Email E2 < S T1",
            "Email E3 < S T2",
            "S T1 @ Inbox",
            "S T1 @ Tactical",
        ])
    );
    let replies = world.replies().await;
    assert_eq!(replies.len(), 1, "{replies:?}");
    let reply = replies.first().unwrap();
    assert!(reply.contains("Shields are up.") && reply.ends_with("Shields up."));

    // A copy of the one that was answered, as a mailing list sends it, takes
    // nothing from the answer; that one gone, the answer is to the copy.
    let copy = email("E1b", "T1", 9, "").replace("<E1b@tng>", "<E1@tng>");
    after(&world, &[copy, eml("E1b", &riker)]).await;
    assert_eq!(world.replies().await, replies);
    after(&world, &["DELETE FROM emails WHERE id = 'E1'".into()]).await;
    assert_eq!(world.replies().await, replies);

    // An email moved to another thread, a mailbox out from under another,
    // and an account called something else.
    let moved = [
        email("E2", "T2", 10, "<E1@tng>"),
        mailbox("M2", "Security", ""),
        account("jlp@tng.example"),
    ];
    assert_eq!(
        after(&world, &moved).await,
        tree(&[
            "Email Account jlp@tng.example",
            "Email Label Inbox < jlp@tng.example",
            "Email Label Security < jlp@tng.example",
            "Email Thread S T1 < jlp@tng.example",
            "Email Thread S T2 < jlp@tng.example",
            "Email E1b < S T1",
            "Email E2 < S T2",
            "Email E3 < S T2",
            "S T2 @ Security",
        ])
    );
    assert_eq!(world.replies().await.len(), 0);
    let left = after(&world, &["DELETE FROM emails".into()]).await;
    assert_eq!(left.len(), 3, "the account and its labels: {left:?}");
    assert_eq!(world.problems().await, tree(&[]));
}

/// A Gmail label nests by the `/` in its name: `Work/Clients` has no label
/// of its own, so it is a place all the same, until it gets one. A JMAP
/// mailbox nests by its parent, and a `/` in its name is a character.
#[tokio::test(flavor = "multi_thread")]
async fn a_gmail_label_is_in_the_label_its_name_says() {
    let world = world(None, &[]).await;
    let gmail = |id: &str, name: &str| mailbox(&format!("gmail:A:{id}"), name, "");
    let labels = [
        account("picard@tng.example"),
        gmail("Label_1", "Work"),
        gmail("Label_3", "Work/Clients/Acme"),
        mailbox("M2", "Q1/Q2", ""),
    ];
    let nested = tree(&[
        "Email Account picard@tng.example",
        "Email Label Work < picard@tng.example",
        "Email Label Clients < Work",
        "Email Label Acme < Clients",
        "Email Label Q1/Q2 < picard@tng.example",
    ]);
    assert_eq!(after(&world, &labels).await, nested);
    let held = gmail("Label_2", "Work/Clients");
    assert_eq!(after(&world, &[held]).await, nested);
}

/// Inclusion is by thread: one email in a kept label shows all of it.
#[tokio::test(flavor = "multi_thread")]
async fn only_threads_in_a_kept_label_are_shown() {
    let world = world(None, &["Fleet/Orders", "Holodek"]).await;
    let unknown = "not_found of config:only_render_labels:";
    let orders = [
        account("picard@tng.example"),
        mailbox("M1", "Fleet", ""),
        mailbox("M2", "Orders", "M1"),
        mailbox("M3", "Spam", ""),
        email("E1", "T1", 9, ""),
        email("E2", "T1", 10, ""),
        email("E3", "T2", 11, ""),
        filed("E2", "M2"),
        filed("E3", "M3"),
    ];
    let threads = |tree: BTreeSet<String>| -> Vec<String> {
        let of = |l: &String| l.strip_prefix("Email Thread ").map(|l| l[..4].to_string());
        tree.iter().filter_map(of).collect()
    };
    let shown = after(&world, &orders).await;
    assert!(shown.contains("Email E1 < S T1"), "{shown:?}");
    assert!(!shown.contains("Email E3 < S T2"), "{shown:?}");
    assert!(shown.contains("Email Label Spam < picard@tng.example"));
    assert_eq!(threads(shown), ["S T1"]);
    assert_eq!(
        world.problems().await,
        tree(&[&format!("{unknown}Holodek")])
    );

    // The label above it renamed, so that no mailbox has the path.
    let renamed = after(&world, &[mailbox("M1", "Starfleet", "")]).await;
    assert_eq!(threads(renamed), Vec::<String>::new());
    let both = [
        format!("{unknown}Holodek"),
        format!("{unknown}Fleet/Orders"),
    ];
    assert_eq!(world.problems().await, BTreeSet::from(both));

    let back = [
        mailbox("M1", "Fleet", ""),
        mailbox("M4", "Holodek", ""),
        filed("E3", "M4"),
        "DELETE FROM email_mailboxes WHERE email_id = 'E2'".into(),
    ];
    assert_eq!(threads(after(&world, &back).await), ["S T2"]);
    assert_eq!(world.problems().await, tree(&[]));
}

/// Read marks, flags and labels are rows of their own; one that moves
/// builds the email again.
#[tokio::test(flavor = "multi_thread")]
async fn an_email_shows_what_the_rows_beside_it_say() {
    let world = world(Some(OutlinkFormat::Fastmail), &[]).await;
    let rows = [
        mailbox("M1", "Inbox", ""),
        mailbox("M2", "Archive", ""),
        email("E1", "T1", 9, ""),
        email("E2", "T1", 10, ""),
        filed("E1", "M1"),
        filed("E2", "M2"),
        filed("E2", "M1"),
        read("E1", 1),
        read("E2", 0),
        keyword("E2", "$flagged"),
    ];
    after(&world, &rows).await;
    let page = world.page(&thread("T1"));
    let unread = "msg msg--email unread first-unread";
    assert_eq!(boxes(&page), ["msg msg--email", unread], "{page}");
    let label = |name: &str| format!("<span class=\"msg-label\">{name}</span>");
    let all = [label("Starred"), label("Archive"), label("Inbox")].join(" ");
    assert!(page.contains(&all), "{page}");
    // Built from the mailboxes, never from a flag.
    let link = |email| format!("https://app.fastmail.com/mail/Inbox/T1.{email}");
    assert!(page.contains(&link("E1")) && page.contains(&link("E2")));

    let moved = [
        read("E2", 1),
        "DELETE FROM email_keywords".into(),
        mailbox("M2", "Logs", ""),
    ];
    after(&world, &moved).await;
    let page = world.page(&thread("T1"));
    assert_eq!(boxes(&page), ["msg msg--email"; 2], "{page}");
    assert!(page.contains(&label("Logs")) && !page.contains(&label("Starred")));
}

/// An `.eml` the blob store has lost is said to be missing; one not fetched
/// yet the download says.
#[tokio::test(flavor = "multi_thread")]
async fn an_email_whose_bytes_are_lost_says_so() {
    let world = world(None, &[]).await;
    let lost = blake3_hex(b"Belay that.");
    let rows = [
        account("picard@tng.example"),
        email("E1", "T1", 9, ""),
        email("E2", "T1", 10, ""),
        eml("E1", &lost),
        eml("E2", &lost).replace(&format!("'{lost}'"), "NULL"),
        // It says no thread, so nothing says where it is.
        email("E3", "", 11, ""),
    ];
    let shown = after(&world, &rows).await;
    assert!(shown.contains("Email E1 < S T1") && shown.contains("Email E2 < S T1"));
    let problems = world.problems().await;
    let lost: Vec<&String> = problems
        .iter()
        .filter(|p| p.starts_with("blob_missing"))
        .collect();
    assert_eq!(lost.len(), 1, "{problems:?}");
    assert!(
        problems.contains("no_identity of emails:E3"),
        "{problems:?}"
    );
}

/// A Google Talk chat Gmail kept as an email: Gmail's `From` is the
/// other person and its `To` the account, the email has no subject,
/// and its `text/xml` part holds the chat beside an HTML copy.
const TALK: &str = "Content-Type: multipart/alternative; boundary=\"part\"\r
\r
--part\r
Content-Type: text/xml; charset=utf-8\r
\r
<con:conversation xmlns:con=\"google:archive:conversation\"><cli:message to=\"riker@tng.example\" from=\"picard@tng.example\" xmlns:cli=\"jabber:client\"><cli:body>Number One, to my ready room.</cli:body><time ms=\"1711344327900\" xmlns=\"google:timestamp\"/></cli:message><cli:message to=\"picard@tng.example/gmail.1701\" from=\"riker@tng.example\" xmlns:cli=\"jabber:client\"><cli:body>On my way.</cli:body><time ms=\"1711344337824\" xmlns=\"google:timestamp\"/></cli:message></con:conversation>\r
--part\r
Content-Type: text/html; charset=utf-8\r
\r
<SPAN><b>riker</b>: On my way.</SPAN>\r
--part--\r
";

/// Each line of it is a message of the email's thread, which is named after
/// the other person until an email that is no chat joins it.
#[tokio::test(flavor = "multi_thread")]
async fn a_google_talk_chat_is_drawn_as_its_lines() {
    let world = world(None, &[]).await;
    let talk = from("\"riker@tng.example\" <riker@tng.example>", TALK);
    let talk = world.keep(talk.as_bytes(), "message/rfc822").await;
    let untitled = |sql: String| sql.replace("'S T1'", "NULL");
    let chat = [
        account("picard@tng.example"),
        untitled(email("E1", "T1", 9, "")),
        eml("E1", &talk),
    ];
    assert_eq!(
        after(&world, &chat).await,
        tree(&[
            "Email Account picard@tng.example",
            "Email Thread riker@tng.example < picard@tng.example",
            "Email E1 < riker@tng.example",
            "Google Talk Message E1#0 < riker@tng.example",
            "Google Talk Message E1#1 < riker@tng.example",
        ])
    );
    let page = world.page(&thread("T1"));
    let at = |said: &str| page.find(said).unwrap_or_else(|| panic!("{said}: {page}"));
    assert!(at("A Google Talk chat of 2 messages.") < at("Number One, to my ready room."));
    assert!(at("Number One, to my ready room.") < at("On my way."));
    assert!(!page.contains("<b>riker</b>"), "{page}");

    let hello = says("Data <data@tng.example>", "Hello.");
    let hello = world.keep(hello.as_bytes(), "message/rfc822").await;
    let plain = [untitled(email("E2", "T1", 10, "")), eml("E2", &hello)];
    let named = after(&world, &plain).await;
    let thread = "Email Thread (no subject) < picard@tng.example";
    assert!(named.contains(thread), "{named:?}");
}

/// One payload twice, beside the text with no name and attached as `name`.
fn two_copies(in_text: &str, attached: &str, name: &str, payload: &str) -> String {
    from(
        "Q <q@tng.example>",
        &format!(
            "Content-Type: multipart/mixed; boundary=\"OUT\"\r\n\r\n\
             --OUT\r\nContent-Type: multipart/alternative; boundary=\"IN\"\r\n\r\n\
             --IN\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nYou are invited.\r\n\
             --IN\r\nContent-Type: {in_text}\r\n\r\n{payload}\r\n--IN--\r\n\
             --OUT\r\nContent-Type: {attached}; name=\"{name}\"\r\n\
             Content-Disposition: attachment; filename=\"{name}\"\r\n\r\n{payload}\r\n--OUT--\r\n"
        ),
    )
}

/// A calendar invite carries its iCalendar twice, in the text and attached.
/// It is linked once; the copy in the text was drawn as a broken image.
#[tokio::test(flavor = "multi_thread")]
async fn a_calendar_invite_is_linked_once() {
    let ics = "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nEND:VCALENDAR";
    let kind = "text/calendar; method=REQUEST; charset=utf-8";
    let invite = two_copies(kind, "application/ics", "invite.ics", ics);
    let page = page_of(&invite, OutlinkFormat::Gmail).await;
    let link = format!("[invite.ics]({})", part("E1", ics.as_bytes()));
    assert!(page.contains(&link), "{page}");
    assert_eq!(page.matches("/part/").count(), 1, "{page}");
    let gmail = "https://mail.google.com/mail/u/0/#search/rfc822msgid:E1%40tng";
    assert!(page.contains(gmail), "{page}");
}

/// An image keeps its place in the text though it is attached too: seeing it
/// is better than a second link.
#[tokio::test(flavor = "multi_thread")]
async fn an_image_that_is_also_attached_is_drawn() {
    let png = "bytes are bytes";
    let eml = two_copies("image/png", "image/png", "shot.png", png);
    let page = page_of(&eml, OutlinkFormat::Fastmail).await;
    let at = part("E1", png.as_bytes());
    assert!(page.contains(&format!("![]({at})")), "{page}");
    assert!(page.contains(&format!("[shot.png]({at})")), "{page}");
}

/// mail-parser lists a `text/plain`-only message's one part in its HTML
/// body list too (RFC 8621), and the render sent it through the HTML
/// converter: `#include <stdio.h>` lost its header, `a<b && c>d` became
/// `a**d`, `<script>` vanished, and the patch ran onto one line.
#[tokio::test(flavor = "multi_thread")]
async fn a_plain_text_email_reads_as_typed() {
    let patch = "The coil check ran first; swap them.\r\n\r\n--- a/warp.c\r\n+++ b/warp.c\r\n\
                 #include <stdio.h>\r\nif (a<b && c>d)\r\n\r\nStrip any <script> tags.\r\n";
    let typed = says("Geordi La Forge <geordi@tng.example>", patch);
    let page = page_of(&typed, OutlinkFormat::Gmail).await;
    let line = |typed: &str| {
        let at = page.lines().position(|l| l.contains(typed));
        at.unwrap_or_else(|| panic!("{typed:?} is missing: {page}"))
    };
    let lines = [
        line("--- a/warp.c"),
        line("+++ b/warp.c"),
        line("#include &lt;stdio.h&gt;"),
        line("if (a&lt;b &amp;&amp; c&gt;d)"),
        line("Strip any &lt;script&gt; tags."),
    ];
    assert!(lines.windows(2).all(|w| w[0] < w[1]), "{lines:?}: {page}");
}

/// An alternative shows its HTML; a plain part and an HTML one side by side
/// are both in each of RFC 8621's body lists, and each reads as its own kind.
#[tokio::test(flavor = "multi_thread")]
async fn each_part_reads_as_its_own_kind() {
    let both = |kind: &str| {
        let parts = format!(
            "Content-Type: multipart/{kind}; boundary=\"b\"\r\n\r\n\
             --b\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nx<y && y>z\r\n\
             --b\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p><b>Bold</b> move</p>\r\n--b--\r\n"
        );
        from("Data <data@tng.example>", &parts)
    };
    let (plain, html) = ("x&lt;y &amp;&amp; y&gt;z", "**Bold** move");
    let mixed = page_of(&both("mixed"), OutlinkFormat::Gmail).await;
    assert!(mixed.contains(plain) && mixed.contains(html), "{mixed}");
    let either = page_of(&both("alternative"), OutlinkFormat::Gmail).await;
    assert!(!either.contains(plain) && either.contains(html), "{either}");
}

/// A right-to-left override in a name showed `evil.exe` as `exe.live`. Bidi
/// overrides, embeddings and isolates are taken out; the marks (U+200E,
/// U+200F, U+061C), which reorder nothing, stay.
#[tokio::test(flavor = "multi_thread")]
async fn bidi_controls_are_dropped() {
    let world = world(None, &[]).await;
    let eml_of_it = two_copies(
        "image/png",
        "application/pdf",
        "orders\u{202E}fdp.exe",
        "%PDF",
    )
    .replace("Q <", "Q \u{202E}Continuum\u{200F} <")
    .replace("Data <", "\u{2067}Data\u{2069} <");
    let hash = world.keep(eml_of_it.as_bytes(), "message/rfc822").await;
    let titled = email("E1", "T1", 9, "").replace("S T1", "Orders \u{202E}exe.live");
    let tree = after(&world, &[titled, eml("E1", &hash)]).await;
    let page = world.page(&thread("T1"));
    let controls = ['\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}'];
    let isolates = ['\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}'];
    for text in [&page, &format!("{tree:?}")] {
        let left = text.contains(controls) || text.contains(isolates);
        assert!(!left && !text.contains("\\u{202e}"), "{text:?}");
    }
    for shown in ["Orders exe.live", "Q Continuum\u{200F}", "ordersfdp.exe"] {
        assert!(page.contains(shown), "{shown:?} is missing: {page}");
    }
}

/// One email costs what it costs, however much the account holds.
#[tokio::test(flavor = "multi_thread")]
async fn an_email_costs_the_same_in_a_larger_account() {
    let held = |i: usize| {
        let id = format!("E{i}");
        let own = [
            email(&id, &format!("T{i}"), 9, ""),
            filed(&id, "M1"),
            read(&id, 1),
        ];
        let first = [account("picard@tng.example"), mailbox("M1", "Inbox", "")];
        let first = first.into_iter().filter(|_| i == 0);
        first.chain(own).collect()
    };
    let change = [email("E-new", "T3", 10, "E3"), filed("E-new", "M1")];
    let worlds = [world(None, &[]).await, world(None, &[]).await];
    costs_the_same_in_a_larger_store(worlds, held, &change, &[]).await;
}
