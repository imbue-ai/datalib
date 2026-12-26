//! A chat source's nodes: one message at a time from [`InChat::message`],
//! and the chat's own from [`chat_part`].

use datalib_etl::blob_cas::{BlobBundle, Held};
use datalib_etl::remote_media::Text;
use datalib_etl_render::blocks::{self, Block, Inline};
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::html::without_bidi_controls;
use datalib_etl_render::indexed_markdown::DocumentSum;
use datalib_etl_render::item::Item;
use datalib_etl_render::node_parts::{DocumentFacts, NodeParts};
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::section::{msg_class, ChatFacts, Section};
use datalib_etl_render::title::{first_line, first_line_name};
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::datalib_nodes::{DatalibNode, DatalibNodeBuilder};
use datalib_schema::edges::{EdgeKind, EdgeRow};
use datalib_schema::kinds::Kind;
use datalib_schema::node_filings::FilingRow;
use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
use datalib_schema::providers::Provider;
use datalib_schema::row_images::{PartOf, RowImage};
use datalib_schema::row_people::{PersonRole, RowPerson};
use datalib_schema::search_terms::{SearchTerm, SearchTermKind};
use datalib_schema::sections::{AddressRole, Addressee, ItemForm, Reaction};
use datalib_time::{record_stamp_from_unix_millis_at, RecordStampPrecision};

use anyhow::{Context, Result};

use crate::types::{
    AuthorKind, ItemKind, NormalizedChat, NormalizedChatItem, NormalizedReaction, OrphanReactions,
    SharedPlace,
};

/// Default `upstream_entity_kind` for a chat/thread-level row — the
/// value most providers put in [`RenderProfile::chat_entity_kind`].
pub const ENTITY_KIND_CONVERSATION: &str = "conversation";

/// The version of what this file writes, beside the provider's own
/// [`RenderProfile::render_version`].
///
/// **Bump this whenever what it writes changes**: a section, a row, its
/// people or its terms. It is among every chat source's params
/// ([`layout_params`]), so a bump builds every message again, where without
/// it each provider's own version would have to be bumped by hand.
pub const LAYOUT_VERSION: u32 = 37;

/// What every chat source says in `Source::params`, beside its own knobs.
pub fn layout_params() -> serde_json::Value {
    serde_json::json!({ "layout_version": LAYOUT_VERSION })
}

/// `layout_params()` with a provider's own knobs folded in.
pub fn layout_params_with(own: serde_json::Value) -> serde_json::Value {
    let mut params = layout_params();
    if let (Some(base), Some(extra)) = (params.as_object_mut(), own.as_object()) {
        for (k, v) in extra {
            base.insert(k.clone(), v.clone());
        }
    }
    params
}

/// Per-provider knobs the renderer parameterizes on. Values that
/// would otherwise be hard-coded as `"signal"` / `"Signal Chat"` /
/// `"Signal Message"` so a single render function serves every chat
/// provider.
#[derive(Debug, Clone)]
pub struct RenderProfile {
    /// The value of the markdown's `provider:` frontmatter key.
    pub provider: Provider,
    /// The `source_label` column on every datalib_node this provider
    /// emits. Beeper sets this to a composite like `"Beeper:Signal"`;
    /// Signal/WhatsApp set it to plain `"Signal"` / `"WhatsApp"`.
    pub source_label: String,
    /// Discriminator for chat-level datalib_nodes (e.g. `"Signal Chat"`,
    /// `"WhatsApp Chat"`, `"Beeper Signal Chat"`).
    pub chat_kind: Kind,
    /// Discriminator for message-level datalib_nodes.
    pub message_kind: Kind,
    /// Discriminator for reaction-level datalib_nodes. Reactions get their
    /// own rows so search can find them by emoji content.
    pub reaction_kind: Kind,
    /// `datalib_nodes.upstream_entity_kind` for this profile's chat-level
    /// rows — the `entity_kind` component of the `datalib_id` recipe
    /// that minted their `uuid`.
    pub chat_entity_kind: &'static str,
    /// Precision of the `created_at` this provider stamps on its grid
    /// rows. Not a free choice: changing it changes every row, so the
    /// provider's whole tree re-renders. Beeper is the one source whose
    /// upstream timestamps are meaningful below the second.
    pub stamp_precision: RecordStampPrecision,
    /// Each provider bumps its own render version when its render
    /// layer changes meaningfully (column changes, item-shape changes,
    /// new field on datalib_nodes). Stamped on each node, to say who made it.
    pub render_version: u32,
    /// How its documents are laid out for reading.
    pub layout: Layout,
    /// The edge of its remote media (`<source>_remote_media`), for a
    /// provider whose download lists what its markdown loads from other
    /// hosts: each such image is named by its key, held or not.
    pub remote_media: Option<&'static str>,
}

/// How a provider's documents are laid out for reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// Each message in a box of its own, header and all: an email thread,
    /// a post and its comments.
    Conversation,
    /// No box per message, one header over a run of one person's
    /// messages, reactions as pills: a messaging app's chat.
    Chat,
    /// An assistant's transcript: drawn as a conversation is, for now.
    Transcript,
}

/// Where the messages of one chat go, all a message knows of it.
pub struct InChat<'a> {
    pub profile: &'a RenderProfile,
    pub source_id: &'a str,
    /// The step whose blob store holds its files.
    pub files_in: &'a str,
    pub document_uuid: String,
    /// The place the chat is in, or the chat where nothing above it is one.
    pub place_uuid: String,
    pub upstream_account: Option<String>,
}

impl InChat<'_> {
    /// `item` as its node, and a node under it for each reaction, knowing
    /// nothing of the rest of the chat. `order` is where it comes among the
    /// chat's messages; what it says it answers, the chat holds.
    pub fn message(
        &self,
        mut item: NormalizedChatItem,
        order: OrderKey,
        bundle: &BlobBundle,
    ) -> Result<Vec<NodeParts>> {
        link_attachments(&mut item, self.files_in, bundle);
        as_shown(&mut item);
        let found = std::mem::take(&mut item.problems);
        let mut problems: Vec<ProblemRow> = found
            .into_iter()
            .map(|p| {
                let (scope, about) = (Scope::Markdown(&self.document_uuid), &item.message_uuid);
                let warning = Severity::Warning;
                ProblemRow::new(self.source_id, Stage::Parse, scope, Some(about), warning, p)
            })
            .collect();
        let row = self.message_row(&item, &mut problems);
        let row = row.with_context(|| format!("message {}: {problems:?}", item.message_uuid))?;
        let reactions = self.reactions(&item.message_uuid, &item.reactions, &mut problems);
        let edges = self.reply_edge(&item).into_iter().collect();
        let images = carried_images(&item, bundle);
        if let Some(edge) = self.profile.remote_media {
            name_remote_media(&mut item, self.files_in, edge);
        }
        let own = NodeParts {
            section: Some(render_item(self.profile, &item).at(order)),
            edges,
            images,
            problems,
            ..self.under(&self.document_uuid, row)
        };
        Ok(std::iter::once(own).chain(reactions).collect())
    }

    /// What stands at the end of the chat for a message it does not hold,
    /// and a node under it for each of the reactions to that message.
    pub fn absent(&self, mut message: OrphanReactions) -> Result<Vec<NodeParts>> {
        message.reactions.iter_mut().for_each(reaction_as_shown);
        let uuid = &message.target_uuid;
        let mut problems = Vec::new();
        let row = self
            .row(uuid, datalib_etl_render::kinds::PART)
            .name(Some("A message not in this mirror".to_string()))
            .words(message.target_native_id.clone())
            .build_or_record(self.source_id, &self.document_uuid, &mut problems);
        let mut row = row.with_context(|| format!("absent message {uuid}: {problems:?}"))?;
        row.set_people(message.reactions.iter().filter_map(reactor_person));
        let reactions = self.reactions(uuid, &message.reactions, &mut problems);
        let last = OrderKey::default().number(i64::MAX);
        let own = NodeParts {
            section: Some(Section::says(Some(uuid), orphan_reactions(&message)).at(last)),
            problems,
            ..self.under(&self.document_uuid, row)
        };
        Ok(std::iter::once(own).chain(reactions).collect())
    }

    /// `row` in the chat, under the node `parent`.
    fn under(&self, parent: &str, row: DatalibNode) -> NodeParts {
        NodeParts::of(DatalibNode {
            source_id: Some(self.source_id.to_string()),
            parent_uuid: Some(parent.to_string()),
            place_uuid: Some(self.place_uuid.clone()),
            ..row
        })
    }

    fn row(&self, uuid: &str, kind: Kind) -> DatalibNodeBuilder {
        DatalibNode::builder()
            .uuid(uuid.to_string())
            .provider(self.profile.provider)
            .kind(kind)
            .source_label(self.profile.source_label.clone())
            .document_uuid(Some(self.document_uuid.clone()))
    }

    /// Who it was addressed to, who it mentions and who reacted are its
    /// people, with the name shown beside each; where it is filed is among
    /// its terms.
    fn message_row(
        &self,
        item: &NormalizedChatItem,
        problems: &mut Vec<ProblemRow>,
    ) -> Option<DatalibNode> {
        let precision = self.profile.stamp_precision;
        let sent = record_stamp_from_unix_millis_at(item.date_ms, item.date_offset_secs, precision);
        let of_a_file = || item.attachments.iter().find_map(|a| a.source_url.clone());
        let mut row = self
            .row(
                &item.message_uuid,
                item.kind_label.unwrap_or(self.profile.message_kind),
            )
            .upstream_id(item.source_ref.as_ref().map(|r| r.native_id.clone()))
            .upstream_entity_kind(item.source_ref.as_ref().map(|r| r.entity_kind.clone()))
            .upstream_account(self.upstream_account.clone())
            .created_at(sent)
            .item_count(item.is_message().then_some(1))
            .author(row_author(&item.author_display, item.author_kind))
            .author_handle(handle_text(item.author_handle.as_ref()))
            .geo(item.place.as_ref().map(|p| (p.lat, p.lon)))
            .words(message_body(item))
            .source_url(item.source_url.clone().or_else(of_a_file))
            .build_or_record(self.source_id, &self.document_uuid, problems)?;
        let labels = item.labels.iter().map(|l| l.trim());
        let labels = labels.filter(|l| !l.is_empty());
        let labels = labels.map(|l| SearchTerm::new(SearchTermKind::Label, l));
        let id = item.message_id_header.as_deref();
        let id = id.map(|id| SearchTerm::new(SearchTermKind::MessageId, id));
        row.set_supplied_terms(labels.chain(id));
        row.set_people(message_people(item));
        Some(row)
    }

    /// A node under the message `to` for each reaction to it.
    fn reactions(
        &self,
        to: &str,
        reactions: &[NormalizedReaction],
        problems: &mut Vec<ProblemRow>,
    ) -> Vec<NodeParts> {
        let rows = reactions.iter().filter_map(|r| {
            // A reaction names no clock of its own.
            let precision = self.profile.stamp_precision;
            let at = record_stamp_from_unix_millis_at(r.date_ms, None, precision);
            let counted = r.reactor_kind == AuthorKind::NoAuthor;
            self.row(&r.reaction_uuid, self.profile.reaction_kind)
                .upstream_id(r.source_ref.as_ref().map(|s| s.native_id.clone()))
                .upstream_entity_kind(r.source_ref.as_ref().map(|s| s.entity_kind.clone()))
                .upstream_account(self.upstream_account.clone())
                .created_at(at)
                .author(row_author(&r.reactor_display, r.reactor_kind))
                .author_handle(handle_text(r.reactor_handle.as_ref()))
                .item_count(counted.then_some(i64::from(r.count)))
                .words(r.emoji.clone())
                .build_or_record(self.source_id, &self.document_uuid, problems)
        });
        rows.map(|row| self.under(to, row)).collect()
    }

    fn reply_edge(&self, item: &NormalizedChatItem) -> Option<EdgeRow> {
        let (md, from) = (&self.document_uuid, &item.message_uuid);
        let to = item.reply_to.as_deref()?;
        Some(EdgeRow {
            kind: EdgeKind::ReplyTo.as_i64(),
            edge_uuid: datalib_id::edge_id(md, Some(from), md, Some(to), None),
            src_document_uuid: md.clone(),
            src_anchor_uuid: Some(from.clone()),
            dst_document_uuid: md.clone(),
            dst_anchor_uuid: Some(to.to_string()),
            label: None,
        })
    }
}

