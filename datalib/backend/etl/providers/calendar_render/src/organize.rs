//! A calendar account's rows as nodes. One event can be on two calendars,
//! and one iCalendar object holds a series and its changed occurrences,
//! so each kind of row first says which events it holds a copy of
//! ([`COPIES`]); an event is then the first of its copies, filed under
//! the calendars of the others.

use anyhow::Context as _;
use async_trait::async_trait;
use datalib_etl_calendar::ingest::db::{
    LoadedAccount, LoadedCalendlyEvent, LoadedGoogleEvent, LoadedIcsObject,
};
use datalib_etl_calendar::ingest::schema_raw::event_pk;
use datalib_etl_calendar_common::{calendar_node, kinds, EventShape, NormalizedEvent};
use datalib_etl_contact_common::{account_directory, kinds::CONTACT, AccountIds};
use datalib_etl_organize::{
    int, json, text, Filing, Node, Organize, Output, Reader, Row, Source, Table, Units, FILINGS,
    NODES,
};

use crate::render::render::{account_of, CalendarInfo};
use crate::render::{calendly, google, ics, ids};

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
/// The tables whose rows hold events, in the order their copies rank.
static EVENTS_IN: [&Table; 3] = [&ICS, &GOOGLE, &CALENDLY];
/// One event as one raw row holds it.
static COPIES: Table = Table {
    name: "organize_event_copies",
    key: "id",
    columns: &[
        text("event").indexed(),
        text("calendar_id").indexed(),
        text("raw_table"),
        text("raw_key"),
        int("nth"),
        text("kind"),
        text("title"),
        text("start"),
        text("entity_kind"),
        text("upstream_id"),
    ],
};

pub fn source(source_id: &str) -> Source {
    let id = || source_id.to_string();
    Source {
        raw: vec![&ACCOUNTS, &CALENDARS, &ICS, &GOOGLE, &CALENDLY],
        functions: vec![
            Box::new(Copies { source_id: id() }),
            Box::new(Events { source_id: id() }),
            Box::new(Calendars { source_id: id() }),
            Box::new(AccountCard { source_id: id() }),
        ],
        shared: vec![&NODES, &FILINGS],
        ..Source::of(source_id)
    }
}

struct Copies {
    source_id: String,
}

impl Copies {
    async fn calendar(&self, read: &Reader, id: &str) -> anyhow::Result<CalendarInfo> {
        let row = read.get(&CALENDARS, id).await?;
        let of = |c: &str| row.as_ref().and_then(|r| r.get(c)).map(str::to_string);
        Ok(CalendarInfo {
            uuid: ids::calendar(&self.source_id, id).uuid,
            upstream_id: id.to_string(),
            label: of("display_name").unwrap_or_else(|| id.to_string()),
            time_zone: of("time_zone"),
        })
    }

    /// The events `row` holds.
    async fn held(&self, row: &Row, read: &Reader) -> anyhow::Result<Vec<NormalizedEvent>> {
        let calendar_id = row.get("calendar_id").unwrap_or_default().to_string();
        let calendar = self.calendar(read, &calendar_id).await?;
        let payload = row.json("payload")?.context("the row has no payload")?;
        let id = row.key().to_string();
        if row.is_of(&ICS) {
            let text = payload["ics"].as_str();
            let object = LoadedIcsObject {
                id,
                calendar_id,
                uid: row.get("uid").unwrap_or_default().to_string(),
                ics: text.context("the payload holds no `ics` text")?.to_string(),
            };
            return Ok(ics::normalize(&self.source_id, &object, &calendar));
        }
        if row.is_of(&GOOGLE) {
            let own = LoadedGoogleEvent {
                id,
                calendar_id: calendar_id.clone(),
                event: payload,
            };
            // An occurrence with no title of its own goes by its series'.
            let series = match own.event["recurringEventId"].as_str() {
                Some(of) => {
                    let id = event_pk(&calendar_id, of);
                    let row = read.get(&GOOGLE, &id).await?;
                    row.map(|r| r.json("payload"))
                        .transpose()?
                        .flatten()
                        .map(|event| LoadedGoogleEvent {
                            id,
                            calendar_id,
                            event,
                        })
                }
                None => None,
            };
            let rows: Vec<&LoadedGoogleEvent> =
                std::iter::once(&own).chain(series.as_ref()).collect();
            let mut events = google::normalize(&self.source_id, &rows, &calendar);
            events.truncate(events.len() - usize::from(series.is_some()));
            return Ok(events);
        }
        let event = LoadedCalendlyEvent {
            id,
            calendar_id,
            event: payload,
            invitees: None,
        };
        let event = calendly::normalize(&self.source_id, &event, &calendar, None);
        Ok(event.into_iter().collect())
    }
}

