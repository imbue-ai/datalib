//! An event's node: its row, its page's facts, and its links to its
//! series, to its changed occurrences and to the calendars it is on.

use anyhow::{Context, Result};
use datalib_etl_render::blocks::{self, Block};
use datalib_etl_render::event::{one_line, Attendee, EventPage, Unresolved};
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::node_parts::{DocumentFacts, NodeParts};
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::section::Section;
use datalib_handle::Handle;
use datalib_id::Identity;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::edges::EdgeRow;
use datalib_schema::node_filings::FilingRow;
use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
use datalib_schema::providers::Provider;
use datalib_schema::row_people::{PersonRole, RowPerson};

use crate::kinds::kind_of;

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

/// An event where it sits in the tree, and the page it opens as.
#[derive(Debug, Clone)]
pub struct EventDocument {
    pub id: Identity,
    pub calendar: Calendar,
    /// The uuids of the other calendars that hold it.
    pub also_on: Vec<String>,
    pub page: EventPage,
}

impl EventDocument {
    /// The document's one node, with all that is stored of it.
    pub fn node(&self, source_id: &str, source_label: &str) -> Result<NodeParts> {
        let uuid = &self.id.uuid;
        let problem = |p| problem_row(source_id, uuid, p);
        let mut problems: Vec<ProblemRow> = self
            .page
            .event
            .problems
            .iter()
            .cloned()
            .map(problem)
            .collect();
        let start = resolve_start(self, source_id, &mut problems);
        let filings = self.also_on.iter();
        let filings = filings.map(|c| FilingRow::new(uuid, uuid, c));
        let front = front(self, start.as_deref());
        let row = datalib_node(self, source_id, source_label, start, &mut problems)
            .with_context(|| format!("event {uuid}: {problems:?}"))?;
        Ok(NodeParts {
            section: Some(Section::event(uuid, self.page.clone()).at(OrderKey::position(0))),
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
    let start = doc.page.event.start.as_ref()?;
    let mut problem = |p| problems.push(problem_row(source_id, &doc.id.uuid, p));
    match start.instant(doc.page.zone()) {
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

/// The document's front matter. The calendar an event is in is the
/// tree's to say.
fn front(doc: &EventDocument, start_instant: Option<&str>) -> Front {
    let mut front = Front::new()
        .plain("document_uuid", &doc.id.uuid)
        .plain("provider", Provider::Calendar)
        .plain("kind", kind_of(&doc.page.event).label())
        .name("name", doc.page.title())
        .text("external_id", &doc.id.natural_key);
    if let Some(s) = start_instant {
        front = front.plain("start", s);
    }
    front
        .text_if("created_at", doc.page.event.created.as_deref())
        .text_if("modified_at", doc.page.event.modified_at.as_deref())
}

fn datalib_node(
    doc: &EventDocument,
    source_id: &str,
    source_label: &str,
    start: Option<String>,
    problems: &mut Vec<ProblemRow>,
) -> Option<DatalibNode> {
    let event = &doc.page.event;
    // What the event is, when and where, and what it says, before the
    // calendar and the guest list, which fill a cell with addresses.
    let mut said: Vec<String> = vec![doc.page.title().to_string()];
    said.extend(
        doc.page
            .when()
            .map(|w| blocks::words(&[Block::Para(w)]).text),
    );
    said.extend(doc.page.repeats());
    said.extend(event.location.clone());
    said.extend(event.description.clone());
    for qa in event.answers.iter().flat_map(|g| &g.answers) {
        said.push(format!("{}: {}", one_line(&qa.question), qa.answer.trim()));
    }
    said.push(doc.calendar.name.clone());
    let people = event.attendees.iter().map(|a| &a.person);
    let people = event.organizer.iter().chain(people);
    said.extend(people.filter_map(|p| p.line()));

    let id = &doc.id;
    // A changed occurrence sits in the calendar beside its series, which
    // it links.
    let own = DataNodeRow::new(&id.uuid, source_id, kind_of(event))
        .named(Some(doc.page.title().to_string()))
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
    let changed = doc.page.changed.iter();
    let changed = changed.map(|o| edge(&o.uuid, format!("Changed: {}", o.was.display_date())));
    let series = doc.page.series.iter().map(|s| {
        let title = s.title.as_deref().unwrap_or("(untitled event)");
        edge(&s.uuid, format!("Series: {title}"))
    });
    changed.chain(series).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_render::event::{
        Changed, Event, EventLink, EventTime, GuestAnswers, Person, QuestionAnswer, Series,
    };
    use datalib_etl_render::section::join;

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
            page: EventPage {
                event,
                calendar: "Bridge".into(),
                time_zone: Some("America/Los_Angeles".into()),
                ..EventPage::default()
            },
            calendar: Calendar {
                id: id(BRIDGE, "calendar", "bridge"),
                name: "Bridge".into(),
                time_zone: Some("America/Los_Angeles".into()),
            },
            also_on: Vec::new(),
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
        let mut doc = document(
            SERIES,
            Event {
                rules: vec!["FREQ=WEEKLY;BYDAY=MO,TH;UNTIL=20261231T170000Z".into()],
                exdates: vec![la("20260209T090000")],
                ..briefing()
            },
        );
        doc.page.changed = vec![Changed {
            uuid: MOVED.into(),
            was: la("20260312T090000"),
            now: moved().start,
            title: moved().title,
        }];
        doc
    }

    fn staff() -> Option<Series> {
        Some(Series {
            uuid: SERIES.into(),
            title: briefing().title,
        })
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
        let event = &mut doc.page.event;
        event.title = Some(MARKUP.into());
        event.location = Some(MARKUP.into());
        event.description = Some(MARKUP.into());
        event.attendees[0].person.name = Some(MARKUP.into());
        event.links = vec![EventLink {
            label: format!("{MARKUP}]"),
            url: "https://e.invalid/join?id=1&pw=<2>".into(),
        }];
        doc.page.changed[0].title = Some(format!("moved: {MARKUP}"));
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
        doc.page.calendar = format!("Bridge {RLO}werC");
        let event = &mut doc.page.event;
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
        doc.page.changed[0].title = Some(format!("moved {RLO}here"));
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
        doc.page.event.attendees.extend([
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
        doc.page.event.answers = vec![GuestAnswers {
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
        doc.page.event.start = None;
        doc.page.event.location = None;
        doc.page.event.description = None;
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
        let mut moved = document(MOVED, moved());
        moved.page.series = staff();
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
        doc.page.event.start =
            EventTime::from_ical("20260105T090000", Some("Customized Time Zone"));
        let node = drawn_as(&doc);
        assert_eq!(node.row.created_at, None);
        let problems = node.problems;
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].reason, Reason::CoercionFailed);
    }

    /// An event two calendars hold is filed under the second, whose copy is
    /// named on the page where it says something else of the event.
    #[test]
    fn another_calendars_copy_is_named_where_it_differs() {
        let mut doc = document(SERIES, briefing());
        doc.also_on = vec![MOVED.into()];
        assert_eq!(drawn_as(&doc).filings[0].under_uuid, MOVED);
        assert!(!page(&doc).contains("Also on"));
        doc.page.differs_on = vec!["Engineering".into()];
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
        doc.page.series = staff();
        let name = drawn_as(&doc).row.name;
        assert_eq!(name.as_deref(), Some("Senior staff briefing"));
    }
}