/// `chat`'s own node, `sum` being what its messages add up to. It names
/// who the conversation is with as its people, and who took part as its
/// terms.
pub fn chat_part(
    profile: &RenderProfile,
    source_id: &str,
    chat: &NormalizedChat,
    sum: DocumentSum,
) -> Result<NodeParts> {
    let chat = &chat_names_shown(chat);
    let uuid = &chat.chat_uuid;
    let front = front(profile, chat, sum.item_count);
    let node = chat_node(profile, source_id, chat);
    let row = DatalibNode::builder()
        .uuid(uuid.clone())
        .provider(profile.provider)
        .kind(chat.kind.unwrap_or(profile.chat_kind))
        .source_label(profile.source_label.clone())
        .is_document(true)
        .created_at(sum.first)
        .modified_at(sum.last)
        .item_count(Some(sum.item_count))
        .author(chat.author.clone())
        .name(Some(chat_name(chat)))
        .words(sum.words)
        .source_url(chat.source_url.clone())
        .upstream_id(node.upstream_id.clone())
        .upstream_entity_kind(node.upstream_entity_kind.clone())
        .upstream_account(chat.upstream_account.clone())
        .document_uuid(Some(uuid.clone()));
    let mut own = NodeParts::built(row, source_id, uuid)?;
    let row = &mut own.row;
    row.set_node(&node);
    let took_part = sum.participants.into_iter();
    row.set_supplied_terms(took_part.map(|p| SearchTerm::new(SearchTermKind::Participant, p)));
    let members = chat.named_after.iter().filter_map(|p| {
        RowPerson::new(
            PersonRole::Subject,
            handle_text(p.handle.as_ref()),
            shown_name(p.handle.as_ref(), &p.shown),
        )
    });
    let account = datalib_etl_render::grid_index::account_people(&chat.account_handles);
    row.set_people(members.chain(account));
    let under = chat.filed_under.iter();
    let under = under.filter_map(|path| below_all(path).parent_uuid);
    Ok(NodeParts {
        document: Some(DocumentFacts {
            front,
            heading: Some(chat_heading(chat)),
            ..DocumentFacts::default()
        }),
        filings: under.map(|u| FilingRow::new(uuid, uuid, u)).collect(),
        ..own
    })
}

/// The chat under its containers. It is a place when nothing above it is
/// one, and when a key finds its kind by name: a Claude project's page, in
/// its organization.
pub(crate) fn chat_node(
    profile: &RenderProfile,
    source_id: &str,
    chat: &NormalizedChat,
) -> DataNodeRow {
    let kind = chat.kind.unwrap_or(profile.chat_kind);
    let mut node = DataNodeRow::new(&chat.chat_uuid, source_id, kind).named(Some(chat_name(chat)));
    if kind.key().is_some() || !chat.containers.iter().any(|c| c.is_place) {
        node = node.place();
    }
    node.upstream_entity_kind = Some(profile.chat_entity_kind.to_string());
    node.upstream_id = chat.external_id.clone();
    node.upstream_account = chat.upstream_account.clone();
    node.under(&below_all(&chat.containers))
}

/// Where a node under the last of `path` sits, each of the path under the
/// one before it.
fn below_all(path: &[DataNodeRow]) -> Lineage {
    path.iter().fold(Lineage::top(), |at, node| {
        at.below(&node.clone().under(&at))
    })
}

/// A chat's `<h1>`: a provider-supplied `title`, else the chat's name.
/// The source is the icon every surface draws beside a title; a prefix
/// of its name read twice where the name holds it already ("WhatsApp ·
/// WhatsApp user …0108").
fn chat_heading(chat: &NormalizedChat) -> String {
    chat.title.clone().unwrap_or_else(|| chat_name(chat))
}

/// A chat's name on its row, its node and its front matter: `display` kept
/// to a line of a heading's length ([`first_line_name`]).
fn chat_name(chat: &NormalizedChat) -> String {
    first_line_name(&chat.display).unwrap_or_else(|| chat.display.clone())
}

/// The whole line [`chat_name`] was cut from, when the cut dropped words:
/// an email's long subject is in no message, so search reads it here.
fn chat_name_uncut(chat: &NormalizedChat) -> Option<&str> {
    first_line(&chat.display).filter(|line| *line != chat_name(chat))
}

/// `chat`, its title and names without bidi controls
/// ([`without_bidi_controls`]).
fn chat_names_shown(chat: &NormalizedChat) -> NormalizedChat {
    let mut out = chat.clone();
    clean(&mut out.display);
    out.title.iter_mut().for_each(clean);
    out.author.iter_mut().for_each(clean);
    out.named_after.iter_mut().for_each(|p| clean(&mut p.shown));
    out
}

fn clean(shown: &mut String) {
    *shown = without_bidi_controls(shown);
}

/// An item's names as they are shown: no bidi control in an author, a
/// recipient, a reactor, a file or a label, and the account's own messages
/// and reactions, under whatever stand-in the source gives them ("Me",
/// "User", "Human"), as one person: "Me", by the `me:self` handle where the
/// source has none of its own.
fn as_shown(item: &mut NormalizedChatItem) {
    if item.author_kind == AuthorKind::Account {
        item.author_display = "Me".to_string();
        item.author_handle
            .get_or_insert_with(datalib_handle::Handle::me);
    }
    clean(&mut item.author_display);
    item.recipients
        .iter_mut()
        .for_each(|r| clean(&mut r.display));
    item.reactions.iter_mut().for_each(reaction_as_shown);
    let files = item.attachments.iter_mut();
    files.flat_map(|a| &mut a.file_name).for_each(clean);
    item.labels.iter_mut().for_each(clean);
}

fn reaction_as_shown(r: &mut NormalizedReaction) {
    if r.reactor_kind == AuthorKind::Account {
        r.reactor_display = "Me".to_string();
        r.reactor_handle
            .get_or_insert_with(datalib_handle::Handle::me);
    }
    clean(&mut r.reactor_display);
}

/// Set each attachment's `href`: its key address where it has a key,
/// which is the same whether or not the bytes are held, else its bytes'
/// address from the bundle. A size the provider does not know is the
/// held bytes'. One the download stored and the blob store has lost, which
/// would otherwise read as merely not fetched yet, is a problem.
fn link_attachments(item: &mut NormalizedChatItem, files_in: &str, bundle: &BlobBundle) {
    for att in &mut item.attachments {
        let ref_id = att.ref_id.as_deref();
        if let Some(lost) = ref_id.filter(|r| bundle.is_missing(r)) {
            let name = att.file_name.as_deref().unwrap_or(lost);
            let lost = Problem::field("attachment", Reason::BlobMissing, name);
            item.problems.push(lost);
        }
        att.href = match &att.key {
            Some(key) => Some(datalib_blob_store::ref_address(
                files_in, key.edge, &key.file,
            )),
            None => ref_id.and_then(|r| bundle.href_for(r)).or(att.href.take()),
        };
        let held = ref_id.and_then(|r| bundle.get(r));
        att.byte_len = att.byte_len.or(held.map(|blob| blob.byte_len as i64));
    }
}

/// The images the message carries, attached or linked, whose bytes a blob
/// store holds as a row or as a part of a message it keeps, by the type the
/// store gives them.
fn carried_images(item: &NormalizedChatItem, bundle: &BlobBundle) -> Vec<RowImage> {
    let attached = item.attachments.iter().filter_map(|a| a.ref_id.as_ref());
    let held = attached.chain(&item.carries).filter_map(|r| bundle.get(r));
    let is_image = |t: &str| t.starts_with("image/");
    let images = held.filter(|blob| blob.content_type.as_deref().is_some_and(is_image));
    let mut out: Vec<RowImage> = images
        .map(|blob| {
            let (step, part_of) = match &blob.held {
                Held::InStore { step } => (step, None),
                Held::InMessage {
                    step,
                    edge,
                    message,
                } => {
                    let (edge, message) = (edge.clone(), message.clone());
                    (step, Some(PartOf { edge, message }))
                }
            };
            RowImage {
                row_uuid: item.message_uuid.clone(),
                blake3: blob.blake3.clone(),
                blob_step: step.clone(),
                part_of,
            }
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Each remote image the message's markdown loads, pointing at its key.
fn name_remote_media(item: &mut NormalizedChatItem, step: &str, edge: &str) {
    for block in &mut item.text {
        if let Block::Markdown(text) = block {
            *text = datalib_etl::remote_media::rewrite(Text::Markdown, text, |url| {
                Some(datalib_blob_store::ref_address(step, edge, url))
            });
        }
    }
}

/// The document's front matter. Where the chat sits (its account, its
/// workspace, its channel) is the tree's to say, not the front matter's.
fn front(profile: &RenderProfile, chat: &NormalizedChat, item_count: i64) -> Front {
    Front::new()
        .name("name", chat_name(chat))
        .name_if("title", chat_name_uncut(chat))
        .plain("provider", profile.provider)
        .text("source_label", &profile.source_label)
        .plain("document_uuid", &chat.chat_uuid)
        .text_if("external_id", chat.external_id.as_deref())
        .plain("item_count", item_count)
}

/// Who reacted: a chip where the provider has their handle, so the
/// reactor resolves to a contact as an author does (docs/dev/chips.md);
/// the name as shown otherwise.
fn reactor(r: &NormalizedReaction) -> Inline {
    match &r.reactor_handle {
        Some(h) => Inline::Chip {
            shown: non_empty(&r.reactor_display),
            handle: h.as_str().to_string(),
        },
        None => blocks::text(r.reactor_display.clone()),
    }
}

/// Reactions to a message this document does not hold, listed at the
/// end under the upstream id they name, each anchored by its own uuid so
/// its node's click lands on it.
fn orphan_reactions(group: &OrphanReactions) -> Vec<Block> {
    vec![
        Block::Para(vec![
            blocks::text("Reactions to a message not in this mirror, "),
            Inline::Code(group.target_native_id.clone()),
            blocks::text(":"),
        ]),
        blocks::bullets(
            group
                .reactions
                .iter()
                .map(|r| {
                    let at = r.date_ms.map_or_else(
                        || blocks::text("(no timestamp)"),
                        |ms| {
                            Inline::Time(
                                record_stamp_from_unix_millis_at(
                                    Some(ms),
                                    None,
                                    RecordStampPrecision::Seconds,
                                )
                                .unwrap_or_default(),
                            )
                        },
                    );
                    vec![
                        blocks::anchor(
                            &r.reaction_uuid,
                            vec![blocks::text(format!("{} ", r.emoji)), reactor(r)],
                        ),
                        blocks::text(" ("),
                        at,
                        blocks::text(")"),
                    ]
                })
                .collect(),
        ),
    ]
}

/// One message, in its box: its class says what it is (a chat's message);
/// what its place and the account's reading add is its reader's.
fn render_item(profile: &RenderProfile, item: &NormalizedChatItem) -> Section {
    let chat = profile.layout == Layout::Chat;
    let mut classes: Vec<&str> = Vec::new();
    if chat {
        classes.push("msg--chat");
    }
    let facts = ChatFacts {
        aside: item.is_aside,
        branch: item.branch.clone(),
        unread: item.unread,
        read_with: item.read_with,
        author_named: matches!(
            item.author_kind,
            AuthorKind::Named | AuthorKind::ByHandle | AuthorKind::Account
        ),
    };
    let class = msg_class(profile.provider, &classes);
    let at = record_stamp_from_unix_millis_at(
        item.date_ms,
        item.date_offset_secs,
        profile.stamp_precision,
    );

    if item.kind == ItemKind::System {
        // Kept visible as one small line, without dominating the
        // transcript; left out of the node's text.
        let event = Item {
            at,
            ..Item::new(ItemForm::Event, vec![Block::Para(event_line(item))])
        };
        return Section::item(&item.message_uuid, class, event).in_chat(facts);
    }

    let mut body = item.text.clone();
    if item.kind == ItemKind::Attachment {
        if item.attachments.is_empty() {
            body.push(Block::Para(vec![Inline::Em(vec![blocks::text(
                "[attachment metadata missing]",
            )])]));
        }
        body.extend(item.attachments.iter().flat_map(attachment));
    }
    body.extend(item.place.as_ref().map(place_line));

    let mut reactions: Vec<&NormalizedReaction> = item.reactions.iter().collect();
    reactions.sort_by(|a, b| {
        // Those counted and not named come after those who are.
        let unnamed = |r: &NormalizedReaction| {
            matches!(r.reactor_kind, AuthorKind::Unknown | AuthorKind::NoAuthor)
        };
        a.emoji
            .cmp(&b.emoji)
            .then(unnamed(a).cmp(&unnamed(b)))
            .then(a.reactor_display.cmp(&b.reactor_display))
    });
    let message = Item {
        addressed: addressed(&item.recipients),
        labels: item.labels.clone(),
        author: row_author(&item.author_display, item.author_kind),
        author_handle: item.author_handle.as_ref().map(|h| h.as_str().to_string()),
        at,
        heading: no_author_label(&item.author_display, item.author_kind),
        link: item.source_url.clone(),
        reactions: reactions
            .into_iter()
            .map(|r| Reaction {
                uuid: r.reaction_uuid.clone(),
                emoji: r.emoji.clone(),
                name: row_author(&r.reactor_display, r.reactor_kind),
                handle: r.reactor_handle.as_ref().map(|h| h.as_str().to_string()),
                shown: no_author_label(&r.reactor_display, r.reactor_kind),
                count: r.count,
                image: r.image.clone(),
            })
            .collect(),
        replies: item.replies,
        ..Item::new(
            if chat {
                ItemForm::Chat
            } else {
                ItemForm::Message
            },
            body,
        )
    };
    Section::item(&item.message_uuid, class, message).in_chat(facts)
}

/// What a system event's one line says: its note, or its text, which
/// keeps its chips and links where it is already a single paragraph.
fn event_line(item: &NormalizedChatItem) -> Vec<Inline> {
    if let (None, [Block::Para(line)]) = (&item.system_note, item.text.as_slice()) {
        return line.clone();
    }
    let summary = item
        .system_note
        .clone()
        .unwrap_or_else(|| blocks::words(&item.text).text);
    let summary = Some(summary)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "(system event)".to_string());
    vec![blocks::text(summary)]
}

/// A shared place as its own line: `Live location: [name](geo:…)`.
fn place_line(p: &SharedPlace) -> Block {
    let what = if p.live {
        "Live location: "
    } else {
        "Location: "
    };
    Block::Para(vec![
        blocks::text(what),
        blocks::place(p.name.as_deref(), p.lat, p.lon),
    ])
}

/// Who an item says it was addressed to, by name, for the search's
/// envelope line: those the recipients line draws.
fn addressed(recipients: &[crate::types::Recipient]) -> Vec<Addressee> {
    use crate::types::RecipientRole;
    recipients
        .iter()
        .filter(|r| r.drawn && !r.display.is_empty())
        .map(|r| Addressee {
            role: match r.role {
                RecipientRole::To => AddressRole::To,
                RecipientRole::Cc => AddressRole::Cc,
                RecipientRole::Bcc => AddressRole::Bcc,
            },
            name: r.display.clone(),
            handle: r.handle.as_ref().map(|h| h.as_str().to_string()),
        })
        .collect()
}

fn attachment(att: &crate::types::NormalizedAttachment) -> Vec<Block> {
    let name = att
        .file_name
        .clone()
        .or_else(|| {
            att.href
                .as_deref()
                .and_then(|p| p.rsplit('/').next())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "attachment".to_string());
    let size = att
        .byte_len
        .map(human_bytes)
        .unwrap_or_else(|| "size unknown".to_string());
    let mime = |kind: &str| {
        att.mime_type
            .as_deref()
            .is_some_and(|m| m.starts_with(kind))
    };
    let (is_audio, is_video) = (mime("audio/"), mime("video/"));
    let kind_marker = if att.is_image() {
        "🖼"
    } else if is_video {
        "🎞"
    } else if is_audio {
        "🔊"
    } else {
        "📎"
    };
    let line = |shown: Inline, after: String| {
        Block::Para(vec![
            blocks::text(format!("{kind_marker} ")),
            shown,
            blocks::text(after),
        ])
    };
    let Some(rel) = &att.href else {
        let missing = blocks::span(
            "file-missing",
            vec![blocks::name(format!("{name} — {size}, not downloaded"))],
        );
        let source = att.source_url.as_ref().map(|url| {
            Block::Para(vec![Inline::Em(vec![blocks::text(format!(
                "(source: {url})"
            ))])])
        });
        return std::iter::once(line(missing, String::new()))
            .chain(source)
            .collect();
    };
    if att.is_image() {
        return vec![Block::Para(vec![Inline::Image {
            alt: name,
            src: rel.clone(),
        }])];
    }
    // A player for audio or video, so it plays where it is read, with the
    // link below it for a viewer that drops media tags.
    let tag = if is_video { "video" } else { "audio" };
    let player = (is_audio || is_video)
        .then(|| blocks::element(tag, &[("controls", ""), ("src", rel)], Vec::new()));
    let link = Inline::Link {
        href: rel.clone(),
        text: vec![blocks::name(name)],
    };
    player
        .into_iter()
        .chain([line(link, format!(" — {size}"))])
        .collect()
}

fn message_people(item: &NormalizedChatItem) -> impl Iterator<Item = RowPerson> + '_ {
    let recipients = item.recipients.iter().filter_map(|r| {
        let role = match r.role {
            crate::types::RecipientRole::To => PersonRole::To,
            crate::types::RecipientRole::Cc => PersonRole::Cc,
            crate::types::RecipientRole::Bcc => PersonRole::Bcc,
        };
        RowPerson::new(
            role,
            handle_text(r.handle.as_ref()),
            shown_name(r.handle.as_ref(), &r.display),
        )
    });
    let mentions = item
        .mentions
        .iter()
        .filter_map(|h| RowPerson::new(PersonRole::Mentioned, Some(h.as_str().to_string()), None));
    let reactors = item.reactions.iter().filter_map(reactor_person);
    recipients.chain(mentions).chain(reactors)
}

/// Who reacted, by handle or else by name; a stand-in is nobody.
fn reactor_person(r: &NormalizedReaction) -> Option<RowPerson> {
    let handle = r.reactor_handle.as_ref();
    let named = matches!(r.reactor_kind, AuthorKind::Named | AuthorKind::ByHandle);
    let name = shown_name(handle, &r.reactor_display);
    (named || handle.is_some())
        .then(|| RowPerson::new(PersonRole::Reacted, handle_text(handle), name))
        .flatten()
}

fn handle_text(handle: Option<&datalib_handle::Handle>) -> Option<String> {
    handle.map(|h| h.as_str().to_string())
}

/// The name shown beside a person, unless it is only their own address or
/// number written out, which a source shows where it has no name.
fn shown_name<'a>(handle: Option<&datalib_handle::Handle>, shown: &'a str) -> Option<&'a str> {
    let own = handle.is_some_and(|h| datalib_handle::Handle::spelled_by(shown).as_ref() == Some(h));
    (!own).then_some(shown)
}

