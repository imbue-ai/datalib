//! One iCalendar object, a CalDAV resource or one `UID` of an `.ics`
//! file, into events. The object holds the event, or a series and its
//! changed and cancelled occurrences (`VEVENT`s sharing the `UID`, each
//! with a `RECURRENCE-ID`).

use datalib_etl_calendar::ical::{self, Component, Property};
use datalib_etl_render::event::{Attendee, Event, EventLink, EventTime, Person};
use datalib_id::composite_key;
use datalib_schema::problems::{Problem, Reason};

use crate::html;

/// The events of an object: the first `VEVENT` that is no occurrence, and
/// each that is.
pub fn vevents(ics: &str) -> Vec<Component> {
    let mut own = false;
    let calendars = ical::parse(ics);
    let vevents = calendars.iter().flat_map(|c| c.children_named("VEVENT"));
    vevents
        .filter(|v| v.prop("RECURRENCE-ID").is_some() || !std::mem::replace(&mut own, true))
        .cloned()
        .collect()
}

/// The event `v` is, of the object `uid`; none for an occurrence whose
/// `RECURRENCE-ID` will not read. `zone` is the calendar's: the same
/// occurrence is one id however its `RECURRENCE-ID` is written.
pub fn event(uid: &str, v: &Component, zone: Option<&str>) -> Option<Event> {
    let original_start = match v.prop("RECURRENCE-ID") {
        Some(p) => Some(time_of(p)?),
        None => None,
    };
    let start = v.prop("DTSTART").and_then(time_of);
    let unread = v.prop("DTSTART").filter(|_| start.is_none());
    let unread = unread.map(|p| Problem::field("DTSTART", Reason::CoercionFailed, &p.value));
    let end = v.prop("DTEND").and_then(time_of);
    let end = end.or_else(|| end_from_duration(start.as_ref(), v.prop("DURATION")?));
    let description = v.text("DESCRIPTION").map(|d| match html::holds_html(&d) {
        true => html::html_to_text(&d),
        false => d,
    });
    let transparent = |p: &Property| p.value.trim().eq_ignore_ascii_case("TRANSPARENT");
    let stamp = |p: &Property| datalib_time::coerce_record_stamp(p.value.trim());
    Some(Event {
        id: match &original_start {
            Some(t) => composite_key(&[uid, &t.key(zone)]),
            None => uid.to_string(),
        },
        series: original_start.is_some().then(|| uid.to_string()),
        original_start,
        rules: v.props_named("RRULE").map(|p| p.value.clone()).collect(),
        rdates: times_in(v, "RDATE"),
        exdates: times_in(v, "EXDATE"),
        title: v.text("SUMMARY"),
        start,
        end,
        status: v
            .prop("STATUS")
            .map(|s| s.value.trim().to_ascii_lowercase()),
        busy: v.prop("TRANSP").map(|p| !transparent(p)),
        location: v.text("LOCATION"),
        description: description.filter(|d| !d.trim().is_empty()),
        organizer: v.prop("ORGANIZER").map(person),
        attendees: v.props_named("ATTENDEE").map(attendee).collect(),
        links: links(v),
        answers: Vec::new(),
        source_url: None,
        created: v.prop("CREATED").and_then(stamp),
        modified_at: v
            .prop("LAST-MODIFIED")
            .or_else(|| v.prop("DTSTAMP"))
            .and_then(stamp),
        problems: unread.into_iter().collect(),
    })
}

fn time_of(p: &Property) -> Option<EventTime> {
    EventTime::from_ical(&p.value, p.param("TZID"))
}

