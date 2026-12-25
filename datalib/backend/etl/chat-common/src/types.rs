//! Normalized chat types. Each provider populates these from its own
//! row model before handing off to [`crate::render::render_all`].

use datalib_etl_render::blocks::Block;
use datalib_etl_render::inputs::Input;
use datalib_id::Identity;
use datalib_schema::problems::{Problem, Reason};
use datalib_schema::sections::ReadWith;
use serde::Serialize;

/// What kind of item this is. Collapses each provider's richer event
/// taxonomy into the three kinds the renderer knows how to lay out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ItemKind {
    Text,
    Attachment,
    System,
}

/// A single attachment on an item. Multiple attachments per item are
/// allowed (albums, multi-file messages).
#[derive(Debug, Clone, Serialize)]
pub struct NormalizedAttachment {
    /// Where the markdown link / `<img src=…>` points. The renderer sets
    /// it: an attachment with a [`key`](Self::key) gets its key address,
    /// and one without gets its bytes' address from the bundle
    /// (`/data/<group>/<function>/blob/<hash>`, or `…/part/<hash>` for a
    /// part of a stored email).
    pub href: Option<String>,
    /// User-visible label (file name, image alt text). Falls back to
    /// the last segment of `href` when missing.
    pub file_name: Option<String>,
    /// MIME type if known. Used to decide `<img>` vs link-with-icon
    /// in the markdown body.
    pub mime_type: Option<String>,
    /// Byte length if known. Surfaced in the markdown as a human-
    /// readable size.
    pub byte_len: Option<i64>,
    /// Provider's source URL (e.g. WhatsApp's `direct_path`, Beeper's
    /// `source_url`). Surfaced when `href` is missing so a reader
    /// can still trace where the bytes were supposed to come from.
    pub source_url: Option<String>,
    /// The id the provider hands its per-chat `BlobBundle` for this
    /// attachment's bytes. The bundle says whether the blob store lost
    /// them, and, for an attachment with no `key`, where they are.
    pub ref_id: Option<String>,
    /// The CAS edge the download keeps for this file. The document names
    /// the file by it, held or not, so the page stays the same when the
    /// bytes land.
    pub key: Option<FileKey>,
}

/// A file's key: the edge table the download records it in, and the
/// value of that table's ref column, the source's own id for the file.
/// Written as `datalib_blob_store::ref_address`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileKey {
    pub edge: &'static str,
    pub file: String,
}

impl FileKey {
    /// `file`'s key in `E`'s edge table.
    pub fn of<E: datalib_etl::blob_cas::CasEdgeRow>(file: impl Into<String>) -> Self {
        Self {
            edge: E::TABLE,
            file: file.into(),
        }
    }
}

impl NormalizedAttachment {
    pub fn is_image(&self) -> bool {
        self.mime_type
            .as_deref()
            .is_some_and(|m| m.starts_with("image/"))
    }
}

/// Whom an item's author label, or a reaction's reactor label, names. A
/// provider shows a stand-in where it has no person to show; a stand-in
/// is drawn like a name but is not one, so it is never a participant.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub enum AuthorKind {
    /// Whoever the label names: a person, an assistant, a tool.
    #[default]
    Named,
    /// Whoever the handle names. The record gives no name, and neither
    /// does the label, which is empty: the source keeps a card for the
    /// person, keyed by the handle, and whoever shows the item reads the
    /// name there.
    ByHandle,
    /// The account itself, under a stand-in such as "Me" or "User".
    Account,
    /// Someone the source does not name, under a stand-in such as
    /// "Unknown".
    Unknown,
    /// No one: the label says what the section is ("Description", a
    /// file's name) or how many reacted ("3 people"). Drawn where an
    /// author would be, and never written as a row's `author`.
    NoAuthor,
}