/// A row's `author`: the label shown, unless it names no one. An empty
/// label is "upstream named nobody", a null, never the empty string.
fn row_author(shown: &str, kind: AuthorKind) -> Option<String> {
    match kind {
        AuthorKind::NoAuthor => None,
        AuthorKind::Named | AuthorKind::ByHandle | AuthorKind::Account | AuthorKind::Unknown => {
            non_empty(shown)
        }
    }
}

/// What is drawn where an author would be when no one is: the label,
/// which [`row_author`] leaves off the row.
fn no_author_label(shown: &str, kind: AuthorKind) -> Option<String> {
    match kind {
        AuthorKind::NoAuthor => non_empty(shown),
        AuthorKind::Named | AuthorKind::ByHandle | AuthorKind::Account | AuthorKind::Unknown => {
            None
        }
    }
}

fn non_empty(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_string())
}

/// What a message says, for its row: its text, and the place it shares.
fn message_body(item: &NormalizedChatItem) -> String {
    let place = item.place.as_ref().map(place_line);
    let place = place.map(|line| blocks::words(&[line]).text);
    let said = [Some(said_text(item)), place].into_iter().flatten();
    let said: Vec<String> = said.filter(|s| !s.is_empty()).collect();
    said.join("\n")
}

fn said_text(item: &NormalizedChatItem) -> String {
    let said = match item.kind_label {
        // Its kind says already that it is a thought.
        Some(crate::kinds::LLM_THINKING) => blocks::words(&blocks::unfolded(&item.text)).text,
        _ => blocks::row_words(&item.text),
    };
    match item.kind {
        ItemKind::Attachment if said.is_empty() => attachment_search_text(item),
        ItemKind::System => item.system_note.clone().unwrap_or(said),
        _ => said,
    }
}

fn attachment_search_text(item: &NormalizedChatItem) -> String {
    item.attachments
        .iter()
        .filter_map(|a| a.file_name.clone())
        .collect::<Vec<_>>()
        .join(" ")
}

