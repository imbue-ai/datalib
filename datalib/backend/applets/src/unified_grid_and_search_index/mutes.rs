//! The mutes store's one writer (`problem_mutes/README.md`), `POST
//! /problems/mute`, and what the search reads of it: which rows `muted:`
//! keeps, and which to mark.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use datalib_columns::{Chip, ChipKind};
use datalib_decided_how::DecidedHow;
use datalib_problem_mutes::MuteRow;
use datalib_unified_grid_and_search_index::query::ParsedQuery;
use datalib_unified_grid_and_search_index::search::SearchRow;
use serde::Deserialize;
use sqlx::sqlite::SqlitePool;

use super::Index;

/// The store, opened when the applet starts if an earlier mute made it,
/// else on the first mute, and held, with its writer lock, from then on.
/// The open at start climbs `LADDER`, which a search's own read of it
/// (`read_published`) needs: it takes no lock, as `datalib-applet search`
/// beside a running app must not. A root
/// nobody muted anything in never gets the file. Whether it is there is
/// asked once, at startup: this applet is its one writer, so nothing else
/// makes it later, and no request reaches the filesystem.
#[derive(Clone)]
pub struct Mutes {
    path: Arc<PathBuf>,
    present_at_start: bool,
    pool: Arc<tokio::sync::Mutex<Option<SqlitePool>>>,
}

impl Mutes {
    pub fn new(data_root: &Path) -> Self {
        let path = datalib_problem_mutes::store_path(data_root);
        Mutes {
            present_at_start: path.exists(),
            path: Arc::new(path),
            pool: Arc::default(),
        }
    }

    /// The pool, opening the store if `create` or if it is already
    /// there; `None` when it is not and need not be.
    async fn pool(&self, create: bool) -> Result<Option<SqlitePool>> {
        let mut held = self.pool.lock().await;
        if let Some(pool) = held.as_ref() {
            return Ok(Some(pool.clone()));
        }
        if !create && !self.present_at_start {
            return Ok(None);
        }
        let pool = datalib_etl::doltlite_raw::open_curated(
            &self.path,
            datalib_problem_mutes::DDL,
            datalib_store_meta::StoreKind::ProblemMutes,
            datalib_problem_mutes::LADDER,
        )
        .await
        .with_context(|| format!("open {}", self.path.display()))?;
        *held = Some(pool.clone());
        Ok(Some(pool))
    }

    /// Opens, and so climbs to this build's shape, a store an earlier run
    /// made. `serve` calls it before the applet says it is ready.
    pub async fn open_at_start(&self) -> Result<()> {
        self.pool(false).await.map(|_| ())
    }

    /// Mutes or unmutes `ids` in one commit, which publishes it.
    pub async fn set(&self, ids: &[String], muted: bool, agent: Option<&str>) -> Result<()> {
        let pool = self
            .pool(true)
            .await?
            .context("the mutes store did not open")?;
        let n = ids.len();
        let s = if n == 1 { "" } else { "s" };
        if muted {
            let how = if agent.is_some() {
                DecidedHow::Agent
            } else {
                DecidedHow::Manual
            };
            let now = datalib_time::IsoOffsetTimestamp::now_local().to_rfc3339();
            datalib_problem_mutes::mute(&pool, ids, how, agent, &datalib_time::split_stamp(&now))
                .await?;
            datalib_etl::doltlite_raw::commit_run(&pool, &format!("mute {n} problem{s}")).await?;
        } else {
            datalib_problem_mutes::unmute(&pool, ids).await?;
            datalib_etl::doltlite_raw::commit_run(&pool, &format!("unmute {n} problem{s}")).await?;
        }
        Ok(())
    }
}

/// `parsed` with the muted problems its `muted:` terms read, and the key
/// its results are cached under: a search after a mute is a new search.
pub async fn with_muted(
    root: &Path,
    q: &str,
    parsed: ParsedQuery,
) -> Result<(ParsedQuery, String), String> {
    if !parsed.asks_muted() {
        return Ok((parsed, q.to_string()));
    }
    let mut muted: Vec<String> = read(root).await?.into_keys().collect();
    muted.sort();
    let key = format!("{q}\u{1f}muted={}", muted.join(","));
    Ok((parsed.with_muted(&muted), key))
}

async fn read(root: &Path) -> Result<HashMap<String, MuteRow>, String> {
    datalib_problem_mutes::read_published(root)
        .await
        .map_err(|e| format!("could not read which problems are muted: {e:#}"))
}

/// Says of each problem among `rows` whether a person muted it.
pub async fn mark(root: &Path, rows: &mut [SearchRow]) -> Result<(), String> {
    if rows.iter().all(|r| r.severity.is_none()) {
        return Ok(());
    }
    let mutes = read(root).await?;
    for row in rows.iter_mut().filter(|r| r.severity.is_some()) {
        let mute = mutes.get(&row.uuid);
        row.muted = Some(mute.map_or("no", |_| "yes").to_string());
        row.muted_chip = mute.map(chip).into_iter().collect();
    }
    Ok(())
}

