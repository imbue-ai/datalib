//! `render_all` — one document, one node and its edges per event,
//! handed to the render driver's callback. Everything provider-specific
//! arrives in the [`CalendarRenderProfile`] and the events.

use anyhow::{Context, Result};
use datalib_etl::progress::Progress;
use datalib_etl_render::blocks::{self, bullets, chip, lines, link, name, text, Block, Inline};
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::inputs::{RenderUnit, RenderUnits};
use datalib_etl_render::section::Section;
use datalib_etl_render::title::Title;
use datalib_handle::Handle;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::edges::EdgeRow;
use datalib_schema::kinds::Kind;
use datalib_schema::node_filings::FilingRow;
use datalib_schema::problems::{Outcome, Problem, ProblemRow, Reason, Scope, Severity, Stage};
use datalib_schema::providers::Provider;
use datalib_schema::row_people::{PersonRole, RowPerson};

use crate::rrule;
use crate::types::{Attendee, EventShape, NormalizedEvent};
use crate::when::{EventTime, Unresolved};

/// What a provider parameterizes.
#[derive(Debug, Clone)]
pub struct CalendarRenderProfile {
    pub provider: Provider,
    /// The grid's Source column: `Google Calendar`, `Fastmail Calendar`.
    pub source_label: String,
    /// Whose calendars these are — the grid's `account` column.
    pub account: Option<String>,
    pub render_version: u32,
}

/// `edges.label` is `VARCHAR(64)`.
const EDGE_LABEL_CHARS: usize = 64;

#[derive(Debug, Default, Clone)]
pub struct RenderSummary {
    pub events_rendered: usize,
    /// Every event rendered, with what it read — for
    /// `RenderCtx::declare_render_unit`.
    pub render_units: RenderUnits,
}

pub fn render_all(
    profile: &CalendarRenderProfile,
    events: &[NormalizedEvent],
    source_id: &str,
    progress: &Progress,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
) -> Result<RenderSummary> {
    let mut summary = RenderSummary::default();
    progress.set_length(Some(events.len() as u64));
    for event in events {
        summary.render_units.push(RenderUnit {
            key: event.event_uuid.clone(),
            inputs: event.inputs.clone(),
        });
        let doc = render_one(profile, event, source_id)
            .with_context(|| format!("render event {}", event.event_uuid))?;
        on_doc_complete(doc).with_context(|| format!("on_doc_complete {}", event.event_uuid))?;
        summary.events_rendered += 1;
        progress.inc(1);
    }
    Ok(summary)
}

fn render_one(
    profile: &CalendarRenderProfile,
    event: &NormalizedEvent,
    source_id: &str,
) -> Result<RenderedDocument> {
    let uuid = &event.event_uuid;
    let mut problems: Vec<ProblemRow> = event
        .problems
        .iter()
        .map(|p| problem_row(source_id, uuid, profile, Outcome::Nulled, p.clone()))
        .collect();
    let start = resolve_start(event, source_id, profile, &mut problems);

    let front = front(profile, event, start.as_deref());
    let sections = render_markdown(event);
    let in_calendar = Lineage::top().below(&calendar_node(
        source_id,
        &event.calendar_uuid,
        &event.calendar_label,
        event.calendar_entity_kind,
        &event.calendar_upstream_id,
        profile.account.clone(),
    ));
    let own = own_node(event, source_id).under(&in_calendar);
    let row = build_datalib_node(profile, event, source_id, start, &own, &mut problems);
    Ok(RenderedDocument {
        heading: None,
        text_hash_blake3: None,
        document_uuid: uuid.clone(),
        source_id: source_id.to_string(),
        render_unit_key: Some(uuid.clone()),
        render_version: profile.render_version,
        rows: row.into_iter().collect(),
        sections,
        edges: edges(event),
        contact: None,
        filings: event
            .also_on
            .iter()
            .map(|calendar| FilingRow::new(uuid, uuid, calendar))
            .collect(),
        photos: Vec::new(),
        images: Vec::new(),
        problems,
        front,
    })
}

fn problem_row(
    source_id: &str,
    uuid: &str,
    profile: &CalendarRenderProfile,
    outcome: Outcome,
    problem: Problem,
) -> ProblemRow {
    ProblemRow::new(
        source_id,
        Stage::Parse,
        Scope::Markdown(uuid),
        None,
        outcome,
        problem,
        Some(profile.render_version),
    )
}

