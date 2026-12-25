//! A Google Chat message, the space it is in and a person's card, as the
//! shared models.

use std::collections::BTreeMap;

use datalib_contact_schema::{ContactHandle, ContactKind, NormalizedContact};
use datalib_etl_chat_common::kinds;
use datalib_etl_chat_common::mrkdwn::Dialect;
use datalib_etl_chat_common::render::RenderProfile;
use datalib_etl_chat_common::types::{
    unnamed_reactors, AuthorKind, ItemKind, NamedPerson, NormalizedAttachment, NormalizedChat,
    NormalizedChatItem, NormalizedReaction, UpstreamRef,
};
use datalib_etl_chat_common::FileKey;
use datalib_etl_contact_common::{people_node, ContactDoc, ContactRenderProfile};
use datalib_etl_google_chat::ingest::schema_raw::GoogleChatAttachmentRow;
use datalib_etl_render::blocks::{self, Block, Inline};
use datalib_handle::Handle;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::providers::Provider;
use serde_json::Value;

use crate::formatted::{self, mentioned_user};
use crate::ids;
use crate::raw::{account_of, said, Message, Person, Space};

/// Bump when what this crate writes for a document changes, so that the
/// documents already stored are rendered again.
pub const RENDER_VERSION: u32 = 8;

pub const SOURCE_LABEL: &str = "Google Chat";

pub fn profile() -> RenderProfile {
    RenderProfile {
        stamp_precision: ids::STAMP_PRECISION,
        provider: Provider::GoogleChat,
        source_label: SOURCE_LABEL.to_string(),
        chat_kind: kinds::GOOGLE_CHAT,
        message_kind: kinds::GOOGLE_CHAT_MESSAGE,
        reaction_kind: kinds::GOOGLE_CHAT_REACTION,
        chat_entity_kind: ids::KIND_SPACE,
        render_version: RENDER_VERSION,
        layout: datalib_etl_chat_common::Layout::Chat,
        remote_media: None,
    }
}

/// Where a space opens in Google Chat on the web.
fn link(space: &Space) -> Option<String> {
    let id = space.id.strip_prefix("spaces/")?;
    let kind = if space.direct { "dm" } else { "room" };
    Some(format!("https://chat.google.com/{kind}/{id}"))
}

/// A space's own node, all but what is said in it. One with no name is
/// called by its `people`.
pub fn space(source_id: &str, space: &Space, people: Vec<NamedPerson>) -> NormalizedChat {
    let names: Vec<&str> = people.iter().map(|p| p.shown.as_str()).collect();
    let called = match (&space.name, names.is_empty()) {
        (Some(name), _) => name.clone(),
        (None, false) => names.join(", "),
        (None, true) => space.id.clone(),
    };
    let mut chat = NormalizedChat::new(ids::space(source_id, &space.id), called);
    chat.kind = space.name.as_ref().map(|_| kinds::GOOGLE_CHAT_SPACE);
    chat.title = space.name.clone();
    chat.source_url = link(space);
    chat.named_after = people;
    chat
}

/// `person`, or whoever `id` is where nothing says their name.
pub fn called(id: &str, person: Person) -> NamedPerson {
    NamedPerson {
        handle: person.handle().cloned(),
        shown: person.names.into_iter().next().unwrap_or(id.to_string()),
    }
}

/// Who a space with no name is called by, in order: everyone but the
/// account, unless the account is all there is.
pub fn others(mut people: Vec<NamedPerson>, me: Option<&Handle>) -> Vec<NamedPerson> {
    let is_me = |p: &NamedPerson| me.is_some() && p.handle.as_ref() == me;
    if people.iter().any(|p| !is_me(p)) {
        people.retain(|p| !is_me(p));
    }
    people.sort_by(|a, b| a.shown.cmp(&b.shown));
    people
}

/// What a message needs of the people in it, by their `users/<id>`.
#[derive(Debug, Default)]
pub struct People {
    /// What each one's card is found by.
    pub cards: BTreeMap<String, Handle>,
    /// What each one its text shows by name is called.
    pub names: BTreeMap<String, String>,
}

impl People {
    fn handle(&self, user: &str) -> Option<Handle> {
        self.cards.get(user).cloned().or_else(|| account_of(user))
    }

    fn author(&self, m: &Message) -> (String, AuthorKind, Option<Handle>) {
        let Some(user) = m.sender() else {
            return ("Unknown".to_string(), AuthorKind::Unknown, None);
        };
        match self.cards.get(user) {
            Some(card) => (String::new(), AuthorKind::ByHandle, Some(card.clone())),
            None => (user.to_string(), AuthorKind::Named, account_of(user)),
        }
    }
}

/// A `<users/{id}>` is the person, a chip by their address or their
/// account's id; Google draws a custom emoji's `:name:` as an image this
/// source does not hold, so it stays text. The chip says their name: it may
/// be written into markdown, where whoever shows it puts none in.
impl Dialect for People {
    fn named(&self, inner: &str) -> Option<Vec<Inline>> {
        let user = mentioned_user(inner)?;
        if user == "users/all" {
            return Some(vec![blocks::name("@all".to_string())]);
        }
        let name = self.names.get(user).map_or(user, String::as_str);
        let handle = self.handle(user);
        Some(vec![blocks::person(&format!("@{name}"), handle.as_ref())])
    }

