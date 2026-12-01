//! A Granola meeting as the shared chat model: one document per meeting,
//! read as a chat. Who was invited, Granola's summary and the notes come
//! first, then the transcript a turn at a time. TRANSLATE.md says what
//! becomes what.

use anyhow::{Context, Result};
use datalib_etl::blob_cas::BlobBundle;
use datalib_etl::progress::Progress;
use datalib_etl_chat_common::people::stand_in_account;
use datalib_etl_chat_common::render::{ChatRenderer, RenderProfile};
use datalib_etl_chat_common::types::{
    AuthorKind, ItemKind, NormalizedChat, NormalizedChatItem, NormalizedDoc, Recipient,
    RecipientRole, UpstreamRef,
};
use datalib_etl_chat_common::{render_paged, Layout, Page, PageEnd, PagedChats, TextFormat};
use datalib_etl_granola::ingest::schema_raw::{ACCOUNT, ACCOUNT_ROW, MEETINGS, TRANSCRIPTS};
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::html::escape_md_block;
use datalib_etl_render::inputs::Inputs;
use datalib_etl_render::message::stamp_text_html;
use datalib_etl_render::pages::{PageSize, RenderUnitPages};
use datalib_etl_render::processor::Unparsed;
use datalib_handle::Handle;
use datalib_id::Identity;
use datalib_schema::kinds::Kind;
use datalib_schema::problems::{Problem, Reason};
use datalib_schema::providers::Provider;
use datalib_time::{record_stamp_ms, written_offset_secs, RecordStampPrecision};
use serde_json::Value;

use crate::ids;
use crate::kinds;
use crate::meeting::{lines, people, said_at, Line, Meeting, Person};
use crate::store::{Held, Store};

/// v2: a meeting is a chat-common chat; who was invited, the summary
/// and the notes are its first items.
/// v3: those first items have no `author`: their headings name no one.
pub const RENDER_VERSION: u32 = 3;

pub const SOURCE_LABEL: &str = "Granola";

/// The label Granola gives the account's own microphone in a transcript.
const MICROPHONE: &str = "Microphone";

pub fn meeting_url(id: &str) -> String {
    format!("https://notes.granola.ai/d/{id}")
}

pub fn profile() -> RenderProfile {
    RenderProfile {
        stamp_precision: RecordStampPrecision::Seconds,
        provider: Provider::Granola,
        source_label: SOURCE_LABEL.to_string(),
        chat_kind: kinds::GRANOLA_MEETING,
        message_kind: kinds::GRANOLA_TRANSCRIPT_LINE,
        reaction_kind: kinds::GRANOLA_REACTION,
        chat_entity_kind: ids::KIND_MEETING,
        render_version: RENDER_VERSION,
        text_format: TextFormat::Markdown,
        layout: Layout::Chat,
        remote_media: None,
    }
}

/// Renders every meeting `store` hands out, a page at a time; `on_page`
/// is called with how each page ended before the next is read.
pub fn render_store(
    store: &Store,
    source_id: &str,
    size: PageSize,
    progress: &Progress,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
    on_page: &mut dyn FnMut(PageEnd) -> Result<()>,
) -> Result<()> {
    let profile = profile();
    let mut renderer = ChatRenderer::new(
        &profile,
        source_id,
        &store.blob_step,
        store.meetings,
        progress,
        on_doc_complete,
    );
    let pages = store.pages(size.render_units);
    let chats = Chats { store, source_id };
    render_paged(&chats, pages, size.bytes, &mut renderer, on_page).context("granola render")
}

struct Chats<'a> {
    store: &'a Store,
    source_id: &'a str,
}

/// A meeting's chat. It has no attachments, so no bytes to load.
#[derive(Clone)]
struct Built {
    chat: NormalizedChat,
    blobs: BlobBundle,
}

