//! Baby Connect's rows as nodes: each entry in its day, each day in its
//! child. An entry names its child and its day only inside its payload,
//! so the first function writes them where the others can list by them.

use anyhow::Context as _;
use async_trait::async_trait;
use datalib_etl_organize::{
    json, text, Node, Organize, Output, Reader, Source, Table, Units, FILINGS, NODES,
};
use datalib_etl_render::kinds::PART;
use datalib_handle::Handle;
use datalib_time::NamedZone;
use serde_json::Value;

use crate::render::{entry_time, wall_clock};
use crate::store::{id_of, str_of};
use crate::{ids, kinds};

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
/// Where each entry is filed: its child, and its child's day.
static ENTRY_DAYS: Table = Table {
    name: "organize_entry_days",
    key: "entry",
    columns: &[text("kid").indexed(), text("day").indexed(), text("at")],
};

const UNDATED: &str = "undated";

pub fn source(source_id: &str, time_zone: Option<&str>) -> Source {
    let id = || source_id.to_string();
    Source {
        raw: vec![&KIDS, &USERS, &ENTRIES],
        functions: vec![
            Box::new(Entries {
                source_id: id(),
                zone: time_zone.and_then(NamedZone::get),
            }),
            Box::new(Days { source_id: id() }),
            Box::new(Children { source_id: id() }),
        ],
        shared: vec![&NODES, &FILINGS],
        params: format!("time_zone={}", time_zone.unwrap_or_default()),
        ..Source::of(source_id)
    }
}

/// A day of a child, as one text: the two halves are ids and dates, which
/// hold no `|`.
fn day_key(kid: &str, day: &str) -> String {
    format!("{kid}|{day}")
}

struct Entries {
    source_id: String,
    zone: Option<NamedZone>,
}

#[async_trait]
impl Organize for Entries {
    fn name(&self) -> &'static str {
        "entry"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::Rows(&ENTRIES)]
    }
    fn helpers(&self) -> Vec<&'static Table> {
        vec![&ENTRY_DAYS]
    }
    async fn build(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let row = read.get(&ENTRIES, unit).await?;
        let Some(entry) = row.map(|r| r.json("payload")).transpose()?.flatten() else {
            return Ok(Output::default());
        };
        let Some(kid) = id_of(&entry, "Kid") else {
            return Ok(Output::default());
        };
        let author_handle = match id_of(&entry, "By") {
            Some(by) => match read.get(&USERS, &by).await? {
                Some(user) => user
                    .json("payload")?
                    .as_ref()
                    .and_then(|u| str_of(u, "Email"))
                    .and_then(Handle::email),
                None => None,
            },
            None => None,
        };
        let day = wall_clock(&entry).map_or(UNDATED.to_string(), |w| w.date().to_string());
        let at = entry_time(&entry, self.zone.as_ref());
        let id = ids::entry(&self.source_id, unit, at.as_deref());
        let cat = entry.get("Cat").and_then(Value::as_i64);
        let node = Node {
            parent_uuid: Some(ids::part(&self.source_id, &kid, &["day", &day]).uuid),
            created_at: at.clone(),
            author_handle: author_handle.map(|h| h.as_str().to_string()),
            raw: Some((ENTRIES.name, unit.to_string())),
            ..Node::new(&id, kinds::of_category(cat))
        };
        let filed = ENTRY_DAYS
            .row(unit)
            .set("day", day_key(&kid, &day))
            .set("kid", kid)
            .set("at", at);
        Ok(Output::rows(vec![node.row(), filed]))
    }
}

struct Days {
    source_id: String,
}

#[async_trait]
impl Organize for Days {
    fn name(&self) -> &'static str {
        "day"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::Values(&ENTRY_DAYS, "day")]
    }
    async fn build(&self, unit: &str, _: &Reader) -> anyhow::Result<Output> {
        let (kid, day) = unit.split_once('|').context("a day with no child")?;
        let name = match day {
            UNDATED => "Undated",
            day => day,
        };
        let id = ids::part(&self.source_id, kid, &["day", day]);
        Ok(Output::rows(vec![Node {
            name: Some(name.to_string()),
            parent_uuid: Some(ids::kid(&self.source_id, kid).uuid),
            ..Node::new(&id, PART)
        }
        .row()]))
    }
}

struct Children {
    source_id: String,
}

#[async_trait]
impl Organize for Children {
    fn name(&self) -> &'static str {
        "child"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::Values(&ENTRY_DAYS, "kid")]
    }
    async fn build(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let span = read.ends(&ENTRY_DAYS, "kid", unit, "at").await?;
        let kid = read.get(&KIDS, unit).await?;
        let kid = kid.map(|r| r.json("payload")).transpose()?.flatten();
        let name = kid.as_ref().and_then(|k| str_of(k, "Name"));
        Ok(Output::rows(vec![Node {
            name: Some(name.map_or(format!("Child {unit}"), str::to_string)),
            is_document: true,
            is_place: true,
            created_at: span.map(|s| s.first),
            raw: Some((KIDS.name, unit.to_string())),
            ..Node::new(&ids::kid(&self.source_id, unit), kinds::CHILD)
        }
        .row()]))
    }
}
