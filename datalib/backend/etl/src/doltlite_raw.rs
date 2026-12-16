//! Shared machinery for the doltlite-backed raw stores every provider
//! writes: opening a store, the DDL every store gets for free, per-row
//! bookkeeping, and the `dolt_diff` scan that drives incremental render.
//!
//! Provider crates describe only their own object tables and upserts.
//!
//! The rules you need before changing anything here — primary keys,
//! bookkeeping sidecars, volatile fields, JSONB, why pools are size 1, why
//! DDL runs in two passes — are in `datalib/backend/etl/README.md`. Before
//! changing a `schema_raw.rs` struct or [`open`], read its §"Schema
//! self-healing" and §"The migration ladder": a change `ADD COLUMN`
//! cannot absorb is refused at open until a rung handles it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use datalib_flock::{FileLock, LockError};
use datalib_sql::{sql, sql_id, Sql};
pub use datalib_store_meta::ladder::{run_statements, Statement};
use datalib_store_meta::Ladder;
pub use datalib_store_meta::{Migration, StoreKind};
use serde_json::Value;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions};
use sqlx::Row;

pub use datalib_store_meta::retype::copy_into_declared;

pub fn bookkeeping_ddl_for(table: &str) -> String {
    // No `DEFAULT` on any column here; writers bind every value
    // explicitly. The stamps are UTC; `tz_offset` is the offset the
    // writer's clock was in when it made the latest of them.
    // `held_version` is the version of the record this row's content
    // satisfies, against what upstream lists (`crate::owed`).
    format!(
        "CREATE TABLE IF NOT EXISTS {table}_bookkeeping (
            id TEXT PRIMARY KEY,
            fetched_at_utc TEXT NULL,
            attempt_count INTEGER NOT NULL,
            last_attempt_at_utc TEXT NULL,
            last_error TEXT NULL,
            volatile_payload BLOB NULL,
            tz_offset TEXT NULL,
            held_version TEXT NULL
        )"
    )
}

/// The `id` PK + `payload` JSONB pair every wire-payload table needs.
/// Embed it as the **first** field of a row struct: `#[derive(WirePayloadRow)]`
/// recognizes it by *type*, so a rename is a compile error rather than a
/// runtime SQL mismatch.
#[derive(Debug, Clone)]
pub struct WirePayload {
    pub id: String,
    pub payload: String,
}

/// A row type whose table is "wire-payload" shaped: id + payload + promoted
/// columns. `#[derive(WirePayloadRow)]` in `datalib-etl-macros` generates
/// this and the matching `BulkUpsertable` impl; `signal::ingest::schema_raw`
/// is the canonical use.
pub trait WirePayloadRow {
    fn ddl() -> String;

    /// The table's own indexes, created after [`Self::ddl`].
    fn index_ddls() -> Vec<String> {
        Vec::new()
    }
}

pub fn wire_payload_table_ddl(table: &str, promoted_columns: &[&str]) -> String {
    let promoted_block = if promoted_columns.is_empty() {
        String::new()
    } else {
        format!(",\n    {}", promoted_columns.join(",\n    "))
    };
    format!(
        "CREATE TABLE IF NOT EXISTS {table} (
    id             TEXT PRIMARY KEY,
    payload        BLOB NULL{promoted_block}
)"
    )
}

/// A wire-payload table whose rows sit in the order of `cluster_by`, the
/// promoted column a reader reads them by (a transcript's records): the
/// key is `(cluster_by, id)`, so one parent's rows are one range of the
/// tree rather than one random page each (`etl/README.md` § "Raw stores:
/// the primary key is the upstream id"). `id` stays unique on its own, by
/// [`wire_payload_id_index_ddl`], so every write still upserts on it.
pub fn wire_payload_clustered_table_ddl(
    table: &str,
    promoted_columns: &[&str],
    cluster_by: &str,
) -> String {
    let promoted_block = if promoted_columns.is_empty() {
        String::new()
    } else {
        format!(",\n    {}", promoted_columns.join(",\n    "))
    };
    format!(
        "CREATE TABLE IF NOT EXISTS {table} (
    id             TEXT NOT NULL,
    payload        BLOB NULL{promoted_block},
    PRIMARY KEY ({cluster_by}, id)
)"
    )
}

/// The unique index that keeps `id` the conflict target of a table keyed
/// by [`wire_payload_clustered_table_ddl`].
pub fn wire_payload_id_index_ddl(table: &str) -> String {
    format!("CREATE UNIQUE INDEX IF NOT EXISTS {table}_by_id ON {table} (id)")
}

// Volatile-field split / overlay. See the README: some payloads carry
// per-fetch fields that churn without meaning anything, and leaving them in
// the content payload makes every re-download look like a change.

/// Steps from the payload root down to a field to split out. A step is an
/// object key, or [`EVERY_ELEMENT`] for each element of an array or each
/// value of an object. `&["updated"]` is top-level; `&["topic",
/// "last_set"]` is nested; `&["blocks", "*", "block_id"]` is the
/// `block_id` of every block. The last step must be a key.
pub type VolatilePath<'a> = &'a [&'a str];

/// The [`VolatilePath`] step that descends into every element of an
/// array, or every value of an object keyed by ids.
pub const EVERY_ELEMENT: &str = "*";

/// Partition `payload` into `(base, volatile)`. `volatile` is `None` when
/// nothing matched. Exact inverse of [`overlay`]. A path that is absent — or
/// that would descend through the wrong kind of value — is skipped, so
/// declaring a volatile field some objects lack is harmless. Under an array
/// the volatile half is positional: one object per element, `{}` for an
/// element that gave up nothing. Under an object it is keyed the same way,
/// naming only the values that gave something up.
pub fn split_volatile(payload: &Value, paths: &[VolatilePath]) -> (Value, Option<Value>) {
    let mut base = payload.clone();
    let mut volatile: Option<Value> = None;
    for path in paths {
        if let Some(taken) = take_path(&mut base, path) {
            volatile = Some(match volatile {
                Some(so_far) => overlay(&so_far, &taken),
                None => taken,
            });
        }
    }
    (base, volatile)
}

/// Deep-merge `volatile` onto `base`; the inverse of [`split_volatile`].
/// NOT RFC 7386 merge-patch: a `null` in `volatile` sets the key to `null`
/// rather than deleting it, because Slack payloads carry real nulls. Two
/// arrays merge element by element, and an empty object there leaves the
/// base element as it is.
pub fn overlay(base: &Value, volatile: &Value) -> Value {
    match (base, volatile) {
        (Value::Object(b), Value::Object(v)) => {
            let mut out = b.clone();
            for (k, vv) in v {
                let merged = match out.get(k) {
                    Some(existing) => overlay(existing, vv),
                    None => vv.clone(),
                };
                out.insert(k.clone(), merged);
            }
            Value::Object(out)
        }
        (Value::Array(b), Value::Array(v)) => {
            let mut out = b.clone();
            for (i, vv) in v.iter().enumerate() {
                let gave_nothing = vv.as_object().is_some_and(|m| m.is_empty());
                match out.get_mut(i) {
                    Some(_) if gave_nothing => {}
                    Some(existing) => *existing = overlay(existing, vv),
                    None => out.push(vv.clone()),
                }
            }
            Value::Array(out)
        }
        _ => volatile.clone(),
    }
}

/// The sidecar for a record two endpoints return with different volatile
/// fields: each top-level key `fresh` carries replaces the stored one, and
/// a key it lacks keeps its stored value.
pub fn merge_volatile(stored: Option<&Value>, fresh: &Value) -> Value {
    match (stored, fresh) {
        (Some(Value::Object(s)), Value::Object(f)) => {
            let mut out = s.clone();
            out.extend(f.iter().map(|(k, v)| (k.clone(), v.clone())));
            Value::Object(out)
        }
        _ => fresh.clone(),
    }
}

/// Remove what `path` names from `value`, returning it wrapped in the same
/// keys and arrays it was found under.
fn take_path(value: &mut Value, path: &[&str]) -> Option<Value> {
    let (step, rest) = path.split_first()?;
    if *step == EVERY_ELEMENT {
        if rest.is_empty() {
            return None;
        }
        let items = match value {
            Value::Array(items) => items,
            Value::Object(m) => {
                let taken: serde_json::Map<String, Value> = m
                    .iter_mut()
                    .filter_map(|(k, v)| Some((k.clone(), take_path(v, rest)?)))
                    .collect();
                return (!taken.is_empty()).then_some(Value::Object(taken));
            }
            _ => return None,
        };
        let taken: Vec<Option<Value>> = items.iter_mut().map(|i| take_path(i, rest)).collect();
        if taken.iter().all(Option::is_none) {
            return None;
        }
        let placeholder = || Value::Object(serde_json::Map::new());
        return Some(Value::Array(
            taken
                .into_iter()
                .map(|t| t.unwrap_or_else(placeholder))
                .collect(),
        ));
    }
    let Value::Object(m) = value else {
        return None;
    };
    let taken = if rest.is_empty() {
        m.remove(*step)?
    } else {
        take_path(m.get_mut(*step)?, rest)?
    };
    Some(Value::Object(serde_json::Map::from_iter([(
        (*step).to_string(),
        taken,
    )])))
}

// ── Shared DDL ──────────────────────────────────────────────────────

/// Append-only log of sync invocations, one row per `ingest::fetch`.
/// A crash mid-sync leaves its row at `status='running'`.
pub const SYNC_RUNS_DDL: &str = "CREATE TABLE IF NOT EXISTS sync_runs (
    run_id INTEGER PRIMARY KEY AUTOINCREMENT,
    started_at_utc TEXT NOT NULL,
    finished_at_utc TEXT NULL,
    tz_offset TEXT NULL,
    config TEXT NOT NULL,
    status TEXT NOT NULL,
    summary TEXT NULL
)";

/// Where a download resumes from, under one scope key, one of two kinds
/// and never both:
/// - `token`: upstream's own value, kept exactly as given — a JMAP state,
///   a Gmail history id, a Google sync token — or the labels a Google
///   sync token was taken under, which goes with it
///   ([`upsert_scope_token`]);
/// - `last_seen_at_utc` with `tz_offset`: a time Datalib took, such as
///   when a listing was last swept ([`upsert_scope_stamp`]).
///
/// Every row is a cursor: [`clear_cursors`] deletes them all when a table
/// of the store is created or recreated. A value a download works out
/// once and keeps for good goes in a table of its own (Garmin's
/// `garmin_kept_values`).
pub const SYNC_SCOPE_STATE_DDL: &str = "CREATE TABLE IF NOT EXISTS sync_scope_state (
    scope TEXT PRIMARY KEY,
    token TEXT NULL,
    last_seen_at_utc TEXT NULL,
    tz_offset TEXT NULL,
    CHECK ((token IS NULL) <> (last_seen_at_utc IS NULL))
)";

/// What a store that writes no nodes could not do, a record's problem
/// keyed `<table>:<id>` under the entity scope. The render and the index
/// file a node for each row.
pub const PROBLEMS_DDL: &str = datalib_problems::DDL[0].1;

/// DDL every provider gets for free, appended inside [`open`].
pub const SHARED_DDL: &[&str] = &[SYNC_RUNS_DDL, SYNC_SCOPE_STATE_DDL, PROBLEMS_DDL];

/// [`SHARED_DDL`]'s lookup indexes, created on every open of a raw store
/// and recorded apart from its tables, as `lookup_indexes` are.
pub const SHARED_LOOKUP_INDEXES: &[&str] = &[datalib_problems::BY_SCOPE_INDEX_DDL];

/// The framework's ladder, for the tables stores share rather than own:
/// `problems`, which every raw and render store holds, and the raw
/// stores' `_bookkeeping` sidecars. Every store this module opens but a
/// curated one, which holds none of them, runs the rungs of it the store
/// has not had, before its owner's ladder, and records how many it has
/// had in `_datalib_meta.shared_schema_version`; a curated store records
/// 0. A rung checks the shape it changes, since a store may not hold the
/// table.
pub const SHARED_LADDER: &[Migration] = &[
    Migration {
        version: 1,
        name: "problems.last_seen_at_utc becomes changed_at_utc",
        apply: |conn| {
            Box::pin(async move {
                let old: bool = sql!(
                    "etl.doltlite_raw.has_problems_last_seen_column",
                    "SELECT EXISTS(SELECT 1 FROM pragma_table_info('problems') \
                 WHERE name = 'last_seen_at_utc')"
                )
                .query_scalar()
                .fetch_one(&mut *conn)
                .await?;
                if old {
                    sql!(
                        "etl.doltlite_raw.migrate_problems_last_seen_to_changed",
                        "ALTER TABLE problems RENAME COLUMN last_seen_at_utc TO changed_at_utc"
                    )
                    .query()
                    .execute(&mut *conn)
                    .await?;
                }
                Ok(())
            })
        },
    },
    Migration {
        version: 2,
        name: "sync_scope_state keeps a token apart from a time",
        apply: |conn| {
            Box::pin(async move {
                let old: bool = sql!(
                    "etl.doltlite_raw.has_scope_state_without_token",
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master \
                     WHERE type = 'table' AND name = 'sync_scope_state') \
                     AND NOT EXISTS(SELECT 1 FROM pragma_table_info('sync_scope_state') \
                     WHERE name = 'token')"
                )
                .query_scalar()
                .fetch_one(&mut *conn)
                .await?;
                if old {
                    run_statements(&mut *conn, &SCOPE_TOKENS_APART).await?;
                }
                Ok(())
            })
        },
    },
    Migration {
        version: 3,
        name: "a fetched record's sidecar keeps its offset in tz_offset",
        apply: |conn| Box::pin(put_fetch_offsets_back(conn)),
    },
    Migration {
        version: 4,
        name: "a record's problem is keyed <table>:<id>",
        apply: |conn| Box::pin(one_key_per_record(conn)),
    },
    Migration {
        version: 5,
        name: "every blob edge table names its owner owner_id and its file name",
        apply: |conn| Box::pin(name_edge_columns(conn)),
    },
    Migration {
        version: 6,
        name: "a read mark is read_through or read, never both and never neither",
        apply: |conn| Box::pin(one_kind_of_read_mark(conn)),
    },
    Migration {
        version: 7,
        name: "problems keeps errors and warnings, and no column nothing reads",
        apply: |conn| Box::pin(only_what_a_problem_is_read_for(conn)),
    },
];

/// Rung 7. A finding at `info` said nothing was lost.
const PROBLEMS_READ: [Statement; 4] = [
    Statement {
        what: "deleting the findings that are no problem",
        sql: "DELETE FROM problems WHERE severity = 'info' OR reason = 'noted'",
    },
    Statement {
        what: "dropping problems.stage",
        sql: "ALTER TABLE problems DROP COLUMN stage",
    },
    Statement {
        what: "dropping problems.outcome",
        sql: "ALTER TABLE problems DROP COLUMN outcome",
    },
    Statement {
        what: "dropping problems.render_version",
        sql: "ALTER TABLE problems DROP COLUMN render_version",
    },
];

/// A render store's `problems` stays as it was: its owner files the rows
/// as nodes, by their stage, and drops the table. Every release's render
/// store has a `render_cursor`, and no other store does.
async fn only_what_a_problem_is_read_for(conn: &mut sqlx::SqliteConnection) -> Result<()> {
    let to_do: bool = sql!(
        "etl.doltlite_raw.has_problems_to_narrow",
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('problems') WHERE name = 'stage') \
         AND NOT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' \
                          AND name = 'render_cursor')"
    )
    .query_scalar()
    .fetch_one(&mut *conn)
    .await?;
    if !to_do {
        return Ok(());
    }
    run_statements(conn, &PROBLEMS_READ).await
}

/// Rung 6. A row breaking the rule is read the way `ReadMarkRow::mark`
/// reads it: `read_through` wins, and a row with neither says nothing.
const READ_MARKS_OF_ONE_KIND: [Statement; 2] = [
    Statement {
        what: "deleting the read marks that say nothing",
        sql: "DELETE FROM read_marks WHERE read_through IS NULL AND read IS NULL",
    },
    Statement {
        what: "keeping read_through where a mark had both",
        sql:
            "UPDATE read_marks SET read = NULL WHERE read_through IS NOT NULL AND read IS NOT NULL",
    },
];

async fn one_kind_of_read_mark(conn: &mut sqlx::SqliteConnection) -> Result<()> {
    if !table_exists(&mut *conn, crate::read_marks::TABLE).await? {
        return Ok(());
    }
    run_statements(&mut *conn, &READ_MARKS_OF_ONE_KIND).await?;
    copy_into_declared(
        conn,
        &crate::read_marks::ReadMarkRow::ddl(),
        crate::read_marks::TABLE,
    )
    .await
}

/// Rung 4. A problem about one record was keyed `<table>:<id>` by a
/// fetch attempt, `record:<table>:<id>` by a run's report, and
/// `file:<scope>:<rel>` by a file read with a problem, whose row is
/// `ingested_files`'s. Each is `<table>:<id>` now, its id minted again.
async fn one_key_per_record(conn: &mut sqlx::SqliteConnection) -> Result<()> {
    use crate::download_problems::ProblemKey;
    if !table_exists(&mut *conn, "problems").await? {
        return Ok(());
    }
    rekey_problems_of_any_stage(&mut *conn, "record:", |rest| rest.to_string()).await?;
    rekey_problems_of_any_stage(&mut *conn, "file:", |rest| {
        ProblemKey::record("ingested_files", rest)
            .as_str()
            .to_string()
    })
    .await?;
    Ok(())
}

/// Rung 5. A blob edge table (four columns, `id` first, `blake3` last
/// with its hash check) named its owner and its name for the file as its
/// source chose: Slack's `(message_uuid, file_id)`, Notion's `(page_id,
/// ref_id)`. Each becomes `(owner_id, name)`.
async fn name_edge_columns(conn: &mut sqlx::SqliteConnection) -> Result<()> {
    let edges: Vec<(String, String, String)> = sql!(
        "etl.doltlite_raw.list_edges_with_their_own_column_names",
        "SELECT m.name, o.name, n.name
           FROM sqlite_master m, pragma_table_info(m.name) o, pragma_table_info(m.name) n
          WHERE m.type = 'table' AND m.sql LIKE '%blake3 IS NULL OR length(blake3) = 64%'
            AND (SELECT count(*) FROM pragma_table_info(m.name)) = 4
            AND (SELECT name FROM pragma_table_info(m.name) WHERE cid = 0) = 'id'
            AND (SELECT name FROM pragma_table_info(m.name) WHERE cid = 3) = 'blake3'
            AND o.cid = 1 AND n.cid = 2
            AND (o.name != 'owner_id' OR n.name != 'name')
          ORDER BY m.name"
    )
    .query_as()
    .fetch_all(&mut *conn)
    .await
    .context("find the edge tables to rename the columns of")?;
    for (table, owner, name) in edges {
        rename_columns(conn, &table, &[(&owner, "owner_id"), (&name, "name")]).await?;
    }
    Ok(())
}

/// Gives every record problem keyed under `old` the key `new_key` makes
/// of the rest of its key, its id minted again: in the shape `problems`
/// had at rung 4, when a render store kept one too.
async fn rekey_problems_of_any_stage(
    conn: &mut sqlx::SqliteConnection,
    old: &str,
    new_key: impl Fn(&str) -> String,
) -> Result<()> {
    #[derive(sqlx::FromRow)]
    struct Named {
        problem_uuid: String,
        source_id: String,
        stage: String,
        scope_key: String,
        item_uuid: Option<String>,
        field: Option<String>,
        reason: String,
        rule: Option<String>,
    }
    let end = crate::key_range::prefix_end(old).context("a prefix with an end")?;
    let rows: Vec<Named> = sql!(
        "etl.doltlite_raw.list_problems_under_old_record_prefix",
        "SELECT * FROM problems \
          WHERE scope_kind = 'entity' AND scope_key >= ? AND scope_key < ? \
          ORDER BY problem_uuid"
    )
    .query_as()
    .bind(old)
    .bind(&end)
    .fetch_all(&mut *conn)
    .await?;
    for row in &rows {
        let key = new_key(&row.scope_key[old.len()..]);
        let uuid = datalib_id::problem_id(
            &row.source_id,
            &row.stage,
            "entity",
            &key,
            row.item_uuid.as_deref(),
            row.field.as_deref(),
            &row.reason,
            row.rule.as_deref(),
            None,
        );
        move_problem(&mut *conn, &row.problem_uuid, &uuid, &key).await?;
    }
    Ok(())
}

/// Gives each problem about a record of `table` the key `new_key` makes of
/// the record's id, its own id minted again; `None` leaves it as it is.
pub(crate) async fn rekey_problems_of(
    conn: &mut sqlx::SqliteConnection,
    table: &str,
    new_key: impl Fn(&str) -> Option<crate::download_problems::ProblemKey>,
) -> Result<()> {
    use datalib_problems::ProblemRow;
    if !table_exists(&mut *conn, "problems").await? {
        return Ok(());
    }
    let prefix = crate::download_problems::ProblemKey::records_of(table);
    let end = crate::key_range::prefix_end(&prefix).context("a prefix with an end")?;
    let rows = sql!(
        "etl.doltlite_raw.list_problems_of_table",
        "SELECT * FROM problems WHERE scope_key >= ? AND scope_key < ? ORDER BY problem_uuid"
    )
    .query()
    .bind(&prefix)
    .bind(&end)
    .fetch_all(&mut *conn)
    .await?;
    for r in &rows {
        let row = ProblemRow::from_row(r)?;
        let Some(key) = new_key(&row.scope_key[prefix.len()..]) else {
            continue;
        };
        let old = row.problem_uuid.clone();
        let source = row.source_id.clone();
        let new = row.of_download_moved(&source, key.as_str());
        move_problem(&mut *conn, &old, &new.problem_uuid, &new.scope_key).await?;
    }
    Ok(())
}

async fn move_problem(
    conn: &mut sqlx::SqliteConnection,
    old_uuid: &str,
    new_uuid: &str,
    new_key: &str,
) -> Result<()> {
    sql!(
        "etl.doltlite_raw.rekey_problem",
        "UPDATE OR REPLACE problems SET problem_uuid = ?, scope_key = ? WHERE problem_uuid = ?"
    )
    .query()
    .bind(new_uuid)
    .bind(new_key)
    .bind(old_uuid)
    .execute(&mut *conn)
    .await
    .with_context(|| format!("rekey a problem to {new_key}"))?;
    Ok(())
}

/// Renames record table `old` to `new`, with its `_bookkeeping` sidecar
/// and the key of every problem about one of its records
/// (`<old>:<id>` becomes `<new>:<id>`). Drops the indexes made on either,
/// as [`rename_columns`] does. A store without `old` is left alone.
pub async fn rename_record_table(
    conn: &mut sqlx::SqliteConnection,
    old: &str,
    new: &str,
) -> Result<()> {
    if !table_exists(&mut *conn, old).await? {
        return Ok(());
    }
    for (from, to) in [
        (old.to_string(), new.to_string()),
        (format!("{old}_bookkeeping"), format!("{new}_bookkeeping")),
    ] {
        if !table_exists(&mut *conn, &from).await? {
            continue;
        }
        rename_columns(&mut *conn, &from, &[]).await?;
        // Audited: both names are quoted and came from a rung's literals.
        Sql::dynamic(
            sql_id!("etl.doltlite_raw.migrate_rename_table"),
            format!(
                "ALTER TABLE {} RENAME TO {}",
                quote_ident(&from),
                quote_ident(&to)
            ),
        )
        .query()
        .execute(&mut *conn)
        .await
        .with_context(|| format!("rename {from} to {to}"))?;
    }
    rekey_problems_of(conn, old, |id| {
        Some(crate::download_problems::ProblemKey::record(new, id))
    })
    .await
}

/// Renames each `(from, to)` column of `table`, in order, that it still
/// has under `from`, and drops every index made on it, since an index is
/// named for its columns: the open after the ladder makes the ones this
/// build declares. A rung reads none of `table`'s indexes after this.
pub async fn rename_columns(
    conn: &mut sqlx::SqliteConnection,
    table: &str,
    renames: &[(&str, &str)],
) -> Result<()> {
    let mut columns: Vec<String> = sql!(
        "etl.doltlite_raw.list_columns_to_rename",
        "SELECT name FROM pragma_table_info(?)"
    )
    .query_scalar()
    .bind(table)
    .fetch_all(&mut *conn)
    .await
    .with_context(|| format!("list the columns of {table}"))?;
    let indexes: Vec<String> = sql!(
        "etl.doltlite_raw.list_made_indexes",
        "SELECT name FROM pragma_index_list(?) WHERE origin = 'c' ORDER BY name"
    )
    .query_scalar()
    .bind(table)
    .fetch_all(&mut *conn)
    .await
    .with_context(|| format!("list the indexes of {table}"))?;
    let quoted = quote_ident(table);
    let mut statements = vec![];
    for (from, to) in renames.iter().filter(|(from, to)| from != to) {
        if let Some(column) = columns.iter_mut().find(|c| c == from) {
            *column = to.to_string();
            let (from, to) = (quote_ident(from), quote_ident(to));
            statements.push(format!("ALTER TABLE {quoted} RENAME COLUMN {from} TO {to}"));
        }
    }
    let statements = statements.into_iter().chain(
        indexes
            .iter()
            .map(|i| format!("DROP INDEX {}", quote_ident(i))),
    );
    for statement in statements {
        // Audited: every name is quoted, and came from the store's catalog
        // or a rung's literals.
        Sql::dynamic(
            sql_id!("etl.doltlite_raw.migrate_rename_columns"),
            statement.clone(),
        )
        .query()
        .execute(&mut *conn)
        .await
        .with_context(|| format!("rename {table}'s columns: {statement}"))?;
    }
    Ok(())
}

/// Rung 3. A fetch with no error bound three values to four
/// placeholders, so its sidecar holds the writer's offset in
/// `last_attempt_at_utc` and NULL in `tz_offset`. That attempt was the
/// fetch, so `fetched_at_utc` is its time.
async fn put_fetch_offsets_back(conn: &mut sqlx::SqliteConnection) -> Result<()> {
    let sidecars: Vec<String> = sql!(
        "etl.doltlite_raw.list_sidecars_with_attempt_stamps",
        "SELECT m.name FROM sqlite_master m \
         WHERE m.type = 'table' AND m.name LIKE '%\\_bookkeeping' ESCAPE '\\' \
           AND (SELECT COUNT(*) FROM pragma_table_info(m.name) \
                WHERE name IN ('fetched_at_utc', 'last_attempt_at_utc', 'tz_offset')) = 3 \
         ORDER BY m.name"
    )
    .query_scalar()
    .fetch_all(&mut *conn)
    .await?;
    for sidecar in sidecars {
        // Audited: the name is quoted; it came from the store's catalog.
        Sql::dynamic(
            sql_id!("etl.doltlite_raw.migrate_put_fetch_offset_back"),
            format!(
                "UPDATE {} SET tz_offset = last_attempt_at_utc, \
                 last_attempt_at_utc = fetched_at_utc \
                 WHERE tz_offset IS NULL AND fetched_at_utc IS NOT NULL \
                   AND last_attempt_at_utc GLOB '[+-][0-9][0-9]:[0-9][0-9]'",
                quote_ident(&sidecar)
            ),
        )
        .query()
        .execute(&mut *conn)
        .await
        .with_context(|| format!("put the fetch offsets of {sidecar} back"))?;
    }
    Ok(())
}

/// Rung 2. `sync_scope_state.last_seen_at_utc` held both kinds of value,
/// written by one function that split a time into UTC and offset and kept
/// anything else as written with no offset. So `tz_offset` is null on
/// exactly the rows that hold upstream's token, and they move to `token`.
const SCOPE_TOKENS_APART: [Statement; 4] = [
    Statement {
        what: "a sync_scope_state with a column for tokens",
        sql: "CREATE TABLE sync_scope_state_split (
    scope TEXT PRIMARY KEY,
    token TEXT NULL,
    last_seen_at_utc TEXT NULL,
    tz_offset TEXT NULL,
    CHECK ((token IS NULL) <> (last_seen_at_utc IS NULL))
)",
    },
    Statement {
        what: "copying each token to it as a token and each time as a time",
        sql: "INSERT INTO sync_scope_state_split (scope, token, last_seen_at_utc, tz_offset)
     SELECT scope,
            CASE WHEN tz_offset IS NULL THEN last_seen_at_utc END,
            CASE WHEN tz_offset IS NOT NULL THEN last_seen_at_utc END,
            tz_offset
     FROM sync_scope_state ORDER BY scope",
    },
    Statement {
        what: "dropping the old sync_scope_state",
        sql: "DROP TABLE sync_scope_state",
    },
    Statement {
        what: "naming the new table sync_scope_state",
        sql: "ALTER TABLE sync_scope_state_split RENAME TO sync_scope_state",
    },
];

// What a reader of a store's problems requires: the rung that gave
// `problems` this build's shape. A later rung that leaves `problems` alone
// leaves it readable, so the ladder may run past it.
const _: () = assert!(SHARED_LADDER.len() as u32 >= datalib_problems::SHAPE_VERSION);

/// Shared tables no build declares any more. A store that still has one
/// drops it on open, after its ladder (a rung may read it one last time),
/// so it leaves no orphan beside the source's tables; its rows stay in
/// the store's history. `sync_scope_config` recorded the config a
/// cursor was taken under, before a run worked out from the store what
/// it owes.
const RETIRED_SHARED_TABLES: &[&str] = &["sync_scope_config"];

/// The tables every raw store has that are datalib's, not the
/// source's: what a mirror must leave alone and a content diff must
/// skip. [`SHARED_DDL`]'s tables plus `_datalib_meta`, which every
/// store gets whether or not it is a raw one; a test keeps the list in
/// step with both.
pub const SHARED_TABLES: &[&str] = &[
    datalib_store_meta::TABLE,
    "sync_runs",
    "sync_scope_state",
    "problems",
];

// ── Path helper ─────────────────────────────────────────────────────

pub fn db_path_for(p: &Path) -> PathBuf {
    if p.extension().and_then(|s| s.to_str()) == Some("doltlite_db") {
        return p.to_path_buf();
    }
    crate::raw_layout::entities_db(p)
}

// ── Open ────────────────────────────────────────────────────────────

/// The file a writer's claim on `db_path` lives in: a sibling of the
/// store, and not doltlite's own `.<name>-lock`, which only makes writes
/// take turns (docs/dev/doltlite.md#locks-and-writers). The name is what
/// `datalib_core::disk` skips when it measures a tree.
pub fn lock_path_for(db_path: &Path) -> PathBuf {
    let mut name = db_path.file_name().unwrap_or_default().to_os_string();
    name.push(".lock");
    db_path.with_file_name(name)
}

/// The branch every datalib writer works on.
///
/// `main` is what a reader reads, and a writer never touches it
/// directly: it works here, and fast-forwards `main` at each seal
/// ([`commit_run`]). Everything between two seals is invisible to a
/// reader until that moment — the rows, and the schema reconcile that
/// creates the tables — because a reader resolves `main`'s tip before it
/// opens that commit.
///
/// The name is also the signal. `file_inventory` keeps one branch per scan root
/// and publishes none of them, so [`publish_to_main`] fires only for a
/// connection sitting on this exact branch and leaves every other one
/// alone.
pub const WRITER_BRANCH: &str = "datalib_writer";

/// The branch a raw store's version names: the last seal at which
/// something its readers read moved ([`moves_version`]). `main` moves at
/// every seal, a sync's own bookkeeping included (its `sync_runs` row,
/// its sidecar stamps); this moves only when content did, so a sync that
/// found nothing new wakes no consumer. Only raw stores have one
/// ([`start_content_branch`]); [`content_commit`] reads it.
pub const CONTENT_BRANCH: &str = "datalib_content";

/// Whether a change to `table` is one a raw store's consumers must see:
/// every table `datalib_history::holds_records` counts, plus `problems`,
/// so a new problem reaches the index, and `ingested_files`, which a
/// render may read. The sidecars, the run log, the cursors and the
/// coverage and when it was last checked are the sync's own.
pub fn moves_version(table: &str) -> bool {
    datalib_history::holds_records(table) || table == "problems" || table == "ingested_files"
}

/// Whether an error is "this build has no doltlite", rather than
/// anything about the store.
fn is_missing_function(e: &sqlx::Error) -> bool {
    e.to_string().contains("no such function")
}

/// Put a writer's connection on [`WRITER_BRANCH`], creating it the one
/// time it is not there yet.
///
/// In `after_connect` rather than once at open, because sqlx replaces a
/// connection that breaks and a replacement would start on the file's
/// default branch — where a writer's half-finished work would be
/// visible to every reader.
///
/// `dolt_connect_branch`, not `dolt_checkout`: the checkout writes a few
/// hundred bytes on every open, the connect nothing
/// (docs/dev/doltlite.md#branches-head-and-the-working-set).
/// `reopening_an_untouched_store_does_not_grow_it` holds it.
async fn checkout_writer_branch(
    conn: &mut sqlx::sqlite::SqliteConnection,
) -> std::result::Result<(), sqlx::Error> {
    // Absent branch is `branch not found`, which is how we learn to
    // create it rather than a failure. Creating it is a real write, and
    // happens once per file.
    match sql!(
        "etl.doltlite_raw.connect_writer_branch",
        "SELECT dolt_connect_branch(?)"
    )
    .query()
    .bind(WRITER_BRANCH)
    .execute(&mut *conn)
    .await
    {
        Ok(_) => {}
        // No doltlite: there are no branches to be on, and every read of
        // this store is as unpinned as every write.
        Err(e) if is_missing_function(&e) => return Ok(()),
        Err(_) => {
            sql!(
                "etl.doltlite_raw.create_writer_branch",
                "SELECT dolt_checkout('-b', ?)"
            )
            .query()
            .bind(WRITER_BRANCH)
            .execute(&mut *conn)
            .await?;
        }
    }
    // Read it back, because a selection that quietly did nothing is the
    // one failure this whole construction cannot survive: a fresh
    // connection is on the file's default branch, so a writer that
    // thinks it moved and did not writes to `main` — visible to every
    // reader, mid-batch, which is what the branch exists to prevent.
    // Doltlite 0.50.3 let a failed checkout through silently (#691).
    // `file_inventory::checkout_branch` reads back for the same reason.
    let active: String = sql!(
        "etl.doltlite_raw.verify_writer_branch_active",
        "SELECT active_branch()"
    )
    .query_scalar()
    .fetch_one(&mut *conn)
    .await?;
    if active != WRITER_BRANCH {
        return Err(sqlx::Error::Configuration(
            format!(
                "opened a writer on branch {active:?}, not {WRITER_BRANCH:?}: \
                 its rows would be visible to every reader before they are sealed"
            )
            .into(),
        ));
    }
    Ok(())
}

/// The commit a branch names, or `None` when this build has no doltlite
/// or the branch does not exist yet.
async fn branch_head(conn: &mut sqlx::SqliteConnection, branch: &str) -> Option<String> {
    sql!("etl.doltlite_raw.read_branch_head", "SELECT dolt_hashof(?)")
        .query_scalar()
        .bind(branch)
        .fetch_optional(&mut *conn)
        .await
        .unwrap_or(None)
        .flatten()
}

/// Fast-forward `main` to the writer's branch: the moment a seal becomes
/// visible to every reader of this file.
///
/// A force-move rather than a `dolt_merge` because one writer per file
/// means `main` only ever moves here, so the branch is always a
/// descendant of `main` and a merge would be a fast-forward anyway. Two
/// writers on one store would need the real merge.
///
/// A no-op on any other branch — see [`WRITER_BRANCH`].
///
/// `commit_run` calls this for you, and that is the seal every step and
/// provider should use. It is public for the one shape `commit_run`
/// cannot express: a commit that needs an argument of its own, such as
/// the `--date` the yolink fixture generator pins so `dolt_log()` does
/// not report build time. Such a caller commits by hand and then calls
/// this — a commit nobody can see is not a seal.
pub async fn publish_to_main(pool: &SqlitePool) -> Result<()> {
    let mut conn = pool
        .acquire()
        .await
        .context("take the store's connection to publish")?;
    publish_on(&mut conn).await
}

/// [`publish_to_main`] on a connection the caller already holds.
async fn publish_on(conn: &mut sqlx::SqliteConnection) -> Result<()> {
    let active: Option<String> = sql!(
        "etl.doltlite_raw.read_active_branch_to_publish",
        "SELECT active_branch()"
    )
    .query_scalar()
    .fetch_optional(&mut *conn)
    .await
    .unwrap_or(None);
    if active.as_deref() != Some(WRITER_BRANCH) {
        return Ok(());
    }
    // Re-pointing `main` at the commit it already names still writes a
    // few hundred bytes, on a store nobody touched. Only
    // `reopening_an_untouched_store_does_not_grow_it` would notice: the
    // leak leaves `dolt_log` unchanged and `dolt_status` clean.
    if branch_head(conn, WRITER_BRANCH).await != branch_head(conn, "main").await {
        sql!(
            "etl.doltlite_raw.fast_forward_main",
            "SELECT dolt_branch('-f', 'main', ?)"
        )
        .query()
        .bind(WRITER_BRANCH)
        .execute(&mut *conn)
        .await
        .context("fast-forward main to the writer branch")?;
    }
    // After `main`, and on every publish rather than only one that moved
    // it, so a crash between the two moves is finished by the next.
    advance_content(conn).await
}

