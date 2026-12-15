//! A Google Chat space as the shared chat model: one document per space,
//! group chat or direct message, its messages in time order. A reply in
//! a thread points at the thread's first message.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::{Context, Result};
use datalib_contact_schema::{ContactHandle, ContactKind, NormalizedContact};
use datalib_etl::blob_cas::BlobBundle;
use datalib_etl::progress::Progress;
use datalib_etl_chat_common::mrkdwn::{Dialect, Named};
use datalib_etl_chat_common::render::{ChatRenderer, RenderProfile};
use datalib_etl_chat_common::types::{
    AuthorKind, ItemKind, NamedPerson, NormalizedAttachment, NormalizedChat, NormalizedChatItem,
    NormalizedDoc, NormalizedReaction, UpstreamRef,
};
use datalib_etl_chat_common::{render_paged, FileKey, Page, PageEnd, PagedChats, TextFormat};
use datalib_etl_contact_common::{people_node, ContactDoc, ContactRenderProfile};
use datalib_etl_google_chat::ingest::schema_raw::{
    GoogleChatAttachmentRow, ACCOUNT, MEMBERS, SPACES, USERS,
};
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::html::{escape_md_block, escape_md_inline, escape_name_inline};
use datalib_etl_render::indexed_markdown::WHOLE_TABLE;
use datalib_etl_render::inputs::Inputs;
use datalib_etl_render::message::chip_link;
use datalib_etl_render::pages::{PageSize, RenderUnitPages};
use datalib_handle::Handle;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::providers::Provider;
use serde_json::Value;

use crate::formatted::{mentioned_user, to_markdown};
use crate::ids;
use crate::store::{text, Conversation, Member, Message, Shared, Space, Store};

/// Bump when the rendered output changes in a way that must invalidate
/// stale documents.
pub const RENDER_VERSION: u32 = 7;

/// Spaces read at once: a busy space is a great many messages, so far
/// fewer than the shared page of render units.
const SPACES_PER_PAGE: usize = 20;

pub const SOURCE_LABEL: &str = "Google Chat";

pub fn profile() -> RenderProfile {
    RenderProfile {
        stamp_precision: ids::STAMP_PRECISION,
        provider: Provider::GoogleChat,
        source_label: SOURCE_LABEL.to_string(),
        chat_kind: datalib_etl_chat_common::kinds::GOOGLE_CHAT,
        message_kind: datalib_etl_chat_common::kinds::GOOGLE_CHAT_MESSAGE,
        reaction_kind: datalib_etl_chat_common::kinds::GOOGLE_CHAT_REACTION,
        chat_entity_kind: ids::KIND_SPACE,
        render_version: RENDER_VERSION,
        text_format: TextFormat::Markdown,
        layout: datalib_etl_chat_common::Layout::Chat,
        remote_media: None,
    }
}

/// Renders every space `store` hands out, a page at a time; `on_page` is
/// called with how each page ended before the next is read.
pub fn render_store(
    store: &Store,
    source_id: &str,
    size: PageSize,
    progress: &Progress,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
    on_page: &mut dyn FnMut(PageEnd) -> Result<()>,
) -> Result<()> {
    tracing::info!(
        source = source_id,
        spaces = store.conversations,
        cold_start = store.render.is_none(),
        "[render] google_chat dolt_diff scan"
    );
    let profile = profile();
    let mut renderer = ChatRenderer::new(
        &profile,
        source_id,
        &store.blob_step,
        store.conversations,
        progress,
        on_doc_complete,
    );
    let pages = store.pages(size.render_units.min(SPACES_PER_PAGE));
    let chats = Chats { store, source_id };
    render_paged(&chats, pages, size.bytes, &mut renderer, on_page).context("google_chat render")
}

struct Chats<'a> {
    store: &'a Store,
    source_id: &'a str,
}

impl PagedChats for Chats<'_> {
    type Conversation = Conversation;

    fn next_page(&self, pages: &mut RenderUnitPages) -> Result<Option<Page<Conversation>>> {
        self.store.next_page(pages)
    }

    fn attachment_bytes(&self, c: &Conversation) -> u64 {
        c.attachment_bytes()
    }

    fn load_blobs(&self, batch: &[&Conversation]) -> Result<Vec<Conversation>> {
        self.store.load_blobs(batch)
    }

    fn chat(&self, c: &Conversation) -> NormalizedChat {
        build_chat(&self.store.shared, c, self.source_id)
    }

    fn blobs<'c>(&self, c: &'c Conversation) -> &'c BlobBundle {
        &c.blobs
    }
}

