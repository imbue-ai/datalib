//! The raw store's events into [`NormalizedEvent`]s, handed to the
//! shared calendar renderer.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use datalib_etl::progress::Progress;
use datalib_etl_calendar::ingest::db::{LoadedAccount, LoadedGoogleEvent};
use datalib_etl_calendar_common::{
    calendar_node, render_all as cc_render_all, CalendarRenderProfile, NormalizedEvent,
};
use datalib_etl_contact_common::{Account, PEOPLE_RENDER_UNIT};
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::inputs::{keys_reading, Input, RawRange, RenderUnit, RenderUnits};
use datalib_handle::Handle;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::problems::{Problem, Severity};
use datalib_schema::providers::Provider;

use super::parse::Parsed;
use super::{calendly, google, ics, ids};

/// Bump when the rendered layout changes enough that every event needs
/// re-rendering: 2 when a Google time started showing in its own zone;
/// 6 so a full walk sweeps the occurrences earlier versions kept after a
/// "this and following" edit moved them to a new UID; 7 when "Added" and
/// "Last changed" became `<time>` stamps; 8 when an organizer or guest
/// with an address became a chip; 9 when an event's row was placed at its
/// start rather than its last edit; 10 when a Windows zone name or a
/// `GMT-0700` `TZID` began to resolve; 11 when an iCalendar description
/// written as HTML began to read as text; 12 when each calendar was
/// emitted once rather than copied into every event; 13 when an "Added"
/// or "Last changed" the service wrote in `Z` kept it; 14 when the
/// account became one card under the source's `People`; 15 when an
/// event's node stopped naming the account its row does not; 16 when an
/// account card with no name was called by its address, not `email:…`;
/// 17 when a calendar's node became what `calendar:` finds; 18 when an
/// event was keyed by its own id alone, not its calendar's, so renaming
/// or moving the calendar keeps it and two calendars holding it make
/// one event, filed under both; 19 when each calendar whose copy of an
/// event differs became a problem of its own.
pub const RENDER_VERSION: u32 = 19;

/// A calendar as its events need it.
#[derive(Debug, Clone)]
pub struct CalendarInfo {
    pub uuid: String,
    /// Upstream's id for it, which a rename keeps.
    pub upstream_id: String,
    pub label: String,
    pub time_zone: Option<String>,
}

/// What a pass looked at: the render units it built, each with its rows, and
/// the ones it was asked for that no event in the store mints any more.
#[derive(Debug, Default)]
pub struct Rendered {
    pub render_units: RenderUnits,
    pub gone: Vec<String>,
    /// Every calendar, each once: see [`containers`].
    pub calendars: Vec<DataNodeRow>,
}

/// The render unit every calendar is emitted under. An event can name a
/// calendar the listing lacks, so the event tables are read too.
pub const CONTAINERS_RENDER_UNIT: &str = "calendars";
pub const CONTAINERS_READ: &[&str] = &[
    "accounts",
    "calendars",
    "ics_objects",
    "google_events",
    "calendly_events",
];

/// Every calendar the account lists, empty or not, as a calendar app
/// lists them, and any calendar an event names that the listing lacks.
fn containers(
    parsed: &Parsed,
    events: &[NormalizedEvent],
    source_id: &str,
    account: Option<String>,
) -> Vec<DataNodeRow> {
    let mut out: BTreeMap<String, DataNodeRow> = BTreeMap::new();
    let listed = parsed.calendars.iter().map(|c| {
        let label = c.display_name.clone().unwrap_or_else(|| c.id.clone());
        (ids::calendar(source_id, &c.id).uuid, label, c.id.clone())
    });
    let named = events.iter().map(|e| {
        (
            e.calendar_uuid.clone(),
            e.calendar_label.clone(),
            e.calendar_upstream_id.clone(),
        )
    });
    for (uuid, label, upstream_id) in listed.chain(named) {
        out.entry(uuid.clone()).or_insert_with(|| {
            calendar_node(
                source_id,
                &uuid,
                &label,
                ids::KIND_CALENDAR,
                &upstream_id,
                account.clone(),
            )
        });
    }
    out.into_values().collect()
}

