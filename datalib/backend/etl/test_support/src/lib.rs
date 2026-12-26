//! What the sources' tests share: the interruption check, and the small
//! things a test does to a file or a store. Nothing that ships may link it.

use std::path::Path;

use datalib_sql::Sql;
use serde_json::{Map, Value};

pub mod interrupt;

/// Copy a folder so a test can edit it: Bazel's runfiles are read-only,
/// and symlinks.
pub fn copy_tree(from: &Path, to: &Path) {
    let done = (|| -> std::io::Result<()> {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let (path, dest) = {
                let entry = entry?;
                (entry.path(), to.join(entry.file_name()))
            };
            let held = std::fs::metadata(&path)?;
            if held.is_dir() {
                copy_tree(&path, &dest);
                continue;
            }
            std::fs::copy(&path, &dest)?;
            let mut mode = held.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            mode.set_readonly(false);
            std::fs::set_permissions(&dest, mode)?;
        }
        Ok(())
    })();
    done.unwrap_or_else(|e| panic!("copy {} to {}: {e}", from.display(), to.display()));
}

/// `value` as the file at `path`, whose folders are made.
pub fn write_json(path: &Path, value: &Value) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
}

/// Record `raw`, under `key`, in the stream a synthesizer reads `entity`
/// from (`datalib_etl::event_store`): captured now, unless `key` says when.
pub fn write_event(out: &Path, entity: &str, mut key: Map<String, Value>, raw: Value) {
    use std::io::Write as _;
    let path = datalib_etl::event_store::events_path(out, entity, "created");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let now = datalib_time::IsoOffsetTimestamp::now_local().to_rfc3339_micros();
    key.entry("_recorded_at").or_insert(now.into());
    key.insert("raw".into(), raw);
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    writeln!(file, "{}", Value::Object(key)).unwrap();
}

/// The one text column `sql` reads.
pub async fn strings(pool: &sqlx::SqlitePool, sql: Sql) -> Vec<String> {
    sql.query_scalar::<String>().fetch_all(pool).await.unwrap()
}

/// `table`'s sidecar as it was before `held_version`, when a failed fetch
/// was kept in `last_error`.
pub fn old_bookkeeping_ddl(table: &str) -> String {
    format!(
        "CREATE TABLE IF NOT EXISTS {table}_bookkeeping (id TEXT PRIMARY KEY, \
         fetched_at_utc TEXT NULL, attempt_count INTEGER NOT NULL, \
         last_attempt_at_utc TEXT NULL, last_error TEXT NULL, \
         volatile_payload TEXT NULL, tz_offset TEXT NULL)"
    )
}