/// Move [`CONTENT_BRANCH`] to the writer's head if content moved since
/// it last did. A no-op in a store with no such branch.
async fn advance_content(conn: &mut sqlx::SqliteConnection) -> Result<()> {
    let Some(content) = branch_head(conn, CONTENT_BRANCH).await else {
        return Ok(());
    };
    let Some(head) = branch_head(conn, WRITER_BRANCH).await else {
        return Ok(());
    };
    if content == head || !content_moved(conn, &content, &head).await? {
        return Ok(());
    }
    sql!(
        "etl.doltlite_raw.move_content_branch",
        "SELECT dolt_branch('-f', ?, ?)"
    )
    .query()
    .bind(CONTENT_BRANCH)
    .bind(WRITER_BRANCH)
    .execute(&mut *conn)
    .await
    .context("move the content branch")?;
    Ok(())
}

/// Whether any table [`moves_version`] counts changed its rows or its
/// shape, or came or went, between two commits.
async fn content_moved(conn: &mut sqlx::SqliteConnection, from: &str, to: &str) -> Result<bool> {
    let tables: Vec<String> = sql!(
        "etl.doltlite_raw.list_content_tables_moved", // A table added or dropped has `''` on the side it is missing from.
        "SELECT coalesce(nullif(to_table_name, ''), from_table_name) FROM dolt_diff_summary \
         WHERE from_ref = ? AND to_ref = ? AND (data_change = 1 OR schema_change = 1)"
    )
    .query_scalar()
    .bind(from)
    .bind(to)
    .fetch_all(&mut *conn)
    .await
    .context("dolt_diff_summary")?;
    Ok(tables.iter().any(|t| moves_version(t)))
}

/// Give a raw store its [`CONTENT_BRANCH`], at `main`, the one time it
/// has none: before this open's own schema commit, so a store a build
/// before this one wrote keeps the version it last reported unless the
/// commit changes content.
async fn start_content_branch(pool: &SqlitePool) -> Result<()> {
    let mut conn = pool
        .acquire()
        .await
        .context("take the store's connection to start its content branch")?;
    if branch_head(&mut conn, CONTENT_BRANCH).await.is_some()
        || branch_head(&mut conn, "main").await.is_none()
    {
        return Ok(());
    }
    sql!(
        "etl.doltlite_raw.create_content_branch",
        "SELECT dolt_branch(?, 'main')"
    )
    .query()
    .bind(CONTENT_BRANCH)
    .execute(&mut *conn)
    .await
    .context("start the content branch")?;
    Ok(())
}

/// The pool every open shares: one connection, never recycled.
///
/// Pool size 1 with no recycling because doltlite's HEAD and active
/// branch are per connection, and a replacement connection starts on the
/// default branch. See the README.
///
/// A writer's connection also holds the file's writer lock, for exactly
/// as long as the connection lives: the lock is handed to the connection
/// in the pool's `after_connect` hook and released by SQLite when the
/// connection closes ([`attach_writer_lock`]). So there is no handle that
/// can commit without holding the lock, and a second writer — another
/// process, or a second pool in this one — is refused at open with the
/// holder named, instead of committing the first one's half-written
/// batch (the README's "one writer per file"). `close().await` waits for
/// the connection to close, so it is also the moment the lock is free.
///
/// The acquire timeout is [`datalib_pin::acquire_timeout`].
async fn connect_pool(db_path: &Path, access: Access, on_branch: bool) -> Result<SqlitePool> {
    let writable = access == Access::ReadWrite;
    let mut options = SqlitePoolOptions::new()
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .acquire_timeout(datalib_pin::acquire_timeout());
    if writable {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create dir {}", parent.display()))?;
        }
        // Taken here, before the connection, so a refusal is this open's
        // error rather than a connect failure inside sqlx.
        let lock = std::sync::Mutex::new(Some(take_writer_lock(db_path)?));
        let db_path = db_path.to_path_buf();
        options = options.after_connect(move |conn, _meta| {
            let taken = lock.lock().unwrap_or_else(|e| e.into_inner()).take();
            let db_path = db_path.clone();
            Box::pin(async move {
                // The first connection gets the lock taken at open; a
                // replacement — sqlx re-connecting after the first broke —
                // takes it afresh, and is refused like anyone else if the
                // old connection is still closing.
                let lock = match taken {
                    Some(lock) => lock,
                    None => take_writer_lock(&db_path)
                        .map_err(|e| sqlx::Error::Configuration(e.into()))?,
                };
                attach_writer_lock(conn, lock).await?;
                if !on_branch {
                    return Ok(());
                }
                checkout_writer_branch(conn).await
            })
        });
    }
    // No `journal_mode` pragma: doltlite has no journal and ignores it
    // (docs/dev/doltlite.md#plain-sqlite-files-and-sqlite-compatibility).
    let opts = datalib_sqlite_open::file(db_path)
        // A reader never conjures a store: an absent file is a real error for
        // it, where for the owner it is the first run.
        .create_if_missing(writable)
        .read_only(!writable);
    options.connect_with(opts).await.context("open sqlite pool")
}

/// Give the lock to the connection, to be released when the connection
/// closes. SQLite has no user-data slot on a connection, but a function
/// registered with a destructor has its destructor run at
/// `sqlite3_close` — the call `Pool::close()` waits on — so a no-op
/// function whose "application data" is the lock ties the two lifetimes
/// together.
async fn attach_writer_lock(
    conn: &mut sqlx::sqlite::SqliteConnection,
    lock: FileLock,
) -> std::result::Result<(), sqlx::Error> {
    use libsqlite3_sys::{
        sqlite3_context, sqlite3_create_function_v2, sqlite3_value, SQLITE_OK, SQLITE_UTF8,
    };
    use std::ffi::{c_int, c_void};

    unsafe extern "C" fn holds(_: *mut sqlite3_context, _: c_int, _: *mut *mut sqlite3_value) {}
    unsafe extern "C" fn release(app: *mut c_void) {
        // Safety: `app` is the `Box<FileLock>` leaked below, and SQLite
        // calls this exactly once, when the connection closes.
        drop(unsafe { Box::from_raw(app.cast::<FileLock>()) });
    }

    let mut handle = conn.lock_handle().await?;
    let db = handle.as_raw_handle().as_ptr();
    let app = Box::into_raw(Box::new(lock)).cast::<c_void>();
    // Safety: `db` is the live connection sqlx just handed us, the name is
    // a NUL-terminated literal, and the callbacks have the types the
    // bindings give them.
    let rc = unsafe {
        sqlite3_create_function_v2(
            db,
            c"datalib_writer_lock".as_ptr(),
            0,
            SQLITE_UTF8,
            app,
            Some(holds),
            None,
            None,
            Some(release),
        )
    };
    if rc != SQLITE_OK {
        // SQLite does not run the destructor on a failed registration.
        // Safety: `app` is the box leaked above, which SQLite did not keep.
        drop(unsafe { Box::from_raw(app.cast::<FileLock>()) });
        return Err(sqlx::Error::Configuration(
            format!("register the writer-lock holder on the connection: sqlite rc {rc}").into(),
        ));
    }
    Ok(())
}

/// How long a writer waits for a lock its own process still holds. A
/// dropped handle's connection closes on sqlx's worker thread a moment
/// after the drop, and that moment is the whole reason the README says
/// close, not drop; waiting it out keeps a stray drop from becoming a
/// refusal that depends on the machine's speed. A second *live* writer
/// in this process is still refused, a little later.
const OWN_CLOSE_GRACE: Duration = Duration::from_secs(2);

fn take_writer_lock(db_path: &Path) -> Result<FileLock> {
    let mine = format!("(pid {})", std::process::id());
    let (mut lock, waited_on_own) = acquire_writer_lock(db_path, &mine)?;
    // Only a wait on our own pid says a handle was dropped: the first try
    // can itself take a while on a busy disk, and that is no one's bug.
    if let Some(waited) = waited_on_own {
        tracing::warn!(
            path = %db_path.display(),
            waited_ms = waited.as_millis() as u64,
            "a previous writer in this process was still closing; a handle was \
             dropped where it should have been close().await-ed"
        );
    }
    let program = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "?".to_string());
    lock.describe(&format!("{program} {mine}"));
    Ok(lock)
}

/// The writer lock, and how long it waited for a holder in this process
/// (`mine`) to let go: `None` when nothing in this process held it.
fn acquire_writer_lock(db_path: &Path, mine: &str) -> Result<(FileLock, Option<Duration>)> {
    let lock_path = lock_path_for(db_path);
    let started = std::time::Instant::now();
    let mut waited_on_own = false;
    loop {
        match FileLock::acquire(&lock_path) {
            Ok(lock) => return Ok((lock, waited_on_own.then(|| started.elapsed()))),
            Err(LockError::Held { holder, .. })
                if holder.as_deref().is_some_and(|h| h.ends_with(mine))
                    && started.elapsed() < OWN_CLOSE_GRACE =>
            {
                waited_on_own = true;
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(LockError::Held { holder, .. }) => bail!(
                "{} already has a writer: {}. One writer per doltlite file — wait for it, \
                 or open read-only (datalib/backend/etl/README.md, \"Connection pools\")",
                db_path.display(),
                holder.unwrap_or_else(|| "(holder unknown)".to_string())
            ),
            Err(other) => return Err(anyhow!("{other}")),
        }
    }
}

/// What `open` does with a table whose stored shape the DDL can no
/// longer be reached from by `ADD COLUMN` alone: a column removed,
/// renamed or retyped, a key or a `NOT NULL` changed. See the README
/// §"Schema self-healing".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnSchemaBreak {
    /// Fail the open, naming the table and the change, and leave the
    /// file as it was. Raw stores: their rows may be the only copy.
    Refuse,
    /// Drop the table, recreate it empty, and clear the store's
    /// cursors so the next run refills it. Derived stores, whose rows
    /// are a function of another store.
    Rebuild,
}

/// [`open`] without the shared download-bookkeeping tables. A *derived*
/// store — render output, an index — would otherwise get
/// `sync_runs` and the scope tables as three empty tables suggesting a
/// provenance it lacks. `kind` is what its `_datalib_meta` names it.
/// Always [`OnSchemaBreak::Rebuild`]: every row is a function of some
/// other store, so a rebuild costs a pass over that store.
pub async fn open_derived(db_path: &Path, ddl: &[&str], kind: StoreKind) -> Result<SqlitePool> {
    open_derived_indexed(db_path, ddl, &[], kind).await
}

/// [`open_derived`], plus `lookup_indexes`: indexes that change no row,
/// created after `ddl` and left out of the shape `_datalib_meta` records,
/// so adding one does not make every reader see a store in a new shape.
pub async fn open_derived_indexed(
    db_path: &Path,
    ddl: &[&str],
    lookup_indexes: &[&str],
    kind: StoreKind,
) -> Result<SqlitePool> {
    open_inner(
        db_path,
        ddl,
        lookup_indexes,
        Shared::InOwnDdl,
        kind,
        OnSchemaBreak::Rebuild,
        &[],
    )
    .await
}

/// [`open_derived_indexed`] for a derived store with a migration ladder:
/// the rungs above its `schema_version` run first, one commit each, as
/// [`open_migrating`]'s do, on a store that records `written_for` of its
/// version; any other store is rebuilt. A ladder lets a table filled
/// from what the store already holds reach a store without rebuilding it.
pub async fn open_derived_laddered(
    db_path: &Path,
    ddl: &[&str],
    lookup_indexes: &[&str],
    kind: StoreKind,
    ladder: &[Migration],
    written_for: fn(u32) -> datalib_store_meta::Shape,
) -> Result<SqlitePool> {
    open_climbing(
        db_path,
        ddl,
        lookup_indexes,
        Shared::InOwnDdl,
        kind,
        OnSchemaBreak::Rebuild,
        ladder,
        Some(written_for),
    )
    .await
}

/// The shape an owner's open records in `_datalib_meta.schema_hash` for a
/// store opened with `ddl`: blake3 over `_datalib_meta`'s own DDL, then
/// `ddl`, in order.
pub fn recorded_shape<'a>(ddl: impl IntoIterator<Item = &'a str>) -> String {
    datalib_store_meta::schema_hash(std::iter::once(datalib_store_meta::DDL).chain(ddl))
}

/// The whole shape [`open_derived_indexed`] gives a store opened with
/// `ddl` and `lookup_indexes`: what a reader of that store requires
/// (`datalib_store_meta::require`).
pub fn derived_shape(ddl: &[&str], lookup_indexes: &[&str]) -> datalib_store_meta::Shape {
    shape_opened_with(ddl, lookup_indexes, Shared::InOwnDdl, &[])
}

/// [`derived_shape`] for a store at rung `ladder_version` of its ladder,
/// `ddl` being what it holds there: what [`open_derived_laddered`]
/// recorded for it, when that was the ladder's top.
pub fn derived_shape_at(
    ddl: &[&str],
    lookup_indexes: &[&str],
    ladder_version: u32,
) -> datalib_store_meta::Shape {
    let mut shape = derived_shape(ddl, lookup_indexes);
    shape.versions.schema = ladder_version;
    shape
}

/// The whole shape [`open_curated`] gives a store opened with `ddl` and
/// `ladder`: what a reader of that store requires.
pub fn curated_shape(ddl: &[&str], ladder: &[Migration]) -> datalib_store_meta::Shape {
    shape_opened_with(ddl, &[], Shared::None, ladder)
}

/// Which of the framework's shared tables a store holds, and so whether
/// its open climbs [`SHARED_LADDER`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shared {
    /// A raw store: the open adds [`SHARED_DDL`] to the owner's DDL.
    Added,
    /// Any other store: whatever its own DDL holds of them (`problems`,
    /// in a render store). A rung checks for the table it changes.
    InOwnDdl,
    /// A curated store: none of them. It never climbs the shared ladder,
    /// and records 0 on it.
    None,
}

/// The shape [`open_inner`] records for its arguments, and the one place
/// it is computed.
fn shape_opened_with(
    extra_ddl: &[&str],
    lookup_indexes: &[&str],
    shared_tables: Shared,
    ladder: &[Migration],
) -> datalib_store_meta::Shape {
    let (shared, shared_indexes): (&[&str], &[&str]) = if shared_tables == Shared::Added {
        (SHARED_DDL, SHARED_LOOKUP_INDEXES)
    } else {
        (&[], &[])
    };
    let indexes: Vec<&str> = lookup_indexes
        .iter()
        .chain(shared_indexes)
        .copied()
        .collect();
    datalib_store_meta::Shape {
        tables: recorded_shape(extra_ddl.iter().chain(shared).copied()),
        indexes: (!indexes.is_empty()).then(|| datalib_store_meta::schema_hash(indexes)),
        versions: datalib_store_meta::Versions {
            schema: datalib_store_meta::ladder::top(ladder),
            shared: match shared_tables {
                Shared::None => 0,
                Shared::Added | Shared::InOwnDdl => datalib_store_meta::ladder::top(SHARED_LADDER),
            },
        },
    }
}

/// A raw store, for the process that owns it, with no migrations.
/// [`OnSchemaBreak::Refuse`].
pub async fn open(db_path: &Path, extra_ddl: &[&str]) -> Result<SqlitePool> {
    open_migrating(db_path, extra_ddl, &[]).await
}

/// [`open`] for a provider whose `schema_raw.rs` keeps a migration
/// ladder: the rungs above the store's `schema_version` run first, one
/// commit each, and the DDL is compared to the result. A ladder is how
/// a non-additive change reaches an existing store without a refusal.
pub async fn open_migrating(
    db_path: &Path,
    extra_ddl: &[&str],
    ladder: &[Migration],
) -> Result<SqlitePool> {
    open_inner(
        db_path,
        extra_ddl,
        &[],
        Shared::Added,
        StoreKind::Raw,
        OnSchemaBreak::Refuse,
        ladder,
    )
    .await
}

/// A store whose rows a person wrote by hand, for its one writer: no
/// download bookkeeping, and [`OnSchemaBreak::Refuse`], since nothing
/// can rebuild it. Its `ladder` runs as [`open_migrating`]'s does.
pub async fn open_curated(
    db_path: &Path,
    ddl: &[&str],
    kind: StoreKind,
    ladder: &[Migration],
) -> Result<SqlitePool> {
    open_inner(
        db_path,
        ddl,
        &[],
        Shared::None,
        kind,
        OnSchemaBreak::Refuse,
        ladder,
    )
    .await
}

/// [`open`] with the policy said rather than taken from the process.
pub async fn open_with(
    db_path: &Path,
    extra_ddl: &[&str],
    on_break: OnSchemaBreak,
) -> Result<SqlitePool> {
    open_inner(
        db_path,
        extra_ddl,
        &[],
        Shared::Added,
        StoreKind::Raw,
        on_break,
        &[],
    )
    .await
}

/// The error [`OnSchemaBreak::Refuse`] fails an open with: every table
/// whose stored shape the DDL cannot be reached from additively, and
/// what differs. The file was not changed.
#[derive(Debug)]
pub struct SchemaBreak {
    pub store: PathBuf,
    /// `(table, what differs)`, in DDL order.
    pub breaks: Vec<(String, String)>,
}

impl std::fmt::Display for SchemaBreak {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(
            f,
            "{} has a shape this build's DDL cannot be reached from by adding columns, \
             and its rows may be the only copy, so nothing was changed:",
            self.store.display()
        )?;
        for (table, what) in &self.breaks {
            writeln!(f, "  {table}: {what}")?;
        }
        write!(
            f,
            "Either add a rung to the provider's migration ladder (etl/README.md §\"The \
             migration ladder\"), or — if upstream still has the data — empty this \
             source and download it again: `datalib-pipeline reset <data_root> \
             <source>/ingest`, then `datalib-pipeline sync <data_root> <source>/ingest`."
        )
    }
}

impl std::error::Error for SchemaBreak {}

/// Open a store to read data somebody else owns.
///
/// **[`open`] writes on the way in, and that is fine for the process that owns
/// the store and wrong for everyone else.** It discards a dirty working tree,
/// reconciles the schema, and then commits. For the owner those are three
/// useful things. For a reader they are three ways to write to a file it does
/// not own, and under streaming the damage is specific: the reader's own open
/// throws away the producer's half-written batch.
///
/// So this does none of it. It resolves the commit to read — the one the
/// caller was given, or HEAD — and opens `<store>@<hash>` read-only: a
/// detached connection whose plain table names read that commit, whose
/// schema is that commit's, and which the engine refuses to write
/// (`attempt to write a readonly database`). A store with nothing readable
/// committed — a file its writer has only just created, no commit, or none
/// holding a table — yields `None` rather
/// than a reader onto its working set; the caller decides what that means
/// (a consumer does nothing in that run).
///
/// A store a reader is handed is in this build's shape: the launch's prepare
/// pass migrates every raw store, and a render refuses one it could not
/// (`datalib_store_meta::require`). A read naming a table or column that
/// commit lacks is a damaged store and fails, saying so; nothing probes
/// and falls back. A mirrored store, whose tables are the upstream app's
/// and vary with its version, is the one place to ask [`table_exists`] or
/// [`column_exists`].
pub async fn open_reader(db_path: &Path, commit: Option<&str>) -> Result<Option<Reader>> {
    let pin = match commit {
        Some(commit) => crate::pin::Pin::at(commit)?,
        None => {
            // Its writer creates the file before writing a page, and a
            // read-only open of an empty file fails.
            if std::fs::metadata(db_path).is_ok_and(|m| m.len() == 0) {
                return Ok(None);
            }
            let main = connect_pool(db_path, Access::ReadOnly, false).await?;
            let head = datalib_pin::head(&main).await;
            main.close().await;
            match head? {
                Some(pin) => pin,
                None => return Ok(None),
            }
        }
    };
    let pool = datalib_pin::open_at(db_path, &pin)
        .await
        .with_context(|| format!("open {} at {}", db_path.display(), pin.commit()))?;
    if !datalib_pin::holds_a_table(&pool).await? {
        tracing::warn!(
            store = %db_path.display(),
            commit = pin.commit(),
            "no table at this commit: unreadable, not empty",
        );
        pool.close().await;
        return Ok(None);
    }
    Ok(Some(Reader { pool, pin }))
}

/// [`open_reader`] at the commit a consumer's cursor names, as
/// [`resolve_commit`] finds it: `commit`, or once a fold has replaced it,
/// the commit holding `tree`. A reader of what a consumer read (the
/// document viewer, at the grid index's commit) opens this way, so a
/// compaction between the consumer's runs does not lose it. An error when
/// the store holds neither.
pub async fn open_reader_at_cursor(
    db_path: &Path,
    commit: &str,
    tree: Option<&str>,
) -> Result<Option<Reader>> {
    let main = connect_pool(db_path, Access::ReadOnly, false).await?;
    let resolved = resolve_commit(&main, commit, tree).await;
    main.close().await;
    let Some(resolved) = resolved? else {
        anyhow::bail!(
            "{} holds neither commit {commit} nor a commit of its tree {}",
            db_path.display(),
            tree.unwrap_or("(none recorded)")
        );
    };
    open_reader(db_path, Some(&resolved)).await
}

/// A store somebody else writes, read at one commit ([`Reader::pin`]).
/// Derefs to its pool, so queries run against `&*reader` or
/// [`Reader::pool`] with the tables' own names.
pub struct Reader {
    pool: SqlitePool,
    pin: crate::pin::Pin,
}

impl Reader {
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub fn pin(&self) -> &crate::pin::Pin {
        &self.pin
    }

    /// Wait for the connection to actually go away; dropping the handle
    /// only schedules that.
    pub async fn close(self) {
        self.pool.close().await;
    }
}

impl std::ops::Deref for Reader {
    type Target = SqlitePool;

    fn deref(&self) -> &SqlitePool {
        &self.pool
    }
}

/// Whether a pool may write the file it opens. See [`open_reader`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Access {
    ReadWrite,
    ReadOnly,
}

async fn open_inner(
    db_path: &Path,
    extra_ddl: &[&str],
    lookup_indexes: &[&str],
    shared_tables: Shared,
    kind: StoreKind,
    on_break: OnSchemaBreak,
    ladder: &[Migration],
) -> Result<SqlitePool> {
    open_climbing(
        db_path,
        extra_ddl,
        lookup_indexes,
        shared_tables,
        kind,
        on_break,
        ladder,
        None,
    )
    .await
}

/// [`open_inner`], where `written_for` says the shape the store records at
/// each rung of `ladder`: its rungs then run only on a store that records
/// exactly that shape, since each was written for it. Any other store is
/// rebuilt by the open ([`OnSchemaBreak::Rebuild`]), which fills what the
/// rungs would have.
#[allow(clippy::too_many_arguments)]
async fn open_climbing(
    db_path: &Path,
    extra_ddl: &[&str],
    lookup_indexes: &[&str],
    shared_tables: Shared,
    kind: StoreKind,
    on_break: OnSchemaBreak,
    ladder: &[Migration],
    written_for: Option<fn(u32) -> datalib_store_meta::Shape>,
) -> Result<SqlitePool> {
    // Logged at every call so a stray second open against an already-open
    // file is attributable in the run log.
    let started = std::time::Instant::now();
    let store = path_label(db_path);
    tracing::info!(store, "opening the store");
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create dir {}", parent.display()))?;
    }
    let pool = connect_pool(db_path, Access::ReadWrite, true).await?;
    // Before anything writes: a store a newer line of datalib wrote is
    // refused whole, because the reconcile below would drop what it
    // does not know (`datalib_store_meta::guard`).
    let written_by = datalib_store_meta::read(&pool)
        .await
        .with_context(|| format!("read _datalib_meta of {}", db_path.display()))?;
    if let Err(newer) = datalib_store_meta::refuse_if_newer(db_path, written_by.as_ref()) {
        pool.close().await;
        return Err(anyhow::Error::new(newer));
    }
    // A store starts at its last commit. Whatever a crashed or interrupted
    // writer left in the working set was never at a seal boundary, and every
    // reader pins commits, so nobody was promised it.
    discard_dirty_working_tree(&pool, db_path).await?;
    // A writer that died between its commit and its publication left the
    // branch ahead of `main`. The commit is a seal the last run meant to
    // make, so finish it rather than leaving it stranded where no reader
    // can see it.
    publish_to_main(&pool).await?;
    if kind == StoreKind::Raw {
        start_content_branch(&pool).await?;
    }
    // The ladder, before the DDL is compared to anything: a rung is how
    // the store gets from the shape an older build left to the one this
    // DDL declares. Each rung is its own commit, so a crash between two
    // leaves a store the next open resumes from. A file with no tables
    // — a new one — has no rung to run: the DDL below creates it at
    // the ladder's top. And a caller with no DDL (`open_index`, a reset)
    // does no schema work at all, the ladder included.
    let shared: &[&str] = if shared_tables == Shared::Added {
        SHARED_DDL
    } else {
        &[]
    };
    let bare = extra_ddl.is_empty() && shared.is_empty();
    let has_tables = !user_tables(&pool).await?.is_empty();
    // The shared ladder first: the framework's tables are below the
    // owner's, and an owner's rung may read them.
    for (which, rungs_of) in [(Ladder::Shared, SHARED_LADDER), (Ladder::Own, ladder)] {
        // A curated store that an older build stepped up the shared
        // ladder records a rung of it; the open below records 0.
        if which == Ladder::Shared && shared_tables == Shared::None {
            continue;
        }
        let stored = datalib_store_meta::ladder::stored_version(&pool, which).await?;
        let top = datalib_store_meta::ladder::top(rungs_of);
        if bare {
            continue;
        }
        if stored > top {
            pool.close().await;
            return Err(
                anyhow::Error::new(datalib_store_meta::ladder::AheadOfLadder { stored, top })
                    .context(format!("open {}", db_path.display())),
            );
        }
        if !has_tables {
            continue;
        }
        let climbs_from_here = match (which, written_for) {
            (Ladder::Own, Some(at)) => {
                written_by.as_ref().map(|m| m.schema_hash.as_str())
                    == Some(at(stored).tables.as_str())
            }
            _ => true,
        };
        if !climbs_from_here {
            tracing::info!(
                store,
                "the store is not in the shape its ladder starts from; it is rebuilt instead"
            );
            continue;
        }
        for rung in datalib_store_meta::ladder::pending(rungs_of, stored)? {
            // The meta table has to exist for the rung to bump the
            // version; a store from before the table is at version 0 and
            // gets it here.
            Sql::ddl(
                sql_id!("etl.doltlite_raw.create_meta_table"),
                datalib_store_meta::DDL,
            )
            .query()
            .execute(&pool)
            .await
            .context("create _datalib_meta before migrating")?;
            let range = datalib_store_meta::ladder::MigrationRange {
                ladder: which,
                from: stored,
                top,
                store_bytes: std::fs::metadata(db_path).ok().map(|m| m.len()),
            };
            datalib_store_meta::ladder::apply(&pool, rung, &range).await?;
            let label = match which {
                Ladder::Shared => "migrate shared",
                Ladder::Own => "migrate",
            };
            commit_run(&pool, &format!("{label} v{}: {}", rung.version, rung.name))
                .await
                .with_context(|| format!("commit migration v{}", rung.version))?;
        }
    }
    if shared_tables == Shared::Added {
        for table in RETIRED_SHARED_TABLES {
            // Audited: `table` is one of the `&'static str` names above.
            Sql::dynamic(
                sql_id!("etl.doltlite_raw.drop_retired_shared_table"),
                format!("DROP TABLE IF EXISTS {table}"),
            )
            .query()
            .execute(&pool)
            .await
            .with_context(|| format!("drop the retired {table}"))?;
        }
    }
    // Tables, then indexes — see the README for why the order is
    // load-bearing. `parse_create_table_name` returns `None` for exactly
    // the statements that must wait.
    // `_datalib_meta` first, in every store: it says which build wrote
    // the file, and it goes in the same schema commit as the rest.
    let meta_ddl: &[&str] = &[datalib_store_meta::DDL];
    let ddl = || meta_ddl.iter().chain(extra_ddl).chain(shared);
    let is_create_table = |stmt: &&&str| parse_create_table_name(stmt).is_some();
    // Every table is planned against the file as it is before anything
    // is created or altered: a refusal has to leave the file untouched,
    // and it has to name every break, not the first.
    let mut plans = Vec::new();
    for stmt in ddl().filter(is_create_table) {
        let table = parse_create_table_name(stmt).expect("filtered on it");
        let plan = plan_table_schema(&pool, stmt, &table)
            .await
            .with_context(|| format!("plan schema: {table}"))?;
        plans.push((*stmt, table, plan));
    }
    // A break in an empty table loses nothing, so it is rebuilt whatever
    // the policy: that is how a reset store gets past a shape this build
    // cannot reach.
    let mut breaks: Vec<(String, String)> = Vec::new();
    for (_, table, plan) in &plans {
        if let TablePlan::Break(what) = plan {
            if !table_is_empty(&pool, table).await? {
                breaks.push((table.clone(), what.clone()));
            }
        }
    }
    if !breaks.is_empty() && on_break == OnSchemaBreak::Refuse {
        pool.close().await;
        return Err(anyhow::Error::new(SchemaBreak {
            store: db_path.to_path_buf(),
            breaks,
        }));
    }
    let mut created = Vec::new();
    let mut recreated = Vec::new();
    for (stmt, table, plan) in &plans {
        match apply_table_plan(&pool, stmt, table, plan, on_break)
            .await
            .with_context(|| format!("reconcile schema: {table}"))?
        {
            Reconciled::Kept => {}
            Reconciled::Created => created.push(table.clone()),
            Reconciled::Recreated => recreated.push(table.clone()),
        }
    }
    // A table that appeared in a store that already had others is as
    // empty as a recreated one, and a cursor that says "read through
    // here" would leave it empty until upstream changed. A store whose
    // every table was just created is a first open, with no cursor to
    // clear.
    let first_open = created.len() == plans.len();
    if !recreated.is_empty() || (!created.is_empty() && !first_open) {
        clear_cursors(&pool, &created, &recreated).await?;
    }
    // Indexes last, so they see the reconciled columns — and so a
    // recreate costs no index.
    let shared_indexes: &[&str] = if shared_tables == Shared::Added {
        SHARED_LOOKUP_INDEXES
    } else {
        &[]
    };
    for stmt in ddl()
        .filter(|s| !is_create_table(s))
        .chain(lookup_indexes)
        .chain(shared_indexes)
    {
        Sql::dynamic(sql_id!("etl.doltlite_raw.apply_index_ddl"), *stmt)
            .query()
            .execute(&pool)
            .await
            .with_context(|| {
                format!(
                    "apply DDL: {}",
                    stmt.split_once('(').map(|p| p.0).unwrap_or(stmt)
                )
            })?;
    }
    // A caller with no DDL of its own installs its schema itself, writes
    // the meta rows for it and commits it itself (`open_index`); a commit
    // here would carry nothing it wants.
    if bare {
        return Ok(pool);
    }
    let shape = shape_opened_with(extra_ddl, lookup_indexes, shared_tables, ladder);
    let meta_moved = datalib_store_meta::write(&pool, kind, &shape)
        .await
        .with_context(|| format!("write _datalib_meta for {}", db_path.display()))?;
    // Commit the schema before handing back the pool, so readers and the
    // run's deltas start from a commit that has every table. The message
    // names the build when the meta rows moved — a new
    // datalib, or a new shape — so `dolt_log` reads as an upgrade history.
    let message = if meta_moved {
        format!(
            "schema: apply DDL (Datalib {})",
            datalib_runtime::build_id::DATALIB_VERSION
        )
    } else {
        "schema: apply DDL".to_string()
    };
    commit_run(&pool, &message)
        .await
        .context("commit schema after DDL")?;
    // And check it took, unconditionally.
    //
    // A store with tables but no committed schema is the one shape a reader
    // cannot tell from an empty source — `pin::head` refuses it for exactly
    // that reason — so an `open` that left one behind says so here, where
    // the store is still ours, rather than letting a consumer find it and
    // silently skip.
    //
    // Not gated on `has_dolt_extensions`. Every binary that links sqlx links
    // doltlite (MODULE.bazel routes `libsqlite3-sys` at our static archive),
    // so a build without the extensions is not a supported configuration —
    // it is a broken one, and it fails *quietly*: `commit_run` returns
    // `Ok(None)` so nothing ever commits, `head_commit` returns `Ok(None)`
    // so every success reads as new downstream, and `pin::head` returns `None`
    // so every render skips. A whole pipeline that does nothing and reports
    // success. This is the first place that would notice, so it does.
    //
    // Same predicate the reader uses, not a second copy of it: a store this
    // says is fine and `pin::head` then refuses would be the worst of both.
    // Reachable only past `bare`, so `_datalib_meta` and the caller's DDL
    // have been created -- the predicate's "a file with no tables is not
    // readable" arm cannot fire here.
    anyhow::ensure!(
        crate::pin::carries_committed_schema(&pool).await,
        "opened {} but its tables are not committed: either the schema \
         commit did not take, or this binary is not linked against doltlite. \
         A reader cannot tell either from a source that lost every row.",
        db_path.display()
    );
    let elapsed_ms = started.elapsed().as_millis() as u64;
    tracing::info!(store, elapsed_ms, "the store is open");
    Ok(pool)
}

/// One column's introspected shape, from `PRAGMA table_xinfo`. Two
/// columns compare equal when a row written under one reads correctly
/// under the other: the name, the declared type, nullability, the
/// default, the place in the primary key, and whether it is generated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnInfo {
    pub name: String,
    /// Upper-cased with its whitespace collapsed, so `varchar(36)` and
    /// `VARCHAR (36)` are one type.
    pub decl_type: String,
    pub not_null: bool,
    pub default: Option<String>,
    /// 1-based position in the primary key, 0 when not part of it.
    pub pk: i64,
    /// `hidden` 2 (VIRTUAL) or 3 (STORED).
    pub generated: bool,
    /// Only a STORED generated column cannot be added to an existing
    /// table; a VIRTUAL one can.
    pub stored_generated: bool,
}

impl ColumnInfo {
    fn describe(&self) -> String {
        let mut s = format!("{} {}", self.name, self.decl_type);
        if self.not_null {
            s.push_str(" NOT NULL");
        }
        if let Some(d) = &self.default {
            s.push_str(&format!(" DEFAULT {d}"));
        }
        if self.pk > 0 {
            s.push_str(&format!(" PRIMARY KEY#{}", self.pk));
        }
        if self.generated {
            s.push_str(if self.stored_generated {
                " GENERATED STORED"
            } else {
                " GENERATED VIRTUAL"
            });
        }
        s
    }
}

/// Whether `table` has `column`, for a reader of a mirrored store, whose
/// columns are the upstream app's and vary with its version. A missing
/// table reads as "no such column" rather than an error.
pub async fn column_exists(pool: &SqlitePool, table: &str, column: &str) -> Result<bool> {
    Ok(table_columns(pool, table)
        .await?
        .iter()
        .any(|c| c.name == column))
}

/// Whether the store has `table`: for a reader of a store whose tables
/// vary with what upstream had (a mirrored file from an older app), or a
/// rung.
pub async fn table_exists<'e>(db: impl sqlx::SqliteExecutor<'e>, table: &str) -> Result<bool> {
    let n: i64 = sql!(
        "etl.doltlite_raw.find_table_by_name",
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?"
    )
    .query_scalar()
    .bind(table)
    .fetch_one(db)
    .await
    .with_context(|| format!("look for table {table}"))?;
    Ok(n > 0)
}

/// Empty vec if the table does not exist (no error).
/// Every table in the file that is ours to touch.
async fn table_is_empty(pool: &SqlitePool, table: &str) -> Result<bool> {
    // Audited: the name is quoted.
    let any: bool = Sql::dynamic(
        sql_id!("etl.doltlite_raw.check_table_has_rows"),
        format!("SELECT EXISTS(SELECT 1 FROM {})", quote_ident(table)),
    )
    .query_scalar()
    .fetch_one(pool)
    .await
    .with_context(|| format!("is {table} empty"))?;
    Ok(!any)
}

/// `name` as an SQL identifier, whatever it holds. A store's table and
/// column names are not always ours: a mirrored store's come from the
/// source file, so every name read back out of a catalog is quoted.
pub fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

async fn user_tables(pool: &SqlitePool) -> Result<Vec<String>> {
    sql!(
        "etl.doltlite_raw.list_user_tables",
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'"
    )
    .query_scalar()
    .fetch_all(pool)
    .await
    .context("list tables")
}

async fn table_columns(pool: &SqlitePool, table: &str) -> Result<Vec<ColumnInfo>> {
    // Audited: the name is quoted.
    let rows = Sql::dynamic(
        sql_id!("etl.doltlite_raw.read_table_columns"),
        format!("PRAGMA table_xinfo({})", quote_ident(table)),
    )
    .query()
    .fetch_all(pool)
    .await
    .with_context(|| format!("table_xinfo({table})"))?;
    let mut cols = Vec::with_capacity(rows.len());
    for r in &rows {
        let name: String = r.try_get("name")?;
        if name.is_empty() {
            continue;
        }
        let not_null: i64 = r.try_get("notnull")?;
        let hidden: i64 = r.try_get("hidden")?;
        let decl_type: String = r.try_get("type")?;
        cols.push(ColumnInfo {
            name,
            decl_type: decl_type
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_uppercase(),
            not_null: not_null != 0,
            default: r
                .try_get::<Option<String>, _>("dflt_value")?
                .map(|d| d.trim().to_string()),
            pk: r.try_get("pk")?,
            generated: hidden == 2 || hidden == 3,
            stored_generated: hidden == 3,
        });
    }
    Ok(cols)
}

