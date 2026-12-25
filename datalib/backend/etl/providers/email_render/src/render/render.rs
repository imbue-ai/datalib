//! Email (JMAP) render: convert parsed threads into the shared
//! `chat-common` normalized model, and leave writing the markdown and
//! the nodes to [`datalib_etl_chat_common::render::ChatRenderer`].

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::parse::{render_unit_key, EmailStore, EmailThreadRenderUnit, Shared};
use super::{google_talk, ids};
use anyhow::{Context, Result};
use datalib_blob_store::ref_address;
use datalib_etl::blob_cas::{blake3_hex, BlobBundle, Described};
use datalib_etl::bulk::BulkUpsertable;
use datalib_etl::progress::Progress;
use datalib_etl::remote_media::{self, Text};
use datalib_etl_chat_common::normalize::iso_to_ms;
use datalib_etl_chat_common::render::{Carried, ChatRenderer, RenderProfile, RenderUnits};
use datalib_etl_chat_common::types::{
    own_stamp_ms, AuthorKind, ItemKind, NamedPerson, NormalizedChat, NormalizedChatItem,
    NormalizedDoc, Recipient, RecipientRole, UpstreamRef,
};
use datalib_etl_chat_common::unread::{is_unread, Marks};
use datalib_etl_email::ingest::db::{LoadedAttachment, LoadedEmail};
use datalib_etl_email::ingest::labels;
use datalib_etl_email::ingest::schema_raw::{EmlBlobRow, REMOTE_MEDIA};
use datalib_etl_email::mailbox_labels::MailboxNode;
use datalib_etl_render::blocks::{self, link, name, Block, Inline};
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::html::{code_span_parts, md_code_block, without_bidi_controls};
use datalib_etl_render::inputs::{Inputs, Lookup};
use datalib_etl_render::pages::{batches, PageSize};
use datalib_etl_render::words::of_markdown;
use datalib_handle::Handle;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
use datalib_schema::providers::Provider;
use mail_parser::{AddressList, MessageParser, MessagePart, PartKind};

/// Bump when what this crate writes for a document changes, so that the
/// documents already stored are rendered again.
pub const RENDER_VERSION: u32 = 32;

/// The title of a thread whose first email has no subject.
const NO_SUBJECT: &str = "(no subject)";

/// Which webmail to build each email's `↗` outlink for. Mirrors
/// `datalib_etl_email_config::EmailOutlink`; `outlink_format` in this
/// crate's `processor.rs` maps the config enum onto this one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutlinkFormat {
    Gmail,
    Fastmail,
}

fn email_outlink(
    fmt: Option<OutlinkFormat>,
    em: &LoadedEmail,
    mailbox_labels: &[String],
) -> Option<String> {
    match fmt? {
        OutlinkFormat::Gmail => gmail_outlink(em.message_id.as_deref()?),
        OutlinkFormat::Fastmail => Some(fastmail_outlink(
            primary_mailbox(mailbox_labels),
            &em.id,
            &em.thread_id,
        )),
    }
}

fn gmail_outlink(message_id: &str) -> Option<String> {
    let id = message_id
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim();
    if id.is_empty() {
        return None;
    }
    Some(format!(
        "https://mail.google.com/mail/u/0/#search/rfc822msgid:{}",
        percent_encode(id)
    ))
}

fn fastmail_outlink(mailbox: &str, email_id: &str, thread_id: &str) -> String {
    format!(
        "https://app.fastmail.com/mail/{}/{thread_id}.{email_id}",
        percent_encode(mailbox)
    )
}