    fn text(&self, text: &str) -> Vec<Inline> {
        vec![blocks::text(text)]
    }
}

/// What `m` says; `starter` is the first message of the thread it is a
/// reply in.
pub fn item(
    source_id: &str,
    m: &Message,
    starter: Option<&Message>,
    people: &People,
) -> NormalizedChatItem {
    let node = |m: &Message| ids::message(source_id, m.name(), m.created_ms());
    let mut item = NormalizedChatItem::new(node(m), m.created_ms());
    (item.author_display, item.author_kind, item.author_handle) = people.author(m);
    if let Some(first) = starter {
        item.reply_to = Some(node(first).uuid);
        let who = match people.author(first) {
            (_, AuthorKind::ByHandle, Some(card)) => blocks::by_handle(&card),
            (shown, _, _) => blocks::name(shown),
        };
        let (before, after) = (blocks::text("In the thread "), blocks::text(" started"));
        let thread = Inline::Em(vec![before, who, after]);
        item.text = vec![Block::Para(vec![blocks::text("↪ "), thread])];
    }
    item.text.extend(body(&m.raw, people));
    item.mentions = m.mentions().filter_map(|u| people.handle(u)).collect();
    item.mentions.dedup();
    let files = m.raw.get("attachment").and_then(Value::as_array);
    item.attachments = files.into_iter().flatten().map(attachment).collect();
    if !item.attachments.is_empty() {
        item.kind = ItemKind::Attachment;
    }
    item.reactions = reactions(source_id, m);
    item
}

/// What a message says, from its `formattedText`, which says how Google
/// draws it; one without, from its plain `text`.
fn body(raw: &Value, people: &People) -> Vec<Block> {
    let Some(formatted) = said(raw, "/formattedText") else {
        return blocks::typed(raw.get("text").and_then(Value::as_str).unwrap_or(""));
    };
    let syntax = raw.get("markupSyntax").and_then(Value::as_str);
    formatted::read(&formatted, syntax, people)
}

/// One reaction for each emoji, everyone's together: Google counts who
/// reacted and names nobody.
fn reactions(source_id: &str, m: &Message) -> Vec<NormalizedReaction> {
    let listed = m
        .raw
        .get("emojiReactionSummaries")
        .and_then(Value::as_array);
    let mut out = Vec::new();
    for r in listed.into_iter().flatten() {
        let emoji = said(r, "/emoji/unicode")
            .or_else(|| said(r, "/emoji/customEmoji/emojiName"))
            .or_else(|| said(r, "/emoji/customEmoji/uid"));
        let Some(emoji) = emoji else { continue };
        let count = r.get("reactionCount").and_then(Value::as_u64).unwrap_or(1);
        let id = ids::reaction(source_id, m.name(), &emoji, m.created_ms());
        out.push(NormalizedReaction {
            reaction_uuid: id.uuid,
            reactor_handle: None,
            reactor_display: unnamed_reactors(count, false),
            reactor_kind: AuthorKind::NoAuthor,
            count: u32::try_from(count).unwrap_or(u32::MAX),
            emoji,
            image: None,
            date_ms: m.created_ms(),
            source_ref: Some(UpstreamRef::new(id.entity_kind, id.natural_key)),
        });
    }
    out
}

/// A file a person uploaded is kept, by its resource name; a Drive file
/// is a link to it.
fn attachment(file: &Value) -> NormalizedAttachment {
    let uploaded = said(file, "/attachmentDataRef/resourceName");
    let drive = said(file, "/driveDataRef/driveFileId")
        .map(|id| format!("https://drive.google.com/open?id={id}"));
    NormalizedAttachment {
        href: None,
        file_name: said(file, "/contentName"),
        mime_type: said(file, "/contentType"),
        byte_len: None,
        source_url: drive,
        ref_id: uploaded.clone(),
        key: uploaded.map(FileKey::of::<GoogleChatAttachmentRow>),
    }
}

/// The place every person's card is in.
pub fn people(source_id: &str) -> DataNodeRow {
    people_node(source_id, ids::people(source_id).uuid)
}

