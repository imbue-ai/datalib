//! A calendar account's rows as nodes: each event and each changed
//! occurrence, each calendar, and the account's card.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Context as _;
use async_trait::async_trait;
use datalib_etl_calendar_common::{calendar_node, Calendar, EventDocument};
use datalib_etl_contact_common::{
    account_directory, directory_parts, kinds::CONTACT, Account, AccountIds, ContactRenderProfile,
};
use datalib_etl_organize::{
    json, text, Function, NodeParts, Output, Reader, Row, Source, Table, Units,
};
use datalib_etl_render::event::{Changed, Event, EventPage, Series};
use datalib_etl_render::processor::NodeName;
use datalib_handle::Handle;
use datalib_id::Identity;
use datalib_schema::providers::Provider;

use crate::{calendly, google, ics, ids};

/// Bump when what this crate writes for an event changes.
pub const RENDER_VERSION: u32 = 23;

static ACCOUNTS: Table = Table {
    name: "accounts",
    key: "id",
    columns: &[
        text("method"),
        text("server_url"),
        text("principal_href"),
        text("login"),
    ],
};
/// Not `sync_token`, which moves on every sync.
static CALENDARS: Table = Table {
    name: "calendars",
    key: "id",
    columns: &[text("display_name"), text("time_zone")],
};
static ICS: Table = Table {
    name: "ics_objects",
    key: "id",
    columns: &[text("calendar_id"), text("uid"), json("payload")],
};
static GOOGLE: Table = Table {
    name: "google_events",
    key: "id",
    columns: &[text("calendar_id"), json("payload")],
};
static CALENDLY: Table = Table {
    name: "calendly_events",
    key: "id",
    columns: &[text("calendar_id"), json("payload")],
};
static INVITEES: Table = Table {
    name: "calendly_invitees",
    key: "id",
    columns: &[json("payload")],
};

/// Which raw row says which event: one row for each time one does, keyed
/// `<raw row> <n>` for the nth event the raw row holds.
static EVENTS: Table = Table {
    name: "organize_events",
    key: "id",
    columns: &[
        text("raw_table"),
        text("event_uuid").indexed(),
        text("series_uuid").indexed(),
        text("series_id"),
        text("status"),
        text("calendar_id").indexed(),
    ],
};
const EVENTS_SAY: &[(&str, &str)] = &[
    (
        "*",
        "Which raw row says which event. One row for each event in each raw row: an iCalendar \
         object holds a series and each occurrence of it that was changed.",
    ),
    (
        "id",
        "The raw row's `id`, a space, and which of its events this is, from 0000.",
    ),
    ("unit", "The raw row, by its `id` in `raw_table`."),
    (
        "raw_table",
        "The table of the raw store it is in: `ics_objects`, `google_events` or \
         `calendly_events`.",
    ),
    (
        "event_uuid",
        "The event's node, a `datalib_nodes.uuid`. NULL for a cancelled occurrence of a series, \
         which is no node: only a date the series no longer has.",
    ),
    (
        "series_uuid",
        "For one occurrence of a series, the series' node. The node is missing where the \
         download did not include the series.",
    ),
    (
        "series_id",
        "The calendar service's own id for that series.",
    ),
    (
        "status",
        "`confirmed`, `tentative` or `cancelled`; NULL where the raw row does not say.",
    ),
    (
        "calendar_id",
        "The calendar the raw row is on, a `calendars.id` of the raw store.",
    ),
];

/// The tables that hold events.
static RAW: [&Table; 3] = [&ICS, &GOOGLE, &CALENDLY];

static FUNCTIONS: &[Function] = &[
    Function::new("read", Units::Rows(&ICS))
        .and(Units::Rows(&GOOGLE))
        .and(Units::Rows(&CALENDLY))
        .writes(&EVENTS, EVENTS_SAY),
    Function::new("event", Units::Values(&EVENTS, "event_uuid")),
    // An event can name a calendar the listing lacks.
    Function::new("calendar", Units::Rows(&CALENDARS)).and(Units::Values(&EVENTS, "calendar_id")),
    // The account's card, and the place it is in.
    Function::new("account", Units::One("account")),
];

pub struct Calendars {
    pub source_id: String,
}

#[async_trait]
impl Source for Calendars {
    fn id(&self) -> &str {
        &self.source_id
    }
    fn version(&self) -> u32 {
        RENDER_VERSION
    }
    fn raw(&self) -> Vec<&'static Table> {
        vec![&ACCOUNTS, &CALENDARS, &ICS, &GOOGLE, &CALENDLY, &INVITEES]
    }
    fn functions(&self) -> &'static [Function] {
        FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        match name {
            "read" => self.read(unit, read).await,
            "event" => self.event(unit, read).await,
            "calendar" => self.calendar(unit, read).await,
            "account" => self.account(read).await,
            other => anyhow::bail!("no function {other}"),
        }
    }
    fn nodes_of_record(&self, table: &str, record: &str) -> Vec<NodeName> {
        crate::processor::nodes_of_record(&self.source_id, table, record)
    }
}

