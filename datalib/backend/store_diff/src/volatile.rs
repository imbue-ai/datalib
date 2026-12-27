//! What two syncs of the same data may write differently, for a dump of a
//! store read as a golden or compared with another: the stamps a sync
//! mints, and the live counters an upstream object carries. Each is
//! replaced by `[redacted]` rather than dropped, so the dump still shows
//! the field is there (README.md).

use serde_json::Value;

pub const REDACTED: &str = "[redacted]";

/// Keys redacted wherever they appear: a column of a row, or a key at any
/// depth of a JSON value in one.
pub const VOLATILE_KEYS: &[&str] = &[
    "_recorded_at",
    "duration_ms",
    "_item_hashes",
    "request_id",
    "fetched_at_utc",
    "last_edited_time",
    "created_time",
    "cache_ts",
    // NB: `updated` is deliberately NOT redacted. It is per-fetch bookkeeping
    // that the pipeline splits into the `volatile_payload` sidecar (which this
    // dump excludes), so it never reaches a content table. If a new provider's
    // volatile `updated` shows up as golden churn, split it at the source —
    // don't re-add it here.

    // Fields of `sync_summary_<now>.json` that don't reproduce byte-identically,
    // and `sync_runs`' wall-clock pair in every raw store.
    "started_at",
    "finished_at",
    "started_at_utc",
    "finished_at_utc",
    "duration_secs",
    "data_root",
    // Per-source stats are provider-specific and capture counts of
    // items fetched; on a live API they jitter with whatever new
    // activity has happened. Snapshot the structure, not the values.
    "stats",
    // Per-row bookkeeping in the doltlite raw stores. Stamped to
    // "now" on every fetch attempt, so they churn on every run even
    // when the upstream payload is byte-identical.
    "last_attempt_at_utc",
    // NB: `captured_at` was here under the same heading and should not be —
    // the only emitter is `media_visual.captured_at`, the moment the shutter
    // opened, parsed out of fixed EXIF bytes. Redacting it meant the golden
    // could not catch a regression in EXIF timestamp parsing.

    // CAS blob "first stored" wall-clock stamp. Identical bytes land at the
    // same PK, but the timestamp is whenever this run first wrote them.
    // A problem's two stamps are wall-clock too.
    "first_seen_at_utc",
    "changed_at_utc",
    // Resume-cursor / bookkeeping wall-clock stamps: `sync_scope_state`'s
    // `last_finished_at_utc` + `after` (when the scope ran), and
    // `last_seen_at_utc` (when a row was last fetched). Genuine upstream
    // content times (`last_sign_in_at`, `latest_build_*`) stay.
    "last_finished_at_utc",
    "after",
    "last_seen_at_utc",
    // GitLab's `local_time` is the user's *current* local time, so it ticks
    // every minute; `last_activity_on` is the same class one granularity
    // coarser. Genuine upstream data that tracks the observer, not the
    // observed.
    "local_time",
    "last_activity_on",
    // Notion file blocks carry a pre-signed S3 link the API re-signs on every
    // fetch: `expiry_time` is its rotating expiry; the sibling `url`'s volatile
    // query string is collapsed by `scrub_presigned` (the base URL stays).
    "expiry_time",
    // `load.write_lock` timings are pure wall-clock jitter; the meaningful
    // `acquisitions` count is preserved.
    "avg_hold_ms",
    "avg_wait_ms",
    "total_hold_ms",
    "total_wait_ms",
    // The extract-metrics report's per-db byte sizes wobble run-to-run
    // (sqlite page layout, ordering) even when row counts match — keep the
    // `rows_*` signal, drop the bytes.
    "bytes_before",
    "bytes_after",
    "bytes_delta",
    // Per-source fetch wall-clock timing recorded in `sync_runs` (every
    // provider's raw db carries it). Pure jitter.
    "elapsed_ms",
    "network_seconds",
    // file_inventory's `scan_meta` columns. `last_scan_at_utc` is wall-clock, so it
    // churns run-to-run even when the scanned bytes are identical, and
    // `scanner_version` is redacted so a version bump doesn't churn the
    // golden.
    "mtime_ns",
    "ctime_ns",
    "inode",
    "dev",
    "last_scan_at_utc",
    "scanner_version",
    // The offset the clock was in when a stamp above was minted (AGENTS.md
    // "Timestamp convention"): a property of the machine that baked, not
    // of the data, and it rides beside stamps that are already redacted.
    "tz_offset",
];

