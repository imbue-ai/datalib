//! Calendly scheduled events into the shared model. A Calendly event
//! happens once, at a UTC instant; its hosts are `event_memberships`,
//! its invitees a list of their own (`calendly_invitees`), each with
//! what they answered on the booking form, and anyone an invitee
//! brought along is in `event_guests`.

use datalib_etl_calendar::ingest::schema_raw::calendly_uuid;
use datalib_etl_calendar_common::{
    Attendee, Event, EventLink, EventTime, GuestAnswers, Person, QuestionAnswer,
};
use datalib_schema::problems::{Problem, Reason};
use serde_json::Value;

use crate::google::{str_of, text};

/// The event `v` is; none where it has no uri. `owner` is the signed-in
/// user's, the host the page names as organizer when the event has
/// several, and `zone` is the calendar's.
pub fn event(
    v: &Value,
    invitees: &[Value],
    owner: Option<&str>,
    zone: Option<&str>,
) -> Option<Event> {
    let at = |key: &str| str_of(v, key).and_then(|t| EventTime::from_google(None, Some(t), zone));
    let start = at("start_time");
    let unread = start.is_none().then(|| {
        let sample = v.get("start_time").map(Value::to_string);
        let sample = sample.as_deref().unwrap_or("missing");
        Problem::field("start_time", Reason::CoercionFailed, sample)
    });
    let (organizer, mut attendees) = hosts(v, owner);
    attendees.extend(invitees.iter().filter_map(invitee));
    attendees.extend(guests(v, &attendees));
    let (location, links) = place(v);
    // Calendly documents no page of its own for one scheduled event.
    Some(Event {
        id: str_of(v, "uri").and_then(calendly_uuid)?.to_string(),
        title: text(v, "name"),
        start,
        end: at("end_time"),
        status: str_of(v, "status").map(status),
        busy: Some(true),
        location,
        description: description(v),
        organizer,
        attendees,
        links,
        answers: invitees.iter().filter_map(answers).collect(),
        created: str_of(v, "created_at").and_then(datalib_time::coerce_record_stamp),
        modified_at: str_of(v, "updated_at").and_then(datalib_time::coerce_record_stamp),
        problems: unread.into_iter().collect(),
        ..Event::default()
    })
}

/// `canceled` is Calendly's spelling; the page says `cancelled`, as it
/// does for every other calendar.
fn status(s: &str) -> String {
    match s {
        "active" => "confirmed".into(),
        "canceled" => "cancelled".into(),
        other => other.to_ascii_lowercase(),
    }
}

/// The organizer, and the other hosts as attendees who said yes. The
/// organizer is the signed-in user when they host, else the first host.
fn hosts(v: &Value, owner: Option<&str>) -> (Option<Person>, Vec<Attendee>) {
    let members: Vec<&Value> = v
        .get("event_memberships")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .collect();
    let lead = members
        .iter()
        .position(|m| owner.is_some() && str_of(m, "user") == owner)
        .unwrap_or(0);
    let person = |m: &Value| {
        let p = Person {
            name: text(m, "user_name"),
            email: text(m, "user_email"),
        };
        (p.name.is_some() || p.email.is_some()).then_some(p)
    };
    let organizer = members.get(lead).and_then(|m| person(m));
    let others = members
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != lead)
        .filter_map(|(_, m)| person(m))
        .map(|person| Attendee {
            person,
            response: Some("accepted".into()),
            ..Attendee::default()
        })
        .collect();
    (organizer, others)
}

/// An invitee who booked is coming; one who cancelled is not.
fn invitee(i: &Value) -> Option<Attendee> {
    let person = invitee_person(i)?;
    Some(Attendee {
        person,
        response: match str_of(i, "status") {
            Some("active") => Some("accepted".into()),
            Some("canceled") => Some("declined".into()),
            _ => None,
        },
        ..Attendee::default()
    })
}

fn invitee_person(i: &Value) -> Option<Person> {
    let name = text(i, "name").or_else(|| {
        let parts: Vec<String> = ["first_name", "last_name"]
            .iter()
            .filter_map(|k| text(i, k))
            .collect();
        (!parts.is_empty()).then(|| parts.join(" "))
    });
    let email = text(i, "email");
    (name.is_some() || email.is_some()).then_some(Person { name, email })
}