/// Raw rows already read into events, by raw row.
type Parsed = HashMap<String, Arc<Vec<Event>>>;

fn on(row: &Row) -> anyhow::Result<&str> {
    row.get("calendar_id").context("the row is on no calendar")
}

/// The service a person recognizes, where the store says which it is.
fn source_label(account: Option<&Row>) -> &'static str {
    let of = |column| account.and_then(|a| a.get(column)).unwrap_or("");
    let url = of("server_url");
    match of("method") {
        "google" => "Google Calendar",
        "calendly" => "Calendly",
        "caldav" if url.contains("fastmail.com") => "Fastmail Calendar",
        "caldav" if url.contains("icloud.com") => "iCloud Calendar",
        _ => "Calendar",
    }
}

/// The account the calendars belong to, when its login is an address:
/// Google's primary calendar, Calendly's user, most CalDAV servers'
/// principal. A login that is no address, and a folder of `.ics` files,
/// name no one.
fn owner(account: Option<&Row>) -> Option<Account> {
    let handle = Handle::email(account?.get("login")?)?;
    Some(Account { handle, name: None })
}

/// The events of an iCalendar object: a series and each changed occurrence
/// of it, or one event.
fn ics_events(row: &Row, zone: Option<&str>, read: &Reader) -> anyhow::Result<Arc<Vec<Event>>> {
    let Some(says) = read.json(row, "payload") else {
        return Ok(Arc::default());
    };
    let uid = row.get("uid").unwrap_or_default();
    let vevents = says["ics"].as_str();
    let vevents = ics::vevents(vevents.context("the payload holds no `ics` text")?);
    let events = vevents.iter().filter_map(|v| ics::event(uid, v, zone));
    Ok(Arc::new(events.collect()))
}

impl Calendars {
    fn id_of(&self, event: &Event) -> Identity {
        match event.series {
            Some(_) => ids::occurrence(&self.source_id, &event.id),
            None => ids::event(&self.source_id, &event.id),
        }
    }

    /// The events the raw row `id` of `table` holds, and the calendar they
    /// are on. An iCalendar object is parsed once for a batch, since each
    /// occurrence it holds is a unit that asks.
    async fn events(
        &self,
        table: &'static Table,
        id: &str,
        read: &Reader,
    ) -> anyhow::Result<(String, Arc<Vec<Event>>)> {
        let Some(row) = read.get(table, id).await? else {
            return Ok(Default::default());
        };
        let calendar = on(&row)?.to_string();
        if table.name == "ics_objects" {
            let zone = self.calendar_of(&calendar, read).await?.time_zone;
            let events = read.once(&row, || ics_events(&row, zone.as_deref(), read));
            return match &*events {
                Ok(events) => Ok((calendar, events.clone())),
                Err(why) => anyhow::bail!("{why:#}"),
            };
        }
        let Some(says) = read.json(&row, "payload") else {
            return Ok(Default::default());
        };
        let events: Vec<Event> = match table.name {
            "google_events" => google::event(&says).into_iter().collect(),
            "calendly_events" => {
                let zone = self.calendar_of(&calendar, read).await?.time_zone;
                let invitees = read.get(&INVITEES, id).await?;
                let invitees = invitees.and_then(|row| read.json(&row, "payload"));
                let invitees = invitees.as_ref().and_then(|p| p["invitees"].as_array());
                let invitees = invitees.map_or(&[][..], Vec::as_slice);
                let accounts = read.whole(&ACCOUNTS).await?;
                let owner = accounts.first().and_then(|a| a.get("principal_href"));
                let event = calendly::event(&says, invitees, owner, zone.as_deref());
                event.into_iter().collect()
            }
            other => anyhow::bail!("{other} holds no events"),
        };
        Ok((calendar, Arc::new(events)))
    }

    async fn read(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let mut rows = Vec::new();
        for table in RAW {
            let (calendar, events) = self.events(table, unit, read).await?;
            rows.extend(events.iter().enumerate().map(|(n, e)| {
                let gone = e.is_cancelled() && e.series.is_some();
                let series = e.series.as_deref();
                let series_uuid = series.map(|s| ids::event(&self.source_id, s).uuid);
                EVENTS
                    .row(format!("{unit} {n:04}"))
                    .set("raw_table", table.name.to_string())
                    .set("event_uuid", (!gone).then(|| self.id_of(e).uuid))
                    .set("series_uuid", series_uuid)
                    .set("series_id", series.map(str::to_string))
                    .set("status", e.status.clone())
                    .set("calendar_id", calendar.clone())
            }));
        }
        Ok(Output::rows(rows))
    }

