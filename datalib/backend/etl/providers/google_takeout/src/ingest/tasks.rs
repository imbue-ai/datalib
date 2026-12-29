//! `Tasks/Tasks.json`: every Google Tasks list with its tasks, a row a
//! list.

use anyhow::{Context, Result};
use serde_json::Value;

use super::export_records::{str_of, Record};
use super::per_file::Feed;

pub const FEED: Feed = Feed {
    name: "tasks",
    dir: "Tasks",
    reads: |rel| rel == "Tasks/Tasks.json",
    products_inside: false,
};

pub fn parse(rel: &str, bytes: &[u8]) -> Result<Vec<Record>> {
    let mut doc: Value = serde_json::from_slice(bytes).context("parse the lists' JSON")?;
    let lists = match doc.get_mut("items").map(Value::take) {
        Some(Value::Array(lists)) => lists,
        _ => return Err(super::unknown_layout(rel, "has no `items`")),
    };
    lists
        .into_iter()
        .map(|list| {
            let key = str_of(&list, "/id")
                .ok_or_else(|| super::unknown_layout(rel, "has a list with no `id`"))?;
            Ok(Record {
                key,
                occurred_at: str_of(&list, "/create_time"),
                payload: list,
            })
        })
        .collect()
}