/// The columns a `CREATE TABLE` DDL declares, learned by letting SQLite
/// parse it into a throwaway probe table so nothing here hand-rolls a parser.
///
/// The probe runs **in memory**, never against the store being opened: a
/// create+drop nets to nothing in the working tree but still appends chunks
/// nobody collects, so it would make every `open` cost bytes. See the
/// README.
async fn declared_columns(create_sql: &str, table: &str) -> Result<Vec<ColumnInfo>> {
    const PROBE: &str = "__datalib_schema_probe__";
    // A fresh in-memory database per call, not a shared scratch pool: the
    // probe table name is a constant, so concurrent reconciles would drop
    // each other's table.
    let probe = SqlitePoolOptions::new()
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect_with(
            SqliteConnectOptions::from_str("sqlite::memory:")
                .context("sqlite uri for the schema probe")?,
        )
        .await
        .context("open the in-memory schema probe")?;
    // The name's first occurrence is the name itself.
    let probe_sql = Sql::dynamic(
        sql_id!("etl.doltlite_raw.create_schema_probe_table"),
        create_sql.replacen(table, PROBE, 1),
    );
    // Audited: static DDL with only its table name replaced.
    probe_sql
        .query()
        .execute(&probe)
        .await
        .with_context(|| format!("build schema probe for {table}"))?;
    let cols = table_columns(&probe, PROBE).await;
    probe.close().await;
    cols
}

/// What differs between two column lists, or `None` when nothing does.
fn shape_drift(declared: &[ColumnInfo], actual: &[ColumnInfo]) -> Option<String> {
    let mut parts = Vec::new();
    let missing: Vec<&str> = declared
        .iter()
        .filter(|d| !actual.iter().any(|a| a.name == d.name))
        .map(|d| d.name.as_str())
        .collect();
    let unexpected: Vec<&str> = actual
        .iter()
        .filter(|a| !declared.iter().any(|d| d.name == a.name))
        .map(|a| a.name.as_str())
        .collect();
    let changed: Vec<String> = declared
        .iter()
        .filter_map(|d| {
            let a = actual.iter().find(|a| a.name == d.name)?;
            (a != d).then(|| {
                format!(
                    "{} (stored: {}; declared: {})",
                    d.name,
                    a.describe(),
                    d.describe()
                )
            })
        })
        .collect();
    if !missing.is_empty() {
        parts.push(format!("missing: [{}]", missing.join(", ")));
    }
    if !unexpected.is_empty() {
        parts.push(format!("unexpected: [{}]", unexpected.join(", ")));
    }
    if !changed.is_empty() {
        parts.push(format!("changed: [{}]", changed.join("; ")));
    }
    (!parts.is_empty()).then(|| parts.join("; "))
}

pub fn parse_create_table_name(sql: &str) -> Option<String> {
    let s = sql.trim_start();
    if !s.get(..12)?.eq_ignore_ascii_case("CREATE TABLE") {
        return None;
    }
    let mut rest = s[12..].trim_start();
    if rest.len() >= 13 && rest[..13].eq_ignore_ascii_case("IF NOT EXISTS") {
        rest = rest[13..].trim_start();
    }
    let end = rest
        .find(|c: char| c.is_whitespace() || c == '(')
        .unwrap_or(rest.len());
    let name = rest[..end].trim_matches(|c| c == '"' || c == '`' || c == '[' || c == ']');
    (!name.is_empty()).then(|| name.to_string())
}

enum Reconciled {
    Kept,
    /// The table did not exist and was created.
    Created,
    /// The table was dropped and recreated empty.
    Recreated,
}

/// What it takes to bring one table in the file to its DDL, decided
/// before anything is touched.
#[derive(Debug, PartialEq, Eq)]
enum TablePlan {
    /// Present, and every column has the declared shape.
    Kept,
    /// Absent.
    Create,
    /// Present, and reachable by `ALTER TABLE … ADD COLUMN` with these
    /// clauses, verbatim from the DDL.
    Add(Vec<String>),
    /// Present, and reachable by copying every row into the declared
    /// table: the columns differ only in declared types whose copy
    /// changes no value, and in declared columns the file lacks.
    Copy,
    /// Present, and not reachable without losing rows: what differs.
    Break(String),
}

/// The type affinity SQLite gives a declared type (§3.1 of its datatype
/// page): it decides what a value written into the column is stored as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Affinity {
    Integer,
    Text,
    Blob,
    Real,
    Numeric,
}

fn affinity(decl_type: &str) -> Affinity {
    let t = decl_type.to_ascii_uppercase();
    if t.contains("INT") {
        Affinity::Integer
    } else if t.contains("CHAR") || t.contains("CLOB") || t.contains("TEXT") {
        Affinity::Text
    } else if t.contains("BLOB") || t.is_empty() {
        Affinity::Blob
    } else if t.contains("REAL") || t.contains("FLOA") || t.contains("DOUB") {
        Affinity::Real
    } else {
        Affinity::Numeric
    }
}

/// Whether a row copied from `stored` into `declared` keeps every value
/// as it was: the two differ in nothing but the declared type, and the
/// new affinity is the old one or converts nothing (BLOB).
fn copies_unchanged(stored: &ColumnInfo, declared: &ColumnInfo) -> bool {
    let retyped = ColumnInfo {
        decl_type: declared.decl_type.clone(),
        ..stored.clone()
    };
    retyped == *declared
        && !stored.generated
        && (affinity(&stored.decl_type) == affinity(&declared.decl_type)
            || affinity(&declared.decl_type) == Affinity::Blob)
}

/// Whether a column clause can go through `ALTER TABLE … ADD COLUMN`.
/// SQLite refuses a key, a `NOT NULL` with no default and a STORED
/// generated column there; anything else it accepts, a VIRTUAL
/// generated column included.
fn can_be_added(col: &ColumnInfo) -> bool {
    col.pk == 0 && !(col.not_null && col.default.is_none()) && !col.stored_generated
}

async fn plan_table_schema(pool: &SqlitePool, create_sql: &str, table: &str) -> Result<TablePlan> {
    let actual = table_columns(pool, table).await?;
    if actual.is_empty() {
        return Ok(TablePlan::Create);
    }
    let declared = declared_columns(create_sql, table).await?;
    let Some(drift) = shape_drift(&declared, &actual) else {
        return Ok(TablePlan::Kept);
    };
    // Additive means: every difference is a declared column the file
    // lacks, and each one can be added.
    let additive = actual.iter().all(|a| declared.iter().any(|d| d == a))
        && declared
            .iter()
            .filter(|d| !actual.iter().any(|a| a.name == d.name))
            .all(can_be_added);
    if !additive {
        // A copy fills a declared column the file lacks with its
        // default, so that column has to take one.
        let copyable = actual.iter().all(|a| {
            declared
                .iter()
                .any(|d| d.name == a.name && (d == a || copies_unchanged(a, d)))
        }) && declared
            .iter()
            .filter(|d| !actual.iter().any(|a| a.name == d.name))
            .all(|d| d.pk == 0 && (d.generated || !d.not_null || d.default.is_some()));
        if copyable {
            return Ok(TablePlan::Copy);
        }
        return Ok(TablePlan::Break(drift));
    }
    let mut clauses = Vec::new();
    for col in declared
        .iter()
        .filter(|d| !actual.iter().any(|a| a.name == d.name))
    {
        match column_clause(create_sql, &col.name) {
            Some(clause) => clauses.push(clause),
            None => {
                return Ok(TablePlan::Break(format!(
                    "{drift}; and the clause for {} could not be read out of the DDL",
                    col.name
                )))
            }
        }
    }
    Ok(TablePlan::Add(clauses))
}

/// The column definition for `column` as the DDL wrote it — the text
/// between the top-level commas of the `CREATE TABLE` body that starts
/// with that name — so an `ADD COLUMN` carries whatever the declaration
/// carried (a `DEFAULT`, a `COLLATE`, a generation expression).
fn column_clause(create_sql: &str, column: &str) -> Option<String> {
    let open = create_sql.find('(')?;
    let body = &create_sql[open + 1..];
    let mut depth = 0usize;
    let mut start = 0usize;
    let mut clauses = Vec::new();
    let mut in_quote: Option<char> = None;
    for (i, c) in body.char_indices() {
        match (in_quote, c) {
            (Some(q), _) if c == q => in_quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"' | '`') => in_quote = Some(c),
            (None, '(') => depth += 1,
            (None, ')') if depth == 0 => {
                clauses.push(&body[start..i]);
                break;
            }
            (None, ')') => depth -= 1,
            (None, ',') if depth == 0 => {
                clauses.push(&body[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    clauses
        .into_iter()
        .map(str::trim)
        .find(|clause| {
            clause
                .split(|c: char| c.is_whitespace() || c == '(')
                .next()
                .map(|first| first.trim_matches(|c| c == '"' || c == '`' || c == '[' || c == ']'))
                == Some(column)
        })
        .map(|clause| clause.split_whitespace().collect::<Vec<_>>().join(" "))
}

async fn apply_table_plan(
    pool: &SqlitePool,
    create_sql: &str,
    table: &str,
    plan: &TablePlan,
    on_break: OnSchemaBreak,
) -> Result<Reconciled> {
    match plan {
        TablePlan::Kept => return Ok(Reconciled::Kept),
        TablePlan::Create => {
            // Audited: `create_sql` is our own static DDL.
            Sql::dynamic(sql_id!("etl.doltlite_raw.create_planned_table"), create_sql)
                .query()
                .execute(pool)
                .await
                .with_context(|| format!("create {table}"))?;
            return Ok(Reconciled::Created);
        }
        TablePlan::Add(clauses) => {
            let mut added_all = true;
            for clause in clauses {
                // Audited: `clause` is a slice of our own static DDL.
                let sql = Sql::dynamic(
                    sql_id!("etl.doltlite_raw.add_planned_column"),
                    format!("ALTER TABLE {table} ADD COLUMN {clause}"),
                );
                match sql.query().execute(pool).await {
                    Ok(_) => tracing::info!(
                        table,
                        column = %clause,
                        "doltlite_raw: added a column an older store lacked"
                    ),
                    Err(e) if on_break == OnSchemaBreak::Refuse => {
                        // Planned as additive and refused by the engine:
                        // the file has this one ALTER less than the DDL
                        // wants and nothing else, which the next open
                        // discards with the working set.
                        return Err(anyhow::Error::new(e)
                            .context(format!("ALTER TABLE {table} ADD COLUMN {clause}")));
                    }
                    Err(e) => {
                        tracing::warn!(
                            table,
                            column = %clause,
                            error = %format!("{e:#}"),
                            "doltlite_raw: ADD COLUMN failed; rebuilding the table"
                        );
                        added_all = false;
                        break;
                    }
                }
            }
            if added_all {
                return Ok(Reconciled::Kept);
            }
        }
        TablePlan::Copy => {
            let mut conn = pool.acquire().await?;
            copy_into_declared(&mut conn, create_sql, table).await?;
            tracing::info!(
                table,
                "doltlite_raw: copied the rows into the declared table"
            );
            return Ok(Reconciled::Kept);
        }
        TablePlan::Break(what) => {
            tracing::warn!(
                table,
                what = %what,
                "doltlite_raw: the stored shape cannot be reached by ADD COLUMN; \
                 dropping and recreating the table from the DDL"
            );
        }
    }
    // Audited: `table` is parsed from our own static DDL.
    Sql::dynamic(
        sql_id!("etl.doltlite_raw.drop_table_to_recreate"),
        format!("DROP TABLE IF EXISTS {table}"),
    )
    .query()
    .execute(pool)
    .await
    .with_context(|| format!("drop {table} for schema recreate"))?;
    Sql::dynamic(sql_id!("etl.doltlite_raw.recreate_table"), create_sql)
        .query()
        .execute(pool)
        .await
        .with_context(|| format!("recreate {table}"))?;
    Ok(Reconciled::Recreated)
}

/// The tables a resume cursor can live in, store-wide. Per-row cursors
/// (an address book's sync token) go with the table that holds them;
/// these two outlive any one table.
/// `ingested_files` is `datalib_etl_files`' file checkpoint, which tests
/// that its table is named here.
pub const CURSOR_TABLES: &[&str] = &["sync_scope_state", "ingested_files"];

/// A cursor is only valid under the schema that set it. A recreated
/// table is empty, and so is one that just appeared, and a cursor that
/// says "read through here" would let the next run resume past rows the
/// table does not have — a store that stays empty until upstream
/// changes, with nothing saying why. So either clears every cursor in
/// the store, and the next run walks from the start into every table,
/// which the unchanged ones absorb as no-op upserts.
async fn clear_cursors(pool: &SqlitePool, created: &[String], recreated: &[String]) -> Result<()> {
    let mut cleared = Vec::new();
    for table in CURSOR_TABLES {
        if table_columns(pool, table).await?.is_empty() {
            continue;
        }
        // Audited: `table` is one of the `&'static str` names above.
        let n = Sql::dynamic(
            sql_id!("etl.doltlite_raw.delete_cursors_after_recreate"),
            format!("DELETE FROM {table}"),
        )
        .query()
        .execute(pool)
        .await
        .with_context(|| format!("clear {table} after schema recreate"))?
        .rows_affected();
        if n > 0 {
            cleared.push(format!("{table}={n}"));
        }
    }
    // A store with no cursors (every render store) lost nothing.
    if cleared.is_empty() {
        tracing::debug!(
            created = %created.join(","),
            recreated = %recreated.join(","),
            "a table is new or empty, and the store kept no cursor past it"
        );
        return Ok(());
    }
    tracing::warn!(
        created = %created.join(","),
        recreated = %recreated.join(","),
        cursors_cleared = %cleared.join(","),
        "a table is empty that the store's cursors would skip past, \
         so the cursors were cleared; the next run walks from the start"
    );
    Ok(())
}

/// Put the working set back at the last commit, dropping whatever a writer
/// that died left there: `dolt_reset --hard` for the tracked tables, then
/// `dolt_clean` for any it created and never committed. Every commit here
/// is `-Am`, so anything still dirty would go into the schema commit.
///
/// A `sqlite_sequence` that `dolt_clean` leaves behind is emptied instead,
/// since SQLite refuses to drop it
/// (docs/dev/doltlite.md#plain-sqlite-files-and-sqlite-compatibility).
async fn discard_dirty_working_tree(pool: &SqlitePool, db_path: &Path) -> Result<()> {
    // `dolt_status` is a vtab; stock SQLite errors with "no such table".
    let dirty: std::result::Result<i64, sqlx::Error> = sql!(
        "etl.doltlite_raw.count_dirty_tables",
        "SELECT count(*) FROM dolt_status"
    )
    .query_scalar()
    .fetch_one(pool)
    .await;
    let count = match dirty {
        Ok(n) => n,
        Err(e) if e.to_string().contains("no such table") => return Ok(()),
        Err(e) => return Err(anyhow::Error::new(e).context("probe dolt_status")),
    };
    if count == 0 {
        return Ok(());
    }
    tracing::warn!(
        path = %db_path.display(),
        dirty_entries = count,
        "discard_dirty_working_tree: a prior writer left {count} dirty entries; \
         starting from the last commit"
    );
    sql!(
        "etl.doltlite_raw.reset_dirty_working_set",
        "SELECT dolt_reset('--hard')"
    )
    .query()
    .execute(pool)
    .await
    .context("dolt_reset --hard")?;
    sql!(
        "etl.doltlite_raw.clean_untracked_tables",
        "SELECT dolt_clean()"
    )
    .query()
    .execute(pool)
    .await
    .context("dolt_clean")?;
    let status = || async {
        sql!(
            "etl.doltlite_raw.list_still_dirty_tables",
            "SELECT table_name, staged, status FROM dolt_status"
        )
        .query_as::<(String, i64, String)>()
        .fetch_all(pool)
        .await
        .context("re-probe dolt_status")
    };
    let mut left = status().await?;
    let stray_counter = |(table, _, state): &(String, i64, String)| {
        table == "sqlite_sequence" && state == "new table"
    };
    if left.iter().any(stray_counter) {
        sql!(
            "etl.doltlite_raw.delete_stray_sqlite_sequence",
            "DELETE FROM sqlite_sequence"
        )
        .query()
        .execute(pool)
        .await
        .context("empty the sqlite_sequence dolt_clean cannot drop")?;
        left = status().await?;
        left.retain(|entry| !stray_counter(entry));
    }
    if !left.is_empty() {
        let named: Vec<String> = left
            .iter()
            .map(|(table, staged, status)| {
                let staged = if *staged != 0 { " (staged)" } else { "" };
                format!("{table}: {status}{staged}")
            })
            .collect();
        bail!(
            "{} entries still dirty after dolt_reset --hard and dolt_clean: {}",
            left.len(),
            named.join(", ")
        );
    }
    Ok(())
}

// ── sync_runs ───────────────────────────────────────────────────────

pub async fn start_run(
    pool: &SqlitePool,
    config: &Value,
    now: &datalib_time::IsoOffsetTimestamp,
) -> Result<i64> {
    let (now, tz_offset) = now.to_utc_and_offset();
    let cfg = serde_json::to_string(config).context("serialize run config")?;
    // A store has one writer, so a run still `running` as this one starts
    // was killed before it could say how it ended.
    sql!(
        "etl.doltlite_raw.mark_running_runs_interrupted",
        "UPDATE sync_runs SET status = 'interrupted' WHERE status = 'running'"
    )
    .query()
    .execute(pool)
    .await
    .context("close sync_runs left running")?;
    let row = sql!(
        "etl.doltlite_raw.insert_running_sync_run",
        "INSERT INTO sync_runs (started_at_utc, tz_offset, config, status) \
         VALUES (?, ?, ?, 'running') RETURNING run_id"
    )
    .query()
    .bind(&now)
    .bind(&tz_offset)
    .bind(&cfg)
    .fetch_one(pool)
    .await
    .context("insert sync_runs")?;
    let id: i64 = row.try_get("run_id").context("read run_id")?;
    Ok(id)
}

pub async fn finish_run(
    pool: &SqlitePool,
    run_id: i64,
    status: &str,
    summary: &Value,
    now: &datalib_time::IsoOffsetTimestamp,
) -> Result<()> {
    let (now, tz_offset) = now.to_utc_and_offset();
    let s = serde_json::to_string(summary).context("serialize run summary")?;
    sql!(
        "etl.doltlite_raw.update_finished_sync_run",
        "UPDATE sync_runs SET finished_at_utc = ?, tz_offset = ?, status = ?, summary = ? \
         WHERE run_id = ?"
    )
    .query()
    .bind(&now)
    .bind(&tz_offset)
    .bind(status)
    .bind(&s)
    .bind(run_id)
    .execute(pool)
    .await
    .context("update sync_runs")?;
    Ok(())
}

// ── dolt commit ─────────────────────────────────────────────────────

/// Whether this connection's libsqlite3 is doltlite rather than stock, so
/// callers can skip commits silently in builds that don't link it.
pub async fn has_dolt_extensions(pool: &SqlitePool) -> bool {
    match pool.acquire().await {
        Ok(mut conn) => has_dolt_extensions_on(&mut conn).await,
        Err(_) => false,
    }
}

async fn has_dolt_extensions_on(conn: &mut sqlx::SqliteConnection) -> bool {
    let res = sql!(
        "etl.doltlite_raw.check_dolt_commit_function",
        "SELECT count(*) FROM pragma_function_list WHERE name = 'dolt_commit'"
    )
    .query_scalar::<i64>()
    .fetch_one(&mut *conn)
    .await;
    matches!(res, Ok(n) if n > 0)
}

/// The invocation a step is, from the runner's environment
/// (`docs/dev/step_protocol.md`), or `None` outside the runner.
pub const INVOCATION_ID_ENV: &str = datalib_step_protocol::env::DATALIB_DAG_INVOCATION_ID;

/// The data root, from the same environment.
pub const DATA_ROOT_ENV: &str = datalib_step_protocol::env::DATALIB_DAG_DATA_ROOT;

/// A store's path as a log line names it: under the data root when the
/// runner said where that is, since every store's is the same prefix.
pub(crate) fn store_label(pool: &SqlitePool) -> String {
    path_label(pool.connect_options().get_filename())
}

fn path_label(path: &Path) -> String {
    let under_root = std::env::var_os(DATA_ROOT_ENV).and_then(|root| path.strip_prefix(root).ok());
    under_root.unwrap_or(path).display().to_string()
}

/// A commit message with the invocation stamped on its end —
/// `… invocation=<id>` — so the commit can be joined back to the
/// invocation's log. The history reader parses exactly this suffix, and
/// the ` run=<id>` older builds wrote.
pub fn stamp_invocation(msg: &str) -> String {
    stamp_invocation_with(msg, std::env::var(INVOCATION_ID_ENV).ok().as_deref())
}

fn stamp_invocation_with(msg: &str, invocation: Option<&str>) -> String {
    match invocation {
        Some(id) if !id.trim().is_empty() => format!("{msg} invocation={}", id.trim()),
        _ => msg.to_string(),
    }
}

/// Mint again, under `source`, the problems an older build wrote naming
/// none, keeping their stamps: their ids become the ones the render's
/// copies carried, so a mute made on a copy holds on the row. A no-op for
/// an empty `source`. Uncommitted: the run's seal commits it.
pub async fn adopt_sourceless_problems(pool: &SqlitePool, source: &str) -> Result<usize> {
    use crate::bulk::BulkUpsertable as _;
    use datalib_problems::ProblemRow;
    if source.is_empty() {
        return Ok(0);
    }
    let mut tx = pool.begin().await.context("begin adopting problems")?;
    let rows: Vec<ProblemRow> = sql!(
        "etl.doltlite_raw.list_sourceless_problems",
        "SELECT * FROM problems WHERE source_id = ''"
    )
    .query()
    .fetch_all(&mut *tx)
    .await
    .context("read the problems that name no source")?
    .iter()
    .map(ProblemRow::from_row)
    .collect::<Result<_>>()?;
    let insert = Sql::dynamic(
        sql_id!("etl.doltlite_raw.insert_adopted_problem"),
        crate::bulk::insert_sql::<ProblemRow>(),
    );
    for old in &rows {
        let adopted = old.clone().of_download_moved(source, &old.scope_key);
        sql!(
            "etl.doltlite_raw.delete_sourceless_problem",
            "DELETE FROM problems WHERE problem_uuid = ?"
        )
        .query()
        .bind(&old.problem_uuid)
        .execute(&mut *tx)
        .await
        .context("drop a problem that names no source")?;
        // Audited: `insert` is built from `ProblemRow`'s associated
        // consts, never from row data; every value is bound.
        adopted
            .bind_into(insert.query())
            .execute(&mut *tx)
            .await
            .context("record it under the source")?;
    }
    tx.commit().await.context("commit adopting problems")?;
    Ok(rows.len())
}

pub async fn commit_run(pool: &SqlitePool, msg: &str) -> Result<Option<String>> {
    commit_run_dated(pool, msg, None).await
}

/// [`commit_run`], with the commit's date pinned to `date`
/// (`YYYY-MM-DDTHH:MM:SS` plus `Z` or `±HH:MM`) rather than the wall
/// clock: for a source whose input is a series of past states, each
/// committed as of when it was taken.
pub async fn commit_run_dated(
    pool: &SqlitePool,
    msg: &str,
    date: Option<&str>,
) -> Result<Option<String>> {
    let mut conn = pool
        .acquire()
        .await
        .context("take the store's connection to commit")?;
    commit_on(&mut conn, &store_label(pool), msg, date).await
}

/// [`commit_run_dated`] on a connection the caller already holds: for a
/// seal that ends a transaction the caller opened on it, as a draft's
/// save does (`crate::draft`). `store` names the file in the log line.
pub(crate) async fn commit_on(
    conn: &mut sqlx::SqliteConnection,
    store: &str,
    msg: &str,
    date: Option<&str>,
) -> Result<Option<String>> {
    if !has_dolt_extensions_on(conn).await {
        return Ok(None);
    }
    let started = std::time::Instant::now();
    let query = match date {
        None => sql!(
            "etl.doltlite_raw.commit_all",
            "SELECT dolt_commit('-Am', ?)"
        )
        .query_scalar::<Option<String>>()
        .bind(stamp_invocation(msg)),
        Some(date) => sql!(
            "etl.doltlite_raw.commit_all_at_date",
            "SELECT dolt_commit('-Am', ?, '--date', ?)"
        )
        .query_scalar::<Option<String>>()
        .bind(stamp_invocation(msg))
        .bind(date),
    };
    // "nothing to commit" is a legitimate outcome: a pass that fetched
    // nothing new leaves the working set clean.
    let hash = match query.fetch_optional(&mut *conn).await {
        Ok(opt) => opt.flatten(),
        Err(e) if e.to_string().contains("nothing to commit") => None,
        Err(e) => return Err(anyhow::Error::new(e).context("dolt_commit")),
    };
    // The seal is the commit *and* its publication: a commit a reader
    // cannot see is not a seal. Between the two a crash leaves the
    // branch ahead of `main`, which the next `open` finishes.
    if hash.is_some() {
        publish_on(conn).await?;
    }
    let elapsed_ms = started.elapsed().as_millis() as u64;
    // `message` is the sentence's own field name in tracing, so the
    // commit message goes under another.
    match &hash {
        Some(hash) => tracing::debug!(store, hash, commit_message = msg, elapsed_ms, "committed"),
        None => tracing::debug!(store, commit_message = msg, elapsed_ms, "nothing to commit"),
    }
    Ok(hash)
}

/// The store's current HEAD. It moves at every seal that changed
/// anything, a sync's own bookkeeping included; a raw store reports
/// [`content_commit`] as its version instead.
///
/// `Ok(None)` against stock libsqlite3 or an empty log; the step then
/// reports no version, and the runner takes each success as new.
pub async fn head_commit(pool: &SqlitePool) -> Result<Option<String>> {
    if !has_dolt_extensions(pool).await {
        return Ok(None);
    }
    sql!(
        "etl.doltlite_raw.read_head_commit",
        "SELECT commit_hash FROM dolt_log() LIMIT 1"
    )
    .query_scalar::<String>()
    .fetch_optional(pool)
    .await
    .context("read dolt_log head")
}

/// A derived store's *content version*, what its step reports to the
/// runner: the hash of HEAD's tree, every table's rows and schema and none
/// of the history behind them. Two commits that hold the same rows share
/// it, so a run that changed nothing reports the same string, and folding
/// the store's history into one commit moves no version.
///
/// A raw store reports its [`content_commit`] and a time-series store its
/// [`head_commit`] instead: a diff group names a raw commit, and the
/// time-series index reads each store at the commit it recorded.
///
/// `Ok(None)` against stock libsqlite3 or an empty log; the step then
/// reports no version, and the runner takes each success as new.
pub async fn content_version(pool: &SqlitePool) -> Result<Option<String>> {
    match head_commit(pool).await? {
        Some(head) => tree_of(pool, &head).await.map(Some),
        None => Ok(None),
    }
}

/// The hash of `commit`'s tree: the version a seal of `commit` reports in
/// a store that reports [`content_version`].
pub async fn tree_of(pool: &SqlitePool, commit: &str) -> Result<String> {
    sql!(
        "etl.doltlite_raw.read_commit_tree_hash",
        "SELECT dolt_hashof_db(?)"
    )
    .query_scalar::<String>()
    .bind(commit)
    .fetch_one(pool)
    .await
    .with_context(|| format!("dolt_hashof_db({commit})"))
}

/// The commit a consumer's cursor names, for a diff from it: `commit` if
/// the store still has it, else the newest commit on HEAD's history whose
/// tree is `tree`. A diff compares trees, so the stand-in gives the same
/// rows. That is how a cursor outlives a fold, which replaces commits
/// with one holding the same tree. `None` when neither is there.
pub async fn resolve_commit(
    pool: &SqlitePool,
    commit: &str,
    tree: Option<&str>,
) -> Result<Option<String>> {
    if !has_dolt_extensions(pool).await {
        return Ok(Some(commit.to_string()));
    }
    match sql!(
        "etl.doltlite_raw.check_commit_held",
        "SELECT dolt_hashof(?)"
    )
    .query_scalar::<String>()
    .bind(commit)
    .fetch_one(pool)
    .await
    {
        Ok(_) => return Ok(Some(commit.to_string())),
        // `dolt_hashof` says "invalid ref spec" for a commit the store
        // does not hold.
        Err(e) if e.to_string().contains("invalid ref spec") => {}
        Err(e) => return Err(anyhow::Error::new(e).context(format!("dolt_hashof({commit})"))),
    }
    let Some(tree) = tree else {
        return Ok(None);
    };
    sql!(
        "etl.doltlite_raw.find_commit_by_tree",
        "SELECT commit_hash FROM dolt_log() WHERE dolt_hashof_db(commit_hash) = ? LIMIT 1"
    )
    .query_scalar::<String>()
    .bind(tree)
    .fetch_optional(pool)
    .await
    .context("find a commit by its tree")
}

/// Every table whose rows or shape differ between two commits, or that
/// one has and the other does not, sorted. A run that read an unchanged
/// input changes `sync_runs` alone; anything else is a stamp the store
/// mints moving on every sync. `sqlite_sequence`, the counter behind
/// `sync_runs`' `AUTOINCREMENT`, moves with it and is left out.
pub async fn tables_changed(pool: &SqlitePool, from: &str, to: &str) -> Result<Vec<String>> {
    let mut tables: Vec<String> = sql!(
        "etl.doltlite_raw.list_tables_changed", // A table added or dropped has `''` on the side it is missing from.
        "SELECT name FROM (SELECT coalesce(nullif(to_table_name, ''), from_table_name) AS name \
         FROM dolt_diff_summary WHERE from_ref = ? AND to_ref = ? \
         AND (data_change = 1 OR schema_change = 1)) WHERE name != 'sqlite_sequence'"
    )
    .query_scalar()
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await
    .context("dolt_diff_summary")?;
    tables.sort();
    tables.dedup();
    Ok(tables)
}

/// The content tables whose rows differ between two commits: every
/// table that `datalib_history::holds_records` — all but the
/// `*_bookkeeping` sidecars, [`SHARED_TABLES`] and `ingested_files`,
/// the rule the History card counts by. The question a provider's test
/// asks after ingesting the same input twice under two different nows
/// — the answer must be empty, or a stamp the store mints is sitting in
/// a content row, and every consumer that diffs the store will find
/// that row changed on every run.
pub async fn content_tables_changed(
    pool: &SqlitePool,
    from: &str,
    to: &str,
) -> Result<Vec<String>> {
    let rows: Vec<String> = sql!(
        "etl.doltlite_raw.list_tables_with_data_changes",
        "SELECT coalesce(to_table_name, from_table_name) FROM dolt_diff_summary \
         WHERE from_ref = ? AND to_ref = ? AND data_change = 1"
    )
    .query_scalar()
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await
    .context("dolt_diff_summary")?;
    let mut changed: Vec<String> = rows
        .into_iter()
        .filter(|t| datalib_history::holds_records(t))
        .collect();
    changed.sort();
    changed.dedup();
    Ok(changed)
}

/// A raw store's version: the commit [`CONTENT_BRANCH`] names, the last
/// seal at which content moved. Still a commit, so a consumer can pin a
/// read to it; its content tables are `main`'s. A store with no content
/// branch yet (one no build since has opened, file_inventory's scans) reports
/// its [`head_commit`].
pub async fn content_commit(pool: &SqlitePool) -> Result<Option<String>> {
    if !has_dolt_extensions(pool).await {
        return Ok(None);
    }
    let content = {
        let mut conn = pool
            .acquire()
            .await
            .context("take the store's connection to read its version")?;
        branch_head(&mut conn, CONTENT_BRANCH).await
    };
    match content {
        Some(commit) => Ok(Some(commit)),
        None => head_commit(pool).await,
    }
}

/// [`content_commit`] against a store on disk, read the way
/// [`head_commit_at_path`] reads.
pub async fn content_commit_at_path(db_path: &Path) -> Result<Option<String>> {
    read_at_path(db_path, |pool| Box::pin(content_commit(pool))).await
}

/// [`head_commit`] against a store on disk; `Ok(None)` if nobody has
/// downloaded it yet.
///
/// Deliberately not via [`open`], which is the write path: it would create
/// bookkeeping tables inside a derived store and advance HEAD — a version read
/// that changes the version it reads.
pub async fn head_commit_at_path(db_path: &Path) -> Result<Option<String>> {
    read_at_path(db_path, |pool| Box::pin(head_commit(pool))).await
}

/// [`content_version`] against a store on disk, read the way
/// [`head_commit_at_path`] reads.
pub async fn content_version_at_path(db_path: &Path) -> Result<Option<String>> {
    read_at_path(db_path, |pool| Box::pin(content_version(pool))).await
}

async fn read_at_path(
    db_path: &Path,
    read: impl for<'p> FnOnce(
        &'p SqlitePool,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Option<String>>> + Send + 'p>,
    >,
) -> Result<Option<String>> {
    if !db_path.exists() {
        return Ok(None);
    }
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect_with(datalib_sqlite_open::file(db_path).read_only(true))
        .await
        .with_context(|| format!("open read-only {}", db_path.display()))?;
    let read = read(&pool).await;
    pool.close().await;
    read
}

// ── Reset ───────────────────────────────────────────────────────────

/// Empty every table and commit, so the store reads as a source with
/// nothing in it while its history keeps every row. The tables stay, so
/// a reader diffing from an earlier commit sees every row deleted — how
/// a reset takes a source's documents out of what renders it. A table
/// whose shape this build refuses is rebuilt by the owner's next open,
/// since it is empty. `_datalib_meta` is kept: it still says who wrote
/// the file. A store that does not exist has nothing to reset.
pub async fn reset_store(db_path: &Path) -> Result<()> {
    if !db_path.exists() {
        return Ok(());
    }
    let pool = open_inner(
        db_path,
        &[],
        &[],
        Shared::InOwnDdl,
        StoreKind::Raw,
        OnSchemaBreak::Refuse,
        &[],
    )
    .await?;
    let result = async {
        // Listed before the transaction: the pool has one connection,
        // and a query on it inside the transaction would wait forever.
        let tables = user_tables(&pool).await?;
        let mut tx = pool.begin().await.context("begin reset tx")?;
        for table in tables.iter().filter(|t| *t != datalib_store_meta::TABLE) {
            // Audited: the name is quoted; a mirrored store's come from
            // the source file.
            Sql::dynamic(
                sql_id!("etl.doltlite_raw.delete_all_rows_for_reset"),
                format!("DELETE FROM {}", quote_ident(table)),
            )
            .query()
            .execute(&mut *tx)
            .await
            .with_context(|| format!("reset: empty {table}"))?;
        }
        tx.commit().await.context("commit reset tx")?;
        commit_run(&pool, "reset").await.map(|_| ())
    }
    .await;
    pool.close().await;
    result.with_context(|| format!("reset {}", db_path.display()))
}

/// What [`fold_history`] did to one store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Folded {
    /// The commits its history held before, its first included.
    pub commits_before: usize,
}

/// Fold a derived store's history into one commit on its first, holding
/// HEAD's tree, and collect the pages only the old commits reached. Every
/// commit hash the store had is gone afterwards; its tree, and so its
/// [`content_version`], is the same. `None` when there is no store or its
/// history is one commit already.
///
/// Only for a store whose consumers record a cursor's tree as well as its
/// commit, and find the commit again by it ([`resolve_commit`],
/// [`open_reader_at_cursor`]). A branch or tag other than `main` and the
/// writer's keeps what it reaches; a derived store has none.
pub async fn fold_history(db_path: &Path) -> Result<Option<Folded>> {
    if !db_path.exists() {
        return Ok(None);
    }
    let pool = open_bare(db_path).await?;
    let result = fold_on(&pool).await;
    pool.close().await;
    result.with_context(|| format!("fold {}", db_path.display()))
}

/// Delete the chunks no commit, branch or tag reaches (`dolt_gc`). Every
/// commit stays readable, so it loses nothing; what it gives back is what
/// a writer's transactions left behind. `false` when there is no store.
pub async fn collect_garbage(db_path: &Path) -> Result<bool> {
    if !db_path.exists() {
        return Ok(false);
    }
    let pool = open_bare(db_path).await?;
    let result = sql!("etl.doltlite_raw.gc_store", "SELECT dolt_gc()")
        .query()
        .execute(&pool)
        .await;
    pool.close().await;
    result.with_context(|| format!("dolt_gc {}", db_path.display()))?;
    Ok(true)
}

/// Put a copy of a raw store back at `commit`: its writer branch, its
/// working set and `main` all name that commit, so the next writer's open
/// climbs the ladders from the shape that commit holds. Only for a copy no
/// one else reads: every reader of `main` would be moved back with it.
pub async fn rewind_copy_to(db_path: &Path, commit: &str) -> Result<()> {
    let pool = open_bare(db_path).await?;
    let result = async {
        sql!(
            "etl.doltlite_raw.rewind_copy_to_commit",
            "SELECT dolt_reset('--hard', ?)"
        )
        .query()
        .bind(commit)
        .execute(&pool)
        .await
        .context("dolt_reset --hard")?;
        publish_to_main(&pool).await
    }
    .await;
    pool.close().await;
    result.with_context(|| format!("rewind {} to {commit}", db_path.display()))
}

/// The writer's open with no schema work: the lock, the working set
/// discarded and a stranded seal published, and nothing else. For a
/// caller that is not the store's owner and so knows neither its DDL nor
/// its ladder; [`open`] without them would refuse a store whose rungs
/// have run, and record the wrong shape on one whose rungs have not.
pub async fn open_bare(db_path: &Path) -> Result<SqlitePool> {
    open_inner(
        db_path,
        &[],
        &[],
        Shared::InOwnDdl,
        StoreKind::Raw,
        OnSchemaBreak::Refuse,
        &[],
    )
    .await
}

async fn fold_on(pool: &SqlitePool) -> Result<Option<Folded>> {
    let log: Vec<String> = sql!(
        "etl.doltlite_raw.list_commits_to_fold",
        "SELECT commit_hash FROM dolt_log()"
    )
    .query_scalar()
    .fetch_all(pool)
    .await
    .context("read dolt_log")?;
    // The store's first commit and one on top of it: folded already.
    if log.len() <= 2 {
        return Ok(None);
    }
    let (head, first) = (&log[0], &log[log.len() - 1]);
    let tree = tree_of(pool, head).await?;
    sql!(
        "etl.doltlite_raw.soft_reset_to_first_commit",
        "SELECT dolt_reset('--soft', ?)"
    )
    .query()
    .bind(first)
    .execute(pool)
    .await
    .context("reset to the first commit")?;
    // The working set, not the stage: the commit below takes everything,
    // and the open may have left a table in it.
    let working: String = sql!(
        "etl.doltlite_raw.read_folded_working_tree",
        "SELECT dolt_hashof_db()"
    )
    .query_scalar()
    .fetch_one(pool)
    .await
    .context("dolt_hashof_db()")?;
    if working != tree {
        sql!(
            "etl.doltlite_raw.restore_head_after_failed_fold",
            "SELECT dolt_reset('--soft', ?)"
        )
        .query()
        .bind(head)
        .execute(pool)
        .await
        .context("put the history back")?;
        anyhow::bail!(
            "folding would change the store's tree from {tree} to {working}; left as it was"
        );
    }
    commit_run(
        pool,
        &format!("compact: {} commits folded into one", log.len() - 1),
    )
    .await?
    .context("the fold committed nothing")?;
    // The content branch names a commit the fold just dropped, and would
    // keep all of it from gc. The fold holds the same tree.
    {
        let mut conn = pool
            .acquire()
            .await
            .context("take the store's connection")?;
        if branch_head(&mut conn, CONTENT_BRANCH).await.is_some() {
            sql!(
                "etl.doltlite_raw.move_content_branch_onto_fold",
                "SELECT dolt_branch('-f', ?, 'HEAD')"
            )
            .query()
            .bind(CONTENT_BRANCH)
            .execute(&mut *conn)
            .await
            .context("move the content branch onto the fold")?;
        }
    }
    sql!("etl.doltlite_raw.gc_after_fold", "SELECT dolt_gc()")
        .query()
        .execute(pool)
        .await
        .context("dolt_gc")?;
    Ok(Some(Folded {
        commits_before: log.len(),
    }))
}

// ── Generic object-table ops ────────────────────────────────────────

/// Pre-seed an `id`-only row (NULL payload) and its sidecar, for an entity
/// we know exists upstream but haven't fetched. Existing rows are untouched.
/// Takes a transaction so both inserts land atomically.
///
/// `table` is interpolated; callers pass a trusted identifier.
pub async fn ensure_object_row(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    table: &str,
    id: &str,
) -> Result<()> {
    let data_sql = Sql::dynamic(
        sql_id!("etl.doltlite_raw.insert_object_stub"),
        format!("INSERT INTO {table} (id) VALUES (?) ON CONFLICT(id) DO NOTHING"),
    );
    // Audited: `table` interpolated per the contract above; `id` is bound.
    data_sql
        .query()
        .bind(id)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("ensure_object_row data {table}={id}"))?;

    let bk_sql = Sql::dynamic(sql_id!("etl.doltlite_raw.insert_object_stub_bookkeeping"), format!(
        "INSERT INTO {table}_bookkeeping (id, attempt_count) VALUES (?, 0) ON CONFLICT(id) DO NOTHING"
    ));
    bk_sql
        .query()
        .bind(id)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("ensure_object_row bookkeeping {table}={id}"))?;
    Ok(())
}

/// What an upsert of `bk_table` sets `attempt_count` to: one more for a
/// sync that has not tried the record yet. Every write a sync makes is
/// stamped with that sync's one now, so the writes of one fetch (the
/// content's, then the version it holds, then what of it was lost) are
/// one attempt.
pub(crate) fn attempt_count_after(bk_table: &str) -> String {
    format!(
        "{bk_table}.attempt_count + CASE WHEN {bk_table}.last_attempt_at_utc \
         IS excluded.last_attempt_at_utc THEN 0 ELSE 1 END"
    )
}

/// `result = None` is success (sets `fetched_at_utc`, clears `last_error`);
/// `Some(err)` is failure (leaves `fetched_at_utc`, sets `last_error`). Both
/// set `last_attempt_at_utc`, and count the attempt once per sync
/// ([`attempt_count_after`]).
///
/// Upserts, so it is safe even when [`ensure_object_row`] hasn't pre-seeded.
pub async fn record_object_attempt(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    table: &str,
    id: &str,
    result: Option<&str>,
    now: &datalib_time::IsoOffsetTimestamp,
) -> Result<()> {
    record_object_bookkeeping(tx, table, id, result, OnRepeat::Count, now).await?;
    record_fetch_problem(tx, table, id, result.map(NotFetched::Failed), now).await
}

/// A failed or declined fetch, for a source that reads its whole input
/// every run and so tries everything it lacks every run: the same
/// failure recorded again leaves the sidecar and its `problems` row as
/// they were, so a standing failure commits nothing.
pub async fn record_not_fetched_first_seen(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    table: &str,
    id: &str,
    not_fetched: NotFetched<'_>,
    now: &datalib_time::IsoOffsetTimestamp,
) -> Result<()> {
    record_object_bookkeeping(
        tx,
        table,
        id,
        Some(not_fetched.detail()),
        OnRepeat::Leave,
        now,
    )
    .await?;
    record_fetch_problem(tx, table, id, Some(not_fetched), now).await
}

/// What a sidecar does when the same failure is recorded again.
#[derive(Clone, Copy)]
enum OnRepeat {
    /// Counts the attempt and stamps it.
    Count,
    /// Stays as it was.
    Leave,
}

/// The sidecar half of an attempt, without the `problems` row: the data
/// stub, the attempt count, the stamps and `last_error`. Split out
/// because a deliberate skip wants exactly this bookkeeping and a
/// different problem (see [`record_object_skipped`]).
async fn record_object_bookkeeping(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    table: &str,
    id: &str,
    result: Option<&str>,
    on_repeat: OnRepeat,
    now: &datalib_time::IsoOffsetTimestamp,
) -> Result<()> {
    // Keep the always-paired invariant: a failure recorded before any
    // successful fetch has no data row yet.
    let stub_sql = Sql::dynamic(
        sql_id!("etl.doltlite_raw.insert_attempted_object_stub"),
        format!("INSERT OR IGNORE INTO {table} (id) VALUES (?)"),
    );
    // Audited: `table` interpolated as an identifier; `id` is bound.
    stub_sql
        .query()
        .bind(id)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("record_object_attempt data stub {table}={id}"))?;
    let (now, tz_offset) = now.to_utc_and_offset();
    let attempts = attempt_count_after(&format!("{table}_bookkeeping"));
    let sql = Sql::dynamic(sql_id!("etl.doltlite_raw.upsert_object_attempt_bookkeeping"), match result {
        None => format!(
            "INSERT INTO {table}_bookkeeping \
                (id, fetched_at_utc, attempt_count, last_attempt_at_utc, last_error, tz_offset)
             VALUES (?, ?, 1, ?, NULL, ?)
             ON CONFLICT(id) DO UPDATE SET
                fetched_at_utc = excluded.fetched_at_utc,
                attempt_count = {attempts},
                last_attempt_at_utc = excluded.last_attempt_at_utc,
                last_error = NULL,
                tz_offset = excluded.tz_offset"
        ),
        Some(_) => format!(
            "INSERT INTO {table}_bookkeeping (id, attempt_count, last_attempt_at_utc, last_error, tz_offset)
             VALUES (?, 1, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET
                attempt_count = {attempts},
                last_attempt_at_utc = excluded.last_attempt_at_utc,
                last_error = excluded.last_error,
                tz_offset = excluded.tz_offset{}",
            match on_repeat {
                OnRepeat::Count => String::new(),
                OnRepeat::Leave => format!(
                    " WHERE {table}_bookkeeping.last_error IS NOT excluded.last_error"
                ),
            }
        ),
    });
    // Audited: both arms interpolate only `table`; the rest is bound.
    let q = sql.query().bind(id).bind(&now);
    let q = match result {
        None => q.bind(&now),
        Some(err) => q.bind(err),
    };
    let q = q.bind(&tz_offset);
    q.execute(&mut **tx)
        .await
        .with_context(|| format!("record_object_attempt {table}={id}"))?;
    Ok(())
}

/// A record the download declined to fetch, because a limit in the
/// config said not to.
///
/// The bookkeeping is a failed attempt's, deliberately: `last_error`
/// carries what the rule measured, and keeps the record among the
/// unfetched ones ([`failed_ids`]). That alone fetches nothing: only a
/// provider that tries those records again — Slack's attachment retry —
/// picks the file up once the limit allows it. Only the `problems` row
/// differs: a warning with the rule's own reason, because nothing
/// failed, but the mirror is still missing a file a person may want to
/// know about.
pub async fn record_object_skipped(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    table: &str,
    id: &str,
    reason: datalib_problems::Reason,
    detail: &str,
    now: &datalib_time::IsoOffsetTimestamp,
) -> Result<()> {
    record_object_bookkeeping(tx, table, id, Some(detail), OnRepeat::Count, now).await?;
    let skipped = NotFetched::Skipped { reason, detail };
    record_fetch_problem(tx, table, id, Some(skipped), now).await
}

/// A record that was fetched and held at its version with something
/// lost: a body cut short by a rule, an image left out, or all of it, as
/// a file that will not decode.
/// The bookkeeping carries what was lost in `last_error`, and each loss
/// is a warning of its own. The caller has already stamped the fetch.
pub async fn record_object_unusable(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    table: &str,
    id: &str,
    lost: &[datalib_problems::Problem],
    now: &datalib_time::IsoOffsetTimestamp,
) -> Result<()> {
    use crate::download_problems::{take_fetch_problems, write_fetch_problems, ProblemKey};
    anyhow::ensure!(
        !lost.is_empty(),
        "{table}:{id} is unusable and names no loss"
    );
    let said: Vec<&str> = lost.iter().map(|p| p.sample.as_str()).collect();
    record_object_bookkeeping(tx, table, id, Some(&said.join("; ")), OnRepeat::Count, now).await?;
    let key = ProblemKey::record(table, id);
    let earlier = take_fetch_problems(tx, &key).await?;
    let warning = datalib_problems::Severity::Warning;
    write_fetch_problems(tx, &key, warning, lost.iter().cloned(), &earlier, now).await
}

/// Why a record has no payload after this run touched it. A failure is
/// something that went wrong and may not next time; a skip is a rule we
/// applied on purpose. They must not read the same on the Manage
/// screen, and they do not carry the same severity.
#[derive(Debug, Clone, Copy)]
pub enum NotFetched<'a> {
    Failed(&'a str),
    /// Declined on purpose — `reason` says which rule, `detail` says
    /// what it measured.
    Skipped {
        reason: datalib_problems::Reason,
        detail: &'a str,
    },
}

impl NotFetched<'_> {
    fn detail(&self) -> &str {
        match self {
            NotFetched::Failed(err) => err,
            NotFetched::Skipped { detail, .. } => detail,
        }
    }
}

/// The `problems` row behind a failed attempt, or its absence behind a
/// successful one. It is an error only when a fetch failed and nothing is held, since what a
/// reader sees is then missing rather than stale or declined.
async fn record_fetch_problem(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    table: &str,
    id: &str,
    result: Option<NotFetched<'_>>,
    now: &datalib_time::IsoOffsetTimestamp,
) -> Result<()> {
    use crate::download_problems::{take_fetch_problems, write_fetch_problems, ProblemKey};
    use datalib_problems::{Problem, Reason, Severity};
    let key = ProblemKey::record(table, id);
    let earlier = take_fetch_problems(tx, &key).await?;
    let Some(not_fetched) = result else {
        return Ok(());
    };
    // An earlier successful fetch — the sidecar's `fetched_at_utc`,
    // which every table has, payload-bearing or CAS edge — means the
    // reader still has something, just not the latest. The row above
    // has already bumped the attempt, and a failure leaves that stamp
    // alone.
    let fetched_sql = Sql::dynamic(
        sql_id!("etl.doltlite_raw.check_object_fetched_before"),
        format!("SELECT fetched_at_utc IS NOT NULL FROM {table}_bookkeeping WHERE id = ?"),
    );
    // Audited: `table` interpolated as an identifier; `id` is bound.
    let fetched_before: bool = fetched_sql
        .query_scalar()
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .with_context(|| format!("probe {key} for an earlier fetch"))?
        .unwrap_or(false);
    let (severity, reason) = match not_fetched {
        NotFetched::Skipped { reason, .. } => (Severity::Warning, reason),
        NotFetched::Failed(_) if fetched_before => (Severity::Warning, Reason::FetchFailed),
        NotFetched::Failed(_) => (Severity::Error, Reason::FetchFailed),
    };
    let problem = Problem::explained(reason, None, not_fetched.detail());
    write_fetch_problems(tx, &key, severity, [problem], &earlier, now).await
}

/// The single chokepoint a provider calls once its own
/// `INSERT … ON CONFLICT(id) DO UPDATE` has run inside `tx`: stamp
/// bookkeeping, commit, then mirror the rows to the wire tape.
///
/// The tape append fires only after the commit succeeds, so a rolled-back tx
/// leaves no orphan line. A tape failure logs at `error!` but does not fail
/// the caller — the doltlite row is the source of truth, and failing here
/// would lie about whether the data landed.
pub async fn write_events_to_raw_storage_layer(
    mut tx: sqlx::Transaction<'_, sqlx::Sqlite>,
    tape: Option<&crate::event_tape::EventTape>,
    events: &[(&str, &str, &serde_json::Value)],
    now: &datalib_time::IsoOffsetTimestamp,
) -> Result<()> {
    for (table, id, _) in events {
        record_object_attempt(&mut tx, table, id, None, now).await?;
    }
    tx.commit()
        .await
        .context("commit write_events_to_raw_storage_layer tx")?;
    if let Some(t) = tape {
        for (table, id, payload) in events {
            if let Err(e) = t.append(table, id, payload) {
                tracing::error!(
                    event = "event_tape_append_failed",
                    table = *table,
                    id = *id,
                    error = %format!("{e:#}"),
                    "event tape append failed after doltlite commit; row IS persisted, tape is missing a line — investigate"
                );
            }
        }
    }
    Ok(())
}

// Defined in `crate::bulk` (a primitive of the bulk write path), re-exported
// here because providers reach for it next to the chokepoint.
pub use crate::bulk::EventBatch;

/// Bulk sibling of [`write_events_to_raw_storage_layer`], for a provider that
/// has already issued its chunked entity upserts inside `tx`: stamps one
/// bookkeeping batch per [`EventBatch`], commits, then appends to the tape.
///
/// Non-event tables (sidecars, file-imported data with no wire) want
/// [`crate::bulk::bulk_upsert_bookkeeping`] directly, with no tape.
pub async fn bulk_upsert_events(
    mut tx: sqlx::Transaction<'_, sqlx::Sqlite>,
    tape: Option<&crate::event_tape::EventTape>,
    batches: &[EventBatch<'_>],
    now: &datalib_time::IsoOffsetTimestamp,
) -> Result<()> {
    for b in batches {
        crate::bulk::bulk_upsert_bookkeeping(
            &mut tx,
            b.table,
            b.rows.iter().map(|(id, _)| *id),
            now,
        )
        .await?;
    }
    tx.commit().await.context("commit bulk_upsert_events tx")?;
    if let Some(t) = tape {
        for b in batches {
            if b.rows.is_empty() {
                continue;
            }
            if let Err(e) = t.append_batch(b) {
                tracing::error!(
                    event = "event_tape_append_failed",
                    table = b.table,
                    count = b.rows.len(),
                    error = %format!("{e:#}"),
                    "event tape append_batch failed after doltlite commit; rows ARE persisted, tape is missing lines — investigate"
                );
            }
        }
    }
    Ok(())
}

/// [`bulk_upsert_events`] for the common case where the caller has a
/// [`crate::bulk::BulkUpsertable`] row vec rather than rows already written
/// into a transaction. `payloads` carries one `(id, &Value)` per row so the
/// tape line can mirror the upstream JSON.
pub async fn bulk_upsert_with_tape<T: crate::bulk::BulkUpsertable>(
    pool: &sqlx::SqlitePool,
    tape: Option<&crate::event_tape::EventTape>,
    rows: &[T],
    payloads: &[(&str, &serde_json::Value)],
    now: &datalib_time::IsoOffsetTimestamp,
) -> Result<()> {
    bulk_upsert_with_tape_split(pool, tape, rows, payloads, &[], now).await
}

/// [`bulk_upsert_with_tape`] where the caller has already run
/// [`split_volatile`]: `rows` carry the content half, `volatile` the split-out
/// fields (written to the sidecar in the same tx), and `tape_payloads` the
/// full reconstructed wire object. Ids absent from `volatile` leave
/// `volatile_payload` NULL.
pub async fn bulk_upsert_with_tape_split<T: crate::bulk::BulkUpsertable>(
    pool: &sqlx::SqlitePool,
    tape: Option<&crate::event_tape::EventTape>,
    rows: &[T],
    tape_payloads: &[(&str, &serde_json::Value)],
    volatile: &[(&str, &serde_json::Value)],
    now: &datalib_time::IsoOffsetTimestamp,
) -> Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let mut tx = pool
        .begin()
        .await
        .with_context(|| format!("begin bulk_upsert_with_tape {} tx", T::TABLE))?;
    crate::bulk::bulk_upsert_in_tx(&mut tx, rows, now).await?;
    set_volatile_payloads_in_tx(&mut tx, T::TABLE, volatile).await?;
    tx.commit()
        .await
        .with_context(|| format!("commit bulk_upsert_with_tape {} tx", T::TABLE))?;
    if let Some(t) = tape {
        let batch = EventBatch {
            table: T::TABLE,
            rows: tape_payloads,
        };
        if let Err(e) = t.append_batch(&batch) {
            tracing::error!(
                event = "event_tape_append_failed",
                table = T::TABLE,
                count = tape_payloads.len(),
                error = %format!("{e:#}"),
                "event tape append_batch failed after doltlite commit; rows ARE persisted, tape is missing lines — investigate"
            );
        }
    }
    Ok(())
}

pub async fn set_volatile_payloads_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    table: &str,
    volatile: &[(&str, &serde_json::Value)],
) -> Result<()> {
    if volatile.is_empty() {
        return Ok(());
    }
    let bk = format!("{table}_bookkeeping");
    // `Arc<str>` because sqlx 0.9 takes the query string by value: a
    // per-row `&str` would copy the statement once per row.
    let sql: std::sync::Arc<str> =
        format!("UPDATE {bk} SET volatile_payload = jsonb(?) WHERE id = ?").into();
    for (id, value) in volatile {
        let text = serde_json::to_string(value)
            .with_context(|| format!("serialize volatile_payload {bk}={id}"))?;
        // Audited: only `bk` is interpolated; JSON text and id are bound.
        Sql::dynamic(
            sql_id!("etl.doltlite_raw.update_volatile_payload"),
            std::sync::Arc::clone(&sql),
        )
        .query()
        .bind(text)
        .bind(*id)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("set volatile_payload {bk}={id}"))?;
    }
    Ok(())
}