pub fn render_all(
    parsed: &Parsed,
    source_id: &str,
    progress: &Progress,
    range: RawRange<'_>,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
) -> Result<Rendered> {
    let profile = CalendarRenderProfile {
        provider: Provider::Calendar,
        source_label: source_label(parsed.account.as_ref()).to_string(),
        account: parsed.account.as_ref().and_then(|a| a.login.clone()),
        render_version: RENDER_VERSION,
    };
    let copies = normalize_all(parsed, source_id);
    // Before the copies are merged: a calendar may hold nothing but a
    // copy another calendar's event stands for.
    let calendars = containers(parsed, &copies, source_id, profile.account.clone());
    let mut events = one_per_event(copies);
    // Every document shows the account's login and service, so every
    // document reads its row.
    if let Some(a) = &parsed.account {
        for e in &mut events {
            e.inputs.push(Input::new("accounts", &a.id));
        }
    }

    // What to render: the documents the driver found stale, plus every
    // document a changed row feeds — a series reads its occurrences'
    // rows, and a CalDAV object is a series and its occurrences at once.
    let forward = parsed.changed.as_ref().map(|changed| {
        keys_reading(
            changed,
            events
                .iter()
                .map(|e| (e.event_uuid.as_str(), e.inputs.as_slice())),
        )
    });
    let render = range.narrow(forward.as_ref());
    let gone = gone_keys(render.as_ref(), &events, parsed);
    let mut render_units: RenderUnits = render
        .iter()
        .flatten()
        .filter(|key| gone.binary_search(key).is_err())
        .map(|key| RenderUnit {
            key: key.clone(),
            inputs: Vec::new(),
        })
        .collect();
    if let Some(render) = &render {
        events.retain(|e| render.contains(&e.event_uuid));
    }
    let summary = cc_render_all(&profile, &events, source_id, progress, on_doc_complete)?;
    render_units.extend(summary.render_units);
    Ok(Rendered {
        render_units,
        gone,
        calendars,
    })
}

/// One document per event. An event two calendars hold mints one id, and
/// the render's load refuses two documents of one id: it sits in the
/// first calendar, is filed under the others, and reads every copy's
/// rows, so a change to any renders it again. A copy that says something
/// else of the event is not shown, and the event's page says so; a guest's
/// own answer is expected to differ between their copy and another's, so
/// only what the event is (its title, time, place, status, description
/// and organizer) is compared.
fn one_per_event(events: Vec<NormalizedEvent>) -> Vec<NormalizedEvent> {
    let mut out: Vec<NormalizedEvent> = Vec::with_capacity(events.len());
    let mut at: HashMap<String, usize> = HashMap::new();
    for copy in events {
        let Some(&i) = at.get(&copy.event_uuid) else {
            at.insert(copy.event_uuid.clone(), out.len());
            out.push(copy);
            continue;
        };
        let event = &mut out[i];
        for input in copy.inputs.iter() {
            if !event.inputs.contains(input) {
                event.inputs.push(input.clone());
            }
        }
        if copy.calendar_uuid != event.calendar_uuid && !event.also_on.contains(&copy.calendar_uuid)
        {
            event.also_on.push(copy.calendar_uuid.clone());
        }
        let says = |e: &NormalizedEvent| {
            (
                e.title.clone(),
                e.start.clone(),
                e.end.clone(),
                e.location.clone(),
                e.status.clone(),
                e.description.clone(),
                e.organizer.clone(),
            )
        };
        if says(&copy) != says(event) {
            event.problems.push(
                Problem::lossy_explained(
                    "one event per id",
                    None,
                    &format!(
                        "{} holds this event too, and its copy says something else; that copy is not shown",
                        copy.calendar_label
                    ),
                )
                .about(copy.calendar_uuid.clone())
                .severity(Severity::Info),
            );
        }
    }
    out
}