/// Where a space opens in Google Chat on the web.
fn link(space: &Space) -> Option<String> {
    let id = space.name.strip_prefix("spaces/")?;
    let kind = if space.direct { "dm" } else { "room" };
    Some(format!("https://chat.google.com/{kind}/{id}"))
}

fn ms(created: u64) -> Option<i64> {
    i64::try_from(created / 1000).ok()
}

/// What building one space's messages looks up.
struct Building<'a> {
    source_id: &'a str,
    /// The space's members, by user name.
    members: HashMap<&'a str, &'a Member>,
    anywhere: &'a BTreeMap<String, Member>,
    users: &'a BTreeMap<String, String>,
    inputs: &'a Inputs,
    /// The first message of each thread, by the thread's name.
    starters: HashMap<&'a str, &'a Message>,
}

fn thread_of(m: &Message) -> Option<&str> {
    m.raw.pointer("/thread/name").and_then(Value::as_str)
}

fn is_reply(m: &Message) -> bool {
    m.raw.get("threadReply").and_then(Value::as_bool) == Some(true)
}

fn build_chat(shared: &Shared, c: &Conversation, source_id: &str) -> NormalizedChat {
    let space = shared.spaces.get(&c.space).cloned().unwrap_or(Space {
        name: c.space.clone(),
        ..Default::default()
    });
    let members: HashMap<&str, &Member> = shared
        .members
        .get(&c.space)
        .into_iter()
        .flatten()
        .map(|m| (m.user.as_str(), m))
        .collect();
    let mut starters: HashMap<&str, &Message> = HashMap::new();
    for m in &c.messages {
        if let Some(thread) = thread_of(m).filter(|_| !is_reply(m)) {
            starters.entry(thread).or_insert(m);
        }
    }
    let b = Building {
        source_id,
        members,
        anywhere: &shared.anywhere,
        users: &shared.users,
        inputs: &c.inputs,
        starters,
    };
    c.inputs.read(SPACES, &c.space);
    for member in b.members.values() {
        c.inputs.read(MEMBERS, &member.id);
    }
    for m in &c.messages {
        if let Some(user) = m.raw.pointer("/sender/name").and_then(Value::as_str) {
            c.inputs.read(USERS, user);
        }
    }
    let named_after = match &space.display {
        Some(_) => Vec::new(),
        None => {
            c.inputs
                .read(ACCOUNT, shared.account.as_deref().unwrap_or(WHOLE_TABLE));
            let me = shared.account.as_deref().and_then(Handle::email);
            others(b.named_after(&c.messages), me.as_ref())
        }
    };
    let display = match (&space.display, named_after.is_empty()) {
        (Some(name), _) => name.clone(),
        (None, false) => {
            let names: Vec<&str> = named_after.iter().map(|p| p.shown.as_str()).collect();
            names.join(", ")
        }
        (None, true) => c.space.clone(),
    };
    let id = ids::space(source_id, &c.space);
    NormalizedChat {
        named_after,
        id: c.space.clone(),
        containers: Vec::new(),
        filed_under: Vec::new(),
        kind: space
            .display
            .as_ref()
            .map(|_| datalib_etl_chat_common::kinds::GOOGLE_CHAT_SPACE),
        chat_uuid: id.uuid.clone(),
        display,
        title: space.display.clone(),
        author: None,
        external_id: Some(id.natural_key),
        source_url: link(&space),
        upstream_account: None,
        render_units: vec![NormalizedDoc {
            orphan_reactions: Vec::new(),
            document_uuid: id.uuid,
            source_ref: None,
            items: c.messages.iter().map(|m| b.item(m)).collect(),
        }],
        // Each member's card is under `People` ([`directory`]).
        account_handles: Vec::new(),
        inputs: c.inputs.declared(),
    }
}