impl PagedChats for Chats<'_> {
    type Conversation = Built;

    fn next_page(&self, pages: &mut RenderUnitPages) -> Result<Option<Page<Built>>> {
        let Some(page) = self.store.next_page(pages)? else {
            return Ok(None);
        };
        let mut unparsed = page.unparsed;
        let conversations = page
            .conversations
            .iter()
            .filter_map(|held| {
                build_chat(
                    self.source_id,
                    self.store.account.as_deref(),
                    held,
                    &mut unparsed,
                )
            })
            .map(|chat| Built {
                chat,
                blobs: BlobBundle::default(),
            })
            .collect();
        Ok(Some(Page {
            conversations,
            looked_at: page
                .looked_at
                .iter()
                .map(|id| ids::meeting(self.source_id, id).uuid)
                .collect(),
            unparsed,
        }))
    }

    fn attachment_bytes(&self, _: &Built) -> u64 {
        0
    }

    fn load_blobs(&self, batch: &[&Built]) -> Result<Vec<Built>> {
        Ok(batch.iter().map(|b| (*b).clone()).collect())
    }

    fn chat(&self, b: &Built) -> NormalizedChat {
        b.chat.clone()
    }

    fn blobs<'c>(&self, b: &'c Built) -> &'c BlobBundle {
        &b.blobs
    }
}

/// One meeting as a chat, or `None`, with the row in `unparsed`, when
/// its stored element or transcript would not read.
pub fn build_chat(
    source_id: &str,
    account: Option<&str>,
    held: &Held,
    unparsed: &mut Vec<Unparsed>,
) -> Option<NormalizedChat> {
    let Ok(m) = Meeting::from_payload(&held.meeting) else {
        unparsed.push(Unparsed::new(
            MEETINGS.table,
            &held.id,
            &held.meeting.to_string(),
        ));
        return None;
    };
    let turns = match held.transcript.as_ref().map(lines) {
        None => Vec::new(),
        Some(Ok(turns)) => turns,
        Some(Err(_)) => {
            let raw = held.transcript.as_ref().map(Value::to_string);
            unparsed.push(Unparsed::new(
                TRANSCRIPTS.table,
                &held.id,
                raw.as_deref().unwrap_or(""),
            ));
            return None;
        }
    };
    let inputs = Inputs::default();
    inputs.read(MEETINGS.table, &held.id);
    inputs.read(TRANSCRIPTS.table, &held.id);
    inputs.read(ACCOUNT.table, ACCOUNT_ROW);
    Some(chat_of(source_id, account, &m, &turns, &inputs))
}

/// `meeting`'s chat: its invitation, summary and notes where it has them,
/// then each turn of `turns`.
pub fn chat_of(
    source_id: &str,
    account: Option<&str>,
    m: &Meeting,
    turns: &[Line],
    inputs: &Inputs,
) -> NormalizedChat {
    let id = ids::meeting(source_id, &m.id);
    let title = m.title();
    let url = m.url.clone().unwrap_or_else(|| meeting_url(&m.id));
    let mut items: Vec<NormalizedChatItem> = Vec::new();
    let account = account.and_then(Handle::email);
    items.extend(invitation(source_id, m, account.as_ref()));
    if let Some(summary) = &m.summary {
        items.push(heading_item(
            source_id,
            m,
            ids::KIND_SUMMARY,
            kinds::GRANOLA_SUMMARY,
            "Summary",
            summary,
        ));
    }
    if let Some(notes) = &m.private_notes {
        items.push(heading_item(
            source_id,
            m,
            ids::KIND_NOTES,
            kinds::GRANOLA_NOTES,
            "Notes",
            notes,
        ));
    }
    items.extend(
        turns
            .iter()
            .enumerate()
            .map(|(i, line)| turn(source_id, m, i, line)),
    );
    NormalizedChat {
        id: m.id.clone(),
        chat_uuid: id.uuid.clone(),
        containers: Vec::new(),
        filed_under: Vec::new(),
        display: title,
        title: None,
        account: account.as_ref().map(|h| h.value().to_string()),
        author: organizer(m).and_then(|p| p.name.or(p.email)),
        project: None,
        external_id: Some(id.natural_key.clone()),
        upstream_account: None,
        source_url: Some(url),
        org_uuid: None,
        org_name: None,
        render_units: vec![NormalizedDoc {
            document_uuid: id.uuid,
            source_ref: None,
            items,
            orphan_reactions: Vec::new(),
        }],
        named_after: Vec::new(),
        contacts: stand_in_account(source_id, account.as_ref().map(Handle::value))
            .into_iter()
            .collect(),
        inputs: inputs.declared(),
    }
}