/// [`set_volatile_payloads_in_tx`], but each value is [`merge_volatile`]d
/// onto the one stored rather than replacing it.
pub async fn merge_volatile_payloads_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    table: &str,
    volatile: &[(&str, &serde_json::Value)],
) -> Result<()> {
    if volatile.is_empty() {
        return Ok(());
    }
    let bk = format!("{table}_bookkeeping");
    let select: std::sync::Arc<str> =
        format!("SELECT json(volatile_payload) FROM {bk} WHERE id = ?").into();
    let mut merged = Vec::with_capacity(volatile.len());
    for (id, fresh) in volatile {
        // Audited: only `bk` is interpolated; the id is bound.
        let stored: Option<String> = Sql::dynamic(
            sql_id!("etl.doltlite_raw.read_volatile_payload"),
            std::sync::Arc::clone(&select),
        )
        .query_scalar()
        .bind(*id)
        .fetch_optional(&mut **tx)
        .await
        .with_context(|| format!("read volatile_payload {bk}={id}"))?
        .flatten();
        let stored: Option<Value> = stored
            .map(|s| serde_json::from_str(&s))
            .transpose()
            .with_context(|| format!("parse volatile_payload {bk}={id}"))?;
        merged.push((*id, merge_volatile(stored.as_ref(), fresh)));
    }
    let merged: Vec<(&str, &Value)> = merged.iter().map(|(id, v)| (*id, v)).collect();
    set_volatile_payloads_in_tx(tx, table, &merged).await
}

// ── dolt_diff incremental-render scan ───────────────────────────────

/// Result of a [`scan_render_units`] scan.
///
/// Two sets, because "what to render" and "what the diff named" part ways
/// when a fan-out table changed: then every render unit renders, but the ones
/// the diff named are still the only ones that can have vanished, and a
/// provider that did not probe them would leave every document deleted
/// in that range in the store for good.
#[derive(Debug, Clone, Default)]
pub struct DiffScan {
    /// The render units to load and render. `None` → every render unit: no cursor,
    /// a cursor this store cannot resolve, the `fanout_query` found a
    /// change, or no doltlite extension.
    pub render: Option<std::collections::HashSet<String>>,
    /// The render units the diff named as added, modified or removed since
    /// the cursor — the ones to probe for removal. `None` only when there
    /// is no range to diff over.
    pub changed_render_units: Option<std::collections::HashSet<String>>,
    /// HEAD at scan time, to stamp into the render cursor on success. `None`
    /// leaves the cursor unwritten so the next run cold-starts again.
    pub new_head: Option<String>,
    /// Time in the union query; `None` if we cold-started before running it.
    pub scan_elapsed: Option<std::time::Duration>,
}

/// Spec for [`scan_render_units`].
pub struct DiffScanSpec<'a> {
    /// SQL that returns a row when the range changed something every
    /// render unit depends on, so every render unit renders; refs bound as in
    /// `render_unit_query`. Name the columns that matter rather than a whole
    /// table: a row that changed only in a key nothing reads would
    /// otherwise re-render the whole source.
    pub fanout_query: Option<&'a str>,
    /// SQL projecting render unit keys for changed rows, with `last_render_hash`
    /// bound at parameter index 1, the commit being scanned to at index 2,
    /// and the render unit key in column 0.
    ///
    /// By convention a `UNION` across `dolt_diff_<table>` vtabs with
    /// `WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'`.
    /// See any provider's `parse.rs`.
    ///
    /// **`?2`, never the literal `'HEAD'`.** `HEAD` is symbolic and resolves
    /// when the query runs, while `new_head` below was sampled a statement
    /// earlier — so against a store somebody is still committing to, the two
    /// name different commits and the caller ends up hunting for rows its pin
    /// does not have. Binding the hash makes the scan and the reads that
    /// follow it agree by construction.
    pub render_unit_query: &'a str,
}

/// Look up HEAD, short-circuit if [`DiffScanSpec::fanout_query`] finds a
/// change, then project the per-render-unit changed set.
///
/// Any failure short of "no last hash" falls back to cold start:
/// render-everything is always safe, partial-render against a stale diff is
/// not.
pub async fn scan_render_units(
    pool: &sqlx::SqlitePool,
    last_render_hash: Option<&str>,
    pin: &crate::pin::Pin,
    spec: &DiffScanSpec<'_>,
) -> Result<DiffScan> {
    // The caller opened its reader at a commit and hands us that commit,
    // rather than us sampling HEAD here, so the diff and the content reads
    // that follow it name one commit by construction.
    let to_ref = pin.commit().to_string();
    let new_head = Some(to_ref.clone());

    let Some(from_ref) = last_render_hash else {
        return Ok(DiffScan {
            render: None,
            changed_render_units: None,
            new_head,
            scan_elapsed: None,
        });
    };

    let started = std::time::Instant::now();
    // Audited: `render_unit_query` is a fixed projection from provider source;
    // both refs are bound, at parameter indexes 1 and 2.
    let res = Sql::dynamic(
        sql_id!("etl.doltlite_raw.list_changed_render_units"),
        spec.render_unit_query,
    )
    .query()
    .bind(from_ref)
    .bind(&to_ref)
    .fetch_all(pool)
    .await;
    let elapsed = started.elapsed();
    // A failed scan must not cold-start unconditionally, logging at `info`
    // through `tracing`, which the tests that would catch it do not
    // capture. That is the AGENTS.md hazard exactly: it *succeeds*,
    // re-rendering everything and reaching the right answer the slow way, so
    // a render unit query broken by a rename goes unnoticed.
    //
    // But the two causes are not the same thing, and only one is a bug.
    //
    // A `from_ref` this store has never heard of — a cursor left by a reset,
    // a rebuild, a store replaced wholesale — is a real condition, and
    // re-reading everything is the correct answer to it.
    //
    // A query naming a table or column that does not exist is a bug in the
    // query. Absorbing it means every render silently does the most expensive
    // possible thing, forever, and nothing ever says why.
    let rows = match res {
        Ok(r) => r,
        Err(e) if crate::pin::missing_schema(&e).is_some() => {
            return Err(anyhow::Error::new(e).context(
                "dolt_diff render-unit scan names a table or column this store does \
                 not have. That is a bug in the query, not a stale cursor: \
                 cold-starting past it would re-render everything on every run \
                 and never say why.",
            ))
        }
        // Datalib never replaces a store file, so a cursor the store cannot
        // resolve means somebody did it by hand. Loud, every run, until
        // the next successful pass writes a cursor this store knows.
        Err(e) => {
            tracing::warn!(
                error = %e,
                from_ref,
                "dolt_diff scan could not use this cursor — cold-starting (render everything)"
            );
            return Ok(DiffScan {
                render: None,
                changed_render_units: None,
                new_head,
                scan_elapsed: Some(elapsed),
            });
        }
    };
    // After the render unit query, which has already cold-started on a cursor
    // this store cannot resolve: an error here is a broken query.
    let fanout_changed = match spec.fanout_query {
        None => false,
        // Audited: `fanout_query` is a fixed query from provider source;
        // both refs are bound.
        Some(sql) => Sql::dynamic(sql_id!("etl.doltlite_raw.check_fanout_changed"), sql)
            .query_scalar::<i64>()
            .bind(from_ref)
            .bind(&to_ref)
            .fetch_optional(pool)
            .await
            .context("the fan-out query")?
            .is_some(),
    };

    use sqlx::Row;
    let set: std::collections::HashSet<String> =
        rows.iter().map(|r| r.get::<String, _>(0)).collect();
    Ok(DiffScan {
        render: if fanout_changed {
            None
        } else {
            Some(set.clone())
        },
        changed_render_units: Some(set),
        new_head,
        scan_elapsed: Some(elapsed),
    })
}

/// The primary-key columns of `table`, in the order the key names them.
pub async fn primary_key_columns(pool: &SqlitePool, table: &str) -> Result<Vec<String>> {
    let rows = sql!(
        "etl.doltlite_raw.list_primary_key_columns",
        "SELECT name FROM pragma_table_info(?) WHERE pk > 0 ORDER BY pk"
    )
    .query()
    .bind(table)
    .fetch_all(pool)
    .await
    .with_context(|| format!("pragma_table_info({table})"))?;
    rows.into_iter()
        .map(|r| {
            use sqlx::Row;
            r.try_get::<String, _>(0).map_err(Into::into)
        })
        .collect()
}

/// What `dolt_diff` says happened to one row between two commits, for a
/// row that did not stay `unchanged`.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantArray,
)]
#[strum(serialize_all = "snake_case")]
pub enum RowChange {
    Added,
    Modified,
    Removed,
}

impl RowChange {
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// `None` for a spelling this build does not know.
    pub fn parse(s: &str) -> Option<Self> {
        s.parse().ok()
    }
}

/// One row [`changed_keys`] names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedKey {
    pub key: String,
    pub change: RowChange,
}

/// The primary keys of every row of `table` that is not `unchanged`
/// between `from_ref` and `to_ref`, with what happened to it, the key
/// rendered as text the way `render_inputs.input_id` is: a composite
/// key's columns in the key's order, joined by `|`. A removed
/// row's key comes from its `from_` side, so a deletion names the row
/// that left.
pub async fn changed_keys(
    pool: &SqlitePool,
    table: &str,
    from_ref: &str,
    to_ref: &str,
) -> Result<Vec<ChangedKey>> {
    let pk = primary_key_columns(pool, table).await?;
    if pk.is_empty() {
        anyhow::bail!("{table} has no primary key, so dolt_diff_{table} cannot name its rows");
    }
    let parts: Vec<String> = pk
        .iter()
        .map(|c| {
            let to = quote_ident(&format!("to_{c}"));
            let from = quote_ident(&format!("from_{c}"));
            format!("CAST(coalesce({to}, {from}) AS TEXT)")
        })
        .collect();
    let sql = Sql::dynamic(
        sql_id!("etl.doltlite_raw.list_changed_keys"),
        format!(
            "SELECT {}, diff_type FROM {} \
          WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'",
            parts.join(" || '|' || "),
            quote_ident(&format!("dolt_diff_{table}"))
        ),
    );
    // Audited: every name is quoted, since a mirrored table's come from
    // the source file; both refs are bound.
    let rows = sql
        .query_as::<(String, String)>()
        .bind(from_ref)
        .bind(to_ref)
        .fetch_all(pool)
        .await
        .with_context(|| format!("dolt_diff_{table} keys from {from_ref} to {to_ref}"))?;
    rows.into_iter()
        .map(|(key, diff_type)| {
            let change = RowChange::parse(&diff_type).with_context(|| {
                format!("dolt_diff_{table}: a diff_type this build does not know: {diff_type:?}")
            })?;
            Ok(ChangedKey { key, change })
        })
        .collect()
}

/// The text `table`'s primary key renders as, for a row of it under
/// `alias`: the spelling [`changed_keys`] names a row by, so a render
/// can declare the rows it read (`Input`) as the diff will name them.
/// The key is the mirror's choice for a mirrored table, which can differ
/// between stores, so it is asked of the table rather than assumed.
pub async fn key_text_sql(pool: &SqlitePool, table: &str, alias: &str) -> Result<String> {
    let pk = primary_key_columns(pool, table).await?;
    if pk.is_empty() {
        anyhow::bail!("{table} has no primary key, so no row of it can be declared");
    }
    let alias = quote_ident(alias);
    Ok(pk
        .iter()
        .map(|c| format!("CAST({alias}.{} AS TEXT)", quote_ident(c)))
        .collect::<Vec<_>>()
        .join(" || '|' || "))
}

/// Every row of `table` by its integer `column`, as the text its key
/// renders as ([`key_text_sql`]): how a render declares a row of a small
/// table it read whole and finds rows of by another id (a keyword by the
/// `id_local` a photo names it by). A row with no `column` is left out.
pub async fn keys_by(pool: &SqlitePool, table: &str, column: &str) -> Result<HashMap<i64, String>> {
    let key = key_text_sql(pool, table, "t").await?;
    let column = quote_ident(column);
    // Audited: the key is built from the table's own column names, quoted,
    // and so are `table` and `column`.
    let rows: Vec<(Option<i64>, String)> = Sql::dynamic(
        sql_id!("etl.doltlite_raw.list_keys_by_column"),
        format!(
            "SELECT CAST(t.{column} AS INTEGER), {key} FROM {} t",
            quote_ident(table)
        ),
    )
    .query_as()
    .fetch_all(pool)
    .await
    .with_context(|| format!("the keys of {table} by {column}"))?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, key)| Some((id?, key)))
        .collect())
}

/// The `column` of every row of `table` that is not `unchanged` between
/// `from_ref` and `to_ref`, from whichever side of the diff carries it,
/// so a row that left names what it pointed at too; a row whose
/// `column` is null on both sides names nothing. What a render maps a
/// changed row to its render unit by, through the column naming the row
/// it belongs to (a message's chat, a photo's facts' photo).
pub async fn changed_column<T>(
    pool: &SqlitePool,
    table: &str,
    column: &str,
    from_ref: &str,
    to_ref: &str,
) -> Result<Vec<T>>
where
    T: for<'r> sqlx::Decode<'r, sqlx::Sqlite> + sqlx::Type<sqlx::Sqlite> + Send + Unpin,
{
    let value = format!(
        "coalesce({}, {})",
        quote_ident(&format!("to_{column}")),
        quote_ident(&format!("from_{column}"))
    );
    // Audited: every name is quoted, since a mirrored table's come from
    // the source file; both refs are bound.
    Sql::dynamic(
        sql_id!("etl.doltlite_raw.list_changed_column_values"),
        format!(
            "SELECT {value} FROM {} \
              WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged' \
                AND {value} IS NOT NULL",
            quote_ident(&format!("dolt_diff_{table}"))
        ),
    )
    .query_scalar::<T>()
    .bind(from_ref)
    .bind(to_ref)
    .fetch_all(pool)
    .await
    .with_context(|| format!("dolt_diff_{table}.{column} from {from_ref} to {to_ref}"))
}

/// Whether `table` held a row at `from` and holds none at `to`: every
/// row it had left. Two one-row reads whatever the table's size, where
/// [`changed_keys`] would read every row that left.
pub async fn emptied_between(
    pool: &SqlitePool,
    table: &str,
    from: &crate::pin::Pin,
    to: &crate::pin::Pin,
) -> Result<bool> {
    let holds_a_row = |pin: &crate::pin::Pin| {
        // Audited: `Pin::table` quotes the module name and checked the hash.
        Sql::dynamic(
            sql_id!("etl.doltlite_raw.check_table_held_row_at"),
            format!("SELECT EXISTS (SELECT 1 FROM {})", pin.table(table)),
        )
        .query_scalar::<bool>()
    };
    let held = holds_a_row(from)
        .fetch_one(pool)
        .await
        .with_context(|| format!("does {table} hold a row at {}", from.commit()))?;
    if !held {
        return Ok(false);
    }
    let holds = holds_a_row(to)
        .fetch_one(pool)
        .await
        .with_context(|| format!("does {table} hold a row at {}", to.commit()))?;
    Ok(!holds)
}

/// Asks whether a table held a row, by the key [`changed_keys`] names it
/// with, at one commit: a primary-key equality, which `dolt_at_<table>`
/// seeks rather than scans.
pub struct KeyLookup<'p> {
    pool: &'p SqlitePool,
    columns: Vec<KeyColumn>,
    sql: String,
}

/// How a key column compares with a bound value. SQLite converts a text
/// value compared with a column of INTEGER, REAL or NUMERIC affinity, so
/// `'007'` would find row 7; a REAL or NUMERIC key is not looked up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyColumn {
    /// Bound as the integer its text renders, and only text that is
    /// how `CAST(n AS TEXT)` renders one.
    Integer,
    /// TEXT or BLOB affinity: bound as text, compared exactly.
    Exact,
}

impl KeyColumn {
    /// SQLite's affinity rules, in their order, from the declared type.
    fn of(declared: &str) -> Option<Self> {
        let ty = declared.to_ascii_uppercase();
        if ty.contains("INT") {
            Some(Self::Integer)
        } else if ["CHAR", "CLOB", "TEXT"].iter().any(|t| ty.contains(t))
            || ty.is_empty()
            || ty.contains("BLOB")
        {
            Some(Self::Exact)
        } else {
            None
        }
    }
}

impl<'p> KeyLookup<'p> {
    pub async fn new(pool: &'p SqlitePool, table: &str, at: &crate::pin::Pin) -> Result<Self> {
        let declared: Vec<(String, String)> = sql!(
            "etl.doltlite_raw.list_primary_key_types",
            "SELECT name, type FROM pragma_table_info(?) WHERE pk > 0 ORDER BY pk"
        )
        .query_as()
        .bind(table)
        .fetch_all(pool)
        .await
        .with_context(|| format!("pragma_table_info({table})"))?;
        if declared.is_empty() {
            bail!("{table} has no primary key to look a row up by");
        }
        let mut columns = Vec::new();
        let mut equal = Vec::new();
        for (i, (name, ty)) in declared.iter().enumerate() {
            let Some(column) = KeyColumn::of(ty) else {
                bail!("{table}.{name} is {ty}, which a text key cannot be looked up in exactly");
            };
            columns.push(column);
            equal.push(format!("{} = ?{}", quote_ident(name), i + 1));
        }
        let sql = format!(
            "SELECT EXISTS (SELECT 1 FROM {} WHERE {})",
            at.table(table),
            equal.join(" AND ")
        );
        Ok(Self { pool, columns, sql })
    }

    /// The first of `keys` the table held. A key that does not split
    /// into the key's columns, or names an integer the way `CAST` never
    /// renders one, is not found: a `Some` is always a row that held.
    pub async fn first_held(&self, keys: &[String]) -> Result<Option<String>> {
        'keys: for key in keys {
            let parts: Vec<&str> = key.split('|').collect();
            if parts.len() != self.columns.len() {
                continue;
            }
            // Audited: every name is quoted and the hash checked by
            // `Pin::table`; each key part is bound.
            let mut q = Sql::dynamic(sql_id!("etl.doltlite_raw.check_key_held_at_pin"), &self.sql)
                .query_scalar::<bool>();
            for (part, column) in parts.iter().zip(&self.columns) {
                q = match column {
                    KeyColumn::Exact => q.bind(*part),
                    KeyColumn::Integer => match part.parse::<i64>() {
                        Ok(n) if n.to_string() == *part => q.bind(n),
                        _ => continue 'keys,
                    },
                };
            }
            if q.fetch_one(self.pool).await.context("look a key up")? {
                return Ok(Some(key.clone()));
            }
        }
        Ok(None)
    }
}

pub async fn record_object_error(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    table: &str,
    id: &str,
    err: &str,
    now: &datalib_time::IsoOffsetTimestamp,
) -> Result<()> {
    record_object_attempt(tx, table, id, Some(err), now).await
}

