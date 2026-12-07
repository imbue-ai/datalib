//! `render_all` — drives every chat's documents through
//! [`render_one`] and hands each rendered document to the
//! `on_doc_complete` callback its caller passes in.

use std::collections::HashMap;

use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::edges::{EdgeKind, EdgeRow};
use datalib_schema::kinds::Kind;
use datalib_schema::node_filings::FilingRow;
use datalib_schema::sections::{AddressRole, Addressee, ItemForm, Reaction};

/// Default `upstream_entity_kind` for a chat/thread-level row — the
/// value most providers put in [`RenderProfile::chat_entity_kind`].
pub const ENTITY_KIND_CONVERSATION: &str = "conversation";

/// The markdown layout in this file has its own version, beside the
/// provider's [`RenderProfile::render_version`].
///
/// **Bump this whenever `render_markdown` changes what it writes.**
/// Without it, changing the shared layout means editing the version
/// constant in every chat provider by hand and re-rendering nothing in
/// the one you forget. It reaches the render step as a render param
/// ([`layout_params`]), so a bump renders every document again the way
/// any param change does. The provider's own number stays its own —
/// `datalib_step`'s render step checks that every version stored on
/// disk is one its processors declare, so this must not be mixed into
/// the stored value.
///
/// It also covers what `render_markdown` writes beside the markdown,
/// the rows' people and search terms among them: a change only there
/// still needs every document rendered again for an existing root to
/// hold it. v10 was such a change: it moved only the
/// `source_contacts` rows (`people.rs` counts reactors).
/// v12: the people baseline counts a reactor to a message not in
/// the mirror, which moves only the `source_contacts` rows.
/// v13: an attachment's size comes from its bytes when the provider
/// gave none, lost bytes are a `blob_missing` problem, and the versions
/// a conversation left fold in as `<details class="branch">`.
/// v14: an email's Bcc shows on its recipients line, and it and each
/// message's mentions are `supplied_search_terms` rows.
/// v15: a document's own row names everyone who took part in it
/// (`participant` terms), so `is:document with:…` finds conversations.
/// v16: a chat's conversation name is its subject alone; `channel` is
/// left to sources that file a row somewhere else.
/// v17: a chat named by its people names them on its document's own row
/// (`subject` terms), so the Subject cell draws them as chips.
/// v18: participants are who wrote a message, never a tool call or a
/// stand-in label ("Me", "Unknown"; `AuthorKind`).
/// v19: an item with attachments draws its labels too.
/// v20: an attachment its source's blob store holds is linked at its
/// `/data/…` address rather than copied beside the page.
/// v21: so is a person's photo.
/// v22: the account's own messages are "Me", a chip of the `me:self`
/// handle, whatever stand-in the source used ("User", "Human").
/// v23: a message's time is on the clock its source wrote it on, and a
/// time whose source names no clock says so (`Z`), in the header
/// and in the row's `created_at`.
/// v24: a `Markdown` body that leaves a fence or an HTML block open is
/// closed at its end, so the messages after it are not swallowed.
/// v25: titles, names, filenames and labels lose their bidi controls.
/// v26: a chat is one document; the front matter has no `period`, and
/// no title says which months it holds.
/// v27: a chat is drawn in the chat layout: no box per message, one
/// header over a run of one person's messages, reactions as pills.
/// v28: an attachment the source does not hold is one `span.file-missing`,
/// naming the file by `data-ref` where its source fetches one on request.
/// v30: a document carries no record of a person. Its own row names the
/// account's handles, and each message row who reacted to it.
/// v31: a document's own node says what its row says: a chat with no
/// upstream id is still a `conversation` upstream, and a document that
/// is part of a chat carries the chat's name.
/// v32: kinds in Title Case; a chat's name is kept to one line.
/// v33: a name the cut shortened keeps its whole line as the front
/// matter's `title`.
pub const LAYOUT_VERSION: u32 = 33;

/// What every chat-common provider declares through
/// `RenderProcessor::render_params`, merged with its own knobs: the
/// layout version, so a bump to it re-renders the source.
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

use anyhow::{Context, Result};
use datalib_etl::blob_cas::{BlobBundle, Held};
use datalib_etl::progress::Progress;
use datalib_etl::remote_media::Text;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::item::{self, Item};
use datalib_etl_render::message::{chip_link, timestamp_html};
use datalib_etl_render::section::{msg_class, Section};
use datalib_etl_render::title::{first_line, first_line_name, Title};
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::problems::{Outcome, Problem, ProblemRow, Reason, Scope, Stage};
use datalib_schema::providers::Provider;
use datalib_schema::row_images::{PartOf, RowImage};
use datalib_schema::row_people::{PersonRole, RowPerson};
use datalib_schema::search_terms::{SearchTerm, SearchTermKind};

use crate::types::{
    AuthorKind, ItemKind, NamedPerson, NormalizedChat, NormalizedChatItem, NormalizedDoc,
};
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::html::{
    close_open_blocks, escape_attr, escape_md_block, escape_md_inline, md_code_span, md_link_dest,
    missing_file, without_bidi_controls,
};

/// What a provider's [`NormalizedChatItem::text`] is: what a person
/// typed, or markdown. The renderer escapes the first where it becomes
/// markup, so a text message saying `<b>hi</b>` shows those characters;
/// the second it writes as it is. Either way the grid's search text is
/// the text as given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextFormat {
    /// A text message, a comment: nothing in it is markup.
    Plain,
    /// Markdown — an assistant's reply, or markdown the provider built
    /// itself, having escaped the plain text it put inside.
    Markdown,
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
    /// new field on datalib_nodes). The chat-common renderer stamps this
    /// into the store so a re-run knows to invalidate stale docs.
    pub render_version: u32,
    /// What every item's `text` is.
    pub text_format: TextFormat,
    /// How its documents are laid out for reading.
    pub layout: Layout,
    /// The edge of its remote media (`<source>_remote_media`), for a
    /// provider whose download lists what its markdown loads from other
    /// hosts: each such image is named by its key, held or not.
    pub remote_media: Option<&'static str>,
}

/// How a provider's documents are laid out for reading
/// (docs/dev/plans/completed/document_viewer_from_blocks.md, step 7).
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

/// How long after a person's message their next one still goes under the
/// same header in a chat.
const RUN_GAP_MS: i64 = 5 * 60 * 1000;

#[derive(Debug, Default, Clone)]
pub struct RenderSummary {
    pub docs_total: usize,
    pub docs_rendered: usize,
    pub items_rendered: usize,
    pub reactions_rendered: usize,
    /// Every chat rendered, with what it was built from — the render units
    /// the caller declares through `RenderCtx::declare_render_unit`. A chat
    /// handed in that produced nothing is here too, which is how its
    /// old documents are deleted.
    pub render_units: RenderUnits,
}

pub use datalib_etl_render::inputs::{RenderUnit, RenderUnits};

#[allow(clippy::too_many_arguments)]
pub fn render_all(
    profile: &RenderProfile,
    chats: &[NormalizedChat],
    source_id: &str,
    blob_step: &str,
    blobs_by_chat: &HashMap<String, BlobBundle>,
    progress: &Progress,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
) -> Result<RenderSummary> {
    let docs_total = chats.iter().map(|c| c.render_units.len()).sum();
    let mut renderer = ChatRenderer::new(
        profile,
        source_id,
        blob_step,
        docs_total,
        progress,
        on_doc_complete,
    );
    let empty_bundle = BlobBundle::default();
    for chat in chats {
        let bundle = blobs_by_chat.get(&chat.id).unwrap_or(&empty_bundle);
        renderer.render_chat(chat, bundle)?;
    }
    Ok(renderer.finish())
}

/// [`render_all`] one chat at a time, for a provider whose chats are
/// expensive to build: building each just before it renders puts the
/// first document in the store at once rather than after every chat
/// has been built, and holds one chat's bodies in memory, not all.
pub struct ChatRenderer<'a> {
    profile: &'a RenderProfile,
    source_id: &'a str,
    blob_step: &'a str,
    progress: &'a Progress,
    on_doc_complete: &'a mut dyn FnMut(RenderedDocument) -> Result<()>,
    summary: RenderSummary,
}

impl<'a> ChatRenderer<'a> {
    pub fn blob_step(&self) -> &'a str {
        self.blob_step
    }

    /// `docs_total` is set as the progress bar's total straight away.
    /// `blob_step` is the step whose blob store holds the chats' files,
    /// the one whose raw store they were read from
    /// ([`datalib_etl::blob_cas::step_of_tree`]).
    pub fn new(
        profile: &'a RenderProfile,
        source_id: &'a str,
        blob_step: &'a str,
        docs_total: usize,
        progress: &'a Progress,
        on_doc_complete: &'a mut dyn FnMut(RenderedDocument) -> Result<()>,
    ) -> Self {
        progress.set_length(Some(docs_total as u64));
        Self {
            profile,
            source_id,
            blob_step,
            progress,
            on_doc_complete,
            summary: RenderSummary {
                docs_total,
                ..Default::default()
            },
        }
    }

    pub fn render_chat(&mut self, chat: &NormalizedChat, bundle: &BlobBundle) -> Result<()> {
        self.render_chat_carrying(chat, bundle, &[])
    }

    /// [`ChatRenderer::render_chat`], each message carrying the files
    /// `carried` names besides its attachments.
    pub fn render_chat_carrying(
        &mut self,
        chat: &NormalizedChat,
        bundle: &BlobBundle,
        carried: &[Carried],
    ) -> Result<()> {
        self.summary.render_units.push(RenderUnit {
            key: chat.id.clone(),
            inputs: chat.inputs.clone(),
        });
        let shown = chat_names_shown(chat);
        for doc in &chat.render_units {
            let (items, reactions) = render_one(
                self.profile,
                &shown,
                doc,
                self.source_id,
                &Files {
                    step: self.blob_step,
                    bundle,
                    carried,
                },
                &mut *self.on_doc_complete,
            )?;
            self.summary.docs_rendered += 1;
            self.summary.items_rendered += items;
            self.summary.reactions_rendered += reactions;
            self.progress.inc(1);
        }
        Ok(())
    }

    /// The chats rendered since the last call, for a provider that
    /// declares them a page at a time rather than holding every one.
    pub fn take_render_units(&mut self) -> RenderUnits {
        std::mem::take(&mut self.summary.render_units)
    }

    pub fn finish(self) -> RenderSummary {
        self.summary
    }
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

/// `chat` without its documents, its title and names without bidi
/// controls ([`without_bidi_controls`]): every page and row reads them
/// from here.
fn chat_names_shown(chat: &NormalizedChat) -> NormalizedChat {
    let shown = |s: &Option<String>| s.as_deref().map(without_bidi_controls);
    NormalizedChat {
        id: chat.id.clone(),
        containers: chat.containers.clone(),
        filed_under: chat.filed_under.clone(),
        chat_uuid: chat.chat_uuid.clone(),
        display: without_bidi_controls(&chat.display),
        title: shown(&chat.title),
        author: shown(&chat.author),
        external_id: chat.external_id.clone(),
        upstream_account: chat.upstream_account.clone(),
        source_url: chat.source_url.clone(),
        render_units: Vec::new(),
        named_after: chat
            .named_after
            .iter()
            .map(|p| NamedPerson {
                shown: without_bidi_controls(&p.shown),
                handle: p.handle.clone(),
            })
            .collect(),
        account_handles: chat.account_handles.clone(),
        inputs: chat.inputs.clone(),
    }
}

/// The names in a document — authors, recipients, reactors, attachment
/// filenames, labels — without bidi controls.
fn doc_names_shown(doc: &mut NormalizedDoc) {
    for item in &mut doc.items {
        item.author_display = without_bidi_controls(&item.author_display);
        for r in &mut item.recipients {
            r.display = without_bidi_controls(&r.display);
        }
        for r in &mut item.reactions {
            r.reactor_display = without_bidi_controls(&r.reactor_display);
        }
        for a in &mut item.attachments {
            a.file_name = a.file_name.as_deref().map(without_bidi_controls);
        }
        for label in &mut item.labels {
            *label = without_bidi_controls(label);
        }
    }
}

/// The account's own messages and reactions, under whatever stand-in
/// the source gives them ("Me", "User", "Human"), as one person: "Me",
/// by the `me:self` handle where the source has none of its own.
fn the_account_as_me(doc: &mut NormalizedDoc) {
    for item in &mut doc.items {
        if item.author_kind == AuthorKind::Account {
            item.author_display = "Me".to_string();
            item.author_handle
                .get_or_insert_with(datalib_handle::Handle::me);
        }
        for r in &mut item.reactions {
            if r.reactor_kind == AuthorKind::Account {
                r.reactor_display = "Me".to_string();
                r.reactor_handle
                    .get_or_insert_with(datalib_handle::Handle::me);
            }
        }
    }
}