/// Which of `uuids` a person muted.
pub async fn among(root: &Path, uuids: &[&str]) -> Result<HashSet<String>, String> {
    if uuids.is_empty() {
        return Ok(HashSet::new());
    }
    let mutes = read(root).await?;
    Ok(uuids
        .iter()
        .filter(|u| mutes.contains_key(**u))
        .map(|u| u.to_string())
        .collect())
}

/// A muted row's chip: who muted it and when, on hover.
fn chip(mute: &MuteRow) -> Chip {
    let who = match (mute.decided_how, mute.agent.as_deref()) {
        (DecidedHow::Agent, Some(agent)) => format!("the agent {agent}"),
        (DecidedHow::Agent, None) => "an agent".to_string(),
        (DecidedHow::Manual, _) => "you".to_string(),
    };
    let when = datalib_time::join_stamp(&mute.muted_at_utc, mute.tz_offset.as_deref());
    Chip {
        kind: ChipKind::Metric,
        text: "MUTED".into(),
        title: format!(
            "Muted by {who} at {when}: it counts toward nothing until it changes or is unmuted"
        ),
    }
}

#[derive(Debug, Deserialize)]
pub struct MuteBody {
    /// The problems' nodes.
    pub uuids: Vec<String>,
    /// `false` unmutes.
    pub muted: bool,
    /// The agent muting on a person's behalf; absent for the person.
    pub agent: Option<String>,
}

/// The most ids one request names: more than a grid selects, and short of
/// a body that is a mistake.
const MAX_IDS: usize = 100_000;

