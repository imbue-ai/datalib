//! `Google Meet/ConferenceHistory/conference_history_records.csv`: the
//! calls the account was on, a row each, kept under the file's header.

use anyhow::{Context, Result};
use serde_json::{Map, Value};

use super::export_records::{str_of, Record};
use super::per_file::{Feed, Occurrences};

const FILE_REL: &str = "Google Meet/ConferenceHistory/conference_history_records.csv";

pub const FEED: Feed = Feed {
    name: "google_meet",
    dir: "Google Meet",
    reads: |rel| rel == FILE_REL,
    products_inside: false,
};

pub fn parse(rel: &str, bytes: &[u8]) -> Result<Vec<Record>> {
    let mut reader = csv::Reader::from_reader(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes));
    let header = reader.headers().context("read the CSV's header")?.clone();
    if !header.iter().any(|h| h == "Start Time") {
        return Err(super::unknown_layout(rel, "has no `Start Time` column"));
    }
    let mut seen = Occurrences::default();
    let mut out = Vec::new();
    for record in reader.records() {
        let record = record.context("parse the CSV")?;
        let cells: Map<String, Value> = header
            .iter()
            .zip(record.iter())
            .map(|(k, v)| (k.to_string(), Value::String(v.to_string())))
            .collect();
        let call = Value::Object(cells);
        let cell = |k: &str| str_of(&call, &format!("/{k}")).unwrap_or_default();
        let natural = [cell("Item Id"), cell("Conference Id")].join("\u{1f}");
        let n = seen.next(&natural);
        out.push(Record {
            key: format!("{natural}:{n}"),
            occurred_at: utc_stamp(&cell("Start Time")),
            payload: call,
        });
    }
    Ok(out)
}

/// `2364-04-16 14:00:00 UTC` as RFC 3339: Google's clock, not the
/// account's, so in `Z`.
fn utc_stamp(s: &str) -> Option<String> {
    let (day, time) = s.strip_suffix(" UTC")?.split_once(' ')?;
    let stamp = format!("{day}T{time}Z");
    datalib_time::parse_strict(&stamp).ok().map(|_| stamp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_starts_when_its_row_says_in_utc() {
        assert_eq!(
            utc_stamp("2364-04-16 14:00:00 UTC").as_deref(),
            Some("2364-04-16T14:00:00Z")
        );
        assert_eq!(utc_stamp("2364-04-16 14:00:00 PST"), None);
        assert_eq!(utc_stamp(""), None);
    }
}
