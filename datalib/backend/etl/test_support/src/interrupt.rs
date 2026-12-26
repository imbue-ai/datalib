//! The interruption test: a download cut off at any request and then run
//! again ends with the store an uninterrupted run leaves.
//!
//! A download is correct under interruption only if what is left to do
//! can be worked out from the store alone, wherever the run stopped
//! (docs/dev/data_architecture_ingestion.md, "What is left to fetch"). This cuts a replayed run off at each
//! request in turn, two ways, and checks that. It commits the store at
//! the cut, including what the run had not sealed, so a download that
//! leans on "the unsealed tail is discarded" fails it.
//!
//! Run it twice per provider: from an empty store, and from the store an
//! earlier run left ([`Rig::earlier`]) against a tape where upstream has
//! changed. A download can pass every cut of a first sync and fail the
//! second kind, with bugs that cannot show until something is already
//! stored.
//!
//! Playback only: the cut is made where a replayed request is served.

use std::path::Path;

use anyhow::{bail, Context, Result};
use async_trait::async_trait;

use datalib_etl::stop::StopFlag;
use datalib_etl::store_handle::RawStoreHandle;
use datalib_etl_web::interrupt::{run, How};
use datalib_sql::{sql_id, Sql};

use crate::copy_tree;

/// One provider's download, as the test needs to drive it.
#[async_trait]
pub trait Rig: Sync {
    type Store: RawStoreHandle + Send + Sync;

    /// The folder whose store the download starts from; none for a first
    /// sync. A first sync cannot show a bug that needs something already
    /// stored (a changed item, a widened range), so a provider also runs
    /// the check from the store an earlier run left, against a tape where
    /// upstream has since moved.
    fn earlier(&self) -> Option<&Path> {
        None
    }

    /// Open the raw store under `dir`, as a writer.
    async fn open(&self, dir: &Path) -> Result<Self::Store>;

    /// One whole download against the playback tape, reading `stop`.
    /// Every run must use the same pinned now.
    async fn download(&self, store: &Self::Store, stop: StopFlag) -> Result<()>;

    /// The mirrored content, as text to compare: the data tables, in a
    /// fixed order. Not attempt counts or their stamps, which a run that
    /// was cut off legitimately has more of.
    async fn contents(&self, store: &Self::Store) -> Result<String>;
}

/// [`cuts_resume`] at every request.
pub async fn every_cut_resumes(rig: &impl Rig, scratch: &Path) -> Result<()> {
    cuts_resume(rig, scratch, |n| (1..=n).collect()).await
}

/// Cut a download off at each request `which` picks out of the `n` an
/// uninterrupted run makes, once by each [`How`], run it again, and
/// require the store an uninterrupted run leaves. `scratch` is a directory
/// to work in.
pub async fn cuts_resume(
    rig: &impl Rig,
    scratch: &Path,
    which: impl Fn(u64) -> Vec<u64>,
) -> Result<()> {
    for how in [How::Kill, How::Stop] {
        let scratch = scratch.join(format!("cuts-{how:?}"));
        cuts_of_one_kind_resume(rig, how, &scratch, &which)
            .await
            .with_context(|| format!("{how:?}"))?;
    }
    Ok(())
}

async fn cuts_of_one_kind_resume(
    rig: &impl Rig,
    how: How,
    scratch: &Path,
    which: impl Fn(u64) -> Vec<u64>,
) -> Result<()> {
    let whole = scratch.join("whole");
    let n = one_run(rig, &whole, None, how)
        .await
        .context("the uninterrupted run")?;
    let want = read_back(rig, &whole).await?;
    if want.trim().is_empty() {
        bail!("the uninterrupted run mirrored nothing, so there is nothing to compare");
    }
    one_run(rig, &whole, None, how)
        .await
        .context("a second uninterrupted run")?;
    let again = read_back(rig, &whole).await?;
    if again != want {
        bail!(
            "a second run over an unchanged upstream changed the store: {}",
            first_difference(&want, &again)
        );
    }

    for k in which(n) {
        let dir = scratch.join(format!("cut-{k}"));
        one_run(rig, &dir, Some(k), how)
            .await
            .with_context(|| format!("the run cut off at request {k} of {n}"))?;
        one_run(rig, &dir, None, how)
            .await
            .with_context(|| format!("the run after a cut at request {k} of {n}"))?;
        let got = read_back(rig, &dir).await?;
        if got != want {
            bail!(
                "cut off at request {k} of {n} ({how:?}) and run again, the store differs \
                 from an uninterrupted run's: {}",
                first_difference(&want, &got)
            );
        }
    }
    Ok(())
}

/// One download nothing cuts off, into the store under `dir`.
pub async fn run_whole(rig: &impl Rig, dir: &Path) -> Result<()> {
    one_run(rig, dir, None, How::Stop).await.map(|_| ())
}

/// Commit whatever the store holds, sealed or not, and close it: a
/// download that leans on "the unsealed tail is discarded" fails.
pub async fn seal(store: &(impl RawStoreHandle + Sync)) -> Result<()> {
    let sealed = store.commit_all("test").await;
    store.close_all().await;
    sealed.context("seal the store")
}