/// Columns and keys holding a doltlite commit hash: what another store
/// was at when this one read it. A commit hash folds in a wall-clock
/// timestamp, so it differs between any two runs even for identical
/// content; the content is compared on its own. Redacted in a dump with
/// the [`VOLATILE_KEYS`], and passed over by `content::content_drift`.
pub const COMMIT_COLUMNS: &[&str] = &[
    // `load.commit_hash` and a per-source `commit` in a run's summary; the
    // time-series index's record of each store it reads.
    "commit_hash",
    // The raw-store commit a render store's `render_cursor` row was
    // rendered from.
    "raw_commit",
    // `organize_raw_cursor`'s hash of all that commit holds, the record of
    // each sync in it included.
    "raw_tree",
];

/// Live counters on an embedded GitHub *repo* object (a PR payload carries the
/// full head/base repo) that drift as the repo is used. Redacted ONLY inside a
/// repo object — see `is_github_repo_object` — so the same generic names
/// elsewhere (a file's `size`, a comment's `updated_at`) survive as content.
pub const REPO_VOLATILE_KEYS: &[&str] = &[
    "size",
    "forks",
    "forks_count",
    "watchers",
    "watchers_count",
    "open_issues",
    "open_issues_count",
    "stargazers_count",
    "pushed_at",
    "updated_at",
];

pub fn is_github_repo_object(map: &serde_json::Map<String, Value>) -> bool {
    map.contains_key("full_name") && map.contains_key("default_branch")
}

/// Per-TABLE volatile columns: `(table, keys)` redacted only in rows of that
/// table. Applied in [`redact_row`], which knows the table name for
/// certain — no shape-sniffing required.
pub const TABLE_VOLATILE_KEYS: &[(&str, &[&str])] = &[
    // The store's record of which build wrote it: the stamp is the wall
    // clock, and the `git_hash` row (redacted below, by key) is a new
    // commit on every bake. The versions and the schema hash stay.
    ("_datalib_meta", &["written_at_utc"]),
    // When the last render of a source finished.
    ("render_cursor", &["rendered_at_utc"]),
];

/// A dumped row of `table`, its per-table volatile columns redacted, and
/// the `git_hash` row of `_datalib_meta`, which names the build.
pub fn redact_row(table: &str, row: &mut Value) {
    let Value::Object(map) = row else {
        return;
    };
    let volatile = TABLE_VOLATILE_KEYS.iter().find(|(name, _)| *name == table);
    for k in volatile.into_iter().flat_map(|(_, keys)| *keys) {
        if let Some(slot) = map.get_mut(*k) {
            *slot = Value::String(REDACTED.into());
        }
    }
    if table == "_datalib_meta" && map.get("key").and_then(Value::as_str) == Some("git_hash") {
        map.insert("value".into(), Value::String(REDACTED.into()));
    }
}

/// `v` with every [`VOLATILE_KEYS`] and [`COMMIT_COLUMNS`] key redacted at
/// any depth, and the
/// [`REPO_VOLATILE_KEYS`] inside a GitHub repo object; every other string
/// passed through `normalize`, which takes out what is particular to
/// where the dump was made (a temp dir's path, a pre-signed URL's query).
pub fn strip_volatile(v: &mut Value, normalize: &dyn Fn(&str) -> String) {
    match v {
        Value::Object(map) => {
            let repo = is_github_repo_object(map);
            for (k, child) in map.iter_mut() {
                if VOLATILE_KEYS.contains(&k.as_str())
                    || COMMIT_COLUMNS.contains(&k.as_str())
                    || (repo && REPO_VOLATILE_KEYS.contains(&k.as_str()))
                {
                    *child = Value::String(REDACTED.into());
                    continue;
                }
                strip_volatile(child, normalize);
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                strip_volatile(item, normalize);
            }
        }
        Value::String(s) => *s = normalize(s),
        _ => {}
    }
}