/// The start as the grid's `created_at` and `touched_at`: the instant the
/// event happens, so `before:`/`after:` mean "happening then". `None`, recorded, when
/// the start names a zone nobody knows; a floating time with no
/// calendar zone is read as UTC and that is recorded too.
fn resolve_start(
    event: &NormalizedEvent,
    source_id: &str,
    profile: &CalendarRenderProfile,
    problems: &mut Vec<ProblemRow>,
) -> Option<String> {
    let start = event.start.as_ref()?;
    match start.instant(event.calendar_time_zone.as_deref()) {
        Ok(i) => {
            if i.floating_as_utc {
                problems.push(problem_row(
                    source_id,
                    &event.event_uuid,
                    profile,
                    Outcome::Ok,
                    Problem::lossy(
                        "floating_time_read_as_utc",
                        Some("start".into()),
                        &start.display(),
                    )
                    .severity(Severity::Warning),
                ));
            }
            Some(i.at.to_rfc3339())
        }
        Err(why) => {
            let sample = match why {
                Unresolved::UnknownZone(z) => format!("unknown time zone {z:?}"),
                Unresolved::BadOffset(o) => format!("offset of {o}s is out of range"),
                Unresolved::OutOfRange => "past the year 9999".to_string(),
            };
            problems.push(problem_row(
                source_id,
                &event.event_uuid,
                profile,
                Outcome::Nulled,
                Problem::field("start", Reason::CoercionFailed, &sample),
            ));
            None
        }
    }
}

fn title_of(event: &NormalizedEvent) -> &str {
    event.title.as_deref().unwrap_or("(untitled event)")
}

fn kind_of(event: &NormalizedEvent) -> Kind {
    match event.shape {
        EventShape::Single => crate::kinds::EVENT,
        EventShape::Series { .. } => crate::kinds::RECURRING_EVENT,
        EventShape::Occurrence { .. } => crate::kinds::CHANGED_OCCURRENCE,
    }
}

fn when_line(event: &NormalizedEvent) -> Option<Vec<Inline>> {
    let zone = event.calendar_time_zone.as_deref();
    let start = event.start.as_ref()?;
    Some(range(start, event.end.as_ref(), zone))
}

/// A time as the page writes it: a `<time>` the viewer draws as a date
/// chip in its reader's zone, a day for an all-day date and the instant
/// for a time that resolves to one; else the wall clock as written.
/// `zone` is the calendar's, for a floating time.
fn time(t: &EventTime, zone: Option<&str>) -> Inline {
    match t {
        EventTime::Date(d) => Inline::Time(d.to_string()),
        EventTime::At { .. } => match t.instant(zone) {
            Ok(i) => Inline::Time(i.at.to_rfc3339()),
            Err(_) => text(t.display()),
        },
    }
}

/// An event's span: its start and end as two dates in a `time-range`
/// the viewer reads as one (the end shows its clock alone on the start's
/// day), and an all-day event's days, its exclusive end (RFC 5545
/// §3.6.1) taken back to the last day it covers.
fn range(start: &EventTime, end: Option<&EventTime>, zone: Option<&str>) -> Vec<Inline> {
    let span = |a, b| blocks::span("time-range", vec![a, text(" – "), b]);
    let from = time(start, zone);
    match (start, end) {
        (EventTime::Date(s), end) => {
            let last = match end {
                Some(EventTime::Date(e)) => e.yesterday().unwrap_or(*s),
                _ => *s,
            };
            let days = match last > *s {
                true => span(from, time(&EventTime::Date(last), zone)),
                false => from,
            };
            vec![days, text(" (all day)")]
        }
        (_, Some(e)) => vec![span(from, time(e, zone))],
        (_, None) => vec![from],
    }
}

fn repeats_lines(event: &NormalizedEvent) -> Vec<String> {
    let EventShape::Series { rules, .. } = &event.shape else {
        return Vec::new();
    };
    let tz = event
        .start
        .as_ref()
        .and_then(EventTime::zone_name)
        .or(event.calendar_time_zone.as_deref());
    rules.iter().map(|r| rrule::describe(r, tz)).collect()
}

/// The document's front matter. The calendar an event is in is the
/// tree's to say.
fn front(
    profile: &CalendarRenderProfile,
    event: &NormalizedEvent,
    start_instant: Option<&str>,
) -> Front {
    let mut front = Front::new()
        .plain("document_uuid", &event.event_uuid)
        .plain("provider", profile.provider)
        .plain("kind", kind_of(event).label())
        .name("name", title_of(event))
        .text("external_id", &event.upstream_id);
    if let Some(s) = start_instant {
        front = front.plain("start", s);
    }
    front
        .text_if("created_at", event.created.as_deref())
        .text_if("modified_at", event.modified_at.as_deref())
}

