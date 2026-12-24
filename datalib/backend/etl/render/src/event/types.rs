//! The event every calendar service's rows are read into, and a page is
//! drawn from.

use datalib_schema::problems::Problem;
use serde::{Deserialize, Serialize};

use super::when::EventTime;

/// One event as one calendar holds it: one that happens once, a series
/// that repeats, or one occurrence of a series that was moved, edited or
/// cancelled. All of it comes from the event's own record; what others
/// say of it is in [`super::EventPage`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    /// Upstream's id for it.
    pub id: String,
    /// Of an occurrence, upstream's id for its series, and the start the
    /// series' rule gave it (`RECURRENCE-ID`).
    pub series: Option<String>,
    pub original_start: Option<EventTime>,
    /// `RRULE` values, as written (`FREQ=WEEKLY;BYDAY=MO`), the dates
    /// they do not give (`RDATE`), and those the series no longer has
    /// (`EXDATE`).
    pub rules: Vec<String>,
    pub rdates: Vec<EventTime>,
    pub exdates: Vec<EventTime>,
    pub title: Option<String>,
    pub start: Option<EventTime>,
    pub end: Option<EventTime>,
    /// `confirmed`, `tentative` or `cancelled`, lower-cased.
    pub status: Option<String>,
    /// False for an event marked free (`TRANSP:TRANSPARENT`, Google's
    /// `transparency: transparent`).
    pub busy: Option<bool>,
    pub location: Option<String>,
    /// Plain text; a service that sends HTML has it converted.
    pub description: Option<String>,
    pub organizer: Option<Person>,
    pub attendees: Vec<Attendee>,
    /// A video call, an attachment, a link the event carries.
    pub links: Vec<EventLink>,
    /// What each guest answered on the booking form, where the event
    /// was booked through one (Calendly).
    pub answers: Vec<GuestAnswers>,
    /// The event's page on the service, where it has one.
    pub source_url: Option<String>,
    /// When the event was put on the calendar, as the source wrote it.
    /// Shown in the document; the grid's `created_at` is the start.
    pub created: Option<String>,
    /// When the event last changed, RFC 3339 with its offset, where the
    /// record's own content says.
    pub modified_at: Option<String>,
    /// What of the event would not read; each becomes a problem row on
    /// the document, which is where they are kept.
    #[serde(skip)]
    pub problems: Vec<Problem>,
}

impl Event {
    pub fn repeats(&self) -> bool {
        !(self.rules.is_empty() && self.rdates.is_empty())
    }

    pub fn is_cancelled(&self) -> bool {
        self.status.as_deref() == Some("cancelled")
    }

    /// Whether `other`, another calendar's copy of the event, says the
    /// same of it. A guest's own answer is expected to differ between
    /// their copy and another's, so only what the event is counts.
    pub fn agrees_with(&self, other: &Event) -> bool {
        self.title == other.title
            && self.start == other.start
            && self.end == other.end
            && self.location == other.location
            && self.status == other.status
            && self.description == other.description
            && self.organizer == other.organizer
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Person {
    pub name: Option<String>,
    pub email: Option<String>,
}

impl Person {
    /// The name, else the address; `None` when neither is known.
    pub fn label(&self) -> Option<&str> {
        self.name.as_deref().or(self.email.as_deref())
    }

    /// The name and the address, `Name <address>`.
    pub fn line(&self) -> Option<String> {
        match (&self.name, &self.email) {
            (Some(n), Some(e)) if n != e => Some(format!("{n} <{e}>")),
            _ => self.label().map(str::to_string),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attendee {
    pub person: Person,
    /// `accepted`, `declined`, `tentative`, `needs-action`, lower-cased.
    pub response: Option<String>,
    /// True for an attendee whose presence is optional.
    pub optional: bool,
    /// A room or other resource rather than a person.
    pub resource: bool,
}

/// One guest's answers to a booking form's questions, in the form's
/// order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestAnswers {
    pub person: Person,
    pub answers: Vec<QuestionAnswer>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionAnswer {
    pub question: String,
    pub answer: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventLink {
    pub label: String,
    pub url: String,
}
