//! Search, by example: a small TNG cast rendered through chat-common and
//! contact-common, how each row is filed (the snapshot), and which queries
//! find which rows (the table in the test). Read this first to learn the
//! search bar's keys; `docs/dev/contacts.md` §"Searching for a person"
//! says the rules in prose. Each row's id is a readable name where a
//! provider would mint a uuid.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use datalib_contact_schema::{ContactHandle, ContactKind, NormalizedContact};
use datalib_etl::progress::Progress;
use datalib_etl_chat_common::render::ENTITY_KIND_CONVERSATION;
use datalib_etl_chat_common::types::{
    AuthorKind, ItemKind, NamedPerson, NormalizedChat, NormalizedChatItem, NormalizedDoc,
    NormalizedReaction, Recipient, RecipientRole, UpstreamRef,
};
use datalib_etl_chat_common::{RecordStampPrecision, RenderProfile};
use datalib_etl_contact_common::{ContactDoc, ContactRenderProfile};
use datalib_etl_render::grid_index::{
    apply_nodes, apply_one, open_index, RenderedDocument, RenderedNode, WriteLock,
};
use datalib_handle::Handle;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::kinds::{Kind, NodeKey};
use datalib_schema::providers::Provider;
use datalib_schema::search_terms::SearchTermKind;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, Connection};

use super::tests::{index_over, search, search_part, uuids, Part};
use super::Index;
use datalib_sql::{test_sql, test_sql_id, Sql};

/// 2369-04-15 08:30:00 UTC.
const T0: i64 = 12602794200000;
const HOUR: i64 = 3_600_000;

fn email(addr: &str) -> Handle {
    Handle::email(addr).unwrap()
}

fn slack_user(user_id: &str) -> Handle {
    Handle::slack("T1701", user_id).unwrap()
}

fn message(uuid: &str, author: &str, handle: Handle, at: i64, text: &str) -> NormalizedChatItem {
    NormalizedChatItem {
        carries: Vec::new(),
        place: None,
        reply_to: None,
        message_uuid: uuid.into(),
        recipients: Vec::new(),
        mentions: Vec::new(),
        author_handle: Some(handle),
        author_kind: AuthorKind::Named,
        author_display: author.into(),
        date_ms: Some(at),
        date_offset_secs: None,
        text: datalib_etl_render::blocks::typed(text),
        kind: ItemKind::Text,
        attachments: Vec::new(),
        reactions: Vec::new(),
        labels: Vec::new(),
        system_note: None,
        source_url: None,
        kind_label: None,
        source_ref: None,
        is_aside: false,
        message_id_header: None,
        branch: Vec::new(),
        unread: false,
        read_with: None,
        replies: None,
        problems: Vec::new(),
    }
}

/// A chat rendered whole into one document, whose id is the chat's own.
fn chat(uuid: &str, display: &str, item: NormalizedChatItem) -> NormalizedChat {
    NormalizedChat {
        named_after: Vec::new(),
        id: uuid.into(),
        containers: Vec::new(),
        filed_under: Vec::new(),
        kind: None,
        chat_uuid: uuid.into(),
        display: display.into(),
        title: None,
        author: None,
        external_id: None,
        upstream_account: None,
        source_url: None,
        render_units: vec![NormalizedDoc {
            document_uuid: uuid.into(),
            source_ref: None,
            items: vec![item],
            orphan_reactions: Vec::new(),
        }],
        account_handles: Vec::new(),
        inputs: Vec::new(),
    }
}

fn chat_profile(
    provider: Provider,
    label: &str,
    thread: &'static str,
    message: &'static str,
    reaction: &'static str,
) -> RenderProfile {
    RenderProfile {
        provider,
        source_label: label.into(),
        chat_kind: datalib_schema::kinds::Kind::new(thread),
        message_kind: datalib_schema::kinds::Kind::new(message),
        reaction_kind: datalib_schema::kinds::Kind::new(reaction),
        chat_entity_kind: ENTITY_KIND_CONVERSATION,
        stamp_precision: RecordStampPrecision::Seconds,
        render_version: 1,
        layout: datalib_etl_chat_common::Layout::Conversation,
        remote_media: None,
    }
}

