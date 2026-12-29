//! `Google Play Store/`: the lists of what the account installed, owns
//! and bought, an entry a row.
//!
//! An entry has no id, and an app's title changes when its maker renames
//! it, so an entry is keyed by its own date, and by its title too only
//! where another entry of the list has the same date.

use std::collections::HashMap;

use anyhow::{Context, Result};
use serde_json::Value;

use super::export_records::{str_of, Record};
use super::per_file::{Feed, Occurrences};

/// A list's file, the key each entry is under, and the entry's own date:
/// the one Google does not move when the app is next updated.
const LISTS: &[(&str, &str, &str)] = &[
    (
        "Google Play Store/Installs.json",
        "install",
        "firstInstallationTime",
    ),
    (
        "Google Play Store/Library.json",
        "libraryDoc",
        "acquisitionTime",
    ),
    (
        "Google Play Store/Purchase History.json",
        "purchaseHistory",
        "purchaseTime",
    ),
];

pub const FEED: Feed = Feed {
    name: "play_store",
    dir: "Google Play Store",
    reads: |rel| LISTS.iter().any(|(file, ..)| *file == rel),
    products_inside: false,
};

pub fn parse(rel: &str, bytes: &[u8]) -> Result<Vec<Record>> {
    let (_, entry_key, date_key) = LISTS
        .iter()
        .find(|(file, ..)| *file == rel)
        .with_context(|| format!("{rel} is not a list this feed reads"))?;
    let entries: Vec<Value> = serde_json::from_slice(bytes).context("parse the list's JSON")?;
    let dates: Vec<Option<String>> = entries
        .iter()
        .map(|entry| str_of(entry, &format!("/{entry_key}/{date_key}")))
        .collect();
    let mut at_once: HashMap<Option<i64>, usize> = HashMap::new();
    for date in &dates {
        *at_once.entry(millis(date)).or_default() += 1;
    }
    let mut seen = Occurrences::default();
    entries
        .into_iter()
        .zip(dates)
        .map(|(entry, occurred_at)| {
            let at = millis(&occurred_at);
            let title = str_of(&entry, &format!("/{entry_key}/doc/title")).ok_or_else(|| {
                super::unknown_layout(
                    rel,
                    &format!("has an entry with no `{entry_key}.doc.title`"),
                )
            })?;
            let key = match at {
                Some(at) if at_once[&Some(at)] == 1 => format!("{entry_key}:{at}"),
                _ => {
                    let natural = format!("{entry_key}:{at:?}:{title}");
                    let n = seen.next(&natural);
                    format!("{natural}:{n}")
                }
            };
            Ok(Record {
                key,
                occurred_at,
                payload: entry,
            })
        })
        .collect()
}

fn millis(date: &Option<String>) -> Option<i64> {
    datalib_time::record_stamp_ms(date.as_deref()?)
}
