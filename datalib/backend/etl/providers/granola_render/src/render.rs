//! A Granola meeting, its parts and the turns of its transcript, as the
//! shared chat model. TRANSLATE.md says what becomes what.

use datalib_etl_chat_common::people::stand_in_account;
use datalib_etl_chat_common::render::RenderProfile;
use datalib_etl_chat_common::types::{
    AuthorKind, NormalizedChat, NormalizedChatItem, Recipient, RecipientRole,
};
use datalib_etl_chat_common::Layout;
use datalib_etl_render::blocks::{self, typed, Block, Inline};
use datalib_handle::Handle;
use datalib_id::Identity;
use datalib_schema::kinds::Kind;
use datalib_schema::problems::{Problem, Reason};
use datalib_schema::providers::Provider;
use datalib_time::{record_stamp_ms, written_offset_secs, RecordStampPrecision};

use crate::ids;
use crate::kinds;
use crate::meeting::{people, said_at, Line, Meeting, Person};

/// Bump when what this crate writes for a document changes, so that the
/// documents already stored are rendered again.
pub const RENDER_VERSION: u32 = 6;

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
        layout: Layout::Chat,
        remote_media: None,
    }
}

/// `m` as its document, all but what is in it.
pub fn chat(source_id: &str, m: &Meeting, account: Option<&Handle>) -> NormalizedChat {
    NormalizedChat {
        author: organizer(m).and_then(|p| p.name.or(p.email)),
        source_url: Some(m.url.clone().unwrap_or_else(|| meeting_url(&m.id))),
        account_handles: stand_in_account(account.map(Handle::value)),
        ..NormalizedChat::new(ids::meeting(source_id, &m.id), m.title())
    }
}

/// What a meeting has besides its transcript, in the order it is read: who
/// was invited, Granola's summary, and the notes.
pub fn parts(source_id: &str, m: &Meeting, account: Option<&Handle>) -> Vec<NormalizedChatItem> {
    let headed = |entity_kind, kind, heading: &str, markdown: &String| {
        heading_item(source_id, m, entity_kind, kind, heading, markdown)
    };
    let summary = m.summary.as_ref();
    let summary = summary.map(|s| headed(ids::KIND_SUMMARY, kinds::GRANOLA_SUMMARY, "Summary", s));
    let notes = m.private_notes.as_ref();
    let notes = notes.map(|n| headed(ids::KIND_NOTES, kinds::GRANOLA_NOTES, "Notes", n));
    let parts = [invitation(source_id, m, account), summary, notes];
    parts.into_iter().flatten().collect()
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
    text: Vec<Block>,
    at: Stamp,
    kind_label: Kind,
) -> NormalizedChatItem {
    NormalizedChatItem {
        author_display,
        author_kind,
        author_handle,
        date_offset_secs: at.offset,
        text,
        kind_label: Some(kind_label),
        problems: at.problems,
        ..NormalizedChatItem::new(id, at.ms)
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
        when.extend([blocks::text("Until "), Inline::Time(end.clone())]);
    }
    if let Some(min) = &m.recording_minutes {
        let gap = if when.is_empty() { "" } else { " · " };
        when.push(blocks::text(format!("{gap}{min} min recorded")));
    }
    if organizer.is_none() && m.participants.is_empty() && when.is_empty() {
        return None;
    }
    let when = match when.is_empty() {
        true => Vec::new(),
        false => vec![Block::Para(when)],
    };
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
        when,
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
        blocks::markdown(markdown),
        stamp(m.meeting_at.as_deref(), "meeting_at"),
        kind_label,
    )
}