/// A chat with no name is called by its other people: everyone but the
/// account, unless the account is all there is.
fn others(mut people: Vec<NamedPerson>, me: Option<&Handle>) -> Vec<NamedPerson> {
    let is_me = |p: &NamedPerson| me.is_some() && p.handle.as_ref() == me;
    if people.iter().any(|p| !is_me(p)) {
        people.retain(|p| !is_me(p));
    }
    people
}

impl Building<'_> {
    /// Who a person is: their membership's name and address where the
    /// space lists them, or another space does; else the name Google gave
    /// the sender, which for a deleted account is "Deleted User" with no
    /// address. A space that refuses its members (a direct message with a
    /// deleted account) lists nobody. The handle is the address, else the
    /// account's id.
    fn person(&self, user: &str) -> (String, Option<Handle>) {
        let member = self.members.get(user).copied().or_else(|| {
            let found = self.anywhere.get(user);
            // Not found, they may join a space later: any membership is
            // then an input.
            let row = found.map_or(WHOLE_TABLE, |m| m.id.as_str());
            self.inputs.read(MEMBERS, row);
            found
        });
        let handle = member
            .and_then(|m| m.email.as_deref())
            .and_then(Handle::email)
            .or_else(|| account(user));
        let shown = member
            .and_then(|m| m.display.clone())
            .or_else(|| self.users.get(user).cloned())
            .unwrap_or_else(|| user.to_string());
        (shown, handle)
    }

    /// The people a space with no name is named after: its members, or
    /// where it lists none (a direct message with a deleted account
    /// refuses to), whoever sent its messages.
    fn named_after(&self, messages: &[Message]) -> Vec<NamedPerson> {
        let senders = messages
            .iter()
            .filter_map(|m| m.raw.pointer("/sender/name")?.as_str());
        let users: BTreeSet<&str> = match self.members.is_empty() {
            true => senders.collect(),
            false => self.members.keys().copied().collect(),
        };
        let mut out: Vec<NamedPerson> = users
            .into_iter()
            .map(|user| {
                let (shown, handle) = self.person(user);
                NamedPerson { shown, handle }
            })
            .collect();
        out.sort_by(|a, b| a.shown.cmp(&b.shown));
        out
    }

    fn author(&self, raw: &Value) -> (String, AuthorKind, Option<Handle>) {
        match raw.pointer("/sender/name").and_then(Value::as_str) {
            Some(user) => {
                let (shown, handle) = self.person(user);
                (shown, AuthorKind::Named, handle)
            }
            None => ("Unknown".to_string(), AuthorKind::Unknown, None),
        }
    }

    fn item(&self, m: &Message) -> NormalizedChatItem {
        let raw = &m.raw;
        let name = m.name();
        let date_ms = ms(m.created);
        let id = ids::message(self.source_id, name, date_ms);
        let (author_display, author_kind, author_handle) = self.author(raw);
        let starter = thread_of(m)
            .filter(|_| is_reply(m))
            .and_then(|t| self.starters.get(t))
            .copied();
        let mut parts: Vec<String> = Vec::new();
        if let Some(first) = starter {
            let (who, _, _) = self.author(&first.raw);
            parts.push(format!(
                "↪ *In the thread {} started*",
                escape_md_inline(&who)
            ));
        }
        parts.extend(self.body(raw));
        let body = parts.join("\n\n");
        let attachments: Vec<NormalizedAttachment> = raw
            .get("attachment")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(attachment)
            .collect();
        let kind = match attachments.is_empty() {
            true => ItemKind::Text,
            false => ItemKind::Attachment,
        };
        NormalizedChatItem {
            place: None,
            message_uuid: id.uuid.clone(),
            reply_to: starter.map(|s| ids::message(self.source_id, s.name(), ms(s.created)).uuid),
            recipients: Vec::new(),
            mentions: self.mentions(raw),
            author_handle,
            author_display,
            author_kind,
            date_ms,
            // Google writes every time in UTC, naming no clock.
            date_offset_secs: None,
            text: (!body.is_empty()).then_some(body),
            kind,
            attachments,
            reactions: self.reactions(name, date_ms, raw),
            labels: Vec::new(),
            system_note: None,
            source_url: None,
            kind_label: None,
            source_ref: Some(UpstreamRef::new(id.entity_kind, id.natural_key)),
            is_aside: false,
            message_id_header: None,
            branch: Vec::new(),
            unread: false,
            replies: None,
            problems: Vec::new(),
        }
    }

    /// The message's text as markdown, from its `formattedText`, which
    /// says how Google draws it; a message without one, from its plain
    /// `text`.
    fn body(&self, raw: &Value) -> Option<String> {
        let Some(formatted) = text(raw, "/formattedText") else {
            return text(raw, "/text").map(|t| escape_md_block(&t));
        };
        let syntax = raw.get("markupSyntax").and_then(Value::as_str);
        Some(to_markdown(&formatted, syntax, self)).filter(|b| !b.is_empty())
    }

    /// The people the text mentions, where the space says who they are.
    fn mentions(&self, raw: &Value) -> Vec<Handle> {
        let listed = raw.get("annotations").and_then(Value::as_array);
        let mut out: Vec<Handle> = listed
            .into_iter()
            .flatten()
            .filter_map(|a| a.pointer("/userMention/user/name")?.as_str())
            .filter_map(|user| self.person(user).1)
            .collect();
        out.dedup();
        out
    }

    /// One reaction for each emoji, everyone's together: Google counts who
    /// reacted and names nobody.
    fn reactions(&self, name: &str, date_ms: Option<i64>, raw: &Value) -> Vec<NormalizedReaction> {
        let listed = raw.get("emojiReactionSummaries").and_then(Value::as_array);
        listed
            .into_iter()
            .flatten()
            .filter_map(|r| {
                let emoji = text(r, "/emoji/unicode")
                    .or_else(|| text(r, "/emoji/customEmoji/emojiName"))
                    .or_else(|| text(r, "/emoji/customEmoji/uid"))?;
                let count = r.get("reactionCount").and_then(Value::as_u64).unwrap_or(1);
                let id = ids::reaction(self.source_id, name, &emoji, date_ms);
                Some(NormalizedReaction {
                    reaction_uuid: id.uuid,
                    reactor_handle: None,
                    reactor_display: match count {
                        1 => "1 person".to_string(),
                        n => format!("{n} people"),
                    },
                    reactor_kind: AuthorKind::NoAuthor,
                    count: u32::try_from(count).unwrap_or(u32::MAX),
                    emoji,
                    image: None,
                    date_ms,
                    source_ref: Some(UpstreamRef::new(id.entity_kind, id.natural_key)),
                })
            })
            .collect()
    }
}