/// The id the thread's source gave it: a uuid, as a Notion page's or a
/// Claude conversation's is, written bare and in capitals as some sources
/// write one. Every spelling of it finds the thread.
const RIKER_THREAD_ID: &str = "1701D000ABCD4E00A0000000000000EF";

/// Picard's mailbox, which the email source emits once, as `account:`
/// finds it.
fn mailbox() -> DataNodeRow {
    let account = Kind::new("Email Account").found_by(NodeKey::Account);
    DataNodeRow::new("picard-mailbox", "mail", account)
        .named(Some("picard@enterprise.org".to_string()))
        .place()
}

/// Riker writes to Picard, copying Troi, in Picard's mailbox.
fn riker_email() -> NormalizedChat {
    let mut item = message(
        "riker-email",
        "William Riker",
        email("riker@enterprise.org"),
        T0,
        "Data and Worf will join the away team.",
    );
    item.recipients = vec![
        Recipient {
            role: RecipientRole::To,
            display: "Jean-Luc Picard".into(),
            handle: Some(email("picard@enterprise.org")),
            drawn: true,
        },
        Recipient {
            role: RecipientRole::Cc,
            display: "Deanna Troi".into(),
            handle: Some(email("troi@enterprise.org")),
            drawn: true,
        },
    ];
    item.labels = vec!["Inbox".into(), "Away Missions".into()];
    item.source_ref = Some(UpstreamRef::new("email", "M-ncc1701-0042"));
    let mut thread = chat("riker-thread", "Away team roster", item);
    thread.containers = vec![mailbox()];
    thread.external_id = Some(RIKER_THREAD_ID.into());
    // The mailbox is Picard's, so his address is the account's own.
    thread.account_handles = vec![Handle::email("picard@enterprise.org").unwrap()];
    thread
}

/// Picard texts from his own phone, which shows him as "Me" and names
/// no number for him.
fn picard_text() -> NormalizedChat {
    let mut item = message(
        "captain-text",
        "Me",
        email("unused@example.org"),
        T0 + 3 * HOUR,
        "Make it so.",
    );
    item.author_handle = None;
    item.author_kind = AuthorKind::Account;
    chat("text-thread", "Number One", item)
}

/// Worf asks Data, by an @-mention, for a diagnostic; Q, whom the
/// source knows by name alone, reacts.
fn worf_slack() -> NormalizedChat {
    let mut item = message(
        "worf-slack",
        "Worf",
        slack_user("U0000003"),
        T0 + HOUR,
        "@Data, run a level-one diagnostic on the warp core.",
    );
    item.mentions = vec![slack_user("U0000002")];
    item.reactions = vec![NormalizedReaction {
        count: 1,
        reaction_uuid: "q-reaction".into(),
        reactor_handle: None,
        reactor_kind: AuthorKind::Named,
        reactor_display: "Q".into(),
        emoji: "🫡".into(),
        image: None,
        date_ms: Some(T0 + 2 * HOUR),
        source_ref: None,
    }];
    chat("bridge-thread", "#bridge", item)
}

/// Worf writes to Data in a direct message, which Slack names after Data;
/// Data has not answered.
fn worf_to_data() -> NormalizedChat {
    let item = message(
        "dm-message",
        "Worf",
        slack_user("U0000003"),
        T0 + 4 * HOUR,
        "The diagnostic is overdue.",
    );
    let mut dm = chat("dm-thread", "@Data", item);
    dm.named_after = vec![NamedPerson {
        shown: "Data".into(),
        handle: Some(slack_user("U0000002")),
    }];
    dm
}

fn card(uuid: &str, kind: ContactKind, name: &str, addresses: &[&str]) -> ContactDoc {
    let mut contact = NormalizedContact::new("contacts", uuid, kind);
    contact.names = vec![name.into()];
    contact.handles = addresses
        .iter()
        .map(|a| ContactHandle::email(None, *a))
        .collect();
    ContactDoc {
        differs_in: Vec::new(),
        contact,
        doc_uuid: uuid.into(),
        group_label: "Address Book".into(),
        address_book: None,
        groups: Vec::new(),
        member_handles: Vec::new(),
        upstream_account: None,
        inputs: Vec::new(),
        problems: Vec::new(),
    }
}

