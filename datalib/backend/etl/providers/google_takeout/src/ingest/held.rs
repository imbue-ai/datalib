//! Which files of the export the rows hold all of. A file is only said to
//! be held once its reader's rows are compared with it, and every other
//! file is kept whole ([`super::other_files`]): a comparison that is wrong
//! keeps a file twice, and never loses one.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use datalib_etl::bulk::BulkUpsertable;
use datalib_etl_files::file_changes_scan::ScannedFile;
use datalib_etl_files::file_checkpoint;
use datalib_time::IsoOffsetTimestamp;
use serde_json::Value;
use sqlx::{Sqlite, Transaction};

use super::mdl_html;

/// The files the rows hold all of, each with the bytes that were compared.
pub const SCOPE: &str = "google_takeout/held_in_rows";

/// A row whose payload keeps what the export said.
pub trait HasPayload: BulkUpsertable {
    fn payload(&self) -> &str;
}

macro_rules! has_payload {
    ($($row:ty),* $(,)?) => {
        $(impl HasPayload for $row {
            fn payload(&self) -> &str {
                &self.id_and_payload.payload
            }
        })*
    };
}
use super::schema_raw as s;
has_payload!(
    s::ChatGroupRow,
    s::ChatMessageRow,
    s::ChatUserRow,
    s::ExportRecordRow,
    s::GeminiActivityRow,
    s::MapsPhotoRow,
    s::MapsReviewRow,
    s::MapsSavedListRow,
    s::MapsSavedPlaceRow,
    s::MyMapsPlacemarkRow,
    s::PlayBooksAnnotationRow,
    s::YoutubeSubscriptionRow,
    s::YoutubeWatchRow,
);

/// Say in the transaction that writes a file's rows whether they hold all
/// of it.
pub async fn record(
    tx: &mut Transaction<'_, Sqlite>,
    file: &ScannedFile,
    held: bool,
    now: &IsoOffsetTimestamp,
) -> Result<()> {
    match held {
        true => file_checkpoint::record_file(tx, SCOPE, file, now).await,
        false => file_checkpoint::delete_file_stamp(tx, SCOPE, &file.rel).await,
    }
}

/// Whether `rows` hold every value of the file at `rel`. False for a kind
/// of file this cannot compare.
pub fn by_rows<T: HasPayload>(rel: &str, bytes: &[u8], rows: &[T]) -> bool {
    match rel.rsplit_once('.').map(|(_, ext)| ext) {
        Some("json") => serde_json::from_slice(bytes).is_ok_and(|file| json(&file, rows)),
        Some("csv") => Said::by(rows).is_some_and(|said| said.csv(bytes)),
        Some("html") => Said::by(rows).is_some_and(|said| said.page(bytes)),
        _ => false,
    }
}

pub fn json<T: HasPayload>(file: &Value, rows: &[T]) -> bool {
    Said::by(rows).is_some_and(|said| said.json(file))
}

/// What names the kind of a list, which says nothing about the account.
const LIST_KINDS: [(&str, &str); 2] = [("type", "FeatureCollection"), ("kind", "tasks#taskLists")];

/// Everything a set of rows says.
#[derive(Default)]
struct Said {
    /// Each value under the name it had; one in a list, under the list's.
    values: HashSet<(String, String)>,
    /// Every name, and every line of every text.
    words: HashSet<String>,
    /// The entries kept as a page's own HTML.
    entries: HashSet<String>,
}

impl Said {
    /// `None` where two rows share an id and differ: the table holds one.
    fn by<T: HasPayload>(rows: &[T]) -> Option<Self> {
        let mut by_id: HashMap<&str, &str> = HashMap::new();
        let mut said = Self::default();
        for row in rows {
            match by_id.insert(row.id(), row.payload()) {
                Some(other) if other != row.payload() => return None,
                Some(_) => continue,
                None => {}
            }
            let payload: Value = serde_json::from_str(row.payload()).ok()?;
            if let Some(html) = payload.get("html").and_then(Value::as_str) {
                said.entries.insert(html.to_string());
            }
            each_value("", &payload, &mut |name, value| {
                said.words.insert(name.to_string());
                said.words
                    .extend(value.lines().map(|line| line.trim().to_string()));
                said.words.insert(value.trim().to_string());
                said.values.insert((name.to_string(), value));
            });
        }
        Some(said)
    }

    fn json(&self, file: &Value) -> bool {
        let mut held = true;
        each_value("", file, &mut |name, value| {
            held = held
                && (LIST_KINDS.contains(&(name, value.as_str()))
                    || self.values.contains(&(name.to_string(), value)));
        });
        held
    }