fn primary_mailbox(labels: &[String]) -> &str {
    labels
        .iter()
        .find(|n| n.eq_ignore_ascii_case("inbox"))
        .or_else(|| labels.first())
        .map(String::as_str)
        .unwrap_or("Inbox")
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// What a person calls the source, on every row.
pub const SOURCE_LABEL: &str = "Mail";

fn profile() -> RenderProfile {
    RenderProfile {
        stamp_precision: ids::STAMP_PRECISION,
        provider: Provider::Email,
        source_label: SOURCE_LABEL.to_string(),
        chat_kind: crate::kinds::EMAIL_THREAD,
        message_kind: crate::kinds::EMAIL,
        reaction_kind: crate::kinds::EMAIL_REACTION,
        chat_entity_kind: ids::KIND_THREAD,
        render_version: RENDER_VERSION,
        layout: datalib_etl_chat_common::Layout::Conversation,
        remote_media: None,
    }
}

/// The config key the render's label filter is written under.
const K_ONLY_RENDER_LABELS: &str = "only_render_labels";

/// The render params recorded alongside the cursor. Both params change
/// what the tree should contain for documents the upstream diff would
/// never surface, so a change to either re-renders everything.
pub fn render_params(outlink: Option<OutlinkFormat>, only_labels: &[String]) -> serde_json::Value {
    // Sorted so a reordered config list isn't mistaken for a change.
    let mut labels: Vec<&str> = only_labels.iter().map(String::as_str).collect();
    labels.sort_unstable();
    serde_json::json!({
        "outlink_format": outlink.map(|o| match o {
            OutlinkFormat::Gmail => "gmail",
            OutlinkFormat::Fastmail => "fastmail",
        }),
        "only_render_labels": labels,
    })
}

/// What [`render_all`] did with the threads it was handed.
pub struct Rendered {
    pub render_units: RenderUnits,
    /// The threads the label filter keeps out, by render unit key: left out
    /// on purpose, so their documents go.
    pub excluded: Vec<String>,
}

/// How one page of a store's render ended, for the processor to declare
/// before the next page is read.
pub struct PageEnd {
    /// The stale threads this page looked at, by render unit key: declared
    /// with nothing first, so one that builds no chat goes once the diff
    /// says its emails left.
    pub looked_at: Vec<String>,
    pub rendered: Rendered,
}

/// What every thread's render looks up: mailbox and account names.
struct Lookups {
    mailbox_name: HashMap<String, String>,
    account_label: HashMap<String, String>,
    mailboxes: Mailboxes,
}

/// The mailbox rows, as the tree of labels needs them.
#[derive(Default)]
struct Mailboxes {
    by_id: HashMap<String, MailboxNode>,
    /// Name → the ids of every mailbox of that name, across accounts.
    by_name: HashMap<String, Vec<String>>,
}

impl Mailboxes {
    fn new(payloads: &[serde_json::Value]) -> Self {
        let mut out = Mailboxes::default();
        for node in payloads.iter().filter_map(MailboxNode::from_payload) {
            out.by_name
                .entry(node.name.clone())
                .or_default()
                .push(node.id.clone());
            out.by_id.insert(node.id.clone(), node);
        }
        out
    }
}

/// Each configured label no mailbox has. It selects no thread, and if
/// every label is misspelled the source renders nothing, so a person has
/// to hear of it. Keyed under `config:`, as a download's configured
/// entries are, and reported whole every run, so correcting the config
/// clears it.
pub fn unmatched_label_rows(
    shared: &Shared,
    source_id: &str,
    only_labels: &[String],
) -> Vec<ProblemRow> {
    super::parse::resolve_labels(&shared.mailboxes, only_labels)
        .unmatched
        .iter()
        .map(|label| {
            ProblemRow::new(
                source_id,
                Stage::Render,
                Scope::Entity(&format!("config:{K_ONLY_RENDER_LABELS}:{label}")),
                None,
                Severity::Warning,
                Problem::explained(
                    Reason::NotFound,
                    Some(K_ONLY_RENDER_LABELS.to_string()),
                    &format!(
                        "{label:?}: no mailbox with this label path, so it selects no thread; \
                         check spelling / parent path"
                    ),
                ),
            )
        })
        .collect()
}

impl Lookups {
    fn new(shared: &Shared) -> Self {
        // mailbox id → the name its label chip shows, empty for none.
        let mailbox_name = shared
            .mailboxes
            .iter()
            .filter_map(|m| {
                let id = m.get("id")?.as_str()?.to_string();
                Some((id, chip_name(m)))
            })
            .collect();
        let account_label = shared
            .accounts
            .iter()
            .filter_map(|(id, a)| Some((id.clone(), account_label_from_payload(id, a)?)))
            .collect();
        Lookups {
            mailbox_name,
            account_label,
            mailboxes: Mailboxes::new(&shared.mailboxes),
        }
    }
}

/// Renders every thread `store` hands out, a page at a time; `on_page`
/// is called with how each page ended before the next is read. On a full walk
/// under a label filter, a first page names the threads the filter
/// keeps out, which were never loaded.
pub fn render_store(
    store: &EmailStore,
    source_id: &str,
    outlink: Option<OutlinkFormat>,
    size: PageSize,
    progress: &Progress,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
    on_page: &mut dyn FnMut(PageEnd) -> Result<()>,
) -> Result<()> {
    let elapsed_ms = store.scan.scan_elapsed.map(|d| d.as_millis() as u64);
    tracing::info!(
        source = source_id,
        scan_elapsed_ms = elapsed_ms,
        threads_to_render = store.threads,
        cold_start = store.scan.render.is_none(),
        "[render] email dolt_diff scan"
    );
    let keys = |pairs: &[(String, String)]| -> Vec<String> {
        pairs.iter().map(|(a, t)| render_unit_key(a, t)).collect()
    };
    if !store.left_out.is_empty() {
        on_page(PageEnd {
            looked_at: Vec::new(),
            rendered: Rendered {
                render_units: Vec::new(),
                excluded: keys(&store.left_out),
            },
        })?;
    }
    let lookups = Lookups::new(&store.shared);
    let profile = profile();
    let mut renderer = ChatRenderer::new(
        &profile,
        source_id,
        &store.blob_step,
        store.threads,
        progress,
        on_doc_complete,
    );
    let mut pages = store.pages(size.render_units);
    while let Some(page) = store.next_page(&mut pages)? {
        render_page(
            &lookups,
            &page.docs,
            Some(store),
            size.bytes,
            source_id,
            outlink,
            &mut renderer,
        )?;
        let excluded = keys(&page.left_out);
        progress.inc(excluded.len() as u64);
        let looked_at = keys(&page.looked_at);
        on_page(PageEnd {
            looked_at,
            rendered: Rendered {
                render_units: renderer.take_render_units(),
                excluded,
            },
        })?;
    }
    Ok(())
}

/// Renders `docs` as one page, their `.eml`s already in their bundles.
pub fn render_all(
    shared: &Shared,
    docs: &[EmailThreadRenderUnit],
    source_id: &str,
    blob_step: &str,
    outlink: Option<OutlinkFormat>,
    progress: &Progress,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
) -> Result<Rendered> {
    let lookups = Lookups::new(shared);
    let profile = profile();
    let mut renderer = ChatRenderer::new(
        &profile,
        source_id,
        blob_step,
        docs.len(),
        progress,
        on_doc_complete,
    );
    render_page(
        &lookups,
        docs,
        None,
        u64::MAX,
        source_id,
        outlink,
        &mut renderer,
    )?;
    Ok(Rendered {
        render_units: renderer.finish().render_units,
        excluded: Vec::new(),
    })
}

/// One document per thread with an email. Each thread's `.eml`s are read from
/// `emls` a batch of at most `eml_bytes` ahead of its render: reading,
/// parsing and hashing them is most of the work.
fn render_page(
    lookups: &Lookups,
    docs: &[EmailThreadRenderUnit],
    emls: Option<&EmailStore>,
    eml_bytes: u64,
    source_id: &str,
    outlink: Option<OutlinkFormat>,
    renderer: &mut ChatRenderer<'_>,
) -> Result<()> {
    let threads: Vec<&EmailThreadRenderUnit> = docs
        .iter()
        .filter(|render_unit| !render_unit.emails.is_empty())
        .collect();
    let weights: Vec<u64> = threads.iter().map(|b| b.eml_bytes()).collect();
    for range in batches(&weights, eml_bytes) {
        let batch = &threads[range];
        let loaded;
        let batch: Vec<&EmailThreadRenderUnit> = match emls {
            Some(emls) => {
                loaded = emls.load_emls(batch)?;
                loaded.iter().collect()
            }
            None => batch.to_vec(),
        };
        for render_unit in batch {
            let (chat, bundle, carried) = build_chat(
                source_id,
                renderer.blob_step(),
                render_unit,
                lookups,
                outlink,
            );
            renderer
                .render_chat_carrying(&chat, &bundle, &carried)
                .context("email chat-common render")?;
        }
    }
    Ok(())
}

/// The `accounts` row is a JMAP `Account` object, a Gmail stand-in
/// shaped like one, or what the mbox config said. Only mbox and Gmail
/// carry an explicit address; JMAP's `name` is, per RFC 8620, "the
/// email address representing the owner of the account".
fn account_label_from_payload(id: &str, payload: &serde_json::Value) -> Option<String> {
    let s = |k: &str| payload.get(k).and_then(|v| v.as_str());
    datalib_etl_chat_common::account_label(id, s("emailAddress").or_else(|| s("email")), s("name"))
}

/// The account's address, which every thread names as the account. A
/// label that is not an address (a JMAP name that is not one, a bare id)
/// gives none.
fn account_handles(label: Option<&String>) -> Vec<Handle> {
    label.and_then(|l| Handle::email(l)).into_iter().collect()
}

fn build_chat(
    source_id: &str,
    blob_step: &str,
    render_unit: &EmailThreadRenderUnit,
    lookups: &Lookups,
    outlink: Option<OutlinkFormat>,
) -> (NormalizedChat, BlobBundle, Vec<Carried>) {
    let account_id = &render_unit.account_id;
    let thread_id = ids::thread(source_id, account_id, &render_unit.thread_id);
    let tuid = thread_id.uuid.clone();
    // The account row and each mailbox row are looked up per thread,
    // and declared as they are.
    let mailbox_name = render_unit
        .inputs
        .lookup("mailboxes", &lookups.mailbox_name);
    let account_label = render_unit
        .inputs
        .lookup("accounts", &lookups.account_label);
    let subject = render_unit
        .emails
        .first()
        .and_then(|e| e.subject.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| NO_SUBJECT.to_string());

    // The parts each page links, inside the `.eml` that holds them.
    let mut render_bundle = BlobBundle::new();
    let mut items: Vec<NormalizedChatItem> = Vec::with_capacity(render_unit.emails.len());
    // The lines of the Google Talk chat each email holds, drawn after it.
    let mut talks: Vec<Vec<NormalizedChatItem>> = Vec::with_capacity(render_unit.emails.len());
    // The parts each email carries, which its text links and no
    // attachment of its item lists.
    let mut carried: Vec<Carried> = Vec::new();

    for em in &render_unit.emails {
        let eml = render_unit.blobs.get(&em.blob_id);
        let mut parts: Vec<String> = Vec::new();
        // A part is linked inside its `.eml`, by the `.eml`'s key.
        let eml_key = (EmlBlobRow::TABLE, em.blob_id.as_str());
        let parsed_eml = eml
            .map(|b| ParsedEml::from_eml_bytes(b.bytes.as_deref().unwrap_or_default()))
            .unwrap_or_default();

        // Real downloadable attachments → bundle. Filled BEFORE the
        // inline parts so the inline pass can recognize a part that is
        // byte-for-byte one of them — Google Calendar ships the same
        // iCalendar payload both ways on every invite (an inline
        // `text/calendar; method=REQUEST` part plus an `invite.ics`
        // attachment part).
        let atts: &[LoadedAttachment] = render_unit
            .joins
            .attachments
            .get(&em.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        // `listed_hashes` holds only the ones that reach the "###
        // Attachments" list below — inline-dispositioned attachments are
        // filtered out of that list, so their bytes still need a body
        // reference or nothing would link them at all.
        let mut listed_hashes: HashSet<String> = HashSet::new();
        for a in atts {
            if !is_inline_attachment(a) {
                listed_hashes.insert(a.blob_id.clone());
            }
            if let Some(eml) = eml {
                let part = Described {
                    blake3: a.blob_id.clone(),
                    byte_len: a.size.unwrap_or(0).max(0) as u64,
                    content_type: a.content_type.clone(),
                };
                let name = a.name.as_deref().map(without_bidi_controls);
                if render_bundle.add_part(a.blob_id.clone(), eml, eml_key, part, name) {
                    parts.push(a.blob_id.clone());
                }
            }
        }

        // Inline `.eml` body parts → bundle, linked inside this email's
        // own `.eml`: a reply that repeats an image links its own copy.
        let mut inline_cid_to_href: HashMap<String, String> = HashMap::new();
        let mut loose_inline: Vec<String> = Vec::new();
        for inline in &parsed_eml.inline_parts {
            let b3 = blake3_hex(&inline.bytes);
            let ref_id = format!("inline:{b3}");
            let part = Described {
                blake3: b3.clone(),
                byte_len: inline.bytes.len() as u64,
                content_type: inline.content_type.clone(),
            };
            if !eml
                .is_some_and(|eml| render_bundle.add_part(ref_id.clone(), eml, eml_key, part, None))
            {
                continue;
            }
            parts.push(ref_id.clone());
            match &inline.cid {
                Some(cid) => {
                    if let Some(href) = render_bundle.href_for(&ref_id) {
                        inline_cid_to_href.entry(cid.clone()).or_insert(href);
                    }
                }
                None => {
                    // A non-image part that the attachment list already
                    // links adds nothing as a second body link — and
                    // that is the shape a calendar invite takes. Images
                    // keep their inline preview even when also listed;
                    // seeing the picture beats a second link to it.
                    let is_image = inline
                        .content_type
                        .as_deref()
                        .is_some_and(|ct| ct.starts_with("image/"));
                    if (!is_image && listed_hashes.contains(&b3)) || loose_inline.contains(&ref_id)
                    {
                        continue;
                    }
                    loose_inline.push(ref_id);
                }
            }
        }

        let linked: HashMap<String, String> = atts
            .iter()
            .filter_map(|a| Some((a.blob_id.clone(), render_bundle.href_for(&a.blob_id)?)))
            .collect();

        let mut problems = Vec::new();
        // The body (HTML → markdown, cid → the part's address), its
        // quoted reply history folded.
        let body = email_body(
            &parsed_eml,
            atts,
            &linked,
            &inline_cid_to_href,
            blob_step,
            &mut problems,
        );
        loose_inline.retain(|ref_id| {
            let href = render_bundle.href_for(ref_id);
            !href.is_some_and(|href| body.iter().any(|part| part.written().contains(&href)))
        });
        let (mut fresh, quoted) = split_quoted(body);
        // Only the fresh part: a quoted reply repeats the mentions of the
        // message it quotes.
        let mut mentions: Vec<Handle> = Vec::new();
        for part in &mut fresh {
            if let Said::Markdown(md) = part {
                for person in super::mentions::mention_chips(md) {
                    if !mentions.contains(&person) {
                        mentions.push(person);
                    }
                }
            }
        }

        // Its flags and the mailboxes it is filed under: drawn above the
        // body, and kept out of the row's Contents.
        let mailboxes = mailboxes_for_email(em, render_unit, mailbox_name);
        let labels: Vec<String> = flag_labels(render_unit.joins.keywords.get(&em.id))
            .into_iter()
            .chain(mailboxes.iter().cloned())
            .collect();
        let mut text: Vec<Block> = fresh.iter().flat_map(Said::blocks).collect();
        text.extend(folded(&quoted));
        // Loose inline parts the body never referenced.
        for ref_id in &loose_inline {
            let (Some(href), Some(fname)) = (
                render_bundle.href_for(ref_id),
                render_bundle.filename_for(ref_id),
            ) else {
                continue;
            };
            // An image only where it is one: any other part would draw as
            // a broken image rather than something the reader can open.
            let is_image = render_bundle
                .get(ref_id)
                .and_then(|b| b.content_type.as_deref())
                .is_some_and(|ct| ct.starts_with("image/"));
            text.push(Block::Para(vec![match is_image {
                true => Inline::Image {
                    alt: String::new(),
                    src: href,
                },
                false => link(&href, vec![name(format!("[file] {fname}"))]),
            }]));
        }
        // Attachment list (excluding inline parts already in the body).
        let trailing: Vec<Vec<Inline>> = atts
            .iter()
            .filter(|a| !is_inline_attachment(a))
            .map(|a| {
                let label = name(a.name.as_deref().unwrap_or(&a.part_id));
                match linked.get(&a.blob_id) {
                    Some(href) => vec![link(href, vec![label])],
                    None => vec![
                        label,
                        blocks::text(" "),
                        blocks::em("(blob not materialized)"),
                    ],
                }
            })
            .collect();
        if !trailing.is_empty() {
            text.push(Block::Heading(3, vec![blocks::text("Attachments")]));
            text.push(blocks::bullets(trailing));
        }

        // No `Date` header, or one we cannot parse, is a null
        // `created_at` — not the epoch — and the second is recorded.
        // There is no parent stamp to inherit here: an email thread's
        // items are the emails.
        let date_ms = own_stamp_ms(
            em.received_at.as_deref(),
            "received_at",
            iso_to_ms,
            &mut problems,
        );
        let email_id = ids::email(source_id, &em.account_id, &em.id, date_ms);
        carried.extend(parts.into_iter().map(|ref_id| Carried {
            message_uuid: email_id.uuid.clone(),
            ref_id,
        }));
        // A Google Talk chat is drawn as its lines; the email's own body
        // is a copy of them in HTML.
        let talk = match &parsed_eml.talk {
            Some(Ok(lines)) => {
                text = vec![blocks::note(format!(
                    "A Google Talk chat of {} message{}.",
                    lines.len(),
                    if lines.len() == 1 { "" } else { "s" }
                ))];
                talk_items(source_id, em, date_ms, lines)
            }
            Some(Err(why)) => {
                problems.push(Problem::field("text/xml", Reason::CoercionFailed, why));
                Vec::new()
            }
            None => Vec::new(),
        };
        talks.push(talk);
        // Every download path keeps a `Read` mark per email. Mail the
        // account sent is not exempted: it is unread only when upstream
        // says so, which a mail server rarely does.
        let unread = is_unread(
            &em.id,
            false,
            Marks {
                own: render_unit.marks.get(&em.id),
                conversation: None,
            },
            |_, _| None,
        );
        items.push(NormalizedChatItem {
            place: None,
            reply_to: None,
            message_uuid: email_id.uuid.clone(),
            author_handle: parsed_eml.from_handle.clone(),
            author_kind: AuthorKind::Named,
            author_display: if parsed_eml.from_display.is_empty() {
                "(unknown sender)".to_string()
            } else {
                parsed_eml.from_display.clone()
            },
            date_ms,
            // The sender's clock: Fastmail's `receivedAt` is the server's
            // UTC, and its `sentAt` keeps the `Date:` header's offset.
            date_offset_secs: [em.sent_at.as_deref(), em.received_at.as_deref()]
                .into_iter()
                .flatten()
                .find_map(datalib_time::written_offset_secs),
            text,
            kind: ItemKind::Text,
            attachments: Vec::new(),
            reactions: Vec::new(),
            labels: labels.clone(),
            system_note: None,
            // Per-email `↗` outlink into the source webmail.
            source_url: email_outlink(outlink, em, &mailboxes),
            kind_label: None,
            source_ref: Some(UpstreamRef::new(email_id.entity_kind, email_id.natural_key)),
            is_aside: false,
            message_id_header: em
                .message_id
                .as_deref()
                .and_then(message_id_key)
                .map(String::from),
            branch: Vec::new(),
            unread,
            replies: None,
            recipients: parsed_eml.recipients.clone(),
            mentions,
            problems,
        });
    }

    let replies = reply_targets(&render_unit.emails, &items);
    for (item, to) in items.iter_mut().zip(replies) {
        item.reply_to = to;
    }
    // A thread of chats alone, which Gmail gave no subject, is named
    // after who the account talked with.
    let named_after: Vec<NamedPerson> = if is_untitled_chat(&subject, &talks) {
        chat_partners(&items)
    } else {
        Vec::new()
    };
    let items: Vec<NormalizedChatItem> = items
        .into_iter()
        .zip(talks)
        .flat_map(|(email, talk)| std::iter::once(email).chain(talk))
        .collect();
    let account = account_node(
        source_id,
        account_id,
        account_label.get(account_id).cloned(),
    );
    let filed_under = label_paths(
        source_id,
        render_unit,
        &account,
        &lookups.mailboxes.by_name,
        render_unit
            .inputs
            .lookup("mailboxes", &lookups.mailboxes.by_id),
    );

    // The thread's title `↗` points at the root (first) email's outlink.
    let thread_source_url = items.first().and_then(|i| i.source_url.clone());
    let title = named_after.is_empty().then(|| subject.clone());
    let display = match named_after.as_slice() {
        [] => subject,
        people => people
            .iter()
            .map(|p| p.shown.as_str())
            .collect::<Vec<_>>()
            .join(", "),
    };
    let mut chat = NormalizedChat {
        named_after,
        account_handles: account_handles(account_label.get(account_id)),
        inputs: Vec::new(),
        id: render_unit_key(account_id, &render_unit.thread_id),
        containers: vec![account],
        filed_under,
        kind: None,
        chat_uuid: tuid.clone(),
        display,
        title,
        author: None,
        external_id: Some(thread_id.natural_key),
        source_url: thread_source_url,
        upstream_account: Some(account_id.clone()),
        render_units: vec![NormalizedDoc {
            orphan_reactions: Vec::new(),
            document_uuid: tuid,
            source_ref: None,
            items,
        }],
    };
    // After the account lookup above, so it is declared too.
    chat.inputs = render_unit.inputs.declared();
    (chat, render_bundle, carried)
}

/// The lines of a Google Talk chat as messages of its email's thread:
/// each said by its sender to its recipient, at Google's stamp, or at the
/// email's own where a line has none. Google's stamp is an instant with
/// no clock of its own.
fn talk_items(
    source_id: &str,
    em: &LoadedEmail,
    email_ms: Option<i64>,
    lines: &[google_talk::Line],
) -> Vec<NormalizedChatItem> {
    lines
        .iter()
        .enumerate()
        .map(|(index, line)| {
            let mut problems = Vec::new();
            let date_ms = own_stamp_ms(
                line.ms.as_deref(),
                "time",
                |ms| ms.parse().ok(),
                &mut problems,
            )
            .or(email_ms);
            let id = ids::talk_message(source_id, &em.account_id, &em.id, index, date_ms);
            let recipient = (!line.to.is_empty()).then(|| Recipient {
                role: RecipientRole::To,
                display: line.to.clone(),
                handle: Handle::email(&line.to),
                drawn: true,
            });
            NormalizedChatItem {
                place: None,
                reply_to: None,
                message_uuid: id.uuid.clone(),
                author_handle: Handle::email(&line.from),
                author_kind: AuthorKind::Named,
                author_display: if line.from.is_empty() {
                    "(unknown sender)".to_string()
                } else {
                    line.from.clone()
                },
                date_ms,
                date_offset_secs: None,
                text: blocks::typed(&line.text),
                kind: ItemKind::Text,
                attachments: Vec::new(),
                reactions: Vec::new(),
                labels: Vec::new(),
                system_note: None,
                source_url: None,
                kind_label: Some(crate::kinds::GOOGLE_TALK_MESSAGE),
                source_ref: Some(UpstreamRef::new(id.entity_kind, id.natural_key)),
                is_aside: false,
                message_id_header: None,
                branch: Vec::new(),
                unread: false,
                replies: None,
                recipients: recipient.into_iter().collect(),
                mentions: Vec::new(),
                problems,
            }
        })
        .collect()
}

/// A thread whose emails are all Google Talk chats, with no subject.
fn is_untitled_chat(subject: &str, talks: &[Vec<NormalizedChatItem>]) -> bool {
    subject == NO_SUBJECT && !talks.is_empty() && talks.iter().all(|t| !t.is_empty())
}

/// Who sent the chats: Gmail writes a chat's `From` as the other person
/// and its `To` as the account.
fn chat_partners(emails: &[NormalizedChatItem]) -> Vec<NamedPerson> {
    let mut seen = HashSet::new();
    emails
        .iter()
        .filter(|e| seen.insert(e.author_display.clone()))
        .map(|e| NamedPerson {
            shown: e
                .author_handle
                .as_ref()
                .map(Handle::value)
                .unwrap_or(&e.author_display)
                .to_string(),
            handle: e.author_handle.clone(),
        })
        .collect()
}

/// What each email answers: the email in the thread whose `Message-ID`
/// its `In-Reply-To` names, as that email's item uuid. `items` are the
/// emails' items, in the same order.
fn reply_targets(emails: &[LoadedEmail], items: &[NormalizedChatItem]) -> Vec<Option<String>> {
    let mut by_message_id: HashMap<&str, &str> = HashMap::new();
    for (em, item) in emails.iter().zip(items) {
        if let Some(id) = em.message_id.as_deref().and_then(message_id_key) {
            by_message_id.entry(id).or_insert(&item.message_uuid);
        }
    }
    emails
        .iter()
        .zip(items)
        .map(|(em, item)| {
            let to = *by_message_id.get(em.in_reply_to.as_deref().and_then(message_id_key)?)?;
            (to != item.message_uuid).then(|| to.to_string())
        })
        .collect()
}

/// A `Message-ID` as a key: the first id in the header, without its
/// angle brackets, which JMAP leaves off and a header keeps.
fn message_id_key(header: &str) -> Option<&str> {
    let id = header.split_whitespace().next()?.trim_matches(['<', '>']);
    (!id.is_empty()).then_some(id)
}

/// The account a thread is in, and the place its labels hang from. Like
/// every label, it is emitted once ([`containers`]), and a thread only
/// says where it sits.
fn account_node(source_id: &str, account_id: &str, label: Option<String>) -> DataNodeRow {
    let id = ids::account(source_id, account_id);
    DataNodeRow::new(id.uuid, source_id, crate::kinds::EMAIL_ACCOUNT)
        .named(label)
        .upstream(id.entity_kind, id.natural_key, account_id.to_string())
        .place()
}

/// The render unit every account and label is emitted under. It reads both
/// tables whole, so any change to either names it.
pub const CONTAINERS_RENDER_UNIT: &str = "accounts and mailboxes";
pub const CONTAINERS_READ: &[&str] = &["accounts", "mailboxes"];

/// Every account and every mailbox the store holds, each once, under its
/// account and the labels above it: an empty mailbox too, as the mail
/// client lists it. An mbox lists no mailboxes of its own, so its labels
/// are the ones its messages carry.
pub fn containers(source_id: &str, shared: &Shared) -> Vec<DataNodeRow> {
    let lookups = Lookups::new(shared);
    let inputs = Inputs::default();
    let mailboxes = inputs.lookup("mailboxes", &lookups.mailboxes.by_id);
    let accounts: BTreeSet<&str> = shared
        .accounts
        .iter()
        .map(|(id, _)| id.as_str())
        .chain(shared.mailbox_accounts.values().map(String::as_str))
        .collect();
    let account = |id: &str| account_node(source_id, id, lookups.account_label.get(id).cloned());
    let mut out: BTreeMap<String, DataNodeRow> = BTreeMap::new();
    for id in accounts {
        let node = account(id);
        out.insert(node.uuid.clone(), node);
    }
    for (mailbox_id, account_id) in &shared.mailbox_accounts {
        let mut at = Lineage::top().below(&account(account_id));
        for node in label_path(
            source_id,
            account_id,
            mailbox_id,
            &lookups.mailboxes.by_name,
            mailboxes,
        ) {
            let node = node.under(&at);
            at = at.below(&node);
            out.entry(node.uuid.clone()).or_insert(node);
        }
    }
    out.into_values().collect()
}

/// One path for each mailbox any of the thread's emails is in, from the
/// account down to it: the thread is filed under a label when any of its
/// emails carries it. System mailboxes (Inbox, Sent) are labels upstream
/// and are kept; Starred and Important are keywords, not mailboxes, and
/// file nothing.
fn label_paths(
    source_id: &str,
    render_unit: &EmailThreadRenderUnit,
    account: &DataNodeRow,
    by_name: &HashMap<String, Vec<String>>,
    mailboxes: Lookup<'_, HashMap<String, MailboxNode>>,
) -> Vec<Vec<DataNodeRow>> {
    let held: BTreeSet<&str> = render_unit
        .joins
        .mailboxes
        .values()
        .flatten()
        .map(String::as_str)
        .collect();
    held.into_iter()
        .map(|mailbox_id| {
            let mut path = vec![account.clone()];
            path.extend(label_path(
                source_id,
                &render_unit.account_id,
                mailbox_id,
                by_name,
                mailboxes,
            ));
            path
        })
        .collect()
}

/// A guard against a cyclic `parentId` chain.
const MAX_LABEL_DEPTH: usize = 64;

/// The labels from the top down to `mailbox_id`. A JMAP mailbox nests by
/// `parentId`. A Gmail label, an mbox's or Apple Mail's nests by the `/`
/// in its name (`Work/Clients/Acme`); a parent is the mailbox of that
/// name where the account has one, and otherwise a node keyed by its
/// path, which a rename replaces.
fn label_path(
    source_id: &str,
    account_id: &str,
    mailbox_id: &str,
    by_name: &HashMap<String, Vec<String>>,
    mailboxes: Lookup<'_, HashMap<String, MailboxNode>>,
) -> Vec<DataNodeRow> {
    let node = |id: &str, name: &str| {
        let i = ids::mailbox(source_id, account_id, id);
        DataNodeRow::new(i.uuid, source_id, crate::kinds::EMAIL_LABEL)
            .named((!name.is_empty()).then(|| name.to_string()))
            .upstream(i.entity_kind, i.natural_key, account_id.to_string())
            .place()
    };
    let Some(leaf) = mailboxes.get(mailbox_id) else {
        return vec![node(mailbox_id, "")];
    };
    if nests_by_slash(account_id, mailbox_id) {
        let segments: Vec<&str> = leaf.name.split('/').collect();
        let mut out = Vec::with_capacity(segments.len());
        for depth in 1..segments.len() {
            let prefix = segments[..depth].join("/");
            let name = segments[depth - 1];
            out.push(match mailbox_named(account_id, &prefix, by_name) {
                Some(id) => {
                    mailboxes.get(id);
                    node(id, name)
                }
                None => {
                    let i = ids::label_path(source_id, account_id, &prefix);
                    DataNodeRow::new(i.uuid, source_id, crate::kinds::EMAIL_LABEL)
                        .named(Some(name.to_string()))
                        .place()
                }
            });
        }
        out.push(node(mailbox_id, segments[segments.len() - 1]));
        return out;
    }
    let mut chain = vec![(mailbox_id, leaf)];
    while let Some(parent) = chain[chain.len() - 1].1.parent_id.as_deref() {
        if chain.len() >= MAX_LABEL_DEPTH || chain.iter().any(|(id, _)| *id == parent) {
            break;
        }
        let Some(row) = mailboxes.get(parent) else {
            break;
        };
        chain.push((parent, row));
    }
    chain
        .into_iter()
        .rev()
        .map(|(id, row)| node(id, &row.name))
        .collect()
}

/// Whether a mailbox's `/` means nesting: Gmail's labels and the
/// name-keyed ones of an mbox or Apple Mail. A JMAP mailbox nests by
/// `parentId`, and a `/` in its name is just a character.
fn nests_by_slash(account_id: &str, mailbox_id: &str) -> bool {
    mailbox_id.starts_with(&labels::gmail_mailbox_prefix(account_id))
        || mailbox_id.starts_with(labels::NAME_KEYED_PREFIX)
}

/// This account's mailbox named `name`: a Gmail label of that name, or
/// the name-keyed row an mbox or Apple Mail would have made for it.
fn mailbox_named<'a>(
    account_id: &str,
    name: &str,
    by_name: &'a HashMap<String, Vec<String>>,
) -> Option<&'a str> {
    let gmail = labels::gmail_mailbox_prefix(account_id);
    let keyed = labels::mailbox_id(account_id, name);
    by_name
        .get(name)?
        .iter()
        .find(|id| id.starts_with(&gmail) || **id == keyed)
        .map(String::as_str)
}

