//! The doltlite raw store, and the one way a record is written into it:
//! its secrets dropped and its volatile fields split into the sidecar.

use anyhow::{Context, Result};
use datalib_etl::bulk::{bulk_upsert_first_seen_in_tx, bulk_upsert_in_tx};
use datalib_etl::doltlite_raw::{self as dr};
use datalib_time::IsoOffsetTimestamp;
use serde_json::Value;
use sqlx::{Sqlite, Transaction};

use super::schema_raw::*;

pub use datalib_etl::doltlite_raw::db_path_for;

datalib_etl::raw_db!(pub RawDb: EntityStore, full_ddl(), LADDER);

/// How a write stamps the sidecar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stamp {
    /// The record changed: stamp the fetch.
    Fetched,
    /// A record every run asks for whether or not it changed (the
    /// account): stamp the first time only, so an unchanged one commits
    /// nothing.
    FirstSeen,
}

/// `record` without the fields `kind` never keeps.
pub fn canonical(kind: Kind, record: &Value) -> Value {
    let mut record = record.clone();
    if let Some(obj) = record.as_object_mut() {
        for key in kind.secret {
            obj.remove(*key);
        }
    }
    record
}

/// Writes `(id, record)` pairs into `T`'s table in `tx`.
pub async fn write<T: Table>(
    tx: &mut Transaction<'_, Sqlite>,
    records: &[(String, Value)],
    stamp: Stamp,
    now: &IsoOffsetTimestamp,
) -> Result<usize> {
    let kind = T::KIND;
    let mut rows: Vec<Row<T>> = Vec::with_capacity(records.len());
    let mut volatile: Vec<(String, Value)> = Vec::new();
    for (id, record) in records {
        let (base, split) = dr::split_volatile(&canonical(kind, record), kind.volatile);
        let payload = serde_json::to_string(&base)
            .with_context(|| format!("serialize {}={id}", kind.table))?;
        if let Some(split) = split {
            volatile.push((id.clone(), split));
        }
        rows.push(Row::new(id.clone(), payload));
    }
    match stamp {
        Stamp::Fetched => bulk_upsert_in_tx(tx, &rows, now).await?,
        Stamp::FirstSeen => bulk_upsert_first_seen_in_tx(tx, &rows, now).await?,
    }
    let pairs: Vec<(&str, &Value)> = volatile.iter().map(|(id, v)| (id.as_str(), v)).collect();
    dr::set_volatile_payloads_in_tx(tx, kind.table, &pairs).await?;
    Ok(rows.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Signing out through the link would sign out every client sharing
    /// latchkey's authorization; the store keeps no copy of it.
    #[test]
    fn the_sign_out_link_is_never_stored() {
        let account = json!({"email": "picard@enterprise.starfleet", "sign_out_url": "https://x/y",
                             "mcp_plan": "paid"});
        assert_eq!(
            canonical(ACCOUNT, &account),
            json!({"email": "picard@enterprise.starfleet", "mcp_plan": "paid"})
        );
    }
}
