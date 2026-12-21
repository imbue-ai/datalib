//! What a person let a source load or fetch: the rows of the
//! remote-media store, which `datalib-http` writes and a source's ingest
//! step reads here, read-only, at the commit `main` names.
//! `app_schema::remote_media::covering` judges what a row covers, and
//! `files_asked_for` picks out the files a person asked one source for.
//! The same store also lists what the server's retired proxy kept
//! ([`kept`]), which a download takes before asking a host again.

use std::path::Path;

use anyhow::{Context, Result};
use app_schema::remote_media::allow::RemoteMediaAllowRow;
use app_schema::remote_media::media::RemoteMediaRow;
use app_schema::remote_media::Kept;
use datalib_sql::{sql, Sql};
use sqlx::sqlite::SqliteRow;
use sqlx::Row;

/// Every allow row. None where the store has nothing to read: a root the
/// app never opened has no file, and a file the app has only just
/// created has no commit.
pub async fn allow_rows(root: &Path) -> Result<Vec<RemoteMediaAllowRow>> {
    let read = sql!(
        "core.read_remote_media_allows",
        "SELECT allow_uuid, scope, key, created_at_utc, tz_offset FROM remote_media_allow"
    );
    rows_at_main(root, read, |r| {
        Ok(RemoteMediaAllowRow {
            allow_uuid: r.try_get("allow_uuid")?,
            scope: r.try_get("scope")?,
            key: r.try_get("key")?,
            created_at_utc: r.try_get("created_at_utc")?,
            tz_offset: r.try_get("tz_offset")?,
        })
    })
    .await
}

/// What the retired proxy kept under `system/remote_media/`. Empty once
/// that folder is gone, without opening the store.
pub async fn kept(root: &Path) -> Result<Kept> {
    let dir = crate::layout::remote_media_dir(root);
    if !dir.is_dir() {
        return Ok(Kept::default());
    }
    let read = sql!(
        "core.read_remote_media_kept",
        "SELECT url, sha256, content_type, byte_size, fetched_at_utc, tz_offset FROM remote_media"
    );
    let rows = rows_at_main(root, read, |r| {
        Ok(RemoteMediaRow {
            url: r.try_get("url")?,
            sha256: r.try_get("sha256")?,
            content_type: r.try_get("content_type")?,
            byte_size: r.try_get("byte_size")?,
            fetched_at_utc: r.try_get("fetched_at_utc")?,
            tz_offset: r.try_get("tz_offset")?,
        })
    })
    .await?;
    Ok(Kept {
        dir,
        by_url: rows.into_iter().map(|r| (r.url.clone(), r)).collect(),
    })
}

/// `read`'s rows at the commit `main` names, each made by `row`.
async fn rows_at_main<T>(
    root: &Path,
    read: Sql,
    row: impl Fn(&SqliteRow) -> Result<T>,
) -> Result<Vec<T>> {
    let path = crate::layout::remote_media_db(root);
    if !std::fs::metadata(&path).is_ok_and(|m| m.len() > 0) {
        return Ok(Vec::new());
    }
    let main = datalib_pin::open_reader_on_main(&path)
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
    let rows = async {
        let meta = datalib_store_meta::read(&pool).await?;
        datalib_store_meta::require(
            &path,
            None,
            meta.as_ref(),
            &crate::app_store::remote_media_shape(),
        )?;
        let rows = read.query().fetch_all(&pool).await?;
        rows.iter().map(&row).collect::<Result<Vec<_>>>()
    }
    .await;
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

    /// A download reads what the proxy kept by URL, with where its bytes
    /// are; a name that is not a SHA-256 names no file; nothing is read
    /// once the folder is gone.
    #[tokio::test]
    async fn a_step_reads_what_the_proxy_kept() {
        let root = tempfile::tempdir().unwrap();
        let store = AppStore::open(root.path()).await.unwrap();
        let sha = "ab".repeat(32);
        for (url, sha256) in [
            ("https://cdn.example/a.png", sha.as_str()),
            ("https://cdn.example/b.png", "../../etc/passwd"),
        ] {
            store
                .record_kept(RemoteMediaRow {
                    url: url.into(),
                    sha256: sha256.into(),
                    content_type: "image/png".into(),
                    byte_size: 3,
                    fetched_at_utc: "2369-04-12T00:00:00.000000+00:00".into(),
                    tz_offset: Some("+00:00".into()),
                })
                .await
                .unwrap();
        }
        assert!(kept(root.path()).await.unwrap().by_url.is_empty());

        let dir = crate::layout::remote_media_dir(root.path());
        std::fs::create_dir_all(&dir).unwrap();
        let kept = kept(root.path()).await.unwrap();
        assert_eq!(
            kept.of("https://cdn.example/a.png"),
            Some((dir.join(&sha), "image/png"))
        );
        assert_eq!(kept.of("https://cdn.example/b.png"), None);
        assert_eq!(kept.of("https://cdn.example/c.png"), None);
    }
}