/// The name a mailbox's label chip shows; empty for one that says
/// nothing on a single email. Gmail's All Mail (a Takeout label) holds
/// every message; Fastmail's Archive, the same role, is a real folder.
fn chip_name(mailbox: &serde_json::Value) -> String {
    let field = |k: &str| mailbox.get(k).and_then(|v| v.as_str());
    match (field("name"), field("role")) {
        (Some("All Mail"), Some("archive")) => String::new(),
        (name, _) => name.unwrap_or("").to_string(),
    }
}

/// The JMAP keywords a person reads as labels, in a fixed order: Gmail's
/// Starred and Important arrive as `$flagged` and `$important`.
fn flag_labels(keywords: Option<&Vec<String>>) -> Vec<String> {
    let has = |k: &str| keywords.is_some_and(|kws| kws.iter().any(|x| x == k));
    [("$flagged", "Starred"), ("$important", "Important")]
        .into_iter()
        .filter(|(k, _)| has(k))
        .map(|(_, label)| label.to_string())
        .collect()
}

fn mailboxes_for_email(
    em: &LoadedEmail,
    render_unit: &EmailThreadRenderUnit,
    mailbox_name: Lookup<'_, HashMap<String, String>>,
) -> Vec<String> {
    render_unit
        .joins
        .mailboxes
        .get(&em.id)
        .map(Vec::as_slice)
        .unwrap_or(&[])
        .iter()
        .map(|mid| {
            mailbox_name
                .get(mid)
                .cloned()
                .unwrap_or_else(|| mid.clone())
        })
        .filter(|s| !s.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

// Quoted-text folding (the Gmail-style trimmed-quote view)

/// One text part of a body: as its sender typed it, or the markdown its
/// HTML became.
enum Said {
    Typed(String),
    Markdown(String),
}

impl Said {
    fn written(&self) -> &str {
        match self {
            Said::Typed(s) | Said::Markdown(s) => s,
        }
    }

    /// Cut in two at the byte `at`.
    fn split(self, at: usize) -> (Self, Self) {
        let halves = |s: String| (s[..at].to_string(), s[at..].to_string());
        match self {
            Said::Typed(s) => {
                let (before, after) = halves(s);
                (Said::Typed(before), Said::Typed(after))
            }
            Said::Markdown(s) => {
                let (before, after) = halves(s);
                (Said::Markdown(before), Said::Markdown(after))
            }
        }
    }

    fn blocks(&self) -> Vec<Block> {
        match self {
            Said::Typed(text) => typed(text, 0),
            Said::Markdown(md) => blocks::markdown(md),
        }
    }
}

/// A `text/plain` body, the lines a `>` marks as blocks of the quote they
/// are. Marks deeper than anyone reads are left as typed.
fn typed(text: &str, depth: usize) -> Vec<Block> {
    const MAX_DEPTH: usize = 16;
    let lines: Vec<&str> = text.lines().collect();
    let marked = |line: &str| depth < MAX_DEPTH && line.starts_with('>');
    let mut out = Vec::new();
    for run in lines.chunk_by(|a, b| marked(a) == marked(b)) {
        if !marked(run[0]) {
            out.extend(blocks::typed(&run.join("\n")));
            continue;
        }
        let inside = run.iter().map(|line| {
            let inside = &line[1..];
            inside.strip_prefix(' ').unwrap_or(inside)
        });
        let inside = typed(&inside.collect::<Vec<_>>().join("\n"), depth + 1);
        out.extend((!inside.is_empty()).then_some(Block::Quote(inside)));
    }
    out
}

/// `body` cut where the reply history it quotes begins, to be folded.
/// Conservative: only at a recognizable quote marker, and never where
/// nothing would be left before it (don't hide the whole message).
fn split_quoted(mut body: Vec<Said>) -> (Vec<Said>, Vec<Said>) {
    let attributed = |part: &Said| line_start(part.written(), is_attribution);
    let found = body
        .iter()
        .enumerate()
        .find_map(|(n, part)| Some((n, attributed(part)?)))
        .or_else(|| {
            let last = body.len().checked_sub(1)?;
            Some((last, trailing_quote(body[last].written())?))
        });
    let blank = |s: &str| s.trim().is_empty();
    let Some((n, at)) = found.filter(|&(n, at)| {
        !blank(&body[n].written()[..at]) || body[..n].iter().any(|p| !blank(p.written()))
    }) else {
        return (body, Vec::new());
    };
    let mut quoted = body.split_off(n);
    let (before, after) = quoted.remove(0).split(at);
    body.push(before);
    quoted.insert(0, after);
    (body, quoted)
}

fn is_attribution(line: &str) -> bool {
    let l = line.trim();
    (l.starts_with("On ") && l.ends_with("wrote:"))
        || (l.starts_with("Le ") && l.ends_with("a écrit :"))
        || l.contains("-----Original Message-----")
        || l.starts_with("> On ") && l.ends_with("wrote:")
}

/// Where the first line `is` true of starts.
fn line_start(text: &str, is: impl Fn(&str) -> bool) -> Option<usize> {
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        if is(line) {
            return Some(at);
        }
        at += line.len();
    }
    None
}

/// Where the quoted lines `text` ends with start, when there is more than
/// one of them.
fn trailing_quote(text: &str) -> Option<usize> {
    let is_quote = |line: &str| line.trim_start().starts_with('>');
    let mut end = text.len();
    let mut start = None;
    let mut quoted_lines = 0;
    for line in text.split_inclusive('\n').rev() {
        end -= line.len();
        if is_quote(line) {
            start = Some(end);
            quoted_lines += 1;
        } else if !line.trim().is_empty() {
            break;
        }
    }
    start.filter(|_| quoted_lines >= 2)
}

/// The reply history a message quotes, folded under the line it opens
/// with: who wrote what it quotes.
fn folded(quoted: &[Said]) -> Option<Block> {
    let first = quoted.first()?;
    let line = first.written().lines().next().unwrap_or("").trim();
    let line = line.trim_start_matches('>').trim();
    let summary = match first {
        Said::Typed(_) => line.to_string(),
        Said::Markdown(_) => of_markdown(line).text,
    };
    let summary = summary.split_whitespace().collect::<Vec<_>>().join(" ");
    let summary = match summary.len() {
        1..=120 => summary,
        _ => "Quoted text".to_string(),
    };
    let inside = quoted.iter().flat_map(Said::blocks).collect();
    Some(blocks::fold(vec![blocks::text(summary)], inside))
}

// .eml parsing (mail-parser) — body, inline parts, addresses.

/// A binary body part embedded in the `.eml` (cid-referenced inline
/// image, or an Apple-Mail-style "loose" inline part).
#[derive(Default, Clone)]
struct InlinePart {
    cid: Option<String>,
    content_type: Option<String>,
    bytes: Vec<u8>,
}

/// Everything the renderer needs from the RFC 5322 `.eml`, extracted in
/// one mail-parser pass.
#[derive(Default)]
struct ParsedEml {
    from_display: String,
    from_handle: Option<Handle>,
    recipients: Vec<Recipient>,
    text_body: Vec<BodyPart>,
    html_body: Vec<BodyPart>,
    inline_parts: Vec<InlinePart>,
    /// The lines of the Google Talk chat the email holds, where it is one
    /// (`google_talk`), or why they could not be read.
    talk: Option<Result<Vec<google_talk::Line>, String>>,
}

/// One text part of a body list, as its Content-Type says it is.
/// mail-parser's lists follow RFC 8621, where a `text/plain` part with
/// no HTML alternative is in the HTML list too: a list is not one kind.
enum BodyPart {
    Plain(String),
    Html(String),
}

/// The text parts of a body list. An inline image in the list is not
/// text: its bytes go to the blob CAS, not into the body string.
fn body_parts<'m>(parts: impl Iterator<Item = MessagePart<'m>>) -> Vec<BodyPart> {
    parts
        .filter_map(|part| {
            let text = part.text()?.into_owned();
            match part.kind() {
                PartKind::Html => Some(BodyPart::Html(text)),
                _ => Some(BodyPart::Plain(text)),
            }
        })
        .collect()
}

