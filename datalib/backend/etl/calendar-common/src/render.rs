//! An event's document: its node, what it says, and its links to its
//! series, to its changed occurrences and to the calendars it is on.

use anyhow::{Context, Result};
use datalib_etl_render::blocks::{self, bullets, chip, lines, link, name, text, Block, Inline};
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::node_parts::{DocumentFacts, NodeParts};
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::section::Section;
use datalib_etl_render::title::Title;
use datalib_handle::Handle;
use datalib_id::Identity;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::edges::EdgeRow;
use datalib_schema::node_filings::FilingRow;
use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
use datalib_schema::providers::Provider;
use datalib_schema::row_people::{PersonRole, RowPerson};

use crate::rrule;
use crate::types::{Attendee, Event};
use crate::when::{EventTime, Unresolved};

/// `edges.label` is `VARCHAR(64)`.
const EDGE_LABEL_CHARS: usize = 64;

/// A calendar as its events need it.
#[derive(Debug, Clone)]
pub struct Calendar {
    /// Minted from upstream's id for it, which a rename keeps.
    pub id: Identity,
    pub name: String,
    /// The zone a floating time on it is in, where known.
    pub time_zone: Option<String>,
}

/// An event, and what records other than its own say of it.
#[derive(Debug, Clone)]
pub struct EventDocument {
    pub id: Identity,
    pub event: Event,
    /// The one it sits in.
    pub calendar: Calendar,
    /// The event as each other calendar that holds it has it: it is filed
    /// under those too.
    pub copies: Vec<(Calendar, Event)>,
    /// The series it is an occurrence of, by its uuid; none where its
    /// calendar does not hold it: an invitation to one date of someone
    /// else's.
    pub series: Option<(String, Event)>,
    /// The occurrences of it that were changed, each by the uuid of its
    /// own document, or cancelled, which have none.
    pub occurrences: Vec<(Option<String>, Event)>,
}

impl EventDocument {
    fn zone(&self) -> Option<&str> {
        self.calendar.time_zone.as_deref()
    }

    /// An occurrence with no title of its own goes by its series'.
    fn title(&self) -> &str {
        let series = self.series.as_ref().map(|(_, s)| s);
        let mut titles = [Some(&self.event), series].into_iter().flatten();
        let title = titles.find_map(|e| e.title.as_deref());
        title.unwrap_or("(untitled event)")
    }

    /// Each changed occurrence: its uuid, the start it had, and itself.
    fn changed(&self) -> Vec<(&str, &EventTime, &Event)> {
        let mut out: Vec<_> = self
            .occurrences
            .iter()
            .filter_map(|(uuid, o)| Some((uuid.as_deref()?, o.original_start.as_ref()?, o)))
            .collect();
        out.sort_by_key(|(_, was, _)| was.key(self.zone()));
        out
    }

    /// The dates its rule gives and it no longer has.
    fn cancelled(&self) -> Vec<&EventTime> {
        let gone = self.occurrences.iter().filter(|(uuid, _)| uuid.is_none());
        let gone = gone.filter_map(|(_, o)| o.original_start.as_ref());
        let mut out: Vec<&EventTime> = self.event.exdates.iter().chain(gone).collect();
        out.sort_by_key(|t| t.key(self.zone()));
        out.dedup_by_key(|t| t.key(self.zone()));
        out
    }

    /// The document's one node, with all that is stored of it.
    pub fn node(&self, source_id: &str, source_label: &str) -> Result<NodeParts> {
        let uuid = &self.id.uuid;
        let problem = |p| problem_row(source_id, uuid, p);
        let mut problems: Vec<ProblemRow> =
            self.event.problems.iter().cloned().map(problem).collect();
        let start = resolve_start(self, source_id, &mut problems);
        let filings = self.copies.iter();
        let filings = filings.map(|(c, _)| FilingRow::new(uuid, uuid, &c.id.uuid));
        let front = front(self, start.as_deref());
        let row = datalib_node(self, source_id, source_label, start, &mut problems)
            .with_context(|| format!("event {uuid}: {problems:?}"))?;
        Ok(NodeParts {
            section: Some(says(self).at(OrderKey::position(0))),
            edges: edges(self),
            filings: filings.collect(),
            document: Some(DocumentFacts {
                front,
                ..DocumentFacts::default()
            }),
            problems,
            ..NodeParts::of(row)
        })
    }
}