/// The card of `key`, the handle on that person's messages. `is_me`: it is
/// the address the account signs in as.
pub fn card(source_id: &str, key: &str, person: Person, is_me: bool) -> ContactDoc {
    let mut contact = NormalizedContact::new(source_id, key, ContactKind::Person);
    contact.names = person.names;
    contact.handles = person.handles.into_iter().map(ContactHandle::of).collect();
    contact.account = is_me;
    ContactDoc {
        differs_in: Vec::new(),
        doc_uuid: ids::user(source_id, key).uuid,
        contact,
        group_label: "People".to_string(),
        address_book: Some(people(source_id)),
        groups: Vec::new(),
        member_handles: Vec::new(),
        upstream_account: None,
        inputs: Vec::new(),
        problems: Vec::new(),
    }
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
    use datalib_etl_google_chat::ingest::schema_raw::message_key;
    use serde_json::json;

    const BRIDGE: &str = "spaces/AAAABridge";

    /// The one message a test is about, sent by Picard, who mentions Riker,
    /// whom the source has a card for, and someone it has none for.
    fn drawn(more: Value) -> NormalizedChatItem {
        let mut raw = json!({"name": "spaces/AAAABridge/messages/m1.m1",
                             "sender": {"name": "users/1701", "type": "HUMAN"}});
        let fields = raw.as_object_mut().unwrap();
        fields.extend(more.as_object().unwrap().clone());
        let m = Message::of(&message_key(BRIDGE, 1_000_000, "m1.m1"), raw).unwrap();
        let riker = "users/1702".to_string();
        let card = Handle::email("riker@enterprise.starfleet").unwrap();
        let people = People {
            cards: [(riker.clone(), card)].into(),
            names: [(riker, "William Riker".to_string())].into(),
        };
        item("src", &m, None, &people)
    }

    /// The same message in each of the syntaxes Google writes: a mention
    /// is a chip, bold is bold and a link is a link.
    #[test]
    fn formatted_text_is_drawn_as_google_draws_it() {
        let text = |syntax: &str, formatted: &str| {
            let said = json!({"markupSyntax": syntax, "formattedText": formatted});
            blocks::draw(&drawn(said).text).trim_end().to_string()
        };
        let shown = |strike: &str| {
            format!(
                "[@William Riker](mailto:riker@enterprise.starfleet \
                 \"@William Riker <riker@enterprise.starfleet>\"), **engage** {strike} \
                 [plan](https://e.test/p) and \
                 [@users/9](datalib:handle/google/id/9 \"@users/9 (google:id/9)\")."
            )
        };
        assert_eq!(
            text(
                "MARKUP_SYNTAX_CHAT",
                "<users/1702>, *engage* ~the~ <https://e.test/p|plan> and <users/9>."
            ),
            shown("<s>the</s>")
        );
        assert_eq!(
            text(
                "MARKUP_SYNTAX_MARKDOWN",
                "<chat-user data-user=\"users/1702\"></chat-user>, **engage** ~~the~~ \
                 [plan](https://e.test/p) and <chat-user data-user=\"users/9\"></chat-user>.\n"
            ),
            shown("~~the~~")
        );
    }

    #[test]
    fn reactions_are_counted_and_drive_files_are_links() {
        let item = drawn(json!({
            "text": "Look.",
            "emojiReactionSummaries": [{"emoji": {"unicode": "🖖"}, "reactionCount": 2}],
            "attachment": [
                {"contentName": "log.txt", "contentType": "text/plain",
                 "attachmentDataRef": {"resourceName": "AAAABridge/log-txt"}},
                {"contentName": "Schematics", "driveDataRef": {"driveFileId": "1Warp"}}],
        }));
        assert_eq!(item.reactions[0].reactor_display, "2 people");
        assert_eq!(item.reactions[0].count, 2);
        let [log, plans] = &item.attachments[..] else {
            panic!("{:?}", item.attachments)
        };
        assert_eq!(log.key.as_ref().unwrap().file, "AAAABridge/log-txt");
        let drive = "https://drive.google.com/open?id=1Warp";
        assert_eq!(plans.source_url.as_deref(), Some(drive));
        assert!(plans.key.is_none());
    }

    /// The name a space with no name of its own is given, for these people
    /// in it and this account.
    fn named(people: &[(&str, &str)], me: Option<&str>) -> String {
        let person = |(name, address): &(&str, &str)| NamedPerson {
            shown: name.to_string(),
            handle: Handle::email(address),
        };
        let me = me.and_then(Handle::email);
        let people = others(people.iter().map(person).collect(), me.as_ref());
        space("src", &Space::of(BRIDGE, None), people).display
    }

    const PICARD: (&str, &str) = ("Jean-Luc Picard", "picard@enterprise.starfleet");
    const RIKER: (&str, &str) = ("William Riker", "riker@enterprise.starfleet");
    const TROI: (&str, &str) = ("Deanna Troi", "troi@enterprise.starfleet");

    /// A direct message or group chat was named after everyone in it,
    /// the account included, so each of the account's direct messages
    /// carried its own name beside the other person's.
    #[test]
    fn a_space_with_no_name_leaves_the_account_out_of_its_name() {
        let me = Some(PICARD.1);
        assert_eq!(named(&[PICARD, RIKER], me), "William Riker");
        let two = named(&[PICARD, RIKER, TROI], me);
        assert_eq!(two, "Deanna Troi, William Riker");
    }

    /// With nobody else in it, or no address to know the account by, a
    /// space is named after everyone rather than after nobody.
    #[test]
    fn a_space_names_the_account_when_it_cannot_leave_it_out() {
        assert_eq!(named(&[PICARD], Some(PICARD.1)), "Jean-Luc Picard");
        let everyone = "Jean-Luc Picard, William Riker";
        assert_eq!(named(&[PICARD, RIKER], None), everyone);
    }
}