/// A `<users/{id}>` is the person, a chip by their address or their
/// account's id; Google draws a custom emoji's `:name:` as an image this
/// source does not hold, so it stays text.
impl Dialect for Building<'_> {
    fn named(&self, inner: &str) -> Option<Named> {
        let user = mentioned_user(inner)?;
        let (name, handle) = match user {
            "users/all" => ("all".to_string(), None),
            _ => self.person(user),
        };
        let shown = format!("@{name}");
        let markdown = match &handle {
            Some(handle) => chip_link(&shown, handle),
            None => escape_name_inline(&shown),
        };
        Some(Named {
            markdown,
            text: shown,
        })
    }

    fn emojize(&self, text: &str) -> String {
        text.to_string()
    }
}

/// A file a person uploaded is kept, by its resource name; a Drive file
/// is a link to it.
fn attachment(file: &Value) -> NormalizedAttachment {
    let uploaded = text(file, "/attachmentDataRef/resourceName");
    let drive = text(file, "/driveDataRef/driveFileId")
        .map(|id| format!("https://drive.google.com/open?id={id}"));
    NormalizedAttachment {
        href: None,
        file_name: text(file, "/contentName"),
        mime_type: text(file, "/contentType"),
        byte_len: None,
        source_url: drive,
        ref_id: uploaded.clone(),
        key: uploaded.map(FileKey::of::<GoogleChatAttachmentRow>),
    }
}

/// The Google account `users/<id>` names.
fn account(user: &str) -> Option<Handle> {
    Handle::google_id(user.strip_prefix("users/")?)
}

/// What the directory reads, whole.
pub const PEOPLE_READ: &[&str] = &[MEMBERS, USERS, ACCOUNT];