pub async fn failed_ids(pool: &SqlitePool, table: &str) -> Result<Vec<String>> {
    let sql = Sql::dynamic(
        sql_id!("etl.doltlite_raw.list_failed_object_ids"),
        format!(
            "SELECT t.id FROM {table} t \
         LEFT JOIN {table}_bookkeeping b ON b.id = t.id \
         WHERE b.last_error IS NOT NULL \
            OR (t.payload IS NULL AND COALESCE(b.attempt_count, 0) > 0)"
        ),
    );
    // Audited: `table` interpolated as an identifier; no runtime values.
    let rows = sql
        .query()
        .fetch_all(pool)
        .await
        .with_context(|| format!("select failed_ids({table})"))?;
    rows.iter()
        .map(|r| r.try_get::<String, _>("id"))
        .collect::<Result<_, _>>()
        .with_context(|| format!("decode failed_ids({table})"))
}

pub async fn load_payloads(pool: &SqlitePool, table: &str) -> Result<Vec<Value>> {
    // `json(payload)` so we get text back whether the column holds a JSONB
    // blob or a JSON text literal.
    let sql = Sql::dynamic(
        sql_id!("etl.doltlite_raw.list_payloads"),
        format!(
            "SELECT json(payload) AS payload FROM {table} WHERE payload IS NOT NULL ORDER BY id"
        ),
    );
    let rows = sql
        .query()
        .fetch_all(pool)
        .await
        .with_context(|| format!("select {table} payloads"))?;
    // A row our own write cannot read back is a damaged store: say so
    // rather than render as though the row were never there.
    rows.iter()
        .map(|r| {
            let payload: String = r.try_get("payload")?;
            serde_json::from_str::<Value>(&payload).map_err(Into::into)
        })
        .collect::<Result<_>>()
        .with_context(|| format!("read {table} payloads"))
}

/// [`load_payloads_with_id`] for a store whose tables vary with what the
/// input held: a table the store does not have is no rows, and any other
/// failure is an error. A load error read as "no rows" renders the
/// table's documents from nothing, and the render's sweep deletes them.
pub async fn load_payloads_with_id_if_present(
    pool: &SqlitePool,
    table: &str,
) -> Result<Vec<(String, Value)>> {
    if !table_exists(pool, table).await? {
        return Ok(Vec::new());
    }
    load_payloads_with_id(pool, table).await
}

pub async fn load_payloads_with_id(pool: &SqlitePool, table: &str) -> Result<Vec<(String, Value)>> {
    let sql = Sql::dynamic(
        sql_id!("etl.doltlite_raw.list_payloads_with_id"),
        format!(
        "SELECT id, json(payload) AS payload FROM {table} WHERE payload IS NOT NULL ORDER BY id"
    ),
    );
    let rows = sql
        .query()
        .fetch_all(pool)
        .await
        .with_context(|| format!("select {table} id+payloads"))?;
    decode_id_payloads(table, &rows)
}

/// [`load_payloads_with_id`] for the rows `ids` names alone, by id: what
/// a render that pages reads for one page of render units. An id no row
/// holds, or whose payload is null, is absent.
pub async fn load_payloads_with_id_in(
    pool: &SqlitePool,
    table: &str,
    ids: &[String],
) -> Result<Vec<(String, Value)>> {
    let sql = Sql::dynamic(
        sql_id!("etl.doltlite_raw.list_payloads_of_ids"),
        format!(
            "SELECT id, json(payload) AS payload FROM {table} \
              WHERE id IN (SELECT value FROM json_each(?1)) AND payload IS NOT NULL ORDER BY id"
        ),
    );
    // Audited: `table` is an identifier the caller names; the ids are
    // one bound array.
    let rows = sql
        .query()
        .bind(serde_json::to_string(ids)?)
        .fetch_all(pool)
        .await
        .with_context(|| format!("select {table} payloads by id"))?;
    decode_id_payloads(table, &rows)
}

/// The payloads of every row of `table` keyed `{parent}#…` under one of
/// `parents`, by id: a table whose rows belong to another's, and say so
/// in their key, read for one page of parents by ranges of its key.
pub async fn load_payloads_under(
    pool: &SqlitePool,
    table: &str,
    parents: &[String],
) -> Result<Vec<(String, Value)>> {
    let sql = Sql::dynamic(
        sql_id!("etl.doltlite_raw.list_payloads_under_parents"),
        // `$` is the character after `#`, so the range is every key that
        // starts with the parent and `#`. `CROSS JOIN` keeps the parents
        // the outer loop, each a range of the key; SQLite's planner would
        // otherwise walk the table.
        format!(
            "SELECT t.id, json(t.payload) AS payload \
               FROM json_each(?1) p CROSS JOIN {table} t \
                 ON t.id > p.value || '#' AND t.id < p.value || '$' \
              WHERE t.payload IS NOT NULL ORDER BY t.id"
        ),
    );
    // Audited: `table` is an identifier the caller names; the parents are
    // one bound array.
    let rows = sql
        .query()
        .bind(serde_json::to_string(parents)?)
        .fetch_all(pool)
        .await
        .with_context(|| format!("select {table} payloads under their parents"))?;
    decode_id_payloads(table, &rows)
}

fn decode_id_payloads(
    table: &str,
    rows: &[sqlx::sqlite::SqliteRow],
) -> Result<Vec<(String, Value)>> {
    rows.iter()
        .map(|r| {
            let id: String = r.try_get("id")?;
            let payload: String = r.try_get("payload")?;
            Ok((id, serde_json::from_str::<Value>(&payload)?))
        })
        .collect::<Result<_>>()
        .with_context(|| format!("read {table} id+payloads"))
}

// ── sync_scope_state ────────────────────────────────────────────────

/// Keep a time Datalib took under `scope`, in UTC with its offset beside
/// it (AGENTS.md §"Timestamp convention").
pub async fn upsert_scope_stamp<'e>(
    db: impl sqlx::SqliteExecutor<'e>,
    scope: &str,
    at: &datalib_time::IsoOffsetTimestamp,
) -> Result<()> {
    let (utc, tz_offset) = at.to_utc_and_offset();
    sql!(
        "etl.doltlite_raw.upsert_scope_stamp",
        "INSERT INTO sync_scope_state (scope, token, last_seen_at_utc, tz_offset) \
         VALUES (?, NULL, ?, ?) \
         ON CONFLICT(scope) DO UPDATE SET token = NULL, \
            last_seen_at_utc = excluded.last_seen_at_utc, tz_offset = excluded.tz_offset"
    )
    .query()
    .bind(scope)
    .bind(&utc)
    .bind(&tz_offset)
    .execute(db)
    .await
    .with_context(|| format!("upsert sync_scope_state {scope}"))?;
    Ok(())
}

/// Keep upstream's own value under `scope`, exactly as given: a delta
/// token, or the selection it was taken under. It is never read as a
/// time.
pub async fn upsert_scope_token<'e>(
    db: impl sqlx::SqliteExecutor<'e>,
    scope: &str,
    token: &str,
) -> Result<()> {
    sql!(
        "etl.doltlite_raw.upsert_scope_token",
        "INSERT INTO sync_scope_state (scope, token, last_seen_at_utc, tz_offset) \
         VALUES (?, ?, NULL, NULL) \
         ON CONFLICT(scope) DO UPDATE SET token = excluded.token, \
            last_seen_at_utc = NULL, tz_offset = NULL"
    )
    .query()
    .bind(scope)
    .bind(token)
    .execute(db)
    .await
    .with_context(|| format!("upsert sync_scope_state {scope}"))?;
    Ok(())
}

/// The token kept under `scope`, if one is.
pub async fn scope_token<'e>(
    db: impl sqlx::SqliteExecutor<'e>,
    scope: &str,
) -> Result<Option<String>> {
    sql!(
        "etl.doltlite_raw.read_scope_token",
        "SELECT token FROM sync_scope_state WHERE scope = ? AND token IS NOT NULL"
    )
    .query_scalar()
    .bind(scope)
    .fetch_optional(db)
    .await
    .with_context(|| format!("read the token of {scope}"))
}

#[cfg(test)]
// The pool-size probes print what they saw, to compare doltlite versions by.
#[allow(clippy::disallowed_macros)]
mod tests {

    use super::*;
    use crate::pin::Pin;
    use serde_json::json;
    use tempfile::tempdir;

    use datalib_sql::{test_sql, test_sql_id, Sql};

    fn now() -> datalib_time::IsoOffsetTimestamp {
        datalib_time::parse_strict("2369-04-15T09:00:00+02:00").unwrap()
    }

    async fn write_then_read_back(db: &Path) -> Result<()> {
        let writer = open(db, &["CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT)"]).await?;
        test_sql!("INSERT INTO t VALUES (1, 'row')")
            .query()
            .execute(&writer)
            .await?;
        commit_run(&writer, "one row").await?;
        writer.close().await;
        let reader = open_reader(db, None).await?.context("a committed store")?;
        let v: String = test_sql!("SELECT v FROM t")
            .query_scalar()
            .fetch_one(reader.pool())
            .await?;
        reader.close().await;
        anyhow::ensure!(v == "row", "read back {v:?}");
        Ok(())
    }

    /// A path is a path, not a URL: sqlx's `sqlite://` parser decoded `%41`
    /// and so wrote the store in a sibling directory, and took everything
    /// after a `?` for parameters, so that no open worked at all.
    #[tokio::test]
    async fn a_store_opens_at_its_literal_path() {
        for name in ["x%41y", "a?b", "c#d", "@e", "x%41y?z#w@v"] {
            let root = tempdir().unwrap();
            let db = root.path().join(name).join("store.doltlite_db");
            let decoded = root.path().join("xAy");
            std::fs::create_dir(&decoded).unwrap();

            write_then_read_back(&db)
                .await
                .unwrap_or_else(|e| panic!("{name}: {e:#}"));

            assert!(db.is_file(), "{name}: nothing at {}", db.display());
            assert_eq!(
                std::fs::read_dir(&decoded).unwrap().count(),
                0,
                "{name}: the store went to the decoded path instead"
            );
        }
    }

