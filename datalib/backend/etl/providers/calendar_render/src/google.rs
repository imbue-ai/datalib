//! A Google event into the shared model. Google lists a series once, with
//! its rule in `recurrence`, and each changed or cancelled occurrence as
//! an event of its own naming the series in `recurringEventId`.

use datalib_etl_calendar::ical;
use datalib_etl_render::event::{Attendee, Event, EventLink, EventTime, Person};
use datalib_schema::problems::{Problem, Reason};
use serde_json::Value;

use crate::html;

/// The event `v` is; none where it has no id. When it was last changed is
/// left out: Google moves that stamp for changes it does not say.
pub fn event(v: &Value) -> Option<Event> {
    let id = str_of(v, "id")?.to_string();
    let start = time_at(v, "start");
    let unread = v.get("start").filter(|_| start.is_none());
    let unread = unread.map(|s| Problem::field("start", Reason::CoercionFailed, &s.to_string()));
    let (rules, rdates, exdates) = recurrence(v);
    let description = str_of(v, "description").map(html::html_to_text);
    let attendees = v.get("attendees").and_then(Value::as_array);
    Some(Event {
        id,
        series: str_of(v, "recurringEventId").map(str::to_string),
        original_start: time_at(v, "originalStartTime"),
        rules,
        rdates,
        exdates,
        title: text(v, "summary"),
        start,
        end: time_at(v, "end"),
        status: str_of(v, "status").map(str::to_ascii_lowercase),
        busy: Some(str_of(v, "transparency") != Some("transparent")),
        location: text(v, "location"),
        description: description.filter(|d| !d.trim().is_empty()),
        organizer: v.get("organizer").and_then(person),
        attendees: attendees
            .into_iter()
            .flatten()
            .filter_map(attendee)
            .collect(),
        links: links(v),
        answers: Vec::new(),
        source_url: str_of(v, "htmlLink").map(str::to_string),
        created: str_of(v, "created").and_then(datalib_time::coerce_record_stamp),
        modified_at: None,
        problems: unread.into_iter().collect(),
    })
}

/// `recurrence` holds iCalendar lines: `RRULE:…`, `EXDATE;TZID=…:…`,
/// `RDATE…`.
fn recurrence(v: &Value) -> (Vec<String>, Vec<EventTime>, Vec<EventTime>) {
    let mut rules = Vec::new();
    let mut rdates = Vec::new();
    let mut exdates = Vec::new();
    for line in v
        .get("recurrence")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        let Some(p) = ical::parse_line(line) else {
            continue;
        };
        let times = || {
            p.value
                .split(',')
                .filter_map(|one| EventTime::from_ical(one, p.param("TZID")))
                .collect::<Vec<_>>()
        };
        match p.name.as_str() {
            "RRULE" => rules.push(p.value.clone()),
            "RDATE" => rdates.extend(times()),
            "EXDATE" => exdates.extend(times()),
            _ => {}
        }
    }
    (rules, rdates, exdates)
}

fn time_at(v: &Value, key: &str) -> Option<EventTime> {
    let t = v.get(key)?;
    EventTime::from_google(
        str_of(t, "date"),
        str_of(t, "dateTime"),
        str_of(t, "timeZone"),
    )
}

fn person(p: &Value) -> Option<Person> {
    let name = text(p, "displayName");
    let email = text(p, "email");
    (name.is_some() || email.is_some()).then_some(Person { name, email })
}

fn attendee(a: &Value) -> Option<Attendee> {
    Some(Attendee {
        person: person(a)?,
        response: str_of(a, "responseStatus").map(|r| match r {
            "needsAction" => "needs-action".to_string(),
            other => other.to_ascii_lowercase(),
        }),
        optional: a.get("optional").and_then(Value::as_bool) == Some(true),
        resource: a.get("resource").and_then(Value::as_bool) == Some(true),
    })
}

fn links(v: &Value) -> Vec<EventLink> {
    let mut out: Vec<EventLink> = Vec::new();
    let solution = v
        .pointer("/conferenceData/conferenceSolution/name")
        .and_then(Value::as_str)
        .unwrap_or("Video call");
    for ep in v
        .pointer("/conferenceData/entryPoints")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if str_of(ep, "entryPointType") == Some("video") {
            if let Some(uri) = str_of(ep, "uri") {
                out.push(EventLink {
                    label: solution.to_string(),
                    url: uri.to_string(),
                });
            }
        }
    }
    if let Some(meet) = str_of(v, "hangoutLink") {
        if !out.iter().any(|l| l.url == meet) {
            out.push(EventLink {
                label: "Google Meet".into(),
                url: meet.to_string(),
            });
        }
    }
    for a in v
        .get("attachments")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(url) = str_of(a, "fileUrl") {
            out.push(EventLink {
                label: str_of(a, "title").unwrap_or("Attachment").to_string(),
                url: url.to_string(),
            });
        }
    }
    out
}

