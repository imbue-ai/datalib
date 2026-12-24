//! A plain SQLite file read for comparison: every table as `store_dump`
//! reads it, the stamps a sync mints redacted (`volatile`), the
//! `git_hash` row of `_datalib_meta` left out, each table's rows in the
//! order of their text. For the grid index, whose rows are
//! numbered in load order, `grid_index::view` reads it instead.

use std::collections::BTreeSet;
use std::path::Path;

use datalib_store_dump::Keep;
use serde_json::Value;

use crate::volatile::{redact_row, strip_volatile};

/// The file at `path` as `{table: [row, …]}`, stamps redacted.
pub async fn view(path: &Path) -> Value {
    let mut dump = datalib_store_dump::dump(path, |_| Keep::Rows).await;
    // Which build wrote the file, and only there when that build could
    // name its commit: a store a shipped library carries from an
    // unstamped build has none, and the same store a stamped one writes
    // has one.
    if let Some(Value::Array(meta)) = dump.get_mut("_datalib_meta") {
        meta.retain(|r| r["key"] != "git_hash");
    }
    for (table, rows) in dump.as_object_mut().into_iter().flatten() {
        for row in rows.as_array_mut().into_iter().flatten() {
            redact_row(table, row);
        }
    }
    strip_volatile(&mut dump, &|s| s.to_string());
    for rows in dump
        .as_object_mut()
        .into_iter()
        .flat_map(|o| o.values_mut())
    {
        if let Value::Array(rows) = rows {
            rows.sort_by_cached_key(Value::to_string);
        }
    }
    dump
}

/// Of two rows about one node, only the columns that differ.
fn how_they_differ(p: &Value, q: &Value) -> String {
    match (p.as_object(), q.as_object()) {
        (Some(a), Some(b)) if a.contains_key("uuid") && a.get("uuid") == b.get("uuid") => {
            let of = |row: &serde_json::Map<String, Value>, other: &serde_json::Map<_, _>| {
                let differ = row.iter().filter(|(k, v)| other.get(*k) != Some(*v));
                Value::Object(differ.map(|(k, v)| (k.clone(), v.clone())).collect())
            };
            format!("{}: {} → {}", a["uuid"], of(a, b), of(b, a))
        }
        _ => format!("{p} → {q}"),
    }
}

/// Each table of two views that differs: how many rows each has, and the
/// first row that differs.
pub fn differences(name: &str, a: &Value, b: &Value) -> Vec<String> {
    let tables: BTreeSet<&String> = a
        .as_object()
        .into_iter()
        .chain(b.as_object())
        .flat_map(|o| o.keys())
        .collect();
    let mut out = Vec::new();
    for t in tables {
        let rows = |v: &Value| v[t].as_array().cloned().unwrap_or_default();
        let (xs, ys) = (rows(a), rows(b));
        if xs == ys {
            continue;
        }
        let first = xs
            .iter()
            .zip(&ys)
            .find(|(p, q)| p != q)
            .map(|(p, q)| how_they_differ(p, q))
            .unwrap_or_else(|| "one has rows the other has not".to_string());
        let cut: String = first.chars().take(400).collect();
        out.push(format!(
            "{name}#{t}: {} rows → {} rows; e.g. {cut}",
            xs.len(),
            ys.len()
        ));
    }
    out
}