fn render_markdown(event: &NormalizedEvent) -> Vec<Section> {
    let title = Title {
        suffix: None,
        text: title_of(event),
        document_uuid: Some(&event.event_uuid),
        source_url: event.source_url.as_deref(),
    };
    let zone = event.calendar_time_zone.as_deref();
    let heading = |level, s: &str| Block::Heading(level, vec![text(s)]);
    let mut says = vec![title.block(), facts(event)];

    if !event.attendees.is_empty() {
        let mut rows = vec![vec![vec![text("Who")], vec![text("Response")]]];
        rows.extend(event.attendees.iter().map(|a| {
            let mut who = person(a.person.name.as_deref(), a.person.email.as_deref());
            if a.resource {
                who.push(text(" (room)"));
            } else if a.optional {
                who.push(text(" (optional)"));
            }
            let response = a.response.as_deref().map(response_word).unwrap_or("—");
            vec![who, vec![text(response)]]
        }));
        says.extend([heading(2, "Attendees"), Block::Table(rows)]);
    }

    if let Some(d) = &event.description {
        says.extend([heading(2, "Description"), Block::Para(lines(d.trim()))]);
    }

    if !event.answers.is_empty() {
        says.push(heading(2, "Booking answers"));
        for g in &event.answers {
            let who = person(g.person.name.as_deref(), g.person.email.as_deref());
            says.push(Block::Heading(3, who));
            for qa in &g.answers {
                let question = Inline::Strong(vec![text(one_line(&qa.question))]);
                let answer = match qa.answer.trim() {
                    "" => "—",
                    a => a,
                };
                says.extend([Block::Para(vec![question]), Block::Para(lines(answer))]);
            }
        }
    }

    if let EventShape::Series {
        rules,
        rdates,
        cancelled,
        changed,
    } = &event.shape
    {
        says.push(heading(2, "Occurrences"));
        for r in rules {
            let rule = Inline::Code(format!("RRULE:{r}"));
            says.push(Block::Para(vec![text("Rule: "), rule]));
        }
        let moved = changed.iter().map(|c| {
            let now = c.start.as_ref().map(|t| time(t, zone));
            let mut line = vec![
                time(&c.original_start, zone),
                text(" → "),
                now.unwrap_or_else(|| text("no start")),
            ];
            if let Some(t) = c
                .title
                .as_deref()
                .filter(|t| Some(*t) != event.title.as_deref())
            {
                line.extend([text(" — "), name(t)]);
            }
            line
        });
        let days = |ts: &[EventTime]| ts.iter().map(|t| vec![time(t, zone)]).collect();
        for (what, list) in [
            ("Changed:", moved.collect::<Vec<_>>()),
            ("Cancelled:", days(cancelled)),
            ("Added dates:", days(rdates)),
        ] {
            if !list.is_empty() {
                says.extend([Block::Para(vec![text(what)]), bullets(list)]);
            }
        }
    }

    if !event.links.is_empty() {
        let links = event.links.iter();
        let links = links.map(|l| vec![link(&l.url, vec![name(&l.label)])]);
        says.extend([heading(2, "Links"), bullets(links.collect())]);
    }

    vec![Section::says(Some(&event.event_uuid), says)]
}

/// The table of what, when and where at the top of the page.
fn facts(event: &NormalizedEvent) -> Block {
    let mut facts: Vec<(&str, Vec<Inline>)> = Vec::new();
    facts.extend(when_line(event).map(|w| ("When", w)));
    facts.extend(
        repeats_lines(event)
            .into_iter()
            .map(|r| ("Repeats", vec![text(r)])),
    );
    if let EventShape::Occurrence {
        series,
        original_start,
    } = &event.shape
    {
        let of = match series {
            Some(s) => s.title.as_deref().unwrap_or("a series"),
            None => "a series that is not on this calendar",
        };
        let was = time(original_start, event.calendar_time_zone.as_deref());
        facts.push(("Occurrence of", vec![name(of), text(", originally "), was]));
    }
    facts.extend(event.location.as_ref().map(|l| ("Where", vec![name(l)])));
    facts.push(("Calendar", vec![name(&event.calendar_label)]));
    facts.extend(
        event
            .differs_on
            .iter()
            .map(|c| ("Also on", vec![name(c), text(", whose copy differs")])),
    );
    if let Some(s) = event.status.as_deref().filter(|s| *s != "confirmed") {
        facts.push(("Status", vec![text(capitalize(s))]));
    }
    if event.busy == Some(false) {
        facts.push(("Shows as", vec![text("Free")]));
    }
    if let Some(o) = event.organizer.as_ref().filter(|o| o.label().is_some()) {
        facts.push(("Organizer", person(o.name.as_deref(), o.email.as_deref())));
    }
    let stamp = |s: &String| vec![Inline::Time(s.clone())];
    facts.extend(event.created.as_ref().map(|c| ("Added", stamp(c))));
    facts.extend(
        event
            .modified_at
            .as_ref()
            .map(|m| ("Last changed", stamp(m))),
    );
    let mut rows = vec![vec![Vec::new(), Vec::new()]];
    rows.extend(facts.into_iter().map(|(k, v)| vec![vec![text(k)], v]));
    Block::Table(rows)
}

