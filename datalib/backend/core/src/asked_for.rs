//! What a person let a source load or fetch: the rows of the
//! remote-media store, which `datalib-http` writes and a source's ingest
//! step reads here, read-only, at the commit `main` names.
//! `app_schema::remote_media::covering` judges what a row covers, and
//! `files_asked_for` picks out the files a person asked one source for.

use std::path::Path;

use anyhow::{Context, Result};
use app_schema::remote_media::allow::RemoteMediaAllowRow;
use datalib_sql::sql;
use sqlx::Row;

/// Every allow row. None where the store has nothing to read: a root the
/// app never opened has no file, and a file the app has only just
/// created has no commit.
pub async fn allow_rows(root: &Path) -> Result<Vec<RemoteMediaAllowRow>> {
    let path = crate::layout::remote_media_db(root);
    if !std::fs::metadata(&path).is_ok_and(|m| m.len() > 0) {
        return Ok(Vec::new());
    }
    let main = datalib_pin::open_reader(&path)
        .await
        .with_context(|| format!("open {}", path.display()))?;
    let head = datalib_pin::head(&main).await;
    main.close().await;
    let Some(pin) = head? else {
        return Ok(Vec::new());
    };
    let pool = datalib_pin::open_at(&path, &pin)
        .await
        .with_context(|| format!("open {} at {}", path.display(), pin.commit()))?;
    let read = async {
        let meta = datalib_store_meta::read(&pool).await?;
        datalib_store_meta::require(
            &path,
            None,
            meta.as_ref(),
            &crate::app_store::remote_media_shape(),
        )?;
        let rows = sql!(
            "core.read_remote_media_allows",
            "SELECT allow_uuid, scope, key, created_at_utc, tz_offset FROM remote_media_allow"
        )
        .query()
        .fetch_all(&pool)
        .await?;
        rows.iter()
            .map(|r| {
                Ok(RemoteMediaAllowRow {
                    allow_uuid: r.try_get("allow_uuid")?,
                    scope: r.try_get("scope")?,
                    key: r.try_get("key")?,
                    created_at_utc: r.try_get("created_at_utc")?,
                    tz_offset: r.try_get("tz_offset")?,
                })
            })
            .collect::<Result<Vec<_>>>()
    };
    let rows = read.await;
    pool.close().await;
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_store::AppStore;
    use crate::repo::AppRepo;
    use app_schema::remote_media::{files_asked_for, record_key, AllowScope};
    use std::collections::HashSet;

    /// A step reads what the app committed, and a source picks out only
    /// its own `record` rows.
    #[tokio::test]
    async fn a_step_reads_the_rows_the_app_wrote() {
        let root = tempfile::tempdir().unwrap();
        assert!(allow_rows(root.path()).await.unwrap().is_empty());

        let store = AppStore::open(root.path()).await.unwrap();
        for (scope, key) in [
            (AllowScope::Record, record_key("slack", "F01")),
            (AllowScope::Record, record_key("slack", "F02")),
            (AllowScope::Record, record_key("discord", "F03")),
            (AllowScope::Source, "slack".to_string()),
            (AllowScope::Url, "https://cdn.example/a.png".to_string()),
        ] {
            store.allow_remote(scope, &key).await.unwrap();
        }

        let rows = allow_rows(root.path()).await.unwrap();
        assert_eq!(rows.len(), 5);
        assert_eq!(
            files_asked_for(&rows, "slack"),
            HashSet::from(["F01".to_string(), "F02".to_string()])
        );
        assert_eq!(
            files_asked_for(&rows, "discord"),
            HashSet::from(["F03".to_string()])
        );
        assert!(files_asked_for(&rows, "email").is_empty());
    }
}
