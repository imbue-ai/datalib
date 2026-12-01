//! One document per Granola meeting: who was there and when, Granola's
//! summary, the notes you typed, and the transcript a turn at a time. A
//! grid row for the meeting and one for each turn. TRANSLATE.md says
//! what becomes what.

use datalib_etl_render::front_matter::Front;
use datalib_etl_render::grid_index::RenderedMarkdown;
use datalib_etl_render::html::{close_open_blocks, escape_md_inline, escape_name_inline};
use datalib_etl_render::inputs::Inputs;
use datalib_etl_render::message::{stamp_text_html, MessageHeader};
use datalib_etl_render::section::{msg_class, Section};
use datalib_etl_render::title::Title;
use datalib_handle::Handle;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::grid_rows::GridRow;
use datalib_schema::problems::ProblemRow;
use datalib_schema::providers::Provider;

use crate::ids;
use crate::meeting::{said_at, Line, Meeting, Person};

/// v1: one document per meeting, its transcript a turn per section.
pub const RENDER_VERSION: u32 = 1;

pub const SOURCE_LABEL: &str = "Granola";

pub fn meeting_url(id: &str) -> String {
    format!("https://notes.granola.ai/d/{id}")
}

fn person_md(p: &Person) -> String {
    match (&p.name, &p.email) {
        (Some(name), Some(email)) => {
            format!("{} ({})", escape_name_inline(name), escape_md_inline(email))
        }
        (Some(name), None) => escape_name_inline(name),
        (None, Some(email)) => escape_md_inline(email),
        (None, None) => String::new(),
    }
}