/// The meeting's organizer, named as the attendee list names them when
/// Granola gives only their address.
fn organizer(m: &Meeting) -> Option<Person> {
    let mut p = people(m.organizer.as_deref()?).into_iter().next()?;
    if p.name.is_none() {
        p.name = m
            .participants
            .iter()
            .find(|a| a.email.is_some() && a.email == p.email)
            .and_then(|a| a.name.clone());
    }
    Some(p)
}

/// When an item was said or written, as chat-common takes it, and what
/// would not read.
struct Stamp {
    ms: Option<i64>,
    offset: Option<i32>,
    problems: Vec<Problem>,
}

fn stamp(at: Option<&str>, field: &str) -> Stamp {
    let mut problems = Vec::new();
    let ms = datalib_etl_chat_common::own_stamp_ms(at, field, record_stamp_ms, &mut problems);
    Stamp {
        ms,
        offset: at.filter(|_| ms.is_some()).and_then(written_offset_secs),
        problems,
    }
}

fn item(
    id: Identity,
    author_display: String,
    author_kind: AuthorKind,
    author_handle: Option<Handle>,
    text: String,
    at: Stamp,
    kind_label: Kind,
) -> NormalizedChatItem {
    NormalizedChatItem {
        message_uuid: id.uuid,
        reply_to: None,
        recipients: Vec::new(),
        mentions: Vec::new(),
        author_handle,
        author_display,
        author_kind,
        date_ms: at.ms,
        date_offset_secs: at.offset,
        text: Some(text),
        kind: ItemKind::Text,
        attachments: Vec::new(),
        reactions: Vec::new(),
        labels: Vec::new(),
        system_note: None,
        source_url: None,
        kind_label: Some(kind_label),
        source_ref: Some(UpstreamRef::new(id.entity_kind, id.natural_key)),
        is_aside: false,
        branch: Vec::new(),
        unread: false,
        replies: None,
        problems: at.problems,
    }
}

/// Who organized the meeting and whom it invited, from its calendar
/// event, with when it ran and how long was recorded. `None` for a note
/// with none of these. The account, as organizer or invitee, is "Me":
/// Granola gives it no name of its own, and the names an invitation gives
/// it differ from meeting to meeting.
fn invitation(
    source_id: &str,
    m: &Meeting,
    account: Option<&Handle>,
) -> Option<NormalizedChatItem> {
    let organizer = organizer(m);
    let mut when = Vec::new();
    if let Some(end) = &m.ends_at {
        when.push(format!("Until {}", stamp_text_html(end)));
    }
    if let Some(min) = &m.recording_minutes {
        when.push(format!("{} min recorded", escape_md_block(min)));
    }
    if organizer.is_none() && m.participants.is_empty() && when.is_empty() {
        return None;
    }
    let id = ids::part(source_id, ids::KIND_INVITATION, &m.id);
    let (display, kind, handle) = match organizer {
        Some(p) if is_account(&p, account) => ("Me".to_string(), AuthorKind::Account, None),
        Some(p) => {
            let handle = p.email.as_deref().and_then(Handle::email);
            let display = p.name.or(p.email).unwrap_or_default();
            (display, AuthorKind::Named, handle)
        }
        None => ("Meeting".to_string(), AuthorKind::NoAuthor, None),
    };
    let mut out = item(
        id,
        display,
        kind,
        handle,
        when.join(" · "),
        stamp(m.meeting_at.as_deref(), "meeting_at"),
        kinds::GRANOLA_INVITATION,
    );
    // An invitation the account sent is not to it, though Granola lists
    // the organizer among the attendees.
    let sent = kind == AuthorKind::Account;
    out.recipients = m
        .participants
        .iter()
        .filter(|p| !(sent && is_account(p, account)))
        .filter_map(|p| invitee(p, account))
        .collect();
    Some(out)
}

