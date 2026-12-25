//! An event as a node keeps it, and the page and search text it is drawn
//! as when it is read. Every calendar service's record becomes one of
//! these, so nothing here knows which it came from.

mod rrule;
mod types;
mod when;

pub use types::{Attendee, Event, EventLink, GuestAnswers, Person, QuestionAnswer};
pub use when::{fixed_offset, in_zone, EventTime, Unresolved, Zone};

use datalib_handle::Handle;
use serde::{Deserialize, Serialize};

use crate::blocks::{self, bullets, chip, lines, link, name, text, Block, Inline};
use crate::title::Title;

/// An event, and what records other than its own say of it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventPage {
    pub event: Event,
    /// The name of the calendar it sits in, and the zone a floating time
    /// on it is in, where known.
    pub calendar: String,
    pub time_zone: Option<String>,
    /// The series it is an occurrence of; none where its calendar does not
    /// hold it: an invitation to one date of someone else's.
    pub series: Option<Series>,
    /// The occurrences of it that were changed, by the start they had.
    pub changed: Vec<Changed>,
    /// The starts of those that were cancelled by a record of their own.
    pub cancelled: Vec<EventTime>,
    /// The names of the other calendars whose copy says something else.
    pub differs_on: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Series {
    pub uuid: String,
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Changed {
    /// Its own node's.
    pub uuid: String,
    pub was: EventTime,
    pub now: Option<EventTime>,
    pub title: Option<String>,
}

impl EventPage {
    pub fn zone(&self) -> Option<&str> {
        self.time_zone.as_deref()
    }

    /// An occurrence with no title of its own goes by its series'.
    pub fn title(&self) -> &str {
        let series = self.series.as_ref().and_then(|s| s.title.as_deref());
        let own = self.event.title.as_deref();
        own.or(series).unwrap_or("(untitled event)")
    }

    pub fn when(&self) -> Option<Vec<Inline>> {
        let start = self.event.start.as_ref()?;
        Some(range(start, self.event.end.as_ref(), self.zone()))
    }

    /// How it repeats, in words: a line for each rule.
    pub fn repeats(&self) -> Vec<String> {
        let start = self.event.start.as_ref();
        let tz = start.and_then(EventTime::zone_name).or(self.zone());
        let rules = self.event.rules.iter();
        rules.map(|r| rrule::describe(r, tz)).collect()
    }

    /// The dates its rule gives and it no longer has.
    fn no_longer(&self) -> Vec<&EventTime> {
        let mut out: Vec<&EventTime> = self.event.exdates.iter().chain(&self.cancelled).collect();
        out.sort_by_key(|t| t.key(self.zone()));
        out.dedup_by_key(|t| t.key(self.zone()));
        out
    }

    /// What the page of the node `uuid` says.
    pub fn blocks(&self, uuid: Option<&str>) -> Vec<Block> {
        let event = &self.event;
        let title = Title {
            suffix: None,
            text: self.title(),
            document_uuid: uuid,
            source_url: event.source_url.as_deref(),
        };
        let zone = self.zone();
        let heading = |level, s: &str| Block::Heading(level, vec![text(s)]);
        let mut says = vec![title.block(), self.facts()];

        if !event.attendees.is_empty() {
            let mut rows = vec![vec![vec![text("Who")], vec![text("Response")]]];
            rows.extend(event.attendees.iter().map(|a| {
                let mut who = person(&a.person);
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
                let who = person(&g.person);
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
            let moved = self.changed.iter().map(|o| {
                let now = o.now.as_ref().map(|t| time(t, zone));
                let now = now.unwrap_or_else(|| text("no start"));
                let mut line = vec![time(&o.was, zone), text(" → "), now];
                let title = o.title.as_deref();
                if let Some(t) = title.filter(|_| title != event.title.as_deref()) {
                    line.extend([text(" — "), name(t)]);
                }
                line
            });
            let days = |ts: Vec<&EventTime>| ts.into_iter().map(|t| vec![time(t, zone)]).collect();
            for (what, list) in [
                ("Changed:", moved.collect::<Vec<_>>()),
                ("Cancelled:", days(self.no_longer())),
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

        says
    }

    /// The table of what, when and where at the top of the page.
    fn facts(&self) -> Block {
        let event = &self.event;
        let mut facts: Vec<(&str, Vec<Inline>)> = Vec::new();
        facts.extend(self.when().map(|w| ("When", w)));
        facts.extend(
            self.repeats()
                .into_iter()
                .map(|r| ("Repeats", vec![text(r)])),
        );
        if let Some(was) = &event.original_start {
            let of = match &self.series {
                Some(s) => s.title.as_deref().unwrap_or("a series"),
                None => "a series that is not on this calendar",
            };
            let was = time(was, self.zone());
            facts.push(("Occurrence of", vec![name(of), text(", originally "), was]));
        }
        facts.extend(event.location.as_ref().map(|l| ("Where", vec![name(l)])));
        facts.push(("Calendar", vec![name(&self.calendar)]));
        facts.extend(self.differs_on.iter().map(|calendar| {
            let on = vec![name(calendar), text(", whose copy differs")];
            ("Also on", on)
        }));
        if let Some(s) = event.status.as_deref().filter(|s| *s != "confirmed") {
            facts.push(("Status", vec![text(capitalize(s))]));
        }
        if event.busy == Some(false) {
            facts.push(("Shows as", vec![text("Free")]));
        }
        if let Some(o) = event.organizer.as_ref().filter(|o| o.label().is_some()) {
            facts.push(("Organizer", person(o)));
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

/// A person on the page: a chip where the invite gives an address
/// (docs/dev/chips.md), the name as text where it does not.
fn person(p: &Person) -> Vec<Inline> {
    vec![match p.email.as_deref().and_then(Handle::email) {
        Some(h) => chip(p.name.as_deref().unwrap_or(""), &h),
        None => p.line().map_or_else(|| text("(unnamed)"), name),
    }]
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
pub fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// A guest's own answer is expected to differ between two calendars'
    /// copies of an event; what the event is, is not.
    #[test]
    fn copies_agree_on_what_the_event_is() {
        let event = Event {
            title: Some("Poker".into()),
            attendees: vec![Attendee::default()],
            ..Event::default()
        };
        let mut copy = event.clone();
        copy.attendees[0].response = Some("declined".into());
        assert!(event.agrees_with(&copy));
        copy.title = Some("Cards".into());
        assert!(!event.agrees_with(&copy));
    }

    /// The event is stored as JSON: every way to say a time comes back as
    /// it was.
    #[test]
    fn an_event_comes_back_from_json_as_it_was() {
        let google = EventTime::from_google(None, Some("2026-01-05T09:00:00-08:00"), None);
        let times = [
            EventTime::from_ical("20260105", None),
            EventTime::from_ical("20260105T090000Z", None),
            EventTime::from_ical("20260105T090000", None),
            google,
        ];
        let times: Vec<EventTime> = times.into_iter().flatten().collect();
        assert_eq!(times.len(), 4);
        let page = EventPage {
            cancelled: times.clone(),
            event: Event {
                title: Some("Senior staff briefing".into()),
                rdates: times,
                ..Event::default()
            },
            ..EventPage::default()
        };
        let json = serde_json::to_string(&page).unwrap();
        assert_eq!(serde_json::from_str::<EventPage>(&json).unwrap(), page);
    }

    /// An event with something in every part of its page.
    fn briefing() -> EventPage {
        let at = |v| EventTime::from_ical(v, Some("America/Los_Angeles"));
        let person = |name: &str, email: &str| Person {
            name: Some(name.into()),
            email: Some(email.into()),
        };
        let some = |s: &str| Some(s.to_string());
        EventPage {
            event: Event {
                id: "staff".into(),
                rules: vec!["FREQ=WEEKLY;BYDAY=MO".into()],
                exdates: at("20260209T090000").into_iter().collect(),
                title: some("Senior staff briefing"),
                start: at("20260105T090000"),
                end: at("20260105T100000"),
                status: some("tentative"),
                busy: Some(false),
                location: some("Observation lounge"),
                description: some("Ship's status."),
                organizer: Some(person("Jean-Luc Picard", "picard@enterprise.test")),
                attendees: vec![Attendee {
                    person: person("Deanna Troi", "troi@enterprise.test"),
                    response: some("accepted"),
                    ..Attendee::default()
                }],
                links: vec![EventLink {
                    label: "Join".into(),
                    url: "https://enterprise.test/join".into(),
                }],
                answers: vec![GuestAnswers {
                    person: person("Reginald Barclay", "barclay@enterprise.test"),
                    answers: vec![QuestionAnswer {
                        question: "Topic?".into(),
                        answer: "The holodeck.".into(),
                    }],
                }],
                ..Event::default()
            },
            calendar: "Bridge".into(),
            changed: vec![Changed {
                uuid: "22222222-2222-8222-8222-222222222222".into(),
                was: EventTime::from_ical("20260112", None).unwrap(),
                now: None,
                title: some("Borg incursion"),
            }],
            differs_on: vec!["Engineering".into()],
            ..EventPage::default()
        }
    }

    /// An event's words are drawn when the index reads it, so nothing in
    /// the store says that the drawing changed.
    #[test]
    fn the_words_drawn_are_this_index_versions() {
        const DRAWN: (u32, &str) = (
            14,
            "b2a641b5f3f8b1da071c3135d0e00150a9514f695ece0c0fc9743765cfbfb94c",
        );
        let words = blocks::structured_words(&briefing().blocks(Some("staff"))).text;
        let hash = blake3::hash(words.as_bytes()).to_hex().to_string();
        assert_eq!(
            (
                datalib_search_index::text::INDEX_TEXT_VERSION,
                hash.as_str()
            ),
            DRAWN,
            "an event's index text changed: raise INDEX_TEXT_VERSION, which \
             draws it again, and pin both here. It now draws:\n{words}"
        );
    }

    /// A store holds events in the shape its build wrote.
    #[test]
    fn the_stored_shape_is_pinned() {
        const STORED: &str = "bde3e39a0dad9338acb482146271fca35d2f86f7d8fe26f9a5e1c2073c72f110";
        let json = serde_json::to_string(&briefing()).unwrap();
        assert_eq!(
            blake3::hash(json.as_bytes()).to_hex().as_str(),
            STORED,
            "events are stored in another shape: bump the RENDER_VERSION of each \
             source that writes them (calendar_render), and pin it here:\n{json}"
        );
    }
}
