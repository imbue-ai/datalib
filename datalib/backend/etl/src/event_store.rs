//! The files the notion, github and gitlab fixtures are kept in, which a
//! synthesizer makes a playback tape from: append-only, one set per entity.
//!
//! Records are JSON objects with a `_recorded_at` stamp, the caller's key
//! fields spread at the top level so the files are greppable without `jq`,
//! and a nested `raw` carrying the full upstream payload. Two streams per
//! entity: `created` (first sightings) and `updated` (first sightings plus
//! every change, so tailing it yields the latest snapshot per key).
//!
//! Read order is part of the contract — see [`load_latest_by_key`].

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::Value;

pub fn events_path(out_dir: &Path, entity: &str, stream: &str) -> PathBuf {
    out_dir.join(entity).join(stream).join("events.jsonl")
}

/// Walk `created/` then `updated/`, returning the most recent record
/// keyed by `key_of`. `updated/` entries shadow `created/` entries for
/// the same key.
///
/// Returns a `Vec` in **first-seen order**, with an `updated/` record
/// replacing its predecessor in place rather than moving it to the end. That
/// is document order for an append-only stream, and a synthesizer replaying
/// a listing endpoint has to reproduce it. A `HashMap` here would shuffle
/// a replay by the per-process hash seed; a `BTreeMap` would reshape the
/// page. Callers wanting a lookup table should build one.
///
/// An unkeyable record is an error, not a skip: every `key_of` is built from
/// `unwrap_or_default()`, so a record whose fields don't match yields `""`,
/// and tolerating that reads a whole entity stream as "no records".
pub fn load_latest_by_key<F>(
    out_dir: &Path,
    entity: &str,
    mut key_of: F,
) -> Result<Vec<(String, Value)>>
where
    F: FnMut(&Value) -> String,
{
    // `latest` holds the records in first-seen order; `at` maps a key to
    // its slot so an `updated/` record overwrites in place.
    let mut latest: Vec<(String, Value)> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    for stream in ["created", "updated"] {
        let path = events_path(out_dir, entity, stream);
        if !path.exists() {
            continue;
        }
        let f = File::open(&path).with_context(|| format!("open {}", path.display()))?;
        let reader = BufReader::new(f);
        for (lineno, line) in reader.lines().enumerate() {
            let line = line.with_context(|| format!("read {}:{}", path.display(), lineno + 1))?;
            if line.trim().is_empty() {
                continue;
            }
            let rec: Value = serde_json::from_str(&line)
                .with_context(|| format!("parse {}:{}", path.display(), lineno + 1))?;
            let key = key_of(&rec);
            if key.is_empty() {
                let fields = rec
                    .as_object()
                    .map(|m| m.keys().cloned().collect::<Vec<_>>().join(", "))
                    .unwrap_or_else(|| "<not a JSON object>".to_string());
                anyhow::bail!(
                    "{}:{}: could not derive a key for entity {entity:?} — the key \
                     function found none of the fields it needs. The record has: \
                     [{fields}]. A stale fixture whose field names predate a rename \
                     is the usual cause; left unchecked this silently yields an \
                     empty entity stream.",
                    path.display(),
                    lineno + 1,
                );
            }
            match at.get(&key) {
                Some(&i) => latest[i].1 = rec,
                None => {
                    at.insert(key.clone(), latest.len());
                    latest.push((key, rec));
                }
            }
        }
    }
    Ok(latest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    fn key_id(v: &Value) -> String {
        v["id"].as_str().unwrap_or("").to_string()
    }

    fn write(out: &Path, stream: &str, records: &[Value]) {
        let path = events_path(out, "ent", stream);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let lines: Vec<String> = records.iter().map(|r| format!("{r}\n")).collect();
        std::fs::write(path, lines.concat()).unwrap();
    }

    fn record(id: &str, title: &str) -> Value {
        json!({"id": id, "raw": {"title": title}})
    }

    #[test]
    fn records_come_back_in_stream_order() {
        let dir = tempdir().unwrap();
        let ids: Vec<String> = [
            13, 7, 20, 1, 15, 4, 19, 8, 2, 11, 17, 5, 9, 14, 3, 18, 6, 12, 10, 16,
        ]
        .iter()
        .map(|n| format!("blk-{n:02}"))
        .collect();
        let records: Vec<Value> = ids.iter().map(|id| record(id, id)).collect();
        write(dir.path(), "created", &records);

        let latest = load_latest_by_key(dir.path(), "ent", key_id).unwrap();
        assert_eq!(
            latest.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>(),
            ids,
        );
    }

    #[test]
    fn an_update_replaces_its_record_and_does_not_move_it_to_the_end() {
        let dir = tempdir().unwrap();
        let created = [record("a", "1"), record("b", "1"), record("c", "1")];
        write(dir.path(), "created", &created);
        write(dir.path(), "updated", &[record("a", "2")]);

        let latest = load_latest_by_key(dir.path(), "ent", key_id).unwrap();
        let titles = latest.iter().map(|(k, r)| (k.as_str(), &r["raw"]["title"]));
        assert_eq!(
            titles.collect::<Vec<_>>(),
            [("a", &json!("2")), ("b", &json!("1")), ("c", &json!("1"))],
        );
    }

    /// The gitlab `project_path` / `project_full_path` bug: the writer and
    /// the key function spelled a field differently, the stream read as
    /// empty, and the whole source produced nothing.
    #[test]
    fn unkeyable_record_is_an_error_naming_its_fields() {
        let dir = tempdir().unwrap();
        write(
            dir.path(),
            "created",
            &[json!({"renamed_id": "p1", "raw": {}})],
        );

        let err = load_latest_by_key(dir.path(), "ent", key_id)
            .expect_err("an unkeyable record must not read as an empty stream");
        let msg = err.to_string();
        assert!(msg.contains("\"ent\""), "should name the entity: {msg}");
        assert!(msg.contains("renamed_id"), "should list the fields: {msg}");
        assert!(msg.contains(":1:"), "should name the line: {msg}");
    }
}