fn is_account(p: &Person, account: Option<&Handle>) -> bool {
    let address = p.email.as_deref().and_then(Handle::email);
    address.is_some() && address.as_ref() == account
}

fn invitee(p: &Person, account: Option<&Handle>) -> Option<Recipient> {
    if is_account(p, account) {
        return Some(Recipient {
            role: RecipientRole::To,
            display: "Me".to_string(),
            handle: Some(Handle::me()),
            drawn: true,
        });
    }
    let display = p.name.clone().or_else(|| p.email.clone())?;
    Some(Recipient {
        role: RecipientRole::To,
        display,
        handle: p.email.as_deref().and_then(Handle::email),
        drawn: true,
    })
}

/// A part of the meeting no one in it wrote as a turn: Granola's summary,
/// or the notes typed into the meeting. Its header is the part's name.
fn heading_item(
    source_id: &str,
    m: &Meeting,
    entity_kind: &'static str,
    kind_label: Kind,
    heading: &str,
    markdown: &str,
) -> NormalizedChatItem {
    item(
        ids::part(source_id, entity_kind, &m.id),
        heading.to_string(),
        AuthorKind::NoAuthor,
        None,
        markdown.to_string(),
        stamp(m.meeting_at.as_deref(), "meeting_at"),
        kind_label,
    )
}