/// One turn of the transcript. Granola labels the account's own
/// microphone `Microphone`, and everyone else by the audio they came in
/// on (`System audio (spk1)`) or a letter (`Speaker A`): no one it names.
pub fn turn(source_id: &str, m: &Meeting, index: usize, line: &Line) -> NormalizedChatItem {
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
        typed(&line.text),
        stamped,
        kinds::GRANOLA_TRANSCRIPT_LINE,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meeting::lines;
    use serde_json::json;

    fn farpoint() -> Meeting {
        Meeting::from_payload(&json!({"meeting": "<meeting id=\"m-1\" title=\"Farpoint briefing\" meeting_at=\"2364-03-02T09:00:00+01:00\" ends_at=\"2364-03-02T09:30:00+01:00\" updated_at=\"2364-03-02T10:00:00.000+01:00\" recording_minutes=\"31\" organizer=\"data@enterprise.starfleet\">\n<known_participants>\nJean-Luc Picard (picard@enterprise.starfleet), Data (data@enterprise.starfleet), Guinan\n</known_participants>\n<private_notes status=\"present\">Ask Data about the Bandi</private_notes>\n<summary>\n### Farpoint\n\n- Investigate the station\n</summary>\n</meeting>"})).unwrap()
    }

    fn transcript() -> Vec<Line> {
        lines(&json!({"pages": [{"transcript": "[09:00:04] Microphone: Mister Data, what do we know?\n\n[09:00:11] System audio (spk1): # Very little, Captain."}]})).unwrap()
    }

    fn picard() -> Handle {
        Handle::email("picard@enterprise.starfleet").unwrap()
    }

    fn said() -> Vec<NormalizedChatItem> {
        let turns = transcript();
        let turns = turns.iter().enumerate();
        turns
            .map(|(i, line)| turn("granola", &farpoint(), i, line))
            .collect()
    }

    #[test]
    fn a_meeting_is_its_invitation_summary_and_notes() {
        let items = parts("granola", &farpoint(), Some(&picard()));
        let kinds: Vec<String> = items
            .iter()
            .map(|i| i.kind_label.unwrap().to_string())
            .collect();
        assert_eq!(
            kinds,
            ["Granola Invitation", "Granola Summary", "Granola Notes"]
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
        assert!(datalib_etl_render::blocks::draw(&invitation.text).contains("31 min recorded"));
        assert_eq!(items[1].author_kind, AuthorKind::NoAuthor);
        assert_eq!(
            datalib_etl_render::blocks::draw(&items[1].text).trim_end(),
            "### Farpoint\n\n- Investigate the station"
        );
    }

    /// The account named only by the address it organized or was invited
    /// with is "Me", so its contact has the same names in every document.
    #[test]
    fn the_account_as_organizer_is_me() {
        let mut m = farpoint();
        m.organizer = Some("picard@enterprise.starfleet".into());
        let items = parts("granola", &m, Some(&picard()));
        let invitation = &items[0];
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
        let items = said();
        let me = &items[0];
        assert_eq!(
            (me.author_display.as_str(), me.author_kind),
            ("Me", AuthorKind::Account)
        );
        let them = &items[1];
        assert_eq!(them.author_display, "System audio (spk1)");
        assert_eq!(them.author_kind, AuthorKind::Unknown);
        assert_eq!(
            datalib_etl_render::blocks::draw(&them.text).trim_end(),
            "\\# Very little, Captain."
        );
        assert_eq!(
            them.date_offset_secs,
            Some(3600),
            "a turn keeps the meeting's clock"
        );
        let account = chat("granola", &farpoint(), Some(&picard()));
        let account: Vec<&str> = account.account_handles.iter().map(Handle::as_str).collect();
        assert_eq!(account, ["me:self", "email:picard@enterprise.starfleet"]);
    }

    #[test]
    fn a_turn_whose_clock_will_not_place_says_so() {
        let turns =
            lines(&json!({"pages": [{"transcript": "[25:61:00] Microphone: Engage."}]})).unwrap();
        let turn = turn("granola", &farpoint(), 0, &turns[0]);
        assert_eq!(turn.date_ms, None);
        assert_eq!(turn.problems.len(), 1, "{:?}", turn.problems);
    }
}