fn problem_row(source_id: &str, uuid: &str, problem: Problem) -> ProblemRow {
    ProblemRow::new(
        source_id,
        Stage::Parse,
        Scope::Markdown(uuid),
        None,
        Severity::Warning,
        problem,
    )
}

/// The start as the grid's `created_at` and `touched_at`: the instant the
/// event happens, so `before:`/`after:` mean "happening then". `None`, recorded, when
/// the start names a zone nobody knows; a floating time with no
/// calendar zone is read as UTC and that is recorded too.
fn resolve_start(
    doc: &EventDocument,
    source_id: &str,
    problems: &mut Vec<ProblemRow>,
) -> Option<String> {
    let start = doc.event.start.as_ref()?;
    let mut problem = |p| problems.push(problem_row(source_id, &doc.id.uuid, p));
    match start.instant(doc.zone()) {
        Ok(i) => {
            if i.floating_as_utc {
                problem(Problem::lossy(
                    "floating_time_read_as_utc",
                    Some("start".into()),
                    &start.display(),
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
            problem(Problem::field("start", Reason::CoercionFailed, &sample));
            None
        }
    }
}

fn when_line(doc: &EventDocument) -> Option<Vec<Inline>> {
    let start = doc.event.start.as_ref()?;
    Some(range(start, doc.event.end.as_ref(), doc.zone()))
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

fn repeats_lines(doc: &EventDocument) -> Vec<String> {
    let start = doc.event.start.as_ref();
    let tz = start.and_then(EventTime::zone_name).or(doc.zone());
    let rules = doc.event.rules.iter();
    rules.map(|r| rrule::describe(r, tz)).collect()
}

/// The document's front matter. The calendar an event is in is the
/// tree's to say.
fn front(doc: &EventDocument, start_instant: Option<&str>) -> Front {
    let mut front = Front::new()
        .plain("document_uuid", &doc.id.uuid)
        .plain("provider", Provider::Calendar)
        .plain("kind", doc.event.kind().label())
        .name("name", doc.title())
        .text("external_id", &doc.id.natural_key);
    if let Some(s) = start_instant {
        front = front.plain("start", s);
    }
    front
        .text_if("created_at", doc.event.created.as_deref())
        .text_if("modified_at", doc.event.modified_at.as_deref())
}

fn says(doc: &EventDocument) -> Section {
    let event = &doc.event;
    let title = Title {
        suffix: None,
        text: doc.title(),
        document_uuid: Some(&doc.id.uuid),
        source_url: event.source_url.as_deref(),
    };
    let zone = doc.zone();
    let heading = |level, s: &str| Block::Heading(level, vec![text(s)]);
    let mut says = vec![title.block(), facts(doc)];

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

    if event.repeats() {
        says.push(heading(2, "Occurrences"));
        for r in &event.rules {
            let rule = Inline::Code(format!("RRULE:{r}"));
            says.push(Block::Para(vec![text("Rule: "), rule]));
        }
        let moved = doc.changed().into_iter().map(|(_, was, o)| {
            let now = o.start.as_ref().map(|t| time(t, zone));
            let now = now.unwrap_or_else(|| text("no start"));
            let mut line = vec![time(was, zone), text(" → "), now];
            let title = o.title.as_deref();
            if let Some(t) = title.filter(|_| title != event.title.as_deref()) {
                line.extend([text(" — "), name(t)]);
            }
            line
        });
        let days = |ts: Vec<&EventTime>| ts.into_iter().map(|t| vec![time(t, zone)]).collect();
        for (what, list) in [
            ("Changed:", moved.collect::<Vec<_>>()),
            ("Cancelled:", days(doc.cancelled())),
            ("Added dates:", days(event.rdates.iter().collect())),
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

    Section::says(Some(&doc.id.uuid), says)
}

/// The table of what, when and where at the top of the page.
fn facts(doc: &EventDocument) -> Block {
    let event = &doc.event;
    let mut facts: Vec<(&str, Vec<Inline>)> = Vec::new();
    facts.extend(when_line(doc).map(|w| ("When", w)));
    facts.extend(
        repeats_lines(doc)
            .into_iter()
            .map(|r| ("Repeats", vec![text(r)])),
    );
    if let Some(was) = &event.original_start {
        let of = match &doc.series {
            Some((_, s)) => s.title.as_deref().unwrap_or("a series"),
            None => "a series that is not on this calendar",
        };
        let was = time(was, doc.zone());
        facts.push(("Occurrence of", vec![name(of), text(", originally "), was]));
    }
    facts.extend(event.location.as_ref().map(|l| ("Where", vec![name(l)])));
    facts.push(("Calendar", vec![name(&doc.calendar.name)]));
    let differ = doc.copies.iter().filter(|(_, e)| !event.agrees_with(e));
    facts.extend(differ.map(|(c, _)| {
        let on = vec![name(&c.name), text(", whose copy differs")];
        ("Also on", on)
    }));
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

fn datalib_node(
    doc: &EventDocument,
    source_id: &str,
    source_label: &str,
    start: Option<String>,
    problems: &mut Vec<ProblemRow>,
) -> Option<DatalibNode> {
    let event = &doc.event;
    // What the event is, when and where, and what it says, before the
    // calendar and the guest list, which fill a cell with addresses.
    let mut said: Vec<String> = vec![doc.title().to_string()];
    said.extend(when_line(doc).map(|w| blocks::words(&[Block::Para(w)]).text));
    said.extend(repeats_lines(doc));
    said.extend(event.location.clone());
    said.extend(event.description.clone());
    for qa in event.answers.iter().flat_map(|g| &g.answers) {
        said.push(format!("{}: {}", one_line(&qa.question), qa.answer.trim()));
    }
    said.push(doc.calendar.name.clone());
    let people = event.attendees.iter().map(|a| &a.person);
    let people = event.organizer.iter().chain(people);
    said.extend(people.filter_map(|p| person_line(p.name.as_deref(), p.email.as_deref())));

    let id = &doc.id;
    // A changed occurrence sits in the calendar beside its series, which
    // it links.
    let own = DataNodeRow::new(&id.uuid, source_id, event.kind())
        .named(Some(doc.title().to_string()))
        .upstream(id.entity_kind, id.natural_key.clone(), None)
        .under(&Lineage::top().below(&calendar_node(source_id, &doc.calendar, None)));
    let organizer = event.organizer.as_ref();
    let handle = organizer.and_then(|o| o.email.as_deref());
    let handle = handle.and_then(Handle::email);
    let mut row = DatalibNode::builder()
        .node(&own)
        .provider(Provider::Calendar)
        .source_label(source_label.to_string())
        .is_document(true)
        .item_count(Some(1))
        // Left alone, `touched_at` is the start too: an event is active
        // when it happens, so `after:` and newest-first place it there.
        .created_at(start)
        // The grid orders a document's stamps created-then-modified, and
        // an event is nearly always last edited before it happens. The
        // edit stamp is on the page; the row carries only when it happens.
        .modified_at(None)
        .author(organizer.and_then(|o| o.label()).map(str::to_string))
        .author_handle(handle.map(|h| h.as_str().to_string()))
        .words(said.join("\n"))
        .source_url(event.source_url.clone())
        .document_uuid(Some(id.uuid.clone()))
        .build_or_record(source_id, &id.uuid, problems)?;
    row.source_id = Some(source_id.to_string());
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

/// A calendar, a place. A source emits each of its calendars once, and an
/// event only says it sits there.
pub fn calendar_node(source_id: &str, calendar: &Calendar, account: Option<String>) -> DataNodeRow {
    let id = &calendar.id;
    DataNodeRow::new(&id.uuid, source_id, crate::kinds::CALENDAR)
        .named(Some(calendar.name.clone()))
        .upstream(id.entity_kind, id.natural_key.clone(), account)
        .place()
}

/// A series points at each of its changed occurrences, and an occurrence
/// back at its series, so either opens the other.
fn edges(doc: &EventDocument) -> Vec<EdgeRow> {
    let src = &doc.id.uuid;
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
    let changed = doc.changed().into_iter();
    let changed = changed.map(|(o, was, _)| edge(o, format!("Changed: {}", was.display_date())));
    let series = doc.series.iter().map(|(uuid, s)| {
        let title = s.title.as_deref().unwrap_or("(untitled event)");
        edge(uuid, format!("Series: {title}"))
    });
    changed.chain(series).collect()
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
    use super::*;
    use crate::types::{EventLink, GuestAnswers, Person, QuestionAnswer};
    use datalib_etl_render::section::join;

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

    const SERIES: &str = "11111111-1111-8111-8111-111111111111";
    const MOVED: &str = "22222222-2222-8222-8222-222222222222";
    const BRIDGE: &str = "33333333-3333-8333-8333-333333333333";

    fn la(v: &str) -> EventTime {
        EventTime::from_ical(v, Some("America/Los_Angeles")).unwrap()
    }

    fn id(uuid: &str, entity_kind: &'static str, natural_key: &str) -> Identity {
        Identity {
            uuid: uuid.into(),
            natural_key: natural_key.into(),
            entity_kind,
            at: None,
        }
    }

    fn person(name: Option<&str>, email: Option<&str>) -> Person {
        Person {
            name: name.map(String::from),
            email: email.map(String::from),
        }
    }

    fn document(uuid: &str, event: Event) -> EventDocument {
        EventDocument {
            id: id(uuid, "event", "staff"),
            event,
            calendar: Calendar {
                id: id(BRIDGE, "calendar", "bridge"),
                name: "Bridge".into(),
                time_zone: Some("America/Los_Angeles".into()),
            },
            copies: Vec::new(),
            series: None,
            occurrences: Vec::new(),
        }
    }

    fn briefing() -> Event {
        Event {
            title: Some("Senior staff briefing".into()),
            start: Some(la("20260105T090000")),
            end: Some(la("20260105T100000")),
            status: Some("confirmed".into()),
            busy: Some(true),
            location: Some("Observation lounge".into()),
            description: Some("Ship's status.\n# not a heading\n<b>not bold</b>".into()),
            organizer: Some(person(
                Some("Jean-Luc Picard"),
                Some("picard@enterprise.test"),
            )),
            attendees: vec![Attendee {
                person: person(Some("Deanna Troi"), Some("troi@enterprise.test")),
                response: Some("tentative".into()),
                ..Attendee::default()
            }],
            modified_at: Some("2026-09-02T16:00:00+00:00".into()),
            ..Event::default()
        }
    }

    fn moved() -> Event {
        Event {
            series: Some("staff".into()),
            original_start: Some(la("20260312T090000")),
            start: Some(la("20260312T110000")),
            title: Some("Senior staff briefing — Borg incursion".into()),
            ..Event::default()
        }
    }

    fn series() -> EventDocument {
        let event = Event {
            rules: vec!["FREQ=WEEKLY;BYDAY=MO,TH;UNTIL=20261231T170000Z".into()],
            exdates: vec![la("20260209T090000")],
            ..briefing()
        };
        EventDocument {
            occurrences: vec![(Some(MOVED.into()), moved())],
            ..document(SERIES, event)
        }
    }

    fn drawn_as(doc: &EventDocument) -> NodeParts {
        doc.node("tng_calendar", "Fastmail Calendar").unwrap()
    }

    fn page(doc: &EventDocument) -> String {
        join(drawn_as(doc).section.as_slice())
    }

    /// An event is a document inside its calendar, a place keyed by
    /// upstream's id for it; the series link stays a link, not a reply.
    #[test]
    fn an_event_sits_in_its_calendar() {
        let node = drawn_as(&series());
        let row = &node.row;
        assert_eq!(row.uuid, SERIES);
        assert!(!row.is_place);
        assert_eq!(row.upstream_id.as_deref(), Some("staff"));
        assert_eq!(row.parent_uuid.as_deref(), Some(BRIDGE));
        assert_eq!(row.place_uuid.as_deref(), Some(BRIDGE));
        assert!(node
            .edges
            .iter()
            .all(|e| e.kind == datalib_schema::edges::EdgeKind::Link.as_i64()));
    }

    /// Everything an invite carries is text: the title, the place, a
    /// guest's name, a link's label, the zone a changed time is in.
    #[test]
    fn an_event_in_markup_renders_escaped() {
        const MARKUP: &str = "<script>x</script> & co";
        let mut doc = series();
        let event = &mut doc.event;
        event.title = Some(MARKUP.into());
        event.location = Some(MARKUP.into());
        event.description = Some(MARKUP.into());
        event.attendees[0].person.name = Some(MARKUP.into());
        event.links = vec![EventLink {
            label: format!("{MARKUP}]"),
            url: "https://e.invalid/join?id=1&pw=<2>".into(),
        }];
        doc.occurrences[0].1.title = Some(format!("moved: {MARKUP}"));
        let body = page(&doc);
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
        let mut doc = series();
        doc.calendar.name = format!("Bridge {RLO}werC");
        let event = &mut doc.event;
        event.title = Some(format!("Orders {RLO}exe.live"));
        event.location = Some(format!("Ten {RLO}Forward"));
        event.description = Some(format!("Agenda {RLO}evil"));
        event.organizer.as_mut().unwrap().name = Some(format!("Jean-Luc {RLO}Picard"));
        event.attendees.push(Attendee {
            person: person(Some(&format!("Q{RLO}")), None),
            ..Attendee::default()
        });
        event.links = vec![EventLink {
            label: format!("Join {RLO}call"),
            url: "https://e.invalid/join".into(),
        }];
        doc.occurrences[0].1.title = Some(format!("moved {RLO}here"));
        let body = page(&doc);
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
        let md = page(&series());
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
        let node = drawn_as(&series());
        assert!(node.problems.is_empty(), "{:?}", node.problems);
        let row = node.row;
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
        let mut doc = series();
        let guest = |name, email, resource| Attendee {
            person: person(name, email),
            response: Some("declined".into()),
            resource,
            ..Attendee::default()
        };
        doc.event.attendees.extend([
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
        let row = drawn_as(&doc).row;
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
        let mut doc = document(SERIES, briefing());
        doc.event.answers = vec![GuestAnswers {
            person: person(Some("Reginald Barclay"), Some("barclay@enterprise.test")),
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
        let md = page(&doc);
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
        doc.event.start = None;
        doc.event.location = None;
        doc.event.description = None;
        let row = drawn_as(&doc).row;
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
        let moved = EventDocument {
            series: Some((SERIES.into(), briefing())),
            ..document(MOVED, moved())
        };
        let back = edges(&moved);
        assert_eq!(back[0].dst_document_uuid, SERIES);
        assert_eq!(
            back[0].label.as_deref(),
            Some("Series: Senior staff briefing")
        );
        let md = page(&moved);
        assert!(
            md.contains(
                "| Occurrence of | Senior staff briefing, originally <time datetime=\"2026-03-12T09:00:00-07:00\""
            ),
            "{md}"
        );
    }

    #[test]
    fn an_unknown_zone_nulls_the_start_and_says_why() {
        let mut doc = series();
        doc.event.start = EventTime::from_ical("20260105T090000", Some("Customized Time Zone"));
        let node = drawn_as(&doc);
        assert_eq!(node.row.created_at, None);
        let problems = node.problems;
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].reason, Reason::CoercionFailed);
    }

    /// An event two calendars hold is filed under the second, whose copy is
    /// named on the page just when it says something else of the event: a
    /// guest's own answer is expected to differ.
    #[test]
    fn another_calendars_copy_is_named_where_it_differs() {
        let mut doc = document(SERIES, briefing());
        let engineering = Calendar {
            id: id(MOVED, "calendar", "engineering"),
            name: "Engineering".into(),
            time_zone: None,
        };
        let mut copy = briefing();
        copy.attendees[0].response = Some("declined".into());
        doc.copies = vec![(engineering, copy)];
        assert_eq!(drawn_as(&doc).filings[0].under_uuid, MOVED);
        assert!(!page(&doc).contains("Also on"));
        doc.copies[0].1.title = Some("Rescheduled".into());
        let md = page(&doc);
        assert!(
            md.contains("| Also on | Engineering, whose copy differs |"),
            "{md}"
        );
    }

    /// An occurrence nobody retitled goes by its series' title.
    #[test]
    fn an_untitled_occurrence_goes_by_its_series_title() {
        let mut doc = document(
            MOVED,
            Event {
                title: None,
                ..moved()
            },
        );
        assert_eq!(drawn_as(&doc).row.name.as_deref(), Some("(untitled event)"));
        doc.series = Some((SERIES.into(), briefing()));
        let name = drawn_as(&doc).row.name;
        assert_eq!(name.as_deref(), Some("Senior staff briefing"));
    }

    /// The event is stored as JSON between the step that reads it and the
    /// one that draws it: every way to say a time comes back as it was.
    #[test]
    fn an_event_comes_back_from_json_as_it_was() {
        let google = EventTime::from_google(None, Some("2026-01-05T09:00:00-08:00"), None);
        let times = [
            EventTime::from_ical("20260105", None),
            EventTime::from_ical("20260105T090000Z", None),
            EventTime::from_ical("20260105T090000", None),
            google,
        ];
        let event = Event {
            rdates: times.into_iter().flatten().collect(),
            ..briefing()
        };
        let json = serde_json::to_string(&event).unwrap();
        assert_eq!(serde_json::from_str::<Event>(&json).unwrap(), event);
    }
}