/// The source's `People`, and a card there for every person: each member,
/// by the names and the address their memberships give and their
/// account's id, and each sender no membership names (a deleted account,
/// an app), by the name Google gave them and their account's id. A card
/// is keyed by the person's handle on their messages, the address where
/// there is one. The card of the address the account signs in as is marked as the
/// account; one is made for it when no membership gives that address.
pub fn directory(source_id: &str, shared: &Shared) -> (Vec<DataNodeRow>, Vec<ContactDoc>) {
    let people = people_node(source_id, ids::people(source_id).uuid);
    let mut addresses: BTreeMap<&str, Handle> = BTreeMap::new();
    for member in shared.members.values().flatten() {
        if let Some(email) = member.email.as_deref().and_then(Handle::email) {
            addresses.entry(member.user.as_str()).or_insert(email);
        }
    }
    let memberships = shared
        .members
        .values()
        .flatten()
        .map(|m| (m.user.as_str(), m.display.as_ref()));
    let named: BTreeSet<&str> = memberships
        .clone()
        .filter_map(|(user, name)| name.map(|_| user))
        .collect();
    let senders = shared
        .users
        .iter()
        .filter(|(user, _)| !named.contains(user.as_str()))
        .map(|(user, name)| (user.as_str(), Some(name)));
    let mut by_key: BTreeMap<String, NormalizedContact> = BTreeMap::new();
    for (user, name) in memberships.chain(senders) {
        let handles: Vec<Handle> = addresses
            .get(user)
            .cloned()
            .into_iter()
            .chain(account(user))
            .collect();
        let Some(key) = handles.first() else {
            continue;
        };
        let contact = by_key.entry(key.as_str().to_string()).or_insert_with(|| {
            NormalizedContact::new(source_id, key.as_str(), ContactKind::Person)
        });
        for handle in handles {
            if !contact
                .handles
                .iter()
                .any(|h| h.handle.as_ref() == Some(&handle))
            {
                contact.handles.push(ContactHandle::of(handle));
            }
        }
        if let Some(name) = name {
            if !contact.names.contains(name) {
                contact.names.push(name.clone());
            }
        }
    }
    if let Some(address) = shared.account.as_deref().and_then(Handle::email) {
        let contact = by_key
            .entry(address.as_str().to_string())
            .or_insert_with(|| {
                let mut c =
                    NormalizedContact::new(source_id, address.as_str(), ContactKind::Person);
                c.handles.push(ContactHandle::of(address.clone()));
                c
            });
        contact.account = true;
    }
    let cards = by_key
        .into_values()
        .map(|contact| ContactDoc {
            doc_uuid: ids::user(source_id, &contact.key).uuid,
            contact,
            group_label: "People".to_string(),
            address_book: Some(people.clone()),
            groups: Vec::new(),
            member_handles: Vec::new(),
            upstream_account: None,
            inputs: Vec::new(),
            problems: Vec::new(),
        })
        .collect();
    (vec![people], cards)
}

