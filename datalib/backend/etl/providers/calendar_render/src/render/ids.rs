//! Calendar entity ids. An event is keyed by its own id alone (an
//! iCalendar `UID`, which RFC 5545 makes globally unique; a Google event
//! id, which every calendar holding the event shares; a Calendly uuid),
//! not by its calendar: renaming or moving the calendar keeps it, and an
//! event two calendars hold is one event. No stamp: an event's time
//! moves when it is rescheduled, and its id must not.

use datalib_id::{composite_key, IdNamespace, Identity, Minter};

pub const ID_NAMESPACE: IdNamespace = IdNamespace::Calendar;

/// A one-off event or a recurring series: the same upstream thing, and
/// the same id when a one-off becomes recurring.
pub const KIND_EVENT: &str = "event";
/// One changed occurrence of a series.
pub const KIND_OCCURRENCE: &str = "occurrence";
pub const KIND_CALENDAR: &str = "calendar";
pub const KIND_USER: &str = "user";
pub const KIND_PEOPLE: &str = "people";

const IDS: Minter = Minter::unstamped(ID_NAMESPACE);

pub fn event(source_id: &str, event_id: &str) -> Identity {
    IDS.mint(source_id, KIND_EVENT, event_id.to_string(), None)
}

/// An iCalendar occurrence, keyed by its series' `UID` and the
/// `RECURRENCE-ID` it overrides, spelled by `EventTime::key`.
pub fn ics_occurrence(source_id: &str, uid: &str, recurrence: &str) -> Identity {
    IDS.mint(
        source_id,
        KIND_OCCURRENCE,
        composite_key(&[uid, recurrence]),
        None,
    )
}

/// A Google occurrence: Google gives each its own event id.
pub fn google_occurrence(source_id: &str, event_id: &str) -> Identity {
    IDS.mint(source_id, KIND_OCCURRENCE, event_id.to_string(), None)
}

pub fn calendar(source_id: &str, calendar_id: &str) -> Identity {
    IDS.mint(source_id, KIND_CALENDAR, calendar_id.to_string(), None)
}

/// The account's card, by the handle it goes by.
pub fn user(source_id: &str, handle: &str) -> Identity {
    IDS.mint(source_id, KIND_USER, handle.to_string(), None)
}

/// The source's one `People` place.
pub fn people(source_id: &str) -> Identity {
    IDS.mint(source_id, KIND_PEOPLE, String::new(), None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_id::entity_id_str;

    #[test]
    fn natural_key_regenerates_the_uuid() {
        for got in [
            event("c", "uid-1"),
            ics_occurrence("c", "uid-1", "20260312T170000Z"),
            google_occurrence("c", "abc_20260312T170000Z"),
            calendar("c", "bridge"),
            user("c", "email:picard@enterprise.test"),
            people("c"),
        ] {
            assert_eq!(
                got.uuid,
                entity_id_str(
                    ID_NAMESPACE,
                    "c",
                    None,
                    got.entity_kind,
                    &got.natural_key,
                    got.at
                ),
            );
        }
    }

    #[test]
    fn a_series_and_its_occurrences_stay_apart() {
        let series = event("c", "uid-1");
        assert_ne!(series.uuid, event("d", "uid-1").uuid);
        assert_ne!(series.uuid, ics_occurrence("c", "uid-1", "20260312").uuid);
        assert_ne!(
            ics_occurrence("c", "uid-1", "20260312").uuid,
            ics_occurrence("c", "uid-1", "20260319").uuid
        );
        assert_ne!(series.uuid, google_occurrence("c", "uid-1").uuid);
    }
}