fn build_datalib_node(
    profile: &CalendarRenderProfile,
    event: &NormalizedEvent,
    source_id: &str,
    start: Option<String>,
    own: &DataNodeRow,
    problems: &mut Vec<ProblemRow>,
) -> Option<DatalibNode> {
    // What the event is, when and where, and what it says, before the
    // calendar and the guest list, which fill a cell with addresses.
    let mut said: Vec<String> = vec![title_of(event).to_string()];
    said.extend(when_line(event).map(|w| blocks::words(&[Block::Para(w)]).text));
    said.extend(repeats_lines(event));
    said.extend(event.location.clone());
    said.extend(event.description.clone());
    for g in &event.answers {
        for qa in &g.answers {
            said.push(format!("{}: {}", one_line(&qa.question), qa.answer.trim()));
        }
    }
    said.push(event.calendar_label.clone());
    if let Some(o) = &event.organizer {
        said.extend(person_line(o.name.as_deref(), o.email.as_deref()));
    }
    said.extend(
        event
            .attendees
            .iter()
            .filter_map(|a| person_line(a.person.name.as_deref(), a.person.email.as_deref())),
    );

    let mut row = DatalibNode::builder()
        .node(own)
        .provider(profile.provider)
        .source_label(profile.source_label.clone())
        .is_document(true)
        .item_count(Some(1))
        // Left alone, `touched_at` is the start too: an event is active
        // when it happens, so `after:` and newest-first place it there.
        .created_at(start)
        // The grid orders a document's stamps created-then-modified, and
        // an event is nearly always last edited before it happens. The
        // edit stamp is on the page; the row carries only when it happens.
        .modified_at(None)
        .author(
            event
                .organizer
                .as_ref()
                .and_then(|o| o.label())
                .map(str::to_string),
        )
        .author_handle(
            event
                .organizer
                .as_ref()
                .and_then(|o| o.email.as_deref())
                .and_then(Handle::email)
                .map(|h| h.as_str().to_string()),
        )
        .words(said.join("\n"))
        .source_url(event.source_url.clone())
        .document_uuid(Some(event.event_uuid.clone()))
        .build_or_record(
            source_id,
            &event.event_uuid,
            profile.render_version,
            problems,
        )?;
    row.set_people(event.attendees.iter().filter_map(guest));
    Some(row)
}

/// An attendee as the row names them; a room is no guest.
fn guest(a: &Attendee) -> Option<RowPerson> {
    if a.resource {
        return None;
    }
    let handle = a.person.email.as_deref().and_then(Handle::email);
    // An invite often gives the address again as the name.
    let name = a.person.label();
    let name = name.filter(|n| handle.is_none() || Handle::email(n) != handle);
    RowPerson::new(
        PersonRole::Guest,
        handle.map(|h| h.as_str().to_string()),
        name.map(one_line).as_deref(),
    )
}

/// A calendar, a place keyed by upstream's id for it. A source emits each
/// of its calendars once, and an event only says it sits there.
pub fn calendar_node(
    source_id: &str,
    uuid: &str,
    label: &str,
    entity_kind: &'static str,
    upstream_id: &str,
    account: Option<String>,
) -> DataNodeRow {
    DataNodeRow::new(uuid, source_id, crate::kinds::CALENDAR)
        .named(Some(label.to_string()))
        .upstream(entity_kind, upstream_id.to_string(), account)
        .place()
}

/// The event's own node. A changed occurrence sits in the calendar
/// beside its series, which it links.
fn own_node(event: &NormalizedEvent, source_id: &str) -> DataNodeRow {
    let md = &event.event_uuid;
    DataNodeRow::new(md, source_id, kind_of(event))
        .named(Some(title_of(event).to_string()))
        .upstream(event.upstream_entity_kind, event.upstream_id.clone(), None)
}

/// A series points at each of its changed occurrences, and an occurrence
/// back at its series, so either opens the other.
fn edges(event: &NormalizedEvent) -> Vec<EdgeRow> {
    let src = &event.event_uuid;
    let edge = |dst: &str, label: String| {
        let label: String = label.chars().take(EDGE_LABEL_CHARS).collect();
        EdgeRow {
            kind: datalib_schema::edges::EdgeKind::Link.as_i64(),
            edge_uuid: datalib_id::edge_id(src, None, dst, None, Some(&label)),
            src_document_uuid: src.clone(),
            src_anchor_uuid: None,
            dst_document_uuid: dst.to_string(),
            dst_anchor_uuid: None,
            label: Some(label),
        }
    };
    match &event.shape {
        EventShape::Single => Vec::new(),
        EventShape::Series { changed, .. } => changed
            .iter()
            .map(|c| {
                edge(
                    &c.uuid,
                    format!("Changed: {}", c.original_start.display_date()),
                )
            })
            .collect(),
        EventShape::Occurrence { series, .. } => series
            .iter()
            .map(|s| {
                edge(
                    &s.uuid,
                    format!(
                        "Series: {}",
                        s.title.as_deref().unwrap_or("(untitled event)")
                    ),
                )
            })
            .collect(),
    }
}

