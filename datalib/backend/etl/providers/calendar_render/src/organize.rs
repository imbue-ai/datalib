//! A calendar account's rows as nodes: each event and each changed
//! occurrence, each calendar, and the account's card.

use anyhow::Context as _;
use async_trait::async_trait;
use datalib_etl_calendar_common::{calendar_node, Calendar, Event, EventDocument};
use datalib_etl_contact_common::{
    account_directory, directory_parts, kinds::CONTACT, Account, AccountIds, ContactRenderProfile,
};
use datalib_etl_organize::{
    json, text, Function, NodeParts, Output, Reader, Row, Source, Table, Units,
};
use datalib_etl_render::processor::NodeName;
use datalib_handle::Handle;
use datalib_id::Identity;
use datalib_schema::providers::Provider;

use crate::{calendly, google, ics, ids};

/// Bump when what this crate writes for an event changes.
pub const RENDER_VERSION: u32 = 22;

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

/// Each event as each calendar that holds it has it, whichever service it
/// is from: one row for each a raw row says something of.
static EVENTS: Table = Table {
    name: "organize_events",
    key: "id",
    columns: &[
        // The event's uuid. A cancelled occurrence has none: it is no
        // node, only a date its series no longer has.
        text("event").indexed(),
        // The uuid of the series it is an occurrence of.
        text("series").indexed(),
        text("calendar_id").indexed(),
        // The `Event`, so that no raw row is parsed twice.
        json("says"),
    ],
};

static FUNCTIONS: &[Function] = &[
    Function::new("read", Units::Rows(&ICS))
        .and(Units::Rows(&GOOGLE))
        .and(Units::Rows(&CALENDLY))
        .writes(&EVENTS),
    Function::new("event", Units::Values(&EVENTS, "event")),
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

fn payload(row: &Row) -> anyhow::Result<serde_json::Value> {
    row.json("payload")?.context("the row has no payload")
}

fn says(row: &Row) -> anyhow::Result<Event> {
    let event = row.get("says").context("the row says nothing")?;
    Ok(serde_json::from_str(event)?)
}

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

impl Calendars {
    fn id_of(&self, event: &Event) -> Identity {
        match event.series {
            Some(_) => ids::occurrence(&self.source_id, &event.id),
            None => ids::event(&self.source_id, &event.id),
        }
    }

    async fn read(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let mut events: Vec<(String, Event)> = Vec::new();
        if let Some(row) = read.get(&ICS, unit).await? {
            let calendar = on(&row)?.to_string();
            let zone = self.calendar_of(&calendar, read).await?.time_zone;
            let (uid, says) = (row.get("uid").unwrap_or_default(), payload(&row)?);
            let ics = says["ics"].as_str();
            let vevents = ics::vevents(ics.context("the payload holds no `ics` text")?);
            let read = vevents
                .iter()
                .filter_map(|v| ics::event(uid, v, zone.as_deref()));
            events.extend(read.map(|e| (calendar.clone(), e)));
        }
        if let Some(row) = read.get(&GOOGLE, unit).await? {
            let calendar = on(&row)?.to_string();
            events.extend(google::event(&payload(&row)?).map(|e| (calendar, e)));
        }
        if let Some(row) = read.get(&CALENDLY, unit).await? {
            let calendar = on(&row)?.to_string();
            let zone = self.calendar_of(&calendar, read).await?.time_zone;
            let invitees = read.get(&INVITEES, unit).await?;
            let invitees = invitees.as_ref().map(payload).transpose()?;
            let invitees = invitees.as_ref().and_then(|p| p["invitees"].as_array());
            let accounts = read.whole(&ACCOUNTS).await?;
            let owner = accounts.first().and_then(|a| a.get("principal_href"));
            let invitees = invitees.map_or(&[][..], Vec::as_slice);
            let event = calendly::event(&payload(&row)?, invitees, owner, zone.as_deref());
            events.extend(event.map(|e| (calendar, e)));
        }
        let rows = events.into_iter().enumerate().map(|(n, (calendar, e))| {
            let gone = e.is_cancelled() && e.series.is_some();
            let series = e.series.as_deref();
            let series = series.map(|s| ids::event(&self.source_id, s).uuid);
            let row = EVENTS
                .row(format!("{unit} {n:04}"))
                .set("event", (!gone).then(|| self.id_of(&e).uuid))
                .set("series", series)
                .set("calendar_id", calendar);
            Ok(row.set("says", serde_json::to_string(&e)?))
        });
        Ok(Output::rows(rows.collect::<anyhow::Result<Vec<_>>>()?))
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
        let held = read.list(&EVENTS, "event", unit).await?;
        let Some((home, others)) = held.split_first() else {
            return Ok(Output::default());
        };
        let (event, on_calendar) = (says(home)?, on(home)?);
        let mut copies: Vec<(Calendar, Event)> = Vec::new();
        for row in others
            .iter()
            .filter(|r| r.get("calendar_id") != Some(on_calendar))
        {
            copies.push((self.calendar_of(on(row)?, read).await?, says(row)?));
        }
        // Its relatives, as the same calendar has them.
        let here = |r: &Row| r.get("calendar_id") == Some(on_calendar);
        let mut series = None;
        if let Some(of) = home.get("series") {
            let rows = read.list(&EVENTS, "event", of).await?;
            let row = rows.iter().find(|r| here(r));
            series = row.map(|r| Ok::<_, anyhow::Error>((of.to_string(), says(r)?)));
        }
        let mut occurrences = Vec::new();
        if event.repeats() {
            let rows = read.list(&EVENTS, "series", unit).await?;
            for row in rows.iter().filter(|r| here(r)) {
                occurrences.push((row.get("event").map(str::to_string), says(row)?));
            }
        }
        let document = EventDocument {
            id: self.id_of(&event),
            calendar: self.calendar_of(on_calendar, read).await?,
            event,
            copies,
            series: series.transpose()?,
            occurrences,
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
