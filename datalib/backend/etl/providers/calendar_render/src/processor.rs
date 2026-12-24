//! The render step for the `calendar` source, as its planner gives it.

use anyhow::Result;
use datalib_etl::processor::PlanContext;
use datalib_etl_calendar_config::CalendarRenderConfig;
use datalib_etl_organize::Source;
use datalib_etl_render::processor::NodeName;

use crate::ids;
use crate::organize::Calendars;

pub fn plan_render(ctx: PlanContext, _: CalendarRenderConfig) -> Result<Box<dyn Source>> {
    Ok(Box::new(Calendars {
        source_id: ctx.name,
    }))
}

/// What a raw record is on the render side: an event, then its calendar.
/// A row's key is its calendar's id, a `#`, then the event's own or the
/// object's address; either half may hold a `#` too, so each place the key
/// could be cut is tried.
pub(crate) fn nodes_of_record(source_id: &str, table: &str, id: &str) -> Vec<NodeName> {
    if table == "calendars" {
        return vec![ids::calendar(source_id, id).into()];
    }
    let cuts = || id.match_indices('#').map(|(at, _)| id.split_at(at));
    let events = cuts().map(|(_, rest)| ids::event(source_id, &rest[1..]).into());
    let calendars = cuts().map(|(calendar, _)| ids::calendar(source_id, calendar).into());
    events.chain(calendars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_calendar::ingest::schema_raw::event_pk;

    /// The invitees of a meeting are the meeting's, else its calendar's.
    #[test]
    fn an_events_row_is_the_event_then_its_calendar() {
        let key = event_pk("calendly#riker", "e1");
        let names = nodes_of_record("src", "calendly_invitees", &key);
        let at = |id: datalib_id::Identity| names.iter().position(|n| *n == id.clone().into());
        let event = at(ids::event("src", "e1")).expect("the event");
        let calendar = at(ids::calendar("src", "calendly#riker")).expect("its calendar");
        assert!(event < calendar, "nearest first");
    }
}