impl ParsedEml {
    fn from_eml_bytes(bytes: &[u8]) -> Self {
        let Some(msg) = MessageParser::default().parse(bytes) else {
            return Self::default();
        };
        let from_display = format_address(msg.from());
        let from_handle = msg
            .from()
            .and_then(|a| a.first())
            .and_then(|a| a.address())
            .and_then(Handle::email);
        let recipients = [
            (RecipientRole::To, msg.to()),
            (RecipientRole::Cc, msg.cc()),
            (RecipientRole::Bcc, msg.bcc()),
        ]
        .into_iter()
        .flat_map(|(role, addrs)| {
            addrs
                .into_iter()
                .flat_map(|a| a.mailboxes())
                .filter_map(move |a| {
                    let address = a.address().unwrap_or_default();
                    let name = a.name().unwrap_or_default();
                    let display = if name.is_empty() { address } else { name };
                    (!display.is_empty()).then(|| Recipient {
                        role,
                        display: display.to_string(),
                        handle: Handle::email(address),
                        drawn: true,
                    })
                })
        })
        .collect();
        let text_body = body_parts(msg.text_body());
        let html_body = body_parts(msg.html_body());
        // RFC 8621 lists an image shown in the body there and not again
        // among the attachments, so all three lists are read.
        let mut seen = HashSet::new();
        let mut inline_parts: Vec<InlinePart> = Vec::new();
        for part in msg
            .attachments()
            .chain(msg.text_body())
            .chain(msg.html_body())
        {
            if !matches!(part.kind(), PartKind::Binary | PartKind::InlineBinary)
                || !seen.insert(part.id())
            {
                continue;
            }
            let bytes = part.decoded().into_owned();
            let cid = part.content_id().map(str::to_string);
            let content_type = part.content_type().map(|ct| match ct.subtype() {
                Some(sub) => format!("{}/{}", ct.ctype(), sub),
                None => ct.ctype().to_string(),
            });
            inline_parts.push(InlinePart {
                cid,
                content_type,
                bytes,
            });
        }
        let talk = msg
            .parts()
            .filter(|part| {
                part.content_type()
                    .is_some_and(|ct| ct.ctype() == "text" && ct.subtype() == Some("xml"))
            })
            .filter_map(|part| part.text())
            .find(|xml| google_talk::is_chat(xml))
            .map(|xml| google_talk::lines(&xml));
        Self {
            from_display,
            from_handle,
            recipients,
            text_body,
            html_body,
            inline_parts,
            talk,
        }
    }
}