/// One reaction (emoji + reactor) on an item.
#[derive(Debug, Clone, Serialize)]
pub struct NormalizedReaction {
    /// Stable per-reaction UUID minted by the provider. Used as the
    /// anchor on the reaction's rendered span and as the PK of its
    /// own datalib_node.
    pub reaction_uuid: String,
    /// Who reacted, as an identifier a contact can be linked to; `None`
    /// where the provider has none for them, or the reactor is the
    /// account itself. Not written into the bullet by the provider:
    /// chat-common draws the reactor from it.
    pub reactor_handle: Option<datalib_handle::Handle>,
    /// Human-readable label for the reactor ("Me" / "Will Riker" / …).
    pub reactor_display: String,
    /// Whether `reactor_display` names the reactor or stands in for them.
    pub reactor_kind: AuthorKind,
    /// How many reacted: one, or the source's count where it names nobody
    /// and `reactor_display` says so ("3 people").
    pub count: u32,
    /// The emoji or short string (`🫡`, `🔥`, …).
    pub emoji: String,
    /// The address of the picture the emoji is, in the source's own blob
    /// store, where it is one (a Slack workspace's own emoji); `emoji`
    /// then names it (`:party-parrot:`).
    pub image: Option<String>,
    /// Unix milliseconds when the reaction was sent, or `None` when
    /// upstream gave none. Used for the reaction row's `created_at` — see [`NormalizedChatItem::date_ms`]
    /// for why this is an `Option` and what `None` costs downstream.
    pub date_ms: Option<i64>,
    /// What this reaction is upstream, for its datalib_node's backpointer
    /// columns. Every provider sets it; a `None` row cannot be taken
    /// back upstream and fails the fixture's round-trip check.
    pub source_ref: Option<UpstreamRef>,
}

/// What to call `n` who reacted and whom the source does not name, after
/// those it does, if there are any.
pub fn unnamed_reactors(n: u64, after_others: bool) -> String {
    match (n, after_others) {
        (1, true) => "1 other".to_string(),
        (n, true) => format!("{n} others"),
        (1, false) => "1 person".to_string(),
        (n, false) => format!("{n} people"),
    }
}

/// Someone a chat with no title of its own is named after.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NamedPerson {
    /// As the source showed them in the chat's name.
    pub shown: String,
    pub handle: Option<datalib_handle::Handle>,
}

/// Someone an item was addressed to.
#[derive(Debug, Clone, Serialize)]
pub struct Recipient {
    pub role: RecipientRole,
    /// As the source showed them: a display name, else the address.
    pub display: String,
    pub handle: Option<datalib_handle::Handle>,
    /// Whether the message's recipients line names them. False where the
    /// conversation already says who (an SMS thread's other side), so
    /// every message would repeat it; searched and counted either way.
    pub drawn: bool,
}