/// The keys asked for that no event mints. Every event row is read on
/// every pass, so such a key is gone upstream even though its row is
/// still there: a "this and following" edit moves an occurrence to a
/// new UID and leaves the old series' row in place, cut short. Nothing
/// is gone while a row would not read; it may be the missing event.
fn gone_keys(
    render: Option<&HashSet<String>>,
    events: &[NormalizedEvent],
    parsed: &Parsed,
) -> Vec<String> {
    let Some(render) = render.filter(|_| parsed.unparsed.is_empty()) else {
        return Vec::new();
    };
    let minted: HashSet<&str> = events.iter().map(|e| e.event_uuid.as_str()).collect();
    // The calendars' unit and the account's are minted by no event, and
    // are never gone.
    let mut gone: Vec<String> = render
        .iter()
        .filter(|key| ![CONTAINERS_RENDER_UNIT, PEOPLE_RENDER_UNIT].contains(&key.as_str()))
        .filter(|key| !minted.contains(key.as_str()))
        .cloned()
        .collect();
    gone.sort();
    gone
}

/// Every event in the store, in a stable order.
pub fn normalize_all(parsed: &Parsed, source_id: &str) -> Vec<NormalizedEvent> {
    let calendars: HashMap<&str, CalendarInfo> = parsed
        .calendars
        .iter()
        .map(|c| {
            (
                c.id.as_str(),
                CalendarInfo {
                    uuid: ids::calendar(source_id, &c.id).uuid,
                    upstream_id: c.id.clone(),
                    label: c.display_name.clone().unwrap_or_else(|| c.id.clone()),
                    time_zone: c.time_zone.clone(),
                },
            )
        })
        .collect();
    let info = |id: &str| {
        calendars.get(id).cloned().unwrap_or_else(|| CalendarInfo {
            uuid: ids::calendar(source_id, id).uuid,
            upstream_id: id.to_string(),
            label: id.to_string(),
            time_zone: None,
        })
    };

    let mut out: Vec<NormalizedEvent> = Vec::new();
    for obj in &parsed.ics {
        out.extend(ics::normalize(source_id, obj, &info(&obj.calendar_id)));
    }
    let mut google_by_calendar: HashMap<&str, Vec<&LoadedGoogleEvent>> = HashMap::new();
    for e in &parsed.google {
        google_by_calendar
            .entry(&e.calendar_id)
            .or_default()
            .push(e);
    }
    let mut calendar_ids: Vec<&str> = google_by_calendar.keys().copied().collect();
    calendar_ids.sort_unstable();
    for id in calendar_ids {
        out.extend(google::normalize(
            source_id,
            &google_by_calendar[id],
            &info(id),
        ));
    }
    let owner = parsed
        .account
        .as_ref()
        .and_then(|a| a.principal_href.as_deref());
    for e in &parsed.calendly {
        out.extend(calendly::normalize(
            source_id,
            e,
            &info(&e.calendar_id),
            owner,
        ));
    }
    out
}

/// The account the calendars belong to, when its login is an address:
/// Google's primary calendar, Calendly's user, most CalDAV servers'
/// principal. A login that is no address, and a folder of `.ics` files,
/// name no one.
pub fn account_of(account: Option<&LoadedAccount>) -> Option<Account> {
    let handle = Handle::email(account?.login.as_deref()?)?;
    Some(Account { handle, name: None })
}