/// Who sent an email as a person reads it: each sender's name, else their
/// address. The address itself is the item's `author_handle`.
fn format_address(addr: Option<AddressList<'_>>) -> String {
    let Some(addr) = addr else {
        return "(unknown sender)".to_string();
    };
    let mut parts: Vec<String> = Vec::new();
    for a in addr.mailboxes() {
        let email = a.address().unwrap_or_default();
        let name = a.name().unwrap_or_default();
        // Gmail writes a Google Talk chat's sender as `"addr" <addr>`.
        if !name.is_empty() && !name.eq_ignore_ascii_case(email) {
            parts.push(name.to_string());
        } else if !email.is_empty() {
            parts.push(email.to_string());
        }
    }
    if parts.is_empty() {
        "(unknown sender)".to_string()
    } else {
        parts.join(", ")
    }
}

fn is_inline_attachment(a: &LoadedAttachment) -> bool {
    a.disposition.as_deref() == Some("inline") || a.cid.is_some()
}

/// Render one email's body to markdown. Prefers the HTML body list when
/// it holds a real `text/html` part; falls back to the plain-text list.
fn email_body(
    parsed: &ParsedEml,
    attachments: &[LoadedAttachment],
    linked: &HashMap<String, String>,
    inline_cid_to_href: &HashMap<String, String>,
    blob_step: &str,
    problems: &mut Vec<Problem>,
) -> Vec<Said> {
    let mut cid_to_blob = inline_cid_to_href.clone();
    for a in attachments {
        let (Some(cid), Some(href)) = (a.cid.as_deref(), linked.get(&a.blob_id)) else {
            continue;
        };
        cid_to_blob.insert(cid.to_string(), href.clone());
    }

    let has_html = parsed
        .html_body
        .iter()
        .any(|p| matches!(p, BodyPart::Html(_)));
    if has_html {
        let said = body_list(&parsed.html_body, &cid_to_blob, blob_step, problems);
        if !said.is_empty() {
            return said;
        }
    }
    body_list(&parsed.text_body, &cid_to_blob, blob_step, problems)
}

/// Each part by its own kind: HTML as markdown through htmd, after its
/// `cid:` srcs point at the parts' addresses and its remote images at
/// their keys, plain text as typed; either without its preheader padding.
/// An HTML part nested too deep to convert is reported and left out, so
/// the email falls back to its plain text, if it has any.
fn body_list(
    parts: &[BodyPart],
    cid_to_blob: &HashMap<String, String>,
    blob_step: &str,
    problems: &mut Vec<Problem>,
) -> Vec<Said> {
    use super::padding::without_padding;
    parts
        .iter()
        .map(|part| match part {
            BodyPart::Html(html) => {
                let html = remote_media::rewrite(
                    Text::Html,
                    &rewrite_cid_srcs(html, cid_to_blob),
                    |url| Some(ref_address(blob_step, REMOTE_MEDIA, url)),
                );
                match html_markdown(&html) {
                    Ok(md) => Said::Markdown(without_padding(&md)),
                    Err(too_deep) => {
                        problems.push(Problem::lossy_explained(
                            datalib_etl_chat_common::html::RULE,
                            Some("text/html".to_string()),
                            &too_deep.to_string(),
                        ));
                        Said::Markdown(String::new())
                    }
                }
            }
            BodyPart::Plain(text) => Said::Typed(without_padding(&text.replace("\r\n", "\n"))),
        })
        .filter(|part| !part.written().trim().is_empty())
        .collect()
}

/// An HTML body as markdown, its text reading as the sender wrote it.
/// Three of htmd's outputs need help: a link around blocks (see
/// [`link_on_one_line`]); a `<pre>` with no `<code>` comes out
/// as its decoded text, so a `&lt;div&gt;` in it became a tag, and text
/// holding `&amp;lt;` comes out as `&lt;`, which markdown reads as `<`.
pub fn html_markdown(html: &str) -> Result<String, datalib_etl_chat_common::html::TooDeep> {
    let builder = htmd::HtmlToMarkdown::builder()
        .skip_tags(vec!["script", "style", "head"])
        .add_handler(vec!["pre"], pre_as_code_block)
        .add_handler(vec!["a"], link_on_one_line);
    let md = datalib_etl_chat_common::html::markdown(builder, html)?;
    Ok(entity_ampersands_escaped(&md))
}

thread_local! {
    /// Whether the `<a>` being walked has written a link inside it.
    static LINK_INSIDE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A mail's button is often a table or paragraphs inside an `<a>`, some
/// inside a tracking `<a>` too. htmd writes such a link across several
/// lines, and markdown ends a link's text at a blank line, so the page
/// showed the brackets and both addresses. A link around another link
/// gives way to it; a link around blocks is written on one line.
fn link_on_one_line(
    handlers: &dyn htmd::element_handler::Handlers,
    element: &htmd::Element,
) -> Option<htmd::element_handler::HandlerResult> {
    let is_link = element.node.attr("href").is_some();
    let outer = LINK_INSIDE.replace(false);
    let children = handlers.walk_children(element.node, element.context);
    let wraps_a_link = LINK_INSIDE.get();
    LINK_INSIDE.set(outer || wraps_a_link || is_link);
    if wraps_a_link {
        return Some(children);
    }
    let mut link = handlers.fallback(element)?;
    let body = link.content.trim();
    if body.contains('\n') {
        let start = link.content.len() - link.content.trim_start().len();
        let on_one_line = newline_runs_as_spaces(body);
        link.content = format!(
            "{}{on_one_line}{}",
            &link.content[..start],
            &link.content[start + body.len()..]
        );
    }
    Some(link)
}

/// Each run of whitespace holding a line break as one space.
fn newline_runs_as_spaces(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut run = String::new();
    for c in text.chars() {
        if c.is_whitespace() {
            run.push(c);
            continue;
        }
        if run.contains('\n') {
            out.push(' ');
        } else {
            out.push_str(&run);
        }
        run.clear();
        out.push(c);
    }
    out.push_str(&run);
    out
}

/// A `<pre>` as a code block. One holding a `<code>` already comes out
/// fenced; one without is fenced here. htmd's one escape inside, a `\`
/// before a leading backtick or tilde, is taken off: a code block would
/// show it.
fn pre_as_code_block(
    handlers: &dyn htmd::element_handler::Handlers,
    element: &htmd::Element,
) -> Option<htmd::element_handler::HandlerResult> {
    let literal = htmd::element_handler::Context {
        literal: true,
        ..element.context
    };
    let inner = handlers.walk_children_content(element.node, literal);
    let inner = inner.trim_matches('\n');
    if inner.starts_with("```") || inner.starts_with("~~~") {
        return Some(format!("\n\n{inner}\n\n").into());
    }
    let text = inner
        .strip_prefix('\\')
        .filter(|t| t.starts_with(['`', '~']))
        .unwrap_or(inner);
    Some(format!("\n\n{}\n\n", md_code_block("", text)).into())
}

/// htmd writes no character reference of its own, so one in its output
/// outside code is text the sender wrote (`&amp;lt;` in the HTML). Its
/// `&` is escaped, or markdown would read the reference as the character.
fn entity_ampersands_escaped(md: &str) -> String {
    let mut out = String::with_capacity(md.len());
    let mut fence: Option<(char, usize)> = None;
    for line in md.split_inclusive('\n') {
        let trimmed = line.trim();
        let marker = ['`', '~']
            .into_iter()
            .map(|c| (c, trimmed.chars().take_while(|&x| x == c).count()))
            .find(|&(_, n)| n >= 3);
        match (fence, marker) {
            (Some((c, n)), Some((m, k))) if m == c && k >= n && trimmed.len() == k => {
                fence = None;
                out.push_str(line);
            }
            (Some(_), _) => out.push_str(line),
            (None, Some(open)) => {
                fence = Some(open);
                out.push_str(line);
            }
            (None, None) => {
                for (part, is_code) in code_span_parts(line) {
                    if is_code {
                        out.push_str(part);
                    } else {
                        push_entity_ampersands_escaped(&mut out, part);
                    }
                }
            }
        }
    }
    out
}

fn push_entity_ampersands_escaped(out: &mut String, text: &str) {
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let name_len = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '#'))
            .unwrap_or(after.len());
        let is_reference = name_len > 0 && after[name_len..].starts_with(';');
        out.push_str(if is_reference { "&amp;" } else { "&" });
        rest = after;
    }
    out.push_str(rest);
}