/// `POST /problems/mute`: `{uuids, muted, agent?}`.
pub async fn handler(
    State(s): State<Index>,
    Json(body): Json<MuteBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    if body.uuids.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "name at least one problem in `uuids`".into(),
        ));
    }
    if body.uuids.len() > MAX_IDS {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("at most {MAX_IDS} problems at a time"),
        ));
    }
    let agent = body
        .agent
        .as_deref()
        .map(str::trim)
        .filter(|a| !a.is_empty());
    s.mutes
        .set(&body.uuids, body.muted, agent)
        .await
        .map_err(|e| {
            tracing::error!(error = %format!("{e:#}"), "could not change the mutes");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("could not change the mutes: {e:#}"),
            )
        })?;
    Ok(Json(serde_json::json!({
        "muted": body.muted,
        "uuids": body.uuids,
    })))
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::tests::{groups, index_over, search};
    use super::*;

    /// The shape a search's read requires is the one this applet's open
    /// gives the store.
    #[test]
    fn the_readers_shape_is_the_one_the_writer_gives() {
        assert_eq!(
            datalib_problem_mutes::shape(),
            datalib_etl::doltlite_raw::curated_shape(
                datalib_problem_mutes::DDL,
                datalib_problem_mutes::LADDER
            )
        );
    }

    /// A mutes store as a build before rung 1 left it, muting `ids`.
    pub(in super::super) async fn store_before_rung_1(data_root: &Path, ids: &[&str]) {
        let path = datalib_problem_mutes::store_path(data_root);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let before = datalib_problem_mutes::DDL[0]
            .replace("decided_how", "muted_how")
            .replace("node_uuid", "problem_uuid");
        let pool = datalib_etl::doltlite_raw::open_curated(
            &path,
            &[before.as_str()],
            datalib_store_meta::StoreKind::ProblemMutes,
            &[],
        )
        .await
        .unwrap();
        for id in ids {
            datalib_sql::test_sql!(
                "INSERT INTO mutes (problem_uuid, muted_how, muted_at_utc) \
                 VALUES (?, 'manual', '2370-01-01T00:00:00Z')"
            )
            .query()
            .bind(*id)
            .execute(&pool)
            .await
            .unwrap();
        }
        datalib_etl::doltlite_raw::commit_run(&pool, "a store before rung 1")
            .await
            .unwrap();
        pool.close().await;
    }

    /// A store from before rung 1 keeps its mutes, each naming its
    /// problem's node, once this applet opens it; until then a search's
    /// read refuses it.
    #[tokio::test]
    async fn a_store_from_before_rung_1_is_refused_then_climbed() {
        let root = tempfile::tempdir().unwrap();
        store_before_rung_1(root.path(), &["warp-core"]).await;
        assert!(read(root.path()).await.is_err());

        let mutes = Mutes::new(root.path());
        mutes.open_at_start().await.unwrap();
        let node = datalib_id::problem_node_id("warp-core");
        let held = read(root.path()).await.unwrap();
        assert_eq!(held.keys().collect::<Vec<_>>(), [&node]);
        assert_eq!(held[&node].decided_how, DecidedHow::Manual);
        let pool = mutes.pool.lock().await.take();
        if let Some(pool) = pool {
            pool.close().await;
        }
    }

    /// Each group's count, by the values of the columns it is grouped by.
    async fn counted(s: &Index, q: &str, by: &str) -> Vec<(Vec<String>, u64)> {
        let answer = groups(s, q, by).await;
        assert!(answer.errors.is_empty(), "{:?}", answer.errors);
        assert!(answer.refused.is_empty(), "{:?}", answer.refused);
        assert!(!answer.truncated);
        answer
            .groups
            .into_iter()
            .map(|g| (g.values.into_iter().flatten().collect(), g.count))
            .collect()
    }

    /// A number beside a source or a step is the groups of one search, and
    /// a double-click on it runs that search for the one source or step
    /// (`ui/src/cards/problems.ts`): the two are the same problems, muted
    /// ones left out of both.
    #[tokio::test]
    async fn every_count_is_the_problems_its_search_lists() {
        let root = tempfile::tempdir().unwrap();
        datalib_search_fixture::copy_grid_index(root.path());
        let s = index_over(root.path()).await;
        let listed = search(&s, "kind:Problem muted:no", None, 1_000, None).await;
        assert!(listed.total > 5, "the fixture has problems to count");
        // One in no document said nothing, and two in one chat each listed
        // what is above the chat twice.
        for row in &listed.rows {
            assert!(!row.snippet.is_empty(), "no message: {row:?}");
            let above: HashSet<&str> = row.above.iter().map(|n| n.uuid.as_str()).collect();
            assert_eq!(above.len(), row.above.len(), "twice above: {row:?}");
        }
        let muted = listed.rows[0].clone();
        s.mutes
            .set(std::slice::from_ref(&muted.uuid), true, None)
            .await
            .unwrap();

        for (by, key) in [
            ("source_ref,severity", "source"),
            ("step_id,severity", "step"),
        ] {
            let counts = counted(&s, "kind:Problem muted:no", by).await;
            assert_eq!(
                counts.iter().map(|(_, n)| n).sum::<u64>(),
                listed.total - 1,
                "every problem has a {key}"
            );
            for (values, count) in counts {
                let [of, severity] = &values[..] else {
                    panic!("a problem without its {key} or severity: {values:?}");
                };
                let q = format!("kind:Problem {key}:{of} muted:no severity:{severity}");
                let list = search(&s, &q, None, 1_000, None).await;
                assert_eq!(list.total, count, "{q}");
                assert!(list.rows.iter().all(|r| r.uuid != muted.uuid), "{q}");
            }
        }
        drop(root);
    }

    #[tokio::test]
    async fn a_muted_problem_stays_marked_and_muted_terms_keep_or_leave_it() {
        let root = tempfile::tempdir().unwrap();
        datalib_search_fixture::copy_grid_index(root.path());
        let s = index_over(root.path()).await;
        let store = datalib_problem_mutes::store_path(root.path());
        let found = |q: &'static str| {
            let s = s.clone();
            async move { search(&s, q, None, 1_000, None).await }
        };
        let all = found("kind:Problem").await;
        assert!(all.rows.iter().all(|r| r.muted.as_deref() == Some("no")));
        assert_eq!(found("muted:yes").await.total, 0);
        assert!(!store.exists(), "reading made the store");

        let in_document = all.rows.iter().find(|r| r.document_uuid.is_some()).unwrap();
        let body = |muted| MuteBody {
            uuids: vec![in_document.uuid.clone()],
            muted,
            agent: None,
        };
        let _ = handler(State(s.clone()), Json(body(true))).await.unwrap();
        let marked = found("kind:Problem").await;
        assert_eq!(marked.total, all.total, "a muted problem is still listed");
        let only = found("muted:yes").await;
        assert_eq!(only.total, 1);
        assert_eq!(only.rows[0].uuid, in_document.uuid);
        let chip = &only.rows[0].muted_chip[0];
        assert!(chip.title.starts_with("Muted by you at "), "{}", chip.title);
        assert_eq!(found("kind:Problem muted:no").await.total, all.total - 1);
        assert_eq!(found("kind:Problem -muted:yes").await.total, all.total - 1);
        let documents = found("is:document").await.total;
        assert_eq!(found("is:document muted:no").await.total, documents);
        assert!(!found("muted:sometimes").await.refused.is_empty());

        let document = in_document.document_uuid.clone().unwrap();
        let banner = s.repo.document_problems(&document).await.unwrap();
        assert!(banner.iter().any(|p| p.uuid == in_document.uuid));
        let uuids: Vec<&str> = banner.iter().map(|p| p.uuid.as_str()).collect();
        let muted = among(root.path(), &uuids).await.unwrap();
        assert_eq!(muted, HashSet::from([in_document.uuid.clone()]));

        let _ = handler(State(s.clone()), Json(body(false))).await.unwrap();
        assert_eq!(found("muted:yes").await.total, 0);
        let none = MuteBody {
            uuids: Vec::new(),
            ..body(true)
        };
        let refused = handler(State(s.clone()), Json(none)).await;
        assert_eq!(refused.unwrap_err().0, StatusCode::BAD_REQUEST);
    }
}