/// The people an invitee added, as an address each, unless they are on
/// the list already.
fn guests(v: &Value, already: &[Attendee]) -> Vec<Attendee> {
    v.get("event_guests")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|g| text(g, "email"))
        .filter(|email| {
            !already.iter().any(|a| {
                a.person
                    .email
                    .as_deref()
                    .is_some_and(|e| e.eq_ignore_ascii_case(email))
            })
        })
        .map(|email| Attendee {
            person: Person {
                name: None,
                email: Some(email),
            },
            ..Attendee::default()
        })
        .collect()
}

fn answers(i: &Value) -> Option<GuestAnswers> {
    let mut qas: Vec<(i64, QuestionAnswer)> = i
        .get("questions_and_answers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|qa| {
            Some((
                qa.get("position")
                    .and_then(Value::as_i64)
                    .unwrap_or(i64::MAX),
                QuestionAnswer {
                    question: text(qa, "question")?,
                    answer: str_of(qa, "answer").unwrap_or_default().to_string(),
                },
            ))
        })
        .collect();
    if qas.is_empty() {
        return None;
    }
    qas.sort_by_key(|(position, _)| *position);
    Some(GuestAnswers {
        person: invitee_person(i).unwrap_or_default(),
        answers: qas.into_iter().map(|(_, qa)| qa).collect(),
    })
}

/// Where the meeting is, as text, and the link to join it. A call's
/// `location` is a phone number; a video call's is its link.
fn place(v: &Value) -> (Option<String>, Vec<EventLink>) {
    let Some(loc) = v.get("location").filter(|l| l.is_object()) else {
        return (None, Vec::new());
    };
    let kind = str_of(loc, "type").unwrap_or("");
    let said = text(loc, "location");
    let location = match kind {
        "inbound_call" | "outbound_call" => said.map(|n| format!("Phone call: {n}")),
        _ => said,
    };
    let label = match kind {
        "zoom" => "Zoom",
        "google_conference" => "Google Meet",
        "microsoft_teams_conference" => "Microsoft Teams",
        "webex_conference" => "Webex",
        "gotomeeting" => "GoTo Meeting",
        _ => "Video call",
    };
    let links = text(loc, "join_url")
        .map(|url| EventLink {
            label: label.to_string(),
            url,
        })
        .into_iter()
        .collect();
    (location, links)
}