/// Opens, downloads (cut at `at`), seals. Returns the requests made. A
/// run that was cut may end either way; one that was not must succeed.
async fn one_run(rig: &impl Rig, dir: &Path, at: Option<u64>, how: How) -> Result<u64> {
    if !dir.exists() {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        if let Some(earlier) = rig.earlier() {
            copy_tree(earlier, dir);
        }
    }
    let store = rig.open(dir).await.context("open the store")?;
    let stop = StopFlag::new();
    let ran = run(at, how, stop.clone(), rig.download(&store, stop)).await;
    let sealed = seal(&store).await;
    if at.is_none() {
        match ran.finished {
            Some(Ok(())) => {}
            Some(Err(e)) => return Err(e.context("the download failed")),
            None => bail!("a run nothing cut off did not finish"),
        }
    }
    sealed?;
    Ok(ran.requests)
}

/// What the store under `dir` holds, once it is sealed.
pub async fn read_back<R: Rig>(rig: &R, dir: &Path) -> Result<String> {
    let store = rig.open(dir).await.context("open the store")?;
    let out = rig.contents(&store).await;
    store.close_all().await;
    out
}

fn first_difference(want: &str, got: &str) -> String {
    let (mut w, mut g) = (want.lines(), got.lines());
    let mut line = 0;
    loop {
        line += 1;
        match (w.next(), g.next()) {
            (Some(a), Some(b)) if a == b => continue,
            (None, None) => return "no line differs".to_string(),
            (a, b) => {
                let show = |s: Option<&str>| match s {
                    Some(s) => s.chars().take(300).collect::<String>(),
                    None => "<nothing>".to_string(),
                };
                return format!(
                    "line {line}: uninterrupted has `{}`, this has `{}`",
                    show(a),
                    show(b)
                );
            }
        }
    }
}

/// The rows of `tables`, one JSON object per line under a line naming
/// each table, ordered by every column: what a [`Rig::contents`] returns.
pub async fn dump_tables(pool: &sqlx::SqlitePool, tables: &[&str]) -> Result<String> {
    use sqlx::{Column, Row, TypeInfo, ValueRef};
    let mut out = String::new();
    for table in tables {
        out.push_str(&format!("== {table}\n"));
        // Audited: `table` is a name the calling test wrote, never data.
        let sql = Sql::dynamic(
            sql_id!("etl.test_support.dump_table_rows"),
            format!("SELECT * FROM \"{table}\""),
        );
        let rows = sql
            .query()
            .fetch_all(pool)
            .await
            .with_context(|| format!("read {table}"))?;
        let mut lines: Vec<String> = Vec::with_capacity(rows.len());
        for row in &rows {
            let mut fields = serde_json::Map::new();
            for (i, col) in row.columns().iter().enumerate() {
                let raw = row.try_get_raw(i)?;
                let value = if raw.is_null() {
                    serde_json::Value::Null
                } else {
                    match raw.type_info().name() {
                        "INTEGER" => row.try_get::<i64, _>(i)?.into(),
                        "REAL" => row.try_get::<f64, _>(i)?.into(),
                        "BLOB" => {
                            let bytes = row.try_get::<Vec<u8>, _>(i)?;
                            String::from_utf8_lossy(&bytes).into_owned().into()
                        }
                        _ => row.try_get::<String, _>(i)?.into(),
                    }
                };
                fields.insert(col.name().to_string(), value);
            }
            lines.push(serde_json::Value::Object(fields).to_string());
        }
        lines.sort();
        for line in lines {
            out.push_str(&line);
            out.push('\n');
        }
    }
    Ok(out)
}