fn rewrite_cid_srcs(html: &str, cid_to_blob: &HashMap<String, String>) -> String {
    if cid_to_blob.is_empty() {
        return html.to_string();
    }
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len());
    let mut i = 0;
    while i < html.len() {
        let Some(rel) = lower[i..].find("cid:") else {
            out.push_str(&html[i..]);
            break;
        };
        let pos = i + rel;
        let prev_char = html[..pos].chars().last();
        if !matches!(prev_char, Some('"') | Some('\'')) {
            out.push_str(&html[i..pos + 4]);
            i = pos + 4;
            continue;
        }
        let quote = prev_char.unwrap();
        let after = &html[pos + 4..];
        let Some(end_rel) = after.find(quote) else {
            out.push_str(&html[i..]);
            break;
        };
        let cid = &after[..end_rel];
        out.push_str(&html[i..pos]);
        if let Some(path) = cid_to_blob.get(cid) {
            out.push_str(path);
        } else {
            out.push_str("cid:");
            out.push_str(cid);
        }
        i = pos + 4 + end_rel;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drawn(said: &[Said]) -> String {
        let blocks: Vec<Block> = said.iter().flat_map(Said::blocks).collect();
        blocks::draw(&blocks).trim_end().to_string()
    }

    fn markdown_of(html: &str) -> String {
        html_markdown(html).expect("nested within the limit")
    }

    fn fold(quoted: &[Said]) -> String {
        blocks::draw(&Vec::from_iter(folded(quoted)))
    }

    /// The page holds a remote image back until it is held only when its
    /// edge's name says it is a third party's.
    #[test]
    fn a_remote_image_is_keyed_under_a_third_partys_edge() {
        assert!(REMOTE_MEDIA.ends_with(datalib_blob_store::REMOTE_EDGE_SUFFIX));
    }

    /// A misspelled `only_render_labels` entry could render nothing, and
    /// only the log said why. The label a mailbox has is not reported, and
    /// a path resolves through its parent, as the download filter's does.
    #[test]
    fn a_label_no_mailbox_has_is_a_warning_naming_it() {
        let shared = Shared {
            accounts: Vec::new(),
            mailboxes: vec![
                serde_json::json!({"id": "M1", "name": "Bridge"}),
                serde_json::json!({"id": "M2", "name": "Logs", "parentId": "M1"}),
            ],
            mailbox_accounts: BTreeMap::new(),
        };
        let labels = ["Bridge/Logs".to_string(), "Holodek".to_string()];
        let rows = unmatched_label_rows(&shared, "mail", &labels);
        assert_eq!(rows.len(), 1, "{rows:?}");
        let row = &rows[0];
        assert_eq!(row.scope_key, "config:only_render_labels:Holodek");
        assert_eq!(row.reason, Reason::NotFound);
        assert_eq!(row.severity, Severity::Warning);
        assert_eq!(row.field.as_deref(), Some("only_render_labels"));
        assert!(row.sample.contains("\"Holodek\""), "{}", row.sample);
        assert_eq!(unmatched_label_rows(&shared, "mail", &[]), vec![]);
    }

    /// A `text/plain` email is what the sender typed: a `<b>` in it is
    /// those three characters, not bold, and a URL in it is still a link.
    #[test]
    fn a_plain_text_body_reads_as_typed() {
        let typed = "<script>x</script> & co\n\
                     # not a heading\n\
                     see https://e.invalid/log?a=1&b=2.\n\
                     \n\
                     On Tue, Apr 14, Data <data@enterprise.invalid> wrote:\n\
                     > The warp core is at <99.7%>.\n\
                     > Proceed?";
        assert_eq!(
            drawn(&[Said::Typed(typed.to_string())]),
            "&lt;script&gt;x&lt;/script&gt; &amp; co\n\
             \\# not a heading\n\
             see <https://e.invalid/log?a=1&b=2>.\n\
             \n\
             On Tue, Apr 14, Data &lt;data@enterprise.invalid&gt; wrote:\n\
             \n\
             > The warp core is at &lt;99.7%&gt;.\n\
             > Proceed?"
        );
        let (fresh, quoted) = split_quoted(vec![Said::Typed(typed.to_string())]);
        assert!(
            drawn(&fresh).ends_with("see <https://e.invalid/log?a=1&b=2>."),
            "the reply history still folds"
        );
        assert!(
            drawn(&quoted).contains("> The warp core is at &lt;99.7%&gt;."),
            "{}",
            drawn(&quoted)
        );
    }

    /// An image placed between two text parts is in RFC 8621's body
    /// lists and not among its attachments; it still has to reach the
    /// page.
    #[test]
    fn an_image_between_two_text_parts_is_an_inline_part() {
        let eml = b"From: Data <data@enterprise.ufp>\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n\
--b\r\nContent-Type: text/plain\r\n\r\nBefore.\r\n\
--b\r\nContent-Type: image/png\r\nContent-Disposition: inline\r\n\
Content-Transfer-Encoding: base64\r\n\r\niVBORw0KGgo=\r\n\
--b\r\nContent-Type: text/plain\r\n\r\nAfter.\r\n\
--b--\r\n";
        let parsed = ParsedEml::from_eml_bytes(eml);
        let images: Vec<_> = parsed
            .inline_parts
            .iter()
            .map(|p| (p.content_type.as_deref(), p.bytes.as_slice()))
            .collect();
        assert_eq!(
            images,
            [(Some("image/png"), b"\x89PNG\r\n\x1a\n".as_slice())]
        );
    }

    #[test]
    fn split_quoted_folds_attribution_and_keeps_fresh() {
        let body = "Sounds good, let's do it.\n\nOn Tue, Apr 14, Data wrote:\n> The warp core is at 99.7%.\n> Proceed?";
        let (fresh, quoted) = split_quoted(vec![Said::Typed(body.to_string())]);
        assert_eq!(drawn(&fresh), "Sounds good, let's do it.");
        assert_eq!(
            fold(&quoted),
            "<details>\n\n<summary>On Tue, Apr 14, Data wrote:</summary>\n\n\
             On Tue, Apr 14, Data wrote:\n\n\
             > The warp core is at 99.7%.\n> Proceed?\n\n</details>\n\n"
        );
    }

    /// The attribution line becomes the fold's `<summary>`, raw HTML: a
    /// tag in it hid everything after it on the page. It shows as the
    /// text it reads as, less the tag.
    #[test]
    fn a_tag_in_the_attribution_line_shows_as_typed() {
        let body = "ok\n\nOn Tue, \\*Q\\* <div style=\"display:none\"> wrote:\n> a\n> b";
        let (_, quoted) = split_quoted(vec![Said::Markdown(body.to_string())]);
        assert!(
            fold(&quoted).starts_with("<details>\n\n<summary>On Tue, *Q* wrote:</summary>"),
            "{}",
            fold(&quoted)
        );
        let typed = "ok\n\nOn Tue, Data <data@e.invalid> wrote:\n> a\n> b";
        let (_, quoted) = split_quoted(vec![Said::Typed(typed.to_string())]);
        assert!(fold(&quoted).starts_with(
            "<details>\n\n<summary>On Tue, Data &lt;data@e.invalid&gt; wrote:</summary>"
        ));
    }

    /// htmd wrote a `<pre>` without a `<code>` as its decoded text, so an
    /// escaped tag in it became a tag, and `&amp;lt;` as `&lt;`, which the
    /// page shows as `<`.
    #[test]
    fn an_html_body_reads_as_the_sender_wrote_it() {
        assert_eq!(
            markdown_of(
                "<p>Hi</p><a href=\"https://risa.tourism/t?u=1\"><table><tr><td><a href=\"https://risa.tourism/follow\"><p>Risa</p><p>Follow</p></a></td></tr></table></a><p>Bye</p>"
            ),
            "Hi\n\n[Risa Follow](https://risa.tourism/follow)\n\nBye",
            "a button: a tracking link around a link around paragraphs"
        );
        assert_eq!(
            markdown_of(
                "<p>See <a href=\"https://e.invalid/a\" title=\"A\">the  <b>log</b></a>.</p>"
            ),
            "See [the **log**](https://e.invalid/a \"A\").",
            "a link on one line is htmd's"
        );
        assert_eq!(
            markdown_of("<a name=\"top\"><p>Top</p></a>"),
            "Top",
            "an anchor with no href is its text"
        );
        assert_eq!(
            markdown_of(
                "<p>The console printed:</p><pre>&lt;div style=&quot;display:none&quot;&gt;phaser&lt;/div&gt;</pre>"
            ),
            "The console printed:\n\n```\n<div style=\"display:none\">phaser</div>\n```"
        );
        assert_eq!(
            markdown_of("<pre><code class=\"language-rust\">a &lt; b</code></pre>"),
            "```rust\na < b\n```"
        );
        assert_eq!(
            markdown_of("<p>Type &amp;lt; or &amp;#60; for it. Tea &amp; biscuits.</p>"),
            "Type &amp;lt; or &amp;#60; for it. Tea & biscuits."
        );
        assert_eq!(
            markdown_of("<p><code>&amp;lt;</code></p>"),
            "`&lt;`",
            "code keeps its text"
        );
    }

    /// One email whose HTML nested a few thousand `<div>`s overflowed the
    /// stack inside htmd, which aborted every render of its source.
    #[test]
    fn an_html_body_nested_too_deep_falls_back_to_its_plain_text_and_says_so() {
        let html = format!("{}Hailing{}", "<div>".repeat(5_000), "</div>".repeat(5_000));
        let eml = format!(
            "From: q@continuum.invalid\r\n\
             To: picard@enterprise.invalid\r\n\
             Subject: Hello\r\n\
             MIME-Version: 1.0\r\n\
             Content-Type: multipart/alternative; boundary=\"b\"\r\n\r\n\
             --b\r\nContent-Type: text/plain\r\n\r\nHailing frequencies open.\r\n\
             --b\r\nContent-Type: text/html\r\n\r\n{html}\r\n\
             --b--\r\n"
        );
        let parsed = ParsedEml::from_eml_bytes(eml.as_bytes());
        let mut problems = Vec::new();
        let said = email_body(
            &parsed,
            &[],
            &HashMap::new(),
            &HashMap::new(),
            "mail_blobs",
            &mut problems,
        );
        assert_eq!(drawn(&said), "Hailing frequencies open.");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert_eq!(problems[0].reason, Reason::DeliberateLoss);
        assert_eq!(
            problems[0].rule.as_deref(),
            Some(datalib_etl_chat_common::html::RULE)
        );
        assert_eq!(problems[0].field.as_deref(), Some("text/html"));
    }

    #[test]
    fn split_quoted_no_marker_leaves_body_whole() {
        let body = "Just a plain message with no quoting.";
        let (fresh, quoted) = split_quoted(vec![Said::Typed(body.to_string())]);
        assert_eq!(fresh.iter().map(Said::written).collect::<String>(), body);
        assert!(quoted.is_empty());
    }

    #[test]
    fn split_quoted_all_quoted_is_not_hidden() {
        let body = "On Mon, X wrote:\n> everything is quoted";
        let (fresh, quoted) = split_quoted(vec![Said::Typed(body.to_string())]);
        assert_eq!(fresh.iter().map(Said::written).collect::<String>(), body);
        assert!(quoted.is_empty());
    }

    #[test]
    fn gmail_outlink_uses_rfc822msgid_search() {
        let url = gmail_outlink("<abc.123@mail.example.com>").unwrap();
        assert_eq!(
            url,
            "https://mail.google.com/mail/u/0/#search/rfc822msgid:abc.123%40mail.example.com"
        );
        assert!(gmail_outlink("   ").is_none());
    }

    #[test]
    fn fastmail_outlink_is_mailbox_thread_email() {
        assert_eq!(
            fastmail_outlink("Inbox", "Em1", "Th1"),
            "https://app.fastmail.com/mail/Inbox/Th1.Em1"
        );
        // mailbox names are path-encoded
        assert_eq!(
            fastmail_outlink("Sent Items", "E", "T"),
            "https://app.fastmail.com/mail/Sent%20Items/T.E"
        );
    }

    #[test]
    fn primary_mailbox_prefers_inbox() {
        assert_eq!(
            primary_mailbox(&["Archive".into(), "Inbox".into()]),
            "Inbox"
        );
        assert_eq!(primary_mailbox(&["Work".into()]), "Work");
        assert_eq!(primary_mailbox(&[]), "Inbox");
    }
}