/// Picard's card, with two addresses and filed in the group "Senior
/// Staff", and that group's own card.
fn cards() -> Vec<ContactDoc> {
    let mut picard = card(
        "picard-card",
        ContactKind::Person,
        "Jean-Luc Picard",
        &["picard@enterprise.org", "jean-luc@chateau-picard.example"],
    );
    picard.contact.groups = vec!["Senior Staff".into()];
    let mut staff = card(
        "senior-staff-card",
        ContactKind::Group,
        "Senior Staff",
        &["senior-staff@enterprise.org"],
    );
    let members = [
        ("Jean-Luc Picard", "picard"),
        ("William Riker", "riker"),
        ("Deanna Troi", "troi"),
    ];
    staff.contact.members = members.iter().map(|(name, _)| name.to_string()).collect();
    staff.member_handles = members
        .iter()
        .map(|(_, user)| Some(email(&format!("{user}@enterprise.org"))))
        .collect();
    vec![picard, staff]
}

/// Renders the cast and indexes it; returns each supplied term as
/// `(row, kind, value)`.
async fn render_cast(root: &Path) -> HashSet<(String, SearchTermKind, String)> {
    let docs = cast_documents();
    let supplied = docs
        .iter()
        .flat_map(|md| &md.rows)
        .flat_map(|row| {
            row.supplied_terms()
                .unwrap()
                .into_iter()
                .map(|t| (row.uuid.clone(), t.kind, t.value))
        })
        .collect();
    index(root, &docs).await;
    supplied
}

/// Commits every document to the root's grid index the way the
/// `unified_grid_and_search_index` step does.
async fn index(root: &Path, docs: &[RenderedDocument]) {
    let pool = open_index(&datalib_runtime::layout::grid_index_db(root))
        .await
        .unwrap();
    let lock = WriteLock::for_index(pool.clone());
    let mailbox = RenderedNode::new(mailbox(), Provider::Email, "Email", "accounts", 1);
    apply_nodes(&lock, &[mailbox]).await.unwrap();
    for md in docs {
        apply_one(&lock, md).await.unwrap();
    }
    datalib_etl_render::grid_index::seal(&lock).await.unwrap();
    pool.close().await;
}

fn cast_documents() -> Vec<RenderedDocument> {
    let mut docs: Vec<RenderedDocument> = Vec::new();
    let mut keep = |md: RenderedDocument| -> anyhow::Result<()> {
        docs.push(md);
        Ok(())
    };
    let none = HashMap::new();
    let progress = Progress::noop();
    datalib_etl_chat_common::render_all(
        &chat_profile(
            Provider::Email,
            "Mail",
            "Email Thread",
            "Email",
            "Mail Reaction",
        ),
        &[riker_email()],
        "mail",
        "mail/ingest",
        &none,
        &progress,
        &mut keep,
    )
    .unwrap();
    datalib_etl_chat_common::render_all(
        &chat_profile(
            Provider::Slack,
            "Slack",
            "Slack Thread",
            "Slack Message",
            "Slack Reaction",
        ),
        &[worf_slack(), worf_to_data()],
        "slack",
        "slack/ingest",
        &none,
        &progress,
        &mut keep,
    )
    .unwrap();
    datalib_etl_chat_common::render_all(
        &chat_profile(
            Provider::AppleMessages,
            "Messages",
            "Messages Chat",
            "Message",
            "Messages Reaction",
        ),
        &[picard_text()],
        "messages",
        "messages/ingest",
        &none,
        &progress,
        &mut keep,
    )
    .unwrap();
    // The real contacts source renders a person and a group under two
    // profiles that differ only in the kind.
    for (kind, doc) in ["Contact", "Contact Group"].into_iter().zip(cards()) {
        let profile = ContactRenderProfile {
            provider: Provider::Contacts,
            source_label: "Contacts".into(),
            contact_kind: datalib_schema::kinds::Kind::new(kind),
            contact_entity_kind: "contact",
            render_version: 1,
        };
        datalib_etl_contact_common::render_all(&profile, &[doc], "contacts", &progress, &mut keep)
            .unwrap();
    }

    docs
}