    /// The event a row of [`EVENTS`] names. The occurrences of one series
    /// are often in one raw row, which `parsed` keeps from being read into
    /// events again for each.
    async fn event_of(
        &self,
        row: &Row,
        parsed: &mut Parsed,
        read: &Reader,
    ) -> anyhow::Result<Event> {
        let (id, n) = row.key().rsplit_once(' ').context("it names no raw row")?;
        let table = RAW
            .into_iter()
            .find(|t| Some(t.name) == row.get("raw_table"));
        let table = table.context("it names no raw table")?;
        if !parsed.contains_key(id) {
            parsed.insert(id.to_string(), self.events(table, id, read).await?.1);
        }
        let event = parsed[id].get(n.parse::<usize>()?);
        let event = event.with_context(|| format!("raw row {id} holds no event {n}"))?;
        Ok(event.clone())
    }

    async fn calendar_of(&self, id: &str, read: &Reader) -> anyhow::Result<Calendar> {
        let row = read.get(&CALENDARS, id).await?;
        let of = |column| row.as_ref().and_then(|r| r.get(column)).map(str::to_string);
        Ok(Calendar {
            id: ids::calendar(&self.source_id, id),
            name: of("display_name").unwrap_or_else(|| id.to_string()),
            time_zone: of("time_zone"),
        })
    }

    /// The event as the first calendar to hold it has it, filed under the
    /// others.
    async fn event(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let held = read.list(&EVENTS, "event_uuid", unit).await?;
        let Some((home, others)) = held.split_first() else {
            return Ok(Output::default());
        };
        let mut parsed = Parsed::new();
        let event = self.event_of(home, &mut parsed, read).await?;
        let on_calendar = on(home)?;
        let (mut also_on, mut differs_on) = (Vec::new(), Vec::new());
        for row in others
            .iter()
            .filter(|r| r.get("calendar_id") != Some(on_calendar))
        {
            let copy = self.event_of(row, &mut parsed, read).await?;
            let calendar = self.calendar_of(on(row)?, read).await?;
            also_on.push(calendar.id.uuid);
            if !event.agrees_with(&copy) {
                differs_on.push(calendar.name);
            }
        }
        // Its relatives, as the same calendar has them.
        let here = |r: &&Row| r.get("calendar_id") == Some(on_calendar);
        let mut series = None;
        if let Some(uuid) = home.get("series_uuid") {
            let rows = read.list(&EVENTS, "event_uuid", uuid).await?;
            if let Some(row) = rows.iter().find(here) {
                let title = self.event_of(row, &mut parsed, read).await?.title;
                let uuid = uuid.to_string();
                series = Some(Series { uuid, title });
            }
        }
        let (mut changed, mut cancelled) = (Vec::new(), Vec::new());
        if event.repeats() {
            let rows = read.list(&EVENTS, "series_uuid", unit).await?;
            for row in rows.iter().filter(here) {
                let o = self.event_of(row, &mut parsed, read).await?;
                let Some(was) = o.original_start else {
                    continue;
                };
                match row.get("event_uuid") {
                    None => cancelled.push(was),
                    Some(uuid) => changed.push(Changed {
                        uuid: uuid.to_string(),
                        was,
                        now: o.start,
                        title: o.title,
                    }),
                }
            }
        }
        let calendar = self.calendar_of(on_calendar, read).await?;
        changed.sort_by_key(|o| o.was.key(calendar.time_zone.as_deref()));
        let document = EventDocument {
            id: self.id_of(&event),
            page: EventPage {
                event,
                calendar: calendar.name.clone(),
                time_zone: calendar.time_zone.clone(),
                series,
                changed,
                cancelled,
                differs_on,
            },
            also_on,
            calendar,
        };
        let accounts = read.whole(&ACCOUNTS).await?;
        let node = document.node(&self.source_id, source_label(accounts.first()))?;
        Ok(Output::nodes([node]))
    }

    async fn calendar(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let calendar = self.calendar_of(unit, read).await?;
        let accounts = read.whole(&ACCOUNTS).await?;
        let account = accounts.first();
        let login = account.and_then(|a| a.get("login")).map(str::to_string);
        let node = calendar_node(&self.source_id, &calendar, login);
        let place = NodeParts::place(&node, Provider::Calendar, source_label(account))?;
        Ok(Output::nodes([place]))
    }

    async fn account(&self, read: &Reader) -> anyhow::Result<Output> {
        let accounts = read.whole(&ACCOUNTS).await?;
        let account = accounts.first();
        let profile = ContactRenderProfile {
            provider: Provider::Calendar,
            source_label: source_label(account).to_string(),
            contact_kind: CONTACT,
            contact_entity_kind: ids::KIND_USER,
            render_version: RENDER_VERSION,
        };
        let source_id = &self.source_id;
        let (places, cards) =
            account_directory(owner(account).as_ref(), source_id, |h| AccountIds {
                people: ids::people(source_id).uuid,
                card: ids::user(source_id, h.as_str()).uuid,
            });
        let nodes = directory_parts(&profile, &places, &cards, source_id)?;
        Ok(Output::nodes(nodes))
    }
}

#[cfg(test)]
mod tests;