#[cfg(test)]
mod render_params_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn starred_and_important_lead_in_a_fixed_order() {
        let kws = vec!["$answered".into(), "$important".into(), "$flagged".into()];
        assert_eq!(flag_labels(Some(&kws)), vec!["Starred", "Important"]);
        assert!(flag_labels(Some(&vec!["$answered".into()])).is_empty());
        assert!(flag_labels(None).is_empty());
    }

    /// Gmail's All Mail says nothing about one email; Fastmail's Archive
    /// carries the same role and is a folder a person filed it in.
    #[test]
    fn all_mail_has_no_chip_and_archive_keeps_its_own() {
        assert_eq!(
            chip_name(&json!({"name": "All Mail", "role": "archive"})),
            ""
        );
        assert_eq!(
            chip_name(&json!({"name": "Archive", "role": "archive"})),
            "Archive"
        );
        assert_eq!(
            chip_name(&json!({"name": "Work/Projects"})),
            "Work/Projects"
        );
    }

    #[test]
    fn label_order_is_not_a_change() {
        // A reordered config list must not read as a config change and
        // re-render the whole tree.
        let a = render_params(None, &["b".into(), "a".into()]);
        let b = render_params(None, &["a".into(), "b".into()]);
        assert_eq!(a, b);
    }

    #[test]
    fn outlink_spellings_are_stable() {
        // These literals live in on-disk cursors; changing one would
        // invalidate every rendered tree in the field.
        assert_eq!(
            render_params(Some(OutlinkFormat::Gmail), &[])["outlink_format"],
            json!("gmail")
        );
        assert_eq!(
            render_params(Some(OutlinkFormat::Fastmail), &[])["outlink_format"],
            json!("fastmail")
        );
        assert_eq!(render_params(None, &[])["outlink_format"], json!(null));
    }

    #[test]
    fn distinct_configs_are_distinct_params() {
        assert_ne!(render_params(None, &[]), render_params(None, &["a".into()]));
        assert_ne!(
            render_params(None, &[]),
            render_params(Some(OutlinkFormat::Gmail), &[])
        );
    }
}

#[cfg(test)]
mod account_label_tests {
    use super::{account_handles, account_label_from_payload};
    use serde_json::json;

    /// The mailbox's address is the account's own handle, and a label
    /// that is only a name or an id names no handle at all.
    #[test]
    fn the_account_is_its_address_and_nothing_else() {
        let handles: Vec<String> = account_handles(Some(&"Picard@Enterprise.org".to_string()))
            .iter()
            .map(|h| h.as_str().to_string())
            .collect();
        assert_eq!(handles, ["email:picard@enterprise.org"]);
        assert!(account_handles(Some(&"Takeout".to_string())).is_empty());
        assert!(account_handles(None).is_empty());
    }

    /// The three shapes the `accounts` table holds. The JMAP one is the
    /// trap: it has no `id` (the id is the session map's key) and its
    /// address is in `name`, so keying on `payload.id` left every
    /// Fastmail row showing `u432643a7` — which the fixture, being mbox
    /// and Gmail, could not have caught.
    #[test]
    fn jmap_gmail_and_mbox_all_resolve_to_an_address() {
        let jmap =
            json!({"name": "me@fastmail.test", "isPersonal": true, "accountCapabilities": {}});
        assert_eq!(
            account_label_from_payload("u432643a7", &jmap).as_deref(),
            Some("me@fastmail.test")
        );
        let gmail =
            json!({"id": "me@gmail.test", "email": "me@gmail.test", "name": "me@gmail.test"});
        assert_eq!(
            account_label_from_payload("me@gmail.test", &gmail).as_deref(),
            Some("me@gmail.test")
        );
        let mbox = json!({"id": "takeout", "name": "Takeout", "emailAddress": "me@x.test"});
        assert_eq!(
            account_label_from_payload("takeout", &mbox).as_deref(),
            Some("me@x.test")
        );
        assert_eq!(
            account_label_from_payload("acct-1", &json!({})).as_deref(),
            Some("acct-1")
        );
    }
}

#[cfg(test)]
mod tree_tests {
    use super::*;
    use datalib_schema::edges::EdgeKind;
    use serde_json::json;

    const ACCT: &str = "picard@enterprise.example";

    fn email(id: &str, message_id: &str, in_reply_to: Option<&str>) -> LoadedEmail {
        LoadedEmail {
            id: id.into(),
            account_id: ACCT.into(),
            thread_id: "T1".into(),
            blob_id: format!("B{id}"),
            message_id: Some(message_id.into()),
            in_reply_to: in_reply_to.map(str::to_string),
            references: None,
            received_at: Some("2364-03-01T09:00:00+00:00".into()),
            sent_at: None,
            size_bytes: None,
            subject: Some("Away team".into()),
            from_json: None,
            to_json: None,
            cc_json: None,
            has_attachment: false,
        }
    }

    /// The store's mailboxes, all in the one account.
    fn shared(mailboxes: Vec<serde_json::Value>) -> Shared {
        let mailbox_accounts = mailboxes
            .iter()
            .filter_map(|m| Some((m.get("id")?.as_str()?.to_string(), ACCT.to_string())))
            .collect();
        Shared {
            accounts: vec![(ACCT.into(), json!({"name": ACCT}))],
            mailboxes,
            mailbox_accounts,
        }
    }

    /// The thread's one document, rendered from `emails` filed as
    /// `filed` (email id, mailbox ids) against `mailboxes`.
    fn render(
        mailboxes: Vec<serde_json::Value>,
        emails: Vec<LoadedEmail>,
        filed: &[(&str, &[&str])],
    ) -> RenderedDocument {
        render_with_emls(mailboxes, emails, filed, &[])
    }