/// Render one document; `(items, reactions)` rendered. Always: the
/// store writes what it is handed, and doltlite's content-addressed
/// tables carry no diff for a document that came out the same.
fn render_one(
    profile: &RenderProfile,
    chat: &NormalizedChat,
    doc: &NormalizedDoc,
    source_id: &str,
    files: &Files<'_>,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
) -> Result<(usize, usize)> {
    // Point each attachment at its file. Mutates a local copy of `doc` —
    // the same chat may be re-rendered into another render unit later.
    let mut resolved_doc = link_attachments(doc, files);
    the_account_as_me(&mut resolved_doc);
    doc_names_shown(&mut resolved_doc);
    let doc = &resolved_doc;

    let chat_title = chat_heading(chat);
    let sections = match (profile.remote_media, profile.text_format) {
        (Some(edge), TextFormat::Markdown) => {
            let shown = with_remote_media_named(doc, files.step, edge);
            render_markdown(profile, chat, &shown, &chat_title)
        }
        _ => render_markdown(profile, chat, doc, &chat_title),
    };

    let mut problems: Vec<ProblemRow> = Vec::new();
    let mut rows = build_datalib_nodes(profile, chat, doc, &chat_title, source_id, &mut problems);
    put_people_and_terms(chat, doc, &mut rows);
    let tree = tree_of(profile, chat, doc, source_id);
    place_rows(&mut rows, &doc.document_uuid, &tree);
    let edges = reply_edges(doc);
    let images = carried_images(doc, files, &rows);

    let items_rendered = doc
        .items
        .iter()
        .filter(|i| !matches!(i.kind, ItemKind::System) || i.text.is_some())
        .count();
    let reactions_rendered = doc.items.iter().map(|i| i.reactions.len()).sum();

    on_doc_complete(RenderedDocument {
        text_hash_blake3: None,
        document_uuid: doc.document_uuid.clone(),
        source_id: source_id.to_string(),
        upstream_cursor: None,
        render_unit_key: Some(chat.id.clone()),
        render_version: profile.render_version,
        rows,
        sections,
        front: front(profile, chat, doc),
        edges,
        contact: None,
        data_nodes: tree.data_nodes,
        filings: tree.filings,
        photos: Vec::new(),
        images,
        problems,
    })
    .with_context(|| format!("on_doc_complete {}", doc.document_uuid))?;

    Ok((items_rendered, reactions_rendered))
}

/// Where a document's files are: the step whose blob store holds them,
/// and what that store holds of this chat's.
struct Files<'a> {
    step: &'a str,
    bundle: &'a BlobBundle,
    carried: &'a [Carried],
}

/// A file a message carries that its attachments do not list: an email's
/// parts, which its own text links. Named by the `ref_id` the chat's
/// bundle holds it under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Carried {
    pub message_uuid: String,
    pub ref_id: String,
}

/// Set each attachment's `href`: its key address where it has a key,
/// which is the same whether or not the bytes are held, else its bytes'
/// address from the bundle. A size the provider does not know is the
/// held bytes'.
fn link_attachments(doc: &NormalizedDoc, files: &Files<'_>) -> NormalizedDoc {
    let blobs = files.bundle;
    let mut out = doc.clone();
    report_missing_bytes(&mut out, blobs);
    for item in &mut out.items {
        for att in &mut item.attachments {
            let held = att.ref_id.as_deref().and_then(|r| Some((r, blobs.get(r)?)));
            if let Some(key) = &att.key {
                att.href = Some(datalib_blob_store::ref_address(
                    files.step, key.edge, &key.file,
                ));
            } else if let Some(href) = held.and_then(|(ref_id, _)| blobs.href_for(ref_id)) {
                att.href = Some(href);
            }
            if att.byte_len.is_none() {
                att.byte_len = held.map(|(_, blob)| blob.byte_len as i64);
            }
        }
    }
    out
}