pub fn people_profile() -> ContactRenderProfile {
    ContactRenderProfile {
        provider: Provider::GoogleChat,
        source_label: SOURCE_LABEL.to_string(),
        contact_kind: datalib_etl_contact_common::kinds::CONTACT,
        contact_entity_kind: ids::KIND_USER,
        render_version: RENDER_VERSION,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const BRIDGE: &str = "spaces/AAAABridge";
    const DM: &str = "spaces/YarDM0001";

    fn member(user: &str, name: &str, email: &str) -> Member {
        Member {
            id: format!("spaces/AAAA/members/{user}"),
            user: user.to_string(),
            display: Some(name.to_string()),
            email: Some(email.to_string()),
        }
    }

    fn shared() -> Shared {
        let mut s = Shared::default();
        s.spaces.insert(
            BRIDGE.into(),
            Space {
                name: BRIDGE.into(),
                display: Some("Bridge Officers".into()),
                direct: false,
            },
        );
        s.spaces.insert(
            DM.into(),
            Space {
                name: DM.into(),
                display: None,
                direct: true,
            },
        );
        s.members.insert(
            BRIDGE.into(),
            vec![
                member(
                    "users/1701",
                    "Jean-Luc Picard",
                    "picard@enterprise.starfleet",
                ),
                member("users/1702", "William Riker", "riker@enterprise.starfleet"),
            ],
        );
        s.users.insert("users/1705".into(), "Deleted User".into());
        s.index_people();
        s
    }

    /// Whether each card is the account, by its key.
    fn marked(shared: &Shared) -> Vec<(String, bool)> {
        let (_, cards) = directory("src", shared);
        cards
            .iter()
            .map(|c| (c.contact.key.clone(), c.contact.account))
            .collect()
    }

    /// The card of the address the account signs in as is the account, so
    /// `me` finds its messages; nobody else's is. With no account stored,
    /// or one latchkey names by something other than an address, no card
    /// is.
    #[test]
    fn the_accounts_card_is_marked_by_its_address() {
        let mut s = shared();
        for account in [None, Some("work")] {
            s.account = account.map(String::from);
            assert!(marked(&s).iter().all(|(_, mine)| !mine), "{account:?}");
        }
        s.account = Some("picard@enterprise.starfleet".into());
        let mine: Vec<String> = marked(&s)
            .into_iter()
            .filter(|(_, mine)| *mine)
            .map(|(key, _)| key)
            .collect();
        assert_eq!(mine, ["email:picard@enterprise.starfleet"]);
    }

    /// An address no stored membership gives, as when the account's only
    /// space refuses its members, still has its card.
    #[test]
    fn an_address_no_membership_gives_has_a_card_of_its_own() {
        let mut s = shared();
        let before = marked(&s).len();
        s.account = Some("picard@starbase.starfleet".into());
        let marks = marked(&s);
        assert_eq!(marks.len(), before + 1);
        assert!(marks.contains(&("email:picard@starbase.starfleet".to_string(), true)));
    }

    fn message(space: &str, n: u64, user: &str, text: &str, thread: &str) -> Message {
        let name = format!("{space}/messages/m{n}.m{n}");
        Message {
            key: format!("{space}#{n:020}#m{n}.m{n}"),
            created: n * 1_000_000,
            raw: json!({"name": name, "sender": {"name": user, "type": "HUMAN"}, "text": text,
                        "thread": {"name": format!("{space}/threads/{thread}")}}),
        }
    }

    fn chat(space: &str, messages: Vec<Message>) -> NormalizedChat {
        let c = Conversation {
            space: space.to_string(),
            messages,
            blobs: BlobBundle::default(),
            inputs: Inputs::default(),
        };
        build_chat(&shared(), &c, "src")
    }

    /// The name a space with no name of its own is given, with these
    /// members and this account.
    fn named(members: &[(&str, &str, &str)], account: Option<&str>) -> String {
        const GROUP: &str = "spaces/AwayTeam01";
        let mut s = shared();
        s.spaces.insert(
            GROUP.into(),
            Space {
                name: GROUP.into(),
                display: None,
                direct: members.len() == 2,
            },
        );
        s.members.insert(
            GROUP.into(),
            members
                .iter()
                .map(|(user, name, email)| member(user, name, email))
                .collect(),
        );
        s.account = account.map(String::from);
        let c = Conversation {
            space: GROUP.to_string(),
            messages: Vec::new(),
            blobs: BlobBundle::default(),
            inputs: Inputs::default(),
        };
        let chat = build_chat(&s, &c, "src");
        let read_account = chat.inputs.iter().any(|i| i.table == ACCOUNT);
        assert!(read_account, "the name depends on the account row");
        chat.display
    }

    const PICARD: (&str, &str, &str) = (
        "users/1701",
        "Jean-Luc Picard",
        "picard@enterprise.starfleet",
    );
    const RIKER: (&str, &str, &str) = ("users/1702", "William Riker", "riker@enterprise.starfleet");
    const TROI: (&str, &str, &str) = ("users/1703", "Deanna Troi", "troi@enterprise.starfleet");

    /// A direct message or group chat was named after everyone in it,
    /// the account included, so each of the account's direct messages
    /// carried its own name beside the other person's.
    #[test]
    fn a_space_with_no_name_leaves_the_account_out_of_its_name() {
        let me = Some("picard@enterprise.starfleet");
        assert_eq!(named(&[PICARD, RIKER], me), "William Riker");
        assert_eq!(
            named(&[PICARD, RIKER, TROI], me),
            "Deanna Troi, William Riker"
        );
    }

    /// With nobody else in it, or no address to know the account by, a
    /// space is named after everyone rather than after nobody.
    #[test]
    fn a_space_names_the_account_when_it_cannot_leave_it_out() {
        assert_eq!(
            named(&[PICARD], Some("picard@enterprise.starfleet")),
            "Jean-Luc Picard"
        );
        for account in [None, Some("work")] {
            assert_eq!(
                named(&[PICARD, RIKER], account),
                "Jean-Luc Picard, William Riker",
                "{account:?}"
            );
        }
    }

    #[test]
    fn a_reply_in_a_thread_points_at_its_first_message() {
        let mut reply = message(BRIDGE, 2, "users/1702", "Aye.", "t1");
        reply.raw["threadReply"] = json!(true);
        let c = chat(
            BRIDGE,
            vec![message(BRIDGE, 1, "users/1701", "Engage.", "t1"), reply],
        );
        assert_eq!(c.display, "Bridge Officers");
        let items = &c.render_units[0].items;
        assert_eq!(items[1].reply_to.as_ref(), Some(&items[0].message_uuid));
        assert!(items[1]
            .text
            .as_deref()
            .unwrap()
            .starts_with("↪ *In the thread Jean-Luc Picard started*"));
        let riker = Handle::email("riker@enterprise.starfleet");
        assert_eq!(items[1].author_handle, riker);
    }

    /// A deleted account keeps the name Google gives it, and was no
    /// handle and no card, so `from:` could not find its messages. The
    /// account's own messages there keep their address, from its
    /// membership of another space, though the space lists nobody.
    #[test]
    fn a_deleted_account_is_named_as_google_names_it_and_known_by_its_id() {
        let c = chat(
            DM,
            vec![
                message(DM, 1, "users/1705", "Drill at 0800.", "t9"),
                message(DM, 2, "users/1701", "Make it a surprise.", "t10"),
            ],
        );
        let items = &c.render_units[0].items;
        assert_eq!(items[0].author_display, "Deleted User");
        let deleted = Handle::google_id("1705");
        assert_eq!(items[0].author_handle, deleted);
        assert_eq!(items[1].author_display, "Jean-Luc Picard");
        let picard = Handle::email("picard@enterprise.starfleet");
        assert_eq!(items[1].author_handle, picard);
        assert_eq!(
            c.display, "Deleted User, Jean-Luc Picard",
            "named after who wrote in it"
        );
        let inputs: Vec<(String, String)> = c
            .inputs
            .iter()
            .filter(|i| i.table == MEMBERS)
            .map(|i| (i.table.clone(), i.id.clone()))
            .collect();
        assert_eq!(
            inputs,
            [
                (MEMBERS.to_string(), "*".to_string()),
                (
                    MEMBERS.to_string(),
                    "spaces/AAAA/members/users/1701".to_string()
                ),
            ],
            "the membership it read, and every one for the person found in none"
        );
        let (_, cards) = directory("src", &shared());
        let card = |key: &str| {
            let c = &cards.iter().find(|c| c.contact.key == key).unwrap().contact;
            let handles: Vec<String> = c
                .handles
                .iter()
                .filter_map(|h| Some(h.handle.as_ref()?.to_string()))
                .collect();
            (c.names.clone(), handles)
        };
        assert_eq!(cards.len(), 3);
        assert_eq!(
            card("email:picard@enterprise.starfleet"),
            (
                vec!["Jean-Luc Picard".to_string()],
                vec![
                    "email:picard@enterprise.starfleet".to_string(),
                    "google:id/1701".to_string()
                ]
            ),
            "a member's address and their account's id are one person"
        );
        assert_eq!(
            card("google:id/1705"),
            (
                vec!["Deleted User".to_string()],
                vec!["google:id/1705".to_string()]
            )
        );
    }

    /// A member Google gives no address for (a guest, an app) had no
    /// handle: their messages and mentions were plain names.
    #[test]
    fn a_member_without_an_address_is_known_by_their_account() {
        let mut s = shared();
        s.members.get_mut(BRIDGE).unwrap().push(Member {
            email: None,
            ..member("users/1708", "Guinan", "")
        });
        s.anywhere.clear();
        s.index_people();
        let mut m = message(BRIDGE, 1, "users/1708", "A new vintage.", "t1");
        m.raw["formattedText"] = json!("<users/1708> has a new vintage.\n");
        let c = Conversation {
            space: BRIDGE.to_string(),
            messages: vec![m],
            blobs: BlobBundle::default(),
            inputs: Inputs::default(),
        };
        let chat = build_chat(&s, &c, "src");
        let item = &chat.render_units[0].items[0];
        let guinan = Handle::google_id("1708").unwrap();
        assert_eq!(item.author_handle.as_ref(), Some(&guinan));
        assert_eq!(
            item.text.as_deref(),
            Some(
                "[@Guinan](datalib:handle/google/id/1708 \"@Guinan (google:id/1708)\") \
                 has a new vintage."
            )
        );
        let (_, cards) = directory("src", &s);
        let card = cards.iter().find(|c| c.contact.key == guinan.as_str());
        assert_eq!(card.unwrap().contact.names, ["Guinan"]);
    }

    /// An app's membership has no name; only its messages name it. Its
    /// card was titled by its account's number.
    #[test]
    fn an_app_is_named_as_its_messages_name_it() {
        let mut s = shared();
        s.members.entry(DM.into()).or_default().push(Member {
            display: None,
            email: None,
            ..member("users/1709", "", "")
        });
        s.users
            .insert("users/1709".into(), "Ship's Computer".into());
        // A member is named as their membership names them.
        s.users.insert("users/1701".into(), "Locutus".into());
        s.index_people();
        let (_, cards) = directory("src", &s);
        let names = |key: &str| {
            let card = cards.iter().find(|c| c.contact.key == key);
            card.unwrap().contact.names.clone()
        };
        assert_eq!(names("google:id/1709"), ["Ship's Computer"]);
        assert_eq!(
            names("email:picard@enterprise.starfleet"),
            ["Jean-Luc Picard"]
        );
    }

    /// The same message in each of the syntaxes Google writes: a mention
    /// is a chip, bold is bold and a link is a link.
    #[test]
    fn formatted_text_is_drawn_as_google_draws_it() {
        let drawn = |syntax: &str, formatted: &str| {
            let mut m = message(BRIDGE, 1, "users/1701", "", "t1");
            m.raw["markupSyntax"] = json!(syntax);
            m.raw["formattedText"] = json!(formatted);
            let c = chat(BRIDGE, vec![m]);
            c.render_units[0].items[0].text.clone().unwrap()
        };
        let shown = "[@William Riker](mailto:riker@enterprise.starfleet \
                     \"@William Riker <riker@enterprise.starfleet>\"), **engage** ~~the~~ \
                     [plan](https://e.test/p) and \
                     [@users/9](datalib:handle/google/id/9 \"@users/9 (google:id/9)\").";
        assert_eq!(
            drawn(
                "MARKUP_SYNTAX_CHAT",
                "<users/1702>, *engage* ~the~ <https://e.test/p|plan> and <users/9>."
            ),
            shown
        );
        assert_eq!(
            drawn(
                "MARKUP_SYNTAX_MARKDOWN",
                "<chat-user data-user=\"users/1702\"></chat-user>, **engage** ~~the~~ \
                 [plan](https://e.test/p) and <chat-user data-user=\"users/9\"></chat-user>.\n"
            ),
            shown
        );
    }

    #[test]
    fn reactions_are_counted_and_drive_files_are_links() {
        let mut m = message(BRIDGE, 1, "users/1701", "Look.", "t1");
        m.raw["emojiReactionSummaries"] = json!([{"emoji": {"unicode": "🖖"}, "reactionCount": 2}]);
        m.raw["attachment"] = json!([
            {"contentName": "log.txt", "contentType": "text/plain",
             "attachmentDataRef": {"resourceName": "AAAABridge/log-txt"}},
            {"contentName": "Schematics", "driveDataRef": {"driveFileId": "1Warp"}}]);
        let c = chat(BRIDGE, vec![m]);
        let item = &c.render_units[0].items[0];
        assert_eq!(item.reactions[0].reactor_display, "2 people");
        assert_eq!(item.reactions[0].count, 2);
        assert_eq!(
            item.attachments[0].key.as_ref().unwrap().file,
            "AAAABridge/log-txt"
        );
        assert_eq!(
            item.attachments[1].source_url.as_deref(),
            Some("https://drive.google.com/open?id=1Warp")
        );
        assert!(item.attachments[1].key.is_none());
    }
}