/// The host's notes, then who cancelled and why.
fn description(v: &Value) -> Option<String> {
    let mut parts: Vec<String> = text(v, "meeting_notes_plain").into_iter().collect();
    if let Some(c) = v.get("cancellation").filter(|c| c.is_object()) {
        let who = text(c, "canceled_by");
        let why = text(c, "reason");
        parts.push(match (who, why) {
            (Some(who), Some(why)) => format!("Cancelled by {who}: {why}"),
            (Some(who), None) => format!("Cancelled by {who}."),
            (None, Some(why)) => format!("Cancelled: {why}"),
            (None, None) => "Cancelled.".into(),
        });
    }
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const OWNER: &str = "https://api.calendly.com/users/PICARD";

    /// The shape Calendly's API reference gives for a scheduled event
    /// and its invitees; see `INGEST.md`.
    fn counseling() -> (Value, Vec<Value>) {
        (
            json!({
                "uri": "https://api.calendly.com/scheduled_events/EV1",
                "name": "Counseling session",
                "status": "active",
                "start_time": "2026-11-02T17:00:00.000000Z",
                "end_time": "2026-11-02T17:30:00.000000Z",
                "event_type": "https://api.calendly.com/event_types/ET1",
                "location": {"type": "zoom", "status": "pushed",
                             "join_url": "https://zoom.example/j/1701", "data": null},
                "invitees_counter": {"total": 2, "active": 1, "limit": 2},
                "created_at": "2026-10-20T09:00:00.000000Z",
                "updated_at": "2026-10-21T09:00:00.000000Z",
                "meeting_notes_plain": "Bring the tea.",
                "event_memberships": [
                    {"user": "https://api.calendly.com/users/RIKER",
                     "user_email": "riker@enterprise.test", "user_name": "William Riker"},
                    {"user": OWNER, "user_email": "troi@enterprise.test", "user_name": "Deanna Troi"}
                ],
                "event_guests": [
                    {"email": "barclay@enterprise.test", "created_at": "2026-10-20T09:00:00Z",
                     "updated_at": "2026-10-20T09:00:00Z"},
                    {"email": "data@enterprise.test", "created_at": "2026-10-20T09:00:00Z",
                     "updated_at": "2026-10-20T09:00:00Z"}
                ],
                "calendar_event": null
            }),
            vec![
                json!({"uri": "https://api.calendly.com/scheduled_events/EV1/invitees/IN1",
                "email": "barclay@enterprise.test", "name": "Reginald Barclay",
                "first_name": null, "last_name": null, "status": "active",
                "questions_and_answers": [
                    {"question": "Anything else?", "answer": "No.", "position": 1},
                    {"question": "What would you like to discuss?",
                     "answer": "The holodeck.", "position": 0}
                ]}),
                json!({"uri": "https://api.calendly.com/scheduled_events/EV1/invitees/IN2",
                       "email": "obrien@enterprise.test", "name": "",
                       "first_name": "Miles", "last_name": "O'Brien", "status": "canceled",
                       "questions_and_answers": []}),
            ],
        )
    }

    const LA: Option<&str> = Some("America/Los_Angeles");

    #[test]
    fn an_event_reads_as_a_meeting_with_its_people_and_their_answers() {
        let (v, invitees) = counseling();
        let e = event(&v, &invitees, Some(OWNER), LA).unwrap();
        assert_eq!(e.id, "EV1");
        assert_eq!(e.title.as_deref(), Some("Counseling session"));
        assert_eq!(e.status.as_deref(), Some("confirmed"));
        assert_eq!(
            e.organizer.as_ref().and_then(|o| o.name.as_deref()),
            Some("Deanna Troi"),
            "the signed-in user hosts"
        );
        let who: Vec<(&str, Option<&str>)> = e
            .attendees
            .iter()
            .map(|a| (a.person.label().unwrap_or(""), a.response.as_deref()))
            .collect();
        assert_eq!(
            who,
            vec![
                ("William Riker", Some("accepted")),
                ("Reginald Barclay", Some("accepted")),
                ("Miles O'Brien", Some("declined")),
                ("data@enterprise.test", None),
            ],
            "a guest already invited is not listed twice"
        );
        assert_eq!(e.answers.len(), 1, "only who answered something");
        let questions: Vec<&str> = e.answers[0]
            .answers
            .iter()
            .map(|qa| qa.question.as_str())
            .collect();
        assert_eq!(
            questions,
            vec!["What would you like to discuss?", "Anything else?"]
        );
        assert_eq!(e.links[0].label, "Zoom");
        assert_eq!(e.location, None);
        assert_eq!(e.description.as_deref(), Some("Bring the tea."));
        assert_eq!(
            e.start
                .as_ref()
                .unwrap()
                .instant(None)
                .unwrap()
                .at
                .to_rfc3339(),
            "2026-11-02T09:00:00-08:00",
            "the UTC start, on the host's clock"
        );
    }

    #[test]
    fn a_cancelled_event_says_who_cancelled_and_why() {
        let (mut v, _) = counseling();
        v["status"] = json!("canceled");
        v["cancellation"] = json!({"canceled_by": "Reginald Barclay",
            "reason": "Holodeck malfunction", "canceler_type": "invitee",
            "created_at": "2026-10-22T09:00:00Z"});
        v["location"] = json!({"type": "outbound_call", "location": "+1 555 0101"});
        let e = event(&v, &[], Some(OWNER), LA).unwrap();
        assert_eq!(e.status.as_deref(), Some("cancelled"));
        assert_eq!(
            e.description.as_deref(),
            Some("Bring the tea.\n\nCancelled by Reginald Barclay: Holodeck malfunction")
        );
        assert_eq!(e.location.as_deref(), Some("Phone call: +1 555 0101"));
        assert!(e.links.is_empty());
        assert!(e.answers.is_empty(), "no invitees fetched yet");
    }
}
