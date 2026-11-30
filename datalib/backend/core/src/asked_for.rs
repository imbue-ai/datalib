//! The files a person asked one source to fetch despite its size limit:
//! the `record` rows of the remote-media store, which `datalib-http`
//! writes and that source's ingest step reads here, read-only, at the
//! commit `main` names.

use std::collections::HashSet;
use std::path::Path;

use anyhow::{Context, Result};
use app_schema::remote_media::{parse_record_key, AllowScope};
use datalib_sql::sql;

/// The ids of the files `source_id` was asked to fetch, as its download
/// and its render name them. Empty where the store has nothing to read:
/// a root the app never opened has no file, and a file the app has only
/// just created has no commit.
pub async fn files_asked_for(root: &Path, source_id: &str) -> Result<HashSet<String>> {
    let path = crate::layout::remote_media_db(root);
    if !std::fs::metadata(&path).is_ok_and(|m| m.len() > 0) {
        return Ok(HashSet::new());
    }
    let main = datalib_pin::open_reader(&path)
        .await
        .with_context(|| format!("open {}", path.display()))?;
    let head = datalib_pin::head(&main).await;
    main.close().await;
    let Some(pin) = head? else {
        return Ok(HashSet::new());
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
        let keys: Vec<String> = sql!(
            "core.list_record_allows",
            "SELECT key FROM remote_media_allow WHERE scope = ?"
        )
        .query_scalar()
        .bind(AllowScope::Record.as_str())
        .fetch_all(&pool)
        .await?;
        anyhow::Ok(keys)
    };
    let keys = read.await;
    pool.close().await;
    Ok(keys?
        .iter()
        .filter_map(|key| parse_record_key(key))
        .filter(|(source, _)| *source == source_id)
        .map(|(_, ref_id)| ref_id.to_string())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_store::AppStore;
    use crate::repo::AppRepo;
    use app_schema::remote_media::record_key;

    /// A step reads only its own source's `record` rows.
    #[tokio::test]
    async fn reads_the_record_rows_of_one_source() {
        let root = tempfile::tempdir().unwrap();
        assert!(files_asked_for(root.path(), "slack")
            .await
            .unwrap()
            .is_empty());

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

        let got = files_asked_for(root.path(), "slack").await.unwrap();
        assert_eq!(got, HashSet::from(["F01".to_string(), "F02".to_string()]));
        let got = files_asked_for(root.path(), "discord").await.unwrap();
        assert_eq!(got, HashSet::from(["F03".to_string()]));
        assert!(files_asked_for(root.path(), "email")
            .await
            .unwrap()
            .is_empty());
    }
}