    /// [`render`], each email in `emls` (email id, its `.eml`) held.
    fn render_with_emls(
        mailboxes: Vec<serde_json::Value>,
        emails: Vec<LoadedEmail>,
        filed: &[(&str, &[&str])],
        emls: &[(&str, &str)],
    ) -> RenderedDocument {
        let mut render_unit = EmailThreadRenderUnit {
            account_id: ACCT.into(),
            thread_id: "T1".into(),
            emails,
            ..Default::default()
        };
        for (email, eml) in emls {
            render_unit.blobs.add_stored_with_bytes(
                format!("B{email}"),
                "mail/ingest",
                eml.replace('\n', "\r\n").into_bytes(),
                Some("message/rfc822".into()),
            );
        }
        for (email, in_mailboxes) in filed {
            render_unit.joins.mailboxes.insert(
                email.to_string(),
                in_mailboxes.iter().map(|m| m.to_string()).collect(),
            );
        }
        let shared = shared(mailboxes);
        let mut docs = Vec::new();
        render_all(
            &shared,
            &[render_unit],
            "mail",
            "mail/ingest",
            None,
            &Progress::noop(),
            &mut |d| {
                docs.push(d);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(docs.len(), 1);
        docs.pop().unwrap()
    }

    fn mailbox(id: &str) -> String {
        ids::mailbox("mail", ACCT, id).uuid
    }

    /// Each node's (uuid, parent, name), for the nodes of `kind`.
    fn of_kind<'a>(
        nodes: &'a [DataNodeRow],
        kind: &str,
    ) -> Vec<(&'a str, Option<&'a str>, Option<&'a str>)> {
        nodes
            .iter()
            .filter(|n| n.kind == kind)
            .map(|n| (n.uuid.as_str(), n.parent_uuid.as_deref(), n.name.as_deref()))
            .collect()
    }

    /// Every account and label is listed once, an empty one too, and a
    /// Gmail label nests by the `/` in its name: `Work/Clients` has no
    /// label of its own, so it is a node keyed by its path; `Work` is
    /// Google's label. A thread sits in its
    /// account, the place, and is filed under every label any of its
    /// emails carries.
    #[test]
    fn a_thread_is_in_its_account_and_filed_under_its_emails_nested_labels() {
        let gmail = |label: &str| labels::gmail_mailbox_id(ACCT, label);
        let mailboxes = vec![
            json!({"id": gmail("INBOX"), "name": "Inbox", "role": "inbox"}),
            json!({"id": gmail("Label_1"), "name": "Work"}),
            json!({"id": gmail("Label_3"), "name": "Work/Clients/Acme"}),
            json!({"id": gmail("Label_9"), "name": "Shore leave"}),
        ];
        let listed = containers("mail", &shared(mailboxes.clone()));
        let doc = render(
            mailboxes,
            vec![email("E1", "one@x", None), email("E2", "two@x", None)],
            &[
                ("E1", &[gmail("INBOX").as_str()]),
                ("E2", &[gmail("Label_3").as_str(), gmail("INBOX").as_str()]),
            ],
        );
        let account = ids::account("mail", ACCT).uuid;
        let thread = ids::thread("mail", ACCT, "T1").uuid;
        assert_eq!(
            of_kind(&listed, "Email Account"),
            [(account.as_str(), None, Some(ACCT))]
        );
        let chat = doc.own_node().unwrap();
        assert_eq!(chat.uuid, thread);
        assert_eq!(chat.parent_uuid.as_deref(), Some(account.as_str()));
        assert!(!chat.is_place, "{chat:?}");
        let implied = ids::label_path("mail", ACCT, "Work/Clients").uuid;
        let (inbox, work, acme, shore) = (
            mailbox(&gmail("INBOX")),
            mailbox(&gmail("Label_1")),
            mailbox(&gmail("Label_3")),
            mailbox(&gmail("Label_9")),
        );
        let mut labels = of_kind(&listed, "Email Label");
        labels.sort();
        let mut want = vec![
            (inbox.as_str(), Some(account.as_str()), Some("Inbox")),
            (work.as_str(), Some(account.as_str()), Some("Work")),
            (implied.as_str(), Some(work.as_str()), Some("Clients")),
            (acme.as_str(), Some(implied.as_str()), Some("Acme")),
            (shore.as_str(), Some(account.as_str()), Some("Shore leave")),
        ];
        want.sort();
        assert_eq!(labels, want);
        assert!(listed.iter().all(|n| n.is_place));
        let mut filed: Vec<(&str, &str)> = doc
            .filings
            .iter()
            .map(|f| (f.node_uuid.as_str(), f.under_uuid.as_str()))
            .collect();
        filed.sort();
        let mut want = vec![
            (thread.as_str(), inbox.as_str()),
            (thread.as_str(), acme.as_str()),
        ];
        want.sort();
        assert_eq!(filed, want);
        for row in doc.rows.iter().filter(|r| r.uuid != thread) {
            assert_eq!(row.parent_uuid.as_deref(), Some(thread.as_str()));
            assert_eq!(row.document_uuid.as_deref(), Some(thread.as_str()));
            assert_eq!(row.place_uuid.as_deref(), Some(account.as_str()));
        }
    }

    /// A JMAP mailbox nests by `parentId`, keyed on the server's ids; a
    /// `/` in its name is just a character.
    #[test]
    fn a_jmap_mailbox_nests_by_its_parent_id() {
        let listed = containers(
            "mail",
            &shared(vec![
                json!({"id": "M0", "name": "Work"}),
                json!({"id": "M1", "name": "Clients", "parentId": "M0"}),
                json!({"id": "M2", "name": "Q1/Q2"}),
            ]),
        );
        let account = ids::account("mail", ACCT).uuid;
        let (work, clients, quarters) = (mailbox("M0"), mailbox("M1"), mailbox("M2"));
        let mut labels = of_kind(&listed, "Email Label");
        labels.sort();
        let mut want = vec![
            (work.as_str(), Some(account.as_str()), Some("Work")),
            (clients.as_str(), Some(work.as_str()), Some("Clients")),
            (quarters.as_str(), Some(account.as_str()), Some("Q1/Q2")),
        ];
        want.sort();
        assert_eq!(labels, want);
        let clients_node = listed.iter().find(|n| n.uuid == clients).unwrap();
        assert_eq!(
            (
                clients_node.upstream_entity_kind.as_deref(),
                clients_node.upstream_id.as_deref()
            ),
            (Some("mailbox"), Some("M1"))
        );
    }

    /// An email's `In-Reply-To` names the `Message-ID` of the email it
    /// answers; in the same thread that is a reply edge between the two,
    /// whether or not either header keeps its angle brackets. One that
    /// answers an email not in the thread draws none.
    #[test]
    fn in_reply_to_is_a_reply_edge_to_the_email_it_names() {
        let doc = render(
            Vec::new(),
            vec![
                email("E1", "one@x", None),
                email("E2", "<two@x>", Some("<one@x>")),
                email("E3", "three@x", Some("elsewhere@x")),
            ],
            &[],
        );
        let at =
            |id: &str| ids::email("mail", ACCT, id, iso_to_ms("2364-03-01T09:00:00+00:00")).uuid;
        let edges: Vec<_> = doc
            .edges
            .iter()
            .map(|e| {
                (
                    EdgeKind::parse(e.kind),
                    e.src_anchor_uuid.clone(),
                    e.dst_anchor_uuid.clone(),
                )
            })
            .collect();
        assert_eq!(
            edges,
            [(Some(EdgeKind::ReplyTo), Some(at("E2")), Some(at("E1")))]
        );
    }

    #[test]
    fn a_message_id_key_drops_its_brackets_and_anything_after_the_first() {
        assert_eq!(message_id_key(" <a@x> <b@x>"), Some("a@x"));
        assert_eq!(message_id_key("a@x"), Some("a@x"));
        assert_eq!(message_id_key("<>"), None);
        assert_eq!(message_id_key(""), None);
    }

    /// A Google Talk chat Gmail kept as an email: Gmail's `From` is the
    /// other person and its `To` the account, the email has no subject,
    /// and its `text/xml` part holds the chat beside an HTML copy.
    const TALK_EML: &str = "X-Gmail-Labels: Chat
Message-ID: <1701.0042.chat@gmail.example>
From: \"riker@enterprise.example\" <riker@enterprise.example>
To: picard@enterprise.example
MIME-Version: 1.0
Content-Type: multipart/alternative; boundary=\"part\"

--part
Content-Type: text/xml; charset=utf-8

<con:conversation xmlns:con=\"google:archive:conversation\"><cli:message to=\"riker@enterprise.example\" from=\"picard@enterprise.example\" xmlns:cli=\"jabber:client\"><cli:body>Number One, to my ready room.</cli:body><time ms=\"1711344327900\" xmlns=\"google:timestamp\"/></cli:message><cli:message to=\"picard@enterprise.example/gmail.1701\" from=\"riker@enterprise.example\" xmlns:cli=\"jabber:client\"><cli:body>On my way.</cli:body><time ms=\"1711344337824\" xmlns=\"google:timestamp\"/></cli:message></con:conversation>
--part
Content-Type: text/html; charset=utf-8

<SPAN><b>riker</b>: On my way.</SPAN><BR><SPAN><b>me</b>: Number One, to my ready room.</SPAN>
--part--
";

    /// A row as the Google Talk test reads it: kind, author, time, upstream id.
    type RowSeen<'a> = (&'a str, Option<&'a str>, Option<&'a str>, Option<&'a str>);

    /// Each line of a Google Talk chat is a message of the email's
    /// thread, said by its sender to its recipient at Google's stamp; the
    /// email's own row keeps its ids and a note, not the HTML copy; the
    /// thread, which has no subject, is named after the other person.
    #[test]
    fn a_google_talk_chat_is_drawn_as_its_lines() {
        let mut chat = email("G1", "<1701.0042.chat@gmail.example>", None);
        chat.subject = None;
        let doc = render_with_emls(Vec::new(), vec![chat], &[], &[("G1", TALK_EML)]);
        let rows: Vec<RowSeen> = doc
            .rows
            .iter()
            .map(|r| {
                (
                    r.kind.as_str(),
                    r.author_handle.as_deref(),
                    r.created_at.as_deref(),
                    r.upstream_id.as_deref(),
                )
            })
            .collect();
        let line = |i: usize| ids::talk_message("mail", ACCT, "G1", i, None).natural_key;
        let (first, second) = (line(0), line(1));
        assert_eq!(
            rows[1..],
            [
                (
                    "Email",
                    Some("email:riker@enterprise.example"),
                    Some("2364-03-01T09:00:00+00:00"),
                    Some("G1"),
                ),
                (
                    "Google Talk Message",
                    Some("email:picard@enterprise.example"),
                    Some("2024-03-25T05:25:27Z"),
                    Some(first.as_str()),
                ),
                (
                    "Google Talk Message",
                    Some("email:riker@enterprise.example"),
                    Some("2024-03-25T05:25:37Z"),
                    Some(second.as_str()),
                ),
            ]
        );
        assert_eq!(
            doc.rows[0].name.as_deref(),
            Some("riker@enterprise.example")
        );
        let body: String = doc.sections.iter().map(|s| s.md()).collect();
        assert!(body.contains("Number One, to my ready room."), "{body}");
        assert!(body.contains("A Google Talk chat of 2 messages."), "{body}");
        assert!(!body.contains("<b>riker</b>"), "{body}");
    }

    /// A sender is shown by name, and a sender whose name is their
    /// address, as Gmail writes a chat's `From`, by the address once.
    #[test]
    fn a_sender_is_shown_by_name_else_once_by_address() {
        let shown = |header: &str| {
            let raw = format!("From: {header}\r\n\r\nbody");
            let msg = MessageParser::default().parse(raw.as_bytes()).unwrap();
            format_address(msg.from())
        };
        assert_eq!(
            shown("\"riker@enterprise.example\" <riker@enterprise.example>"),
            "riker@enterprise.example"
        );
        assert_eq!(
            shown("William Riker <riker@enterprise.example>"),
            "William Riker"
        );
    }
}