/// The images the document's messages carry, by their attachments and by
/// what `files` says each carries besides, whose bytes a blob store holds
/// as a row or as a part of a message it keeps, by the type the store
/// gives them, each under the message's row.
fn carried_images(doc: &NormalizedDoc, files: &Files<'_>, rows: &[DatalibNode]) -> Vec<RowImage> {
    let row_uuids: std::collections::HashSet<&str> = rows.iter().map(|r| r.uuid.as_str()).collect();
    let mut out: Vec<RowImage> = doc
        .items
        .iter()
        .filter(|item| row_uuids.contains(item.message_uuid.as_str()))
        .flat_map(|item| {
            let attached = item.attachments.iter().filter_map(|a| a.ref_id.as_deref());
            let linked = files
                .carried
                .iter()
                .filter(|c| c.message_uuid == item.message_uuid)
                .map(|c| c.ref_id.as_str());
            attached
                .chain(linked)
                .filter_map(|ref_id| files.bundle.get(ref_id))
                .filter(|blob| {
                    blob.content_type
                        .as_deref()
                        .is_some_and(|t| t.starts_with("image/"))
                })
                .map(move |blob| {
                    let (step, part_of) = match &blob.held {
                        Held::InStore { step } => (step, None),
                        Held::InMessage {
                            step,
                            edge,
                            message,
                        } => (
                            step,
                            Some(PartOf {
                                edge: edge.clone(),
                                message: message.clone(),
                            }),
                        ),
                    };
                    RowImage {
                        row_uuid: item.message_uuid.clone(),
                        blake3: blob.blake3.clone(),
                        blob_step: step.clone(),
                        part_of,
                    }
                })
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// `doc` as it is drawn, each remote image a message's markdown loads
/// pointing at its key; its grid rows keep the text as written.
fn with_remote_media_named(doc: &NormalizedDoc, step: &str, edge: &str) -> NormalizedDoc {
    let mut out = doc.clone();
    for item in &mut out.items {
        if let Some(text) = &item.text {
            let named = datalib_etl::remote_media::rewrite(Text::Markdown, text, |url| {
                Some(datalib_blob_store::ref_address(step, edge, url))
            });
            item.text = Some(named);
        }
    }
    out
}

/// An attachment the download stored but the blob store has lost would
/// otherwise read as merely not fetched yet.
fn report_missing_bytes(doc: &mut NormalizedDoc, blobs: &BlobBundle) {
    if !blobs.has_missing() {
        return;
    }
    for item in &mut doc.items {
        for att in &item.attachments {
            let Some(ref_id) = att.ref_id.as_deref() else {
                continue;
            };
            if blobs.is_missing(ref_id) {
                let name = att.file_name.as_deref().unwrap_or(ref_id);
                item.problems
                    .push(Problem::field("attachment", Reason::BlobMissing, name));
            }
        }
    }
}

// Markdown

/// The document's front matter. Where the chat sits (its account, its
/// workspace, its channel) is the tree's to say, not the front matter's.
fn front(profile: &RenderProfile, chat: &NormalizedChat, doc: &NormalizedDoc) -> Front {
    Front::new()
        .name("name", chat_name(chat))
        .name_if("title", chat_name_uncut(chat))
        .plain("provider", profile.provider)
        .text("source_label", &profile.source_label)
        .plain("document_uuid", &doc.document_uuid)
        .text_if("external_id", chat.external_id.as_deref())
        .plain("item_count", message_count(doc))
}

fn render_markdown(
    profile: &RenderProfile,
    chat: &NormalizedChat,
    doc: &NormalizedDoc,
    chat_title: &str,
) -> Vec<Section> {
    let mut s = front(profile, chat, doc).draw();

    s.push_str(
        &Title {
            text: chat_title,
            suffix: None,
            document_uuid: Some(&doc.document_uuid),
            // Public per-chat URL when the provider has one (LinkedIn
            // post, Slack permalink, …); None for backup-based providers.
            source_url: chat.source_url.as_deref(),
        }
        .render(),
    );

    if doc.items.is_empty() {
        s.push_str("_(no messages)_\n");
        return vec![Section::frame(s)];
    }

    let first_unread = doc.items.iter().position(|it| it.unread);
    let mut sections = vec![Section::frame(s)];
    let mut open_branches: Vec<&str> = Vec::new();
    // The message drawn just before, where nothing came between them.
    let mut before: Option<&NormalizedChatItem> = None;
    let mut i = 0;
    while i < doc.items.len() {
        let item = &doc.items[i];
        let shared = open_branches
            .iter()
            .zip(&item.branch)
            .take_while(|(open, b)| **open == b.as_str())
            .count();
        if open_branches.len() != shared || open_branches.len() < item.branch.len() {
            before = None;
        }
        while open_branches.len() > shared {
            open_branches.pop();
            sections.push(Section::fold_close());
        }
        while open_branches.len() < item.branch.len() {
            let depth = open_branches.len();
            let inside = doc.items[i..]
                .iter()
                .take_while(|it| it.branch.get(..=depth) == item.branch.get(..=depth))
                .count();
            sections.push(branch_opener(inside));
            open_branches.push(&item.branch[depth]);
        }
        let run_end = doc.items[i..]
            .iter()
            .position(|it| !it.is_aside || it.branch != item.branch)
            .map_or(doc.items.len(), |n| i + n);
        if run_end > i {
            render_aside_run(
                &mut sections,
                profile,
                &doc.items[i..run_end],
                first_unread.and_then(|f| f.checked_sub(i)),
            );
            before = None;
            i = run_end;
        } else {
            let continues = profile.layout == Layout::Chat
                && first_unread != Some(i)
                && before.is_some_and(|b| continues_run(b, item));
            sections.push(render_item(
                profile,
                item,
                first_unread == Some(i),
                continues,
            ));
            before = Some(item);
            i += 1;
        }
    }
    for _ in open_branches {
        sections.push(Section::fold_close());
    }
    if let Some(orphans) = render_orphan_reactions(doc) {
        sections.push(Section::frame(orphans));
    }
    sections
}

/// A version of the conversation the account left, folded like a run of
/// tool steps: outside the messages' own `<div>`s, so every anchor in it
/// still works.
fn branch_opener(messages: usize) -> Section {
    let plural = if messages == 1 { "" } else { "s" };
    Section::fold_open(
        "branch",
        &format!("✎ Another version · {messages} message{plural}"),
    )
}

/// Who reacted: a chip link where the provider has their handle, so the
/// reactor resolves to a contact as an author does
/// (docs/dev/chips.md); the name as shown otherwise.
fn reactor(r: &crate::types::NormalizedReaction) -> String {
    match &r.reactor_handle {
        Some(h) => chip_link(&r.reactor_display, h),
        None => escape_md_inline(&r.reactor_display),
    }
}

/// Reactions the provider could not place on any message in this
/// document, listed at the end under the upstream id they name.
fn render_orphan_reactions(doc: &NormalizedDoc) -> Option<String> {
    if doc.orphan_reactions.is_empty() {
        return None;
    }
    let mut s = String::new();
    s.push_str("---\n\n## Reactions to messages not in this mirror\n\n");
    for group in &doc.orphan_reactions {
        s.push_str(&format!(
            "- target {}:\n",
            md_code_span(&group.target_native_id)
        ));
        for r in &group.reactions {
            s.push_str(&format!(
                "  - <span id=\"m-{uuid}\" data-section-uuid=\"{uuid}\">{emoji} {who}</span> ({ts})\n",
                uuid = r.reaction_uuid,
                emoji = escape_md_inline(&r.emoji),
                who = reactor(r),
                ts = timestamp_html(r.date_ms, None),
            ));
        }
    }
    s.push('\n');
    Some(s)
}

/// Wrap one run of adjacent asides in a single collapsed `<details>`.
///
/// The `<details>` sits *outside* the per-message `<div>`s so every
/// anchor, copy button and grid-row highlight inside it keeps working
/// unchanged — the frontend opens the enclosing `<details>` when it
/// scrolls to a section within one. Its opener and closer are unkeyed
/// sections of their own, so each aside stays its own keyed section.
fn render_aside_run(
    sections: &mut Vec<Section>,
    profile: &RenderProfile,
    items: &[NormalizedChatItem],
    first_unread: Option<usize>,
) {
    let plural = if items.len() == 1 { "" } else { "s" };
    sections.push(Section::fold_open(
        "tool-group",
        &format!("🛠 {n} tool step{plural}", n = items.len()),
    ));
    for (i, item) in items.iter().enumerate() {
        sections.push(render_item(profile, item, first_unread == Some(i), false));
    }
    sections.push(Section::fold_close());
}

/// Whether `item`, drawn straight after `before`, goes under its header:
/// two messages by the same person, the second within [`RUN_GAP_MS`]. With
/// no handle, the same name says so only where it is a name: two stand-ins
/// ("Unknown", one of several deleted accounts) may be two people.
fn continues_run(before: &NormalizedChatItem, item: &NormalizedChatItem) -> bool {
    let message = |i: &NormalizedChatItem| matches!(i.kind, ItemKind::Text | ItemKind::Attachment);
    let same_author = match (&before.author_handle, &item.author_handle) {
        (Some(a), Some(b)) => a == b,
        (None, None) => {
            matches!(item.author_kind, AuthorKind::Named | AuthorKind::Account)
                && before.author_kind == item.author_kind
                && !item.author_display.is_empty()
                && before.author_display == item.author_display
        }
        _ => false,
    };
    let soon = match (before.date_ms, item.date_ms) {
        (Some(a), Some(b)) => (0..=RUN_GAP_MS).contains(&(b - a)),
        _ => false,
    };
    message(before) && message(item) && same_author && soon
}

fn render_item(
    profile: &RenderProfile,
    item: &NormalizedChatItem,
    first_unread: bool,
    continues: bool,
) -> Section {
    let chat = profile.layout == Layout::Chat;
    let mut classes: Vec<&str> = Vec::new();
    if chat {
        classes.push("msg--chat");
    }
    if continues {
        classes.push("msg--cont");
    }
    if item.unread {
        classes.push("unread");
    }
    if item.unread && first_unread {
        classes.push("first-unread");
    }
    let class = msg_class(profile.provider, &classes);
    let at = record_stamp_from_unix_millis_at(
        item.date_ms,
        item.date_offset_secs,
        profile.stamp_precision,
    );

    if item.kind == ItemKind::System {
        // Kept visible as one small line, without dominating the
        // transcript; left out of the grid row's text (build_datalib_nodes).
        let summary = item
            .system_note
            .as_deref()
            .or(item.text.as_deref())
            .unwrap_or("(system event)");
        let event = Item {
            at,
            ..Item::new(ItemForm::Event, escape_md_inline(summary))
        };
        return Section::item(&item.message_uuid, class, event);
    }

    let said = match profile.text_format {
        TextFormat::Plain => escape_md_block(item.text.as_deref().unwrap_or("")),
        TextFormat::Markdown => close_open_blocks(item.text.as_deref().unwrap_or("")),
    };
    let mut attached = String::new();
    if item.kind == ItemKind::Attachment {
        if item.attachments.is_empty() {
            attached.push_str("*[attachment metadata missing]*\n");
        }
        for att in &item.attachments {
            render_attachment(&mut attached, att);
        }
    }
    let body = [without_blank_edges(&said), attached.trim()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");

    let mut reactions: Vec<&crate::types::NormalizedReaction> = item.reactions.iter().collect();
    reactions.sort_by(|a, b| {
        // Those counted and not named come after those who are.
        let unnamed = |r: &crate::types::NormalizedReaction| {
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
        replies: item.replies.map(|r| item::Replies {
            upstream: r.upstream,
            held: r.held,
        }),
        continues,
        ..Item::new(
            if chat {
                ItemForm::Chat
            } else {
                ItemForm::Message
            },
            body,
        )
    };
    Section::item(&item.message_uuid, class, message)
}

/// `s` without the blank lines before and after it, keeping the indent
/// of its first line, which markdown reads (four spaces are code).
fn without_blank_edges(s: &str) -> &str {
    let s = s.trim_end();
    let indent = s.len() - s.trim_start().len();
    match s[..indent].rfind('\n') {
        Some(nl) => &s[nl + 1..],
        None => s,
    }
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

fn render_attachment(s: &mut String, att: &crate::types::NormalizedAttachment) {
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
    let label = escape_md_inline(&name);
    let size = att
        .byte_len
        .map(human_bytes)
        .unwrap_or_else(|| "size unknown".to_string());
    let kind_marker = if att.is_image() {
        "🖼"
    } else if att
        .mime_type
        .as_deref()
        .is_some_and(|m| m.starts_with("video/"))
    {
        "🎞"
    } else if att
        .mime_type
        .as_deref()
        .is_some_and(|m| m.starts_with("audio/"))
    {
        "🔊"
    } else {
        "📎"
    };

    let is_audio = att
        .mime_type
        .as_deref()
        .is_some_and(|m| m.starts_with("audio/"));
    let is_video = att
        .mime_type
        .as_deref()
        .is_some_and(|m| m.starts_with("video/"));

    s.push('\n');
    match &att.href {
        Some(rel) if att.is_image() => {
            s.push_str(&format!("![{label}]({})\n", md_link_dest(rel)));
        }
        // Inline HTML5 players so audio/video attachments play straight
        // from the markdown viewer (which already passes raw HTML through
        // — see the `<div class="msg">` wrappers). The labelled link
        // underneath is a fallback for renderers that strip media tags.
        Some(rel) if is_audio => {
            s.push_str(&format!(
                "<audio controls src=\"{src}\"></audio>\n\n{kind_marker} [{label}]({dest}) — {size}\n",
                src = escape_attr(rel),
                dest = md_link_dest(rel),
            ));
        }
        Some(rel) if is_video => {
            s.push_str(&format!(
                "<video controls src=\"{src}\"></video>\n\n{kind_marker} [{label}]({dest}) — {size}\n",
                src = escape_attr(rel),
                dest = md_link_dest(rel),
            ));
        }
        Some(rel) => {
            s.push_str(&format!(
                "{kind_marker} [{label}]({dest}) — {size}\n",
                dest = md_link_dest(rel)
            ));
        }
        None => {
            let missing = missing_file(&name, &format!("{size}, not downloaded"));
            s.push_str(&format!("{kind_marker} {missing}\n"));
            if let Some(url) = &att.source_url {
                s.push_str(&format!("*(source: {})*\n", escape_md_inline(url)));
            }
        }
    }
}

// Grid rows

#[allow(clippy::too_many_arguments)]
/// The containers one document of a chat carries, and where its rows sit.
struct Tree {
    /// The node the document's own row is: the chat, or the part of it.
    own: DataNodeRow,
    /// The containers above it, which are none of its rows.
    data_nodes: Vec<DataNodeRow>,
    filings: Vec<FilingRow>,
    /// Where its messages and reactions sit.
    inside: Lineage,
}

/// The chat's containers, then the chat, read together and its own place
/// when nothing above it is one. A document that is part of a chat rather
/// than all of it, as a sub-agent's transcript is of a session, is a
/// container inside the chat, read on its own.
fn tree_of(
    profile: &RenderProfile,
    chat: &NormalizedChat,
    doc: &NormalizedDoc,
    source_id: &str,
) -> Tree {
    let md = &doc.document_uuid;
    let mut data_nodes = Vec::with_capacity(chat.containers.len() + 2);
    let mut at = Lineage::top();
    for container in &chat.containers {
        let node = DataNodeRow {
            owner_uuid: md.clone(),
            ..container.clone()
        }
        .under(&at);
        at = at.below(&node);
        if !container.owns_itself() {
            data_nodes.push(node);
        }
    }
    let mut chat_node = DataNodeRow::new(md, &chat.chat_uuid, source_id, profile.chat_kind)
        .named(Some(chat_name(chat)))
        .read_together();
    // A chat is a place when nothing above it is one, and when a key finds
    // its kind by name: a Claude project's page, in its organization.
    if profile.chat_kind.key().is_some() || !chat.containers.iter().any(|c| c.is_place) {
        chat_node = chat_node.place();
    }
    let (kind, id) = if *md == chat.chat_uuid {
        upstream_of(profile, chat, doc)
    } else {
        (
            profile.chat_entity_kind.to_string(),
            chat.external_id.clone(),
        )
    };
    chat_node.upstream_entity_kind = Some(kind);
    chat_node.upstream_id = id;
    chat_node.upstream_account = chat.upstream_account.clone();
    let chat_node = chat_node.under(&at);
    let in_chat = at.below(&chat_node);
    if *md == chat.chat_uuid {
        let filings = filed(chat, md, &mut data_nodes);
        return Tree {
            own: chat_node,
            data_nodes,
            filings,
            inside: in_chat,
        };
    }
    data_nodes.push(chat_node);
    let filings = filed(chat, md, &mut data_nodes);
    let mut part = DataNodeRow::new(md, md, source_id, profile.chat_kind)
        .named(Some(chat_name(chat)))
        .read_together();
    let (kind, id) = upstream_of(profile, chat, doc);
    part.upstream_entity_kind = Some(kind);
    part.upstream_id = id;
    part.upstream_account = chat.upstream_account.clone();
    let part = part.under(&in_chat);
    let inside = in_chat.below(&part);
    Tree {
        own: part,
        data_nodes,
        filings,
        inside,
    }
}

/// What a document's own row and its node say it is upstream: the part of
/// the chat it is, as a sub-agent's transcript, or else the chat.
fn upstream_of(
    profile: &RenderProfile,
    chat: &NormalizedChat,
    doc: &NormalizedDoc,
) -> (String, Option<String>) {
    match &doc.source_ref {
        Some(r) => (r.entity_kind.clone(), Some(r.native_id.clone())),
        None => (
            profile.chat_entity_kind.to_string(),
            chat.external_id.clone(),
        ),
    }
}

/// The chat filed under the last container of each path in
/// `chat.filed_under`, and each container of every path added to `data_nodes`
/// once, in its place, but one that owns itself.
fn filed(chat: &NormalizedChat, md: &str, data_nodes: &mut Vec<DataNodeRow>) -> Vec<FilingRow> {
    let mut filings = Vec::with_capacity(chat.filed_under.len());
    for path in &chat.filed_under {
        let mut at = Lineage::top();
        for container in path {
            let node = DataNodeRow {
                owner_uuid: md.to_string(),
                ..container.clone()
            }
            .under(&at);
            at = at.below(&node);
            if !container.owns_itself() && !data_nodes.iter().any(|n| n.uuid == node.uuid) {
                data_nodes.push(node);
            }
        }
        if let Some(under) = &at.parent_uuid {
            filings.push(FilingRow::new(md, &chat.chat_uuid, under));
        }
    }
    filings
}

/// The document's own row where the document sits; every other row, a
/// message or a reaction, inside it.
fn place_rows(rows: &mut [DatalibNode], document_uuid: &str, tree: &Tree) {
    for row in rows {
        if row.uuid == document_uuid {
            row.set_node(&tree.own);
            continue;
        }
        row.parent_uuid = tree.inside.parent_uuid.clone();
        row.read_uuid = tree.inside.read_uuid.clone();
        row.place_uuid = tree.inside.place_uuid.clone();
    }
}

/// A reply edge from each item that answers another in this document. One
/// whose target is not here keeps only what its body says.
fn reply_edges(doc: &NormalizedDoc) -> Vec<EdgeRow> {
    let md = &doc.document_uuid;
    let held: std::collections::HashSet<&str> =
        doc.items.iter().map(|i| i.message_uuid.as_str()).collect();
    doc.items
        .iter()
        .filter_map(|item| {
            let to = item.reply_to.as_deref().filter(|to| held.contains(to))?;
            Some(EdgeRow {
                kind: EdgeKind::ReplyTo.as_i64(),
                edge_uuid: datalib_id::edge_id(md, Some(&item.message_uuid), md, Some(to), None),
                src_document_uuid: md.clone(),
                src_anchor_uuid: Some(item.message_uuid.clone()),
                dst_document_uuid: md.clone(),
                dst_anchor_uuid: Some(to.to_string()),
                label: None,
            })
        })
        .collect()
}

fn build_datalib_nodes(
    profile: &RenderProfile,
    chat: &NormalizedChat,
    doc: &NormalizedDoc,
    chat_title: &str,
    source_id: &str,
    problems: &mut Vec<ProblemRow>,
) -> Vec<DatalibNode> {
    let mut rows: Vec<DatalibNode> = Vec::with_capacity(1 + doc.items.len());

    // The document row brackets the render unit: created at the earliest
    // *real* stamp in it, modified at the latest — a reaction counts, it
    // is a change to the thread. `min()`/`max()` over the items that
    // have a stamp rather than the first and last items', because an
    // undated item sorts to the front (`None < Some` in every provider's
    // `sort_by_key`), and a render unit with no dated item at all — including
    // the empty render unit `render_markdown` renders as "_(no messages)_" —
    // then gets `None` rather than a 1970 stamp.
    // Each on the clock its own message was written on; a reaction names none.
    let dated = || {
        doc.items
            .iter()
            .filter_map(|i| Some((i.date_ms?, i.date_offset_secs)))
    };
    let stamp = |at: Option<(i64, Option<i32>)>| {
        let (ms, offset) = at?;
        record_stamp_from_unix_millis_at(Some(ms), offset, profile.stamp_precision)
    };
    let first_ts = stamp(dated().min_by_key(|(ms, _)| *ms));
    let last_ts = stamp(
        dated()
            .chain(
                doc.items
                    .iter()
                    .flat_map(|i| i.reactions.iter().filter_map(|r| Some((r.date_ms?, None)))),
            )
            .max_by_key(|(ms, _)| *ms),
    );
    let name = Some(chat_name(chat));
    let (entity_kind, upstream_id) = upstream_of(profile, chat, doc);
    let bodies: Vec<String> = doc.items.iter().map(message_body).collect();

    rows.extend(
        DatalibNode::builder()
            .uuid(doc.document_uuid.clone())
            .provider(profile.provider)
            .kind(profile.chat_kind)
            .source_label(profile.source_label.clone())
            .is_document(true)
            .created_at(first_ts)
            .modified_at(last_ts)
            .byte_size(Some(bodies.iter().map(|b| b.len() as i64).sum()))
            .item_count(Some(message_count(doc)))
            .author(chat.author.clone())
            .name(name.clone())
            // What was said: no system events, none of the asides — a
            // tool call, a harness's injected preamble — and no version of
            // the conversation the account left; the page folds those away.
            .body(
                doc.items
                    .iter()
                    .zip(&bodies)
                    .filter(|(i, _)| {
                        !matches!(i.kind, ItemKind::System) && !i.is_aside && i.branch.is_empty()
                    })
                    .map(|(_, body)| body.as_str())
                    .filter(|body| !body.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
            .source_url(chat.source_url.clone())
            .upstream_id(upstream_id)
            .upstream_entity_kind(Some(entity_kind))
            .upstream_account(chat.upstream_account.clone())
            .document_uuid(Some(doc.document_uuid.clone()))
            .build_or_record(
                source_id,
                &doc.document_uuid,
                profile.render_version,
                problems,
            ),
    );

    let _ = chat_title; // reserved for future per-message title context

    for (idx, (item, text)) in doc.items.iter().zip(bodies).enumerate() {
        // What the provider could not do with the item while
        // normalizing it: a document-scoped row per problem, keyed to
        // the item, swept with the document like the builder's own.
        problems.extend(item.problems.iter().map(|p| {
            ProblemRow::new(
                source_id,
                Stage::Parse,
                Scope::Markdown(&doc.document_uuid),
                Some(&item.message_uuid),
                Outcome::Nulled,
                p.clone(),
                Some(profile.render_version),
            )
        }));
        rows.extend(
            DatalibNode::builder()
                .uuid(item.message_uuid.clone())
                .provider(profile.provider)
                // Per-item role override (ChatGPT/Claude) or the profile default.
                .kind(item.kind_label.unwrap_or(profile.message_kind))
                .source_label(profile.source_label.clone())
                .upstream_id(item.source_ref.as_ref().map(|r| r.native_id.clone()))
                .upstream_entity_kind(item.source_ref.as_ref().map(|r| r.entity_kind.clone()))
                // Items inherit the chat's account: a chat belongs to
                // exactly one workspace/account, and every row inside
                // it was minted under that same one.
                .upstream_account(chat.upstream_account.clone())
                .created_at(record_stamp_from_unix_millis_at(
                    item.date_ms,
                    item.date_offset_secs,
                    profile.stamp_precision,
                ))
                .byte_size(Some(text.len() as i64))
                .item_count(item.is_message().then_some(1))
                .author(row_author(&item.author_display, item.author_kind))
                .author_handle(item.author_handle.as_ref().map(|h| h.as_str().to_string()))
                .message_index(Some(idx as i64))
                .body(text)
                // Per-message linkout wins; fall back to an attachment's URL.
                .source_url(
                    item.source_url
                        .clone()
                        .or_else(|| item.attachments.iter().find_map(|a| a.source_url.clone())),
                )
                .document_uuid(Some(doc.document_uuid.clone()))
                .build_or_record(
                    source_id,
                    &doc.document_uuid,
                    profile.render_version,
                    problems,
                ),
        );
        for r in &item.reactions {
            rows.extend(reaction_row(profile, chat, doc, r, source_id, problems));
        }
    }
    for group in &doc.orphan_reactions {
        for r in &group.reactions {
            rows.extend(reaction_row(profile, chat, doc, r, source_id, problems));
        }
    }
    rows
}

/// Who each message was addressed to and who it mentions, with the name
/// it showed beside each, as its row's `people`, and where it is filed as
/// its search terms. The document's own row names who the conversation is
/// with as its people, and who took part as its terms.
fn put_people_and_terms(chat: &NormalizedChat, doc: &NormalizedDoc, rows: &mut [DatalibNode]) {
    let participants = {
        let kept: std::collections::HashSet<&str> = rows.iter().map(|r| r.uuid.as_str()).collect();
        participants(doc, &kept)
    };
    let items: std::collections::HashMap<&str, &NormalizedChatItem> = doc
        .items
        .iter()
        .map(|i| (i.message_uuid.as_str(), i))
        .collect();
    for row in rows.iter_mut() {
        if row.uuid == doc.document_uuid {
            row.set_supplied_terms(
                participants
                    .iter()
                    .map(|value| SearchTerm::new(SearchTermKind::Participant, value.clone())),
            );
            let members = chat.named_after.iter().filter_map(|p| {
                RowPerson::new(
                    PersonRole::Subject,
                    handle_text(p.handle.as_ref()),
                    shown_name(p.handle.as_ref(), &p.shown),
                )
            });
            let orphan_reactors = doc
                .orphan_reactions
                .iter()
                .flat_map(|o| &o.reactions)
                .filter_map(reactor_person);
            row.set_people(members.chain(orphan_reactors).chain(
                datalib_etl_render::grid_index::account_people(&chat.account_handles),
            ));
        } else if let Some(item) = items.get(row.uuid.as_str()) {
            row.set_supplied_terms(
                item.labels
                    .iter()
                    .map(|l| l.trim())
                    .filter(|l| !l.is_empty())
                    .map(|l| SearchTerm::new(SearchTermKind::Label, l)),
            );
            row.set_people(message_people(item));
        }
    }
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

/// Who reacted, by handle; a reaction with none names nobody.
fn reactor_person(r: &crate::types::NormalizedReaction) -> Option<RowPerson> {
    let handle = r.reactor_handle.as_ref()?;
    RowPerson::new(
        PersonRole::Reacted,
        Some(handle.as_str().to_string()),
        shown_name(Some(handle), &r.reactor_display),
    )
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

/// A person as a term's value: their handle, else the name shown.
fn person_term(handle: Option<&datalib_handle::Handle>, shown: &str) -> Option<String> {
    handle
        .map(|h| h.as_str().to_string())
        .or_else(|| Some(shown.trim().to_string()).filter(|s| !s.is_empty()))
}

/// Everyone who took part in a document's kept messages — who wrote
/// each, who it was addressed to, who it mentions, who reacted — by
/// handle, else by the name shown: the document row's `participant`
/// terms. In first-seen order, each once. A tool call or a system note
/// is not a message, and a stand-in label names nobody.
fn participants(doc: &NormalizedDoc, kept: &std::collections::HashSet<&str>) -> Vec<String> {
    let person = |handle: Option<&datalib_handle::Handle>, shown: &str, kind: AuthorKind| match kind
    {
        AuthorKind::Named => person_term(handle, shown),
        // `me:self` is in every conversation the account wrote in, so it
        // tells none apart; a handle the source has for the account does.
        AuthorKind::Account | AuthorKind::Unknown | AuthorKind::NoAuthor => person_term(
            handle.filter(|h| h.kind() != datalib_handle::HandleKind::Me),
            "",
        ),
    };
    let mut out: Vec<String> = Vec::new();
    for item in doc
        .items
        .iter()
        .filter(|i| i.is_message() && kept.contains(i.message_uuid.as_str()))
    {
        let author = person(
            item.author_handle.as_ref(),
            &item.author_display,
            item.author_kind,
        );
        let recipients = item.recipients.iter().filter_map(|r| {
            let to_the_account = r
                .handle
                .as_ref()
                .is_some_and(|h| h.kind() == datalib_handle::HandleKind::Me);
            let kind = match to_the_account {
                true => AuthorKind::Account,
                false => AuthorKind::Named,
            };
            person(r.handle.as_ref(), &r.display, kind)
        });
        let mentions = item.mentions.iter().map(|h| h.as_str().to_string());
        let reactors = item.reactions.iter().filter_map(|r| {
            person(
                r.reactor_handle.as_ref(),
                &r.reactor_display,
                r.reactor_kind,
            )
        });
        for value in author
            .into_iter()
            .chain(recipients)
            .chain(mentions)
            .chain(reactors)
        {
            if !out.contains(&value) {
                out.push(value);
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn reaction_row(
    profile: &RenderProfile,
    chat: &NormalizedChat,
    doc: &NormalizedDoc,
    r: &crate::types::NormalizedReaction,
    source_id: &str,
    problems: &mut Vec<ProblemRow>,
) -> Option<DatalibNode> {
    DatalibNode::builder()
        .uuid(r.reaction_uuid.clone())
        .provider(profile.provider)
        .kind(profile.reaction_kind)
        .source_label(profile.source_label.clone())
        .upstream_id(r.source_ref.as_ref().map(|s| s.native_id.clone()))
        .upstream_entity_kind(r.source_ref.as_ref().map(|s| s.entity_kind.clone()))
        .upstream_account(chat.upstream_account.clone())
        // A reaction names no clock of its own.
        .created_at(record_stamp_from_unix_millis_at(
            r.date_ms,
            None,
            profile.stamp_precision,
        ))
        .author(row_author(&r.reactor_display, r.reactor_kind))
        .author_handle(r.reactor_handle.as_ref().map(|h| h.as_str().to_string()))
        .item_count((r.reactor_kind == AuthorKind::NoAuthor).then_some(i64::from(r.count)))
        .body(r.emoji.clone())
        .document_uuid(Some(doc.document_uuid.clone()))
        .build_or_record(
            source_id,
            &doc.document_uuid,
            profile.render_version,
            problems,
        )
}

/// A row's `author`: the label shown, unless it names no one. An empty
/// label is "upstream named nobody", a null, never the empty string.
fn row_author(shown: &str, kind: AuthorKind) -> Option<String> {
    match kind {
        AuthorKind::NoAuthor => None,
        AuthorKind::Named | AuthorKind::Account | AuthorKind::Unknown => non_empty(shown),
    }
}

/// What is drawn where an author would be when no one is: the label,
/// which [`row_author`] leaves off the row.
fn no_author_label(shown: &str, kind: AuthorKind) -> Option<String> {
    match kind {
        AuthorKind::NoAuthor => non_empty(shown),
        AuthorKind::Named | AuthorKind::Account | AuthorKind::Unknown => None,
    }
}

fn non_empty(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_string())
}

/// The message-level row's `text`, and the bytes its `byte_size` counts:
/// the body alone, never an attachment's bytes, so the number means one
/// thing on every provider whether or not it knows its attachments' sizes.
fn message_count(doc: &NormalizedDoc) -> i64 {
    doc.items.iter().filter(|i| i.is_message()).count() as i64
}

fn message_body(item: &NormalizedChatItem) -> String {
    match item.kind {
        ItemKind::Text => item.text.clone().unwrap_or_default(),
        ItemKind::Attachment => item
            .text
            .clone()
            .unwrap_or_else(|| attachment_search_text(item)),
        ItemKind::System => item
            .system_note
            .clone()
            .or_else(|| item.text.clone())
            .unwrap_or_default(),
    }
}

fn attachment_search_text(item: &NormalizedChatItem) -> String {
    item.attachments
        .iter()
        .filter_map(|a| a.file_name.clone())
        .collect::<Vec<_>>()
        .join(" ")
}

// Format helpers
use datalib_time::{record_stamp_from_unix_millis_at, RecordStampPrecision};

/// Seconds precision. Changing it would re-render every document
/// chat-common has written.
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
    use datalib_schema::problems::{Outcome, Reason, ScopeKind, Severity, Stage};

    /// `(row uuid, kind, value)` for every term the render puts on `chat`'s
    /// rows, in row order and each row's terms sorted.
    fn row_terms_of(chat: &NormalizedChat) -> Vec<(String, SearchTermKind, String)> {
        let mut rows = rows_of(&test_profile(), chat);
        put_people_and_terms(chat, &chat.render_units[0], &mut rows);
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

    fn rows_of(profile: &RenderProfile, chat: &NormalizedChat) -> Vec<DatalibNode> {
        let mut problems = Vec::new();
        let rows = build_datalib_nodes(
            profile,
            chat,
            &chat.render_units[0],
            "Test",
            "test_source",
            &mut problems,
        );
        assert!(problems.is_empty(), "unexpected drops: {problems:?}");
        rows
    }
    use crate::types::{NormalizedAttachment, NormalizedReaction, OrphanReactions};
    use datalib_etl_render::section::{inside_box, join, Kept};

    fn mk_chat() -> NormalizedChat {
        NormalizedChat {
            named_after: Vec::new(),
            account_handles: Vec::new(),
            inputs: Vec::new(),
            id: "100".to_string(),
            containers: Vec::new(),
            filed_under: Vec::new(),
            chat_uuid: "11111111-1111-1111-1111-111111111111".to_string(),
            display: "Bridge Crew".to_string(),
            author: None,
            external_id: Some("bridge-crew@g.us".to_string()),
            source_url: None,
            upstream_account: None,
            title: None,
            render_units: vec![NormalizedDoc {
                document_uuid: "22222222-2222-2222-2222-222222222222".to_string(),
                source_ref: None,
                orphan_reactions: Vec::new(),
                items: vec![NormalizedChatItem {
                    reply_to: None,
                    message_uuid: "33333333-3333-3333-3333-333333333333".to_string(),
                    author_handle: None,
                    author_kind: AuthorKind::Named,
                    author_display: "Picard".to_string(),
                    date_ms: Some(12442118400000),
                    date_offset_secs: None,
                    text: Some("Make it so.".to_string()),
                    kind: ItemKind::Text,
                    attachments: vec![],
                    reactions: vec![NormalizedReaction {
                        count: 1,
                        reaction_uuid: "44444444-4444-4444-4444-444444444444".to_string(),
                        reactor_handle: None,
                        reactor_kind: AuthorKind::Named,
                        reactor_display: "Will Riker".to_string(),
                        emoji: "🫡".to_string(),
                        image: None,
                        date_ms: Some(12442118410000),
                        source_ref: None,
                    }],
                    labels: Vec::new(),
                    system_note: None,
                    source_url: None,
                    kind_label: None,
                    source_ref: None,
                    is_aside: false,
                    branch: Vec::new(),
                    unread: false,
                    replies: None,
                    recipients: Vec::new(),
                    mentions: Vec::new(),
                    problems: Vec::new(),
                }],
            }],
        }
    }

    fn whole(mut chat: NormalizedChat) -> NormalizedChat {
        chat.render_units[0].document_uuid = chat.chat_uuid.clone();
        chat
    }

    /// A chat with nothing above it is read together and is its own place;
    /// its messages and reactions sit in it, and its own row at the top.
    #[test]
    fn a_chat_alone_is_read_together_and_its_own_place() {
        let chat = whole(mk_chat());
        let doc = &chat.render_units[0];
        let tree = tree_of(&test_profile(), &chat, doc, "src");
        assert_eq!(tree.data_nodes, []);
        let node = &tree.own;
        assert_eq!(node.uuid, chat.chat_uuid);
        assert_eq!(node.owner_uuid, doc.document_uuid);
        assert!(node.read_together && node.is_place, "{node:?}");
        assert_eq!(node.parent_uuid, None);
        assert_eq!(node.upstream_id.as_deref(), Some("bridge-crew@g.us"));

        let mut rows = rows_of(&test_profile(), &chat);
        place_rows(&mut rows, &doc.document_uuid, &tree);
        let chat_id = Some(chat.chat_uuid.clone());
        for row in &rows {
            if row.uuid == chat.chat_uuid {
                assert_eq!(row.parent_uuid, None, "{row:?}");
                assert!(row.read_together && row.is_place, "{row:?}");
            } else {
                assert_eq!(
                    (&row.parent_uuid, &row.read_uuid, &row.place_uuid),
                    (&chat_id, &chat_id, &chat_id),
                    "{}",
                    row.uuid
                );
            }
        }
    }

    /// A Slack thread sits in its channel: the channel is the place, so the
    /// thread is not one, and each container carries the document's id.
    #[test]
    fn a_chat_under_a_place_sits_in_it() {
        let mut chat = whole(mk_chat());
        chat.containers = vec![
            DataNodeRow::new(
                "",
                "workspace",
                "src",
                datalib_schema::kinds::Kind::new("Slack Workspace"),
            )
            .place(),
            DataNodeRow::new(
                "",
                "channel",
                "src",
                datalib_schema::kinds::Kind::new("Slack Channel"),
            )
            .place(),
        ];
        let doc = &chat.render_units[0];
        let tree = tree_of(&test_profile(), &chat, doc, "src");
        let parents: Vec<_> = tree
            .data_nodes
            .iter()
            .chain([&tree.own])
            .map(|n| (n.uuid.as_str(), n.parent_uuid.as_deref(), n.is_place))
            .collect();
        assert_eq!(
            parents,
            [
                ("workspace", None, true),
                ("channel", Some("workspace"), true),
                (chat.chat_uuid.as_str(), Some("channel"), false),
            ]
        );
        assert!(tree
            .data_nodes
            .iter()
            .all(|n| n.owner_uuid == doc.document_uuid));
        assert_eq!(tree.inside.place_uuid.as_deref(), Some("channel"));
        assert_eq!(
            tree.inside.read_uuid.as_deref(),
            Some(chat.chat_uuid.as_str())
        );
    }

    /// A document that is part of a chat, as a sub-agent's transcript is of
    /// its session, is a container inside the chat, read on its own.
    #[test]
    fn a_document_that_is_part_of_a_chat_is_read_on_its_own() {
        let chat = mk_chat();
        let doc = &chat.render_units[0];
        let tree = tree_of(&test_profile(), &chat, doc, "src");
        let part = &tree.own;
        assert_eq!(part.uuid, doc.document_uuid);
        assert_eq!(part.parent_uuid.as_deref(), Some(chat.chat_uuid.as_str()));
        assert!(part.read_together);
        assert_eq!(
            tree.data_nodes.last().map(|n| n.uuid.as_str()),
            Some(chat.chat_uuid.as_str())
        );
        assert_eq!(
            tree.inside.read_uuid.as_deref(),
            Some(doc.document_uuid.as_str())
        );
        assert_eq!(
            tree.inside.place_uuid.as_deref(),
            Some(chat.chat_uuid.as_str())
        );
    }

    /// An email thread is filed under each of its labels; a nested label
    /// brings its parents, and two labels under one parent carry it once.
    #[test]
    fn a_chat_is_filed_under_the_last_container_of_each_path() {
        let mut chat = whole(mk_chat());
        let work =
            DataNodeRow::new("", "work", "src", datalib_schema::kinds::Kind::new("Label")).place();
        chat.filed_under = vec![
            vec![
                work.clone(),
                DataNodeRow::new("", "acme", "src", datalib_schema::kinds::Kind::new("Label"))
                    .place(),
            ],
            vec![
                work,
                DataNodeRow::new("", "zeta", "src", datalib_schema::kinds::Kind::new("Label"))
                    .place(),
            ],
        ];
        let doc = &chat.render_units[0];
        let tree = tree_of(&test_profile(), &chat, doc, "src");
        let under: Vec<_> = tree.filings.iter().map(|f| f.under_uuid.as_str()).collect();
        assert_eq!(under, ["acme", "zeta"]);
        assert!(tree.filings.iter().all(|f| f.node_uuid == chat.chat_uuid));
        let labels: Vec<_> = tree
            .data_nodes
            .iter()
            .filter(|n| n.kind == "Label")
            .map(|n| (n.uuid.as_str(), n.parent_uuid.as_deref()))
            .collect();
        assert_eq!(
            labels,
            [
                ("work", None),
                ("acme", Some("work")),
                ("zeta", Some("work"))
            ]
        );
    }

    /// The containers and filings a provider names reach the document
    /// `render_all` hands on: a copy of the chat made on the way, to clean
    /// its names, once dropped them both.
    #[test]
    fn a_rendered_document_carries_the_containers_its_chat_names() {
        let mut chat = whole(mk_chat());
        chat.containers = vec![DataNodeRow::new(
            "",
            "channel",
            "src",
            datalib_schema::kinds::Kind::new("Slack Channel"),
        )
        .place()];
        chat.filed_under = vec![vec![DataNodeRow::new(
            "",
            "label",
            "src",
            datalib_schema::kinds::Kind::new("Label"),
        )
        .place()]];
        let mut docs = Vec::new();
        render_all(
            &test_profile(),
            &[chat],
            "test",
            "test/ingest",
            &HashMap::new(),
            &Progress::noop(),
            &mut |doc| {
                docs.push(doc);
                Ok(())
            },
        )
        .unwrap();
        let uuids: Vec<_> = docs[0].data_nodes.iter().map(|n| n.uuid.as_str()).collect();
        assert!(
            uuids.contains(&"channel") && uuids.contains(&"label"),
            "{uuids:?}"
        );
        assert_eq!(docs[0].filings.len(), 1);
    }

    /// A container that owns itself is one its source emits on its own:
    /// the document carries none of it, and still sits in it and is filed
    /// under it.
    #[test]
    fn a_document_carries_no_container_that_owns_itself() {
        let mut chat = whole(mk_chat());
        let account = DataNodeRow::new(
            "",
            "account",
            "src",
            datalib_schema::kinds::Kind::new("Account"),
        )
        .place()
        .owning_itself();
        let label = DataNodeRow::new(
            "",
            "label",
            "src",
            datalib_schema::kinds::Kind::new("Label"),
        )
        .place()
        .owning_itself();
        chat.containers = vec![account.clone()];
        chat.filed_under = vec![vec![account, label]];
        let mut docs = Vec::new();
        render_all(
            &test_profile(),
            &[chat],
            "test",
            "test/ingest",
            &HashMap::new(),
            &Progress::noop(),
            &mut |doc| {
                docs.push(doc);
                Ok(())
            },
        )
        .unwrap();
        let doc = &docs[0];
        assert_eq!(doc.data_nodes, [], "its own node is its row");
        let own = doc
            .rows
            .iter()
            .find(|r| r.uuid == doc.document_uuid)
            .unwrap();
        assert_eq!(own.owner_uuid.as_deref(), Some(doc.document_uuid.as_str()));
        assert_eq!(own.parent_uuid.as_deref(), Some("account"));
        assert_eq!(own.place_uuid.as_deref(), Some("account"));
        let unders: Vec<_> = doc.filings.iter().map(|f| f.under_uuid.as_str()).collect();
        assert_eq!(unders, ["label"]);
    }

    /// A reply becomes an edge from it to what it answers, when that is in
    /// the same document; one whose target is elsewhere draws none.
    #[test]
    fn a_reply_to_an_item_in_the_document_is_an_edge() {
        let mut chat = mk_chat();
        let doc = &mut chat.render_units[0];
        let mut answer = doc.items[0].clone();
        answer.message_uuid = "answer".into();
        answer.reply_to = Some(doc.items[0].message_uuid.clone());
        let mut stray = doc.items[0].clone();
        stray.message_uuid = "stray".into();
        stray.reply_to = Some("not-here".into());
        doc.items.extend([answer, stray]);
        let edges = reply_edges(doc);
        let [edge] = edges.as_slice() else {
            panic!("{edges:?}")
        };
        assert_eq!(EdgeKind::parse(edge.kind), Some(EdgeKind::ReplyTo));
        assert_eq!(edge.src_anchor_uuid.as_deref(), Some("answer"));
        assert_eq!(
            edge.dst_anchor_uuid.as_deref(),
            Some("33333333-3333-3333-3333-333333333333")
        );
        assert_eq!(edge.src_document_uuid, edge.dst_document_uuid);
    }

    /// An email's To and Cc reach the search by handle, and its labels as
    /// written; a recipient with no handle has nothing to match exactly.
    /// A starred Google Chat message with a file kept its file and lost
    /// its star: an attachment item drew its caption without its labels.
    #[test]
    fn an_attachment_item_draws_its_labels() {
        let profile = test_profile();
        let mut chat = mk_chat();
        let item = &mut chat.render_units[0].items[0];
        item.kind = ItemKind::Attachment;
        item.labels = vec!["Starred".to_string()];
        item.text = Some("Spot's portrait".to_string());
        item.attachments = vec![NormalizedAttachment {
            href: None,
            file_name: Some("spot.png".to_string()),
            mime_type: Some("image/png".to_string()),
            byte_len: None,
            source_url: None,
            ref_id: None,
            key: None,
        }];
        let md = join(&render_markdown(
            &profile,
            &chat,
            &chat.render_units[0],
            "Test",
        ));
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
        let item = &mut chat.render_units[0].items[0];
        item.kind = ItemKind::Attachment;
        item.labels = vec!["Starred".to_string()];
        item.text = Some("Spot's portrait".to_string());
        item.attachments = vec![NormalizedAttachment {
            href: None,
            file_name: Some("spot.png".to_string()),
            mime_type: Some("image/png".to_string()),
            byte_len: None,
            source_url: None,
            ref_id: None,
            key: None,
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
        let sections = render_markdown(&profile, &chat, &chat.render_units[0], "Test");
        let item = sections
            .iter()
            .find(|s| s.uuid.as_deref() == Some("33333333-3333-3333-3333-333333333333"))
            .unwrap();
        let Kept::Item(kept) = &item.kept else {
            panic!("chat-common hands its items over as facts: {:?}", item.kept)
        };
        let (body, addressed, labels) = (&kept.body, &kept.addressed, &kept.labels);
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
        for drawn in ["Picard", "Starred", "Riker", "🫡", "<div", "<time", "Troi"] {
            assert!(!body.contains(drawn), "{drawn} in {body}");
            assert!(item.md.contains(drawn), "{drawn} not drawn in {}", item.md);
        }
    }

    #[test]
    fn a_messages_recipients_and_labels_are_its_search_terms_and_its_documents_participants() {
        use crate::types::{Recipient, RecipientRole};
        let mut chat = mk_chat();
        let item = &mut chat.render_units[0].items[0];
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
        let mut rows = rows_of(&test_profile(), &chat);
        put_people_and_terms(&chat, &chat.render_units[0], &mut rows);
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
        let picard = chat.render_units[0].items[0].clone();
        let mut tool = picard.clone();
        tool.message_uuid = "55555555-5555-5555-5555-555555555555".into();
        tool.author_display = "Bash".into();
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
        chat.render_units[0].items = vec![picard, tool, me, me_by_handle];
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
        let item = &mut chat.render_units[0].items[0];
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
        let md = join(&render_markdown(
            &profile,
            &chat,
            &chat.render_units[0],
            "Test",
        ));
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
        let subject_terms = |chat: &NormalizedChat| -> Vec<(String, String)> {
            row_terms_of(chat)
                .into_iter()
                .filter(|(_, kind, _)| *kind == SearchTermKind::Subject)
                .map(|(uuid, _, value)| (uuid, value))
                .collect()
        };
        let mut chat = mk_chat();
        assert!(subject_terms(&chat).is_empty());
        chat.named_after = vec![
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
        chat.render_units[0].items[0].reactions[0].reactor_handle = Some(worf.clone());
        chat.render_units[0].items[0].reactions[0].reactor_display = "Worf".into();
        chat.account_handles = vec![
            datalib_handle::Handle::me(),
            datalib_handle::Handle::email("picard@enterprise.org").unwrap(),
        ];
        let mut rows = rows_of(&test_profile(), &chat);
        put_people_and_terms(&chat, &chat.render_units[0], &mut rows);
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

    /// One unusable message must cost that message and nothing else.
    #[test]
    fn an_unbuildable_message_is_dropped_and_recorded_not_propagated() {
        let profile = test_profile();
        let mut chat = mk_chat();
        // No `message_uuid` — nothing to key the row on. `build`
        // rejects it as an empty required field.
        chat.render_units[0].items[0].message_uuid = String::new();

        let mut problems = Vec::new();
        let rows = build_datalib_nodes(
            &profile,
            &chat,
            &chat.render_units[0],
            "Test",
            "test_source",
            &mut problems,
        );

        // The chat row and the reaction row still made it: a bad
        // message does not take its neighbours with it.
        assert!(
            rows.iter().any(|r| r.kind == profile.chat_kind.label()),
            "the chat-level row survives: {rows:?}"
        );
        assert!(
            rows.iter().any(|r| r.kind == profile.reaction_kind.label()),
            "the reaction row survives"
        );
        assert!(
            !rows.iter().any(|r| r.kind == profile.message_kind.label()),
            "…and the unbuildable message row is not among them"
        );

        assert_eq!(problems.len(), 1, "exactly one problem: {problems:?}");
        let p = &problems[0];
        assert_eq!(p.outcome, Outcome::Dropped);
        assert_eq!(p.severity, Severity::Error);
        assert_eq!(p.stage, Stage::DatalibNode);
        assert_eq!(p.source_id, "test_source");
        assert_eq!(
            p.scope_key, chat.render_units[0].document_uuid,
            "swept with the document it belongs to"
        );
        assert_eq!(p.scope_kind, ScopeKind::Markdown);
        assert_eq!(p.render_version, Some(i64::from(profile.render_version)));
        // A row with no uuid names no item; its id comes from the scope
        // and the field, so the same bad record does not accumulate a
        // new row every run.
        assert!(p.item_uuid.is_none());
        // Never a count without a reason.
        assert_eq!(p.reason, Reason::NoIdentity);
        assert_eq!(p.field.as_deref(), Some("uuid"));
        // Stamping is the store's job, not the renderer's.
        assert!(p.first_seen_at_utc.is_empty() && p.changed_at_utc.is_empty());
    }

    /// A problem the provider found while normalizing an item — a
    /// stamp that would not parse — reaches the store as a parse-stage
    /// row on the document, keyed to the item, beside the builder's
    /// own rows.
    #[test]
    fn an_items_own_problems_become_document_rows_keyed_to_it() {
        use crate::types::own_stamp_ms;
        let profile = test_profile();
        let mut chat = mk_chat();
        let item = &mut chat.render_units[0].items[0];
        let ms = own_stamp_ms(
            Some("stardate 47988.1"),
            "created_at",
            |_| None,
            &mut item.problems,
        );
        assert_eq!(ms, None);
        assert_eq!(item.problems.len(), 1);
        let mut problems = Vec::new();
        build_datalib_nodes(
            &profile,
            &chat,
            &chat.render_units[0],
            "Test",
            "test_source",
            &mut problems,
        );
        assert_eq!(problems.len(), 1, "{problems:?}");
        let p = &problems[0];
        assert_eq!(p.stage, Stage::Parse);
        assert_eq!(p.severity, Severity::Warning);
        assert_eq!(p.reason, Reason::CoercionFailed);
        assert_eq!(p.field.as_deref(), Some("created_at"));
        assert_eq!(p.sample, "stardate 47988.1");
        assert_eq!(p.scope_key, chat.render_units[0].document_uuid);
        assert_eq!(
            p.item_uuid.as_deref(),
            Some(chat.render_units[0].items[0].message_uuid.as_str())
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

    /// The id is minted from the scope and the field, so a record that
    /// stays broken keeps one row across runs rather than growing one per run.
    #[test]
    fn the_same_bad_record_keys_to_the_same_surrogate_twice() {
        let profile = test_profile();
        let mut chat = mk_chat();
        chat.render_units[0].items[0].message_uuid = String::new();
        let mut a = Vec::new();
        let mut b = Vec::new();
        build_datalib_nodes(
            &profile,
            &chat,
            &chat.render_units[0],
            "Test",
            "test_source",
            &mut a,
        );
        build_datalib_nodes(
            &profile,
            &chat,
            &chat.render_units[0],
            "Test",
            "test_source",
            &mut b,
        );
        assert_eq!(a[0].problem_uuid, b[0].problem_uuid);
    }

    /// A message weighs its body in bytes, the document weighs the sum
    /// of its items and counts only what was said — a system note and a
    /// tool call are in the transcript but are not messages — and a
    /// reaction is neither.
    #[test]
    fn document_size_is_every_item_and_its_count_is_the_messages() {
        let profile = test_profile();
        let mut chat = mk_chat();
        chat.render_units[0].items.push(NormalizedChatItem {
            reply_to: None,
            message_uuid: "55555555-5555-5555-5555-555555555555".to_string(),
            author_handle: None,
            author_kind: AuthorKind::Named,
            author_display: "Worf".to_string(),
            date_ms: Some(12442118420000),
            date_offset_secs: None,
            text: None,
            kind: ItemKind::System,
            attachments: vec![],
            reactions: vec![],
            labels: Vec::new(),
            system_note: Some("Worf joined 🖖".to_string()),
            source_url: None,
            kind_label: None,
            source_ref: None,
            is_aside: false,
            branch: Vec::new(),
            unread: false,
            replies: None,
            recipients: Vec::new(),
            mentions: Vec::new(),
            problems: Vec::new(),
        });
        chat.render_units[0].items.push(aside_item(
            "66666666-6666-6666-6666-666666666666",
            "tricorder scan",
        ));
        let rows = rows_of(&profile, &chat);

        let by_kind = |k: &str| rows.iter().filter(|r| r.kind == k).collect::<Vec<_>>();
        let messages = by_kind(profile.message_kind.label());
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].byte_size, Some("Make it so.".len() as i64));
        // Bytes, not characters: the vulcan salute is four of them.
        assert_eq!(messages[1].byte_size, Some("Worf joined 🖖".len() as i64));
        assert_eq!(messages[1].byte_size, Some(16));
        let counts: Vec<_> = messages.iter().map(|m| m.item_count).collect();
        assert_eq!(counts, [Some(1), None], "a system note is not a message");
        let tool = &by_kind("Tool Call")[0];
        assert_eq!(tool.item_count, None, "nor is a tool call");

        let doc = &by_kind(profile.chat_kind.label())[0];
        assert_eq!(doc.byte_size, Some(11 + 16 + "tricorder scan".len() as i64));
        assert_eq!(doc.item_count, Some(1));

        let reaction = &by_kind(profile.reaction_kind.label())[0];
        assert_eq!((reaction.byte_size, reaction.item_count), (None, None));
    }

    /// Bumping the shared layout must re-render every chat provider
    /// without any of them touching its own `RENDER_VERSION` — that is
    /// the whole reason [`LAYOUT_VERSION`] exists.
    #[test]
    fn renders_basic_text_item_with_reaction() {
        let profile = RenderProfile {
            provider: Provider::Test,
            source_label: "Test".to_string(),
            chat_kind: Kind::new("Test Chat"),
            message_kind: Kind::new("Test Message"),
            reaction_kind: Kind::new("Test Reaction"),
            chat_entity_kind: ENTITY_KIND_CONVERSATION,
            stamp_precision: RecordStampPrecision::Seconds,
            render_version: 1,
            text_format: TextFormat::Markdown,
            layout: Layout::Conversation,
            remote_media: None,
        };
        let chat = mk_chat();
        let md = join(&render_markdown(
            &profile,
            &chat,
            &chat.render_units[0],
            "Test · Bridge Crew",
        ));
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
        let md = join(&render_markdown(
            &test_profile(),
            &chat,
            &chat.render_units[0],
            "Test · Bridge Crew",
        ));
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
        chat.display = format!("Bridge {RLO}werC");
        chat.title = Some(format!("Orders {RLO}exe.live"));
        chat.named_after = vec![NamedPerson {
            shown: format!("Q{RLO}"),
            handle: None,
        }];
        let item = &mut chat.render_units[0].items[0];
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
        item.attachments = vec![NormalizedAttachment {
            href: None,
            file_name: Some(format!("orders{RLO}fdp.exe")),
            mime_type: None,
            byte_len: None,
            source_url: None,
            ref_id: None,
            key: None,
        }];
        let mut docs = Vec::new();
        render_all(
            &test_profile(),
            &[chat],
            "test",
            "test/ingest",
            &HashMap::new(),
            &Progress::noop(),
            &mut |doc| {
                docs.push(doc);
                Ok(())
            },
        )
        .unwrap();
        let rows = serde_json::to_string(&docs[0].rows).unwrap();
        let md = join(&docs[0].sections);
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
        chat.render_units[0].items[0].author_display = "<script>x</script> & co".to_string();
        let md = join(&render_markdown(
            &test_profile(),
            &chat,
            &chat.render_units[0],
            "Test · Bridge Crew",
        ));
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
            text_format: TextFormat::Plain,
            layout: Layout::Conversation,
            remote_media: None,
            ..test_profile()
        };
        let mut chat = mk_chat();
        let item = &mut chat.render_units[0].items[0];
        item.text = Some(format!("{MARKUP}\n# not a heading"));
        item.labels = vec![MARKUP.to_string()];
        item.reactions[0].reactor_display = MARKUP.to_string();
        let mut attachment = chat.render_units[0].items[0].clone();
        attachment.message_uuid = "66666666-6666-6666-6666-666666666666".to_string();
        attachment.kind = ItemKind::Attachment;
        attachment.text = Some(MARKUP.to_string());
        attachment.reactions = Vec::new();
        attachment.attachments = vec![NormalizedAttachment {
            href: None,
            file_name: Some(format!("{MARKUP}].png")),
            mime_type: Some("image/png".to_string()),
            byte_len: None,
            source_url: Some(MARKUP.to_string()),
            ref_id: None,
            key: None,
        }];
        let mut system = chat.render_units[0].items[0].clone();
        system.message_uuid = "77777777-7777-7777-7777-777777777777".to_string();
        system.kind = ItemKind::System;
        system.system_note = Some(MARKUP.to_string());
        chat.render_units[0].items.extend([attachment, system]);

        let md = join(&render_markdown(
            &profile,
            &chat,
            &chat.render_units[0],
            "Test · Bridge Crew",
        ));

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
                .any(|r| r.body_hash_blake3
                    == datalib_schema::datalib_nodes::body_hash_blake3(&typed)),
            "the grid's text is the text as typed"
        );
    }

    /// Markdown is the provider's to write: an assistant's reply keeps
    /// its emphasis and its code.
    #[test]
    fn markdown_text_is_written_as_given() {
        let mut chat = mk_chat();
        chat.render_units[0].items[0].text = Some("**Engage** `warp(9)`".to_string());
        let md = join(&render_markdown(
            &test_profile(),
            &chat,
            &chat.render_units[0],
            "Test · Bridge Crew",
        ));
        assert!(md.contains("\n**Engage** `warp(9)`\n"), "{md}");
    }

    /// A provider that lists its remote media draws each remote image a
    /// message loads by its key, held or not; a link is left alone, and
    /// the message's grid row keeps the text as written.
    #[test]
    fn a_remote_image_is_drawn_by_its_key_and_the_grid_keeps_the_text() {
        let typed = "Status: ![viewscreen](https://cdn.example/v.png) and [the log](https://example.com/log)";
        let mut chat = whole(mk_chat());
        chat.render_units[0].items[0].text = Some(typed.to_string());
        let profile = RenderProfile {
            remote_media: Some("test_remote_media"),
            ..test_profile()
        };
        let mut docs = Vec::new();
        render_all(
            &profile,
            &[chat],
            "test",
            "test/ingest",
            &HashMap::new(),
            &Progress::noop(),
            &mut |doc| {
                docs.push(doc);
                Ok(())
            },
        )
        .unwrap();
        let md = join(&docs[0].sections);
        let key = datalib_blob_store::ref_address(
            "test/ingest",
            "test_remote_media",
            "https://cdn.example/v.png",
        );
        assert!(
            md.contains(&format!(
                "![viewscreen]({key}) and [the log](https://example.com/log)"
            )),
            "{md}"
        );
        assert!(
            docs[0]
                .rows
                .iter()
                .any(|r| r.body_hash_blake3
                    == datalib_schema::datalib_nodes::body_hash_blake3(typed)),
            "the grid's text is the text as typed"
        );
    }

    /// Every stamp in a rendered document is hoverable, not just the
    /// one in a message header. A system line and an orphan reaction
    /// each state their instant to the second in `title`, where the
    /// short form on screen has only minutes.
    #[test]
    fn every_timestamp_carries_the_full_instant() {
        let mut chat = mk_chat();
        chat.render_units[0].items[0].kind = ItemKind::System;
        chat.render_units[0].items[0].system_note = Some("Worf joined".to_string());
        chat.render_units[0].orphan_reactions = vec![OrphanReactions {
            target_native_id: "gone-upstream".to_string(),
            reactions: vec![NormalizedReaction {
                count: 1,
                reaction_uuid: "55555555-5555-5555-5555-555555555555".to_string(),
                reactor_handle: None,
                reactor_kind: AuthorKind::Named,
                reactor_display: "Will Riker".to_string(),
                emoji: "\u{1fae1}".to_string(),
                image: None,
                // Ten seconds after the message, which only the long
                // form is precise enough to say.
                date_ms: Some(12442118410000),
                source_ref: None,
            }],
        }];
        let md = join(&render_markdown(
            &test_profile(),
            &chat,
            &chat.render_units[0],
            "Test \u{b7} Bridge Crew",
        ));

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
            reply_to: None,
            message_uuid: uuid.to_string(),
            author_handle: None,
            author_kind: AuthorKind::Named,
            author_display: "tool".to_string(),
            date_ms: Some(12442118400000),
            date_offset_secs: None,
            text: Some(text.to_string()),
            kind: ItemKind::Text,
            attachments: vec![],
            reactions: vec![],
            labels: Vec::new(),
            system_note: None,
            source_url: None,
            kind_label: Some(Kind::new("Tool Call")),
            source_ref: None,
            is_aside: true,
            branch: Vec::new(),
            unread: false,
            replies: None,
            recipients: Vec::new(),
            mentions: Vec::new(),
            problems: Vec::new(),
        }
    }

    /// One `<details>` per *run*, not per aside — the whole point is
    /// that a turn's five tool steps cost the reader one line.
    #[test]
    fn adjacent_asides_share_one_collapsed_details() {
        let mut chat = mk_chat();
        let spoken = chat.render_units[0].items[0].clone();
        chat.render_units[0].items = vec![
            spoken.clone(),
            aside_item("aside-1", "first tool"),
            aside_item("aside-2", "second tool"),
            spoken,
            aside_item("aside-3", "third tool"),
        ];
        let md = join(&render_markdown(
            &test_profile(),
            &chat,
            &chat.render_units[0],
            "Test · Bridge Crew",
        ));

        assert_eq!(
            md.matches("<details class=\"tool-group\">").count(),
            2,
            "two runs, two wrappers: {md}"
        );
        assert!(md.contains("<summary>🛠 2 tool steps</summary>"), "{md}");
        assert!(md.contains("<summary>🛠 1 tool step</summary>"), "{md}");
        // Every aside keeps its own anchor inside the wrapper, so a
        // grid row still has something to scroll to.
        for uuid in ["aside-1", "aside-2", "aside-3"] {
            assert!(md.contains(&format!("id=\"m-{uuid}\"")), "{md}");
        }
    }

    /// Every unread item is marked, and only the first of them — here
    /// inside a run of asides — carries the "New" line's class.
    #[test]
    fn unread_items_are_marked_and_the_first_one_starts_the_new_line() {
        let mut chat = mk_chat();
        let spoken = chat.render_units[0].items[0].clone();
        let unread = |mut item: NormalizedChatItem, uuid: &str| {
            item.message_uuid = uuid.to_string();
            item.unread = true;
            item
        };
        chat.render_units[0].items = vec![
            spoken.clone(),
            aside_item("aside-read", "read tool"),
            unread(aside_item("x", "unread tool"), "aside-unread"),
            unread(spoken, "spoken-unread"),
        ];
        let md = join(&render_markdown(
            &test_profile(),
            &chat,
            &chat.render_units[0],
            "Test · Bridge Crew",
        ));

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
        let first = chat.render_units[0].items[0].clone();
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
        chat.render_units[0].items = vec![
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
            render_markdown(profile, &chat, &chat.render_units[0], "Test")
                .into_iter()
                .find(|s| s.uuid.as_deref() == Some(uuid))
                .and_then(|s| s.class)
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
        let md = join(&render_markdown(
            &chat_profile,
            &chat,
            &chat.render_units[0],
            "Test",
        ));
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
        let line_of = |replies: Option<crate::types::Replies>| {
            let mut chat = mk_chat();
            chat.render_units[0].items[0].replies = replies;
            let md = join(&render_markdown(
                &test_profile(),
                &chat,
                &chat.render_units[0],
                "Test · Bridge Crew",
            ));
            md.lines()
                .find(|l| l.contains("msg-replies"))
                .map(str::to_string)
        };
        let replies = |upstream, held| Some(crate::types::Replies { upstream, held });
        assert_eq!(
            line_of(replies(12, 3)).as_deref(),
            Some("<span class=\"msg-replies\">12 replies · 9 not mirrored yet</span>")
        );
        assert_eq!(
            line_of(replies(1, 1)).as_deref(),
            Some("<span class=\"msg-replies\">1 reply</span>")
        );
        assert_eq!(
            line_of(replies(2, 3)).as_deref(),
            Some("<span class=\"msg-replies\">2 replies</span>"),
            "a reply held after upstream deleted it is none missing"
        );
        assert_eq!(line_of(replies(0, 0)), None);
        assert_eq!(line_of(None), None);
    }

    /// A document's sections are one per item, each keyed by the item
    /// it wraps, with the frontmatter and the `<details>` wrappers
    /// unkeyed between them — the shape a diff subtracts by. And their
    /// join is the document: sectioning changed no byte.
    #[test]
    fn every_item_is_one_keyed_section_and_the_join_is_the_document() {
        let mut chat = mk_chat();
        let spoken = chat.render_units[0].items[0].clone();
        chat.render_units[0].items = vec![
            spoken.clone(),
            aside_item("aside-1", "first tool"),
            aside_item("aside-2", "second tool"),
            spoken.clone(),
        ];
        let sections = render_markdown(
            &test_profile(),
            &chat,
            &chat.render_units[0],
            "Test · Bridge Crew",
        );
        let keys: Vec<Option<&str>> = sections.iter().map(|s| s.uuid.as_deref()).collect();
        assert_eq!(
            keys,
            vec![
                None,
                Some(spoken.message_uuid.as_str()),
                None,
                Some("aside-1"),
                Some("aside-2"),
                None,
                Some(spoken.message_uuid.as_str()),
            ],
            "{sections:#?}"
        );
        for s in &sections {
            if let Some(uuid) = &s.uuid {
                let class = s.class.as_deref().expect("every message is in a box");
                assert!(class.starts_with("msg msg--test"), "{class}");
                assert!(inside_box(uuid, class, &s.md).is_some(), "{}", s.md);
            }
        }
        assert!(
            sections[0].md.starts_with("---\nname:"),
            "{}",
            sections[0].md
        );
        assert!(sections[2].md.starts_with("<details"), "{}", sections[2].md);
        assert_eq!(sections[5].md, "</details>\n\n");
    }

    #[test]
    fn attachment_without_href_falls_back_to_placeholder() {
        let mut chat = mk_chat();
        chat.render_units[0].items[0] = NormalizedChatItem {
            kind: ItemKind::Attachment,
            text: Some("Viewscreen capture".to_string()),
            attachments: vec![NormalizedAttachment {
                href: None,
                file_name: Some("bridge-viewscreen.jpg".to_string()),
                mime_type: Some("image/jpeg".to_string()),
                byte_len: Some(384),
                source_url: Some("https://example/vscapture".to_string()),
                ref_id: None,
                key: None,
            }],
            ..chat.render_units[0].items[0].clone()
        };
        let profile = RenderProfile {
            provider: Provider::Test,
            source_label: "Test".to_string(),
            chat_kind: Kind::new("Test Chat"),
            message_kind: Kind::new("Test Message"),
            reaction_kind: Kind::new("Test Reaction"),
            chat_entity_kind: ENTITY_KIND_CONVERSATION,
            stamp_precision: RecordStampPrecision::Seconds,
            render_version: 1,
            text_format: TextFormat::Markdown,
            layout: Layout::Conversation,
            remote_media: None,
        };
        let md = join(&render_markdown(
            &profile,
            &chat,
            &chat.render_units[0],
            "Test",
        ));
        assert!(md.contains("not downloaded"));
        assert!(md.contains("https://example/vscapture"));
    }

    /// An attachment with a key is linked at its key address whether or
    /// not its bytes are held, so the page does not change when they
    /// land; its source's own id for the file is percent-encoded there.
    #[test]
    fn an_attachment_with_a_key_is_linked_at_it_held_or_not() {
        let mut chat = mk_chat();
        chat.render_units[0].items[0].kind = ItemKind::Attachment;
        chat.render_units[0].items[0].attachments = vec![NormalizedAttachment {
            href: None,
            file_name: Some("warp-core-schematic.pdf".to_string()),
            mime_type: Some("application/pdf".to_string()),
            byte_len: Some(52 << 20),
            source_url: None,
            ref_id: Some("F\"07/x".to_string()),
            key: Some(crate::types::FileKey {
                edge: "test_attachments",
                file: "F\"07/x".to_string(),
            }),
        }];
        let draw = |blobs: &BlobBundle| {
            let doc = link_attachments(
                &chat.render_units[0],
                &Files {
                    step: "enterprise/ingest",
                    bundle: blobs,
                    carried: &[],
                },
            );
            join(&render_markdown(&test_profile(), &chat, &doc, "Test"))
        };
        let not_held = draw(&BlobBundle::default());
        assert!(
            not_held.contains(
                "📎 [warp-core-schematic.pdf](/data/enterprise/ingest/ref/test_attachments/F%2207%2Fx) — 52.0 MiB"
            ),
            "{not_held}"
        );
        assert!(!not_held.contains("file-missing"), "{not_held}");

        let mut held = BlobBundle::default();
        held.add_stored_with_bytes(
            "F\"07/x",
            "enterprise/ingest",
            vec![0; 2048],
            Some("application/pdf".into()),
        );
        assert_eq!(draw(&held), not_held);
    }

    /// An attachment whose stored bytes the blob store has lost is a
    /// problem on its message, not a silent placeholder.
    #[test]
    fn an_attachment_the_blob_store_lost_is_reported() {
        let mut chat = mk_chat();
        chat.render_units[0].items[0].attachments = vec![NormalizedAttachment {
            href: None,
            file_name: Some("away-team-scan.png".to_string()),
            mime_type: Some("image/png".to_string()),
            byte_len: None,
            source_url: None,
            ref_id: Some("scan-1".to_string()),
            key: None,
        }];
        let mut blobs = BlobBundle::default();
        blobs.mark_missing("scan-1");
        let doc = link_attachments(
            &chat.render_units[0],
            &Files {
                step: "enterprise/ingest",
                bundle: &blobs,
                carried: &[],
            },
        );

        let problems = &doc.items[0].problems;
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert_eq!(problems[0].reason, Reason::BlobMissing);
        assert_eq!(problems[0].sample, "away-team-scan.png");
    }

    /// The images a message carries are its document's, under the
    /// message's row, by the type the blob store gives them, a part of a
    /// stored message among them: a file that is no image and one whose
    /// bytes are not held are not.
    #[test]
    fn a_message_carries_its_held_images() {
        let mut chat = mk_chat();
        let attachment = |name: &str, ref_id: &str| NormalizedAttachment {
            href: None,
            file_name: Some(name.to_string()),
            mime_type: None,
            byte_len: None,
            source_url: None,
            ref_id: Some(ref_id.to_string()),
            key: None,
        };
        chat.render_units[0].items[0].attachments = vec![
            attachment("nebula.png", "nebula"),
            attachment("nebula-again.png", "nebula-again"),
            attachment("orders.pdf", "orders"),
            attachment("not-yet.png", "not-yet"),
            attachment("in-a-message.png", "part"),
        ];
        let step = "enterprise/ingest";
        let mut blobs = BlobBundle::default();
        let png = b"\x89PNG\r\n\x1a\n nebula".to_vec();
        blobs.add_stored_with_bytes("nebula", step, png.clone(), Some("image/png".into()));
        blobs.add_stored_with_bytes("nebula-again", step, png.clone(), Some("image/png".into()));
        blobs.add_stored_with_bytes(
            "orders",
            step,
            b"%PDF-".to_vec(),
            Some("application/pdf".into()),
        );
        blobs.add_stored_with_bytes(
            "eml",
            step,
            b"Subject: x".to_vec(),
            Some("message/rfc822".into()),
        );
        let message = blobs.get("eml").unwrap().clone();
        let nebula = blobs.get("nebula").unwrap().blake3.clone();
        let part = datalib_etl::blob_cas::Described {
            blake3: "f".repeat(64),
            byte_len: 9,
            content_type: Some("image/png".into()),
        };
        assert!(blobs.add_part("part", &message, ("email_blobs", "eml"), part, None));
        let mut docs = Vec::new();
        render_all(
            &test_profile(),
            &[chat],
            "test",
            step,
            &HashMap::from([("100".to_string(), blobs)]),
            &Progress::noop(),
            &mut |doc| {
                docs.push(doc);
                Ok(())
            },
        )
        .unwrap();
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

    /// Guards the email's way in: a part its text links, which no
    /// attachment lists, is carried by the message it is said to be
    /// carried by, and by no other.
    #[test]
    fn a_message_carries_the_parts_it_is_said_to() {
        let chat = mk_chat();
        let step = "mail/ingest";
        let mut blobs = BlobBundle::default();
        blobs.add_stored_with_bytes(
            "eml",
            step,
            b"Subject: x".to_vec(),
            Some("message/rfc822".into()),
        );
        let message = blobs.get("eml").unwrap().clone();
        let part = |blake3: &str, content_type: &str| datalib_etl::blob_cas::Described {
            blake3: blake3.repeat(64),
            byte_len: 9,
            content_type: Some(content_type.into()),
        };
        let key = ("email_blobs", "eml");
        assert!(blobs.add_part("inline:a", &message, key, part("a", "image/png"), None));
        assert!(blobs.add_part("inline:b", &message, key, part("b", "text/html"), None));
        let row = chat.render_units[0].items[0].message_uuid.clone();
        let carried = |message_uuid: &str, ref_id: &str| Carried {
            message_uuid: message_uuid.into(),
            ref_id: ref_id.into(),
        };
        let mut docs = Vec::new();
        let mut keep = |doc| {
            docs.push(doc);
            Ok(())
        };
        let progress = Progress::noop();
        let profile = test_profile();
        let mut renderer = ChatRenderer::new(&profile, "test", step, 1, &progress, &mut keep);
        renderer
            .render_chat_carrying(
                &chat,
                &blobs,
                &[
                    carried(&row, "inline:a"),
                    carried(&row, "inline:b"),
                    carried("no-such-message", "inline:a"),
                ],
            )
            .unwrap();
        drop(renderer);
        assert_eq!(
            docs[0].images,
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
        let base = chat.render_units[0].items[0].clone();
        let item = |id: &str, branch: &[&str]| NormalizedChatItem {
            reply_to: None,
            message_uuid: id.to_string(),
            text: Some(format!("text of {id}")),
            branch: branch.iter().map(|b| b.to_string()).collect(),
            reactions: Vec::new(),
            ..base.clone()
        };
        chat.render_units[0].items = vec![
            item("q-original", &["q-original"]),
            item("a-first", &["q-original", "a-first"]),
            item("a-retried", &["q-original"]),
            item("q-edited", &[]),
            item("a-edited", &[]),
        ];
        let md = join(&render_markdown(
            &test_profile(),
            &chat,
            &chat.render_units[0],
            "Test",
        ));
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
        assert_eq!(rows.len(), 6, "every version keeps its own grid row");
        assert!(
            rows[0].preview.starts_with("text of q-edited"),
            "the document's text is the version shown: {}",
            rows[0].preview
        );
    }

    /// A provider that does not know an attachment's size gets it from
    /// the bytes, rather than "size unknown" beside a file on disk.
    #[test]
    fn a_held_attachment_takes_its_size_from_its_bytes() {
        let mut chat = mk_chat();
        chat.render_units[0].items[0].attachments = vec![NormalizedAttachment {
            href: None,
            file_name: Some("warp-core-schematic.pdf".to_string()),
            mime_type: None,
            byte_len: None,
            source_url: None,
            ref_id: Some("schematic".to_string()),
            key: None,
        }];
        let mut blobs = BlobBundle::default();
        blobs.add_stored_with_bytes(
            "schematic",
            "enterprise/ingest",
            vec![0; 2048],
            Some("application/pdf".into()),
        );
        let doc = link_attachments(
            &chat.render_units[0],
            &Files {
                step: "enterprise/ingest",
                bundle: &blobs,
                carried: &[],
            },
        );

        assert_eq!(doc.items[0].attachments[0].byte_len, Some(2048));
        assert!(doc.items[0].attachments[0].href.is_some());
    }

    /// An attachment its source's blob store holds is linked at its
    /// address there.
    #[test]
    fn a_stored_attachment_is_linked_not_copied() {
        let mut chat = mk_chat();
        chat.render_units[0].items[0].attachments = vec![NormalizedAttachment {
            href: None,
            file_name: Some("warp-core-schematic.pdf".to_string()),
            mime_type: None,
            byte_len: None,
            source_url: None,
            ref_id: Some("schematic".to_string()),
            key: None,
        }];
        let hash = "ab".repeat(32);
        let mut blobs = BlobBundle::default();
        blobs.add_stored(
            "schematic",
            "enterprise/ingest",
            datalib_etl::blob_cas::Described {
                blake3: hash.clone(),
                byte_len: 2048,
                content_type: Some("application/pdf".into()),
            },
            None,
        );
        let doc = link_attachments(
            &chat.render_units[0],
            &Files {
                step: "enterprise/ingest",
                bundle: &blobs,
                carried: &[],
            },
        );

        let att = &doc.items[0].attachments[0];
        assert_eq!(
            att.href.as_deref(),
            Some(format!("/data/enterprise/ingest/blob/{hash}").as_str())
        );
        assert_eq!(att.byte_len, Some(2048));
    }

    #[test]
    fn chat_source_url_surfaces_in_title_and_chat_datalib_node() {
        let profile = RenderProfile {
            provider: Provider::Test,
            source_label: "Test".to_string(),
            chat_kind: Kind::new("Test Chat"),
            message_kind: Kind::new("Test Message"),
            reaction_kind: Kind::new("Test Reaction"),
            chat_entity_kind: ENTITY_KIND_CONVERSATION,
            stamp_precision: RecordStampPrecision::Seconds,
            render_version: 1,
            text_format: TextFormat::Markdown,
            layout: Layout::Conversation,
            remote_media: None,
        };
        let mut chat = mk_chat();
        chat.source_url = Some("https://example.com/post/42".to_string());

        // Title gets the `↗` source link.
        let md = join(&render_markdown(
            &profile,
            &chat,
            &chat.render_units[0],
            "Test",
        ));
        assert!(
            md.contains("class=\"source-link\"") && md.contains("https://example.com/post/42"),
            "title carries the source linkout: {md}"
        );

        // The chat-level grid row (first row) carries it too.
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
        let profile = RenderProfile {
            provider: Provider::Test,
            source_label: "Test".to_string(),
            chat_kind: Kind::new("Test Chat"),
            message_kind: Kind::new("Test Message"),
            reaction_kind: Kind::new("Test Reaction"),
            chat_entity_kind: ENTITY_KIND_CONVERSATION,
            stamp_precision: RecordStampPrecision::Seconds,
            render_version: 1,
            text_format: TextFormat::Markdown,
            layout: Layout::Conversation,
            remote_media: None,
        };
        let mut chat = mk_chat();
        let mut next = chat.render_units[0].items[0].clone();
        next.message_uuid = "55555555-5555-5555-5555-555555555555".to_string();
        chat.render_units[0].items[0].text = Some("```rust\nfn main() {".to_string());
        chat.render_units[0].items.push(next);

        let md = join(&render_markdown(
            &profile,
            &chat,
            &chat.render_units[0],
            "Test",
        ));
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
        chat.display = "WhatsApp user …0108".to_string();
        assert_eq!(chat_heading(&chat), "WhatsApp user …0108");
        chat.title = Some("#bridge: Make it so.".to_string());
        assert_eq!(chat_heading(&chat), "#bridge: Make it so.");
    }

    /// An email's subject is its chat's name and is in none of its
    /// messages, so when the name was cut to a heading's length, the words
    /// past the cut could not be searched for. The front matter keeps the
    /// whole line as `title`, which the search index takes as its title.
    #[test]
    fn a_cut_name_keeps_its_whole_line_in_the_front_matter() {
        let front_of = |chat: NormalizedChat| -> (Vec<(String, String)>, Option<String>) {
            let mut docs = Vec::new();
            render_all(
                &test_profile(),
                &[chat],
                "test",
                "test/ingest",
                &HashMap::new(),
                &Progress::noop(),
                &mut |doc| {
                    docs.push(doc);
                    Ok(())
                },
            )
            .unwrap();
            let doc = docs.remove(0);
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
            let name = doc
                .rows
                .iter()
                .find(|r| r.is_document)
                .and_then(|r| r.name.clone());
            (facts, name)
        };
        let subject = "Senior staff: the warp core breach drill moves to Thursday, \
                       bring the dilithium inventory and Geordi's plasma flow figures";
        let mut chat = mk_chat();
        chat.display = subject.to_string();
        chat.title = Some(subject.to_string());
        let (facts, name) = front_of(chat);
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

        let (facts, _) = front_of(mk_chat());
        assert_eq!(facts, [("name".into(), "Bridge Crew".into())]);
    }

    #[test]
    fn per_message_source_url_surfaces_in_header_and_datalib_node() {
        let profile = RenderProfile {
            provider: Provider::Test,
            source_label: "Test".to_string(),
            chat_kind: Kind::new("Test Chat"),
            message_kind: Kind::new("Test Message"),
            reaction_kind: Kind::new("Test Reaction"),
            chat_entity_kind: ENTITY_KIND_CONVERSATION,
            stamp_precision: RecordStampPrecision::Seconds,
            render_version: 1,
            text_format: TextFormat::Markdown,
            layout: Layout::Conversation,
            remote_media: None,
        };
        let mut chat = mk_chat();
        chat.render_units[0].items[0].source_url = Some("https://slack.example/p123".to_string());

        // Message header carries a `↗` linkout.
        let md = join(&render_markdown(
            &profile,
            &chat,
            &chat.render_units[0],
            "Test",
        ));
        assert!(
            md.contains("class=\"source-link\"") && md.contains("https://slack.example/p123"),
            "message header carries the per-message linkout: {md}"
        );

        // The message-level grid row (row[1], after the chat row) carries it.
        let rows = rows_of(&profile, &chat);
        let msg = rows
            .iter()
            .find(|r| r.kind == profile.message_kind.label())
            .unwrap();
        assert_eq!(
            msg.source_url.as_deref(),
            Some("https://slack.example/p123")
        );
    }

    #[test]
    fn kind_label_overrides_message_kind_in_datalib_node() {
        let profile = RenderProfile {
            provider: Provider::Test,
            source_label: "Test".to_string(),
            chat_kind: Kind::new("Test Chat"),
            message_kind: Kind::new("Test Message"),
            reaction_kind: Kind::new("Test Reaction"),
            chat_entity_kind: ENTITY_KIND_CONVERSATION,
            stamp_precision: RecordStampPrecision::Seconds,
            render_version: 1,
            text_format: TextFormat::Markdown,
            layout: Layout::Conversation,
            remote_media: None,
        };
        let mut chat = mk_chat();
        chat.render_units[0].items[0].kind_label = Some(Kind::new("LLM Response"));

        let rows = rows_of(&profile, &chat);
        // The message row uses the override, not the profile default.
        assert!(rows.iter().any(|r| r.kind == "LLM Response"));
        assert!(!rows.iter().any(|r| r.kind == "Test Message"));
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
            text_format: TextFormat::Markdown,
            layout: Layout::Conversation,
            remote_media: None,
        }
    }

    /// An item upstream never stamped must reach the grid with a null
    /// stamp, not a real-looking `1970-01-01T00:00:00+00:00`.
    #[test]
    fn undated_item_gets_a_null_created_at_not_the_epoch() {
        let profile = test_profile();
        let mut chat = mk_chat();
        chat.render_units[0].items[0].date_ms = None;
        chat.render_units[0].items[0].reactions[0].date_ms = None;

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
    fn chat_row_is_the_document_and_brackets_the_render_unit() {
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
        chat.render_units[0].items[0].date_offset_secs = Some(3600);
        let rows = rows_of(&profile, &chat);
        let doc = rows.iter().find(|r| r.is_document).unwrap();
        assert_eq!(doc.created_at.as_deref(), Some("2364-04-11T01:00:00+01:00"));
        assert_eq!(doc.modified_at.as_deref(), Some("2364-04-11T00:00:10Z"));
        let message = rows
            .iter()
            .find(|r| r.uuid == chat.render_units[0].items[0].message_uuid)
            .unwrap();
        assert_eq!(
            message.created_at.as_deref(),
            Some("2364-04-11T01:00:00+01:00")
        );
    }

    /// An empty render unit is reachable — `render_markdown` renders it as
    /// "_(no messages)_" — and used to hand its chat-level row a 1970
    /// stamp.
    #[test]
    fn empty_render_unit_chat_row_has_no_timestamp() {
        let profile = test_profile();
        let mut chat = mk_chat();
        chat.render_units[0].items.clear();

        let rows = rows_of(&profile, &chat);
        assert_eq!(rows.len(), 1, "only the chat-level row");
        assert_eq!(rows[0].created_at, None);
    }

    /// A dated render unit is unaffected, and a render unit whose *first* item is
    /// undated still takes the earliest real stamp rather than a null.
    #[test]
    fn chat_row_takes_the_earliest_real_timestamp() {
        let profile = test_profile();
        let mut chat = mk_chat();
        let dated = chat.render_units[0].items[0].clone();
        let mut undated = dated.clone();
        undated.message_uuid = "55555555-5555-5555-5555-555555555555".to_string();
        undated.date_ms = None;
        undated.reactions.clear();
        // Undated first, the order every provider's `sort_by_key` gives
        // (`None < Some`).
        chat.render_units[0].items = vec![undated, dated];

        let rows = rows_of(&profile, &chat);
        assert_eq!(
            rows[0].created_at.as_deref(),
            Some("2364-04-11T00:00:00Z"),
            "chat row keeps the render unit's earliest real stamp",
        );
    }

    #[test]
    fn undated_item_renders_words_not_a_fake_date_in_markdown() {
        let profile = test_profile();
        let mut chat = mk_chat();
        chat.render_units[0].items[0].date_ms = None;
        let md = join(&render_markdown(
            &profile,
            &chat,
            &chat.render_units[0],
            "Test",
        ));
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
        assert_eq!(
            reactor(&r(
                datalib_handle::Handle::email("riker@enterprise.org"),
                "Will Riker"
            )),
            "[Will Riker](mailto:riker@enterprise.org \"Will Riker <riker@enterprise.org>\")"
        );
        assert_eq!(reactor(&r(None, "[Me]")), "\\[Me\\]");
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
        let line = item::recipients_line(&addressed(&[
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
        assert_eq!(item::recipients_line(&[]), None);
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
        chat.render_units[0].items[0].recipients = vec![troi];
        let md = join(&render_markdown(
            &test_profile(),
            &chat,
            &chat.render_units[0],
            "Test",
        ));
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
        chat.render_units[0].items[0].recipients = vec![crate::types::Recipient::the_account()];
        let md = join(&render_markdown(
            &test_profile(),
            &chat,
            &chat.render_units[0],
            "Test",
        ));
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
        let line = item::recipients_line(&addressed(&[Recipient {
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
        chat.display = "a\n---\nb".into();
        chat.external_id = Some("e\nname: forged".into());
        let sections = render_markdown(&test_profile(), &chat, &chat.render_units[0], "t\n---");
        let front = &sections[0].md;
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
