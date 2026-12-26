//! What each entry, each day that has one and each child comes to.

use anyhow::{Context, Result};
use async_trait::async_trait;
use datalib_etl_organize::{json, text, Function, Output, Reader, Source, Table, Units};
use datalib_time::NamedZone;

use crate::render::{id_of, wall_clock, Account, Person};

/// Bump when what this crate writes for the same rows changes.
pub const RENDER_VERSION: u32 = 5;

static KIDS: Table = Table {
    name: "kids",
    key: "id",
    columns: &[json("payload")],
};
static USERS: Table = Table {
    name: "users",
    key: "id",
    columns: &[json("payload")],
};
static ENTRIES: Table = Table {
    name: "entries",
    key: "id",
    columns: &[json("payload")],
};

/// Which child and which of their days an entry is in.
static FILED: Table = Table {
    name: "organize_filed",
    key: "entry_id",
    columns: &[
        text("kid").indexed(),
        // The child's id and the date, which is empty for an entry that
        // has none.
        text("kid_and_day").indexed(),
    ],
};

static FUNCTIONS: [Function; 3] = [
    Function::new("entry", Units::Rows(&ENTRIES)).writes(&FILED),
    Function::new("day", Units::Values(&FILED, "kid_and_day")),
    Function::new("kid", Units::Values(&FILED, "kid")),
];

pub struct BabyConnect {
    account: Account,
    time_zone: Option<String>,
}

impl BabyConnect {
    /// `time_zone` is the IANA name of the one its entries' clocks are in.
    pub fn new(source_id: String, time_zone: Option<String>) -> Self {
        let zone = time_zone.as_deref().and_then(NamedZone::get);
        BabyConnect {
            account: Account { source_id, zone },
            time_zone,
        }
    }
}

#[async_trait]
impl Source for BabyConnect {
    fn id(&self) -> &str {
        &self.account.source_id
    }
    fn version(&self) -> u32 {
        RENDER_VERSION
    }
    fn params(&self) -> String {
        format!("times in {:?}", self.time_zone)
    }
    fn raw(&self) -> Vec<&'static Table> {
        vec![&KIDS, &USERS, &ENTRIES]
    }
    fn functions(&self) -> &'static [Function] {
        &FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> Result<Output> {
        let account = &self.account;
        match name {
            "entry" => {
                let row = read.get(&ENTRIES, unit).await?;
                let Some(entry) = row.and_then(|row| read.json(&row, "payload")) else {
                    return Ok(Output::default());
                };
                let Some(kid) = id_of(&entry, "Kid") else {
                    return Ok(Output::default());
                };
                let by = match id_of(&entry, "By") {
                    Some(by) => {
                        let row = read.get(&USERS, &by).await?;
                        let user = row.and_then(|row| read.json(&row, "payload"));
                        Some(Person::of(&by, user.as_ref()))
                    }
                    None => None,
                };
                let day = wall_clock(&entry).map(|w| w.date().to_string());
                let day = day.unwrap_or_default();
                let filed = FILED.row(unit).set("kid", kid.clone());
                Ok(Output {
                    rows: vec![filed.set("kid_and_day", format!("{kid} {day}"))],
                    nodes: vec![account.entry(unit, &entry, by, &kid, &day)?],
                })
            }
            "day" => {
                let (kid, day) = unit.rsplit_once(' ').context("a day names its child")?;
                Ok(Output::nodes([account.day(kid, day)?]))
            }
            "kid" => {
                let row = read.get(&KIDS, unit).await?;
                let kid = row.and_then(|row| read.json(&row, "payload"));
                let held = read.adds_up(&account.kid_uuid(unit)).await?;
                Ok(Output::nodes([account.kid(unit, kid.as_ref(), &held)?]))
            }
            other => anyhow::bail!("no function {other}"),
        }
    }
}