/// Each row's search-key columns (and the author its `from` and `author`
/// terms come from), then every search term it answers to, marked
/// `supplied` where a render handed it in and `derived` where
/// `search_terms_of` read it off the row's columns.
async fn how_it_is_filed(
    root: &Path,
    supplied: &HashSet<(String, SearchTermKind, String)>,
) -> String {
    const COLUMNS: [&str; 5] = ["kind", "email", "phone", "author", "author_handle"];
    let read_only = |path| SqliteConnectOptions::new().filename(path).read_only(true);
    let mut grid = read_only(datalib_runtime::layout::grid_index_db(root))
        .connect()
        .await
        .unwrap();
    let mut columns: BTreeMap<String, Vec<(&str, String)>> = BTreeMap::new();
    for col in COLUMNS {
        // Audited: `col` is one of the `datalib_nodes` column names above.
        let values: Vec<(String, Option<String>)> = Sql::dynamic(
            test_sql_id!(),
            format!("SELECT uuid, {col} FROM datalib_nodes"),
        )
        .query_as()
        .fetch_all(&mut grid)
        .await
        .unwrap();
        for (uuid, value) in values {
            let shown = columns.entry(uuid).or_default();
            if let Some(v) = value.filter(|v| !v.is_empty()) {
                shown.push((col, v));
            }
        }
    }
    grid.close().await.unwrap();

    let mut file = read_only(datalib_runtime::layout::grid_index_db(root))
        .connect()
        .await
        .unwrap();
    let terms: Vec<(String, i64, String)> = test_sql!(
        "SELECT r.uuid, t.kind, v.value FROM terms t \
         JOIN rows r ON r.row_id = t.row_id JOIN vals v ON v.val_id = t.val_id \
         ORDER BY r.uuid, t.kind, v.value"
    )
    .query_as()
    .fetch_all(&mut file)
    .await
    .unwrap();
    file.close().await.unwrap();

    let mut out = String::new();
    for (uuid, shown) in &columns {
        out.push_str(&format!("{uuid}\n  columns\n"));
        for (col, v) in shown {
            out.push_str(&format!("    {col:<14} {v}\n"));
        }
        out.push_str("  terms\n");
        for (_, code, value) in terms.iter().filter(|(u, _, _)| u == uuid) {
            let kind = SearchTermKind::from_code(*code).unwrap();
            let from = if supplied.contains(&(uuid.clone(), kind, value.clone())) {
                "supplied"
            } else {
                "derived"
            };
            out.push_str(&format!("    {:<10} {value:<40} {from}\n", kind.as_str()));
        }
        out.push('\n');
    }
    out
}

/// The rows a query finds, by readable id, sorted.
async fn found(s: &Index, q: &str, part: Option<Part>) -> Vec<String> {
    let r = match part {
        Some(part) => search_part(s, q, part, 0, 50).await,
        None => search(s, q, None, 50, None).await,
    };
    assert!(r.refused.is_empty() && r.errors.is_empty(), "{q}: {r:?}");
    let mut rows: Vec<String> = uuids(&r).into_iter().map(String::from).collect();
    rows.sort();
    rows
}

