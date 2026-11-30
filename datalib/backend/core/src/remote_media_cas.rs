//! The download CAS beside the remote media store: the bytes of every URL
//! `datalib-http` fetched for a person, one file per content under
//! `system/remote_media/`, named by the lowercase hex blake3 of its bytes,
//! as every step's blob store is. Also the store's one migration
//! ([`rekey_by_blake3`]), which renamed a CAS that #655's builds keyed by
//! sha256: it needs the files, which a `datalib_store_meta::Migration`
//! cannot reach, so it runs through `ladder::apply_with`.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use datalib_sql::sql;
use datalib_store_meta::ladder::{self, Ladder, MigrationRange};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqlitePool};

/// The remote media store's ladder top: the `schema_version` a store in
/// this build's shape records.
pub const TOP: u32 = 1;

/// Under the CAS: files the migration found whose name was not the sha256
/// of their bytes. Nothing reads them; they are kept for a person to look
/// at rather than deleted.
pub const UNMATCHED_DIR: &str = "unmatched";

pub fn key(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

pub fn path(root: &Path, key: &str) -> PathBuf {
    crate::layout::remote_media_dir(root).join(key)
}

/// A `remote_media` row as a sha256 build left it.
#[derive(Debug, Clone)]
pub struct Sha256Row {
    pub url: String,
    pub sha256: String,
}

/// A file in the CAS and both hashes of its bytes.
#[derive(Debug, Clone)]
pub struct Found {
    pub name: String,
    pub sha256: String,
    pub blake3: String,
}

/// What the migration does to a sha256 store and its CAS.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Rekey {
    /// `(url, blake3)` for each row kept.
    pub rows: Vec<(String, String)>,
    /// `(url, why)` for each row deleted. A deleted row costs a fetch the
    /// next time its document is opened, the same as before the
    /// migration: the route fetches again when a row's file is gone.
    pub dropped: Vec<(String, &'static str)>,
    /// `(sha256, blake3)` for each file kept, by its old name and its new.
    pub renamed: Vec<(String, String)>,
    /// The new names of the kept files no row names.
    pub unreferenced: Vec<String>,
    /// The files whose name is not the sha256 of their bytes, moved to
    /// [`UNMATCHED_DIR`].
    pub unmatched: Vec<String>,
}

pub const FILE_MISSING: &str = "its file is not in the CAS";
pub const FILE_CHANGED: &str = "its file no longer holds the bytes it was named for";

pub fn plan(rows: &[Sha256Row], found: &[Found]) -> Rekey {
    let by_name: HashMap<&str, &Found> = found.iter().map(|f| (f.name.as_str(), f)).collect();
    let mut rekey = Rekey::default();
    for row in rows {
        match by_name.get(row.sha256.as_str()) {
            None => rekey.dropped.push((row.url.clone(), FILE_MISSING)),
            Some(f) if f.sha256 != f.name => rekey.dropped.push((row.url.clone(), FILE_CHANGED)),
            Some(f) => rekey.rows.push((row.url.clone(), f.blake3.clone())),
        }
    }
    let named: BTreeSet<&str> = rows.iter().map(|r| r.sha256.as_str()).collect();
    for f in found {
        // Written by a run of this rung that stopped before its commit.
        if f.blake3 == f.name {
            continue;
        }
        if f.sha256 != f.name {
            rekey.unmatched.push(f.name.clone());
            continue;
        }
        rekey.renamed.push((f.name.clone(), f.blake3.clone()));
        if !named.contains(f.name.as_str()) {
            rekey.unreferenced.push(f.blake3.clone());
        }
    }
    rekey.rows.sort();
    rekey.dropped.sort();
    rekey.renamed.sort();
    rekey.unreferenced.sort();
    rekey.unmatched.sort();
    rekey
}

/// The commit message of the migration, which is where a person finds
/// what it could not carry: `dolt log` on the store.
pub fn commit_message(rekey: &Rekey) -> String {
    let mut lines = vec![format!(
        "remote media: the download CAS is keyed by blake3; {} files renamed, {} rows kept",
        rekey.renamed.len(),
        rekey.rows.len()
    )];
    for (url, why) in &rekey.dropped {
        lines.push(format!("row deleted, {why}: {url}"));
    }
    for name in &rekey.unmatched {
        lines.push(format!(
            "file moved to {UNMATCHED_DIR}/, its bytes are not the sha256 it is named by: {name}"
        ));
    }
    for name in &rekey.unreferenced {
        lines.push(format!("file kept, no row names it: {name}"));
    }
    lines.join("\n")
}

/// Every file directly in the CAS, hashed both ways. A name starting
/// with `.` is a temp file a write left behind, not an entry.
fn scan(cas: &Path) -> Result<Vec<Found>> {
    let entries = match std::fs::read_dir(cas) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("list {}", cas.display())),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.with_context(|| format!("list {}", cas.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || !entry.file_type()?.is_file() {
            continue;
        }
        let bytes = std::fs::read(entry.path())
            .with_context(|| format!("read {}", entry.path().display()))?;
        found.push(Found {
            name,
            sha256: hex::encode(Sha256::digest(&bytes)),
            blake3: key(&bytes),
        });
    }
    Ok(found)
}

/// Writes each kept file under its new name beside the old one, so a
/// crash before the store's commit leaves the old names the store still
/// points at.
fn write_new_names(cas: &Path, rekey: &Rekey) -> Result<()> {
    for (old, new) in &rekey.renamed {
        let bytes = std::fs::read(cas.join(old))
            .with_context(|| format!("read {}", cas.join(old).display()))?;
        datalib_runtime::atomic::write(&cas.join(new), &bytes)
            .with_context(|| format!("write {}", cas.join(new).display()))?;
    }
    Ok(())
}

/// After the store's commit: the old names go, and the unmatched files
/// move aside. A crash before this leaves the old copies, which nothing
/// names.
fn remove_old_names(cas: &Path, rekey: &Rekey) -> Result<()> {
    for (old, _) in &rekey.renamed {
        std::fs::remove_file(cas.join(old))
            .with_context(|| format!("remove {}", cas.join(old).display()))?;
    }
    if rekey.unmatched.is_empty() {
        return Ok(());
    }
    let aside = cas.join(UNMATCHED_DIR);
    std::fs::create_dir_all(&aside).with_context(|| format!("create {}", aside.display()))?;
    for name in &rekey.unmatched {
        std::fs::rename(cas.join(name), aside.join(name))
            .with_context(|| format!("move {name} to {}", aside.display()))?;
    }
    Ok(())
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .context("the CAS's file work panicked")?
}

/// Rung 1: the CAS is keyed by blake3, and `remote_media.sha256` becomes
/// `blake3`. Run on a store at version 0, which every sha256 build left
/// with both its tables.
pub async fn rekey_by_blake3(root: &Path, pool: &SqlitePool, has_dolt: bool) -> Result<()> {
    let cas = crate::layout::remote_media_dir(root);
    let rows: Vec<Sha256Row> = sql!(
        "core.remote_media.migrate_read_sha256_rows",
        "SELECT url, sha256 FROM remote_media"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("read remote_media's sha256 rows")?
    .iter()
    .map(|r| {
        Ok(Sha256Row {
            url: r.try_get("url")?,
            sha256: r.try_get("sha256")?,
        })
    })
    .collect::<Result<_, sqlx::Error>>()
    .context("decode remote_media's sha256 rows")?;
    let found = blocking({
        let cas = cas.clone();
        move || scan(&cas)
    })
    .await?;
    let rekey = plan(&rows, &found);
    let rekey = blocking({
        let cas = cas.clone();
        move || write_new_names(&cas, &rekey).map(|()| rekey)
    })
    .await?;

    let range = MigrationRange {
        ladder: Ladder::Own,
        from: 0,
        top: TOP,
        store_bytes: std::fs::metadata(crate::layout::remote_media_db(root))
            .ok()
            .map(|m| m.len()),
    };
    let kept = rekey.rows.clone();
    let dropped: Vec<String> = rekey.dropped.iter().map(|(url, _)| url.clone()).collect();
    ladder::apply_with(
        pool,
        1,
        "the download CAS is keyed by blake3",
        &range,
        move |conn| {
            Box::pin(async move {
                sql!(
                    "core.remote_media.migrate_rename_sha256_column",
                    "ALTER TABLE remote_media RENAME COLUMN sha256 TO blake3"
                )
                .query()
                .execute(&mut *conn)
                .await?;
                for (url, blake3) in &kept {
                    sql!(
                        "core.remote_media.migrate_set_blake3",
                        "UPDATE remote_media SET blake3 = ? WHERE url = ?"
                    )
                    .query()
                    .bind(blake3)
                    .bind(url)
                    .execute(&mut *conn)
                    .await?;
                }
                for url in &dropped {
                    sql!(
                        "core.remote_media.migrate_delete_row",
                        "DELETE FROM remote_media WHERE url = ?"
                    )
                    .query()
                    .bind(url)
                    .execute(&mut *conn)
                    .await?;
                }
                Ok(())
            })
        },
    )
    .await?;
    let message = commit_message(&rekey);
    if has_dolt {
        sql!(
            "core.remote_media.migrate_commit",
            "SELECT dolt_commit('-Am', ?)"
        )
        .query()
        .bind(&message)
        .execute(pool)
        .await
        .context("commit the migration")?;
    }
    if !rekey.dropped.is_empty() || !rekey.unmatched.is_empty() {
        tracing::warn!("{message}");
    } else {
        tracing::info!("{message}");
    }
    blocking(move || remove_old_names(&cas, &rekey)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(name: &str, sha256: &str, blake3: &str) -> Found {
        Found {
            name: name.into(),
            sha256: sha256.into(),
            blake3: blake3.into(),
        }
    }

    fn row(url: &str, sha256: &str) -> Sha256Row {
        Sha256Row {
            url: url.into(),
            sha256: sha256.into(),
        }
    }

    /// Each case the migration meets: a row and its file, two rows on
    /// one file, a row with no file, a row whose file changed, a file no
    /// row names, and a file a run that stopped before its commit already
    /// wrote under its blake3, which is neither renamed nor set aside.
    #[test]
    fn the_plan_keeps_what_it_can_vouch_for_and_names_the_rest() {
        let rows = [
            row("a", "s1"),
            row("e", "s1"),
            row("b", "s2"),
            row("c", "s3"),
        ];
        let files = [
            found("s1", "s1", "b1"),
            found("s3", "sX", "bX"),
            found("s4", "s4", "b4"),
            found("b1", "s1", "b1"),
        ];
        assert_eq!(
            plan(&rows, &files),
            Rekey {
                rows: vec![("a".into(), "b1".into()), ("e".into(), "b1".into())],
                dropped: vec![("b".into(), FILE_MISSING), ("c".into(), FILE_CHANGED)],
                renamed: vec![("s1".into(), "b1".into()), ("s4".into(), "b4".into())],
                unreferenced: vec!["b4".into()],
                unmatched: vec!["s3".into()],
            }
        );
    }

    /// The key is blake3's lowercase hex, as the blob store's is.
    #[test]
    fn the_key_is_lowercase_blake3_hex() {
        assert_eq!(
            key(b""),
            "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"
        );
    }
}
