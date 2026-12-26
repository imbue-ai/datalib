//! What each of Garmin's records comes to. A day, an activity, a device
//! and a record each make their own node; the pages that hold or add them
//! up are made from what is read here.

use anyhow::Result;
use async_trait::async_trait;
use datalib_etl_organize::{text, Function, Output, Reader, Row, Source, Table, Units};
use serde_json::Value;

use crate::activities::Activity;
use crate::daily::{Day, Days};
use crate::pages::Pages;
use crate::records::Item;
use crate::tables::{
    fit_of, Device, WeighIn, Who, ACCOUNT, ACTIVITIES, DAILY, DETAILS, DEVICES, FILES, ITEMS,
    PROFILE, WEIGH_INS,
};

/// Bump when what this crate writes for the same rows changes.
pub const RENDER_VERSION: u32 = 13;

/// What each of Garmin's metrics said of a day, where that is anything the
/// pages show.
static MEASURED: Table = Table {
    name: "organize_measured",
    key: "id",
    columns: &[
        // A calendar date.
        text("day").indexed(),
        // Seconds east of UTC the day was lived in.
        text("offset_secs"),
        // JSON: each value by its name in this crate's `daily.rs`.
        text("measured"),
    ],
};

static FUNCTIONS: [Function; 8] = [
    Function::new("metric", Units::Rows(&DAILY)).writes(&MEASURED),
    Function::new("day", Units::Values(&MEASURED, "day")),
    Function::new("days", Units::One("days")),
    Function::new("activity", Units::Rows(&ACTIVITIES)),
    Function::new("record", Units::Rows(&ITEMS)),
    Function::new("records", Units::One("records")),
    Function::new("device", Units::Rows(&DEVICES)),
    Function::new("overview", Units::One("overview")),
];

pub struct Garmin {
    pub source_id: String,
}

fn row_of(id: &str, date: &str, day: &Day) -> Result<Row> {
    let offset = day.offset_secs.map(|s| s.to_string());
    let measured = serde_json::to_string(&day.values)?;
    let row = MEASURED.row(id).set("day", date.to_string());
    Ok(row.set("offset_secs", offset).set("measured", measured))
}

/// What the row `id` measured. It makes no page, so it doesn't read whose
/// account this is: each unit's reads are kept, and there is one of these for
/// every metric of every day.
async fn metric(id: &str, read: &Reader) -> Result<Output> {
    let row = read.get(&DAILY, id).await?;
    let said = row.and_then(|row| Some((read.json(&row, "said")?, row)));
    let Some((said, row)) = said else {
        return Ok(Output::default());
    };
    let day = Day::of(row.get("metric").unwrap_or_default(), &said);
    let date = row.get("calendar_date").unwrap_or_default();
    let row = (!day.values.is_empty()).then(|| row_of(id, date, &day));
    Ok(Output::rows(row.transpose()?))
}

/// The days `rows` are of.
fn days_of(rows: &[Row]) -> Result<Days> {
    let mut days = Days::new();
    for row in rows {
        let day = days.entry(row.get("day").unwrap_or_default().to_string());
        day.or_default().add(Day {
            values: serde_json::from_str(row.get("measured").unwrap_or("{}"))?,
            offset_secs: row.number("offset_secs")?,
        });
    }
    Ok(days)
}

/// The payload of each of `rows`, but one that will not read, which is
/// reported.
fn payloads<'r>(read: &'r Reader, rows: &'r [Row]) -> impl Iterator<Item = (&'r Row, Value)> {
    let each = rows.iter();
    each.filter_map(|row| Some((row, read.json(row, "payload")?)))
}