/// How rows are filed, and which queries find them: the rules of
/// `terms_keys.rs` and the grid's column keys, each shown on one row of
/// a small cast.
#[tokio::test]
async fn how_rows_are_filed_and_which_searches_find_them() {
    let tmp = tempfile::tempdir().unwrap();
    let supplied = render_cast(tmp.path()).await;
    let filed = how_it_is_filed(tmp.path(), &supplied).await;
    insta::with_settings!({
        description => "Each row's search-key columns (and the author its from and author \
                        terms come from), then every search term it answers to: derived from \
                        its columns by search_terms_of, or supplied by its render.",
        omit_expression => true,
    }, {
        insta::assert_snapshot!(filed);
    });
    let s = index_over(tmp.path()).await;

    // What each key finds.
    for (q, want) in [
        // from: reads the author's handle and the name they were shown
        // under. An address is a handle whether or not it says `email:`.
        ("from:riker", vec!["riker-email"]),
        ("from:riker@enterprise.org", vec!["riker-email"]),
        ("from:email:riker@enterprise.org", vec!["riker-email"]),
        // Unquoted, any part of a name or handle, not only the start of a
        // word: the start of his first name, the middle of his last, part
        // of his address. Quoted, its words in order, each whole,
        // case-blind: his last name alone finds him.
        ("from:will", vec!["riker-email"]),
        ("from:iker", vec!["riker-email"]),
        ("from:enterprise.org", vec!["riker-email"]),
        // Three characters or more are looked up by their trigrams, fewer
        // read every value; either way any part, case-blind, across the
        // `@`, `.` and `:` a word search splits at.
        ("from:ike", vec!["riker-email"]),
        ("from:ik", vec!["riker-email"]),
        ("from:RIKER", vec!["riker-email"]),
        ("from:prise.o", vec!["riker-email"]),
        ("to:icar", vec!["riker-email"]),
        ("to:ic", vec!["riker-email"]),
        ("cc:eann", vec!["riker-email"]),
        ("recipient:roi", vec!["riker-email"]),
        // Part of an id: every Slack user whose id starts so.
        (
            "with:T1701/U000000",
            vec!["bridge-thread", "dm-message", "dm-thread", "worf-slack"],
        ),
        // A chip stands for a handle or a contact, which match whole: the
        // same text that finds him as a bare word finds nobody as a handle.
        ("from:email:iker@enterprise.org", vec![]),
        ("from:iker@enterprise.org", vec![]),
        ("with:slack:T1701/U000000", vec![]),
        (r#"from:"william riker""#, vec!["riker-email"]),
        (r#"from:"Riker""#, vec!["riker-email"]),
        ("to:picard@enterprise.org", vec!["riker-email"]),
        // A name also reaches every handle a source showed under it, so a
        // role whose terms hold only handles finds a person by name.
        (r#"to:"Jean-Luc Picard""#, vec!["riker-email"]),
        ("to:jean", vec!["riker-email"]),
        // recipient: is To, Cc and Bcc.
        ("cc:troi", vec!["riker-email"]),
        ("recipient:troi", vec!["riker-email"]),
        ("mention:slack:T1701/U0000002", vec!["worf-slack"]),
        // A mention holds Data's handle alone, but the DM with him showed
        // his name, so the name reaches the mention; the "Data" written in
        // Riker's email is text, which no key reads.
        ("mention:data", vec!["worf-slack"]),
        // with: is any role on a message, taking part in a conversation
        // (on its document's own row), or who a card is about.
        (
            "with:picard",
            vec!["picard-card", "riker-email", "riker-thread"],
        ),
        (
            "with:picard@enterprise.org",
            vec!["picard-card", "riker-email", "riker-thread"],
        ),
        (
            r#"with:"Jean-Luc Picard""#,
            vec!["picard-card", "riker-email", "riker-thread"],
        ),
        ("with:troi", vec!["riker-email", "riker-thread"]),
        // The middle of a word, in the card's name and the email's To
        // handle alike.
        (
            "with:icard",
            vec!["picard-card", "riker-email", "riker-thread"],
        ),
        // Troi has no card: the email itself showed her address under
        // that name.
        (r#"with:"Deanna Troi""#, vec!["riker-email", "riker-thread"]),
        // So a document search finds the conversations someone was in,
        // whatever their role: Picard addressed, Troi copied, Data only
        // mentioned.
        (
            "is:document with:picard",
            vec!["picard-card", "riker-thread"],
        ),
        ("is:document with:troi", vec!["riker-thread"]),
        (
            "is:document with:slack:T1701/U0000002",
            vec!["bridge-thread", "dm-thread"],
        ),
        // A direct message is with whoever it is named after, though only
        // Worf wrote in it.
        (
            "with:slack:T1701/U0000002",
            vec!["bridge-thread", "dm-thread", "worf-slack"],
        ),
        // A reactor takes part too, by name where the source has no handle.
        (r#"is:document with:"Q""#, vec!["bridge-thread"]),
        // The card's second address is in its `about` terms and nowhere
        // else; the email column holds only the first.
        ("with:jean-luc@chateau-picard.example", vec!["picard-card"]),
        // A group's card is about the group: its members are not its
        // terms, so with:troi above does not find it.
        (r#"with:"Senior Staff""#, vec!["senior-staff-card"]),
        // Any person at all: every row here has one but the text chat's
        // own, whose one person is the owner, who is in every
        // conversation they wrote in and so takes part in none.
        (
            "with:*",
            vec![
                "bridge-thread",
                "captain-text",
                "dm-message",
                "dm-thread",
                "picard-card",
                "q-reaction",
                "riker-email",
                "riker-thread",
                "senior-staff-card",
                "worf-slack",
            ],
        ),
        (
            "-with:picard",
            vec![
                "bridge-thread",
                "captain-text",
                "dm-message",
                "dm-thread",
                "picard-mailbox",
                "q-reaction",
                "senior-staff-card",
                "text-thread",
                "worf-slack",
            ],
        ),
        // `me` is the owner: the "Me" a source shows them under, and each
        // handle a source says is its account's own (Picard's mailbox).
        ("from:me", vec!["captain-text"]),
        ("to:me", vec!["riker-email"]),
        (
            "with:me",
            vec!["captain-text", "picard-card", "riker-email", "riker-thread"],
        ),
        ("label:away", vec!["riker-email"]),
        (r#"label:"Away Missions""#, vec!["riker-email"]),
        (r#"label:"Away""#, vec!["riker-email"]),
        // A pasted address with no key is looked up as a handle in every
        // role: the thread finds it as a participant. The mailbox is found
        // by its name, which is the address.
        (
            "picard@enterprise.org",
            vec![
                "picard-card",
                "picard-mailbox",
                "riker-email",
                "riker-thread",
            ],
        ),
        // A column key is the whole value, never in part; `kind:` matches
        // it in any case.
        ("kind:Email", vec!["riker-email"]),
        ("kind:email", vec!["riker-email"]),
        (r#"kind:"Email Thread""#, vec!["riker-thread"]),
        // A chat is a document: `subject:` finds it by name, its rows
        // and the thread's own.
        (
            "subject:#bridge",
            vec!["bridge-thread", "q-reaction", "worf-slack"],
        ),
        (
            r#"subject:"Away team roster""#,
            vec!["riker-email", "riker-thread"],
        ),
        (
            "account:picard@enterprise.org",
            vec!["picard-mailbox", "riker-email", "riker-thread"],
        ),
        // A node, and every row under it.
        ("under:riker-thread", vec!["riker-email", "riker-thread"]),
        // A row by the id its source gave it: here an email's.
        ("id:M-ncc1701-0042", vec!["riker-email"]),
        // A uuid however it is written: Notion's links drop the dashes.
        (
            "id:1701d000-abcd-4e00-a000-0000000000ef",
            vec!["riker-thread"],
        ),
        ("id:1701d000abcd4e00a0000000000000ef", vec!["riker-thread"]),
        (
            "id:1701D000-ABCD-4E00-A000-0000000000EF",
            vec!["riker-thread"],
        ),
        ("id:1701D000abcd4E00A0000000000000ef", vec!["riker-thread"]),
        (
            "account:picard@enterprise.org -id:1701D000ABCD4E00A0000000000000EF",
            vec!["picard-mailbox", "riker-email"],
        ),
        // Keys combine with AND.
        ("with:picard kind:Email", vec!["riker-email"]),
    ] {
        assert_eq!(found(&s, q, None).await, want, "{q}");
    }

    // What finds nothing, and why.
    for q in [
        // Quoted is whole words, never part of one.
        r#"from:"iker""#,
        r#"from:"Will""#,
        // Nobody wrote a contact's card, and Picard wrote nothing here:
        // his name reaches his handles, but no row is from them.
        "from:picard",
        r#"from:"Jean-Luc Picard""#,
        // Troi was copied, not addressed.
        "to:troi",
        // A quoted label is whole words of it.
        r#"label:"Miss""#,
        // Troi's one role on the email is Cc.
        "with:troi kind:Email -cc:troi",
        // Nobody mentioned Picard, and a label is never a person.
        "mention:me",
        "label:me",
    ] {
        assert_eq!(found(&s, q, None).await, Vec::<String>::new(), "{q}");
    }

    // An id is matched whole, never in part, and one no row has finds
    // nothing.
    for q in [
        "under:riker",
        "id:ncc1701",
        "id:1701d000-abcd",
        // Only a uuid is read in another spelling; any other id is exact.
        "id:m-ncc1701-0042",
        "id:Mncc17010042",
    ] {
        assert_eq!(found(&s, q, None).await, Vec::<String>::new(), "{q}");
    }

    // A value no row holds is refused, naming the values there are.
    for q in [
        // `channel:` finds a channel's node: a chat named for one is
        // none, nor is an address book.
        "channel:#bridge",
        r#"channel:"Address Book""#,
    ] {
        let r = search(&s, q, None, 50, None).await;
        assert!(r.rows.is_empty(), "{q}: {:?}", uuids(&r));
        assert!(
            r.refused
                .iter()
                .any(|why| why.starts_with(&format!("`{q}` matches nothing"))),
            "{q}: {:?}",
            r.refused
        );
    }

    // `convo:`, `datalib_node_id:`, `datalib_document_id:`,
    // `notion_page:` and `node:` were `under:`'s old names, and `org_name:` was
    // `org:`'s; all are gone, and so are `contact:`, `email:` and
    // `phone:`, which read a card's own columns (`with:` finds a card):
    // each refused by name.
    for (q, key) in [
        ("convo:riker-thread", "`convo:`"),
        ("node:riker-thread", "`node:`"),
        ("datalib_node_id:riker-thread", "`datalib_node_id:`"),
        ("datalib_document_id:riker-thread", "`datalib_document_id:`"),
        (
            "notion_page:Away-Team-1701d000abcd4e00a0000000000000ef",
            "`notion_page:`",
        ),
        ("org_name:Enterprise", "`org_name:`"),
        ("contact:Picard", "`contact:`"),
        ("email:picard@enterprise.org", "`email:`"),
        ("phone:+12025550101", "`phone:`"),
    ] {
        let r = search(&s, q, None, 50, None).await;
        assert!(r.rows.is_empty(), "{q}: {:?}", uuids(&r));
        assert!(
            r.refused.iter().any(|why| why.contains(key)),
            "{q}: {:?}",
            r.refused
        );
    }
}

/// A result's link is its own node's name, a message's as a page's.
#[tokio::test]
async fn a_row_links_to_its_own_node() {
    let tmp = tempfile::tempdir().unwrap();
    render_cast(tmp.path()).await;
    let s = index_over(tmp.path()).await;
    let r = search(&s, "with:troi", None, 50, None).await;
    let link_of = |uuid: &str| {
        let row = r.rows.iter().find(|row| row.uuid == uuid).unwrap();
        (row.document_uuid.clone().unwrap(), row.link.clone())
    };
    let (page, link) = link_of("riker-email");
    assert_eq!(page, "riker-thread", "the email is in its thread's page");
    assert_eq!(link, Some("datalib:node/riker-email".to_string()));
    let (page, link) = link_of("riker-thread");
    assert_eq!(page, "riker-thread", "the thread is its own page");
    assert_eq!(link, Some("datalib:node/riker-thread".to_string()));
}

/// Picard's number as each kind of source hands it over, each in its own
/// spelling: a text from him, a WhatsApp message to him, and his card; and
/// a second card that writes it the way it is dialled at home.
fn one_number_in_every_source() -> Vec<RenderedDocument> {
    let mut docs: Vec<RenderedDocument> = Vec::new();
    let mut keep = |md: RenderedDocument| -> anyhow::Result<()> {
        docs.push(md);
        Ok(())
    };
    let none = HashMap::new();
    let progress = Progress::noop();

    let text = message(
        "his-text",
        "Jean-Luc Picard",
        Handle::tel("+1 (202) 555-0101").unwrap(),
        T0,
        "Make it so.",
    );
    datalib_etl_chat_common::render_all(
        &chat_profile(
            Provider::SmsBackupRestore,
            "Texts",
            "SMS Thread",
            "SMS",
            "Texts Reaction",
        ),
        &[chat("text-thread", "Jean-Luc Picard", text)],
        "texts",
        "texts/ingest",
        &none,
        &progress,
        &mut keep,
    )
    .unwrap();

    let mut to_him = message(
        "to-him",
        "Will Riker",
        Handle::whatsapp_jid("17015550101@s.whatsapp.net").unwrap(),
        T0 + HOUR,
        "Aye, sir.",
    );
    to_him.recipients = vec![Recipient {
        role: RecipientRole::To,
        display: "Jean-Luc Picard".into(),
        handle: Handle::whatsapp_jid("12025550101@s.whatsapp.net"),
        drawn: true,
    }];
    datalib_etl_chat_common::render_all(
        &chat_profile(
            Provider::Whatsapp,
            "WhatsApp",
            "WhatsApp Chat",
            "WhatsApp",
            "WhatsApp Reaction",
        ),
        &[chat("whatsapp-thread", "Jean-Luc Picard", to_him)],
        "whatsapp",
        "whatsapp/ingest",
        &none,
        &progress,
        &mut keep,
    )
    .unwrap();

    let mut full = card("his-card", ContactKind::Person, "Jean-Luc Picard", &[]);
    full.contact.handles = vec![ContactHandle::phone(None, "tel:+1-202-555-0101;ext=1")];
    let mut home = card("home-card", ContactKind::Person, "Uncle Jean-Luc", &[]);
    home.contact.handles = vec![ContactHandle::phone(None, "(202) 555-0101")];
    let profile = ContactRenderProfile {
        provider: Provider::Contacts,
        source_label: "Contacts".into(),
        contact_kind: datalib_schema::kinds::Kind::new("Contact"),
        contact_entity_kind: "contact",
        render_version: 1,
    };
    datalib_etl_contact_common::render_all(
        &profile,
        &[full, home],
        "contacts",
        &progress,
        &mut keep,
    )
    .unwrap();
    docs
}

/// However a number is written, by a source or in the search box, it is
/// one number: `from:`, `to:` and `with:` find the same rows.
#[tokio::test]
async fn a_number_is_found_however_it_is_written() {
    let tmp = tempfile::tempdir().unwrap();
    index(tmp.path(), &one_number_in_every_source()).await;
    let s = index_over(tmp.path()).await;
    for written in [
        "+12025550101",
        "+1-202-555-0101",
        "+1.202.555.0101",
        "+1 (202) 555-0101",
        "+1\u{a0}202\u{a0}555\u{2011}0101",
        "tel:+12025550101",
        "tel:+1-202-555-0101",
        "(202) 555-0101",
        "202-555-0101",
        "2025550101",
        "1-202-555-0101",
        "001 202 555 0101",
    ] {
        for (key, want) in [
            ("from", vec!["his-text"]),
            ("to", vec!["to-him"]),
            (
                "with",
                vec![
                    "his-card",
                    "his-text",
                    "home-card",
                    "text-thread",
                    "to-him",
                    "whatsapp-thread",
                ],
            ),
        ] {
            for q in [
                datalib_query::term(key, written, false),
                datalib_query::exact_term(key, written, false),
            ] {
                assert_eq!(found(&s, &q, None).await, want, "{q}");
            }
        }
    }
    // Less than a whole number finds whatever ends in it: Riker's WhatsApp
    // number ends in the same seven digits.
    assert_eq!(
        found(&s, "from:555-0101", None).await,
        ["his-text", "to-him"]
    );
    // Another country's number with the same digits is not his, but may be
    // whoever the second card means, which does not say.
    assert_eq!(found(&s, "with:+442025550101", None).await, ["home-card"]);
    for q in [
        // Another number.
        r#"from:"+1 (202) 555-0102""#,
        r#"with:"(202) 555-0102""#,
        // The same seven digits under another area code.
        r#"to:"(701) 555-0101""#,
    ] {
        assert_eq!(found(&s, q, None).await, Vec::<String>::new(), "{q}");
    }

    // An id is matched whole, never in part, and one no row has finds
    // nothing.
    for q in [
        "under:riker",
        "id:ncc1701",
        "id:1701d000-abcd",
        // Only a uuid is read in another spelling; any other id is exact.
        "id:m-ncc1701-0042",
        "id:Mncc17010042",
    ] {
        assert_eq!(found(&s, q, None).await, Vec::<String>::new(), "{q}");
    }

    // A value no row holds is refused, naming the values there are.
    for q in [
        // `channel:` finds a channel's node: a chat named for one is
        // none, nor is an address book.
        "channel:#bridge",
        r#"channel:"Address Book""#,
    ] {
        let r = search(&s, q, None, 50, None).await;
        assert!(r.rows.is_empty(), "{q}: {:?}", uuids(&r));
        assert!(
            r.refused
                .iter()
                .any(|why| why.starts_with(&format!("`{q}` matches nothing"))),
            "{q}: {:?}",
            r.refused
        );
    }
}