    fn csv(&self, bytes: &[u8]) -> bool {
        let mut reader = csv::ReaderBuilder::new()
            .has_headers(false)
            .flexible(true)
            .from_reader(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes));
        reader.records().all(|record| {
            record.is_ok_and(|cells| {
                cells
                    .iter()
                    .map(str::trim)
                    .all(|cell| cell.is_empty() || self.words.contains(cell))
            })
        })
    }

    /// A page is held when it is entries and each is a row's `html`; what
    /// is around them is the same on every such page.
    fn page(&self, bytes: &[u8]) -> bool {
        let Ok(html) = std::str::from_utf8(bytes) else {
            return false;
        };
        let mut entries = mdl_html::iter_cells(html).peekable();
        entries.peek().is_some() && entries.all(|entry| self.entries.contains(entry))
    }
}

fn each_value(name: &str, value: &Value, visit: &mut impl FnMut(&str, String)) {
    match value {
        Value::Object(fields) => {
            for (name, value) in fields {
                each_value(name, value, visit);
            }
        }
        Value::Array(items) => {
            for item in items {
                each_value(name, item, visit);
            }
        }
        Value::String(s) => visit(name, s.clone()),
        other => visit(name, other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl::doltlite_raw::WirePayload;
    use serde_json::json;

    fn row(id: &str, payload: Value) -> s::ChatUserRow {
        s::ChatUserRow {
            id_and_payload: WirePayload {
                id: id.to_string(),
                payload: payload.to_string(),
            },
        }
    }

    #[test]
    fn a_list_is_held_when_every_value_in_it_is_a_rows() {
        let file = br#"{"type": "FeatureCollection", "features": [
            {"name": "Ten Forward", "stars": 5}, {"name": "Risa", "tags": ["warm"]}]}"#;
        let forward = || row("a", json!({"name": "Ten Forward", "stars": 5}));
        let risa = || row("b", json!({"name": "Risa", "tags": ["warm"]}));
        assert!(by_rows("x.json", file, &[forward(), risa()]));
        assert!(
            !by_rows("x.json", file, &[forward()]),
            "an entry passed over"
        );
        let cut = row("b", json!({"name": "Risa"}));
        assert!(
            !by_rows("x.json", file, &[forward(), cut]),
            "a field left out"
        );

        let widened = br#"{"type": "FeatureCollection", "owner": "Guinan", "features": []}"#;
        assert!(!by_rows::<s::ChatUserRow>("x.json", widened, &[]));
    }

    /// The table keeps one of two rows with one id, so what the other said
    /// is held nowhere.
    #[test]
    fn two_rows_under_one_id_hold_nothing_unless_they_agree() {
        let file = br#"[{"name": "Will"}, {"name": "Thomas"}]"#;
        let rows = |second: &str| {
            [
                row("riker", json!({"name": "Will"})),
                row("riker", json!({ "name": second })),
            ]
        };
        assert!(!by_rows("x.json", file, &rows("Thomas")));
        assert!(by_rows("x.json", br#"[{"name": "Will"}]"#, &rows("Will")));
    }

    #[test]
    fn a_csv_is_held_when_every_cell_is_a_name_or_a_value() {
        let file = b"Best of\nTitle,Note\nTen Forward, quiet \nRisa,\n";
        let rows = [
            row(
                "a",
                json!({"description": "Best of", "row": {"Title": "Ten Forward", "Note": "quiet"}}),
            ),
            row(
                "b",
                json!({"description": "Best of", "row": {"Title": "Risa", "Note": ""}}),
            ),
        ];
        assert!(by_rows("x.csv", file, &rows));
        assert!(!by_rows("x.csv", file, &rows[..1]));
    }

    #[test]
    fn a_page_is_held_when_each_entry_is_a_rows_html() {
        let one = r#"<div class="outer-cell a"><div>Watched</div></div>"#;
        let two = r#"<div class="outer-cell b">Viewed</div>"#;
        let page = format!("<body>{one}\n{two}\n</body>");
        let rows = [
            row("a", json!({ "html": one })),
            row("b", json!({ "html": two })),
        ];
        assert!(by_rows("x.html", page.as_bytes(), &rows));
        assert!(!by_rows("x.html", page.as_bytes(), &rows[..1]));
        assert!(
            !by_rows("x.html", b"<p>USER: hello</p>", &rows),
            "a page of no entries is not one this can compare"
        );
        assert!(!by_rows("x.kmz", page.as_bytes(), &rows));
    }
}