    /// A row the loaders cannot read back fails the load rather than
    /// vanishing from it: a render built on the rest would lose that
    /// row's document with nothing saying why.
    #[tokio::test]
    async fn a_payload_row_that_will_not_read_fails_the_load() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(SqliteConnectOptions::from_str("sqlite::memory:").unwrap())
            .await
            .unwrap();
        for sql in [
            test_sql!("CREATE TABLE crew (id ANY, payload TEXT)"),
            test_sql!(
                r#"INSERT INTO crew VALUES ('picard', '{"rank":"captain"}'), (1701, '{"rank":"ensign"}')"#
            ),
        ] {
            sql.query().execute(&pool).await.unwrap();
        }
        let err = load_payloads_with_id(&pool, "crew").await.unwrap_err();
        assert!(format!("{err:#}").contains("crew"), "{err:#}");
        pool.close().await;
    }

    /// `SHARED_TABLES` is what the mirror engine and a content diff
    /// read; a table added to `SHARED_DDL` without it would be dropped
    /// by the next mirror run and recreated by the next open, forever.
    #[test]
    fn shared_tables_names_every_shared_ddl_table() {
        let from_ddl: Vec<String> = std::iter::once(datalib_store_meta::DDL)
            .chain(SHARED_DDL.iter().copied())
            .filter_map(parse_create_table_name)
            .collect();
        assert_eq!(from_ddl, SHARED_TABLES);
    }

    /// `datalib_history` cannot link this crate, so it keeps its own list
    /// of the tables that are datalib's; a shared table it missed would
    /// be counted as the source's records on the History card.
    #[test]
    fn history_counts_no_shared_table_as_records() {
        for t in SHARED_TABLES.iter().chain(CURSOR_TABLES) {
            assert!(!datalib_history::holds_records(t), "{t}");
        }
        let sidecar = parse_create_table_name(&bookkeeping_ddl_for("widgets")).unwrap();
        assert!(!datalib_history::holds_records(&sidecar), "{sidecar}");
    }

    /// The stamp is what `datalib_history` parses back out, so its
    /// shape is a contract: one trailing ` invocation=<id>`, and nothing
    /// outside the runner.
    #[test]
    fn commit_messages_carry_the_invocation_id_as_a_trailing_stamp() {
        assert_eq!(
            stamp_invocation_with("download slack: msgs=4", Some("0199-abc")),
            "download slack: msgs=4 invocation=0199-abc"
        );
        assert_eq!(stamp_invocation_with("seal", Some("  ")), "seal");
        assert_eq!(stamp_invocation_with("seal", None), "seal");
    }

    const WIDGETS_DDL: &str = "CREATE TABLE IF NOT EXISTS widgets (
            id TEXT PRIMARY KEY,
            name TEXT NULL,
            payload TEXT NULL
        )";

    fn test_ddl() -> Vec<String> {
        vec![WIDGETS_DDL.to_string(), bookkeeping_ddl_for("widgets")]
    }

    async fn plain_pool(p: &Path) -> SqlitePool {
        sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(datalib_sqlite_open::file(p).create_if_missing(true))
            .await
            .unwrap()
    }

    async fn open_test(p: &Path) -> SqlitePool {
        let owned = test_ddl();
        let slices: Vec<&str> = owned.iter().map(String::as_str).collect();
        open(p, &slices).await.unwrap()
    }

    /// A problem an older build wrote naming no source is minted again
    /// under the step's source, stamps kept, so its id is the one a row
    /// minted under the source today has, which is what a mute names; a
    /// row naming a source is left alone, and an empty source adopts
    /// nothing.
    #[tokio::test]
    async fn a_problem_naming_no_source_is_minted_again_under_the_steps() {
        use crate::bulk::BulkUpsertable as _;
        use datalib_problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
        let dir = tempdir().unwrap();
        let pool = open_test(&dir.path().join("s.doltlite_db")).await;
        let mint = |source: &str, key: &str| {
            ProblemRow::new(
                source,
                Stage::Fetch,
                Scope::Entity(key),
                None,
                Severity::Error,
                Problem::record(Reason::FetchFailed, "404"),
            )
            .stamped(None, "2370-01-01T00:00:00.000000+00:00", Some("+02:00"))
        };
        for row in [mint("", "messages:1"), mint("riker", "messages:2")] {
            row.bind_into(
                Sql::dynamic(test_sql_id!(), crate::bulk::insert_sql::<ProblemRow>()).query(),
            )
            .execute(&pool)
            .await
            .unwrap();
        }
        assert_eq!(adopt_sourceless_problems(&pool, "").await.unwrap(), 0);
        assert_eq!(adopt_sourceless_problems(&pool, "riker").await.unwrap(), 1);
        let mut held: Vec<ProblemRow> = test_sql!("SELECT * FROM problems")
            .query()
            .fetch_all(&pool)
            .await
            .unwrap()
            .iter()
            .map(|r| ProblemRow::from_row(r).unwrap())
            .collect();
        held.sort_by(|a, b| a.scope_key.cmp(&b.scope_key));
        assert_eq!(
            held,
            [mint("riker", "messages:1"), mint("riker", "messages:2")]
        );
        pool.close().await;
    }

    /// A second writer on a live store is refused at open, naming the
    /// holder: the first's connection holds the file's writer lock for as
    /// long as it lives. A reader is not a writer and opens beside it; and
    /// once the writer has `close().await`ed the store is free again —
    /// that call waits for the connection, which is what held the lock.
    #[tokio::test]
    async fn a_second_writer_on_a_live_store_is_refused_and_names_the_holder() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("entities.doltlite_db");
        let first = open_test(&db).await;
        assert!(FileLock::is_held(&lock_path_for(&db)));

        let owned = test_ddl();
        let slices: Vec<&str> = owned.iter().map(String::as_str).collect();
        let err = open(&db, &slices)
            .await
            .expect_err("a second writer must be refused");
        let msg = format!("{err:#}");
        assert!(msg.contains("already has a writer"), "{msg}");
        assert!(
            msg.contains(&format!("pid {}", std::process::id())),
            "the holder is named: {msg}"
        );
        let _reader = open_reader(&db, None)
            .await
            .expect("a reader is not a writer");

        first.close().await;
        assert!(
            !FileLock::is_held(&lock_path_for(&db)),
            "close() waited for the connection, and the connection held the lock"
        );
        let again = open(&db, &slices)
            .await
            .expect("free once the writer closed");
        again.close().await;
    }

    /// A writer that takes the lock on its first try reports no wait, however
    /// long that try took: the dropped-handle warning once fired on a 51 ms
    /// first try during a compaction that had dropped nothing. A wait on a
    /// lock this process still holds is reported.
    #[test]
    fn only_a_wait_on_this_process_counts_as_a_dropped_handle() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("entities.doltlite_db");
        let mine = format!("(pid {})", std::process::id());

        let (first, waited) = acquire_writer_lock(&db, &mine).unwrap();
        assert_eq!(waited, None, "nothing held it");

        drop(first);
        let held = take_writer_lock(&db).unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(held);
        });
        let (_second, waited) = acquire_writer_lock(&db, &mine).unwrap();
        release.join().unwrap();
        let waited = waited.expect("it waited on a lock this process held");
        assert!(waited >= Duration::from_millis(80), "{waited:?}");
    }

    // ── Opening costs nothing ─────────────────────────────────────

    /// Re-opening a store nobody wrote to must not change one byte of it.
    ///
    /// Asserting on the byte size is the point: this leak left `dolt_log`
    /// unchanged, `dolt_status` clean and every step reporting no work, so
    /// every cheaper proxy was already true while it was live.
    ///
    /// It also holds the reason `checkout_writer_branch` uses
    /// `dolt_connect_branch`: `dolt_checkout` writes a few hundred bytes on
    /// every call, and nothing else noticed.
    #[tokio::test]
    async fn reopening_an_untouched_store_does_not_grow_it() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("entities.doltlite_db");

        // The first open creates the file and commits the schema, so it is the
        // one open that is supposed to write. Get it done before measuring.
        open_test(&db).await.close().await;
        open_test(&db).await.close().await;
        let size_after_open = std::fs::metadata(&db).unwrap().len();

        for i in 0..3 {
            open_test(&db).await.close().await;
            let now = std::fs::metadata(&db).unwrap().len();
            assert_eq!(
                now,
                size_after_open,
                "open #{} grew an untouched store by {} bytes",
                i + 3,
                now as i64 - size_after_open as i64,
            );
        }
    }

    // ── HEAD as a content version ─────────────────────────────────

    /// The property every reported version rests on: the same data produces
    /// the same string. A version that moved every run would re-render
    /// forever; one that never moved would skip real work. Both fail silently.
    #[tokio::test]
    async fn head_commit_is_stable_across_a_no_op_run() {
        let td = tempfile::tempdir().unwrap();
        let path = td.path().join("entities.doltlite_db");

        let pool = open_test(&path).await;
        test_sql!("INSERT INTO widgets (id, payload) VALUES ('a', '{}')")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        commit_run(&pool, "first").await.unwrap();
        let v1 = head_commit(&pool).await.unwrap().expect("doltlite HEAD");
        pool.close().await;

        // A run that pulls nothing new: commit_run finds a clean tree and
        // returns None, but HEAD — and so the version — holds.
        let pool = open_test(&path).await;
        assert!(commit_run(&pool, "second").await.unwrap().is_none());
        let v2 = head_commit(&pool).await.unwrap().expect("doltlite HEAD");
        pool.close().await;
        assert_eq!(
            v1, v2,
            "an unchanged store must report an unchanged version"
        );

        // Real new data moves it.
        let pool = open_test(&path).await;
        test_sql!("INSERT INTO widgets (id, payload) VALUES ('b', '{}')")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        commit_run(&pool, "third").await.unwrap();
        let v3 = head_commit(&pool).await.unwrap().unwrap();
        pool.close().await;
        assert_ne!(v1, v3, "new rows must move the version");
    }

    /// A sync that found nothing new still commits its own bookkeeping, and
    /// that moved the reported version, so every consumer ran again for
    /// nothing. The version moves only when a reader's table does.
    #[tokio::test]
    async fn a_raw_stores_version_moves_only_with_its_content() {
        let td = tempfile::tempdir().unwrap();
        let path = td.path().join("entities.doltlite_db");
        let pool = open_test(&path).await;
        let exec = |sql: &'static str| {
            let pool = pool.clone();
            async move {
                Sql::dynamic(test_sql_id!(), sql)
                    .query()
                    .execute(&pool)
                    .await
                    .unwrap()
            }
        };
        exec("INSERT INTO widgets (id, payload) VALUES ('a', '{}')").await;
        commit_run(&pool, "content").await.unwrap();
        let v1 = content_commit(&pool).await.unwrap().expect("a version");
        assert_eq!(Some(v1.clone()), head_commit(&pool).await.unwrap());

        // A run's own record and a sidecar stamp: `main` moves, the version not.
        start_run(&pool, &serde_json::json!({}), &now())
            .await
            .unwrap();
        exec("INSERT INTO widgets_bookkeeping (id, attempt_count) VALUES ('a', 1)").await;
        commit_run(&pool, "bookkeeping").await.unwrap();
        assert_ne!(Some(v1.clone()), head_commit(&pool).await.unwrap());
        assert_eq!(content_commit(&pool).await.unwrap(), Some(v1.clone()));

        // A problem reaches the index, so it moves the version.
        let mut tx = pool.begin().await.unwrap();
        record_object_error(&mut tx, "widgets", "b", "HTTP 500", &now())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        commit_run(&pool, "problem").await.unwrap();
        let v2 = content_commit(&pool).await.unwrap().unwrap();
        assert_ne!(v1, v2);
        assert_eq!(Some(v2.clone()), head_commit(&pool).await.unwrap());

        pool.close().await;

        // Reopening keeps it, and reads it from disk the same.
        let pool = open_test(&path).await;
        start_run(&pool, &serde_json::json!({}), &now())
            .await
            .unwrap();
        commit_run(&pool, "bookkeeping again").await.unwrap();
        assert_eq!(content_commit(&pool).await.unwrap(), Some(v2.clone()));

        // A new column, even with no rows changed, is a shape a reader sees.
        test_sql!("ALTER TABLE widgets ADD COLUMN tag TEXT")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        commit_run(&pool, "shape").await.unwrap();
        let v3 = content_commit(&pool).await.unwrap().unwrap();
        assert_ne!(v2, v3);
        pool.close().await;
        assert_eq!(content_commit_at_path(&path).await.unwrap(), Some(v3));
    }

    /// A store an older build wrote has no content branch. Its first open
    /// here starts one where `main` is, so the version it last reported
    /// stands and no consumer re-runs for the upgrade.
    #[tokio::test]
    async fn an_upgraded_store_keeps_the_version_it_had() {
        let td = tempfile::tempdir().unwrap();
        let path = td.path().join("entities.doltlite_db");
        let pool = open_test(&path).await;
        test_sql!("INSERT INTO widgets (id, payload) VALUES ('a', '{}')")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        commit_run(&pool, "content").await.unwrap();
        test_sql!("SELECT dolt_branch('-D', ?)")
            .query()
            .bind(CONTENT_BRANCH)
            .execute(&pool)
            .await
            .unwrap();
        let reported = head_commit(&pool).await.unwrap();
        pool.close().await;
        assert_eq!(content_commit_at_path(&path).await.unwrap(), reported);

        let pool = open_test(&path).await;
        assert_eq!(content_commit(&pool).await.unwrap(), reported);
        pool.close().await;
    }

    /// Reading a version must not write. `open` provisions shared DDL and
    /// commits, so using it here would advance the very HEAD being read — one
    /// spurious full re-render per source on first upgrade.
    #[tokio::test]
    async fn head_commit_at_path_does_not_touch_the_store() {
        let td = tempfile::tempdir().unwrap();
        let path = td.path().join("derived.doltlite_db");

        // One table and no bookkeeping, as a derived store has.
        let pool = plain_pool(&path).await;
        Sql::ddl(test_sql_id!(), crate::blob_cas::CAS_OBJECTS_DDL)
            .query()
            .execute(&pool)
            .await
            .unwrap();
        commit_run(&pool, "init").await.unwrap();
        let before = head_commit(&pool).await.unwrap();
        pool.close().await;
        assert!(before.is_some(), "fixture must have a HEAD to compare");

        let read = head_commit_at_path(&path).await.unwrap();
        assert_eq!(read, before, "the read must report HEAD as it stands");

        // A plain connection — `open` would provision the tables we are
        // checking for.
        let pool = plain_pool(&path).await;
        let after = head_commit(&pool).await.unwrap();
        let tables: Vec<String> = test_sql!("SELECT name FROM sqlite_master WHERE type = 'table'")
            .query_scalar()
            .fetch_all(&pool)
            .await
            .unwrap();
        pool.close().await;
        assert_eq!(after, before, "reading a version must not advance HEAD");
        assert!(
            !tables.iter().any(|t| t == "sync_runs"),
            "reading a version must not provision write-path tables: {tables:?}"
        );
    }

    /// A step seals with the hash `commit_run` returns and finishes with the
    /// head read off disk; the loop compares the two as strings, so they
    /// must be one spelling, or every sync runs the consumers once more for
    /// a commit they already read.
    #[tokio::test]
    async fn a_seal_and_the_head_read_after_it_name_one_commit_the_same_way() {
        let td = tempfile::tempdir().unwrap();
        let path = td.path().join("entities.doltlite_db");
        let pool = plain_pool(&path).await;
        test_sql!("CREATE TABLE t (x INTEGER)")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        let sealed = commit_run(&pool, "seal").await.unwrap();
        pool.close().await;
        assert!(sealed.is_some(), "the fixture must commit");
        assert_eq!(head_commit_at_path(&path).await.unwrap(), sealed);
    }

    /// A store nobody has downloaded yet has no version to report.
    #[tokio::test]
    async fn head_commit_at_path_is_none_for_a_missing_store() {
        let td = tempfile::tempdir().unwrap();
        let missing = td.path().join("nope.doltlite_db");
        assert!(head_commit_at_path(&missing).await.unwrap().is_none());
    }

    /// A derived store seals with the tree of the commit `commit_run`
    /// returns and finishes with the version read off disk; the loop
    /// compares the two as strings, so they must be one spelling.
    #[tokio::test]
    async fn a_seal_and_the_content_version_after_it_are_one_spelling() {
        let td = tempfile::tempdir().unwrap();
        let path = td.path().join("derived.doltlite_db");
        let pool = plain_pool(&path).await;
        test_sql!("CREATE TABLE t (x INTEGER)")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        let sealed = commit_run(&pool, "seal").await.unwrap().unwrap();
        let tree = tree_of(&pool, &sealed).await.unwrap();
        pool.close().await;
        assert_ne!(tree, sealed);
        assert_eq!(content_version_at_path(&path).await.unwrap(), Some(tree));
    }

    /// Folds `pool`'s history into one commit holding HEAD's tree, the way
    /// a compaction will, and collects what only the old commits reached.
    async fn fold(pool: &SqlitePool) -> String {
        let first: String = test_sql!(
            "SELECT commit_hash FROM dolt_log() WHERE message LIKE 'Initialize data repository%'"
        )
        .query_scalar()
        .fetch_one(pool)
        .await
        .unwrap();
        test_sql!("SELECT dolt_reset('--soft', ?)")
            .query()
            .bind(&first)
            .execute(pool)
            .await
            .unwrap();
        let folded = commit_run(pool, "fold").await.unwrap().unwrap();
        test_sql!("SELECT dolt_gc()")
            .query()
            .execute(pool)
            .await
            .unwrap();
        folded
    }

    async fn store_with_history(path: &Path) -> (SqlitePool, [String; 2]) {
        let pool = plain_pool(path).await;
        let mut commits = Vec::new();
        for sql in [
            test_sql!("CREATE TABLE t (id TEXT PRIMARY KEY)"),
            test_sql!("INSERT INTO t VALUES ('picard')"),
        ] {
            sql.query().execute(&pool).await.unwrap();
            commits.push(commit_run(&pool, sql.as_str()).await.unwrap().unwrap());
        }
        (pool, commits.try_into().unwrap())
    }

    /// Folding a derived store's history moves no version, so nothing that
    /// reads the store runs again for it.
    #[tokio::test]
    async fn a_fold_moves_no_content_version() {
        let td = tempfile::tempdir().unwrap();
        let (pool, [_, head]) = store_with_history(&td.path().join("s.doltlite_db")).await;
        let before = content_version(&pool).await.unwrap();
        let folded = fold(&pool).await;
        assert_ne!(folded, head);
        assert_eq!(content_version(&pool).await.unwrap(), before);
        pool.close().await;
    }

    /// A fold leaves one commit on the store's first, holding the same
    /// tree and rows, and gives back what only the old commits held. A
    /// store folded already, or never written, has nothing to fold.
    #[tokio::test]
    async fn fold_history_keeps_the_tree_and_drops_the_rest() {
        let td = tempfile::tempdir().unwrap();
        let path = td.path().join("s.doltlite_db");
        let pool = open(
            &path,
            &["CREATE TABLE t (id INTEGER PRIMARY KEY, body TEXT)"],
        )
        .await
        .unwrap();
        for round in 0..4 {
            test_sql!(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 500) \
                 INSERT OR REPLACE INTO t SELECT i, hex(randomblob(200)) FROM n"
            )
            .query()
            .execute(&pool)
            .await
            .unwrap();
            commit_run(&pool, &format!("round {round}")).await.unwrap();
        }
        let version = content_version(&pool).await.unwrap();
        pool.close().await;
        let before = std::fs::metadata(&path).unwrap().len();

        let folded = fold_history(&path).await.unwrap();
        assert_eq!(
            folded,
            Some(Folded { commits_before: 6 }),
            "the first commit, the schema's and four rounds"
        );
        assert!(
            std::fs::metadata(&path).unwrap().len() * 2 < before,
            "the fold gave back nothing"
        );
        assert_eq!(content_version_at_path(&path).await.unwrap(), version);
        let pool = plain_pool(&path).await;
        let commits: i64 = test_sql!("SELECT COUNT(*) FROM dolt_log()")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
        let rows: i64 = test_sql!("SELECT COUNT(*) FROM t")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
        pool.close().await;
        assert_eq!((commits, rows), (2, 500));

        assert_eq!(fold_history(&path).await.unwrap(), None, "folded already");
        let missing = td.path().join("nope.doltlite_db");
        assert_eq!(fold_history(&missing).await.unwrap(), None);
    }

    /// A cursor whose commit a fold dropped resolves to the commit holding
    /// its tree; one with no tree, or a tree no commit holds, resolves to
    /// nothing, and the consumer reads the store whole.
    #[tokio::test]
    async fn a_cursor_outlives_a_fold_by_its_tree() {
        let td = tempfile::tempdir().unwrap();
        let (pool, [older, head]) = store_with_history(&td.path().join("s.doltlite_db")).await;
        let tree = tree_of(&pool, &head).await.unwrap();
        let older_tree = tree_of(&pool, &older).await.unwrap();
        assert_eq!(
            resolve_commit(&pool, &head, Some(&tree)).await.unwrap(),
            Some(head.clone()),
            "a commit the store holds resolves to itself"
        );
        let folded = fold(&pool).await;
        assert_eq!(
            resolve_commit(&pool, &head, Some(&tree)).await.unwrap(),
            Some(folded)
        );
        assert_eq!(resolve_commit(&pool, &head, None).await.unwrap(), None);
        assert_eq!(
            resolve_commit(&pool, &older, Some(&older_tree))
                .await
                .unwrap(),
            None,
            "the fold kept no commit with the older tree"
        );
        pool.close().await;
    }

    // ── Volatile split / overlay ──────────────────────────────────

    #[test]
    fn split_overlay_roundtrip_lossless() {
        // A real-shaped Slack channel payload: a top-level volatile field, a
        // legitimate null, a nested object and an array — all must round-trip.
        let payload = json!({
            "id": "C011QT8HGAC",
            "name": "dashboard",
            "parent_conversation": null,
            "updated": 1724742699826i64,
            "topic": { "creator": "U1", "last_set": 0, "value": "" },
            "previous_names": [],
            "shared_team_ids": ["TSTHRQ7MY"],
        });
        // One top-level path and one nested, to exercise both.
        let paths: &[VolatilePath] = &[&["updated"], &["topic", "last_set"]];

        let (base, volatile) = split_volatile(&payload, paths);

        assert!(base.get("updated").is_none());
        assert!(base["topic"].get("last_set").is_none());

        assert!(base.get("parent_conversation").unwrap().is_null());
        assert_eq!(base["topic"]["value"], json!(""));

        let volatile = volatile.expect("volatile fields present");
        assert_eq!(volatile["updated"], json!(1724742699826i64));
        assert_eq!(volatile["topic"]["last_set"], json!(0));

        // Lossless: overlaying reconstructs the exact wire payload.
        assert_eq!(overlay(&base, &volatile), payload);
    }

    #[test]
    fn split_volatile_absent_paths_is_noop() {
        let payload = json!({ "id": "C1", "name": "x" });
        let (base, volatile) = split_volatile(&payload, &[&["updated"], &["topic", "last_set"]]);
        assert_eq!(base, payload);
        assert!(volatile.is_none());
    }

    #[test]
    fn overlay_treats_null_as_a_value_not_a_delete() {
        // Unlike RFC 7386 merge-patch, a null sets the key to null rather than
        // removing it.
        let base = json!({ "a": 1, "b": 2 });
        let volatile = json!({ "b": null });
        assert_eq!(overlay(&base, &volatile), json!({ "a": 1, "b": null }));
    }

    #[test]
    fn overlay_of_none_split_is_identity() {
        // When nothing was volatile, base IS the payload.
        let payload = json!({ "id": "C1", "deep": { "k": [1, 2, 3] } });
        let (base, volatile) = split_volatile(&payload, &[&["nope"]]);
        assert!(volatile.is_none());
        assert_eq!(base, payload);
    }

    fn message_with_blocks(first_id: &str, second_id: &str) -> Value {
        json!({
            "ts": "1735689600.000100",
            "text": "status report",
            "blocks": [
                { "type": "rich_text", "block_id": first_id,
                  "elements": [{ "type": "rich_text_section",
                                 "elements": [{ "type": "text", "text": "status report" }] }] },
                { "type": "divider" },
                "not an object",
                { "type": "rich_text", "block_id": second_id, "elements": [] },
            ],
        })
    }

    /// A `*` step reaches the field in every element of an array, keeps
    /// the elements that lack it (or are not objects) where they were,
    /// and overlay puts each value back in its own element.
    #[test]
    fn split_overlay_roundtrip_through_array_elements() {
        let payload = message_with_blocks("a1", "b2");
        let paths: &[VolatilePath] = &[&["blocks", "*", "block_id"]];

        let (base, volatile) = split_volatile(&payload, paths);

        let blocks = base["blocks"].as_array().unwrap();
        assert_eq!(blocks.len(), 4);
        assert!(blocks.iter().all(|b| b.get("block_id").is_none()));
        assert_eq!(blocks[0]["elements"], payload["blocks"][0]["elements"]);
        assert_eq!(blocks[2], json!("not an object"));
        let volatile = volatile.expect("block ids present");
        assert_eq!(
            volatile,
            json!({ "blocks": [{ "block_id": "a1" }, {}, {}, { "block_id": "b2" }] })
        );
        assert_eq!(overlay(&base, &volatile), payload);
    }

    /// The point of an array path: two reads that differ only in an id
    /// the server mints per read store the same content.
    #[test]
    fn reads_differing_only_in_an_array_field_split_to_one_base() {
        let paths: &[VolatilePath] = &[&["blocks", "*", "block_id"]];
        let (first, _) = split_volatile(&message_with_blocks("a1", "b2"), paths);
        let (second, _) = split_volatile(&message_with_blocks("x9", "y8"), paths);
        assert_eq!(first, second);
    }

    #[test]
    fn an_array_path_that_matches_nothing_splits_nothing() {
        let payload = json!({ "blocks": [{ "type": "divider" }], "files": [] });
        let paths: &[VolatilePath] = &[&["blocks", "*", "block_id"], &["files", "*", "id"]];
        let (base, volatile) = split_volatile(&payload, paths);
        assert_eq!(base, payload);
        assert!(volatile.is_none());
    }

    /// A copy of a record that carries fewer volatile fields replaces the
    /// ones it carries, null included, and leaves the rest.
    #[test]
    fn merge_volatile_replaces_by_top_level_key() {
        let stored = json!({ "last_read": "1.0", "subscribed": true,
                             "blocks": [{ "block_id": "a1" }, { "block_id": "b2" }] });
        let fresh = json!({ "blocks": [{ "block_id": "z9" }], "subscribed": null });
        assert_eq!(
            merge_volatile(Some(&stored), &fresh),
            json!({ "last_read": "1.0", "subscribed": null, "blocks": [{ "block_id": "z9" }] })
        );
        assert_eq!(merge_volatile(None, &fresh), fresh);
    }

    /// Two paths into one array merge into one positional volatile half,
    /// and a path through two arrays reaches the inner elements.
    #[test]
    fn array_paths_combine_and_nest() {
        let payload = json!({ "rows": [
            { "a": 1, "b": 2, "cells": [{ "id": "c1", "v": 0 }, { "v": 1 }] },
            { "b": 3, "cells": [] },
        ]});
        let paths: &[VolatilePath] = &[
            &["rows", "*", "a"],
            &["rows", "*", "b"],
            &["rows", "*", "cells", "*", "id"],
        ];
        let (base, volatile) = split_volatile(&payload, paths);
        assert_eq!(
            base,
            json!({ "rows": [{ "cells": [{ "v": 0 }, { "v": 1 }] }, { "cells": [] }] })
        );
        let volatile = volatile.unwrap();
        assert_eq!(
            volatile,
            json!({ "rows": [{ "a": 1, "b": 2, "cells": [{ "id": "c1" }, {}] }, { "b": 3 }] })
        );
        assert_eq!(overlay(&base, &volatile), payload);
    }

    /// A `*` step under an object reaches the field in every value, as a
    /// ChatGPT conversation's `mapping` of message nodes keyed by node id
    /// needs. The volatile half names only the values that gave one up,
    /// and a value that is null or lacks the field stays where it was.
    #[test]
    fn split_overlay_roundtrip_through_object_values() {
        let deny = |slug: &str| json!([{ "slug": slug, "reason": "unavailable" }]);
        let payload = json!({ "mapping": {
            "root": { "message": null, "children": ["n1"] },
            "n1": { "message": { "metadata": { "model_slug": "m-1",
                                               "model_switcher_deny": deny("m-2") } } },
            "n2": { "message": { "metadata": { "model_slug": "m-1" } } },
            "n3": { "message": { "metadata": { "model_switcher_deny": deny("m-3") } } },
        }});
        let paths: &[VolatilePath] =
            &[&["mapping", "*", "message", "metadata", "model_switcher_deny"]];

        let (base, volatile) = split_volatile(&payload, paths);

        assert_eq!(
            base,
            json!({ "mapping": {
                "root": { "message": null, "children": ["n1"] },
                "n1": { "message": { "metadata": { "model_slug": "m-1" } } },
                "n2": { "message": { "metadata": { "model_slug": "m-1" } } },
                "n3": { "message": { "metadata": {} } },
            }})
        );
        let volatile = volatile.expect("two nodes carry the field");
        assert_eq!(
            volatile,
            json!({ "mapping": {
                "n1": { "message": { "metadata": { "model_switcher_deny": deny("m-2") } } },
                "n3": { "message": { "metadata": { "model_switcher_deny": deny("m-3") } } },
            }})
        );
        assert_eq!(overlay(&base, &volatile), payload);

        let none = json!({ "mapping": { "root": { "message": null } } });
        assert_eq!(split_volatile(&none, paths), (none.clone(), None));
    }

    #[tokio::test]
    async fn volatile_payload_roundtrips_through_sidecar() {
        // End to end through the DB: split, store the halves, read both back,
        // and overlay to get the original payload.
        let d = tempdir().unwrap();
        let p = d.path().join("v.doltlite_db");
        let pool = open_test(&p).await;

        let full = json!({ "id": "w1", "name": "gadget", "updated": 123456789i64 });
        let (base, volatile) = split_volatile(&full, &[&["updated"]]);
        let volatile = volatile.expect("updated is volatile");

        let mut tx = pool.begin().await.unwrap();
        test_sql!("INSERT INTO widgets (id, name, payload) VALUES ('w1', 'gadget', jsonb(?))")
            .query()
            .bind(serde_json::to_string(&base).unwrap())
            .execute(&mut *tx)
            .await
            .unwrap();
        test_sql!("INSERT INTO widgets_bookkeeping (id, attempt_count) VALUES ('w1', 1)")
            .query()
            .execute(&mut *tx)
            .await
            .unwrap();
        set_volatile_payloads_in_tx(&mut tx, "widgets", &[("w1", &volatile)])
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let base_text: String = test_sql!("SELECT json(payload) FROM widgets WHERE id = 'w1'")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
        let vol_text: String =
            test_sql!("SELECT json(volatile_payload) FROM widgets_bookkeeping WHERE id = 'w1'")
                .query_scalar()
                .fetch_one(&pool)
                .await
                .unwrap();
        let base_v: Value = serde_json::from_str(&base_text).unwrap();
        let vol_v: Value = serde_json::from_str(&vol_text).unwrap();

        // The content table no longer carries the volatile field...
        assert!(base_v.get("updated").is_none());
        // ...but overlaying the sidecar reconstructs the wire payload.
        assert_eq!(overlay(&base_v, &vol_v), full);
    }

    /// A record the config told us not to fetch is not a failure. It
    /// reads `warning` with the rule's own reason, where a failure on a
    /// never-fetched record reads `error`. It stays in `failed_ids`, where a provider's
    /// retry finds it.
    #[tokio::test]
    async fn a_skip_the_config_asked_for_is_not_a_failed_fetch() {
        use datalib_problems::{Reason, Severity};
        let d = tempdir().unwrap();
        let p = d.path().join("s.doltlite_db");
        let pool = open_test(&p).await;

        let mut tx = pool.begin().await.unwrap();
        record_object_skipped(
            &mut tx,
            "widgets",
            "w1",
            Reason::OverSizeLimit,
            "size 25107330 > limit 5000000",
            &now(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let row = test_sql!("SELECT severity, reason, sample FROM problems WHERE scope_key = ?")
            .query()
            .bind("widgets:w1")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(row.get::<String, _>(0), Severity::Warning.as_str());
        assert_eq!(row.get::<String, _>(1), Reason::OverSizeLimit.as_str());
        assert_eq!(row.get::<String, _>(2), "size 25107330 > limit 5000000");

        assert_eq!(
            failed_ids(&pool, "widgets").await.unwrap(),
            vec!["w1".to_string()],
            "a skip stays among the unfetched records"
        );

        // And a real failure on the same table still reads as one.
        let mut tx = pool.begin().await.unwrap();
        record_object_error(&mut tx, "widgets", "w2", "HTTP 500", &now())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let failed = test_sql!("SELECT severity, reason FROM problems WHERE scope_key = ?")
            .query()
            .bind("widgets:w2")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(failed.get::<String, _>(0), Severity::Error.as_str());
        assert_eq!(failed.get::<String, _>(1), Reason::FetchFailed.as_str());
    }

    /// An attempt is stamped at the run's now, not the clock's, and a
    /// clean fetch keeps its offset in `tz_offset`: a pinned TNG build
    /// once wrote the day it was built, and a clean fetch's offset in
    /// `last_attempt_at_utc`.
    #[tokio::test]
    async fn an_attempt_is_stamped_at_the_runs_now() {
        let d = tempdir().unwrap();
        let pool = open_test(&d.path().join("f.doltlite_db")).await;
        let mut tx = pool.begin().await.unwrap();
        record_object_error(&mut tx, "widgets", "failed", "HTTP 500", &now())
            .await
            .unwrap();
        record_object_attempt(&mut tx, "widgets", "fetched", None, &now())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        type Stamps = (String, Option<String>, String, String);
        let sidecars: Vec<Stamps> = test_sql!(
            "SELECT id, fetched_at_utc, last_attempt_at_utc, tz_offset \
             FROM widgets_bookkeeping ORDER BY id"
        )
        .query_as()
        .fetch_all(&pool)
        .await
        .unwrap();
        let at = "2369-04-15T07:00:00.000000+00:00".to_string();
        let offset = "+02:00".to_string();
        assert_eq!(
            sidecars,
            [
                ("failed".into(), None, at.clone(), offset.clone()),
                (
                    "fetched".into(),
                    Some(at.clone()),
                    at.clone(),
                    offset.clone()
                ),
            ]
        );
        let problem: (String, String, String) =
            test_sql!("SELECT first_seen_at_utc, changed_at_utc, tz_offset FROM problems")
                .query_as()
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(problem, (at.clone(), at, offset));
        pool.close().await;
    }

    /// A failed fetch is a `problems` row on the entity: an error
    /// when the record has never fetched, a warning when an earlier
    /// fetch left something behind; the same failure twice is one row
    /// with its first-seen stamp kept; and a fetch that succeeds — by
    /// the single or the bulk path — clears it.
    #[tokio::test]
    async fn a_failed_fetch_is_a_problem_until_the_record_fetches() {
        use datalib_problems::Severity;
        let d = tempdir().unwrap();
        let p = d.path().join("f.doltlite_db");
        let pool = open_test(&p).await;
        let rows = |pool: &SqlitePool| {
            let pool = pool.clone();
            async move {
                test_sql!(
                    "SELECT severity, scope_key, sample, first_seen_at_utc FROM problems \
                     ORDER BY scope_key"
                )
                .query()
                .fetch_all(&pool)
                .await
                .unwrap()
                .iter()
                .map(|r| {
                    (
                        r.get::<String, _>(0),
                        r.get::<String, _>(1),
                        r.get::<String, _>(2),
                        r.get::<String, _>(3),
                    )
                })
                .collect::<Vec<_>>()
            }
        };

        let mut tx = pool.begin().await.unwrap();
        record_object_error(&mut tx, "widgets", "w1", "HTTP 500", &now())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let first = rows(&pool).await;
        assert_eq!(first.len(), 1);
        assert_eq!(
            first[0].0,
            Severity::Error.as_str(),
            "never fetched: the record is missing"
        );
        assert_eq!(first[0].1, "widgets:w1");
        assert_eq!(first[0].2, "HTTP 500");

        // An error that spends its first 80 characters on the URL, as
        // an HTTP failure does, is kept whole: the status is at the end.
        let long = "GET https://api.example.test/v1/widgets/w1?includeEverything=true\
                    &view=FULL: 403: You do not have permission to access this widget.";
        let mut tx = pool.begin().await.unwrap();
        record_object_error(&mut tx, "widgets", "w1", long, &now())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let again = rows(&pool).await;
        assert_eq!(again.len(), 1, "one row per entity, not one per attempt");
        assert_eq!(again[0].2, long, "the newest error, whole");
        assert_eq!(again[0].3, first[0].3, "first seen is kept");

        let mut tx = pool.begin().await.unwrap();
        record_object_attempt(&mut tx, "widgets", "w1", None, &now())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert!(rows(&pool).await.is_empty(), "a fetch clears it");

        // Fetched once, then failing: what the reader has is stale, not
        // missing.
        let mut tx = pool.begin().await.unwrap();
        record_object_error(&mut tx, "widgets", "w1", "HTTP 429", &now())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let stale = rows(&pool).await;
        assert_eq!(stale[0].0, Severity::Warning.as_str());

        // The bulk success path clears it too.
        let mut tx = pool.begin().await.unwrap();
        crate::bulk::bulk_upsert_bookkeeping(
            &mut tx,
            "widgets",
            ["w1"],
            &datalib_time::IsoOffsetTimestamp::now_local(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert!(rows(&pool).await.is_empty());
        pool.close().await;
    }

    // ── Schema self-healing (reconcile_table_schema) ──────────────

    #[test]
    fn parse_create_table_name_cases() {
        assert_eq!(
            parse_create_table_name("CREATE TABLE IF NOT EXISTS foo (id TEXT)").as_deref(),
            Some("foo")
        );
        assert_eq!(
            parse_create_table_name("CREATE TABLE bar(x INT)").as_deref(),
            Some("bar")
        );
        assert_eq!(
            parse_create_table_name("create table if not exists \"baz\" (id TEXT)").as_deref(),
            Some("baz")
        );
        // Not a CREATE TABLE → no columns to reconcile.
        assert_eq!(parse_create_table_name("CREATE INDEX i ON foo(x)"), None);
        assert_eq!(parse_create_table_name("SELECT 1"), None);
    }

    #[tokio::test]
    async fn open_adds_missing_column_to_existing_db() {
        // A DB created under an older bookkeeping schema (no
        // `volatile_payload`), reopened with the current DDL.
        let d = tempdir().unwrap();
        let p = d.path().join("migrate.doltlite_db");
        let old_bk = "CREATE TABLE IF NOT EXISTS widgets_bookkeeping (
            id TEXT PRIMARY KEY,
            fetched_at_utc TEXT NULL,
            attempt_count INTEGER NOT NULL,
            last_attempt_at_utc TEXT NULL,
            last_error TEXT NULL
        )";
        {
            let pool = open(&p, &[WIDGETS_DDL, old_bk]).await.unwrap();
            test_sql!("INSERT INTO widgets_bookkeeping (id, attempt_count) VALUES ('w1', 3)")
                .query()
                .execute(&pool)
                .await
                .unwrap();
            commit_run(&pool, "setup").await.unwrap();
            pool.close().await;
        }

        let pool = open(&p, &[WIDGETS_DDL, &bookkeeping_ddl_for("widgets")])
            .await
            .unwrap();
        let cols = table_columns(&pool, "widgets_bookkeeping").await.unwrap();
        assert!(
            cols.iter().any(|c| c.name == "volatile_payload"),
            "volatile_payload should have been ADDed"
        );
        // Pre-existing row survived → ALTER ADD, not a recreate.
        let n: i64 = test_sql!("SELECT attempt_count FROM widgets_bookkeeping WHERE id = 'w1'")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 3);

        test_sql!("UPDATE widgets_bookkeeping SET volatile_payload = jsonb('{\"updated\":1}') WHERE id = 'w1'").query()
        .execute(&pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn open_adds_column_and_its_index_together() {
        // The shape every column-adding schema change takes: a new column AND
        // an index over it, landing on a store that predates both. The index
        // must wait for the reconcile, or `open` dies with "no such column"
        // before it can self-heal.
        let d = tempdir().unwrap();
        let p = d.path().join("col_and_index.doltlite_db");
        {
            let pool = open(&p, &[WIDGETS_DDL]).await.unwrap();
            test_sql!("INSERT INTO widgets (id, name) VALUES ('w1', 'gadget')")
                .query()
                .execute(&pool)
                .await
                .unwrap();
            commit_run(&pool, "setup").await.unwrap();
            pool.close().await;
        }

        const NEW_WIDGETS_DDL: &str = "CREATE TABLE IF NOT EXISTS widgets (
            id TEXT PRIMARY KEY,
            name TEXT NULL,
            payload TEXT NULL,
            tag TEXT NULL
        )";
        const NEW_INDEX: &str = "CREATE INDEX IF NOT EXISTS idx_widgets_tag ON widgets(tag)";
        let pool = open(&p, &[NEW_WIDGETS_DDL, NEW_INDEX])
            .await
            .expect("open must self-heal a column that a new index covers");

        let cols = table_columns(&pool, "widgets").await.unwrap();
        assert!(
            cols.iter().any(|c| c.name == "tag"),
            "tag should have been ADDed"
        );
        // ADD COLUMN, not a recreate: the pre-existing row survived.
        let n: i64 = test_sql!("SELECT COUNT(*) FROM widgets WHERE id = 'w1'")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 1);
        // The index exists — the second DDL pass ran.
        let idx: i64 = test_sql!(
            "SELECT COUNT(*) FROM sqlite_master \
             WHERE type = 'index' AND name = 'idx_widgets_tag'"
        )
        .query_scalar()
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(idx, 1, "idx_widgets_tag should have been created");
    }

    /// A reset empties content, cursors and the run log alike and
    /// commits, so the rows are still in history, and the tables stay:
    /// a reader diffing from before it sees every row deleted.
    #[tokio::test]
    async fn a_reset_empties_everything_and_keeps_it_in_history() {
        let d = tempdir().unwrap();
        let p = d.path().join("entities.doltlite_db");
        const EDGE: &str =
            "CREATE TABLE IF NOT EXISTS edges (id TEXT PRIMARY KEY, blake3 TEXT NULL)";
        let pool = open(&p, &[WIDGETS_DDL, EDGE]).await.unwrap();
        assert!(
            has_dolt_extensions(&pool).await,
            "this build links doltlite"
        );
        for sql in [
            test_sql!("INSERT INTO widgets (id) VALUES ('w1')"),
            test_sql!("INSERT INTO edges VALUES ('e1', 'aa')"),
            test_sql!("INSERT INTO sync_scope_state (scope, last_seen_at_utc) VALUES ('s', 't')"),
        ] {
            sql.query().execute(&pool).await.unwrap();
        }
        start_run(&pool, &json!({}), &now()).await.unwrap();
        commit_run(&pool, "setup").await.unwrap();
        let commits_before = count(&pool, "dolt_log").await;
        pool.close().await;

        reset_store(&p).await.unwrap();
        let pool = open(&p, &[WIDGETS_DDL, EDGE]).await.unwrap();
        for table in ["widgets", "edges", "sync_scope_state", "sync_runs"] {
            assert_eq!(count(&pool, table).await, 0, "{table} emptied");
        }
        assert_eq!(
            count(&pool, "dolt_log").await,
            commits_before + 1,
            "the reset is one commit, and the reopen finds nothing to change"
        );
        let deleted: i64 =
            test_sql!("SELECT COUNT(*) FROM dolt_diff_widgets WHERE diff_type = 'removed'")
                .query_scalar()
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(deleted, 1, "the row reads as deleted, not as a table gone");
        let logged: i64 = test_sql!("SELECT COUNT(*) FROM dolt_at_sync_runs('HEAD~1')")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(logged, 1, "and it is still in history");
        pool.close().await;
    }

    /// A mirrored store holds tables named by whoever wrote the source
    /// file, so a reset must quote what it reads out of `sqlite_master`:
    /// unquoted, this name dropped `edges` on the writer.
    #[tokio::test]
    async fn a_reset_runs_no_table_name_as_sql() {
        let d = tempdir().unwrap();
        let p = d.path().join("entities.doltlite_db");
        const EDGE: &str =
            "CREATE TABLE IF NOT EXISTS edges (id TEXT PRIMARY KEY, blake3 TEXT NULL)";
        let pool = open(&p, &[WIDGETS_DDL, EDGE]).await.unwrap();
        assert!(
            has_dolt_extensions(&pool).await,
            "this build links doltlite"
        );
        for sql in [
            test_sql!(r#"CREATE TABLE "odd""; DROP TABLE ""edges" (id TEXT PRIMARY KEY)"#),
            test_sql!(r#"INSERT INTO "odd""; DROP TABLE ""edges" VALUES ('o1')"#),
            test_sql!("INSERT INTO edges VALUES ('e1', 'aa')"),
        ] {
            sql.query().execute(&pool).await.unwrap();
        }
        commit_run(&pool, "setup").await.unwrap();
        pool.close().await;

        reset_store(&p).await.unwrap();
        let pool = open(&p, &[WIDGETS_DDL, EDGE]).await.unwrap();
        assert_eq!(count(&pool, "edges").await, 0, "edges kept, and emptied");
        assert_eq!(count(&pool, r#"odd""; DROP TABLE ""edges"#).await, 0);
        pool.close().await;
    }

    /// The key columns of a mirrored table are named by the source file;
    /// `changed_keys` reads them back and must quote them.
    #[tokio::test]
    async fn changed_keys_quote_the_names_they_read() {
        let d = tempdir().unwrap();
        let p = d.path().join("entities.doltlite_db");
        let pool = open(&p, &[WIDGETS_DDL]).await.unwrap();
        assert!(
            has_dolt_extensions(&pool).await,
            "this build links doltlite"
        );
        test_sql!(r#"CREATE TABLE "odd t" ("my ""key" TEXT PRIMARY KEY, v TEXT)"#)
            .query()
            .execute(&pool)
            .await
            .unwrap();
        let from = commit_run(&pool, "empty").await.unwrap().unwrap();
        test_sql!(r#"INSERT INTO "odd t" VALUES ('k1', 'a')"#)
            .query()
            .execute(&pool)
            .await
            .unwrap();
        let to = commit_run(&pool, "one row").await.unwrap().unwrap();
        let got = changed_keys(&pool, "odd t", &from, &to).await.unwrap();
        assert_eq!(
            got,
            vec![ChangedKey {
                key: "k1".into(),
                change: RowChange::Added,
            }]
        );
        pool.close().await;
    }

    /// Render tells a row that left from one that moved by this: only a
    /// `removed` row is evidence that a document built from it is gone.
    #[tokio::test]
    async fn changed_keys_say_what_happened_to_each_row() {
        let d = tempdir().unwrap();
        let p = d.path().join("entities.doltlite_db");
        let pool = open(&p, &[WIDGETS_DDL]).await.unwrap();
        assert!(
            has_dolt_extensions(&pool).await,
            "this build links doltlite"
        );
        test_sql!("INSERT INTO widgets (id, name) VALUES ('w1', 'a'), ('w2', 'b')")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        let from = commit_run(&pool, "two widgets").await.unwrap().unwrap();
        for sql in [
            test_sql!("UPDATE widgets SET name = 'c' WHERE id = 'w1'"),
            test_sql!("DELETE FROM widgets WHERE id = 'w2'"),
            test_sql!("INSERT INTO widgets (id, name) VALUES ('w3', 'd')"),
        ] {
            sql.query().execute(&pool).await.unwrap();
        }
        let to = commit_run(&pool, "one of each").await.unwrap().unwrap();
        let mut got = changed_keys(&pool, "widgets", &from, &to).await.unwrap();
        got.sort_by(|a, b| a.key.cmp(&b.key));
        let change = |key: &str, change| ChangedKey {
            key: key.into(),
            change,
        };
        assert_eq!(
            got,
            vec![
                change("w1", RowChange::Modified),
                change("w2", RowChange::Removed),
                change("w3", RowChange::Added),
            ]
        );
        pool.close().await;
    }

    /// A reset store's tables read as emptied, and the keys `changed_keys`
    /// named their rows by are found at the commit before — an integer
    /// key and a composite one included, which a lookup by the key's
    /// text alone would miss.
    #[tokio::test]
    async fn an_emptied_table_finds_the_keys_it_held() {
        let d = tempdir().unwrap();
        let p = d.path().join("entities.doltlite_db");
        let pool = open(
            &p,
            &[
                "CREATE TABLE IF NOT EXISTS ints (n INTEGER PRIMARY KEY, v TEXT)",
                "CREATE TABLE IF NOT EXISTS pairs (a TEXT, b INTEGER, v TEXT, PRIMARY KEY (a, b))",
                "CREATE TABLE IF NOT EXISTS kept (id TEXT PRIMARY KEY)",
                "CREATE TABLE IF NOT EXISTS never (id TEXT PRIMARY KEY)",
            ],
        )
        .await
        .unwrap();
        assert!(
            has_dolt_extensions(&pool).await,
            "this build links doltlite"
        );
        for sql in [
            test_sql!("INSERT INTO ints (n, v) VALUES (7, 'x'), (12, 'y')"),
            test_sql!("INSERT INTO pairs (a, b, v) VALUES ('p', 3, 'x')"),
            test_sql!("INSERT INTO kept (id) VALUES ('k')"),
        ] {
            sql.query().execute(&pool).await.unwrap();
        }
        let from = Pin::at(commit_run(&pool, "rows").await.unwrap().unwrap()).unwrap();
        for sql in [
            test_sql!("DELETE FROM ints"),
            test_sql!("DELETE FROM pairs"),
        ] {
            sql.query().execute(&pool).await.unwrap();
        }
        let to = Pin::at(commit_run(&pool, "emptied").await.unwrap().unwrap()).unwrap();

        for (table, emptied) in [
            ("ints", true),
            ("pairs", true),
            ("kept", false),
            ("never", false),
        ] {
            assert_eq!(
                emptied_between(&pool, table, &from, &to).await.unwrap(),
                emptied,
                "{table}"
            );
        }
        for (table, missing) in [("ints", ["8", "007"]), ("pairs", ["p|4", "p"])] {
            let held: Vec<String> = changed_keys(&pool, table, from.commit(), to.commit())
                .await
                .unwrap()
                .into_iter()
                .map(|k| k.key)
                .collect();
            assert!(!held.is_empty(), "{table}");
            let lookup = KeyLookup::new(&pool, table, &from).await.unwrap();
            let mut keys: Vec<String> = missing.iter().map(|k| k.to_string()).collect();
            assert_eq!(lookup.first_held(&keys).await.unwrap(), None, "{table}");
            keys.extend(held.iter().cloned());
            assert_eq!(
                lookup.first_held(&keys).await.unwrap().as_ref(),
                held.first(),
                "{table}"
            );
            let at_the_pin = KeyLookup::new(&pool, table, &to).await.unwrap();
            assert_eq!(at_the_pin.first_held(&held).await.unwrap(), None);
        }
        pool.close().await;
    }

    async fn count(pool: &SqlitePool, table: &str) -> i64 {
        Sql::dynamic(test_sql_id!(), format!("SELECT COUNT(*) FROM \"{table}\""))
            .query_scalar()
            .fetch_one(pool)
            .await
            .unwrap()
    }

    /// A column the DDL no longer declares cannot be reached by ADD, so a
    /// raw store refuses the open: the error names the table and the
    /// column, and the file — the column, the row — is exactly as it was.
    /// A reset empties the table without needing the DDL, and the next
    /// open, finding nothing to lose, rebuilds it to the new shape.
    #[tokio::test]
    async fn a_removed_column_is_refused_untouched_and_gone_once_reset() {
        let d = tempdir().unwrap();
        let p = d.path().join("recreate.doltlite_db");
        {
            let pool = open(&p, &[STALE_WIDGETS_DDL]).await.unwrap();
            test_sql!("INSERT INTO widgets (id, legacy_col) VALUES ('w1', 'x')")
                .query()
                .execute(&pool)
                .await
                .unwrap();
            commit_run(&pool, "setup").await.unwrap();
            pool.close().await;
        }

        let err = match open(&p, &[WIDGETS_DDL]).await {
            Ok(pool) => {
                pool.close().await;
                panic!("a removed column must refuse the open");
            }
            Err(e) => e,
        };
        let brk = err
            .downcast_ref::<SchemaBreak>()
            .unwrap_or_else(|| panic!("a SchemaBreak, got {err:#}"));
        assert_eq!(brk.breaks.len(), 1);
        assert_eq!(brk.breaks[0].0, "widgets");
        assert!(
            brk.breaks[0].1.contains("unexpected: [legacy_col]"),
            "{}",
            brk.breaks[0].1
        );
        assert!(brk.to_string().contains("datalib-pipeline reset"));

        // Untouched: the column and the row are still there, and the
        // shape the DDL that wrote it declares still opens it.
        let pool = open(&p, &[STALE_WIDGETS_DDL]).await.unwrap();
        let v: String = test_sql!("SELECT legacy_col FROM widgets WHERE id = 'w1'")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(v, "x");
        pool.close().await;

        reset_store(&p).await.unwrap();
        let pool = open(&p, &[WIDGETS_DDL])
            .await
            .expect("an emptied table is rebuilt, not refused");
        let cols = table_columns(&pool, "widgets").await.unwrap();
        assert!(
            !cols.iter().any(|c| c.name == "legacy_col"),
            "legacy_col should be gone after drop+recreate"
        );
        let n: i64 = test_sql!("SELECT COUNT(*) FROM widgets")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 0);
        pool.close().await;
    }

    /// Rung 2: a store whose `sync_scope_state` kept a token and a time in
    /// one column opens with each in its own. A token is the row with no
    /// offset, as the one writer left it; a time keeps its offset.
    #[tokio::test]
    async fn the_shared_ladder_keeps_a_scope_token_apart_from_a_time() {
        let d = tempdir().unwrap();
        let p = d.path().join("raw.doltlite_db");
        {
            let pool = open(&p, &[]).await.unwrap();
            for sql in [
                test_sql!("DROP TABLE sync_scope_state"),
                test_sql!(
                    "CREATE TABLE sync_scope_state (scope TEXT PRIMARY KEY, \
                     last_seen_at_utc TEXT NOT NULL, tz_offset TEXT NULL)"
                ),
                test_sql!(
                    "INSERT INTO sync_scope_state VALUES \
                     ('jmap:A1:state:Email', 'state-7', NULL), \
                     ('garmin:shared_hash_repair:garmin_activity_files', 'done', NULL), \
                     ('slack:sweep:users', '2369-04-15T00:00:00.000000+02:00', '+02:00')"
                ),
                test_sql!(
                    "UPDATE _datalib_meta SET value = '1' WHERE key = 'shared_schema_version'"
                ),
            ] {
                sql.query().execute(&pool).await.unwrap();
            }
            commit_run(&pool, "an earlier build").await.unwrap();
            pool.close().await;
        }

        let pool = open(&p, &[]).await.expect("the rung carries the store");
        type Row = (String, Option<String>, Option<String>, Option<String>);
        let rows: Vec<Row> = test_sql!(
            "SELECT scope, token, last_seen_at_utc, tz_offset FROM sync_scope_state ORDER BY scope"
        )
        .query_as()
        .fetch_all(&pool)
        .await
        .unwrap();
        let owned = |s: &str| Some(s.to_string());
        assert_eq!(
            rows,
            [
                (
                    "garmin:shared_hash_repair:garmin_activity_files".to_string(),
                    owned("done"),
                    None,
                    None
                ),
                (
                    "jmap:A1:state:Email".to_string(),
                    owned("state-7"),
                    None,
                    None
                ),
                (
                    "slack:sweep:users".to_string(),
                    None,
                    owned("2369-04-15T00:00:00.000000+02:00"),
                    owned("+02:00")
                ),
            ]
        );
        assert_eq!(
            scope_token(&pool, "jmap:A1:state:Email")
                .await
                .unwrap()
                .as_deref(),
            Some("state-7")
        );
        assert_eq!(scope_token(&pool, "slack:sweep:users").await.unwrap(), None);
        let meta = datalib_store_meta::read(&pool).await.unwrap().unwrap();
        assert_eq!(
            meta.shared_schema_version,
            datalib_store_meta::ladder::top(SHARED_LADDER)
        );
        pool.close().await;
    }

    /// A row is one kind or the other: writing a token over a time clears
    /// the time, and the table refuses a row with both or neither.
    #[tokio::test]
    async fn a_scope_holds_a_token_or_a_time_never_both() {
        let d = tempdir().unwrap();
        let pool = open(&d.path().join("raw.doltlite_db"), &[]).await.unwrap();
        let at = datalib_time::parse_strict("2369-04-15T09:00:00+02:00").unwrap();
        upsert_scope_stamp(&pool, "s", &at).await.unwrap();
        upsert_scope_token(&pool, "s", "t-1").await.unwrap();
        let row: (Option<String>, Option<String>, Option<String>) =
            test_sql!("SELECT token, last_seen_at_utc, tz_offset FROM sync_scope_state")
                .query_as()
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(row, (Some("t-1".to_string()), None, None));
        for both_or_neither in [
            test_sql!(
                "INSERT INTO sync_scope_state VALUES ('x', 't', '2369-04-15T07:00:00+00:00', '+02:00')"
            ),
            test_sql!("INSERT INTO sync_scope_state VALUES ('y', NULL, NULL, NULL)"),
        ] {
            assert!(both_or_neither.query().execute(&pool).await.is_err());
        }
        pool.close().await;
    }

    /// A fetch with no error once bound four placeholders with three
    /// values: its sidecar held the offset as the attempt's time and no
    /// `tz_offset`. The attempt is the fetch, at one time and one offset.
    #[tokio::test]
    async fn a_clean_fetch_stamps_its_attempt_and_keeps_its_offset() {
        let d = tempdir().unwrap();
        let pool = open_test(&d.path().join("f.doltlite_db")).await;
        let now = datalib_time::parse_strict("2369-04-15T09:00:00+02:00").unwrap();
        let mut tx = pool.begin().await.unwrap();
        record_object_attempt(&mut tx, "widgets", "w1", None, &now)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let (fetched, attempted, offset): (Option<String>, Option<String>, Option<String>) =
            test_sql!(
                "SELECT fetched_at_utc, last_attempt_at_utc, tz_offset \
                 FROM widgets_bookkeeping WHERE id = 'w1'"
            )
            .query_as()
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            fetched.as_deref(),
            Some("2369-04-15T07:00:00.000000+00:00"),
            "a clean fetch is stamped fetched, at the run's now"
        );
        assert_eq!(attempted, fetched, "the attempt is the fetch");
        assert_eq!(offset.as_deref(), Some("+02:00"), "the run's offset");
        pool.close().await;
    }

    /// Rung 3: the sidecars a clean fetch left with its offset in
    /// `last_attempt_at_utc` get it back in `tz_offset`, and the fetch's
    /// time as the attempt's. A failed attempt's row, and a row that was
    /// never tried, stay as they were.
    #[tokio::test]
    async fn the_shared_ladder_puts_a_fetchs_offset_back() {
        let d = tempdir().unwrap();
        let p = d.path().join("raw.doltlite_db");
        {
            let pool = open_test(&p).await;
            for sql in [
                test_sql!(
                    "INSERT INTO widgets_bookkeeping \
                     (id, fetched_at_utc, attempt_count, last_attempt_at_utc, last_error, tz_offset) \
                     VALUES \
                     ('fetched', '2369-04-15T09:00:00.000000+00:00', 1, '+02:00', NULL, NULL), \
                     ('west', '2369-04-15T09:00:00.000000+00:00', 1, '-07:00', NULL, NULL), \
                     ('failed', NULL, 1, '2369-04-15T10:00:00.000000+00:00', 'HTTP 500', '+02:00'), \
                     ('stale', '2369-04-14T09:00:00.000000+00:00', 2, \
                      '2369-04-15T10:00:00.000000+00:00', 'HTTP 429', '+02:00'), \
                     ('untried', NULL, 0, NULL, NULL, NULL)"
                ),
                test_sql!(
                    "UPDATE _datalib_meta SET value = '2' WHERE key = 'shared_schema_version'"
                ),
            ] {
                sql.query().execute(&pool).await.unwrap();
            }
            commit_run(&pool, "an earlier build").await.unwrap();
            pool.close().await;
        }

        let pool = open_test(&p).await;
        type Row = (String, Option<String>, Option<String>, Option<String>);
        let rows: Vec<Row> = test_sql!(
            "SELECT id, fetched_at_utc, last_attempt_at_utc, tz_offset \
             FROM widgets_bookkeeping ORDER BY id"
        )
        .query_as()
        .fetch_all(&pool)
        .await
        .unwrap();
        let s = |v: &str| Some(v.to_string());
        let at9 = "2369-04-15T09:00:00.000000+00:00";
        let at10 = "2369-04-15T10:00:00.000000+00:00";
        assert_eq!(
            rows,
            [
                ("failed".into(), None, s(at10), s("+02:00")),
                ("fetched".into(), s(at9), s(at9), s("+02:00")),
                (
                    "stale".into(),
                    s("2369-04-14T09:00:00.000000+00:00"),
                    s(at10),
                    s("+02:00")
                ),
                ("untried".into(), None, None, None),
                ("west".into(), s(at9), s(at9), s("-07:00")),
            ]
        );
        let messages: Vec<String> = test_sql!("SELECT message FROM dolt_log()")
            .query_scalar()
            .fetch_all(&pool)
            .await
            .unwrap();
        assert!(
            messages
                .iter()
                .any(|m| m.starts_with("migrate shared v3: ")),
            "{messages:?}"
        );
        pool.close().await;
    }

    /// Rung 4: a record's problem written as `record:<table>:<id>` or
    /// `file:<scope>:<rel>` is keyed `<table>:<id>` with the id a fetch
    /// attempt mints for that key today; a listing's row stays.
    #[tokio::test]
    async fn the_shared_ladder_keys_a_records_problem_one_way() {
        let d = tempdir().unwrap();
        let p = d.path().join("raw.doltlite_db");
        {
            let pool = open_test(&p).await;
            problems_before_rung_7(&pool).await;
            for sql in [
                test_sql!(
                    "INSERT INTO problems (problem_uuid, source_id, stage, severity, outcome, \
                     reason, scope_kind, scope_key, sample, first_seen_at_utc, changed_at_utc) \
                     VALUES \
                     ('p1', '', 'fetch', 'error', 'dropped', 'fetch_failed', 'entity', \
                      'record:widgets:w9', 'HTTP 500', '2369-04-01', '2369-04-01'), \
                     ('p2', '', 'fetch', 'warning', 'dropped', 'undeserializable', 'entity', \
                      'file:tng/notes:Bridge.md', 'bad', '2369-04-01', '2369-04-01'), \
                     ('p4', '', 'fetch', 'warning', 'ok', 'not_found', 'entity', \
                      'widgets:held', 'gone', '2369-04-01', '2369-04-01'), \
                     ('p5', '', 'fetch', 'error', 'dropped', 'fetch_failed', 'entity', \
                      'listing:widgets', 'HTTP 500', '2369-04-01', '2369-04-01')"
                ),
                test_sql!(
                    "UPDATE _datalib_meta SET value = '3' WHERE key = 'shared_schema_version'"
                ),
            ] {
                sql.query().execute(&pool).await.unwrap();
            }
            commit_run(&pool, "an earlier build").await.unwrap();
            pool.close().await;
        }

        let pool = open_test(&p).await;
        let rows = || async {
            test_sql!("SELECT scope_key, problem_uuid FROM problems ORDER BY scope_key")
                .query_as::<(String, String)>()
                .fetch_all(&pool)
                .await
                .unwrap()
        };
        let migrated = rows().await;
        let keys: Vec<&str> = migrated.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            keys,
            [
                "ingested_files:tng/notes:Bridge.md",
                "listing:widgets",
                "widgets:held",
                "widgets:w9",
            ]
        );
        let now = datalib_time::parse_strict("2369-04-15T09:00:00+02:00").unwrap();
        let mut tx = pool.begin().await.unwrap();
        record_object_error(&mut tx, "widgets", "w9", "HTTP 500", &now)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let w9 = |rows: &[(String, String)]| {
            rows.iter()
                .filter(|(k, _)| k == "widgets:w9")
                .map(|(_, uuid)| uuid.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            w9(&rows().await),
            w9(&migrated),
            "the id a fetch mints today"
        );
        pool.close().await;
    }

    /// `problems` as it was before rung 7, when a render store kept one.
    const PROBLEMS_BEFORE_RUNG_7: &str = "CREATE TABLE problems (
        problem_uuid TEXT NOT NULL PRIMARY KEY, source_id TEXT NOT NULL,
        stage TEXT NOT NULL, severity TEXT NOT NULL, outcome TEXT NOT NULL,
        reason TEXT NOT NULL, scope_kind TEXT NOT NULL,
        scope_key TEXT NOT NULL, item_uuid TEXT, field TEXT,
        path TEXT, rule TEXT, sample TEXT NOT NULL,
        first_seen_at_utc TEXT NOT NULL, changed_at_utc TEXT NOT NULL,
        tz_offset TEXT, render_version INT, upstream_entity_kind TEXT,
        upstream_id TEXT, upstream_account TEXT)";

    /// Takes a store this build made back to `problems` as rung 6 left it.
    async fn problems_before_rung_7(pool: &SqlitePool) {
        test_sql!("DROP TABLE problems")
            .query()
            .execute(pool)
            .await
            .unwrap();
        Sql::ddl(test_sql_id!(), PROBLEMS_BEFORE_RUNG_7)
            .query()
            .execute(pool)
            .await
            .unwrap();
        test_sql!("UPDATE _datalib_meta SET value = '6' WHERE key = 'shared_schema_version'")
            .query()
            .execute(pool)
            .await
            .unwrap();
    }

    /// Rung 7 keeps what is wrong, under its own id and stamps, and drops
    /// what was never a problem. A render store's table is its owner's to
    /// file as nodes, by the stage.
    #[tokio::test]
    async fn rung_7_drops_the_findings_and_the_columns_nothing_reads() {
        let d = tempdir().unwrap();
        for rendered in [false, true] {
            let p = d.path().join(format!("{rendered}.doltlite_db"));
            let pool = open_test(&p).await;
            problems_before_rung_7(&pool).await;
            test_sql!(
                "INSERT INTO problems (problem_uuid, source_id, stage, severity, outcome, \
                 reason, scope_kind, scope_key, sample, first_seen_at_utc, changed_at_utc, \
                 upstream_id) VALUES \
                 ('p1', 'tng', 'fetch', 'error', 'dropped', 'fetch_failed', 'entity', \
                  'widgets:w1', 'HTTP 500', '2369-04-01', '2369-04-02', 'w1'), \
                 ('p2', 'tng', 'fetch', 'info', 'ok', 'noted', 'entity', \
                  'skipped:files', 'left out on purpose', '2369-04-01', '2369-04-01', NULL)"
            )
            .query()
            .execute(&pool)
            .await
            .unwrap();
            if rendered {
                test_sql!("CREATE TABLE render_cursor (source_id TEXT PRIMARY KEY)")
                    .query()
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            let mut conn = pool.acquire().await.unwrap();
            only_what_a_problem_is_read_for(&mut conn).await.unwrap();
            drop(conn);

            let kept = test_sql!(
                "SELECT problem_uuid || ' ' || first_seen_at_utc || ' ' || changed_at_utc \
                 || ' ' || coalesce(upstream_id, '-') FROM problems ORDER BY problem_uuid"
            )
            .query_scalar::<String>()
            .fetch_all(&pool)
            .await
            .unwrap();
            let p1 = "p1 2369-04-01 2369-04-02 w1".to_string();
            let p2 = "p2 2369-04-01 2369-04-01 -".to_string();
            let had_the_columns = column_exists(&pool, "problems", "stage").await.unwrap();
            assert_eq!(had_the_columns, rendered);
            assert_eq!(kept, if rendered { vec![p1, p2] } else { vec![p1] });
            pool.close().await;

            if !rendered {
                let pool = open_test(&p).await;
                let meta = datalib_store_meta::read(&pool).await.unwrap().unwrap();
                assert_eq!(meta.shared_schema_version, 7);
                pool.close().await;
            }
        }
    }

    /// A diff group compares two commits of a raw store, and one made
    /// before an upgrade holds the older shape. A copy rewound to it climbs
    /// this build's ladder on the next open, from that commit's rows.
    #[tokio::test]
    async fn a_copy_rewound_to_an_older_commit_climbs_the_ladder_from_it() {
        let d = tempdir().unwrap();
        let p = d.path().join("raw.doltlite_db");
        let older = {
            let pool = open_test(&p).await;
            problems_before_rung_7(&pool).await;
            for sql in [
                test_sql!(
                    "INSERT INTO problems (problem_uuid, source_id, stage, severity, outcome, \
                     reason, scope_kind, scope_key, sample, first_seen_at_utc, changed_at_utc) \
                     VALUES ('p1', '', 'fetch', 'error', 'dropped', 'fetch_failed', 'entity', \
                     'record:widgets:w9', 'HTTP 500', '2369-04-01', '2369-04-01')"
                ),
                test_sql!(
                    "UPDATE _datalib_meta SET value = '3' WHERE key = 'shared_schema_version'"
                ),
            ] {
                sql.query().execute(&pool).await.unwrap();
            }
            let older = commit_run(&pool, "an earlier build")
                .await
                .unwrap()
                .unwrap();
            pool.close().await;
            older
        };
        open_test(&p).await.close().await;
        let migrated = head_commit_at_path(&p).await.unwrap().unwrap();
        assert_ne!(migrated, older, "the open climbed the ladder");

        rewind_copy_to(&p, &older).await.unwrap();
        assert_eq!(head_commit_at_path(&p).await.unwrap().unwrap(), older);
        let pool = open_test(&p).await;
        let keys: Vec<String> = test_sql!("SELECT scope_key FROM problems")
            .query_scalar()
            .fetch_all(&pool)
            .await
            .unwrap();
        pool.close().await;
        assert_eq!(keys, ["widgets:w9"]);
        assert_ne!(head_commit_at_path(&p).await.unwrap().unwrap(), older);
    }

    /// A curated store holds none of the shared tables, so it is at 0 on
    /// the shared ladder, including one an older build stepped up it.
    #[tokio::test]
    async fn a_curated_store_records_no_shared_rung() {
        let d = tempdir().unwrap();
        let p = d.path().join("curated.doltlite_db");
        const DDL: &str = "CREATE TABLE IF NOT EXISTS t (k TEXT PRIMARY KEY)";
        let pool = open_curated(&p, &[DDL], StoreKind::Contacts, &[])
            .await
            .unwrap();
        let meta = datalib_store_meta::read(&pool).await.unwrap().unwrap();
        assert_eq!(meta.shared_schema_version, 0, "a new store");
        test_sql!("UPDATE _datalib_meta SET value = '5' WHERE key = 'shared_schema_version'")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        commit_run(&pool, "as an older build left it")
            .await
            .unwrap();
        pool.close().await;

        let pool = open_curated(&p, &[DDL], StoreKind::Contacts, &[])
            .await
            .unwrap();
        let meta = datalib_store_meta::read(&pool).await.unwrap().unwrap();
        assert_eq!(
            meta.shared_schema_version, 0,
            "a store an older build opened"
        );
        assert_eq!(meta.shape(), curated_shape(&[DDL], &[]));
        pool.close().await;
    }

    /// A store from before the shared ladder holds `problems` with
    /// `last_seen_at_utc`. Without the rung a raw store would refuse to
    /// open and a render store would rebuild the table empty; with it,
    /// both keep their rows under `changed_at_utc` and record the rung.
    #[tokio::test]
    async fn the_shared_ladder_carries_problems_across_its_rename() {
        let old_ddl = PROBLEMS_BEFORE_RUNG_7.replace("changed_at_utc", "last_seen_at_utc");
        let d = tempdir().unwrap();
        for (name, kind) in [("raw", StoreKind::Raw), ("render", StoreKind::Render)] {
            let p = d.path().join(format!("{name}.doltlite_db"));
            {
                let pool = open_curated(&p, &[old_ddl.as_str()], kind, &[])
                    .await
                    .unwrap();
                test_sql!(
                    "INSERT INTO problems (problem_uuid, source_id, stage, severity, outcome, \
                     reason, scope_kind, scope_key, sample, first_seen_at_utc, last_seen_at_utc) \
                     VALUES ('p1', 'tng', 'fetch', 'warning', 'ok', 'not_found', 'entity', \
                     'media_blobs:a#b.mp4', 'gone', '2364-04-01T00:00:00Z', \
                     '2364-04-02T00:00:00Z')"
                )
                .query()
                .execute(&pool)
                .await
                .unwrap();
                // A build before the shared ladder recorded no position on it.
                test_sql!("DELETE FROM _datalib_meta WHERE key = 'shared_schema_version'")
                    .query()
                    .execute(&pool)
                    .await
                    .unwrap();
                commit_run(&pool, "rows").await.unwrap();
                pool.close().await;
            }

            let pool = match kind {
                StoreKind::Raw => open(&p, &[]).await,
                _ => open_derived(&p, &[PROBLEMS_DDL], kind).await,
            }
            .unwrap_or_else(|e| panic!("{name}: {e:#}"));
            let changed: String =
                test_sql!("SELECT changed_at_utc FROM problems WHERE problem_uuid = 'p1'")
                    .query_scalar()
                    .fetch_one(&pool)
                    .await
                    .unwrap_or_else(|e| panic!("{name}: {e:#}"));
            assert_eq!(changed, "2364-04-02T00:00:00Z", "{name}");
            let meta = datalib_store_meta::read(&pool).await.unwrap().unwrap();
            assert_eq!(
                meta.shared_schema_version,
                datalib_store_meta::ladder::top(SHARED_LADDER),
                "{name}"
            );
            let messages: Vec<String> = test_sql!("SELECT message FROM dolt_log()")
                .query_scalar()
                .fetch_all(&pool)
                .await
                .unwrap();
            assert!(
                messages.iter().any(|m| {
                    m.starts_with(
                        "migrate shared v1: problems.last_seen_at_utc becomes changed_at_utc",
                    )
                }),
                "{name}: {messages:?}"
            );
            pool.close().await;
        }
    }

    /// A record table renamed by a rung keeps its rows, its sidecar's and
    /// its problems, each problem under the key and id a fetch of the
    /// renamed table mints, so a new failure lands on the same row.
    #[tokio::test]
    async fn a_renamed_record_table_keeps_its_sidecar_and_problems() {
        let d = tempdir().unwrap();
        let p = d.path().join("raw.doltlite_db");
        let pool = open_test(&p).await;
        for sql in [
            test_sql!(
                "INSERT INTO widgets_bookkeeping (id, fetched_at_utc, attempt_count) \
                 VALUES ('w1', '2369-04-14T09:00:00+00:00', 1)"
            ),
            test_sql!(
                "INSERT INTO problems (problem_uuid, source_id, severity, reason, scope_kind, scope_key, sample, first_seen_at_utc, changed_at_utc) \
                 VALUES \
                 ('p1', '', 'error', 'fetch_failed', 'entity', \
                  'widgets:w1', 'HTTP 500', '2369-04-01', '2369-04-01'), \
                 ('p2', '', 'error', 'fetch_failed', 'entity', \
                  'listing:widgets', 'HTTP 500', '2369-04-01', '2369-04-01')"
            ),
        ] {
            sql.query().execute(&pool).await.unwrap();
        }
        let mut conn = pool.acquire().await.unwrap();
        rename_record_table(&mut conn, "widgets", "gizmos")
            .await
            .unwrap();
        rename_record_table(&mut conn, "widgets", "gizmos")
            .await
            .unwrap();
        drop(conn);
        for (table, there) in [
            ("widgets", false),
            ("widgets_bookkeeping", false),
            ("gizmos", true),
            ("gizmos_bookkeeping", true),
        ] {
            assert_eq!(table_exists(&pool, table).await.unwrap(), there, "{table}");
        }
        let now = datalib_time::parse_strict("2369-04-15T09:00:00+02:00").unwrap();
        let mut tx = pool.begin().await.unwrap();
        record_object_error(&mut tx, "gizmos", "w1", "HTTP 500", &now)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let keys: Vec<String> = test_sql!("SELECT scope_key FROM problems ORDER BY scope_key")
            .query_scalar()
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(keys, ["gizmos:w1", "listing:widgets"]);
        pool.close().await;
    }

    /// A blob edge table an older build made, its columns named by its
    /// source, comes out of the shared ladder as `(owner_id, name)` with
    /// its rows and this build's indexes; a table without the hash check
    /// keeps its names.
    #[tokio::test]
    async fn the_shared_ladder_names_every_edge_tables_owner_and_name() {
        const OLD: [&str; 6] = [
            "CREATE TABLE IF NOT EXISTS slack_attachments (id TEXT PRIMARY KEY, \
             message_uuid TEXT NOT NULL, file_id TEXT NOT NULL, blake3 TEXT NULL, \
             CHECK (blake3 IS NULL OR length(blake3) = 64))",
            "CREATE INDEX IF NOT EXISTS slack_attachments_by_message_uuid \
             ON slack_attachments(message_uuid)",
            "CREATE INDEX IF NOT EXISTS slack_attachments_by_file_id \
             ON slack_attachments(file_id, blake3)",
            // The owner was already `owner_id` (Facebook's), and the table
            // has no index on it.
            "CREATE TABLE IF NOT EXISTS media_blobs (id TEXT PRIMARY KEY, \
             owner_id TEXT NOT NULL, uri TEXT NOT NULL, blake3 TEXT NULL, \
             CHECK (blake3 IS NULL OR length(blake3) = 64))",
            "CREATE INDEX IF NOT EXISTS media_blobs_by_uri ON media_blobs(uri, blake3)",
            "CREATE TABLE IF NOT EXISTS kinds (id TEXT PRIMARY KEY, \
             activity_id TEXT NOT NULL, file_kind TEXT NOT NULL, blake3 TEXT NULL)",
        ];
        let new = OLD.map(|ddl| {
            ddl.replace("message_uuid", "owner_id")
                .replace("file_id", "name")
                .replace("uri", "name")
        });
        let new: Vec<&str> = new.iter().map(String::as_str).collect();
        let d = tempdir().unwrap();
        let p = d.path().join("raw.doltlite_db");
        {
            let pool = open(&p, &OLD).await.unwrap();
            for row in [
                test_sql!("INSERT INTO slack_attachments VALUES ('m1#F1', 'm1', 'F1', NULL)"),
                test_sql!("INSERT INTO media_blobs VALUES ('p1#a.jpg', 'p1', 'a.jpg', NULL)"),
                test_sql!("INSERT INTO kinds VALUES ('a1#fit', 'a1', 'fit', NULL)"),
                test_sql!(
                    "UPDATE _datalib_meta SET value = '4' WHERE key = 'shared_schema_version'"
                ),
            ] {
                row.query().execute(&pool).await.unwrap();
            }
            commit_run(&pool, "rows").await.unwrap();
            pool.close().await;
        }

        let pool = open(&p, &new).await.unwrap();
        let rows: Vec<(String, String)> = test_sql!(
            "SELECT owner_id, name FROM slack_attachments \
             UNION ALL SELECT owner_id, name FROM media_blobs"
        )
        .query_as()
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            rows,
            [("m1".into(), "F1".into()), ("p1".into(), "a.jpg".into())]
        );
        let indexes: Vec<String> = test_sql!(
            "SELECT name FROM sqlite_master WHERE type = 'index' \
             AND sql IS NOT NULL AND tbl_name IN ('slack_attachments', 'media_blobs') ORDER BY name"
        )
        .query_scalar()
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            indexes,
            [
                "media_blobs_by_name",
                "slack_attachments_by_name",
                "slack_attachments_by_owner_id"
            ]
        );
        let kept: String = test_sql!("SELECT file_kind FROM kinds")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(kept, "fit", "a table with no hash check is no edge");
        pool.close().await;
    }

    /// Shared rung 6: a store's `read_marks` takes the CHECK that a mark
    /// is `read_through` or `read`. A mark with both keeps
    /// `read_through`, one with neither goes, and the rest are kept.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_shared_ladder_gives_read_marks_one_kind_of_mark() {
        let declared = crate::read_marks::ReadMarkRow::ddl();
        assert!(declared.contains("CHECK ((read_through IS NULL) <> (read IS NULL))"));
        let old = "CREATE TABLE IF NOT EXISTS read_marks (id TEXT PRIMARY KEY, \
                   read_through TEXT, read INTEGER, muted INTEGER)";
        let d = tempdir().unwrap();
        let p = d.path().join("raw.doltlite_db");
        {
            let pool = open(&p, &[old]).await.unwrap();
            for row in [
                test_sql!("INSERT INTO read_marks VALUES ('through', '5.0', NULL, NULL)"),
                test_sql!("INSERT INTO read_marks VALUES ('read', NULL, 1, 0)"),
                test_sql!("INSERT INTO read_marks VALUES ('neither', NULL, NULL, 1)"),
                test_sql!("INSERT INTO read_marks VALUES ('both', '7.0', 0, NULL)"),
                test_sql!(
                    "UPDATE _datalib_meta SET value = '5' WHERE key = 'shared_schema_version'"
                ),
            ] {
                row.query().execute(&pool).await.unwrap();
            }
            commit_run(&pool, "rows").await.unwrap();
            pool.close().await;
        }

        let pool = open(&p, &[declared.as_str()]).await.unwrap();
        type Mark = (String, Option<String>, Option<i64>, Option<i64>);
        let rows: Vec<Mark> =
            test_sql!("SELECT id, read_through, read, muted FROM read_marks ORDER BY id")
                .query_as()
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(
            rows,
            [
                ("both".into(), Some("7.0".into()), None, None),
                ("read".into(), None, Some(1), Some(0)),
                ("through".into(), Some("5.0".into()), None, None),
            ]
        );
        let refused = test_sql!("INSERT INTO read_marks VALUES ('neither', NULL, NULL, 1)")
            .query()
            .execute(&pool)
            .await;
        assert!(refused.is_err(), "the CHECK holds: {refused:?}");
        pool.close().await;
    }

    /// A rename the reconcile would refuse goes through when the owner
    /// declares it as a rung: the rung runs against the old shape, the
    /// rows survive, the store records the version and the commit, the
    /// DDL then matches, and a second open runs nothing. A store already
    /// above the ladder's top is refused — a newer build migrated it.
    #[tokio::test]
    async fn a_ladder_carries_a_store_across_a_rename() {
        let d = tempdir().unwrap();
        let p = d.path().join("ladder.doltlite_db");
        const V0: &str = "CREATE TABLE IF NOT EXISTS t (id TEXT PRIMARY KEY, n TEXT)";
        const V1: &str = "CREATE TABLE IF NOT EXISTS t (id TEXT PRIMARY KEY, m TEXT)";
        const LADDER: &[Migration] = &[Migration {
            version: 1,
            name: "t.n becomes t.m",
            apply: |c| {
                Box::pin(async move {
                    test_sql!("ALTER TABLE t RENAME COLUMN n TO m")
                        .query()
                        .execute(&mut *c)
                        .await?;
                    Ok(())
                })
            },
        }];
        {
            let pool = open(&p, &[V0]).await.unwrap();
            test_sql!("INSERT INTO t VALUES ('a', 'kept')")
                .query()
                .execute(&pool)
                .await
                .unwrap();
            commit_run(&pool, "rows").await.unwrap();
            pool.close().await;
        }

        let pool = open_migrating(&p, &[V1], LADDER)
            .await
            .expect("the rung carries it");
        let m: String = test_sql!("SELECT m FROM t WHERE id = 'a'")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(m, "kept");
        let meta = datalib_store_meta::read(&pool).await.unwrap().unwrap();
        assert_eq!(meta.schema_version, 1);
        let messages: Vec<String> = test_sql!("SELECT message FROM dolt_log()")
            .query_scalar()
            .fetch_all(&pool)
            .await
            .unwrap();
        assert!(
            messages
                .iter()
                .any(|m| m.starts_with("migrate v1: t.n becomes t.m")),
            "{messages:?}"
        );
        let commits = messages.len();
        pool.close().await;

        // Again: nothing pending, nothing committed.
        let pool = open_migrating(&p, &[V1], LADDER).await.unwrap();
        let again: i64 = test_sql!("SELECT COUNT(*) FROM dolt_log()")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(again as usize, commits);
        pool.close().await;

        // A build whose ladder is shorter than the store's version.
        let err = match open(&p, &[V1]).await {
            Ok(pool) => {
                pool.close().await;
                panic!("a store above the ladder must refuse");
            }
            Err(e) => e,
        };
        assert!(
            err.downcast_ref::<datalib_store_meta::ladder::AheadOfLadder>()
                .is_some(),
            "{err:#}"
        );

        // A reset store keeps its version: no rung is left to run.
        reset_store(&p).await.unwrap();
        let pool = open_migrating(&p, &[V1], LADDER)
            .await
            .expect("a reset store opens");
        let meta = datalib_store_meta::read(&pool).await.unwrap().unwrap();
        assert_eq!(meta.schema_version, 1);
        pool.close().await;
    }

    /// Every non-additive change to a table with rows refuses, and the
    /// message says which: a changed type, a `NOT NULL` added, a key
    /// moved, a column that needs a value existing rows do not have.
    #[tokio::test]
    async fn every_non_additive_change_is_refused_by_name() {
        let d = tempdir().unwrap();
        let cases: &[(&str, &str, &str)] = &[
            (
                "type",
                "CREATE TABLE IF NOT EXISTS t (id TEXT PRIMARY KEY, n TEXT)",
                "CREATE TABLE IF NOT EXISTS t (id TEXT PRIMARY KEY, n INTEGER)",
            ),
            (
                "not_null",
                "CREATE TABLE IF NOT EXISTS t (id TEXT PRIMARY KEY, n TEXT)",
                "CREATE TABLE IF NOT EXISTS t (id TEXT PRIMARY KEY, n TEXT NOT NULL)",
            ),
            (
                "pk",
                "CREATE TABLE IF NOT EXISTS t (id TEXT PRIMARY KEY, n TEXT)",
                "CREATE TABLE IF NOT EXISTS t (id TEXT, n TEXT, PRIMARY KEY (id, n))",
            ),
            (
                "default",
                "CREATE TABLE IF NOT EXISTS t (id TEXT PRIMARY KEY, n INTEGER DEFAULT 0)",
                "CREATE TABLE IF NOT EXISTS t (id TEXT PRIMARY KEY, n INTEGER DEFAULT 1)",
            ),
            (
                "rename",
                "CREATE TABLE IF NOT EXISTS t (id TEXT PRIMARY KEY, n TEXT)",
                "CREATE TABLE IF NOT EXISTS t (id TEXT PRIMARY KEY, m TEXT)",
            ),
            (
                "not_null_no_default",
                "CREATE TABLE IF NOT EXISTS t (id TEXT PRIMARY KEY)",
                "CREATE TABLE IF NOT EXISTS t (id TEXT PRIMARY KEY, n TEXT NOT NULL)",
            ),
        ];
        for (name, before, after) in cases {
            let p = d.path().join(format!("{name}.doltlite_db"));
            let pool = open(&p, &[before]).await.unwrap();
            test_sql!("INSERT INTO t (id) VALUES ('x')")
                .query()
                .execute(&pool)
                .await
                .unwrap();
            commit_run(&pool, "setup").await.unwrap();
            pool.close().await;
            match open(&p, &[after]).await {
                Ok(pool) => {
                    pool.close().await;
                    panic!("{name}: must refuse");
                }
                Err(e) => {
                    let brk = e
                        .downcast_ref::<SchemaBreak>()
                        .unwrap_or_else(|| panic!("{name}: a SchemaBreak, got {e:#}"));
                    assert_eq!(brk.breaks[0].0, "t", "{name}");
                    assert!(brk.breaks[0].1.contains('n'), "{name}: {}", brk.breaks[0].1);
                }
            }
        }
    }

    /// A declared type that changes no stored value (`VARCHAR(16)` to
    /// `TEXT`, `TEXT` to `BLOB`) is reached by copying the rows: every
    /// row is kept, with its value's storage class, under the declared
    /// types, with its index, and the copy changes no row in the diff.
    #[tokio::test]
    async fn a_retype_that_changes_no_value_copies_every_row() {
        let d = tempdir().unwrap();
        let p = d.path().join("retype.doltlite_db");
        const BEFORE: &str =
            "CREATE TABLE IF NOT EXISTS t (id TEXT PRIMARY KEY, stage VARCHAR(16) NOT NULL, \
             payload TEXT NULL, n INT NULL)";
        const AFTER: &str =
            "CREATE TABLE IF NOT EXISTS t (id TEXT PRIMARY KEY, stage TEXT NOT NULL, \
             payload BLOB NULL, n INTEGER NULL, note TEXT NULL)";
        const INDEX: &str = "CREATE INDEX IF NOT EXISTS t_by_stage ON t(stage)";
        {
            let pool = open(&p, &[BEFORE, INDEX]).await.unwrap();
            test_sql!(
                "INSERT INTO t (id, stage, payload, n) VALUES \
                 ('a', 'render', jsonb('{\"k\":1}'), 7), ('b', 'download', NULL, NULL)"
            )
            .query()
            .execute(&pool)
            .await
            .unwrap();
            commit_run(&pool, "setup").await.unwrap();
            pool.close().await;
        }
        let pool = open(&p, &[AFTER, INDEX]).await.expect("a retype is copied");
        let rows: Vec<(String, String, Option<String>, Option<i64>)> = test_sql!(
            "SELECT id, stage, typeof(payload), n FROM t INDEXED BY t_by_stage \
             WHERE stage > '' ORDER BY id"
        )
        .query_as()
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            rows,
            vec![
                ("a".into(), "render".into(), Some("blob".into()), Some(7)),
                ("b".into(), "download".into(), Some("null".into()), None),
            ]
        );
        let types: Vec<String> = test_sql!("SELECT type FROM pragma_table_info('t') ORDER BY cid")
            .query_scalar()
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(types, ["TEXT", "TEXT", "BLOB", "INTEGER", "TEXT"]);
        let changes: i64 = test_sql!("SELECT COUNT(*) FROM dolt_diff_t")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            changes, 2,
            "the two inserts, and no row changed by the copy"
        );
        pool.close().await;
    }

    /// The additive changes an existing store absorbs without a refusal
    /// and without losing a row: a nullable column, one with a default,
    /// and a VIRTUAL generated column — the shape the docs recommend for
    /// a field derivable from the payload.
    #[tokio::test]
    async fn additive_changes_are_added_in_place() {
        let d = tempdir().unwrap();
        let p = d.path().join("add.doltlite_db");
        const BEFORE: &str = "CREATE TABLE IF NOT EXISTS t (id TEXT PRIMARY KEY, payload TEXT)";
        const AFTER: &str = "CREATE TABLE IF NOT EXISTS t (
            id TEXT PRIMARY KEY,
            payload TEXT,
            note TEXT NULL,
            n INTEGER NOT NULL DEFAULT 0,
            kind TEXT GENERATED ALWAYS AS (json_extract(payload, '$.kind')) VIRTUAL
        )";
        {
            let pool = open(&p, &[BEFORE]).await.unwrap();
            test_sql!("INSERT INTO t (id, payload) VALUES ('a', '{\"kind\":\"x\"}')")
                .query()
                .execute(&pool)
                .await
                .unwrap();
            commit_run(&pool, "setup").await.unwrap();
            pool.close().await;
        }
        let pool = open(&p, &[AFTER]).await.expect("additive");
        let (n, kind): (i64, String) = test_sql!("SELECT n, kind FROM t WHERE id = 'a'")
            .query_as()
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            (n, kind.as_str()),
            (0, "x"),
            "the row is kept and the new columns read"
        );
        // And the second open finds nothing to do: the shapes agree.
        pool.close().await;
        let pool = open(&p, &[AFTER]).await.unwrap();
        let before: i64 = test_sql!("SELECT COUNT(*) FROM dolt_log()")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
        pool.close().await;
        let pool = open(&p, &[AFTER]).await.unwrap();
        let after: i64 = test_sql!("SELECT COUNT(*) FROM dolt_log()")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(after, before, "an unchanged shape commits nothing");
        pool.close().await;
    }

    /// A table that appears in a store that already had others is as
    /// empty as a recreated one, so the cursors go; a store whose every
    /// table is new is a first open and has none to lose.
    #[tokio::test]
    async fn a_new_table_clears_the_stores_cursors() {
        let d = tempdir().unwrap();
        let p = d.path().join("new_table.doltlite_db");
        store_with_cursors(&p, &[WIDGETS_DDL]).await;

        const GADGETS: &str = "CREATE TABLE IF NOT EXISTS gadgets (id TEXT PRIMARY KEY)";
        let pool = open(&p, &[WIDGETS_DDL, GADGETS]).await.unwrap();
        let rows: i64 = test_sql!("SELECT COUNT(*) FROM widgets")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 1, "the table that was there keeps its row");
        assert_eq!(
            cursor_counts(&pool).await,
            (0, 0),
            "a new, empty table is one the cursors would skip past"
        );
        pool.close().await;
    }

    /// How many cleared-cursor warnings `doltlite_raw` writes while `f`
    /// runs, on this thread (the test runtime's only one). Only those: the
    /// lock-wait warning fires on a busy CI runner between two opens, and
    /// counting it made this a flake.
    async fn warnings_during<F: std::future::Future>(f: F) -> (F::Output, usize) {
        use tracing_subscriber::layer::SubscriberExt;
        struct Count(std::sync::Arc<std::sync::atomic::AtomicUsize>);
        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Count {
            fn on_event(
                &self,
                event: &tracing::Event<'_>,
                _: tracing_subscriber::layer::Context<'_, S>,
            ) {
                let m = event.metadata();
                if *m.level() == tracing::Level::WARN
                    && m.target() == "datalib_etl::doltlite_raw"
                    && m.fields().field("cursors_cleared").is_some()
                {
                    self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            }
        }
        let n = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let _default =
            tracing::subscriber::set_default(tracing_subscriber::registry().with(Count(n.clone())));
        let out = f.await;
        (out, n.load(std::sync::atomic::Ordering::SeqCst))
    }

    /// Every render store in a demo root warned "the cursors were
    /// cleared" when a build added two tables, though render stores keep
    /// no cursors and none were cleared: a warning that cried wolf on
    /// every source after every upgrade.
    #[tokio::test]
    async fn a_new_table_in_a_store_with_no_cursors_warns_of_nothing() {
        let d = tempdir().unwrap();
        let p = d.path().join("no_cursors.doltlite_db");
        open(&p, &[WIDGETS_DDL]).await.unwrap().close().await;

        const GADGETS: &str = "CREATE TABLE IF NOT EXISTS gadgets (id TEXT PRIMARY KEY)";
        let (pool, warnings) = warnings_during(open(&p, &[WIDGETS_DDL, GADGETS])).await;
        pool.unwrap().close().await;
        assert_eq!(warnings, 0, "nothing was cleared, so nothing to warn of");
    }

    #[tokio::test]
    async fn clearing_cursors_is_a_warning() {
        let d = tempdir().unwrap();
        let p = d.path().join("cleared.doltlite_db");
        store_with_cursors(&p, &[WIDGETS_DDL]).await;

        const GADGETS: &str = "CREATE TABLE IF NOT EXISTS gadgets (id TEXT PRIMARY KEY)";
        let (pool, warnings) = warnings_during(open(&p, &[WIDGETS_DDL, GADGETS])).await;
        pool.unwrap().close().await;
        assert_eq!(warnings, 1);
    }

    /// `column_clause` hands back a column's definition as the DDL wrote
    /// it, whatever punctuation the other columns carry.
    #[test]
    fn column_clause_reads_a_definition_out_of_the_ddl() {
        const DDL: &str = "CREATE TABLE IF NOT EXISTS t (
            id TEXT PRIMARY KEY,
            n INTEGER NOT NULL DEFAULT 0,
            note TEXT DEFAULT 'a, b (c)',
            kind TEXT GENERATED ALWAYS AS (json_extract(payload, '$.kind')) VIRTUAL,
            UNIQUE (id, n)
        )";
        assert_eq!(
            column_clause(DDL, "n").as_deref(),
            Some("n INTEGER NOT NULL DEFAULT 0")
        );
        assert_eq!(
            column_clause(DDL, "note").as_deref(),
            Some("note TEXT DEFAULT 'a, b (c)'")
        );
        assert_eq!(
            column_clause(DDL, "kind").as_deref(),
            Some("kind TEXT GENERATED ALWAYS AS (json_extract(payload, '$.kind')) VIRTUAL")
        );
        assert_eq!(column_clause(DDL, "missing"), None);
    }

    const STALE_WIDGETS_DDL: &str = "CREATE TABLE IF NOT EXISTS widgets (
            id TEXT PRIMARY KEY,
            name TEXT NULL,
            payload TEXT NULL,
            legacy_col TEXT NULL
        )";

    /// A store with every kind of resume cursor a provider keeps: a scope
    /// cursor, the scope's config record, and a file checkpoint.
    async fn store_with_cursors(p: &Path, ddl: &[&str]) {
        let pool = open(p, ddl).await.unwrap();
        // The file checkpoint's table, which `datalib_etl_files` creates;
        // only its name and a row in it matter here.
        test_sql!(
            "CREATE TABLE ingested_files (scope TEXT, rel_path TEXT, blake3 TEXT, \
             size_bytes INTEGER, last_finished_at_utc TEXT, PRIMARY KEY (scope, rel_path))"
        )
        .query()
        .execute(&pool)
        .await
        .unwrap();
        test_sql!("INSERT INTO widgets (id, name) VALUES ('w1', 'gadget')")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        let at = datalib_time::parse_strict("2026-09-18T10:00:00+00:00").unwrap();
        upsert_scope_stamp(&pool, "widgets/walk", &at)
            .await
            .unwrap();
        test_sql!("INSERT INTO ingested_files (scope, rel_path, blake3, size_bytes, last_finished_at_utc) \
             VALUES ('widgets/files', 'a.json', 'aa', 1, '2026-09-18T10:00:00+00:00')").query()
        .execute(&pool)
        .await
        .unwrap();
        commit_run(&pool, "setup").await.unwrap();
        pool.close().await;
    }

    async fn cursor_counts(pool: &SqlitePool) -> (i64, i64) {
        let n = |sql: &'static str| async move {
            Sql::dynamic(test_sql_id!(), sql)
                .query_scalar::<i64>()
                .fetch_one(pool)
                .await
                .unwrap()
        };
        (
            n("SELECT COUNT(*) FROM sync_scope_state").await,
            n("SELECT COUNT(*) FROM ingested_files").await,
        )
    }

    /// A recreated table is empty, and a cursor that survived it would
    /// let the next run resume past rows the table no longer has: the
    /// store then stays empty until upstream changes, with nothing saying
    /// why. Recreating clears every cursor in the store.
    #[tokio::test]
    async fn a_recreate_clears_the_stores_cursors() {
        let d = tempdir().unwrap();
        let p = d.path().join("recreate_cursors.doltlite_db");
        store_with_cursors(&p, &[STALE_WIDGETS_DDL]).await;

        let pool = open_with(&p, &[WIDGETS_DDL], OnSchemaBreak::Rebuild)
            .await
            .unwrap();
        let rows: i64 = test_sql!("SELECT COUNT(*) FROM widgets")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 0, "the column removal recreated the table");
        assert_eq!(
            cursor_counts(&pool).await,
            (0, 0),
            "every cursor must go with the rows it pointed past"
        );
        pool.close().await;
    }

    /// The other reconcile path, pinned so the two cannot drift: an added
    /// column keeps the rows, so it keeps the cursors too.
    #[tokio::test]
    async fn an_added_column_keeps_the_stores_cursors() {
        let d = tempdir().unwrap();
        let p = d.path().join("add_keeps_cursors.doltlite_db");
        store_with_cursors(&p, &[WIDGETS_DDL]).await;

        let pool = open(&p, &[STALE_WIDGETS_DDL]).await.unwrap();
        let rows: i64 = test_sql!("SELECT COUNT(*) FROM widgets")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 1, "ADD COLUMN keeps the row");
        assert_eq!(cursor_counts(&pool).await, (1, 1));
        pool.close().await;
    }

    /// A store from a build that still declared `sync_scope_config`
    /// kept it as an orphan beside the source's tables, which a mirror
    /// and the history view would read as the source's own.
    #[tokio::test]
    async fn a_retired_shared_table_is_dropped_on_open() {
        let d = tempdir().unwrap();
        let p = d.path().join("retired.doltlite_db");
        let pool = open(&p, &[WIDGETS_DDL]).await.unwrap();
        test_sql!(
            "CREATE TABLE sync_scope_config (scope TEXT PRIMARY KEY, config TEXT NOT NULL, \
             updated_at_utc TEXT NOT NULL, tz_offset TEXT NULL)"
        )
        .query()
        .execute(&pool)
        .await
        .unwrap();
        test_sql!(
            "INSERT INTO sync_scope_config VALUES ('widgets', '{}', '2026-09-18T10:00:00Z', NULL)"
        )
        .query()
        .execute(&pool)
        .await
        .unwrap();
        commit_run(&pool, "an older build").await.unwrap();
        pool.close().await;

        let pool = open(&p, &[WIDGETS_DDL]).await.unwrap();
        let left: i64 = test_sql!("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'sync_scope_config'").query_scalar()
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(left, 0);
        pool.close().await;
    }

    #[tokio::test]
    async fn open_creates_tables_idempotently() {
        let d = tempdir().unwrap();
        let p = d.path().join("x.doltlite_db");
        open_test(&p).await.close().await;
        // Re-opening doesn't error, and the shared tables exist.
        let pool = open_test(&p).await;
        test_sql!("SELECT COUNT(*) FROM sync_runs")
            .query()
            .fetch_one(&pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn db_path_for_places_db_inside_dir() {
        let p = Path::new("/tmp/raw/whatever");
        assert_eq!(
            db_path_for(p),
            PathBuf::from("/tmp/raw/whatever/entities.doltlite_db")
        );
        let q = Path::new("/tmp/raw/whatever/entities.doltlite_db");
        assert_eq!(db_path_for(q), q);
    }

    /// `commit_run` returns `Ok(None)` rather than failing on stock
    /// libsqlite3, and under bazel exercises the real path: a real hash, in
    /// `dolt_log`, with the message we passed.
    ///
    /// Prints which libsqlite3 is linked, to catch "we thought we were on
    /// doltlite" builds.
    #[tokio::test]
    async fn diagnostic_print_sqlite_identity() {
        let d = tempdir().unwrap();
        let pool = open_test(&d.path().join("probe.doltlite_db")).await;
        let ver: String = test_sql!("SELECT sqlite_version()")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
        let src: String = test_sql!("SELECT sqlite_source_id()")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
        let scalar_count: i64 =
            test_sql!("SELECT count(*) FROM pragma_function_list WHERE name LIKE 'dolt_%'")
                .query_scalar()
                .fetch_one(&pool)
                .await
                .unwrap();
        // Also call `dolt_commit` directly — eponymous functions don't always
        // appear in pragma_function_list.
        let direct_call = test_sql!("SELECT dolt_commit('-Am', 'probe')")
            .query()
            .execute(&pool)
            .await;
        eprintln!(
            "[sqlite probe] version={ver} source_id={src} dolt_funcs_in_pragma={scalar_count} direct_dolt_commit_ok={}",
            direct_call.is_ok(),
        );
        if let Err(e) = direct_call {
            eprintln!("[sqlite probe] direct_call error: {e}");
        }
    }

    #[tokio::test]
    async fn commit_run_returns_hash_and_dolt_log_entry() {
        let d = tempdir().unwrap();
        let pool = open_test(&d.path().join("commit.doltlite_db")).await;
        assert!(
            has_dolt_extensions(&pool).await,
            "this build links doltlite"
        );

        // Per-session committer identity, so dolt_commit doesn't error on a
        // missing user.email.
        test_sql!("SELECT dolt_config('user.name', 'datalib-test')")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        test_sql!("SELECT dolt_config('user.email', 'test@datalib.local')")
            .query()
            .execute(&pool)
            .await
            .unwrap();

        // Give dolt something to record.
        test_sql!("INSERT INTO widgets (id, name) VALUES ('w1', 'first')")
            .query()
            .execute(&pool)
            .await
            .unwrap();

        let msg = "test commit: rows=1";
        let hash = commit_run(&pool, msg)
            .await
            .expect("commit_run ok")
            .expect("doltlite linked but commit_run returned None");
        assert!(!hash.is_empty(), "doltlite returned empty commit hash");

        // The returned hash must appear in dolt_log with our message —
        // confirms the version-control SQL surface is really live, not just
        // that the function exists.
        let logged_msg: String =
            test_sql!("SELECT message FROM dolt_log() WHERE commit_hash = ? LIMIT 1")
                .query_scalar()
                .bind(&hash)
                .fetch_one(&pool)
                .await
                .expect("dolt_log lookup");
        assert_eq!(logged_msg, msg, "dolt_log message mismatch");
    }

    #[tokio::test]
    async fn run_lifecycle() {
        let d = tempdir().unwrap();
        let pool = open_test(&d.path().join("y.doltlite_db")).await;
        let id = start_run(&pool, &json!({"x": 1}), &now()).await.unwrap();
        finish_run(&pool, id, "ok", &json!({"done": true}), &now())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn error_and_retry_flow() {
        let d = tempdir().unwrap();
        let pool = open_test(&d.path().join("z.doltlite_db")).await;
        // Pre-seed the row + sidecar, then record a failure in each of two
        // syncs.
        {
            let mut tx = pool.begin().await.unwrap();
            ensure_object_row(&mut tx, "widgets", "w1").await.unwrap();
            tx.commit().await.unwrap();
        }
        let later = datalib_time::parse_strict("2369-04-16T09:00:00+02:00").unwrap();
        for (err, at) in [("boom", now()), ("boom2", later)] {
            let mut tx = pool.begin().await.unwrap();
            record_object_error(&mut tx, "widgets", "w1", err, &at)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
        let failed = failed_ids(&pool, "widgets").await.unwrap();
        assert_eq!(failed, vec!["w1".to_string()]);

        let attempts: i64 =
            test_sql!("SELECT attempt_count FROM widgets_bookkeeping WHERE id = 'w1'")
                .query_scalar()
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(attempts, 2);
    }

    /// One fetch that a sync writes three times (its content, the version
    /// it holds, what of it was lost) is one attempt; the next sync's is
    /// the second.
    #[tokio::test]
    async fn a_sync_counts_one_attempt_however_often_it_writes_the_record() {
        let d = tempdir().unwrap();
        let pool = open_test(&d.path().join("a.doltlite_db")).await;
        for (at, expected) in [
            (now(), 1),
            (
                datalib_time::parse_strict("2369-04-16T09:00:00+02:00").unwrap(),
                2,
            ),
        ] {
            let mut tx = pool.begin().await.unwrap();
            crate::bulk::bulk_upsert_bookkeeping(&mut tx, "widgets", ["w1"], &at)
                .await
                .unwrap();
            record_object_attempt(&mut tx, "widgets", "w1", None, &at)
                .await
                .unwrap();
            let cut = datalib_problems::Problem::explained(
                datalib_problems::Reason::OverSizeLimit,
                None,
                "cut short",
            );
            record_object_unusable(&mut tx, "widgets", "w1", &[cut], &at)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            let attempts: i64 =
                test_sql!("SELECT attempt_count FROM widgets_bookkeeping WHERE id = 'w1'")
                    .query_scalar()
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(attempts, expected, "after the sync at {at:?}");
        }
    }

    /// A record held with parts left out for two causes has a row for
    /// each; the same cause twice is one row, and a cause the next fetch
    /// no longer has goes.
    #[tokio::test]
    async fn each_cause_of_a_loss_is_a_row_of_its_own() {
        use datalib_problems::{Problem, Reason};
        let d = tempdir().unwrap();
        let pool = open_test(&d.path().join("a.doltlite_db")).await;
        let too_big = |at: &str| {
            Problem::explained(Reason::OverSizeLimit, None, "an image over the cap").at(at)
        };
        let off_host = Problem::lossy_explained("only_these_hosts", None, "https://x.example/a");
        let rows = |pool: sqlx::SqlitePool| async move {
            test_sql!(
                "SELECT reason || ' ' || severity || ' ' || \
                 coalesce(rule, '-') FROM problems ORDER BY reason"
            )
            .query_scalar::<String>()
            .fetch_all(&pool)
            .await
            .unwrap()
        };
        for lost in [
            vec![too_big("/a"), too_big("/b"), off_host.clone()],
            vec![off_host],
        ] {
            let mut tx = pool.begin().await.unwrap();
            ensure_object_row(&mut tx, "widgets", "w1").await.unwrap();
            record_object_unusable(&mut tx, "widgets", "w1", &lost, &now())
                .await
                .unwrap();
            tx.commit().await.unwrap();
            if lost.len() == 3 {
                assert_eq!(
                    rows(pool.clone()).await,
                    [
                        "deliberate_loss warning only_these_hosts",
                        "over_size_limit warning -",
                    ]
                );
            }
        }
        assert_eq!(
            rows(pool.clone()).await,
            ["deliberate_loss warning only_these_hosts"]
        );
    }

    /// Regression guard for "pool size 1 against doltlite" (see the README).
    ///
    /// At `max_connections=1` a `dolt_commit` followed by `dolt_log()` must
    /// produce a consistent view; that is asserted. At 2 and 4 we only run the
    /// path and print what happens, so a future doltlite upgrade can be
    /// compared against the historical shape — asserting there would codify a
    /// bug as a requirement.
    #[tokio::test]
    async fn dolt_log_visibility_across_pool_sizes() {
        for max_conns in [1u32, 2, 4] {
            let d = tempdir().unwrap();
            let db_path = d.path().join(format!("probe_{max_conns}.doltlite_db"));
            // Apply DDL through the normal open() for the canonical shape,
            // then re-open with a tunable pool size.
            let _ = open_test(&db_path).await;

            let opts = datalib_sqlite_open::file(&db_path).create_if_missing(true);
            let pool = SqlitePoolOptions::new()
                .max_connections(max_conns)
                .idle_timeout(None)
                .max_lifetime(None)
                .connect_with(opts)
                .await
                .unwrap();

            assert!(
                has_dolt_extensions(&pool).await,
                "this build links doltlite"
            );

            test_sql!("SELECT dolt_config('user.name', 'pool-probe')")
                .query()
                .execute(&pool)
                .await
                .unwrap();
            test_sql!("SELECT dolt_config('user.email', 'pool-probe@x')")
                .query()
                .execute(&pool)
                .await
                .unwrap();

            // Return the sqlx error rather than panicking, so the failure mode
            // at each pool size is observable.
            let try_exec = |sql: Sql| {
                let pool = pool.clone();
                async move {
                    sql.query()
                        .execute(&pool)
                        .await
                        .map(|_| ())
                        .map_err(|e| e.to_string())
                }
            };

            let mut errs: Vec<String> = Vec::new();
            for sql in [
                test_sql!("INSERT INTO widgets (id, name, payload) VALUES ('w1', 'one', NULL)"),
                test_sql!("INSERT INTO widgets_bookkeeping (id, fetched_at_utc, attempt_count) VALUES ('w1', '2026-06-03T00:00:00Z', 0)"),
            ] {
                if let Err(e) = try_exec(sql.clone()).await {
                    errs.push(format!("setup `{sql}`: {e}"));
                }
            }

            let h1: Result<Option<String>, String> =
                test_sql!("SELECT dolt_commit('-Am', 'pool-probe-first')")
                    .query_scalar()
                    .fetch_optional(&pool)
                    .await
                    .map_err(|e| e.to_string());

            // Delete + reinsert IDENTICAL data, plus a new fetched_at_utc — the
            // integration-test shape.
            for sql in [
                test_sql!("DELETE FROM widgets"),
                test_sql!("DELETE FROM widgets_bookkeeping"),
                test_sql!("INSERT INTO widgets (id, name, payload) VALUES ('w1', 'one', NULL)"),
                test_sql!("INSERT INTO widgets_bookkeeping (id, fetched_at_utc, attempt_count) VALUES ('w1', '2026-06-03T00:00:05Z', 0)"),
            ] {
                if let Err(e) = try_exec(sql.clone()).await {
                    errs.push(format!("reset `{sql}`: {e}"));
                }
            }

            // Second commit — the call that errored at max_conns>=2.
            let h2: Result<Option<String>, String> =
                test_sql!("SELECT dolt_commit('-Am', 'pool-probe-second')")
                    .query_scalar()
                    .fetch_optional(&pool)
                    .await
                    .map_err(|e| e.to_string());

            let messages: Result<Vec<String>, String> =
                test_sql!("SELECT message FROM dolt_log() ORDER BY date ASC")
                    .query_scalar()
                    .fetch_all(&pool)
                    .await
                    .map_err(|e| e.to_string());

            eprintln!(
                "[pool_probe max_conns={max_conns}]\n  \
                 setup_errors={errs:?}\n  \
                 h1={h1:?}\n  \
                 h2={h2:?}\n  \
                 messages={messages:?}"
            );

            // Regression guard only for the supported configuration.
            if max_conns == 1 {
                assert!(
                    errs.is_empty(),
                    "max_conns=1: no setup errors should fire; got {errs:?}"
                );
                let h1 = h1
                    .clone()
                    .expect("max_conns=1: first dolt_commit should not error")
                    .expect("max_conns=1: first dolt_commit should return a hash");
                let h2 = h2
                    .clone()
                    .expect("max_conns=1: second dolt_commit should not error")
                    .expect("max_conns=1: second dolt_commit should return a hash");
                assert_ne!(
                    h1, h2,
                    "max_conns=1: second commit hash should differ from first"
                );
                let msgs = messages
                    .clone()
                    .expect("max_conns=1: dolt_log read should succeed");
                assert!(
                    msgs.iter().any(|m| m == "pool-probe-first"),
                    "max_conns=1: first commit message missing from dolt_log: {msgs:?}"
                );
                assert!(
                    msgs.iter().any(|m| m == "pool-probe-second"),
                    "max_conns=1: second commit message missing from dolt_log: {msgs:?}"
                );
            }
            // Deliberately no assertion at 2 and 4 — the eprintln above just
            // records whatever doltlite does.

            pool.close().await;
        }
    }

    /// `open` must leave its single connection alone for the life of the
    /// pool. sqlx's stock `idle_timeout` / `max_lifetime` would retire it, and
    /// a replacement starts on `main` — rows would quietly land on the wrong
    /// branch with no error.
    #[tokio::test]
    async fn open_disables_connection_recycling() {
        let tmp = tempfile::tempdir().unwrap();
        let pool = open(&tmp.path().join("recycle.doltlite_db"), &[])
            .await
            .unwrap();
        let opts = pool.options();
        assert_eq!(
            opts.get_max_connections(),
            1,
            "doltlite session state is per-connection; the pool must hold exactly one"
        );
        assert_eq!(
            opts.get_idle_timeout(),
            None,
            "an idle timeout would retire the connection carrying the active branch"
        );
        assert_eq!(
            opts.get_max_lifetime(),
            None,
            "a max lifetime would retire the connection carrying the active branch"
        );
        pool.close().await;
    }

    /// What the setting above defends against: a *different* connection to
    /// the same file does not inherit the active branch.
    /// A fan-out hit renders everything and *still* names what the diff
    /// saw: a render unit deleted in the same range as a fan-out row is
    /// probed for removal, not lost. Found by the render model test on
    /// its first seed — every diff-narrowed provider had the hole.
    #[tokio::test]
    async fn a_fanout_hit_renders_everything_but_keeps_the_named_render_units() {
        let tmp = tempfile::tempdir().unwrap();
        let pool = open(
            &tmp.path().join("scan.doltlite_db"),
            &[
                "CREATE TABLE IF NOT EXISTS notes (id TEXT PRIMARY KEY, render_unit TEXT)",
                "CREATE TABLE IF NOT EXISTS users (id TEXT PRIMARY KEY, name TEXT)",
            ],
        )
        .await
        .unwrap();
        assert!(
            has_dolt_extensions(&pool).await,
            "this build links doltlite"
        );
        for sql in [
            test_sql!("INSERT INTO notes VALUES ('n1', 'b1')"),
            test_sql!("INSERT INTO notes VALUES ('n2', 'b2')"),
            test_sql!("INSERT INTO users VALUES ('u1', 'ann')"),
        ] {
            sql.query().execute(&pool).await.unwrap();
        }
        let first = commit_run(&pool, "two notes").await.unwrap().unwrap();
        for sql in [
            test_sql!("DELETE FROM notes WHERE id = 'n2'"),
            test_sql!("UPDATE users SET name = 'anne' WHERE id = 'u1'"),
        ] {
            sql.query().execute(&pool).await.unwrap();
        }
        let second = commit_run(&pool, "n2 gone, ann renamed")
            .await
            .unwrap()
            .unwrap();
        let pin = crate::pin::Pin::at(&second).unwrap();
        let spec = DiffScanSpec {
            fanout_query: Some(
                "SELECT 1 FROM dolt_diff_users \
                  WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged' LIMIT 1",
            ),
            render_unit_query:
                "SELECT DISTINCT coalesce(to_render_unit, from_render_unit) FROM dolt_diff_notes \
                           WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'",
        };
        let scan = scan_render_units(&pool, Some(&first), &pin, &spec)
            .await
            .unwrap();
        assert!(scan.render.is_none(), "a user changed: every note renders");
        let named = scan
            .changed_render_units
            .expect("the range is still there to probe");
        assert_eq!(
            named,
            ["b2".to_string()].into_iter().collect(),
            "the deleted note's render unit is still named for the removal probe"
        );
        pool.close().await;
    }

    /// A render unit query naming a table that does not exist must fail, where a
    /// cursor naming a commit that does not exist must cold-start. Both used
    /// to cold-start, which is how a query broken by a table rename rendered
    /// everything on every run and said so only through a `tracing` line no
    /// test captured.
    #[tokio::test]
    async fn a_broken_render_unit_query_fails_where_a_stale_cursor_cold_starts() {
        let tmp = tempfile::tempdir().unwrap();
        let pool = open(
            &tmp.path().join("scan.doltlite_db"),
            &["CREATE TABLE IF NOT EXISTS notes (id TEXT PRIMARY KEY, render_unit TEXT)"],
        )
        .await
        .unwrap();
        assert!(
            has_dolt_extensions(&pool).await,
            "this build links doltlite"
        );
        test_sql!("INSERT INTO notes VALUES ('n1', 'b1')")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        let commit = commit_run(&pool, "one note").await.unwrap().unwrap();
        let pin = crate::pin::Pin::at(&commit).unwrap();

        let good = DiffScanSpec {
            fanout_query: None,
            render_unit_query: "SELECT DISTINCT to_render_unit FROM dolt_diff_notes                            WHERE from_ref = ?1 AND to_ref = ?2 AND to_render_unit IS NOT NULL",
        };
        // A cursor this store never had: a reset, a rebuild, a replaced store.
        let stale = "0000000000000000000000000000000000000000";
        let scan = scan_render_units(&pool, Some(stale), &pin, &good)
            .await
            .expect("a stale cursor cold-starts rather than failing");
        assert!(
            scan.render.is_none() && scan.changed_render_units.is_none(),
            "cold start means `None`, i.e. render everything, and no range to probe"
        );

        let broken = DiffScanSpec {
            fanout_query: None,
            render_unit_query: "SELECT DISTINCT to_render_unit FROM dolt_diff_notes_renamed_away                            WHERE from_ref = ?1 AND to_ref = ?2",
        };
        let err = scan_render_units(&pool, Some(&commit), &pin, &broken)
            .await
            .expect_err("a query naming a table that is not there must fail");
        assert!(
            format!("{err:#}").contains("bug in the query"),
            "the error should say it is a query bug, got: {err:#}"
        );
        pool.close().await;
    }

    /// `open_reader` is read-only at the engine, not merely by convention: a
    /// write through it fails rather than landing in a file the caller does
    /// not own. The pinned views still install, because they live in the
    /// per-connection temp schema rather than in the file.
    #[tokio::test]
    async fn a_reader_cannot_write_but_can_still_pin() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("ro.doltlite_db");
        let owner = open(
            &path,
            &["CREATE TABLE IF NOT EXISTS t (id INTEGER PRIMARY KEY)"],
        )
        .await
        .unwrap();
        assert!(
            has_dolt_extensions(&owner).await,
            "this build links doltlite"
        );
        test_sql!("INSERT INTO t VALUES (1)")
            .query()
            .execute(&owner)
            .await
            .unwrap();
        let commit = commit_run(&owner, "one row").await.unwrap().unwrap();
        owner.close().await;

        let reader = open_reader(&path, Some(&commit))
            .await
            .unwrap()
            .expect("a committed store is readable");
        let err = test_sql!("INSERT INTO t VALUES (2)")
            .query()
            .execute(reader.pool())
            .await
            .expect_err("a reader must not be able to write the store");
        assert!(
            err.to_string().contains("readonly"),
            "expected a readonly-database error, got: {err}"
        );

        // The views were installed at open, on a read-only connection.
        assert_eq!(reader.pin().commit(), commit);
        let n: i64 = test_sql!("SELECT COUNT(*) FROM t")
            .query_scalar()
            .fetch_one(reader.pool())
            .await
            .unwrap();
        assert_eq!(n, 1, "and the pinned read works through them");
        reader.close().await;

        // A store with nothing committed has nothing to read: no reader,
        // rather than one onto the working set. `open_derived`, so the
        // shared bookkeeping tables do not get committed on the way in.
        let empty = tmp.path().join("empty.doltlite_db");
        let w = open_derived(&empty, &[], StoreKind::Raw).await.unwrap();
        test_sql!("CREATE TABLE u (id INTEGER PRIMARY KEY)")
            .query()
            .execute(&w)
            .await
            .unwrap();
        w.close().await;
        drop(w);
        assert!(open_reader(&empty, None).await.unwrap().is_none());
    }

    /// Opening a store *discards* whatever it finds dirty: a writer that died
    /// between seals left rows no reader was ever promised, and sealing them
    /// would commit a torn state — a conversation without its blobs, half a
    /// channel. The store starts at its last commit, and an untracked table
    /// the dead writer created goes too, because `dolt_reset --hard` leaves
    /// it and the schema commit that follows would otherwise adopt it.
    #[tokio::test]
    async fn opening_a_store_discards_whatever_was_left_dirty() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("crashed.doltlite_db");
        let a = open(
            &path,
            &["CREATE TABLE IF NOT EXISTS t (id INTEGER PRIMARY KEY, v TEXT)"],
        )
        .await
        .unwrap();
        assert!(has_dolt_extensions(&a).await, "this build links doltlite");
        test_sql!("INSERT INTO t VALUES (1, 'sealed')")
            .query()
            .execute(&a)
            .await
            .unwrap();
        commit_run(&a, "baseline").await.unwrap();
        let before: i64 = test_sql!("SELECT COUNT(*) FROM dolt_log()")
            .query_scalar()
            .fetch_one(&a)
            .await
            .unwrap();
        // The crash: an insert, an update, and a table created but never
        // committed.
        test_sql!("INSERT INTO t VALUES (2, 'torn')")
            .query()
            .execute(&a)
            .await
            .unwrap();
        test_sql!("UPDATE t SET v = 'rewritten' WHERE id = 1")
            .query()
            .execute(&a)
            .await
            .unwrap();
        test_sql!("CREATE TABLE half_made (id INTEGER PRIMARY KEY)")
            .query()
            .execute(&a)
            .await
            .unwrap();
        test_sql!("INSERT INTO half_made VALUES (9)")
            .query()
            .execute(&a)
            .await
            .unwrap();
        a.close().await;

        // The same owner, with the same DDL: nothing about the shape moved.
        let b = open(
            &path,
            &["CREATE TABLE IF NOT EXISTS t (id INTEGER PRIMARY KEY, v TEXT)"],
        )
        .await
        .unwrap();
        let after: i64 = test_sql!("SELECT COUNT(*) FROM dolt_log()")
            .query_scalar()
            .fetch_one(&b)
            .await
            .unwrap();
        assert_eq!(after, before, "open() must not commit what it found dirty");
        let rows: Vec<(i64, String)> = test_sql!("SELECT id, v FROM t ORDER BY id")
            .query_as()
            .fetch_all(&b)
            .await
            .unwrap();
        assert_eq!(
            rows,
            vec![(1, "sealed".to_string())],
            "the working set is the last commit again"
        );
        let tables: Vec<String> =
            test_sql!("SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'half_made'")
                .query_scalar()
                .fetch_all(&b)
                .await
                .unwrap();
        assert!(
            tables.is_empty(),
            "an untracked table the crash left is dropped"
        );
        let dirty: i64 = test_sql!("SELECT COUNT(*) FROM dolt_status")
            .query_scalar()
            .fetch_one(&b)
            .await
            .unwrap();
        assert_eq!(
            dirty, 0,
            "and nothing is left for the schema commit to sweep"
        );
        b.close().await;
    }

    /// A writer killed before a store's first seal leaves only doltlite's
    /// initialization commit under its working set, and an `AUTOINCREMENT`
    /// table leaves a `sqlite_sequence` that `dolt_clean` cannot drop. The
    /// next open must still succeed, or the source never syncs again
    /// (`tng_fuzz_test`, docs/dev/plans/http_driven_e2e.md).
    #[tokio::test]
    async fn a_store_killed_before_its_first_seal_opens_again() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("killed_early.doltlite_db");
        let ddl = "CREATE TABLE IF NOT EXISTS runs \
                   (id INTEGER PRIMARY KEY AUTOINCREMENT, v TEXT)";
        // The first open, up to the moment of the kill: on the writer's
        // branch, the table made, a row written, nothing committed.
        let dead = connect_pool(&path, Access::ReadWrite, true).await.unwrap();
        assert!(
            has_dolt_extensions(&dead).await,
            "this build links doltlite"
        );
        Sql::ddl(test_sql_id!(), ddl)
            .query()
            .execute(&dead)
            .await
            .unwrap();
        test_sql!("INSERT INTO runs (v) VALUES ('never sealed')")
            .query()
            .execute(&dead)
            .await
            .unwrap();
        dead.close().await;

        let b = open(&path, &[ddl])
            .await
            .expect("a store that never sealed opens again");
        assert_clean_and_empty(&b, "runs").await;
        let next: i64 = test_sql!("INSERT INTO runs (v) VALUES ('x') RETURNING id")
            .query_scalar()
            .fetch_one(&b)
            .await
            .unwrap();
        assert_eq!(next, 1, "the counter starts over with the rows");
        b.close().await;
    }

    async fn assert_clean_and_empty(pool: &SqlitePool, table: &str) {
        let rows: i64 = Sql::dynamic(
            test_sql_id!(),
            format!(
                // A literal table name from the test above.
                "SELECT COUNT(*) FROM {table}"
            ),
        )
        .query_scalar()
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(rows, 0, "what was never sealed is gone");
        let dirty: Vec<(String, String)> = test_sql!("SELECT table_name, status FROM dolt_status")
            .query_as()
            .fetch_all(pool)
            .await
            .unwrap();
        assert_eq!(dirty, vec![], "and the schema is committed, as on any open");
    }

    /// Every per-record lookup on a raw store's `problems` names
    /// `problems_by_scope`, so a store a build before it left must get it
    /// at its next open, without moving its recorded shape: a new shape
    /// would re-render every source.
    #[tokio::test]
    async fn a_raw_store_gets_the_problems_index_without_a_new_shape() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("raw.doltlite_db");
        let index_count = test_sql!(
            "SELECT count(*) FROM sqlite_master \
                           WHERE type = 'index' AND name = 'problems_by_scope'"
        );

        let before = open(&path, &[WIDGETS_DDL]).await.unwrap();
        test_sql!("DROP INDEX problems_by_scope")
            .query()
            .execute(&before)
            .await
            .expect("the open created the index");
        commit_run(&before, "a store from before the index")
            .await
            .unwrap();
        let shape = datalib_store_meta::read(&before)
            .await
            .unwrap()
            .unwrap()
            .schema_hash;
        before.close().await;

        let after = open(&path, &[WIDGETS_DDL]).await.unwrap();
        let n: i64 = index_count.query_scalar().fetch_one(&after).await.unwrap();
        assert_eq!(n, 1, "the next open creates the index");
        let meta = datalib_store_meta::read(&after).await.unwrap().unwrap();
        assert_eq!(
            meta.schema_hash, shape,
            "the index is not part of the shape"
        );
        after.close().await;
    }

    /// Every store an owner opens says which build wrote it, committed
    /// with its schema — so a pinned reader sees it at HEAD, and a store
    /// from before the table existed reads as `None` rather than failing.
    /// A shape change moves the hash and is committed under a message
    /// that names the build; the same build with the same DDL commits
    /// nothing.
    #[tokio::test]
    async fn every_store_names_the_build_that_wrote_it() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("meta.doltlite_db");
        const T1: &str = "CREATE TABLE IF NOT EXISTS t (id INTEGER PRIMARY KEY)";
        const T2: &str = "CREATE TABLE IF NOT EXISTS t (id INTEGER PRIMARY KEY, v TEXT)";

        let a = open(&path, &[T1]).await.unwrap();
        assert!(has_dolt_extensions(&a).await, "this build links doltlite");
        let meta = datalib_store_meta::read(&a)
            .await
            .unwrap()
            .expect("written at open");
        assert_eq!(meta.store_kind, Some(StoreKind::Raw));
        assert_eq!(
            meta.datalib_version,
            datalib_runtime::build_id::DATALIB_VERSION
        );
        let doltlite = meta.doltlite_version.as_deref().expect("dolt_version()");
        assert!(
            doltlite.split('.').count() == 3
                && doltlite.chars().all(|c| c.is_ascii_digit() || c == '.'),
            "dolt_version() is a dotted number, got {doltlite:?}"
        );
        let hash1 = meta.schema_hash.clone();
        a.close().await;

        // At HEAD, through a pinned reader: the rows are in the schema commit.
        let reader = open_reader(&path, None).await.unwrap().expect("committed");
        let pinned: i64 = test_sql!("SELECT count(*) FROM _datalib_meta")
            .query_scalar()
            .fetch_one(reader.pool())
            .await
            .unwrap();
        // Seven, and `index_hash` for the shared lookup indexes, less
        // `git_hash` when this build cannot name its commit.
        let rows = 8 - i64::from(datalib_runtime::build_id::git_hash().is_none());
        assert_eq!(pinned, rows, "every meta row is at HEAD");
        reader.close().await;

        // The shape moves: the hash moves with it, and the commit says so.
        let b = open(&path, &[T2]).await.unwrap();
        let meta = datalib_store_meta::read(&b).await.unwrap().unwrap();
        assert_ne!(meta.schema_hash, hash1, "a DDL change moves the hash");
        // Newest first without an ORDER BY, as `head_commit` reads it:
        // `date` is whole seconds and this test fits inside one.
        let message: String = test_sql!("SELECT message FROM dolt_log() LIMIT 1")
            .query_scalar()
            .fetch_one(&b)
            .await
            .unwrap();
        assert!(
            message.starts_with("schema: apply DDL (Datalib "),
            "a commit that moved the meta names the build, got {message:?}"
        );
        b.close().await;

        // A store from before the table existed reads as absent.
        let old = tmp.path().join("old.doltlite_db");
        let c = connect_pool(&old, Access::ReadWrite, true).await.unwrap();
        Sql::ddl(test_sql_id!(), T1)
            .query()
            .execute(&c)
            .await
            .unwrap();
        assert_eq!(datalib_store_meta::read(&c).await.unwrap(), None);
        c.close().await;
    }

    /// A store a newer line of datalib wrote is refused before anything
    /// touches it: the error names both versions, and the table keeps
    /// its rows and its columns — the reconcile that would have dropped
    /// them never ran. The same line's builds still open it.
    #[tokio::test]
    async fn a_store_a_newer_build_wrote_is_refused_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("newer.doltlite_db");
        const WIDE: &str = "CREATE TABLE IF NOT EXISTS t (id INTEGER PRIMARY KEY, v TEXT)";
        const NARROW: &str = "CREATE TABLE IF NOT EXISTS t (id INTEGER PRIMARY KEY)";

        let a = open(&path, &[WIDE]).await.unwrap();
        assert!(has_dolt_extensions(&a).await, "this build links doltlite");
        test_sql!("INSERT INTO t VALUES (1, 'kept')")
            .query()
            .execute(&a)
            .await
            .unwrap();
        // What a newer release would have written.
        test_sql!("UPDATE _datalib_meta SET value = '99.0.0' WHERE key = 'datalib_version'")
            .query()
            .execute(&a)
            .await
            .unwrap();
        commit_run(&a, "as if by 99.0.0").await.unwrap();
        a.close().await;

        // An older build, with a DDL that would have dropped `v`.
        let err = match open(&path, &[NARROW]).await {
            Ok(pool) => {
                pool.close().await;
                panic!("an older build opened a newer store");
            }
            Err(e) => e,
        };
        let newer = err
            .downcast_ref::<datalib_store_meta::NewerBuild>()
            .unwrap_or_else(|| panic!("a NewerBuild error, got {err:#}"));
        assert_eq!(newer.wrote, "99.0.0");
        assert_eq!(newer.running, datalib_runtime::build_id::DATALIB_VERSION);

        // Untouched: the row and the column are still there.
        let reader = open_reader(&path, None).await.unwrap().unwrap();
        let v: String = test_sql!("SELECT v FROM t WHERE id = 1")
            .query_scalar()
            .fetch_one(reader.pool())
            .await
            .unwrap();
        assert_eq!(v, "kept");
        reader.close().await;

        // The same line again (a patch apart) is not a downgrade.
        let patch = {
            let mut parts: Vec<String> = datalib_runtime::build_id::DATALIB_VERSION
                .split('.')
                .map(String::from)
                .collect();
            let last = parts.last_mut().unwrap();
            *last = (last.parse::<u64>().unwrap() + 1).to_string();
            parts.join(".")
        };
        let c = connect_pool(&path, Access::ReadWrite, true).await.unwrap();
        test_sql!("UPDATE _datalib_meta SET value = ? WHERE key = 'datalib_version'")
            .query()
            .bind(&patch)
            .execute(&c)
            .await
            .unwrap();
        commit_run(&c, "as if by the next patch").await.unwrap();
        c.close().await;
        let d = open(&path, &[WIDE]).await.expect("a patch apart opens");
        d.close().await;
    }

    /// A schema commit carries schema and nothing else. `open` commits its
    /// DDL with `-Am`, which stages whatever is dirty; the only thing that
    /// keeps a crashed writer's rows out of that commit is the discard that
    /// runs first. So: leave a row uncommitted, reopen with a DDL that adds
    /// a column, and read the schema commit's row diff — it must be empty,
    /// and the table at HEAD must hold exactly what was committed before.
    #[tokio::test]
    async fn a_schema_commit_touches_no_rows() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("schema_only.doltlite_db");
        const V1: &str = "CREATE TABLE IF NOT EXISTS widgets (id TEXT PRIMARY KEY, name TEXT)";
        const V2: &str =
            "CREATE TABLE IF NOT EXISTS widgets (id TEXT PRIMARY KEY, name TEXT, colour TEXT)";
        {
            let pool = open(&path, &[V1]).await.unwrap();
            assert!(
                has_dolt_extensions(&pool).await,
                "this build links doltlite"
            );
            test_sql!("INSERT INTO widgets VALUES ('w1', 'gadget'), ('w2', 'widget')")
                .query()
                .execute(&pool)
                .await
                .unwrap();
            commit_run(&pool, "data").await.unwrap();
            // The crash: a row written after the last commit.
            test_sql!("INSERT INTO widgets VALUES ('w3', 'torn')")
                .query()
                .execute(&pool)
                .await
                .unwrap();
            pool.close().await;
        }

        let pool = open(&path, &[V2]).await.unwrap();
        let (head, message): (String, String) =
            test_sql!("SELECT commit_hash, message FROM dolt_log() ORDER BY date DESC LIMIT 1")
                .query_as()
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(
            message.starts_with("schema: apply DDL"),
            "the newest commit is the schema commit, got {message:?}"
        );
        let rows_in_diff: i64 =
            test_sql!("SELECT COUNT(*) FROM dolt_diff_widgets WHERE to_commit = ?")
                .query_scalar()
                .bind(&head)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(rows_in_diff, 0, "a schema commit's row diff is empty");
        // Audited: the hash came from dolt_log a moment ago; the table is a literal.
        let at_head: Vec<String> = Sql::dynamic(
            test_sql_id!(),
            format!("SELECT id FROM dolt_at_widgets('{head}') ORDER BY id"),
        )
        .query_scalar()
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(at_head, vec!["w1".to_string(), "w2".to_string()]);
        pool.close().await;
    }

    /// A writer's pool is on [`WRITER_BRANCH`], every connection of it.
    ///
    /// The guard against the quiet failure: a fresh connection is on the
    /// file's default branch, so a selection that does nothing leaves the
    /// writer on `main`, where every row it writes is visible to every
    /// reader the moment it lands rather than when it is sealed. Nothing
    /// else would notice — the rows are all there, the commits all
    /// happen, and only the isolation is gone.
    #[tokio::test]
    async fn a_writers_pool_is_on_the_writer_branch() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("entities.doltlite_db");
        let pool = open(
            &path,
            &["CREATE TABLE IF NOT EXISTS t (id TEXT PRIMARY KEY)"],
        )
        .await
        .unwrap();
        assert!(
            has_dolt_extensions(&pool).await,
            "this build links doltlite"
        );
        let active: String = test_sql!("SELECT active_branch()")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            active, WRITER_BRANCH,
            "a writer is on {active:?}; anything it writes is unsealed and \
             visible to every reader"
        );
        pool.close().await;

        // And the second open of the same file, where the branch already
        // exists and `dolt_connect_branch` is what puts us on it.
        let pool = open(
            &path,
            &["CREATE TABLE IF NOT EXISTS t (id TEXT PRIMARY KEY)"],
        )
        .await
        .unwrap();
        let active: String = test_sql!("SELECT active_branch()")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(active, WRITER_BRANCH, "reopen landed on {active:?}");
        pool.close().await;
    }

    /// A fresh connection starts on the file's **stored default branch**,
    /// and ours must stay `main` however many times a writer uses its own.
    ///
    /// Not "a connection always starts on `main`" — that is the
    /// consequence, not the rule: `dolt_default_branch(x)` moves the
    /// default for every later connection
    /// (docs/dev/doltlite.md#branches-head-and-the-working-set), and then
    /// every reader would silently start on a writer's branch. So assert
    /// the rule.
    ///
    /// Measured through a *reader*: a writer is put on [`WRITER_BRANCH`]
    /// by `after_connect` whether or not it inherited anything, so it
    /// could not tell the two apart.
    #[tokio::test]
    async fn a_fresh_connection_starts_on_main() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("branch.doltlite_db");

        let first = open(
            &path,
            &["CREATE TABLE IF NOT EXISTS t (id TEXT PRIMARY KEY)"],
        )
        .await
        .unwrap();
        assert!(
            has_dolt_extensions(&first).await,
            "this build links doltlite"
        );
        // The writer is on its own branch, and a checkout somewhere else
        // again is still only this connection's business.
        test_sql!("SELECT dolt_checkout('-b', ?)")
            .query()
            .bind("elsewhere")
            .execute(&first)
            .await
            .unwrap();
        let active: String = test_sql!("SELECT active_branch()")
            .query_scalar()
            .fetch_one(&first)
            .await
            .unwrap();
        assert_eq!(active, "elsewhere");
        first.close().await;

        let second = connect_pool(&path, Access::ReadOnly, false).await.unwrap();
        let active: String = test_sql!("SELECT active_branch()")
            .query_scalar()
            .fetch_one(&second)
            .await
            .unwrap();
        let default: String = test_sql!("SELECT dolt_default_branch()")
            .query_scalar()
            .fetch_one(&second)
            .await
            .unwrap();
        assert_eq!(
            default, "main",
            "the file's default branch moved; every reader now starts on \
             {default:?} and reads whatever a writer left uncommitted there"
        );
        assert_eq!(
            active, default,
            "a new connection did not start on the file's default branch"
        );
        second.close().await;
    }
}