fn human_bytes(n: i64) -> String {
    let n = n as f64;
    if n < 1024.0 {
        format!("{} B", n as i64)
    } else if n < 1024.0 * 1024.0 {
        format!("{:.1} KiB", n / 1024.0)
    } else if n < 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1} MiB", n / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GiB", n / (1024.0 * 1024.0 * 1024.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{NamedPerson, NormalizedAttachment};
    use crate::whole::{made_up, WholeChat};
    use datalib_etl::blob_cas::Described;
    use datalib_etl_render::grid_index::RenderedDocument;
    use datalib_etl_render::indexed_markdown::IndexedMarkdownStore;
    use datalib_etl_render::layout::Node;
    use datalib_etl_render::section::Kept;

    /// `(row uuid, kind, value)` for every term the render puts on `chat`'s
    /// rows, in row order and each row's terms sorted.
    fn row_terms_of(chat: &WholeChat) -> Vec<(String, SearchTermKind, String)> {
        let rows = rows_of(&test_profile(), chat);
        rows.iter()
            .flat_map(|r| {
                let people: Vec<SearchTerm> = r
                    .people()
                    .unwrap()
                    .iter()
                    .filter_map(RowPerson::term)
                    .collect();
                let mut terms: Vec<SearchTerm> = r
                    .supplied_terms()
                    .unwrap()
                    .into_iter()
                    .chain(people)
                    .collect();
                terms.sort_by(|a, b| (a.kind.as_str(), &a.value).cmp(&(b.kind.as_str(), &b.value)));
                terms
                    .into_iter()
                    .map(|t| (r.uuid.clone(), t.kind, t.value))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// A chat of one message, whose reaction is its last change.
    fn mk_chat() -> WholeChat {
        let made_at = 12442118400000;
        let mut chat = NormalizedChat::new(
            made_up("22222222-2222-2222-2222-222222222222"),
            "Bridge Crew".to_string(),
        );
        chat.external_id = Some("bridge-crew@g.us".to_string());
        let said = NormalizedChatItem {
            author_kind: AuthorKind::Named,
            author_display: "Picard".to_string(),
            text: vec![Block::Markdown("Make it so.".to_string())],
            reactions: vec![reacted(
                "44444444-4444-4444-4444-444444444444",
                made_at + 10_000,
            )],
            ..NormalizedChatItem::new(
                made_up("33333333-3333-3333-3333-333333333333"),
                Some(made_at),
            )
        };
        WholeChat {
            chat,
            items: vec![said],
            absent: Vec::new(),
        }
    }

    fn reacted(uuid: &str, at: i64) -> NormalizedReaction {
        NormalizedReaction {
            count: 1,
            reaction_uuid: uuid.to_string(),
            reactor_handle: None,
            reactor_kind: AuthorKind::Named,
            reactor_display: "Will Riker".to_string(),
            emoji: "\u{1fae1}".to_string(),
            image: None,
            date_ms: Some(at),
            source_ref: None,
        }
    }

    /// What it was said of is not in the mirror.
    fn absent() -> OrphanReactions {
        OrphanReactions {
            target_uuid: "66666666-6666-6666-6666-666666666666".to_string(),
            target_native_id: "gone-upstream".to_string(),
            reactions: vec![reacted(
                "55555555-5555-5555-5555-555555555555",
                12442118410000,
            )],
        }
    }

    fn file(name: &str, ref_id: Option<&str>) -> NormalizedAttachment {
        NormalizedAttachment {
            href: None,
            file_name: Some(name.to_string()),
            mime_type: None,
            byte_len: None,
            source_url: None,
            ref_id: ref_id.map(str::to_string),
            key: None,
        }
    }

    fn test_profile() -> RenderProfile {
        RenderProfile {
            provider: Provider::Test,
            source_label: "Test".to_string(),
            chat_kind: Kind::new("Test Chat"),
            message_kind: Kind::new("Test Message"),
            reaction_kind: Kind::new("Test Reaction"),
            chat_entity_kind: ENTITY_KIND_CONVERSATION,
            stamp_precision: RecordStampPrecision::Seconds,
            render_version: 1,
            layout: Layout::Conversation,
            remote_media: None,
        }
    }

    const STEP: &str = "enterprise/ingest";

    fn holding(profile: &RenderProfile, chat: &WholeChat, blobs: &BlobBundle) -> RenderedDocument {
        let dir = tempfile::tempdir().unwrap();
        let store = IndexedMarkdownStore::open(dir.path(), Provider::Test).unwrap();
        let said = chat.said(profile, "src", STEP, blobs).unwrap();
        let sum = store.sum_with(&chat.chat.chat_uuid, &said).unwrap();
        chat.document(profile, "src", said, sum).unwrap()
    }

    fn document(profile: &RenderProfile, chat: &WholeChat) -> RenderedDocument {
        holding(profile, chat, &BlobBundle::default())
    }

    fn rows_of(profile: &RenderProfile, chat: &WholeChat) -> Vec<DatalibNode> {
        let doc = document(profile, chat);
        assert!(doc.problems.is_empty(), "{:?}", doc.problems);
        doc.rows
    }

    fn page(profile: &RenderProfile, chat: &WholeChat) -> String {
        document(profile, chat).body()
    }

    fn place(uuid: &str, kind: &'static str) -> DataNodeRow {
        DataNodeRow::new(uuid, "src", Kind::new(kind)).place()
    }

    /// Reactions to a message the mirror does not hold sit under a node
    /// that stands for it, whose body lists them.
    #[test]
    fn reactions_to_an_absent_message_sit_under_its_node() {
        let mut chat = mk_chat();
        chat.absent = vec![absent()];
        let rows = rows_of(&test_profile(), &chat);
        let parent = |uuid: &str| {
            let row = rows.iter().find(|r| r.uuid == uuid);
            row.unwrap_or_else(|| panic!("no row {uuid}"))
                .parent_uuid
                .clone()
        };
        let (stands_in, said) = (&chat.absent[0], &chat.items[0]);
        let reaction = &stands_in.reactions[0].reaction_uuid;
        assert_eq!(parent(reaction).as_ref(), Some(&stands_in.target_uuid));
        assert_eq!(parent(&stands_in.target_uuid), parent(&said.message_uuid));
    }

    /// A chat with nothing above it is its own place and at the top; its
    /// messages sit in it, each reaction under its message.
    #[test]
    fn a_chat_alone_is_its_own_place() {
        let rows = rows_of(&test_profile(), &mk_chat());
        let at: Vec<_> = rows
            .iter()
            .map(|r| {
                (
                    r.parent_uuid.as_deref(),
                    r.place_uuid.as_deref(),
                    r.is_place,
                )
            })
            .collect();
        let (chat, message) = (Some(rows[0].uuid.as_str()), Some(rows[1].uuid.as_str()));
        assert_eq!(
            at,
            [
                (None, None, true),
                (chat, chat, false),
                (message, chat, false)
            ]
        );
        assert_eq!(rows[0].upstream_id.as_deref(), Some("bridge-crew@g.us"));
    }

    /// A Slack thread sits in its channel: the channel is the place, so the
    /// thread is not one. An email thread is filed under each of its labels,
    /// a nested label by the label itself and not its parents.
    #[test]
    fn a_chat_sits_and_is_filed_where_it_says() {
        let mut chat = mk_chat();
        let work = place("work", "Label");
        chat.chat.containers = vec![place("workspace", "Workspace"), place("channel", "Channel")];
        chat.chat.filed_under = vec![
            vec![work.clone(), place("acme", "Label")],
            vec![work, place("zeta", "Label")],
        ];
        let doc = document(&test_profile(), &chat);
        let own = &doc.rows[0];
        assert_eq!(own.parent_uuid.as_deref(), Some("channel"));
        assert_eq!(own.place_uuid.as_deref(), Some("channel"));
        assert!(!own.is_place);
        let message = &doc.rows[1];
        assert_eq!(message.parent_uuid.as_ref(), Some(&own.uuid));
        assert_eq!(message.place_uuid.as_deref(), Some("channel"));
        let under: Vec<_> = doc.filings.iter().map(|f| f.under_uuid.as_str()).collect();
        assert_eq!(under, ["acme", "zeta"]);
        assert!(doc.filings.iter().all(|f| f.node_uuid == own.uuid));
    }

    /// A reply becomes an edge from it to what it answers.
    #[test]
    fn a_reply_is_an_edge_to_what_it_answers() {
        let mut chat = mk_chat();
        let mut answer = chat.items[0].clone();
        answer.message_uuid = "answer".into();
        answer.reactions.clear();
        answer.reply_to = Some(chat.items[0].message_uuid.clone());
        chat.items.push(answer);
        let edges = document(&test_profile(), &chat).edges;
        let [edge] = edges.as_slice() else {
            panic!("{edges:?}")
        };
        assert_eq!(EdgeKind::parse(edge.kind), Some(EdgeKind::ReplyTo));
        assert_eq!(edge.src_anchor_uuid.as_deref(), Some("answer"));
        assert_eq!(
            edge.dst_anchor_uuid.as_ref(),
            Some(&chat.items[0].message_uuid)
        );
        assert_eq!(edge.src_document_uuid, edge.dst_document_uuid);
    }

    /// A reaction that makes no node costs that reaction and says so on its
    /// message; a message that makes none is an error, for the engine to
    /// record on the raw row.
    #[test]
    fn a_reaction_with_no_id_is_a_problem_on_its_message() {
        let mut chat = mk_chat();
        chat.items[0].reactions[0].reaction_uuid = String::new();
        let doc = document(&test_profile(), &chat);
        assert_eq!(doc.rows.len(), 2, "{:?}", doc.rows);
        let [p] = doc.problems.as_slice() else {
            panic!("{:?}", doc.problems)
        };
        assert_eq!(
            (p.severity, p.reason),
            (Severity::Error, Reason::NoIdentity)
        );
        assert_eq!(p.scope_key, doc.document_uuid);
        assert_eq!(p.field.as_deref(), Some("uuid"));

        chat.items[0].message_uuid = String::new();
        let made = chat.said(&test_profile(), "src", STEP, &BlobBundle::default());
        assert!(format!("{:?}", made.unwrap_err()).contains("NoIdentity"));
    }

    /// What the blob store holds of an attachment gives its address there
    /// and, where the provider does not know it, its size; one it has lost
    /// is a problem on its message, not a silent placeholder.
    #[test]
    fn an_attachment_is_linked_where_it_is_held() {
        let mut chat = mk_chat();
        chat.items[0].kind = ItemKind::Attachment;
        chat.items[0].attachments = vec![
            file("warp-core-schematic.pdf", Some("schematic")),
            file("away-team-scan.png", Some("scan-1")),
        ];
        let hash = "ab".repeat(32);
        let mut blobs = BlobBundle::default();
        blobs.add_stored(
            "schematic",
            STEP,
            held(&hash, 2048, "application/pdf"),
            None,
        );
        blobs.mark_missing("scan-1");
        let doc = holding(&test_profile(), &chat, &blobs);
        let link = format!("[warp-core-schematic.pdf](/data/{STEP}/blob/{hash}) — 2.0 KiB");
        assert!(doc.body().contains(&link), "{}", doc.body());
        let [lost] = doc.problems.as_slice() else {
            panic!("{:?}", doc.problems)
        };
        assert_eq!(lost.reason, Reason::BlobMissing);
        assert_eq!(lost.sample, "away-team-scan.png");
    }

    fn held(blake3: &str, byte_len: u64, content_type: &str) -> Described {
        Described {
            blake3: blake3.to_string(),
            byte_len,
            content_type: Some(content_type.to_string()),
        }
    }

    /// An email's To and Cc reach the search by handle, and its labels as
    /// written; a recipient with no handle has nothing to match exactly.
    /// A starred Google Chat message with a file kept its file and lost
    /// its star: an attachment item drew its caption without its labels.
    #[test]
    fn an_attachment_item_draws_its_labels() {
        let profile = test_profile();
        let mut chat = mk_chat();
        let item = &mut chat.items[0];
        item.kind = ItemKind::Attachment;
        item.labels = vec!["Starred".to_string()];
        item.text = vec![Block::Markdown("Spot's portrait".to_string())];
        item.attachments = vec![NormalizedAttachment {
            mime_type: Some("image/png".to_string()),
            ..file("spot.png", None)
        }];
        let md = page(&profile, &chat);
        assert!(
            md.contains("<span class=\"msg-label\">Starred</span>"),
            "{md}"
        );
        assert!(md.contains("Spot's portrait"), "{md}");
        assert!(md.contains("spot.png"), "{md}");
    }

    /// An item's body is what it says and nothing drawn around it: no
    /// author, time, labels or reactions, but its caption and its files.
    #[test]
    fn an_items_body_leaves_out_its_header_labels_and_reactions() {
        let profile = test_profile();
        let mut chat = mk_chat();
        let item = &mut chat.items[0];
        item.kind = ItemKind::Attachment;
        item.labels = vec!["Starred".to_string()];
        item.text = vec![Block::Markdown("Spot's portrait".to_string())];
        item.attachments = vec![NormalizedAttachment {
            mime_type: Some("image/png".to_string()),
            ..file("spot.png", None)
        }];
        item.recipients = vec![
            crate::types::Recipient {
                role: crate::types::RecipientRole::Cc,
                display: "Deanna Troi".into(),
                handle: None,
                drawn: true,
            },
            crate::types::Recipient {
                role: crate::types::RecipientRole::To,
                display: "Undrawn".into(),
                handle: None,
                drawn: false,
            },
        ];
        let sections = document(&profile, &chat).sections;
        let item = sections
            .iter()
            .find(|s| s.uuid.as_deref() == Some("33333333-3333-3333-3333-333333333333"))
            .unwrap();
        let Kept::Item(kept) = &item.kept else {
            panic!("chat-common hands its items over as facts: {:?}", item.kept)
        };
        let (body, addressed, labels) = (
            datalib_etl_render::blocks::draw(&kept.body),
            &kept.addressed,
            &kept.labels,
        );
        assert_eq!(
            addressed,
            &vec![Addressee {
                role: AddressRole::Cc,
                name: "Deanna Troi".into(),
                handle: None,
            }],
            "only the recipients the item draws"
        );
        assert_eq!(
            labels,
            &vec!["Starred".to_string()],
            "its labels, kept apart"
        );
        assert!(body.starts_with("Spot's portrait\n\n"), "{body}");
        assert!(body.contains("spot.png"), "{body}");
        for drawn in ["Picard", "Starred", "Riker", "🫡", "<time", "Troi"] {
            assert!(!body.contains(drawn), "{drawn} in {body}");
            assert!(
                item.md().contains(drawn),
                "{drawn} not drawn in {}",
                item.md()
            );
        }
        assert!(!item.md().contains("<div"), "the box is drawn at read");
    }

    #[test]
    fn a_messages_recipients_and_labels_are_its_search_terms_and_its_documents_participants() {
        use crate::types::{Recipient, RecipientRole};
        let mut chat = mk_chat();
        let item = &mut chat.items[0];
        item.recipients = vec![
            Recipient {
                role: RecipientRole::To,
                display: "Deanna Troi".into(),
                handle: datalib_handle::Handle::email("Troi@Enterprise.org"),
                drawn: true,
            },
            Recipient {
                role: RecipientRole::Cc,
                display: "Ship's counsel".into(),
                handle: None,
                drawn: true,
            },
            Recipient {
                role: RecipientRole::Cc,
                display: "Worf".into(),
                handle: datalib_handle::Handle::email("worf@enterprise.org"),
                drawn: true,
            },
        ];
        item.labels = vec!["Inbox".into(), " ".into(), "Away team".into()];
        let supplied = row_terms_of(&chat);
        let terms: Vec<(&str, &str, &str)> = supplied
            .iter()
            .map(|(uuid, kind, value)| (uuid.as_str(), kind.as_str(), value.as_str()))
            .collect();
        let message = "33333333-3333-3333-3333-333333333333";
        let document = "22222222-2222-2222-2222-222222222222";
        assert_eq!(
            terms,
            [
                // Everyone in the document, on its own row: the author
                // and a recipient without a handle by the name shown,
                // the rest by handle, the reactor too.
                (document, "participant", "Picard"),
                (document, "participant", "Ship's counsel"),
                (document, "participant", "Will Riker"),
                (document, "participant", "email:troi@enterprise.org"),
                (document, "participant", "email:worf@enterprise.org"),
                (message, "cc", "email:worf@enterprise.org"),
                (message, "label", "Away team"),
                (message, "label", "Inbox"),
                (message, "to", "email:troi@enterprise.org"),
            ]
        );
        // The row keeps each recipient with the name the message showed,
        // one without a handle too, though it gives no term.
        let rows = rows_of(&test_profile(), &chat);
        let shown: Vec<(PersonRole, Option<String>, Option<String>)> = rows
            .iter()
            .find(|r| r.uuid == message)
            .unwrap()
            .people()
            .unwrap()
            .into_iter()
            .map(|p| (p.role, p.handle, p.name))
            .collect();
        let person = |role, handle: Option<&str>, name: &str| {
            (role, handle.map(str::to_string), Some(name.to_string()))
        };
        assert_eq!(
            shown,
            [
                person(
                    PersonRole::To,
                    Some("email:troi@enterprise.org"),
                    "Deanna Troi"
                ),
                person(PersonRole::Cc, None, "Ship's counsel"),
                person(PersonRole::Cc, Some("email:worf@enterprise.org"), "Worf"),
                person(PersonRole::Reacted, None, "Will Riker"),
            ]
        );
    }

    /// A source that has no name shows the address or number instead,
    /// which is no name for that person; any other name stays, even one
    /// that spells someone else's address, for the index to refuse.
    #[test]
    fn a_persons_own_address_shown_is_no_name() {
        let riker = datalib_handle::Handle::email("Riker@Enterprise.org");
        assert_eq!(shown_name(riker.as_ref(), " riker@enterprise.org"), None);
        assert_eq!(shown_name(riker.as_ref(), "Will Riker"), Some("Will Riker"));
        assert_eq!(
            shown_name(riker.as_ref(), "picard@enterprise.org"),
            Some("picard@enterprise.org")
        );
        assert_eq!(
            shown_name(None, "riker@enterprise.org"),
            Some("riker@enterprise.org")
        );
    }

    /// A tool call's author is the tool, and "Me" or "Unknown" is a
    /// stand-in, not a name: none of them took part in the conversation
    /// (`with:Bash`, `with:Me` matched every one). The account's own
    /// handle, where the source has it, still does.
    #[test]
    fn a_tool_and_a_stand_in_for_the_account_are_not_participants() {
        let mut chat = mk_chat();
        let picard = chat.items[0].clone();
        let mut tool = picard.clone();
        tool.message_uuid = "55555555-5555-5555-5555-555555555555".into();
        tool.author_display = "Bash".into();
        tool.reactions.clear();
        tool.is_aside = true;
        let mut me = picard.clone();
        me.message_uuid = "66666666-6666-6666-6666-666666666666".into();
        me.author_display = "Me".into();
        me.author_kind = AuthorKind::Account;
        me.reactions[0].reaction_uuid = "77777777-7777-7777-7777-777777777777".into();
        me.reactions[0].reactor_display = "Unknown".into();
        me.reactions[0].reactor_kind = AuthorKind::Unknown;
        me.author_handle = Some(datalib_handle::Handle::me());
        let mut me_by_handle = me.clone();
        me_by_handle.message_uuid = "88888888-8888-8888-8888-888888888888".into();
        me_by_handle.author_handle = datalib_handle::Handle::tel("+15550100001");
        me_by_handle.reactions.clear();
        chat.items = vec![picard, tool, me, me_by_handle];
        let participants: Vec<String> = row_terms_of(&chat)
            .into_iter()
            .filter(|(_, kind, _)| *kind == SearchTermKind::Participant)
            .map(|(_, _, value)| value)
            .collect();
        assert_eq!(participants, ["Picard", "Will Riker", "tel:+15550100001"]);
    }

    /// A heading ("Description") and a count of reactors ("3 people") are
    /// drawn where an author would be, but no row names them as its
    /// author; the count's row keeps the count.
    #[test]
    fn a_label_that_names_no_one_is_no_rows_author() {
        let mut chat = mk_chat();
        let item = &mut chat.items[0];
        item.author_display = "Description".into();
        item.author_kind = AuthorKind::NoAuthor;
        item.author_handle = None;
        item.reactions[0].reactor_display = "3 people".into();
        item.reactions[0].reactor_kind = AuthorKind::NoAuthor;
        item.reactions[0].reactor_handle = None;
        item.reactions[0].count = 3;
        let (message, reaction) = (
            item.message_uuid.clone(),
            item.reactions[0].reaction_uuid.clone(),
        );
        let profile = test_profile();
        let rows = rows_of(&profile, &chat);
        let row = |uuid: &str| rows.iter().find(|r| r.uuid == uuid).unwrap();
        assert_eq!(row(&message).author, None);
        assert_eq!(row(&reaction).author, None);
        assert_eq!(row(&reaction).item_count, Some(3));
        let md = page(&profile, &chat);
        assert!(
            md.contains("Description"),
            "the heading is still drawn: {md}"
        );
        assert!(md.contains("3 people"), "the count is still drawn: {md}");
    }

    /// A chat named by its people names them on its document's own row,
    /// by handle else by name, for the Subject cell to draw; a chat with
    /// a title names nobody.
    #[test]
    fn a_chat_named_by_its_people_names_them_on_its_document_row() {
        use crate::types::NamedPerson;
        let subject_terms = |chat: &WholeChat| -> Vec<(String, String)> {
            row_terms_of(chat)
                .into_iter()
                .filter(|(_, kind, _)| *kind == SearchTermKind::Subject)
                .map(|(uuid, _, value)| (uuid, value))
                .collect()
        };
        let mut chat = mk_chat();
        assert!(subject_terms(&chat).is_empty());
        chat.chat.named_after = vec![
            NamedPerson {
                shown: "Will Riker".into(),
                handle: datalib_handle::Handle::email("riker@enterprise.org"),
            },
            NamedPerson {
                shown: "Q".into(),
                handle: None,
            },
        ];
        let document = "22222222-2222-2222-2222-222222222222";
        assert_eq!(
            subject_terms(&chat),
            [
                (document.into(), "Q".into()),
                (document.into(), "email:riker@enterprise.org".into()),
            ]
        );
    }

    /// A chat carries no record of anyone: who reacted is a line on the
    /// message's row with the name shown, and the account's handles are
    /// lines on the document's own row, giving no search term.
    #[test]
    fn reactors_and_the_account_are_lines_on_the_rows() {
        let mut chat = mk_chat();
        let worf = datalib_handle::Handle::tel("+15550104040").unwrap();
        chat.items[0].reactions[0].reactor_handle = Some(worf.clone());
        chat.items[0].reactions[0].reactor_display = "Worf".into();
        chat.chat.account_handles = vec![
            datalib_handle::Handle::me(),
            datalib_handle::Handle::email("picard@enterprise.org").unwrap(),
        ];
        let rows = rows_of(&test_profile(), &chat);
        let lines = |uuid: &str| -> Vec<(PersonRole, Option<String>, Option<String>)> {
            rows.iter()
                .find(|r| r.uuid == uuid)
                .unwrap()
                .people()
                .unwrap()
                .into_iter()
                .map(|p| (p.role, p.handle, p.name))
                .collect()
        };
        assert_eq!(
            lines("33333333-3333-3333-3333-333333333333"),
            [(
                PersonRole::Reacted,
                Some(worf.as_str().to_string()),
                Some("Worf".to_string())
            )]
        );
        assert_eq!(
            lines("22222222-2222-2222-2222-222222222222"),
            [
                (
                    PersonRole::Account,
                    Some("email:picard@enterprise.org".to_string()),
                    None
                ),
                (PersonRole::Account, Some("me:self".to_string()), None),
            ]
        );
    }

    /// A problem the provider found while normalizing an item — a
    /// stamp that would not parse — reaches the store as a
    /// row on the document, keyed to the item, beside the builder's
    /// own rows.
    #[test]
    fn an_items_own_problems_become_document_rows_keyed_to_it() {
        use crate::types::own_stamp_ms;
        let profile = test_profile();
        let mut chat = mk_chat();
        let item = &mut chat.items[0];
        let ms = own_stamp_ms(
            Some("stardate 47988.1"),
            "created_at",
            |_| None,
            &mut item.problems,
        );
        assert_eq!(ms, None);
        assert_eq!(item.problems.len(), 1);
        let problems = document(&profile, &chat).problems;
        assert_eq!(problems.len(), 1, "{problems:?}");
        let p = &problems[0];
        assert_eq!(p.severity, Severity::Warning);
        assert_eq!(p.reason, Reason::CoercionFailed);
        assert_eq!(p.field.as_deref(), Some("created_at"));
        assert_eq!(p.sample, "stardate 47988.1");
        assert_eq!(p.scope_key, chat.chat.chat_uuid);
        assert_eq!(
            p.item_uuid.as_deref(),
            Some(chat.items[0].message_uuid.as_str())
        );
        // An absent stamp is an absence, not a problem.
        let mut none = Vec::new();
        assert_eq!(
            own_stamp_ms(None, "created_at", |_| Some(1), &mut none),
            None
        );
        assert_eq!(
            own_stamp_ms(Some("  "), "created_at", |_| Some(1), &mut none),
            None
        );
        assert!(none.is_empty());
    }

    /// A document counts only what was said: a system note and a tool call
    /// are in the transcript but are not messages, and a reaction is
    /// neither.
    #[test]
    fn a_documents_count_is_its_messages() {
        let profile = test_profile();
        let mut chat = mk_chat();
        chat.items.push(NormalizedChatItem {
            kind: ItemKind::System,
            author_kind: AuthorKind::Named,
            author_display: "Worf".to_string(),
            system_note: Some("Worf joined 🖖".to_string()),
            ..NormalizedChatItem::new(
                made_up("55555555-5555-5555-5555-555555555555"),
                Some(12442118420000),
            )
        });
        chat.items.push(aside_item(
            "66666666-6666-6666-6666-666666666666",
            "tricorder scan",
        ));
        let rows = rows_of(&profile, &chat);

        let by_kind = |k: &str| rows.iter().filter(|r| r.kind == k).collect::<Vec<_>>();
        let messages = by_kind(profile.message_kind.label());
        assert_eq!(messages.len(), 2);
        let counts: Vec<_> = messages.iter().map(|m| m.item_count).collect();
        assert_eq!(counts, [Some(1), None], "a system note is not a message");
        let tool = &by_kind("Tool Call")[0];
        assert_eq!(tool.item_count, None, "nor is a tool call");

        let doc = &by_kind(profile.chat_kind.label())[0];
        assert_eq!(doc.item_count, Some(1));

        let reaction = &by_kind(profile.reaction_kind.label())[0];
        assert_eq!(reaction.item_count, None);
    }

    #[test]
    fn renders_basic_text_item_with_reaction() {
        let profile = test_profile();
        let chat = mk_chat();
        let md = page(&profile, &chat);
        assert!(md.contains("Make it so."));
        assert!(md.contains("🫡 Will Riker"));
        assert!(md.contains("id=\"m-33333333"));
        assert!(md.contains("id=\"m-44444444"));
    }

    /// The header stays a real `##`: the UI's styles find a message's
    /// header by it (chat-common's README, "The message header").
    #[test]
    fn message_header_is_an_h2_with_a_hoverable_short_timestamp() {
        let chat = mk_chat();
        let md = page(&test_profile(), &chat);
        assert!(
            md.contains("## <span class=\"msg-author\">Picard</span> "),
            "{md}"
        );
        assert!(
            md.contains(
                "<time class=\"msg-ts\" datetime=\"2364-04-11T00:00:00Z\" \
                 title=\"2364-04-11 00:00:00 UTC\">Sat Apr 11th, 2364 at 00:00</time>"
            ),
            "{md}"
        );
    }

    /// A right-to-left override showed `evil.exe` as `exe.live`. Every
    /// chat source's titles, names, filenames and labels reach the page
    /// and the rows without one.
    #[test]
    fn bidi_controls_are_dropped_from_every_name_a_chat_shows() {
        const RLO: &str = "\u{202E}";
        let mut chat = mk_chat();
        chat.chat.display = format!("Bridge {RLO}werC");
        chat.chat.title = Some(format!("Orders {RLO}exe.live"));
        chat.chat.named_after = vec![NamedPerson {
            shown: format!("Q{RLO}"),
            handle: None,
        }];
        let item = &mut chat.items[0];
        item.author_display = format!("Pic{RLO}ard");
        item.labels = vec!["\u{2067}Away\u{2069}".to_string()];
        item.reactions[0].reactor_display = format!("Will {RLO}Riker");
        item.recipients = vec![crate::types::Recipient {
            role: crate::types::RecipientRole::To,
            display: format!("Wo{RLO}rf"),
            handle: None,
            drawn: true,
        }];
        item.kind = ItemKind::Attachment;
        item.attachments = vec![file(&format!("orders{RLO}fdp.exe"), None)];
        let docs = [document(&test_profile(), &chat)];
        let rows = serde_json::to_string(&docs[0].rows).unwrap();
        let md = docs[0].markdown();
        for text in [&md, &rows] {
            assert!(
                !text.contains(['\u{202E}', '\u{2067}', '\u{2069}']),
                "{text:?}"
            );
        }
        for shown in [
            "Orders exe.live",
            "Picard",
            "Away",
            "Will Riker",
            "Worf",
            "ordersfdp.exe",
        ] {
            assert!(md.contains(shown), "{shown:?} is missing: {md}");
        }
        assert!(rows.contains("Bridge werC"), "{rows}");
    }

    #[test]
    fn an_author_named_in_markup_cannot_break_out_of_the_header() {
        let mut chat = mk_chat();
        chat.items[0].author_display = "<script>x</script> & co".to_string();
        let md = page(&test_profile(), &chat);
        assert!(
            md.contains("&lt;script&gt;x&lt;/script&gt; &amp; co"),
            "{md}"
        );
        assert!(!md.contains("<script>"), "{md}");
    }

    /// A text message is what someone typed, so a `<b>` in it, a
    /// leading `#`, or a name that is markup, shows as those characters
    /// rather than restyling the page. The grid keeps the text as typed.
    #[test]
    fn every_plain_field_renders_escaped() {
        const MARKUP: &str = "<script>x</script> & co";
        let profile = RenderProfile {
            layout: Layout::Conversation,
            remote_media: None,
            ..test_profile()
        };
        let mut chat = mk_chat();
        let item = &mut chat.items[0];
        item.text = vec![Block::Plain(format!("{MARKUP}\n# not a heading"))];
        item.labels = vec![MARKUP.to_string()];
        item.reactions[0].reactor_display = MARKUP.to_string();
        let mut attachment = chat.items[0].clone();
        attachment.message_uuid = "66666666-6666-6666-6666-666666666666".to_string();
        attachment.kind = ItemKind::Attachment;
        attachment.text = vec![Block::Plain(MARKUP.to_string())];
        attachment.reactions = Vec::new();
        attachment.attachments = vec![NormalizedAttachment {
            mime_type: Some("image/png".to_string()),
            source_url: Some(MARKUP.to_string()),
            ..file(&format!("{MARKUP}].png"), None)
        }];
        let mut system = chat.items[0].clone();
        system.message_uuid = "77777777-7777-7777-7777-777777777777".to_string();
        system.kind = ItemKind::System;
        system.reactions.clear();
        system.system_note = Some(MARKUP.to_string());
        chat.items.extend([attachment, system]);

        let md = page(&profile, &chat);

        assert!(!md.contains("<script>"), "{md}");
        assert!(!md.contains(" & co"), "{md}");
        assert!(
            md.contains("\n&lt;script&gt;x&lt;/script&gt; &amp; co\n\\# not a heading\n"),
            "the body: {md}"
        );
        assert!(
            md.contains("<span class=\"msg-label\">&lt;script&gt;x&lt;/script&gt; &amp; co</span>"),
            "{md}"
        );
        assert!(
            md.contains("🫡 &lt;script&gt;x&lt;/script&gt; &amp; co</span>"),
            "the reactor: {md}"
        );
        assert!(
            md.contains(
                "<span class=\"file-missing\">&lt;script&gt;x&lt;/script&gt; &amp; co\\].png — "
            ),
            "the file name: {md}"
        );
        assert!(
            md.contains("*(source: &lt;script&gt;x&lt;/script&gt; &amp; co)*"),
            "{md}"
        );
        assert!(
            md.contains("— system: &lt;script&gt;x&lt;/script&gt; &amp; co</small>"),
            "{md}"
        );

        let typed = format!("{MARKUP}\n# not a heading");
        let rows = rows_of(&profile, &chat);
        assert!(
            rows.iter()
                .any(|r| r.preview == datalib_schema::datalib_nodes::preview(&typed)),
            "the grid's text is the text as typed"
        );
    }

    /// Markdown is the provider's to write: an assistant's reply keeps
    /// its emphasis and its code.
    #[test]
    fn markdown_text_is_written_as_given() {
        let mut chat = mk_chat();
        chat.items[0].text = vec![Block::Markdown("**Engage** `warp(9)`".to_string())];
        let md = page(&test_profile(), &chat);
        assert!(md.contains("\n**Engage** `warp(9)`\n"), "{md}");
    }

    /// A provider that lists its remote media draws each remote image a
    /// message loads by its key, held or not; a link is left alone, and
    /// the message's node keeps the text as written.
    #[test]
    fn a_remote_image_is_drawn_by_its_key_and_the_grid_keeps_the_text() {
        let typed = "Status: ![viewscreen](https://cdn.example/v.png) and [the log](https://example.com/log)";
        let mut chat = mk_chat();
        chat.items[0].text = vec![Block::Markdown(typed.to_string())];
        let profile = RenderProfile {
            remote_media: Some("test_remote_media"),
            ..test_profile()
        };
        let docs = [document(&profile, &chat)];
        let md = docs[0].markdown();
        let key =
            datalib_blob_store::ref_address(STEP, "test_remote_media", "https://cdn.example/v.png");
        assert!(
            md.contains(&format!(
                "![viewscreen]({key}) and [the log](https://example.com/log)"
            )),
            "{md}"
        );
        assert!(
            docs[0].rows.iter().any(|r| r.preview
                == datalib_schema::datalib_nodes::preview(
                    &datalib_etl_render::words::of_markdown(typed).text
                )),
            "the grid's words are the words of the text as typed"
        );
    }

    /// A system line built as one paragraph keeps what is in it: a call's
    /// line names who it was with by their chip.
    #[test]
    fn a_system_line_keeps_the_chip_in_it() {
        let mut chat = mk_chat();
        let item = &mut chat.items[0];
        item.kind = ItemKind::System;
        item.system_note = None;
        item.text = vec![Block::Para(vec![
            blocks::text("Missed call — "),
            blocks::chip(
                "Worf",
                &datalib_handle::Handle::tel("+12025550102").unwrap(),
            ),
        ])];
        let md = page(&test_profile(), &chat);
        assert!(
            md.contains(
                "— system: Missed call — [Worf](tel:+12025550102 \"Worf (+12025550102)\")</small>*"
            ),
            "{md}"
        );
    }

    /// Every stamp in a rendered document is hoverable, not just the
    /// one in a message header. A system line and an orphan reaction
    /// each state their instant to the second in `title`, where the
    /// short form on screen has only minutes.
    #[test]
    fn every_timestamp_carries_the_full_instant() {
        let mut chat = mk_chat();
        chat.items[0].kind = ItemKind::System;
        chat.items[0].system_note = Some("Worf joined".to_string());
        // Its reaction is ten seconds after the message, which only the long
        // form is precise enough to say.
        chat.absent = vec![absent()];
        let md = page(&test_profile(), &chat);

        assert!(
            md.contains(
                "*<small><time class=\"msg-ts\" datetime=\"2364-04-11T00:00:00Z\" \
                 title=\"2364-04-11 00:00:00 UTC\">Sat Apr 11th, 2364 at 00:00</time> \
                 \u{2014} system: Worf joined</small>*"
            ),
            "system line lost its hoverable instant:\n{md}"
        );
        assert!(
            md.contains("title=\"2364-04-11 00:00:10 UTC\">Sat Apr 11th, 2364 at 00:00</time>)"),
            "orphan reaction lost its hoverable instant:\n{md}"
        );
    }

    fn aside_item(uuid: &str, text: &str) -> NormalizedChatItem {
        NormalizedChatItem {
            author_kind: AuthorKind::Named,
            author_display: "tool".to_string(),
            text: vec![Block::Markdown(text.to_string())],
            kind_label: Some(Kind::new("Tool Call")),
            is_aside: true,
            ..NormalizedChatItem::new(made_up(uuid), Some(12442118400000))
        }
    }

    /// An assistant's thinking, folded as its tool calls are, has a row of
    /// its own, and the conversation's preview leaves it out.
    #[test]
    fn a_conversations_contents_leave_out_its_thinking() {
        let mut chat = mk_chat();
        let mut thinking = chat.items[0].clone();
        thinking.message_uuid = "thinking-1".into();
        thinking.is_aside = true;
        thinking.kind_label = Some(crate::kinds::LLM_THINKING);
        thinking.reactions.clear();
        thinking.text = vec![blocks::fold(
            vec![blocks::text("Thinking")],
            blocks::typed("Earl Grey?"),
        )];
        chat.items.insert(0, thinking);
        let rows = rows_of(&test_profile(), &chat);
        let preview = |document: bool| {
            let row = rows.iter().find(|r| r.is_document == document).unwrap();
            row.preview.clone()
        };
        assert_eq!(preview(false), "Earl Grey?");
        assert!(
            preview(true).starts_with("Make it so."),
            "{}",
            preview(true)
        );
    }

    /// A place no one named was a node that said nothing.
    #[test]
    fn a_shared_place_is_what_its_message_says() {
        let says = |name: Option<&str>, live| {
            let mut chat = mk_chat();
            chat.items[0].text.clear();
            let (name, lat, lon) = (name.map(String::from), 37.8, -122.47);
            let place = SharedPlace {
                name,
                lat,
                lon,
                live,
            };
            chat.items[0].place = Some(place);
            let rows = rows_of(&test_profile(), &chat);
            let uuid = &chat.items[0].message_uuid;
            let row = rows.into_iter().find(|r| r.uuid == *uuid);
            row.unwrap().preview
        };
        assert_eq!(says(None, true), "Live location: 37.8, -122.47");
        assert_eq!(says(Some("Ten Forward"), false), "Location: Ten Forward");
    }

    /// One `<details>` per *run*, not per aside — the whole point is
    /// that a turn's five tool steps cost the reader one line.
    #[test]
    fn adjacent_asides_share_one_collapsed_details() {
        let mut chat = mk_chat();
        let spoken = chat.items[0].clone();
        let mut answer = spoken.clone();
        answer.message_uuid = "answer".into();
        answer.reactions.clear();
        chat.items = vec![
            spoken.clone(),
            aside_item("aside-1", "first tool"),
            aside_item("aside-2", "second tool"),
            answer,
            aside_item("aside-3", "third tool"),
        ];
        let md = page(&test_profile(), &chat);

        assert_eq!(
            md.matches("<details class=\"tool-group\">").count(),
            2,
            "two runs, two wrappers: {md}"
        );
        assert!(md.contains("<summary>🛠 2 tool steps</summary>"), "{md}");
        assert!(md.contains("<summary>🛠 1 tool step</summary>"), "{md}");
        // Every aside keeps its own anchor inside the wrapper, so a
        // node still has something to scroll to.
        for uuid in ["aside-1", "aside-2", "aside-3"] {
            assert!(md.contains(&format!("id=\"m-{uuid}\"")), "{md}");
        }
    }

    /// Every unread item is marked, and only the first of them — here
    /// inside a run of asides — carries the "New" line's class.
    #[test]
    fn unread_items_are_marked_and_the_first_one_starts_the_new_line() {
        let mut chat = mk_chat();
        let spoken = chat.items[0].clone();
        let unread = |mut item: NormalizedChatItem, uuid: &str| {
            item.message_uuid = uuid.to_string();
            item.reactions.clear();
            item.unread = true;
            item
        };
        chat.items = vec![
            spoken.clone(),
            aside_item("aside-read", "read tool"),
            unread(aside_item("x", "unread tool"), "aside-unread"),
            unread(spoken, "spoken-unread"),
        ];
        let md = page(&test_profile(), &chat);

        let class_of = |uuid: &str| {
            let open = md
                .split('\n')
                .find(|l| l.contains(&format!("id=\"m-{uuid}\"")))
                .unwrap_or_else(|| panic!("no wrapper for {uuid}: {md}"));
            open.split("class=\"")
                .nth(1)
                .unwrap()
                .split('"')
                .next()
                .unwrap()
                .to_string()
        };
        assert_eq!(class_of("aside-read"), "msg msg--test");
        assert_eq!(
            class_of("aside-unread"),
            "msg msg--test unread first-unread"
        );
        assert_eq!(class_of("spoken-unread"), "msg msg--test unread");
        assert_eq!(md.matches("first-unread").count(), 1, "{md}");
    }

    /// In a chat, a person's messages within five minutes of each other
    /// go under one header; another author, a longer gap, a system event
    /// or the first unread message starts a new one. A conversation draws
    /// every header.
    #[test]
    fn a_chat_draws_one_header_over_a_run_of_one_persons_messages() {
        let mut chat = mk_chat();
        let first = chat.items[0].clone();
        let at = |uuid: &str, author: &str, minutes: i64| NormalizedChatItem {
            message_uuid: uuid.into(),
            author_display: author.into(),
            date_ms: first.date_ms.map(|ms| ms + minutes * 60_000),
            reactions: Vec::new(),
            ..first.clone()
        };
        let event = NormalizedChatItem {
            kind: ItemKind::System,
            system_note: Some("Worf joined".into()),
            ..at("event", "", 11)
        };
        let stand_in = |uuid: &str, minutes: i64| NormalizedChatItem {
            author_kind: AuthorKind::Unknown,
            ..at(uuid, "Unknown", minutes)
        };
        chat.items = vec![
            at("a", "Picard", 0),
            at("b", "Picard", 4),
            at("c", "Picard", 10),
            at("d", "Riker", 10),
            event,
            at("e", "Riker", 12),
            NormalizedChatItem {
                unread: true,
                ..at("f", "Riker", 13)
            },
            stand_in("g", 14),
            stand_in("h", 14),
        ];
        let class_of = |profile: &RenderProfile, uuid: &str| {
            document(profile, &chat)
                .drawn()
                .into_iter()
                .find_map(|n| match n {
                    Node::Piece {
                        uuid: Some(u),
                        class,
                        ..
                    } if u == uuid => class,
                    _ => None,
                })
                .unwrap()
        };
        let chat_profile = RenderProfile {
            layout: Layout::Chat,
            remote_media: None,
            ..test_profile()
        };
        let continued: Vec<&str> = ["a", "b", "c", "d", "event", "e", "f", "g", "h"]
            .into_iter()
            .filter(|u| class_of(&chat_profile, u).contains("msg--cont"))
            .collect();
        assert_eq!(continued, ["b"], "c is six minutes after b");
        assert_eq!(class_of(&chat_profile, "a"), "msg msg--test msg--chat");
        assert_eq!(
            class_of(&chat_profile, "f"),
            "msg msg--test msg--chat unread first-unread"
        );
        let md = page(&chat_profile, &chat);
        assert_eq!(
            md.matches("## ").count(),
            7,
            "all but b and the event: {md}"
        );
        assert!(!class_of(&test_profile(), "b").contains("msg--cont"));
    }

    /// A thread whose replies are still to be fetched read like a message
    /// nobody answered. Its first message now says how many replies there
    /// are, and how many the mirror does not hold yet.
    #[test]
    fn a_thread_says_how_many_replies_it_has_and_how_many_are_not_mirrored() {
        let line_of = |replies: Option<u64>, held: usize| {
            let mut chat = mk_chat();
            let items = &mut chat.items;
            items[0].replies = replies;
            let root = items[0].clone();
            items.truncate(1);
            items.extend((0..held).map(|i| NormalizedChatItem {
                message_uuid: format!("reply-{i}"),
                replies: None,
                reactions: Vec::new(),
                ..root.clone()
            }));
            let md = page(&test_profile(), &chat);
            md.lines()
                .find(|l| l.contains("msg-replies"))
                .map(str::to_string)
        };
        assert_eq!(
            line_of(Some(12), 3).as_deref(),
            Some("<span class=\"msg-replies\">12 replies · 9 not mirrored yet</span>")
        );
        assert_eq!(
            line_of(Some(1), 1).as_deref(),
            Some("<span class=\"msg-replies\">1 reply</span>")
        );
        assert_eq!(
            line_of(Some(2), 3).as_deref(),
            Some("<span class=\"msg-replies\">2 replies</span>"),
            "a reply held after upstream deleted it is none missing"
        );
        assert_eq!(line_of(Some(0), 0), None);
        assert_eq!(line_of(None, 0), None);
    }

    /// A chat is read as its heading, then one piece per item, each keyed
    /// by the item and in its box, a run of tool steps as one fold around
    /// its pieces.
    #[test]
    fn every_item_is_one_keyed_section_and_the_join_is_the_document() {
        let mut chat = mk_chat();
        let spoken = chat.items[0].clone();
        let mut answer = spoken.clone();
        answer.message_uuid = "answer".into();
        answer.reactions.clear();
        chat.items = vec![
            spoken.clone(),
            aside_item("aside-1", "first tool"),
            aside_item("aside-2", "second tool"),
            answer,
        ];
        let nodes = document(&test_profile(), &chat).drawn();
        let boxed = |n: &Node| match n {
            Node::Piece {
                uuid: Some(uuid),
                class: Some(class),
                ..
            } => {
                assert!(class.starts_with("msg msg--test"), "{class}");
                uuid.clone()
            }
            _ => panic!("not a message in its box: {n:?}"),
        };
        let [Node::Piece { uuid: None, md, .. }, first, Node::Fold { fold, pieces, .. }, last] =
            &nodes[..]
        else {
            panic!("{nodes:#?}")
        };
        assert!(md.starts_with("<h1 class=\"page-title\""), "{md}");
        assert_eq!(fold, "tool-group");
        assert_eq!(boxed(first), spoken.message_uuid);
        assert_eq!(
            pieces.iter().map(boxed).collect::<Vec<_>>(),
            ["aside-1", "aside-2"]
        );
        assert_eq!(boxed(last), "answer");
    }

    #[test]
    fn attachment_without_href_falls_back_to_placeholder() {
        let mut chat = mk_chat();
        chat.items[0] = NormalizedChatItem {
            kind: ItemKind::Attachment,
            text: vec![Block::Markdown("Viewscreen capture".to_string())],
            attachments: vec![NormalizedAttachment {
                mime_type: Some("image/jpeg".to_string()),
                byte_len: Some(384),
                source_url: Some("https://example/vscapture".to_string()),
                ..file("bridge-viewscreen.jpg", None)
            }],
            ..chat.items[0].clone()
        };
        let profile = test_profile();
        let md = page(&profile, &chat);
        assert!(md.contains("not downloaded"));
        assert!(md.contains("https://example/vscapture"));
    }

    /// An attachment with a key is linked at its key address whether or
    /// not its bytes are held, so the page does not change when they
    /// land; its source's own id for the file is percent-encoded there.
    #[test]
    fn an_attachment_with_a_key_is_linked_at_it_held_or_not() {
        let mut chat = mk_chat();
        chat.items[0].kind = ItemKind::Attachment;
        chat.items[0].attachments = vec![NormalizedAttachment {
            byte_len: Some(52 << 20),
            key: Some(crate::types::FileKey {
                edge: "test_attachments",
                file: "F\"07/x".to_string(),
            }),
            ..file("warp-core-schematic.pdf", Some("F\"07/x"))
        }];
        let draw = |blobs: &BlobBundle| holding(&test_profile(), &chat, blobs).body();
        let not_held = draw(&BlobBundle::default());
        assert!(
            not_held.contains(
                "📎 [warp-core-schematic.pdf](/data/enterprise/ingest/ref/test_attachments/F%2207%2Fx) — 52.0 MiB"
            ),
            "{not_held}"
        );
        assert!(!not_held.contains("file-missing"), "{not_held}");

        let mut blobs = BlobBundle::default();
        let bytes = held(&"a".repeat(64), 2048, "application/pdf");
        blobs.add_stored("F\"07/x", STEP, bytes, None);
        assert_eq!(draw(&blobs), not_held);
    }

    /// The images a message carries are its document's, under the
    /// message's row, by the type the blob store gives them, a part of a
    /// stored message among them: a file that is no image and one whose
    /// bytes are not held are not.
    #[test]
    fn a_message_carries_its_held_images() {
        let mut chat = mk_chat();
        chat.items[0].attachments = vec![
            file("nebula.png", Some("nebula")),
            file("nebula-again.png", Some("nebula-again")),
            file("orders.pdf", Some("orders")),
            file("not-yet.png", Some("not-yet")),
            file("in-a-message.png", Some("part")),
        ];
        let step = STEP;
        let mut blobs = BlobBundle::default();
        let nebula = "a".repeat(64);
        blobs.add_stored("nebula", step, held(&nebula, 9, "image/png"), None);
        blobs.add_stored("nebula-again", step, held(&nebula, 9, "image/png"), None);
        let orders = held(&"b".repeat(64), 9, "application/pdf");
        blobs.add_stored("orders", step, orders, None);
        let part = held(&"f".repeat(64), 9, "image/png");
        blobs.add_part("part", step, ("email_blobs", "eml"), part, None);
        let docs = [holding(&test_profile(), &chat, &blobs)];
        let row = "33333333-3333-3333-3333-333333333333".to_string();
        assert_eq!(
            docs[0].images,
            [
                RowImage {
                    row_uuid: row.clone(),
                    blake3: nebula,
                    blob_step: step.to_string(),
                    part_of: None,
                },
                RowImage {
                    row_uuid: row,
                    blake3: "f".repeat(64),
                    blob_step: step.to_string(),
                    part_of: Some(PartOf {
                        edge: "email_blobs".into(),
                        message: "eml".into(),
                    }),
                },
            ]
        );
    }

    /// An email's text links its parts, which no attachment lists: the
    /// pictures among them are the message's.
    #[test]
    fn a_message_carries_the_pictures_its_text_links() {
        let (step, key) = ("mail/ingest", ("email_blobs", "eml"));
        let mut blobs = BlobBundle::default();
        let part = |blake3: &str, content_type: &str| held(&blake3.repeat(64), 9, content_type);
        blobs.add_part("a", step, key, part("a", "image/png"), None);
        blobs.add_part("b", step, key, part("b", "text/html"), None);
        blobs.add_part("c", step, key, part("c", "image/png"), None);
        let mut item = mk_chat().items.remove(0);
        item.carries = vec!["a".into(), "b".into(), "lost".into()];
        let row = item.message_uuid.clone();
        let chat = InChat {
            profile: &test_profile(),
            source_id: "test",
            files_in: step,
            document_uuid: "chat".into(),
            place_uuid: "place".into(),
            upstream_account: None,
        };
        let parts = chat.message(item, OrderKey::default(), &blobs).unwrap();
        assert_eq!(
            parts[0].images,
            [RowImage {
                row_uuid: row,
                blake3: "a".repeat(64),
                blob_step: step.to_string(),
                part_of: Some(PartOf {
                    edge: "email_blobs".into(),
                    message: "eml".into(),
                }),
            }]
        );
    }

    /// A version of the conversation the account left is kept, folded
    /// in where it forked; a version left inside it folds inside it.
    #[test]
    fn another_version_folds_where_it_forked() {
        let mut chat = mk_chat();
        let base = chat.items[0].clone();
        let item = |id: &str, branch: &[&str]| NormalizedChatItem {
            reply_to: None,
            message_uuid: id.to_string(),
            text: vec![Block::Markdown(format!("text of {id}"))],
            branch: branch.iter().map(|b| b.to_string()).collect(),
            reactions: Vec::new(),
            ..base.clone()
        };
        chat.items = vec![
            item("q-original", &["q-original"]),
            item("a-first", &["q-original", "a-first"]),
            item("a-retried", &["q-original"]),
            item("q-edited", &[]),
            item("a-edited", &[]),
        ];
        let md = page(&test_profile(), &chat);
        let at = |needle: &str| {
            md.find(needle)
                .unwrap_or_else(|| panic!("{needle} in {md}"))
        };
        assert!(md.contains("Another version · 3 messages"));
        assert!(md.contains("Another version · 1 message<"));
        assert!(at("Another version · 3") < at("text of q-original"));
        assert!(at("text of a-first") < at("text of a-retried"));
        assert!(at("text of a-retried") < at("text of q-edited"));
        assert_eq!(md.matches("<details class=\"branch\">").count(), 2);
        assert_eq!(md.matches("</details>").count(), 2);
        let between = &md[at("text of a-retried")..at("text of q-edited")];
        assert!(
            between.contains("</details>"),
            "the outer version closes before the edit"
        );

        let rows = rows_of(&test_profile(), &chat);
        assert_eq!(rows.len(), 6, "every version keeps its own node");
        assert!(
            rows[0].preview.starts_with("text of q-edited"),
            "the document's text is the version shown: {}",
            rows[0].preview
        );
    }

    #[test]
    fn chat_source_url_surfaces_in_title_and_chat_datalib_node() {
        let profile = test_profile();
        let mut chat = mk_chat();
        chat.chat.source_url = Some("https://example.com/post/42".to_string());

        // Title gets the `↗` source link.
        let md = page(&profile, &chat);
        assert!(
            md.contains("class=\"source-link\"") && md.contains("https://example.com/post/42"),
            "title carries the source linkout: {md}"
        );

        // The chat-level node (first row) carries it too.
        let rows = rows_of(&profile, &chat);
        assert_eq!(rows[0].kind, profile.chat_kind);
        assert_eq!(
            rows[0].source_url.as_deref(),
            Some("https://example.com/post/42")
        );
    }

    /// A message whose code block never closes, typed or cut short,
    /// turned every message after it into that code.
    #[test]
    fn a_block_one_message_leaves_open_stays_in_that_message() {
        let profile = test_profile();
        let mut chat = mk_chat();
        let mut next = chat.items[0].clone();
        next.message_uuid = "55555555-5555-5555-5555-555555555555".to_string();
        next.reactions.clear();
        chat.items[0].text = vec![Block::Markdown("```rust\nfn main() {".to_string())];
        chat.items.push(next);

        let md = page(&profile, &chat);
        let (first, second) = md
            .split_once("id=\"m-55555555")
            .expect("the second message's wrapper");
        let fences = first.lines().filter(|l| l.starts_with("```")).count();
        assert_eq!(fences % 2, 0, "every fence before it is closed: {md}");
        assert!(second.contains("Make it so."), "{md}");
    }

    /// A chat with no title of its own is headed by its name alone, not
    /// "WhatsApp · WhatsApp user …0108"; a provider's title wins.
    #[test]
    fn a_chat_is_headed_by_its_title_else_its_name() {
        let mut chat = mk_chat();
        chat.chat.display = "WhatsApp user …0108".to_string();
        assert_eq!(chat_heading(&chat.chat), "WhatsApp user …0108");
        chat.chat.title = Some("#bridge: Make it so.".to_string());
        assert_eq!(chat_heading(&chat.chat), "#bridge: Make it so.");
    }

    /// An email's subject is its chat's name and is in none of its
    /// messages, so when the name was cut to a heading's length, the words
    /// past the cut could not be searched for. The front matter keeps the
    /// whole line as `title`, which the search index takes as its title.
    #[test]
    fn a_cut_name_keeps_its_whole_line_in_the_front_matter() {
        let front_of = |chat: &WholeChat| -> (Vec<(String, String)>, Option<String>) {
            let doc = document(&test_profile(), chat);
            let facts = doc
                .front
                .facts()
                .iter()
                .map(|f| match &f.value {
                    datalib_etl_render::front_matter::FrontValue::Name(v) => {
                        (f.key.clone(), v.clone())
                    }
                    other => (f.key.clone(), format!("{other:?}")),
                })
                .filter(|(key, _)| key == "name" || key == "title")
                .collect();
            (facts, doc.rows[0].name.clone())
        };
        let subject = "Senior staff: the warp core breach drill moves to Thursday, \
                       bring the dilithium inventory and Geordi's plasma flow figures";
        let mut chat = mk_chat();
        chat.chat.display = subject.to_string();
        chat.chat.title = Some(subject.to_string());
        let (facts, name) = front_of(&chat);
        let cut = first_line_name(subject).unwrap();
        assert!(cut.ends_with('…') && !cut.contains("plasma"), "{cut}");
        assert_eq!(
            facts,
            [
                ("name".into(), cut.clone()),
                ("title".into(), subject.into())
            ]
        );
        assert_eq!(name, Some(cut));

        let (facts, _) = front_of(&mk_chat());
        assert_eq!(facts, [("name".into(), "Bridge Crew".into())]);
    }

    /// A message's own link is in its header and on its row, and its own
    /// kind is its row's.
    #[test]
    fn a_messages_own_link_and_kind_are_its_rows() {
        let mut chat = mk_chat();
        let url = "https://slack.example/p123";
        chat.items[0].source_url = Some(url.to_string());
        chat.items[0].kind_label = Some(Kind::new("LLM Response"));
        let doc = document(&test_profile(), &chat);
        let md = doc.body();
        assert!(
            md.contains("class=\"source-link\"") && md.contains(url),
            "{md}"
        );
        assert_eq!(doc.rows[1].source_url.as_deref(), Some(url));
        assert_eq!(doc.rows[1].kind, "LLM Response");
    }

    /// A chat's own kind reaches its document, so a key that finds it (a
    /// named Google Chat space, by `channel:`) finds it by name.
    #[test]
    fn a_chat_s_own_kind_is_its_document_s() {
        let channel = Kind::new("Test Channel").found_by(datalib_schema::kinds::NodeKey::Channel);
        let mut chat = mk_chat();
        chat.chat.kind = Some(channel);
        let docs = [document(&test_profile(), &chat)];
        let row = docs[0].rows.iter().find(|r| r.is_document).unwrap();
        assert_eq!(
            (row.kind.as_str(), row.search_key.as_deref(), row.is_place),
            ("Test Channel", Some("channel"), true)
        );
    }

    /// An item upstream never stamped must reach the grid with a null
    /// stamp, not a real-looking `1970-01-01T00:00:00+00:00`.
    #[test]
    fn undated_item_gets_a_null_created_at_not_the_epoch() {
        let profile = test_profile();
        let mut chat = mk_chat();
        chat.items[0].date_ms = None;
        chat.items[0].reactions[0].date_ms = None;

        let rows = rows_of(&profile, &chat);
        for r in &rows {
            assert_eq!(
                r.created_at, None,
                "{} row fabricated a timestamp: {:?}",
                r.kind, r.created_at
            );
        }
        assert!(
            !rows.iter().any(|r| r
                .created_at
                .as_deref()
                .is_some_and(|t| t.starts_with("1970"))),
            "no row may carry an epoch stand-in",
        );
    }

    /// The chat row is the one document row, created at the first
    /// message and modified at the last change — here the reaction,
    /// which lands ten seconds after the only message.
    #[test]
    fn chat_row_is_the_document_and_brackets_its_messages() {
        let profile = test_profile();
        let rows = rows_of(&profile, &mk_chat());
        let docs: Vec<&DatalibNode> = rows.iter().filter(|r| r.is_document).collect();
        assert_eq!(docs.len(), 1, "{rows:?}");
        let chat = docs[0];
        assert_eq!(chat.kind, profile.chat_kind);
        assert_eq!(chat.created_at.as_deref(), Some("2364-04-11T00:00:00Z"));
        assert_eq!(chat.modified_at.as_deref(), Some("2364-04-11T00:00:10Z"));
        for r in rows.iter().filter(|r| !r.is_document) {
            assert!(
                r.modified_at.is_none(),
                "{} row: {:?}",
                r.kind,
                r.modified_at
            );
        }
    }

    /// The document's row and its message's row wrote `+00:00` whatever
    /// clock the message was written on; a reaction names none.
    #[test]
    fn rows_keep_the_clock_their_message_was_written_on() {
        let profile = test_profile();
        let mut chat = mk_chat();
        chat.items[0].date_offset_secs = Some(3600);
        let rows = rows_of(&profile, &chat);
        let doc = rows.iter().find(|r| r.is_document).unwrap();
        assert_eq!(doc.created_at.as_deref(), Some("2364-04-11T01:00:00+01:00"));
        assert_eq!(doc.modified_at.as_deref(), Some("2364-04-11T00:00:10Z"));
        let message = rows
            .iter()
            .find(|r| r.uuid == chat.items[0].message_uuid)
            .unwrap();
        assert_eq!(
            message.created_at.as_deref(),
            Some("2364-04-11T01:00:00+01:00")
        );
    }

    /// A chat nothing is said in has no time, not 1970.
    #[test]
    fn an_empty_chats_row_has_no_timestamp() {
        let profile = test_profile();
        let mut chat = mk_chat();
        chat.items.clear();

        let rows = rows_of(&profile, &chat);
        assert_eq!(rows.len(), 1, "only the chat-level row");
        assert_eq!(rows[0].created_at, None);
    }

    /// A chat whose first message is undated takes the earliest time there
    /// is.
    #[test]
    fn chat_row_takes_the_earliest_real_timestamp() {
        let profile = test_profile();
        let mut chat = mk_chat();
        let dated = chat.items[0].clone();
        let mut undated = dated.clone();
        undated.message_uuid = "55555555-5555-5555-5555-555555555555".to_string();
        undated.date_ms = None;
        undated.reactions.clear();
        chat.items = vec![undated, dated];

        let rows = rows_of(&profile, &chat);
        assert_eq!(rows[0].created_at.as_deref(), Some("2364-04-11T00:00:00Z"),);
    }

    #[test]
    fn undated_item_renders_words_not_a_fake_date_in_markdown() {
        let profile = test_profile();
        let mut chat = mk_chat();
        chat.items[0].date_ms = None;
        let md = page(&profile, &chat);
        assert!(md.contains("(no timestamp)"), "{md}");
        assert!(!md.contains("1970"), "{md}");
    }

    /// A reactor with a handle resolves to a contact as an author does,
    /// so the bullet carries a chip link; one without stays the name.
    #[test]
    fn a_reactor_with_a_handle_is_a_chip_link() {
        use crate::types::NormalizedReaction;
        let r = |handle, display: &str| NormalizedReaction {
            count: 1,
            reaction_uuid: "r".into(),
            reactor_handle: handle,
            reactor_display: display.into(),
            reactor_kind: AuthorKind::Named,
            emoji: "🖖".into(),
            image: None,
            date_ms: None,
            source_ref: None,
        };
        let drawn = |i: Inline| blocks::draw(&[Block::Para(vec![i])]).trim_end().to_string();
        assert_eq!(
            drawn(reactor(&r(
                datalib_handle::Handle::email("riker@enterprise.org"),
                "Will Riker"
            ))),
            "[Will Riker](mailto:riker@enterprise.org \"Will Riker <riker@enterprise.org>\")"
        );
        assert_eq!(drawn(reactor(&r(None, "[Me]"))), "\\[Me\\]");
    }

    #[test]
    fn recipients_line_names_each_with_its_handle_and_escapes_what_it_shows() {
        use crate::types::{Recipient, RecipientRole};
        let r = |role, display: &str, addr: &str| Recipient {
            role,
            display: display.to_string(),
            handle: datalib_handle::Handle::email(addr),
            drawn: true,
        };
        let line = datalib_etl_render::item::recipients_line(&addressed(&[
            r(RecipientRole::Cc, "<Q>", "q@continuum.org"),
            r(RecipientRole::To, "Will Riker", "riker@enterprise.org"),
            r(RecipientRole::To, "Deanna Troi", "not an address"),
        ]))
        .unwrap();
        assert_eq!(
            line,
            "<span class=\"msg-recipients\"><span class=\"msg-recipients-role\">To</span> \
             [Will Riker](mailto:riker@enterprise.org \"Will Riker <riker@enterprise.org>\"), \
             <span class=\"msg-recipient\">Deanna Troi</span>; \
             <span class=\"msg-recipients-role\">Cc</span> \
             [&lt;Q&gt;](mailto:q@continuum.org \"<Q> <q@continuum.org>\")</span>"
        );
        assert_eq!(datalib_etl_render::item::recipients_line(&[]), None);
    }

    /// A text's recipient is the thread's other side: it reaches the
    /// search and the document's participants without a To line on
    /// every message saying what the conversation already does.
    #[test]
    fn a_recipient_not_drawn_is_searched_but_not_shown() {
        use crate::types::{Recipient, RecipientRole};
        let troi = Recipient {
            role: RecipientRole::To,
            display: "Deanna Troi".into(),
            handle: datalib_handle::Handle::tel("+12025550103"),
            drawn: false,
        };
        assert_eq!(addressed(std::slice::from_ref(&troi)), Vec::new());

        let mut chat = mk_chat();
        chat.items[0].recipients = vec![troi];
        let md = page(&test_profile(), &chat);
        assert!(!md.contains("msg-recipients"), "{md}");
        let terms: Vec<(String, String)> = row_terms_of(&chat)
            .into_iter()
            .map(|(_, kind, value)| (kind.as_str().to_string(), value))
            .collect();
        assert!(terms.contains(&("to".into(), "tel:+12025550103".into())));
        assert!(terms.contains(&("participant".into(), "tel:+12025550103".into())));
    }

    /// A backup's incoming message is to the account: `to:me` finds it,
    /// but "Me" is in every conversation, so it names no participant and
    /// draws no recipients line.
    #[test]
    fn a_message_to_the_account_is_searched_as_to_me_and_takes_no_part() {
        let mut chat = mk_chat();
        chat.items[0].recipients = vec![crate::types::Recipient::the_account()];
        let md = page(&test_profile(), &chat);
        assert!(!md.contains("msg-recipients"), "{md}");
        let terms: Vec<(String, String)> = row_terms_of(&chat)
            .into_iter()
            .map(|(_, kind, value)| (kind.as_str().to_string(), value))
            .collect();
        assert!(
            terms.contains(&("to".into(), "me:self".into())),
            "{terms:?}"
        );
        assert!(
            !terms.iter().any(|(kind, value)| kind == "participant"
                && (value == "me:self" || value == "Me")),
            "{terms:?}"
        );
    }

    /// A blank line in a name once ended the recipients line and
    /// markdown read the rest of the name (#992); the line is a
    /// paragraph now, which a blank line would end just the same.
    #[test]
    fn a_recipient_with_a_blank_line_in_the_name_stays_in_the_line() {
        use crate::types::{Recipient, RecipientRole};
        let line = datalib_etl_render::item::recipients_line(&addressed(&[Recipient {
            role: RecipientRole::To,
            display: "Worf\n\n[x](https://e.test)".to_string(),
            handle: None,
            drawn: true,
        }]))
        .unwrap();
        assert!(!line.contains('\n'), "{line}");
    }

    /// A front-matter value from upstream cannot end its line, or the
    /// block, whatever it holds (#992).
    #[test]
    fn front_matter_values_stay_on_their_lines() {
        let mut chat = mk_chat();
        chat.chat.display = "a\n---\nb".into();
        chat.chat.external_id = Some("e\nname: forged".into());
        chat.chat.title = Some("t\n---".into());
        let front = document(&test_profile(), &chat).markdown();
        let lines: Vec<&str> = front.lines().collect();
        let close = lines[1..].iter().position(|l| *l == "---").expect("closes") + 1;
        for line in &lines[1..close] {
            assert!(
                line.split_once(": ").is_some_and(|(k, _)| !k.contains(' ')),
                "{front}"
            );
        }
        assert!(
            lines[close + 1..].iter().all(|l| !l.starts_with("name:")),
            "{front}"
        );
    }
}