/// The version each row of `tables` is held at, and whether it was ever
/// fetched, from their sidecars.
pub async fn dump_held(pool: &sqlx::SqlitePool, tables: &[&str]) -> Result<String> {
    let mut out = String::new();
    for table in tables {
        out.push_str(&format!("== {table} held\n"));
        // Audited: `table` is a name the calling test wrote, never data.
        let rows: Vec<(String, bool, Option<String>)> = Sql::dynamic(
            sql_id!("etl.test_support.dump_held"),
            format!(
                "SELECT id, fetched_at_utc IS NOT NULL, held_version \
                 FROM {table}_bookkeeping ORDER BY id"
            ),
        )
        .query_as()
        .fetch_all(pool)
        .await
        .with_context(|| format!("read what {table} holds"))?;
        for (id, fetched, held) in rows {
            out.push_str(&format!("{id} fetched={fetched} @ {held:?}\n"));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    use datalib_etl::entity_store::EntityStore;
    use datalib_sql::test_sql;

    /// A toy download in the shape the bugs had: it stores an item's
    /// "have it" row in one transaction and the item's detail in a later
    /// one, and skips an item it has a row for. Cut between the two, it
    /// never fetches the detail. The check has to catch that.
    struct RowDoublesAsDone {
        detail_with_the_row: bool,
    }

    #[async_trait]
    impl Rig for RowDoublesAsDone {
        type Store = EntityStore;

        async fn open(&self, dir: &Path) -> Result<Self::Store> {
            EntityStore::open(
                &dir.join("s.doltlite_db"),
                &[
                    "CREATE TABLE IF NOT EXISTS items (id TEXT PRIMARY KEY)",
                    "CREATE TABLE IF NOT EXISTS details (id TEXT PRIMARY KEY, body TEXT)",
                ],
            )
            .await
        }

        async fn download(&self, store: &Self::Store, _stop: StopFlag) -> Result<()> {
            let pool = store.pool();
            use datalib_etl_web::http::{latchkey_curl, HttpRequest, HttpService};
            let get = |path: &str| {
                let req = HttpRequest::get(
                    HttpService::Github,
                    format!("https://api.example.test/{path}"),
                );
                async move { latchkey_curl(&req).await }
            };
            get("items").await?;
            for id in ["picard", "riker"] {
                let have: Option<String> = if self.detail_with_the_row {
                    test_sql!("SELECT id FROM details WHERE id = ?")
                        .query_scalar()
                        .bind(id)
                        .fetch_optional(pool)
                        .await?
                } else {
                    test_sql!("SELECT id FROM items WHERE id = ?")
                        .query_scalar()
                        .bind(id)
                        .fetch_optional(pool)
                        .await?
                };
                if have.is_some() {
                    continue;
                }
                test_sql!("INSERT OR IGNORE INTO items VALUES (?)")
                    .query()
                    .bind(id)
                    .execute(pool)
                    .await?;
                get(&format!("items/{id}")).await?;
                test_sql!("INSERT OR REPLACE INTO details VALUES (?, 'log')")
                    .query()
                    .bind(id)
                    .execute(pool)
                    .await?;
            }
            Ok(())
        }

        async fn contents(&self, store: &Self::Store) -> Result<String> {
            dump_tables(store.pool(), &["items", "details"]).await
        }
    }

    fn tape(dir: &Path) -> std::path::PathBuf {
        use datalib_etl_web::http::{fixture_key, HttpRequest, HttpService};
        let root = dir.join("tape");
        for path in ["items", "items/picard", "items/riker"] {
            let req = HttpRequest::get(
                HttpService::Github,
                format!("https://api.example.test/{path}"),
            );
            let file = root.join("github").join(fixture_key(&req));
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            let answer = datalib_etl_web::http::HttpResponse {
                status: 200,
                headers: Default::default(),
                body: "{}".into(),
                duration_ms: 0,
            };
            std::fs::write(file, serde_json::to_vec(&answer).unwrap()).unwrap();
        }
        root
    }

    #[tokio::test]
    async fn a_download_whose_row_doubles_as_done_fails_and_one_that_asks_what_it_holds_passes() {
        let d = tempfile::tempdir().unwrap();
        let tape = tape(d.path());
        datalib_etl_web::playback::scope(&tape, async {
            let broken = RowDoublesAsDone {
                detail_with_the_row: false,
            };
            for how in [How::Kill, How::Stop] {
                let scratch = d.path().join(format!("broken-{how:?}"));
                let err = cuts_of_one_kind_resume(&broken, how, &scratch, |n| (1..=n).collect())
                    .await
                    .expect_err("a detail skipped for good must be caught");
                assert!(format!("{err:#}").contains("the store differs"), "{err:#}");
            }
            let sound = RowDoublesAsDone {
                detail_with_the_row: true,
            };
            every_cut_resumes(&sound, &d.path().join("sound"))
                .await
                .unwrap();
        })
        .await;
    }

    /// Two runs in flight at once each count and cut only their own
    /// requests: the cut one is not finished by the other's tape, and the
    /// whole one is not cut by the other's count.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cut_reaches_only_the_run_it_was_made_for() {
        use datalib_etl_web::http::{latchkey_curl, HttpError, HttpRequest, HttpService};
        use datalib_etl_web::playback::{self, Playback};
        let d = tempfile::tempdir().unwrap();
        let tape = tape(d.path());
        let three = || async {
            for path in ["items", "items/picard", "items/riker"] {
                let url = format!("https://api.example.test/{path}");
                latchkey_curl(&HttpRequest::get(HttpService::Github, url)).await?;
            }
            Ok::<_, HttpError>(())
        };
        // The delay only keeps both runs in flight together.
        let paced = || Playback::at(&tape).delay(std::time::Duration::from_millis(20));
        let (cut, whole) = tokio::join!(
            playback::scope(paced(), run(Some(1), How::Stop, StopFlag::new(), three())),
            playback::scope(paced(), run(None, How::Stop, StopFlag::new(), three())),
        );
        assert!(
            matches!(cut.finished, Some(Err(HttpError::Interrupted { .. }))),
            "{:?}",
            cut.finished
        );
        assert_eq!(cut.requests, 1);
        assert!(
            matches!(whole.finished, Some(Ok(()))),
            "{:?}",
            whole.finished
        );
        assert_eq!(whole.requests, 3);
    }
}