/// The activity `row` is, as its listing and its details say; none where
/// either will not read, which is reported.
async fn activity(read: &Reader, id: &str) -> Result<Option<Activity>> {
    let row = read.get(&ACTIVITIES, id).await?;
    let Some(listing) = row.and_then(|row| read.json(&row, "payload")) else {
        return Ok(None);
    };
    let detail = match read.get(&DETAILS, id).await? {
        Some(row) => match read.json(&row, "payload") {
            Some(detail) => detail,
            None => return Ok(None),
        },
        None => Value::Null,
    };
    let files = read.list(&FILES, "owner_id", id).await?;
    Ok(Some(Activity {
        id: id.to_string(),
        listing,
        detail,
        fit_blake3: fit_of(&files),
    }))
}

#[async_trait]
impl Source for Garmin {
    fn id(&self) -> &str {
        &self.source_id
    }
    fn version(&self) -> u32 {
        RENDER_VERSION
    }
    fn raw(&self) -> Vec<&'static Table> {
        vec![
            &ACCOUNT,
            &DAILY,
            &WEIGH_INS,
            &DEVICES,
            &ACTIVITIES,
            &DETAILS,
            &FILES,
            &ITEMS,
        ]
    }
    fn functions(&self) -> &'static [Function] {
        &FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> Result<Output> {
        if name == "metric" {
            return metric(unit, read).await;
        }
        let profile = read.get(&ACCOUNT, PROFILE).await?;
        let profile = profile.and_then(|row| read.json(&row, "payload"));
        let pages = Pages {
            source_id: &self.source_id,
            who: Who::of(&profile.unwrap_or_default()),
        };
        match name {
            "day" => {
                let days = days_of(&read.list(&MEASURED, "day", unit).await?)?;
                let nodes = days.iter().map(|(date, day)| pages.day(date, day));
                Ok(Output::nodes(nodes.collect::<Result<Vec<_>>>()?))
            }
            "days" => {
                let days = days_of(&read.whole(&MEASURED).await?)?;
                Ok(Output::nodes(pages.of_days(&days)?))
            }
            "activity" => {
                let Some(activity) = activity(read, unit).await? else {
                    return Ok(Output::default());
                };
                let device = match activity.device_id() {
                    Some(id) => read.get(&DEVICES, &id).await?,
                    None => None,
                };
                let device = payloads(read, device.as_slice())
                    .map(|(row, payload)| Device::of(row, &payload).name)
                    .next();
                Ok(Output::nodes([
                    pages.activity(&activity, device.as_deref())?
                ]))
            }
            "record" => {
                let row = read.get(&ITEMS, unit).await?;
                let Some((row, payload)) = payloads(read, row.as_slice()).next() else {
                    return Ok(Output::default());
                };
                let item = Item::of(row, payload);
                let set_in = match item.activity_id() {
                    Some(id) => activity(read, &id).await?.map(|a| a.name()),
                    None => None,
                };
                Ok(Output::nodes(pages.record(&item, set_in.as_deref())?))
            }
            "records" => {
                let items = read.whole(&ITEMS).await?;
                let kinds = items.iter().filter_map(|row| row.get("kind"));
                Ok(Output::nodes(pages.records(&kinds.collect::<Vec<_>>())?))
            }
            "device" => {
                let row = read.get(&DEVICES, unit).await?;
                let device = payloads(read, row.as_slice());
                let device = device.map(|(row, payload)| pages.device(&Device::of(row, &payload)));
                Ok(Output::nodes(device.collect::<Result<Vec<_>>>()?))
            }
            "overview" => {
                let weighed = read.whole(&WEIGH_INS).await?;
                let weighed = payloads(read, &weighed).map(|(row, p)| WeighIn::of(row, &p));
                let weighed = weighed.filter_map(Result::transpose);
                let mut weighed = weighed.collect::<Result<Vec<_>>>()?;
                weighed.sort_by_key(|w| w.timestamp_gmt_ms);
                let has_devices = !read.whole(&DEVICES).await?.is_empty();
                Ok(Output::nodes(pages.overview(&weighed, has_devices)?))
            }
            other => anyhow::bail!("no function {other}"),
        }
    }
}
