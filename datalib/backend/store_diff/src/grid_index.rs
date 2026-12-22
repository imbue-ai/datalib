//! The grid index read by what it says rather than how it numbers it. The
//! index gives rows, values, contact records and searched documents
//! integer ids in the order it loads them, so two indexes of the same
//! library built in another order agree on everything but those numbers.
//! Each table is in exactly one of the lists below; a table in none is
//! refused, so a new one is placed before it is compared.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{bail, Result};
use serde_json::{Map, Value};

/// Tables of the index's own bookkeeping: its record of itself, of the
/// commit of each store it read, its counter of rebuilds, and the documents
/// its tree has yet to count.
const BOOKKEEPING: &[&str] = &[
    "store_generation",
    "source_cursors",
    "contact_cursors",
    "search_sources",
    "search_state",
    "search_uncounted",
    "step_problem_reads",
    // SQLite's planner statistics, which `ANALYZE` writes.
    "sqlite_stat1",
];

/// SQLite's full-text tables, which SQLite builds from `vals` and
/// `search_documents` and which are compared through those.
const FULL_TEXT_PREFIXES: &[&str] = &["search_fts", "vals_fts", "vals_tri"];

/// Tables whose rows name what they are about by uuid or by value, read
/// as they stand.
const AS_THEY_STAND: &[&str] = &[
    "_datalib_meta",
    "account_handles",
    "datalib_nodes",
    "edge_kinds",
    "edges",
    "names",
    "node_counts",
    "node_descendants",
    "node_filings",
    "problem_nodes",
    "problems_filed_here",
    "row_images",
    "source_photos",
    "step_problems",
    "term_kinds",
];

/// A table numbered in load order, read with its own number left out and
/// every number it refers to replaced by what that number stands for.
struct Numbered {
    table: &'static str,
    /// Its own id column, or `""` when it has none.
    own: &'static str,
    /// Each column holding another table's id, and whose.
    refers: &'static [(&'static str, Id)],
}

const NUMBERED: &[Numbered] = &[
    Numbered {
        table: "rows",
        own: "row_id",
        refers: &[("doc_row_id", Id::Row)],
    },
    Numbered {
        table: "vals",
        own: "val_id",
        refers: &[],
    },
    Numbered {
        table: "terms",
        own: "",
        refers: &[("val_id", Id::Val), ("row_id", Id::Row)],
    },
    Numbered {
        table: "row_people",
        own: "",
        refers: &[("row_id", Id::Row)],
    },
    Numbered {
        table: "row_sources",
        own: "",
        refers: &[("row_id", Id::Row)],
    },
    Numbered {
        table: "contact_records",
        own: "record_id",
        refers: &[],
    },
    Numbered {
        table: "contact_record_handles",
        own: "",
        refers: &[("record_id", Id::Record)],
    },
    Numbered {
        table: "contact_record_numbers",
        own: "",
        refers: &[("record_id", Id::Record)],
    },
    Numbered {
        table: "search_documents",
        own: "doc_id",
        refers: &[],
    },
    Numbered {
        table: "search_nodes",
        own: "node_id",
        refers: &[("doc_id", Id::SearchDocument)],
    },
    Numbered {
        table: "search_sections",
        own: "section_id",
        refers: &[("node_id", Id::SearchNode)],
    },
];

#[derive(Debug, Clone, Copy)]
enum Id {
    /// `rows.row_id`, read as the row's uuid.
    Row,
    /// `vals.val_id`, read as the value.
    Val,
    /// `contact_records.record_id`, read as its source and key.
    Record,
    /// `search_documents.doc_id`, read as the document's uuid.
    SearchDocument,
    /// `search_nodes.node_id`, read as its document's uuid and its own.
    SearchNode,
}

/// The index at `db` as `{table: [row, …]}`, read as `plain::view` reads
/// a file, with the numbers resolved; compare two with
/// `plain::differences`.
pub async fn view(db: &Path) -> Result<Value> {
    let Value::Object(tables) = crate::plain::view(db).await else {
        bail!("a dump is an object of tables")
    };
    let names = Names::of(&tables);
    let mut out = Map::new();
    for (table, rows) in &tables {
        let mut rows: Vec<Value> = match placed(table)? {
            Place::NotCompared => continue,
            Place::AsItStands => rows.as_array().cloned().unwrap_or_default(),
            Place::Numbered(n) => rows
                .as_array()
                .into_iter()
                .flatten()
                .map(|r| names.resolve(r, n.own, n.refers))
                .collect(),
        };
        rows.sort_by_cached_key(Value::to_string);
        out.insert(table.clone(), Value::Array(rows));
    }
    Ok(Value::Object(out))
}

enum Place {
    NotCompared,
    AsItStands,
    Numbered(&'static Numbered),
}

fn placed(table: &str) -> Result<Place> {
    if BOOKKEEPING.contains(&table) || FULL_TEXT_PREFIXES.iter().any(|p| table.starts_with(p)) {
        return Ok(Place::NotCompared);
    }
    if AS_THEY_STAND.contains(&table) {
        return Ok(Place::AsItStands);
    }
    match NUMBERED.iter().find(|n| n.table == table) {
        Some(n) => Ok(Place::Numbered(n)),
        None => bail!(
            "the grid index has a table `{table}` that datalib_store_diff::grid_index \
             does not place: add it to one of its lists"
        ),
    }
}

/// What each number in the index stands for.
struct Names {
    rows: BTreeMap<i64, Value>,
    vals: BTreeMap<i64, Value>,
    records: BTreeMap<i64, Value>,
    search_documents: BTreeMap<i64, Value>,
    search_nodes: BTreeMap<i64, Value>,
}

impl Names {
    fn of(tables: &Map<String, Value>) -> Self {
        let by = |table: &str, id: &str, what: &dyn Fn(&Value) -> Value| {
            tables
                .get(table)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|r| Some((r[id].as_i64()?, what(r))))
                .collect::<BTreeMap<i64, Value>>()
        };
        let search_documents = by("search_documents", "doc_id", &|r| {
            r["document_uuid"].clone()
        });
        let search_nodes = by("search_nodes", "node_id", &|r| {
            let document = r["doc_id"]
                .as_i64()
                .and_then(|d| search_documents.get(&d))
                .and_then(Value::as_str)
                .unwrap_or_default();
            Value::String(format!(
                "{document}/{}",
                r["uuid"].as_str().unwrap_or_default()
            ))
        });
        Names {
            rows: by("rows", "row_id", &|r| r["uuid"].clone()),
            vals: by("vals", "val_id", &|r| r["value"].clone()),
            records: by("contact_records", "record_id", &|r| {
                Value::String(format!(
                    "{}/{}",
                    r["source_id"].as_str().unwrap_or_default(),
                    r["contact_key"].as_str().unwrap_or_default()
                ))
            }),
            search_documents,
            search_nodes,
        }
    }

    fn resolve(&self, row: &Value, own: &str, refs: &[(&str, Id)]) -> Value {
        let Value::Object(map) = row else {
            return row.clone();
        };
        let mut out = map.clone();
        out.remove(own);
        for (column, id) in refs {
            let Some(n) = map.get(*column).and_then(Value::as_i64) else {
                continue;
            };
            let names = match id {
                Id::Row => &self.rows,
                Id::Val => &self.vals,
                Id::Record => &self.records,
                Id::SearchDocument => &self.search_documents,
                Id::SearchNode => &self.search_nodes,
            };
            out.insert(
                column.to_string(),
                names
                    .get(&n)
                    .cloned()
                    .unwrap_or_else(|| Value::String(format!("<no {column} {n}>"))),
            );
        }
        Value::Object(out)
    }
}