#[async_trait]
impl Organize for Copies {
    fn name(&self) -> &'static str {
        "copy"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        EVENTS_IN.map(Units::Rows).to_vec()
    }
    fn helpers(&self) -> Vec<&'static Table> {
        vec![&COPIES]
    }
    async fn build(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let mut out = Vec::new();
        for table in EVENTS_IN {
            let Some(row) = read.get(table, unit).await? else {
                continue;
            };
            for (n, e) in self.held(&row, read).await?.into_iter().enumerate() {
                let start = e.start.as_ref();
                let start = start.and_then(|t| t.instant(e.calendar_time_zone.as_deref()).ok());
                let kind = match e.shape {
                    EventShape::Single => kinds::EVENT,
                    EventShape::Series { .. } => kinds::RECURRING_EVENT,
                    EventShape::Occurrence { .. } => kinds::CHANGED_OCCURRENCE,
                };
                out.push(
                    COPIES
                        .row(format!("{} {unit} {n}", table.name))
                        .set("event", e.event_uuid)
                        .set("calendar_id", e.calendar_upstream_id)
                        .set("raw_table", table.name.to_string())
                        .set("raw_key", unit.to_string())
                        .set("nth", n.to_string())
                        .set("kind", kind.label().to_string())
                        .set("title", e.title)
                        .set("start", start.map(|i| i.at.to_rfc3339()))
                        .set("entity_kind", e.upstream_entity_kind.to_string())
                        .set("upstream_id", e.upstream_id),
                );
            }
        }
        Ok(Output::rows(out))
    }
}

struct Events {
    source_id: String,
}

#[async_trait]
impl Organize for Events {
    fn name(&self) -> &'static str {
        "event"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::Values(&COPIES, "event")]
    }
    async fn build(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let mut copies = read.list(&COPIES, "event", unit).await?;
        // By table as the copies' own function lists them, then calendar.
        copies.sort_by_cached_key(|c| {
            let own = |column: &str| c.get(column).unwrap_or_default().to_string();
            let table = own("raw_table");
            (
                EVENTS_IN.iter().position(|t| t.name == table),
                own("raw_key"),
                own("nth"),
            )
        });
        let Some(first) = copies.first() else {
            return Ok(Output::default());
        };
        let of = |column: &str| first.get(column).map(str::to_string);
        let on = |c: &Row| {
            ids::calendar(
                &self.source_id,
                c.get("calendar_id").expect("a copy's calendar"),
            )
            .uuid
        };
        let home = on(first);
        let mut also: Vec<String> = copies.iter().map(&on).filter(|c| *c != home).collect();
        also.sort();
        also.dedup();
        let raw_table = EVENTS_IN
            .into_iter()
            .find(|t| Some(t.name) == first.get("raw_table"));
        let node = Node {
            uuid: unit.to_string(),
            kind: of("kind").unwrap_or_default(),
            name: of("title").or(Some("(untitled event)".into())),
            parent_uuid: Some(home),
            is_document: true,
            created_at: of("start"),
            entity_kind: of("entity_kind").unwrap_or_default(),
            upstream_id: of("upstream_id").unwrap_or_default(),
            raw: raw_table.map(|t| (t.name, of("raw_key").unwrap_or_default())),
            ..Node::default()
        };
        let filed = also.into_iter().map(|under_uuid| {
            Filing {
                node_uuid: unit.to_string(),
                under_uuid,
            }
            .row()
        });
        Ok(Output::rows(std::iter::once(node.row()).chain(filed)))
    }
}

struct Calendars {
    source_id: String,
}

#[async_trait]
impl Organize for Calendars {
    fn name(&self) -> &'static str {
        "calendar"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![
            Units::Rows(&CALENDARS),
            // An event can name a calendar the listing lacks.
            Units::Values(&COPIES, "calendar_id"),
        ]
    }
    async fn build(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let row = read.get(&CALENDARS, unit).await?;
        let label = row.as_ref().and_then(|r| r.get("display_name"));
        let id = ids::calendar(&self.source_id, unit);
        let node = calendar_node(
            &self.source_id,
            &id.uuid,
            label.unwrap_or(unit),
            ids::KIND_CALENDAR,
            unit,
            None,
        );
        Ok(Output::rows(vec![Node {
            raw: Some((CALENDARS.name, unit.to_string())),
            ..Node::of(&node)
        }
        .row()]))
    }
}

/// The account's card, and the place it is in.
struct AccountCard {
    source_id: String,
}

#[async_trait]
impl Organize for AccountCard {
    fn name(&self) -> &'static str {
        "account"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::One("account")]
    }
    async fn build(&self, _: &str, read: &Reader) -> anyhow::Result<Output> {
        let rows = read.whole(&ACCOUNTS).await?;
        let account = rows.first().map(|r| {
            let of = |column: &str| r.get(column).map(str::to_string);
            LoadedAccount {
                id: r.key().to_string(),
                method: of("method").unwrap_or_default(),
                server_url: of("server_url"),
                principal_href: of("principal_href"),
                login: of("login"),
            }
        });
        let account = account_of(account.as_ref());
        let (places, cards) =
            account_directory(account.as_ref(), &self.source_id, |h| AccountIds {
                people: ids::people(&self.source_id).uuid,
                card: ids::user(&self.source_id, h.as_str()).uuid,
            });
        let card = cards.into_iter().map(|c| Node {
            uuid: c.doc_uuid,
            kind: CONTACT.label().to_string(),
            name: Some(
                c.contact
                    .key
                    .split_once(':')
                    .map_or("", |k| k.1)
                    .to_string(),
            ),
            parent_uuid: places.first().map(|p| p.uuid.clone()),
            is_document: true,
            entity_kind: ids::KIND_USER.to_string(),
            upstream_id: c.contact.key,
            raw: rows.first().map(|r| (ACCOUNTS.name, r.key().to_string())),
            ..Node::default()
        });
        Ok(Output::rows(
            places.iter().map(Node::of).chain(card).map(Node::row),
        ))
    }
}