/// Every time in a list-valued property (`EXDATE`, `RDATE`), which may
/// repeat and may hold several values; a `PERIOD` is not a start.
fn times_in(v: &Component, name: &str) -> Vec<EventTime> {
    v.props_named(name)
        .filter(|p| {
            !p.param("VALUE")
                .is_some_and(|t| t.eq_ignore_ascii_case("PERIOD"))
        })
        .flat_map(|p| {
            p.value
                .split(',')
                .filter_map(|one| EventTime::from_ical(one, p.param("TZID")))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// `DTSTART` plus an RFC 5545 duration (`PT1H30M`, `P1D`, `P2W`).
fn end_from_duration(start: Option<&EventTime>, dur: &Property) -> Option<EventTime> {
    let d = dur.value.trim();
    let (neg, d) = match d.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, d.strip_prefix('+').unwrap_or(d)),
    };
    let d = d.strip_prefix('P')?;
    let (date_part, time_part) = d.split_once('T').unwrap_or((d, ""));
    let mut secs: i64 = 0;
    let mut take = |part: &str, units: &[(char, i64)]| -> Option<()> {
        let mut n = String::new();
        for c in part.chars() {
            if c.is_ascii_digit() {
                n.push(c);
            } else {
                let mult = units.iter().find(|(u, _)| *u == c)?.1;
                secs += n.parse::<i64>().ok()? * mult;
                n.clear();
            }
        }
        n.is_empty().then_some(())
    };
    take(date_part, &[('W', 604_800), ('D', 86_400)])?;
    take(time_part, &[('H', 3_600), ('M', 60), ('S', 1)])?;
    let delta = jiff::SignedDuration::from_secs(if neg { -secs } else { secs });
    match start? {
        EventTime::Date(day) => Some(EventTime::Date(day.checked_add(delta).ok()?)),
        EventTime::At { local, zone } => Some(EventTime::At {
            local: local.checked_add(delta).ok()?,
            zone: zone.clone(),
        }),
    }
}

fn person(p: &Property) -> Person {
    let email = p
        .value
        .trim()
        .strip_prefix("mailto:")
        .or_else(|| p.value.trim().strip_prefix("MAILTO:"))
        .map(str::to_string)
        .filter(|e| !e.is_empty());
    Person {
        name: p.param("CN").map(str::to_string).filter(|n| !n.is_empty()),
        email,
    }
}

fn attendee(p: &Property) -> Attendee {
    Attendee {
        person: person(p),
        response: p.param("PARTSTAT").map(str::to_ascii_lowercase),
        optional: p.param("ROLE").is_some_and(|r| {
            r.eq_ignore_ascii_case("OPT-PARTICIPANT") || r.eq_ignore_ascii_case("NON-PARTICIPANT")
        }),
        resource: p
            .param("CUTYPE")
            .is_some_and(|c| c.eq_ignore_ascii_case("ROOM") || c.eq_ignore_ascii_case("RESOURCE")),
    }
}

/// Attachments by link, the event's `URL`, and a video call where the
/// event names one (RFC 7986 `CONFERENCE`, Google's export extension).
/// An attachment inlined as binary is not a link.
fn links(v: &Component) -> Vec<EventLink> {
    let is_url = |s: &str| s.starts_with("https://") || s.starts_with("http://");
    let mut out = Vec::new();
    for p in v
        .props_named("CONFERENCE")
        .chain(v.props_named("X-GOOGLE-CONFERENCE"))
    {
        if is_url(p.value.trim()) {
            out.push(EventLink {
                label: p.param("LABEL").unwrap_or("Video call").to_string(),
                url: p.value.trim().to_string(),
            });
        }
    }
    for p in v.props_named("URL") {
        if is_url(p.value.trim()) {
            out.push(EventLink {
                label: "Link".into(),
                url: p.value.trim().to_string(),
            });
        }
    }
    for p in v.props_named("ATTACH") {
        if is_url(p.value.trim()) {
            out.push(EventLink {
                label: p
                    .param("FILENAME")
                    .or_else(|| p.param("X-FILENAME"))
                    .unwrap_or("Attachment")
                    .to_string(),
                url: p.value.trim().to_string(),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_calendar_common::kinds;

    const LA: Option<&str> = Some("America/Los_Angeles");

    fn read(ics: &str) -> Vec<Event> {
        let vevents = vevents(ics);
        vevents
            .iter()
            .filter_map(|v| event("staff", v, LA))
            .collect()
    }

    const SERIES: &str = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:staff\r\nSUMMARY:Briefing\r\nDTSTART;TZID=America/Los_Angeles:20260105T090000\r\nDURATION:PT1H30M\r\nRRULE:FREQ=WEEKLY;BYDAY=MO\r\nEXDATE;TZID=America/Los_Angeles:20260119T090000,20260126T090000\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:staff\r\nRECURRENCE-ID:20260209T170000Z\r\nSUMMARY:Briefing (moved)\r\nDTSTART;TZID=America/Los_Angeles:20260209T110000\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:staff\r\nRECURRENCE-ID;TZID=America/Los_Angeles:20260216T090000\r\nSTATUS:CANCELLED\r\nDTSTART;TZID=America/Los_Angeles:20260216T090000\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    #[test]
    fn an_object_is_its_series_and_each_occurrence_it_says_something_of() {
        let events = read(SERIES);
        let [series, moved, cancelled] = events.as_slice() else {
            panic!("{events:?}");
        };
        assert_eq!(kinds::kind_of(series), kinds::RECURRING_EVENT);
        assert_eq!(series.exdates.len(), 2, "both in one property");
        assert_eq!(series.end, EventTime::from_ical("20260105T103000", LA));
        assert_eq!(kinds::kind_of(moved), kinds::CHANGED_OCCURRENCE);
        assert_eq!(moved.series.as_ref(), Some(&series.id));
        let was = moved.original_start.as_ref().unwrap();
        assert_eq!(was.key(None), "20260209T170000Z");
        assert!(cancelled.is_cancelled() && cancelled.series.is_some());
    }

    /// A `RECURRENCE-ID` written in UTC and one written in the series'
    /// zone name the same occurrence, by the same id.
    #[test]
    fn an_occurrence_id_does_not_depend_on_how_its_recurrence_id_was_spelled() {
        let zoned = SERIES.replace(
            "RECURRENCE-ID:20260209T170000Z",
            "RECURRENCE-ID;TZID=America/Los_Angeles:20260209T090000",
        );
        assert_eq!(read(SERIES)[1].id, read(&zoned)[1].id);
    }

    #[test]
    fn people_links_and_free_time_are_read() {
        let ev = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:x\r\nDTSTART;VALUE=DATE:20260713\r\nTRANSP:TRANSPARENT\r\n\
ORGANIZER;CN=Deanna Troi:mailto:troi@enterprise.test\r\n\
ATTENDEE;CN=Guinan;PARTSTAT=DECLINED;ROLE=OPT-PARTICIPANT:mailto:guinan@enterprise.test\r\n\
ATTENDEE;CUTYPE=ROOM;CN=Ten Forward:mailto:ten-forward@enterprise.test\r\n\
ATTACH;FILENAME=Menu.pdf:https://files.enterprise.test/menu.pdf\r\nATTACH;ENCODING=BASE64;VALUE=BINARY:AAAA\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let e = &read(ev)[0];
        assert_eq!(kinds::kind_of(e), kinds::EVENT);
        assert_eq!(e.busy, Some(false));
        assert_eq!(
            e.organizer.as_ref().unwrap().name.as_deref(),
            Some("Deanna Troi")
        );
        assert!(e.attendees[0].optional);
        assert_eq!(e.attendees[0].response.as_deref(), Some("declined"));
        assert!(e.attendees[1].resource);
        assert_eq!(e.links.len(), 1);
        assert_eq!(e.links[0].label, "Menu.pdf");
    }

    /// An event made in Google keeps Google's HTML in `DESCRIPTION` when
    /// Fastmail serves it over CalDAV. Guards against its page showing the
    /// tags as text, `&lt;a href="mailto:…"&gt;`, with every `&amp;`
    /// escaped twice.
    #[test]
    fn a_description_written_as_html_is_read_as_text() {
        let ev = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:x@google.com\r\nDTSTART:20260713T170000Z\r\n\
DESCRIPTION:Join: https://meet.test/j/1?a=1&amp;b=2\\n\\nHost: <a href=\"mailto:troi@\r\n enterprise.test\" target=\"_blank\">troi@enterprise.test</a><br /><br />Bring tea\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let e = &read(ev)[0];
        assert_eq!(
            e.description.as_deref(),
            Some("Join: https://meet.test/j/1?a=1&b=2\n\nHost: troi@enterprise.test\n\nBring tea")
        );
        let plain = ev.replace(
            "DESCRIPTION:Join: https://meet.test/j/1?a=1&amp;b=2\\n\\nHost: <a href=\"mailto:troi@\r\n enterprise.test\" target=\"_blank\">troi@enterprise.test</a><br /><br />Bring tea",
            "DESCRIPTION:Warp < 9 &amp; tea",
        );
        let e = &read(&plain)[0];
        assert_eq!(e.description.as_deref(), Some("Warp < 9 &amp; tea"));
    }

    #[test]
    fn an_unreadable_start_is_a_problem_not_a_guess() {
        let ev = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:x\r\nDTSTART:soon\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let e = &read(ev)[0];
        assert_eq!(e.start, None);
        assert_eq!(e.problems.len(), 1);
    }
}