/// A person on the page: a chip where the invite gives an address
/// (docs/dev/chips.md), the name as text where it does not.
fn person(shown: Option<&str>, email: Option<&str>) -> Vec<Inline> {
    vec![match email.and_then(Handle::email) {
        Some(h) => chip(shown.unwrap_or(""), &h),
        None => person_line(shown, email).map_or_else(|| text("(unnamed)"), name),
    }]
}

fn person_line(name: Option<&str>, email: Option<&str>) -> Option<String> {
    match (name, email) {
        (Some(n), Some(e)) if n != e => Some(format!("{n} <{e}>")),
        (Some(n), _) => Some(n.to_string()),
        (None, Some(e)) => Some(e.to_string()),
        (None, None) => None,
    }
}

fn response_word(r: &str) -> &'static str {
    match r {
        "accepted" => "Accepted",
        "declined" => "Declined",
        "tentative" => "Maybe",
        "delegated" => "Delegated",
        _ => "No reply",
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// Text that has to stay on one line (a question set in bold), its
/// breaks as spaces.
fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    fn drawn(start: &EventTime, end: Option<&EventTime>, zone: Option<&str>) -> String {
        blocks::inline(&range(start, end, zone))
    }

    /// "When" was its own text in the event's zone, beside every other
    /// date on the page drawn as a chip in the reader's. Each end is a
    /// `<time>` now, the two a span the viewer reads as one, and an
    /// all-day end is still taken back to the last day it covers.
    #[test]
    fn an_events_span_is_two_date_chips() {
        let d = |v| EventTime::from_ical(v, None).unwrap();
        let la = Some("America/Los_Angeles");
        let at = |v| EventTime::from_ical(v, la).unwrap();
        let week = drawn(&d("20260713"), Some(&d("20260718")), None);
        assert!(
            week.starts_with("<span class=\"time-range\"><time datetime=\"2026-07-13\">"),
            "{week}"
        );
        assert!(week.contains("<time datetime=\"2026-07-17\">"), "{week}");
        assert!(week.ends_with("</span> (all day)"), "{week}");
        let day = drawn(&d("20260202"), Some(&d("20260203")), None);
        assert!(
            !day.contains("time-range") && day.ends_with(" (all day)"),
            "{day}"
        );
        assert!(day.contains("datetime=\"2026-02-02\""), "{day}");
        let evening = drawn(&at("20260918T190000"), Some(&at("20260918T220000")), None);
        assert!(
            evening.contains("datetime=\"2026-09-18T19:00:00-07:00\""),
            "{evening}"
        );
        assert!(
            evening.contains("datetime=\"2026-09-18T22:00:00-07:00\""),
            "{evening}"
        );
        let floating = drawn(
            &EventTime::from_ical("20260922T143000", None).unwrap(),
            None,
            la,
        );
        assert!(
            floating.contains("datetime=\"2026-09-22T14:30:00-07:00\""),
            "{floating}"
        );
    }

    use super::*;
    use crate::types::{EventLink, GuestAnswers, OccurrenceRef, Person, QuestionAnswer, SeriesRef};
    use datalib_etl_render::section::join;

    const SERIES: &str = "11111111-1111-8111-8111-111111111111";
    const MOVED: &str = "22222222-2222-8222-8222-222222222222";

    fn la(v: &str) -> EventTime {
        EventTime::from_ical(v, Some("America/Los_Angeles")).unwrap()
    }

    fn base(uuid: &str, shape: EventShape) -> NormalizedEvent {
        NormalizedEvent {
            event_uuid: uuid.into(),
            shape,
            calendar_uuid: "33333333-3333-8333-8333-333333333333".into(),
            calendar_label: "Bridge".into(),
            calendar_entity_kind: "calendar",
            calendar_upstream_id: "bridge".into(),
            calendar_time_zone: Some("America/Los_Angeles".into()),
            also_on: Vec::new(),
            differs_on: Vec::new(),
            upstream_id: "bridge#staff".into(),
            upstream_entity_kind: "event",
            title: Some("Senior staff briefing".into()),
            start: Some(la("20260105T090000")),
            end: Some(la("20260105T100000")),
            status: Some("confirmed".into()),
            busy: Some(true),
            location: Some("Observation lounge".into()),
            description: Some("Ship's status.\n# not a heading\n<b>not bold</b>".into()),
            organizer: Some(Person {
                name: Some("Jean-Luc Picard".into()),
                email: Some("picard@enterprise.test".into()),
            }),
            attendees: vec![Attendee {
                person: Person {
                    name: Some("Deanna Troi".into()),
                    email: Some("troi@enterprise.test".into()),
                },
                response: Some("tentative".into()),
                optional: false,
                resource: false,
            }],
            links: Vec::new(),
            answers: Vec::new(),
            source_url: None,
            created: None,
            modified_at: Some("2026-09-02T16:00:00+00:00".into()),
            inputs: Vec::new(),
            problems: Vec::new(),
        }
    }

    fn series() -> NormalizedEvent {
        base(
            SERIES,
            EventShape::Series {
                rules: vec!["FREQ=WEEKLY;BYDAY=MO,TH;UNTIL=20261231T170000Z".into()],
                rdates: Vec::new(),
                cancelled: vec![la("20260209T090000")],
                changed: vec![OccurrenceRef {
                    uuid: MOVED.into(),
                    original_start: la("20260312T090000"),
                    start: Some(la("20260312T110000")),
                    title: Some("Senior staff briefing — Borg incursion".into()),
                }],
            },
        )
    }

    fn profile() -> CalendarRenderProfile {
        CalendarRenderProfile {
            provider: Provider::Test,
            source_label: "Fastmail Calendar".into(),
            account: Some("picard@enterprise.test".into()),
            render_version: 1,
        }
    }

    /// An event is a document inside its calendar, a place keyed by
    /// upstream's id for it; the series link stays a link, not a reply.
    #[test]
    fn an_event_sits_in_its_calendar() {
        let doc = render_one(&profile(), &series(), "tng_calendar").unwrap();
        let cal = "33333333-3333-8333-8333-333333333333";
        let row = &doc.rows[0];
        assert_eq!(row.uuid, SERIES);
        assert!(!row.is_place);
        assert_eq!(row.upstream_id.as_deref(), Some("bridge#staff"));
        assert_eq!(row.parent_uuid.as_deref(), Some(cal));
        assert_eq!(row.place_uuid.as_deref(), Some(cal));
        assert!(doc
            .edges
            .iter()
            .all(|e| e.kind == datalib_schema::edges::EdgeKind::Link.as_i64()));
    }

    /// Everything an invite carries is text: the title, the place, a
    /// guest's name, a link's label, the zone a changed time is in.
    #[test]
    fn an_event_in_markup_renders_escaped() {
        const MARKUP: &str = "<script>x</script> & co";
        let mut event = series();
        event.title = Some(MARKUP.into());
        event.location = Some(MARKUP.into());
        event.description = Some(MARKUP.into());
        event.attendees[0].person.name = Some(MARKUP.into());
        event.links = vec![EventLink {
            label: format!("{MARKUP}]"),
            url: "https://e.invalid/join?id=1&pw=<2>".into(),
        }];
        if let EventShape::Series { changed, .. } = &mut event.shape {
            changed[0].title = Some(format!("moved: {MARKUP}"));
        }
        let md = join(&render_markdown(&event));
        let body = md.as_str();
        // The one raw copy is the guest chip's title, which markdown-it
        // escapes as the attribute it makes of it (`chip_link`).
        assert_eq!(body.matches("<script>").count(), 1, "{body}");
        let escaped = "&lt;script&gt;x&lt;/script&gt; &amp; co";
        assert!(body.contains(&format!("| Where | {escaped} |")), "{body}");
        assert!(
            body.contains(&format!("## Description\n\n{escaped}\n")),
            "{body}"
        );
        assert!(
            body.contains(&format!(
                "| [{escaped}](mailto:troi@enterprise.test \"{MARKUP} <troi@enterprise.test>\") | Maybe |"
            )),
            "{body}"
        );
        assert!(body.contains(&format!(" — moved: {escaped}\n")), "{body}");
        assert!(
            body.contains(&format!(
                "- [{escaped}\\]](<https://e.invalid/join?id=1&pw=%3C2%3E>)"
            )),
            "{body}"
        );
    }

    /// A right-to-left override in an invite's title, organizer, guest,
    /// place, calendar or link label reordered the page around it
    /// (`Orders exe.live` for `Orders evil.exe`). The page shows none of
    /// them; the description, the invite's body, keeps its own.
    #[test]
    fn an_invites_names_lose_their_bidi_controls() {
        const RLO: &str = "\u{202E}";
        let mut event = series();
        event.title = Some(format!("Orders {RLO}exe.live"));
        event.calendar_label = format!("Bridge {RLO}werC");
        event.location = Some(format!("Ten {RLO}Forward"));
        event.description = Some(format!("Agenda {RLO}evil"));
        event.organizer.as_mut().unwrap().name = Some(format!("Jean-Luc {RLO}Picard"));
        event.attendees.push(Attendee {
            person: Person {
                name: Some(format!("Q{RLO}")),
                email: None,
            },
            response: None,
            optional: false,
            resource: false,
        });
        event.links = vec![EventLink {
            label: format!("Join {RLO}call"),
            url: "https://e.invalid/join".into(),
        }];
        if let EventShape::Series { changed, .. } = &mut event.shape {
            changed[0].title = Some(format!("moved {RLO}here"));
        }
        let mut docs = Vec::new();
        render_all(
            &profile(),
            &[event],
            "tng_calendar",
            &Progress::default(),
            &mut |d| {
                docs.push(d);
                Ok(())
            },
        )
        .unwrap();
        let md = join(&docs[0].sections);
        let body = md.as_str();
        let description = format!("## Description\n\nAgenda {RLO}evil\n");
        assert!(
            body.contains(&description),
            "the description is the invite's own: {body}"
        );
        let rest = body.replace(&description, "");
        assert!(!rest.contains(RLO), "{rest}");
        for shown in [
            "Orders exe.live",
            "Bridge werC",
            "Ten Forward",
            "[Jean-Luc Picard](mailto:picard@enterprise.test \"Jean-Luc Picard <picard@enterprise.test>\")",
            "| Q |",
            "[Join call]",
            " — moved here",
        ] {
            assert!(body.contains(shown), "{shown:?} is missing: {body}");
        }
    }

    #[test]
    fn a_series_document_says_how_it_repeats_and_what_changed() {
        let md = join(&render_markdown(&series()));
        assert!(
            md.contains(
                "| When | <span class=\"time-range\"><time datetime=\"2026-01-05T09:00:00-08:00\""
            ),
            "{md}"
        );
        assert!(
            md.contains("<time datetime=\"2026-01-05T10:00:00-08:00\""),
            "{md}"
        );
        assert!(
            md.contains("| Repeats | Weekly on Monday and Thursday, until Thu 31 Dec 2026 |"),
            "{md}"
        );
        assert!(md.contains("Rule: `RRULE:FREQ=WEEKLY;BYDAY=MO,TH;UNTIL=20261231T170000Z`"));
        let changed = md
            .lines()
            .find(|l| l.ends_with("— Senior staff briefing — Borg incursion"))
            .unwrap_or_else(|| panic!("the changed occurrence: {md}"));
        assert!(
            changed.starts_with("- <time datetime=\"2026-03-12T09:00:00-07:00\"")
                && changed.contains(" → <time datetime=\"2026-03-12T11:00:00-07:00\""),
            "{changed}"
        );
        assert!(
            md.contains("Cancelled:\n\n- <time datetime=\"2026-02-09T09:00:00-08:00\""),
            "{md}"
        );
        assert!(
            md.contains(
                "| [Deanna Troi](mailto:troi@enterprise.test \"Deanna Troi <troi@enterprise.test>\") | Maybe |"
            ),
            "a guest with an address is a chip: {md}"
        );
        assert!(
            md.contains(
                "| Organizer | [Jean-Luc Picard](mailto:picard@enterprise.test \"Jean-Luc Picard <picard@enterprise.test>\") |"
            ),
            "{md}"
        );
        // Plain text stays plain.
        assert!(md.contains("\\# not a heading"));
        assert!(md.contains("&lt;b&gt;not bold&lt;/b&gt;"));
        assert!(!md.contains("| Status |"), "confirmed is not worth a line");
        assert!(
            md.contains(
                "| Last changed | <time datetime=\"2026-09-02T16:00:00+00:00\" \
                 title=\"2026-09-02 16:00:00 UTC\">Wed Sep 2nd, 2026 at 16:00</time> |"
            ),
            "the stamp every document writes: {md}"
        );
    }

    #[test]
    fn the_datalib_node_sorts_by_when_the_event_happens() {
        let mut problems = Vec::new();
        let start = resolve_start(&series(), "tng_calendar", &profile(), &mut problems);
        assert_eq!(start.as_deref(), Some("2026-01-05T09:00:00-08:00"));
        let row = build_datalib_node(
            &profile(),
            &series(),
            "tng_calendar",
            start,
            &own_node(&series(), "tng_calendar"),
            &mut problems,
        )
        .expect("valid row");
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(row.kind, crate::kinds::RECURRING_EVENT);
        assert_eq!(row.created_at.as_deref(), Some("2026-01-05T09:00:00-08:00"));
        assert_eq!(
            row.modified_at, None,
            "an edit before the event would sort after it"
        );
        assert_eq!(
            row.touched_at.as_deref(),
            Some("2026-01-05T09:00:00-08:00"),
            "newest-first and after: place an event when it happens, not at its last edit"
        );
        assert_eq!(row.author.as_deref(), Some("Jean-Luc Picard"));
        assert!(row.preview.contains("Weekly on Monday and Thursday"));
        // What the event says comes before the guest list.
        assert!(row.preview.contains("Ship's status."));
    }

    /// Whoever was invited is found by `with:`, by their address, or by
    /// name where the invite has none; the room it is in is nobody.
    #[test]
    fn the_row_names_its_guests() {
        let mut event = series();
        let guest = |name: Option<&str>, email: Option<&str>, resource| Attendee {
            person: Person {
                name: name.map(String::from),
                email: email.map(String::from),
            },
            response: Some("declined".into()),
            optional: false,
            resource,
        };
        event.attendees.extend([
            guest(
                Some("data@enterprise.test"),
                Some("Data@enterprise.test"),
                false,
            ),
            guest(Some("Guinan"), None, false),
            guest(
                Some("Ten Forward"),
                Some("ten-forward@enterprise.test"),
                true,
            ),
        ]);
        let row = build_datalib_node(
            &profile(),
            &event,
            "tng_calendar",
            None,
            &own_node(&event, "tng_calendar"),
            &mut Vec::new(),
        )
        .expect("valid row");
        let people = row.people().unwrap();
        let named: Vec<_> = people
            .iter()
            .map(|p| (p.role, p.handle.as_deref(), p.name.as_deref()))
            .collect();
        assert_eq!(
            named,
            [
                (PersonRole::Guest, None, Some("Guinan")),
                (PersonRole::Guest, Some("email:data@enterprise.test"), None),
                (
                    PersonRole::Guest,
                    Some("email:troi@enterprise.test"),
                    Some("Deanna Troi")
                ),
            ]
        );
        let terms: Vec<_> = people.iter().filter_map(RowPerson::term).collect();
        assert_eq!(terms.len(), 3);
        assert!(terms
            .iter()
            .all(|t| t.kind == datalib_schema::search_terms::SearchTermKind::Participant));
    }

    /// A booking form's answers are on the page under who gave them, and
    /// in the grid's text, so a search for what someone wrote finds the
    /// meeting.
    #[test]
    fn booking_answers_are_on_the_page_and_searchable() {
        let mut event = base(SERIES, EventShape::Single);
        event.answers = vec![GuestAnswers {
            person: Person {
                name: Some("Reginald Barclay".into()),
                email: Some("barclay@enterprise.test".into()),
            },
            answers: vec![
                QuestionAnswer {
                    question: "What would you like\nto discuss?".into(),
                    answer: "The holodeck.\nAgain.".into(),
                },
                QuestionAnswer {
                    question: "Anything else?".into(),
                    answer: "  ".into(),
                },
            ],
        }];
        let md = join(&render_markdown(&event));
        let section = md
            .split_once("## Booking answers\n\n")
            .expect("an answers section")
            .1;
        assert!(section.starts_with("### [Reginald Barclay]("), "{section}");
        assert!(
            section.contains("**What would you like to discuss?**\n\nThe holodeck.<br>Again.\n"),
            "{section}"
        );
        assert!(section.contains("**Anything else?**\n\n—\n"), "{section}");

        // The preview is the body's first 240 characters; leave out what
        // would come before the answers.
        event.start = None;
        event.location = None;
        event.description = None;
        let mut problems = Vec::new();
        let row = build_datalib_node(
            &profile(),
            &event,
            "tng_calendar",
            None,
            &own_node(&event, "tng_calendar"),
            &mut problems,
        )
        .expect("valid row");
        assert!(
            row.preview
                .contains("What would you like to discuss?: The holodeck."),
            "{}",
            row.preview
        );
    }

    #[test]
    fn a_series_and_its_changed_occurrence_link_both_ways() {
        let out = edges(&series());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].dst_document_uuid, MOVED);
        assert_eq!(out[0].label.as_deref(), Some("Changed: Thu 12 Mar 2026"));
        let moved = base(
            MOVED,
            EventShape::Occurrence {
                series: Some(SeriesRef {
                    uuid: SERIES.into(),
                    title: Some("Senior staff briefing".into()),
                }),
                original_start: la("20260312T090000"),
            },
        );
        let back = edges(&moved);
        assert_eq!(back[0].dst_document_uuid, SERIES);
        assert_eq!(
            back[0].label.as_deref(),
            Some("Series: Senior staff briefing")
        );
        let md = join(&render_markdown(&moved));
        assert!(
            md.contains(
                "| Occurrence of | Senior staff briefing, originally <time datetime=\"2026-03-12T09:00:00-07:00\""
            ),
            "{md}"
        );
    }

    #[test]
    fn an_unknown_zone_nulls_the_start_and_says_why() {
        let mut e = series();
        e.start = EventTime::from_ical("20260105T090000", Some("Customized Time Zone"));
        let mut problems = Vec::new();
        assert_eq!(
            resolve_start(&e, "tng_calendar", &profile(), &mut problems),
            None
        );
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].reason, Reason::CoercionFailed);
    }

    /// A sink that returns an error for a document fails the render.
    #[test]
    fn a_sink_that_refuses_fails_the_render() {
        let mut refuse = |_: RenderedDocument| -> Result<()> { anyhow::bail!("no room") };
        let err = render_all(
            &profile(),
            &[series()],
            "tng_calendar",
            &Progress::default(),
            &mut refuse,
        )
        .expect_err("a refused document fails the render");
        assert!(format!("{err:#}").contains("no room"), "{err:#}");
    }
}