/// The grid's Source column: the service a person recognizes, where the
/// store says which one it is.
pub fn source_label(account: Option<&LoadedAccount>) -> &'static str {
    let Some(a) = account else {
        return "Calendar";
    };
    let url = a.server_url.as_deref().unwrap_or("");
    match a.method.as_str() {
        "google" => "Google Calendar",
        "calendly" => "Calendly",
        "caldav" if url.contains("fastmail.com") => "Fastmail Calendar",
        "caldav" if url.contains("icloud.com") => "iCloud Calendar",
        _ => "Calendar",
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use datalib_etl_calendar::ical;
    use datalib_etl_calendar::ingest::db::{LoadedCalendar, LoadedIcsObject};
    use datalib_etl_calendar_common::EventShape;
    use datalib_etl_render::processor::Unparsed;

    /// The checked-in TNG `.ics` files, split the way the `ics` method
    /// stores them.
    fn tng() -> Parsed {
        let mut parsed = Parsed::default();
        for name in ["Bridge", "Engineering", "TenForward"] {
            let path =
                format!(
                "{}/datalib/backend/etl/providers/calendar/tests/fixtures/calendar_tng/{name}.ics",
                std::env::var("TEST_SRCDIR").map(|d| format!("{d}/_main")).unwrap_or_else(|_| {
                    concat!(env!("CARGO_MANIFEST_DIR"), "/../../../../..").to_string()
                })
            );
            let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
            let split = ical::split_file(&text);
            parsed.calendars.push(LoadedCalendar {
                id: name.to_string(),
                display_name: split.calendar_name.clone(),
                time_zone: split.time_zone.clone(),
            });
            for e in split.events {
                parsed.ics.push(LoadedIcsObject {
                    id: format!("{name}#{}", e.uid),
                    calendar_id: name.to_string(),
                    uid: e.uid,
                    ics: e.ics,
                });
            }
        }
        parsed
    }

    /// Every calendar the account lists is emitted once, one with no event
    /// too, and an event carries none of them.
    #[test]
    fn every_calendar_is_emitted_once_an_empty_one_too() {
        let mut parsed = tng();
        parsed.calendars.push(LoadedCalendar {
            id: "Holodeck".into(),
            display_name: Some("Holodeck".into()),
            time_zone: None,
        });
        let events = normalize_all(&parsed, "tng_calendar");
        let mut got: Vec<_> = containers(&parsed, &events, "tng_calendar", None)
            .into_iter()
            .map(|n| (n.name.clone(), n.parent_uuid.clone()))
            .collect();
        got.sort();
        let names: Vec<_> = parsed
            .calendars
            .iter()
            .map(|c| (c.display_name.clone(), None))
            .collect();
        let mut want = names;
        want.sort();
        assert_eq!(got, want);
    }

    /// Nine events in the fixture become ten documents: the briefing's
    /// moved occurrence has its own, its cancelled one does not, and the
    /// lecture invitation stands alone.
    #[test]
    fn the_tng_calendars_render_one_document_per_event_and_changed_occurrence() {
        let events = one_per_event(normalize_all(&tng(), "tng_calendar"));
        let titles: Vec<(&str, &str)> = events
            .iter()
            .map(|e| {
                let shape = match e.shape {
                    EventShape::Single => "single",
                    EventShape::Series { .. } => "series",
                    EventShape::Occurrence { .. } => "occurrence",
                };
                (shape, e.title.as_deref().unwrap_or(""))
            })
            .collect();
        assert_eq!(
            titles,
            vec![
                ("series", "Senior staff briefing"),
                ("occurrence", "Senior staff briefing — Borg incursion"),
                ("single", "Reception for the Klingon delegation"),
                ("single", "Shore leave on Risa"),
                ("series", "Officers' poker night"),
                (
                    "occurrence",
                    "Starfleet Academy guest lecture: first contact protocols"
                ),
                ("series", "Warp core maintenance"),
                ("single", "Dilithium shipment arrives"),
                ("series", "Data's activation day"),
            ]
        );
        let uuids: HashSet<&str> = events.iter().map(|e| e.event_uuid.as_str()).collect();
        assert_eq!(uuids.len(), events.len(), "every document has its own id");

        // The reception is on three calendars, and each later copy that
        // differs is a problem of its own.
        let calendar = |name| ids::calendar("tng_calendar", name).uuid;
        let about: Vec<Option<String>> =
            events[2].problems.iter().map(|p| p.thing.clone()).collect();
        assert_eq!(
            about,
            [Some(calendar("Engineering")), Some(calendar("TenForward"))]
        );
    }

    /// A key asked for that no event mints is gone, unless a row would
    /// not read: that row may be the event, and its documents stay.
    #[test]
    fn a_key_no_event_mints_is_gone_only_when_every_row_read() {
        let mut parsed = tng();
        let events = normalize_all(&parsed, "tng_calendar");
        let asked: HashSet<String> =
            [events[0].event_uuid.clone(), "moved-away".to_string()].into();
        assert_eq!(gone_keys(Some(&asked), &events, &parsed), ["moved-away"]);
        assert!(gone_keys(None, &events, &parsed).is_empty());

        parsed.unparsed.push(Unparsed::new(
            "ics_objects",
            "Bridge#garbled",
            "not iCalendar",
        ));
        assert!(gone_keys(Some(&asked), &events, &parsed).is_empty());
    }

    /// An incremental render asked for the calendars' own unit, or the
    /// account's, dropped what that unit reads, as a key no event mints,
    /// right after declaring it: a later change to `accounts` or
    /// `calendars` alone then rendered nothing. Found, for each, by the
    /// sample library's upgrade test.
    #[test]
    fn the_calendars_and_the_accounts_units_are_never_gone() {
        let parsed = tng();
        let events = normalize_all(&parsed, "tng_calendar");
        let asked: HashSet<String> = [CONTAINERS_RENDER_UNIT, PEOPLE_RENDER_UNIT]
            .map(String::from)
            .into();
        assert!(gone_keys(Some(&asked), &events, &parsed).is_empty());
    }

    /// An event's id was minted from its calendar's, so renaming or
    /// moving an `.ics` file re-keyed every event in it, and an invitation
    /// on two calendars was two events. Now it is keyed by its `UID`:
    /// the same event on two calendars is one document, in the first,
    /// filed under the second, reading both copies' rows. A copy saying
    /// something else leaves a note on the page.
    #[test]
    fn an_event_two_calendars_hold_is_one_event_filed_under_both() {
        let mut parsed = tng();
        let shared = parsed
            .ics
            .iter()
            .find(|o| o.calendar_id == "Bridge")
            .expect("a Bridge event")
            .clone();
        let mut copy = LoadedIcsObject {
            id: format!("Engineering#{}", shared.uid),
            calendar_id: "Engineering".into(),
            ..shared.clone()
        };
        parsed.ics.push(copy.clone());
        let id = ids::event("tng_calendar", &shared.uid).uuid;
        let engineering = ids::calendar("tng_calendar", "Engineering").uuid;

        let events = one_per_event(normalize_all(&parsed, "tng_calendar"));
        let held: Vec<&NormalizedEvent> = events.iter().filter(|e| e.event_uuid == id).collect();
        assert_eq!(held.len(), 1);
        let event = held[0];
        assert_eq!(
            event.calendar_uuid,
            ids::calendar("tng_calendar", "Bridge").uuid
        );
        assert_eq!(event.also_on, std::slice::from_ref(&engineering));
        let read: Vec<&str> = event.inputs.iter().map(|i| i.id.as_str()).collect();
        assert!(
            read.contains(&shared.id.as_str()) && read.contains(&copy.id.as_str()),
            "{read:?}"
        );
        assert!(event.problems.is_empty(), "{:?}", event.problems);

        copy.ics = copy.ics.replacen("SUMMARY:", "SUMMARY:Rescheduled ", 1);
        *parsed.ics.last_mut().unwrap() = copy;
        let events = one_per_event(normalize_all(&parsed, "tng_calendar"));
        let event = events.iter().find(|e| e.event_uuid == id).unwrap();
        let notes: Vec<&str> = event.problems.iter().map(|p| p.sample.as_str()).collect();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].ends_with(
            "holds this event too, and its copy says something else; that copy is not shown"
        ));
    }
}

#[cfg(test)]
mod account_tests {
    use super::*;

    fn account(method: &str, login: Option<&str>) -> LoadedAccount {
        LoadedAccount {
            id: method.into(),
            method: method.into(),
            login: login.map(String::from),
            ..Default::default()
        }
    }

    /// A login that is an address is the account's card; a username, a
    /// folder of `.ics` files or no account row names no one.
    #[test]
    fn the_account_is_its_login_when_that_is_an_address() {
        let google = account("google", Some("picard@enterprise.test"));
        assert_eq!(
            account_of(Some(&google)).map(|a| a.handle.as_str().to_string()),
            Some("email:picard@enterprise.test".to_string())
        );
        assert!(account_of(Some(&account("caldav", Some("jlpicard")))).is_none());
        assert!(account_of(Some(&account("ics", None))).is_none());
        assert!(account_of(None).is_none());
    }
}