/// One meeting's document. `transcript` is its turns, when the store
/// holds a transcript; `account` the address the source signs in as.
pub fn build(
    source_id: &str,
    m: &Meeting,
    transcript: Option<&[Line]>,
    account: Option<&str>,
    inputs: &Inputs,
) -> RenderedMarkdown {
    inputs.read("meetings", &m.id);
    inputs.read("transcripts", &m.id);
    inputs.read(
        "account",
        datalib_etl_granola::ingest::schema_raw::ACCOUNT_ROW,
    );
    let id = ids::meeting(source_id, &m.id);
    let title = m.title();
    let url = m.url.clone().unwrap_or_else(|| meeting_url(&m.id));
    let account = account.map(String::from);

    let front = Front::new()
        .name("title", &title)
        .plain("provider", Provider::Granola)
        .text("source_label", SOURCE_LABEL)
        .plain("markdown_uuid", &id.uuid)
        .text("meeting_id", &m.id)
        .text_if("meeting_at", m.meeting_at.as_deref())
        .text_if("updated_at", m.updated_at.as_deref())
        .text("source_url", &url);
    let mut head = front.draw();
    head.push_str(
        &Title {
            text: &title,
            suffix: None,
            markdown_uuid: Some(&id.uuid),
            source_url: Some(&url),
        }
        .render(),
    );
    let mut when = Vec::new();
    if let Some(at) = &m.meeting_at {
        let mut s = stamp_text_html(at);
        if let Some(end) = &m.ends_at {
            s.push_str(" – ");
            s.push_str(&stamp_text_html(end));
        }
        when.push(s);
    }
    if let Some(min) = &m.recording_minutes {
        when.push(format!("{} min recorded", escape_md_inline(min)));
    }
    if !when.is_empty() {
        head.push_str(&when.join(" · "));
        head.push_str("\n\n");
    }
    let with: Vec<String> = m
        .participants
        .iter()
        .map(person_md)
        .filter(|s| !s.is_empty())
        .collect();
    if !with.is_empty() {
        head.push_str(&format!("With {}\n\n", with.join(", ")));
    }

    let mut sections = vec![Section::unkeyed(head)];
    if let Some(summary) = &m.summary {
        sections.push(Section::unkeyed(format!(
            "## Summary\n\n{}\n\n",
            close_open_blocks(summary)
        )));
    }
    if let Some(notes) = &m.private_notes {
        sections.push(Section::unkeyed(format!(
            "## My notes\n\n{}\n\n",
            close_open_blocks(notes)
        )));
    }

    let mut problems: Vec<ProblemRow> = Vec::new();
    let mut rows: Vec<GridRow> = Vec::new();
    let turns = transcript.unwrap_or_default();
    if !turns.is_empty() {
        sections.push(Section::unkeyed("## Transcript\n\n".to_string()));
    }
    for (i, line) in turns.iter().enumerate() {
        let at = line
            .clock
            .as_deref()
            .and_then(|c| said_at(c, m.meeting_at.as_deref()));
        let line_id = ids::transcript_line(source_id, &m.id, i, at.as_deref());
        let speaker = line.speaker.as_deref().unwrap_or("");
        let mut md = MessageHeader {
            author: speaker,
            stamp: at.as_deref(),
            ..Default::default()
        }
        .render();
        md.push_str("\n\n");
        md.push_str(&escape_md_inline(&line.text));
        md.push_str("\n\n");
        sections.push(Section::boxed(
            &line_id.uuid,
            msg_class(Provider::Granola, &["granola-line"]),
            &md,
        ));
        let built = GridRow::builder()
            .uuid(line_id.uuid.clone())
            .provider(Provider::Granola)
            .kind(crate::kinds::GRANOLA_TRANSCRIPT_LINE)
            .source_label(SOURCE_LABEL)
            .item_count(Some(1))
            .created_at(at.clone())
            .author(line.speaker.clone())
            .account(account.clone())
            .conversation_name(Some(title.clone()))
            .conversation_uuid(id.uuid.clone())
            .message_index(Some(i as i64))
            .entire_chat(format!("/chat/{}", id.uuid))
            .body(line.text.clone())
            .upstream_id(Some(line_id.natural_key.clone()))
            .upstream_entity_kind(Some(line_id.entity_kind.to_string()))
            .markdown_uuid(Some(id.uuid.clone()))
            .build_or_record(
                source_id,
                &line_id.natural_key,
                RENDER_VERSION,
                &mut problems,
            );
        rows.extend(built);
    }

    let mut body = title.clone();
    for part in [&m.summary, &m.private_notes].into_iter().flatten() {
        body.push('\n');
        body.push_str(part);
    }
    let organizer = m.organizer.as_deref().and_then(Handle::email);
    let doc_row = GridRow::builder()
        .uuid(id.uuid.clone())
        .provider(Provider::Granola)
        .kind(crate::kinds::GRANOLA_MEETING)
        .source_label(SOURCE_LABEL)
        .is_document(true)
        .item_count(Some(turns.len() as i64 + 1))
        .created_at(m.meeting_at.clone())
        .modified_at(m.updated_at.clone())
        .author(m.organizer.clone())
        .author_handle(organizer.map(|h| h.as_str().to_string()))
        .account(account.clone())
        .conversation_name(Some(title.clone()))
        .conversation_uuid(id.uuid.clone())
        .entire_chat(format!("/chat/{}", id.uuid))
        .body(body)
        .source_url(Some(url.clone()))
        .upstream_id(Some(id.natural_key.clone()))
        .upstream_entity_kind(Some(id.entity_kind.to_string()))
        .markdown_uuid(Some(id.uuid.clone()))
        .build_or_record(source_id, &m.id, RENDER_VERSION, &mut problems);
    rows.splice(0..0, doc_row);

    let node = DataNodeRow::new(&id.uuid, &id.uuid, source_id, crate::kinds::GRANOLA_MEETING)
        .named(Some(title))
        .upstream(id.entity_kind, id.natural_key.clone(), account)
        .read_together();

    RenderedMarkdown {
        content_hash: None,
        markdown_uuid: id.uuid.clone(),
        source_id: source_id.to_string(),
        upstream_cursor: None,
        render_unit_key: Some(m.id.clone()),
        render_version: RENDER_VERSION,
        rows,
        sections,
        front,
        edges: Vec::new(),
        contacts: Vec::new(),
        data_nodes: vec![node],
        filings: Vec::new(),
        photos: Vec::new(),
        problems,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meeting::lines;
    use datalib_etl_render::section::join;
    use serde_json::json;

    fn farpoint() -> Meeting {
        Meeting::from_payload(&json!({"meeting": "<meeting id=\"m-1\" title=\"Farpoint briefing\" meeting_at=\"2364-03-02T09:00:00+01:00\" ends_at=\"2364-03-02T09:30:00+01:00\" updated_at=\"2364-03-02T10:00:00.000+01:00\" recording_minutes=\"31\" organizer=\"picard@enterprise.test\">\n<known_participants>\nJean-Luc Picard (picard@enterprise.test), Data (data@enterprise.test)\n</known_participants>\n<private_notes status=\"present\">Ask Data about the Bandi</private_notes>\n<summary>\n### Farpoint\n\n- Investigate the station\n</summary>\n</meeting>"})).unwrap()
    }

    fn transcript() -> Vec<Line> {
        lines(&json!({"pages": [{"transcript": "[09:00:04] Microphone: Mister Data, what do we know?\n\n[09:00:11] System audio (spk1): Very *little*, Captain."}]})).unwrap()
    }

    #[test]
    fn a_meeting_reads_head_summary_notes_then_transcript() {
        let t = transcript();
        let doc = build(
            "granola",
            &farpoint(),
            Some(&t),
            Some("picard@enterprise.test"),
            &Inputs::default(),
        );
        let md = join(&doc.sections);
        let order: Vec<usize> = [
            "title: ",
            "## Summary",
            "### Farpoint",
            "## My notes",
            "Ask Data",
            "## Transcript",
            "Mister Data",
            "Very \\*little\\*",
        ]
        .iter()
        .map(|s| md.find(s).unwrap_or_else(|| panic!("{s} missing:\n{md}")))
        .collect();
        assert!(order.windows(2).all(|w| w[0] < w[1]), "{order:?}\n{md}");
        assert!(
            md.contains(
                "With Jean-Luc Picard (picard@enterprise.test), Data (data@enterprise.test)"
            ),
            "{md}"
        );
        assert!(md.contains("31 min recorded"), "{md}");

        assert_eq!(doc.rows.len(), 3, "the meeting and its two turns");
        let meeting = &doc.rows[0];
        assert!(meeting.is_document);
        assert_eq!(meeting.item_count, Some(3));
        assert!(
            meeting.preview.starts_with("Farpoint briefing"),
            "{}",
            meeting.preview
        );
        let turn = &doc.rows[2];
        assert_eq!(turn.author.as_deref(), Some("System audio (spk1)"));
        assert_eq!(
            turn.created_at.as_deref(),
            Some("2364-03-02T09:00:11+01:00")
        );
        assert_eq!(turn.preview, "Very little, Captain.");
        assert!(doc.problems.is_empty(), "{:?}", doc.problems);
    }

    #[test]
    fn a_meeting_without_a_transcript_has_no_transcript_heading() {
        let doc = build("granola", &farpoint(), None, None, &Inputs::default());
        let md = join(&doc.sections);
        assert!(!md.contains("## Transcript"), "{md}");
        assert_eq!(doc.rows.len(), 1);
    }
}