/// One turn of the transcript. Granola labels the account's own
/// microphone `Microphone`, and everyone else by the audio they came in
/// on (`System audio (spk1)`) or a letter (`Speaker A`): no one it names.
fn turn(source_id: &str, m: &Meeting, index: usize, line: &Line) -> NormalizedChatItem {
    let at = line
        .clock
        .as_deref()
        .and_then(|c| said_at(c, m.meeting_at.as_deref()));
    let mut problems = Vec::new();
    if let (Some(clock), None, Some(_)) = (&line.clock, &at, &m.meeting_at) {
        problems.push(Problem::field("clock", Reason::CoercionFailed, clock));
    }
    let id = ids::transcript_line(source_id, &m.id, index, at.as_deref());
    let speaker = line.speaker.as_deref().unwrap_or("");
    let (display, kind) = match speaker {
        MICROPHONE => ("Me".to_string(), AuthorKind::Account),
        "" => ("Unknown".to_string(), AuthorKind::Unknown),
        other => (other.to_string(), AuthorKind::Unknown),
    };
    let mut stamped = stamp(at.as_deref(), "said_at");
    stamped.problems.extend(problems);
    item(
        id,
        display,
        kind,
        None,
        escape_md_block(&line.text),
        stamped,
        kinds::GRANOLA_TRANSCRIPT_LINE,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn farpoint() -> Meeting {
        Meeting::from_payload(&json!({"meeting": "<meeting id=\"m-1\" title=\"Farpoint briefing\" meeting_at=\"2364-03-02T09:00:00+01:00\" ends_at=\"2364-03-02T09:30:00+01:00\" updated_at=\"2364-03-02T10:00:00.000+01:00\" recording_minutes=\"31\" organizer=\"data@enterprise.starfleet\">\n<known_participants>\nJean-Luc Picard (picard@enterprise.starfleet), Data (data@enterprise.starfleet), Guinan\n</known_participants>\n<private_notes status=\"present\">Ask Data about the Bandi</private_notes>\n<summary>\n### Farpoint\n\n- Investigate the station\n</summary>\n</meeting>"})).unwrap()
    }

    fn transcript() -> Vec<Line> {
        lines(&json!({"pages": [{"transcript": "[09:00:04] Microphone: Mister Data, what do we know?\n\n[09:00:11] System audio (spk1): # Very little, Captain."}]})).unwrap()
    }

    fn chat(turns: &[Line]) -> NormalizedChat {
        chat_of(
            "granola",
            Some("picard@enterprise.starfleet"),
            &farpoint(),
            turns,
            &Inputs::default(),
        )
    }

    #[test]
    fn a_meeting_is_its_invitation_summary_notes_then_turns() {
        let c = chat(&transcript());
        let items = &c.render_units[0].items;
        let kinds: Vec<String> = items
            .iter()
            .map(|i| i.kind_label.unwrap().to_string())
            .collect();
        assert_eq!(
            kinds,
            [
                "Granola invitation",
                "Granola summary",
                "Granola notes",
                "Granola transcript line",
                "Granola transcript line"
            ]
        );
        let invitation = &items[0];
        assert_eq!(invitation.author_display, "Data");
        assert_eq!(
            invitation.author_handle.as_ref().map(Handle::as_str),
            Some("email:data@enterprise.starfleet")
        );
        let invited: Vec<(&str, Option<&str>)> = invitation
            .recipients
            .iter()
            .map(|r| (r.display.as_str(), r.handle.as_ref().map(Handle::as_str)))
            .collect();
        assert_eq!(
            invited,
            [
                ("Me", Some("me:self")),
                ("Data", Some("email:data@enterprise.starfleet")),
                ("Guinan", None),
            ]
        );
        assert!(invitation
            .text
            .as_deref()
            .unwrap()
            .contains("31 min recorded"));
        assert_eq!(items[1].author_kind, AuthorKind::NoAuthor);
        assert_eq!(
            items[1].text.as_deref(),
            Some("### Farpoint\n\n- Investigate the station")
        );
    }

    /// The account named only by the address it organized or was invited
    /// with is "Me", so its contact has the same names in every document.
    #[test]
    fn the_account_as_organizer_is_me() {
        let mut m = farpoint();
        m.organizer = Some("picard@enterprise.starfleet".into());
        let c = chat_of(
            "granola",
            Some("picard@enterprise.starfleet"),
            &m,
            &[],
            &Inputs::default(),
        );
        let invitation = &c.render_units[0].items[0];
        assert_eq!(invitation.author_kind, AuthorKind::Account);
        assert_eq!(invitation.author_display, "Me");
        let invited: Vec<&str> = invitation
            .recipients
            .iter()
            .map(|r| r.display.as_str())
            .collect();
        assert_eq!(
            invited,
            ["Data", "Guinan"],
            "not to the account that sent it"
        );
    }

    #[test]
    fn the_microphone_is_the_account_and_other_speakers_are_no_one() {
        let c = chat(&transcript());
        let items = &c.render_units[0].items;
        let me = &items[3];
        assert_eq!(
            (me.author_display.as_str(), me.author_kind),
            ("Me", AuthorKind::Account)
        );
        let them = &items[4];
        assert_eq!(them.author_display, "System audio (spk1)");
        assert_eq!(them.author_kind, AuthorKind::Unknown);
        assert_eq!(them.text.as_deref(), Some("\\# Very little, Captain."));
        assert_eq!(
            them.date_offset_secs,
            Some(3600),
            "a turn keeps the meeting's clock"
        );
        let account: Vec<&str> = c.contacts[0]
            .handles
            .iter()
            .filter_map(|h| h.handle.as_ref().map(Handle::as_str))
            .collect();
        assert_eq!(account, ["me:self", "email:picard@enterprise.starfleet"]);
        assert!(c.contacts[0].account);
    }

    #[test]
    fn a_turn_whose_clock_will_not_place_says_so() {
        let turns =
            lines(&json!({"pages": [{"transcript": "[25:61:00] Microphone: Engage."}]})).unwrap();
        let c = chat(&turns);
        let turn = c.render_units[0].items.last().unwrap();
        assert_eq!(turn.date_ms, None);
        assert_eq!(turn.problems.len(), 1, "{:?}", turn.problems);
    }

    #[test]
    fn an_unreadable_meeting_is_unparsed_not_a_failed_render() {
        let held = Held {
            id: "m-1".into(),
            meeting: json!({"meeting": "<meeting"}),
            transcript: None,
        };
        let mut unparsed = Vec::new();
        assert!(build_chat("granola", None, &held, &mut unparsed).is_none());
        assert_eq!(unparsed.len(), 1);
        assert_eq!(unparsed[0].table, "meetings");
    }
}