pub(crate) fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

pub(crate) fn text(v: &Value, key: &str) -> Option<String> {
    str_of(v, key)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_calendar_common::kinds;
    use serde_json::json;

    /// The shapes Google's documentation gives for `singleEvents=false`:
    /// the series with its rule, a moved occurrence, and a cancelled
    /// one reduced to its id, status and original start.
    fn staff_series() -> [Value; 3] {
        [
            json!({
                "id": "staff01", "status": "confirmed", "summary": "Senior staff briefing",
                "htmlLink": "https://www.google.com/calendar/event?eid=c3RhZmYwMQ",
                "created": "2026-01-05T18:00:00.000Z", "updated": "2026-09-02T16:00:00.000Z",
                "start": {"dateTime": "2026-01-05T09:00:00-08:00", "timeZone": "America/Los_Angeles"},
                "end": {"dateTime": "2026-01-05T10:00:00-08:00", "timeZone": "America/Los_Angeles"},
                "recurrence": ["RRULE:FREQ=WEEKLY;BYDAY=MO,TH;UNTIL=20261231T170000Z",
                               "EXDATE;TZID=America/Los_Angeles:20260209T090000"],
                "organizer": {"email": "picard@enterprise.test", "displayName": "Jean-Luc Picard", "self": true},
                "attendees": [
                    {"email": "riker@enterprise.test", "displayName": "William Riker", "responseStatus": "accepted"},
                    {"email": "laforge@enterprise.test", "responseStatus": "needsAction", "optional": true}
                ],
                "conferenceData": {"entryPoints": [{"entryPointType": "video", "uri": "https://meet.google.com/ncc-1701-d"}],
                                   "conferenceSolution": {"name": "Google Meet"}},
                "hangoutLink": "https://meet.google.com/ncc-1701-d"
            }),
            json!({
                "id": "staff01_20260312T170000Z", "status": "confirmed", "recurringEventId": "staff01",
                "summary": "Senior staff briefing — Borg incursion",
                "originalStartTime": {"dateTime": "2026-03-12T09:00:00-08:00", "timeZone": "America/Los_Angeles"},
                "start": {"dateTime": "2026-03-12T11:00:00-07:00", "timeZone": "America/Los_Angeles"},
                "end": {"dateTime": "2026-03-12T12:30:00-07:00", "timeZone": "America/Los_Angeles"}
            }),
            json!({
                "id": "staff01_20260402T160000Z", "status": "cancelled", "recurringEventId": "staff01",
                "originalStartTime": {"dateTime": "2026-04-02T09:00:00-07:00", "timeZone": "America/Los_Angeles"}
            }),
        ]
    }

    #[test]
    fn a_series_and_its_occurrences_each_say_what_they_are() {
        let [series, moved, cancelled] = staff_series().map(|v| event(&v).unwrap());
        assert_eq!(kinds::kind_of(&series), kinds::RECURRING_EVENT);
        assert_eq!(
            series.rules,
            ["FREQ=WEEKLY;BYDAY=MO,TH;UNTIL=20261231T170000Z"]
        );
        assert_eq!(series.exdates.len(), 1);
        assert_eq!(series.links.len(), 1, "the Meet link once");
        assert_eq!(
            series.attendees[1].response.as_deref(),
            Some("needs-action")
        );
        assert!(series.attendees[1].optional);

        assert_eq!(kinds::kind_of(&moved), kinds::CHANGED_OCCURRENCE);
        assert_eq!(moved.series, Some(series.id));
        let at = |t: &Option<EventTime>| t.as_ref().unwrap().instant(None).unwrap().at.to_rfc3339();
        assert_eq!(at(&moved.start), "2026-03-12T11:00:00-07:00");
        assert_eq!(at(&moved.original_start), "2026-03-12T10:00:00-07:00");
        assert!(cancelled.is_cancelled() && cancelled.original_start.is_some());
    }
}