impl Recipient {
    /// The account, as the recipient of a message someone else sent in a
    /// source that shows its owner as "Me" (a phone's backup): it reached
    /// them, though the source records no recipient, so `to:me` finds
    /// it. Not drawn, or every message would say "to Me".
    pub fn the_account() -> Self {
        Recipient {
            role: RecipientRole::To,
            display: "Me".to_string(),
            handle: Some(datalib_handle::Handle::me()),
            drawn: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum RecipientRole {
    To,
    Cc,
    /// Only the sender's own copy of an email names them.
    Bcc,
}

impl RecipientRole {
    /// As the recipients line shows it.
    pub fn label(self) -> &'static str {
        match self {
            Self::To => "To",
            Self::Cc => "Cc",
            Self::Bcc => "Bcc",
        }
    }
}

/// One item in a chat doc — text message, attachment-bearing message,
/// or system event. The renderer chooses layout based on
/// `kind` and `attachments`.
#[derive(Debug, Clone, Serialize)]
pub struct NormalizedChatItem {
    /// Stable per-item UUID minted by the provider. Used as the section
    /// anchor (`id="m-{uuid}"`) and the message-level datalib_node PK.
    pub message_uuid: String,
    /// The item this one answers, where the source says (a quote-reply,
    /// an email's `In-Reply-To`): its `message_uuid`. Stored as a reply
    /// edge when that item is in the same document.
    pub reply_to: Option<String>,
    /// Who it was addressed to, where the source says: an email's To, Cc
    /// and Bcc, the number a text was sent to. Empty for a chat, whose
    /// members are the conversation's.
    pub recipients: Vec<Recipient>,
    /// Who the text names where the source marks a name up as a person
    /// (Slack's `<@U…>`, a Signal mention), never a name or address
    /// merely written in it: quoted replies repeat those. Searched as
    /// `mention` terms.
    pub mentions: Vec<datalib_handle::Handle>,
    /// Who said it, as an identifier a contact can be linked to — an
    /// email address, a phone number, a Slack user. `None` where the
    /// provider has no such identifier for the author (yet), or the
    /// author is the account itself.
    pub author_handle: Option<datalib_handle::Handle>,
    /// Pre-resolved author label ("Me", "Will Riker", "+12025550123"). The
    /// provider owns the outgoing/incoming rule and any name lookup.
    pub author_display: String,
    /// Whether `author_display` names the author or stands in for the
    /// account or for an author the source does not name.
    pub author_kind: AuthorKind,
    /// Unix milliseconds for the item's effective timestamp, or `None`
    /// when this item has no timestamp at all.
    pub date_ms: Option<i64>,
    /// The offset the source wrote `date_ms` in, in seconds east of UTC:
    /// an email's `Date`, a Takeout chat's zone. `None` where the source
    /// names an instant with no clock of its own (a Unix stamp, a Slack
    /// `ts`); the header and the row's `created_at` are then UTC.
    pub date_offset_secs: Option<i32>,
    /// What the item says, in the form its text came in
    /// (`datalib_etl_render::blocks`): typed text, someone's markdown, or
    /// blocks the provider built. Text items always carry this; attachment
    /// items use it as the caption. A system item with no `system_note` is
    /// drawn as its one line: one paragraph, where the line names someone
    /// by their chip.
    pub text: Vec<Block>,
    pub kind: ItemKind,
    pub attachments: Vec<NormalizedAttachment>,
    /// Files its text links and `attachments` does not list, an email's
    /// parts, as its bundle names them.
    pub carries: Vec<String>,
    pub reactions: Vec<NormalizedReaction>,
    /// Where the item is filed upstream — an email's mailboxes and
    /// labels, a Google Chat message's star. Drawn in the header after the
    /// time, one label chip each; not part of the item's grid text, which is what it
    /// says.
    pub labels: Vec<String>,
    /// Free-form note rendered in italics under the body. Used today
    /// only for system events ("Worf joined", "ephemeral disappearing
    /// messages enabled", …); empty for everything else.
    pub system_note: Option<String>,
    /// Optional public URL for this individual message (Slack message
    /// permalink, …). Surfaced as a `↗` link in the message header and
    /// as the message-level datalib_node's `source_url`. Takes precedence
    /// over an attachment-derived URL. `None` for providers with no
    /// per-message URL — the default for anything that doesn't set it.
    pub source_url: Option<String>,
    /// Optional override for this item's datalib_node `kind`. Lets a provider
    /// distinguish per-message roles ("User Input", "LLM Response",
    /// "LLM Thinking", "Tool Call") instead of the single
    /// `RenderProfile::message_kind`. `None` → use `message_kind` — the
    /// default for anything that doesn't set it. Grid-only; doesn't change
    /// the markdown layout.
    pub kind_label: Option<datalib_schema::kinds::Kind>,
    /// What this item is upstream, for the message-level datalib_node's
    /// backpointer columns. Every provider sets it; a `None` row cannot
    /// be taken back upstream and fails the fixture's round-trip check.
    pub source_ref: Option<UpstreamRef>,
    /// Machinery rather than conversation — an assistant's tool calls
    /// and their results. The renderer folds each *run* of adjacent
    /// asides into one `<details>`, collapsed by default, so a
    /// transcript reads as what was said with the plumbing tucked
    /// away. `false` for anything a person or an assistant actually
    /// said, which is the default for every provider that doesn't set
    /// it. An aside still gets its own anchor and its own datalib_node, but
    /// is left out of its document row's text.
    pub is_aside: bool,
    /// The id its sender stamped on it, where it has one: an email's
    /// `Message-ID`, without its angle brackets. Kept as a `message_id`
    /// term on its row, which `id:` matches beside the row's own
    /// upstream id. `None` for every other source.
    pub message_id_header: Option<String>,
    /// The branches this item sits in when the conversation was edited
    /// or regenerated, outermost first (`branches::reading_order`):
    /// empty on the branch the account last saw. The renderer folds each
    /// run of items on another branch into a collapsed `<details>`; like
    /// an aside, such an item keeps its anchor and datalib_node and is left
    /// out of its document row's text.
    pub branch: Vec<String>,
    /// Upstream says of this item that the account has not read it, as a
    /// mail without `$seen` does. `false` covers both "read" and "the
    /// provider cannot tell". An unread item's box has the class `unread`,
    /// and a document's first `first-unread`, which the UI draws a "New"
    /// line above.
    pub unread: bool,
    /// Whose mark of how far the account has read covers this item, where
    /// upstream keeps one for a conversation. The mark itself goes on that
    /// node (`NodeParts::read_through`), so a message is not built again
    /// when the account reads it. `None` for the account's own.
    pub read_with: Option<ReadWith>,
    /// How many replies upstream says the thread this item heads has (a
    /// Slack thread root), so that a reader can tell "no replies" from
    /// "replies not mirrored yet". `None` for an item that heads no
    /// thread, and for every provider without such a count.
    pub replies: Option<u64>,
    /// A place the item shares (a pinned location, a live location), drawn
    /// after its text as a `geo:` link and kept on its row, so the map and
    /// `near:` find it. `None` for an item that shares none.
    pub place: Option<SharedPlace>,
    /// What the provider could not do with this item while normalizing
    /// it — a stamp upstream sent that would not parse, a field left
    /// empty for want of a shape. Each becomes a `problems` row on the
    /// document, keyed to this item, when the nodes are built. See
    /// [`crate::own_stamp_ms`] for the common case.
    pub problems: Vec<Problem>,
}

impl NormalizedChatItem {
    /// The record `id` names, saying nothing and by no one: a source sets
    /// what its record gives.
    pub fn new(id: Identity, date_ms: Option<i64>) -> Self {
        NormalizedChatItem {
            message_uuid: id.uuid,
            source_ref: Some(UpstreamRef::new(id.entity_kind, id.natural_key)),
            date_ms,
            date_offset_secs: None,
            reply_to: None,
            recipients: Vec::new(),
            mentions: Vec::new(),
            author_handle: None,
            author_display: String::new(),
            author_kind: AuthorKind::Unknown,
            text: Vec::new(),
            kind: ItemKind::Text,
            attachments: Vec::new(),
            carries: Vec::new(),
            reactions: Vec::new(),
            labels: Vec::new(),
            system_note: None,
            source_url: None,
            kind_label: None,
            is_aside: false,
            message_id_header: None,
            branch: Vec::new(),
            unread: false,
            read_with: None,
            replies: None,
            place: None,
            problems: Vec::new(),
        }
    }

    /// One of the things a conversation's `item_count` counts: what a
    /// person or an assistant said. A tool call, its result and a
    /// system note are in the transcript but are not messages.
    pub fn is_message(&self) -> bool {
        !self.is_aside && !matches!(self.kind, ItemKind::System)
    }
}

/// A place a message shares, where its source says.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SharedPlace {
    /// What the source calls it (a place's name and address), if anything.
    pub name: Option<String>,
    pub lat: f64,
    pub lon: f64,
    /// A live location, at where its sharing ended where the source
    /// keeps that, else where it began.
    pub live: bool,
}

/// A record's own stamp, or `None` — with the difference between the
/// two kinds of `None` recorded. Upstream sending nothing is an
/// absence and says nothing; upstream sending something we could not
/// read is a coercion failure, and goes into `problems` so the row's
/// empty time is never mistaken for a record that had none. Callers
/// apply their own fallback (the previous item's stamp, say) to the
/// result.
pub fn own_stamp_ms(
    raw: Option<&str>,
    field: &str,
    parse: impl Fn(&str) -> Option<i64>,
    problems: &mut Vec<Problem>,
) -> Option<i64> {
    let raw = raw.filter(|s| !s.trim().is_empty())?;
    let ms = parse(raw);
    if ms.is_none() {
        problems.push(Problem::field(field, Reason::CoercionFailed, raw));
    }
    ms
}

/// The upstream's own identity for one chat item, carried through to
/// the message-level datalib_node's `upstream_id` /
/// `upstream_entity_kind`.
#[derive(Debug, Clone, Serialize)]
pub struct UpstreamRef {
    /// The upstream's identifier for this item, within the chat's
    /// scope — an Anthropic `message_uuid`, a Slack `ts`, a JMAP
    /// `email_id`. The `natural_key` fed to `datalib_id::entity_id`.
    pub native_id: String,
    /// The `entity_kind` component of the same recipe, in the
    /// upstream's vocabulary (`"message"`, `"tool_use"`,
    /// `"thinking_block"`). Distinct from `kind_label`, which is a
    /// display string for the grid's Kind column: that one may be
    /// reworded freely, this one may not, because `uuid` derives from
    /// it.
    pub entity_kind: String,
}

impl UpstreamRef {
    /// Build from an ids-module `Identity`'s own `entity_kind` and
    /// `natural_key` — never from the expression that was *passed* to
    /// the id function.
    pub fn new(entity_kind: impl Into<String>, native_id: impl Into<String>) -> Self {
        Self {
            native_id: native_id.into(),
            entity_kind: entity_kind.into(),
        }
    }
}

/// Reactions to a message the mirror does not have.
///
/// The target event is not in the store at all, because it was never
/// downloaded or it belongs to another conversation. The renderer lists those at the end rather than
/// dropping a real event with nothing to say it happened.
#[derive(Debug, Clone, Serialize)]
pub struct OrphanReactions {
    /// The node that stands for the message being reacted to, minted by
    /// the provider: its body says it is not here, and its reactions sit
    /// under it.
    pub target_uuid: String,
    /// The upstream's id for the message being reacted to. Shown as-is:
    /// there is nothing to link it to.
    pub target_native_id: String,
    pub reactions: Vec<NormalizedReaction>,
}

/// One rendered document of a chat: the whole chat, or a part of it
/// that is a document of its own.
#[derive(Debug, Clone, Serialize)]
pub struct NormalizedDoc {
    /// The chat's own uuid for the whole chat.
    pub document_uuid: String,
    /// What this document is upstream, for the document row's backpointer
    /// columns, when it is not simply the chat: a subagent's transcript. `None` means the row
    /// takes the chat's (`external_id`, `RenderProfile::chat_entity_kind`).
    pub source_ref: Option<UpstreamRef>,
    pub items: Vec<NormalizedChatItem>,
    /// Empty unless a reaction's target is not in the store.
    pub orphan_reactions: Vec<OrphanReactions>,
}

impl NormalizedChat {
    /// The conversation `id` names, under nothing, called `display`: a
    /// source sets what else its record gives.
    pub fn new(id: Identity, display: String) -> Self {
        NormalizedChat {
            id: id.natural_key.clone(),
            chat_uuid: id.uuid,
            external_id: Some(id.natural_key),
            display,
            kind: None,
            containers: Vec::new(),
            filed_under: Vec::new(),
            title: None,
            author: None,
            upstream_account: None,
            source_url: None,
            render_units: Vec::new(),
            named_after: Vec::new(),
            account_handles: Vec::new(),
            inputs: Vec::new(),
        }
    }
}

/// A complete chat as exposed to chat-common's renderer.
#[derive(Debug, Clone, Serialize)]
pub struct NormalizedChat {
    /// The chat's key in the provider's raw store, as its diff names it:
    /// the render unit the chat is declared under, which the driver hands
    /// back when something the chat read changed. Unique among the render
    /// units of the source's store.
    pub id: String,
    /// Stable per-chat UUID minted by the provider. Same value across
    /// every render unit of this chat.
    pub chat_uuid: String,
    /// Its documents' kind, where it is not `RenderProfile::chat_kind`: a
    /// named Google Chat space, which `channel:` finds, beside the direct
    /// messages and group chats it does not. `None` → `chat_kind`.
    pub kind: Option<datalib_schema::kinds::Kind>,
    /// The nodes above the chat, top first: a Slack thread's workspace and
    /// channel. They only say where the chat sits; the source emits each
    /// on its own (`RenderCtx::emit_node`). Empty for a chat with nothing
    /// above it.
    pub containers: Vec<datalib_schema::data_nodes::DataNodeRow>,
    /// What the chat is filed under besides its containers: an email
    /// thread's labels. Each is a path of containers, top first (a nested
    /// label's parents, then the label); the chat is filed under the last.
    /// The source emits each on its own, as above.
    pub filed_under: Vec<Vec<datalib_schema::data_nodes::DataNodeRow>>,
    /// Human-readable label that goes into the chat-level datalib_node's
    /// `name` (and the page title when `title` is unset).
    /// E.g. "Will Riker" or "Bridge Crew".
    pub display: String,
    /// Optional first-class page title (the `<h1>`). When set, it
    /// replaces the derived `"{source_label} · {display}"` heading —
    /// e.g. Slack's "#channel: <root snippet>". `name`
    /// still comes from `display`. `None` falls back to the derived
    /// heading — the default for anything that doesn't set it.
    pub title: Option<String>,
    /// Who the page is by, where it has a single author (a Claude
    /// project's creator). Surfaced in the chat-level datalib_node's
    /// `author`, which is otherwise null — a chat's authors are on its
    /// items.
    pub author: Option<String>,
    /// Upstream id used by the source app (matrix room id, WhatsApp
    /// JID, Anthropic conversation UUID, Slack
    /// `{channel_id}:{thread_ts}`). Goes into the chat-level datalib_node's
    /// `upstream_id` column and the .md frontmatter.
    pub external_id: Option<String>,
    /// The upstream account every row in this chat was minted under —
    /// the exact provider-issued string fed to `datalib_id::entity_id`
    /// as `account`, stamped into `datalib_nodes.upstream_account`. `None`
    /// when the upstream names no account on the record.
    pub upstream_account: Option<String>,
    /// Optional public URL for the conversation's source artifact (a
    /// LinkedIn post, a Slack thread permalink, …). Surfaced as the `↗`
    /// link in the page title and the chat-level datalib_node's `source_url`.
    /// `None` for backup-based providers with no public per-chat URL —
    /// the default for anything that doesn't set it.
    pub source_url: Option<String>,
    /// Its documents: one for most chats.
    pub render_units: Vec<NormalizedDoc>,
    /// Who `display` names, when the chat has no title of its own and is
    /// called by its people instead: a direct message's other party, a
    /// group's members. Empty for a chat with a title. Each document's own
    /// row carries them as `subject` terms, and the grid's Subject cell
    /// draws them as chips in place of the name.
    pub named_after: Vec<NamedPerson>,
    /// The handles the account holding this chat goes by: its address,
    /// and `me:self` where the source shows the owner as "Me". Each
    /// document's own row names them (`PersonRole::Account`), which is
    /// how search reads them as `me`. Empty where the source does not
    /// know them.
    #[serde(skip)]
    pub account_handles: Vec<datalib_handle::Handle>,
    /// Every raw row this chat was built from, found or not — what the
    /// processor declares through `RenderCtx::declare_render_unit` so a
    /// change to any of them renders this chat again. Empty only for a
    /// provider that has not declared its inputs yet.
    #[serde(skip)]
    pub inputs: Vec<Input>,
}
