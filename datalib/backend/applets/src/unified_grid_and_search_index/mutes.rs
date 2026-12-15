//! The mutes store's one writer (`problem_mutes/README.md`): `POST
//! /problems/mute`, and what `/problems` reads to show a row as muted and
//! to keep or leave out the muted ones (`muted:`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use datalib_columns::{Chip, ChipKind};
use datalib_decided_how::DecidedHow;
use datalib_problem_mutes::MuteRow;
use datalib_unified_grid_and_search_index::problems::Ids;
use serde::Deserialize;
use sqlx::sqlite::SqlitePool;

use super::Index;

/// The store, opened when the applet starts if an earlier mute made it,
/// else on the first mute, and held, with its writer lock, from then on.
/// The open at start climbs `LADDER`, so `datalib-http`'s read of it
/// (`read_published`) is refused only until this applet is up. A root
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

    pub async fn all(&self) -> Result<HashMap<String, MuteRow>> {
        match self.pool(false).await? {
            Some(pool) => datalib_problem_mutes::read_all(&pool).await,
            None => Ok(HashMap::new()),
        }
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

/// What a `muted:` term asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MutedFilter {
    /// `muted:yes`: only the muted rows.
    Only,
    /// `muted:no` or `-muted:yes`: every row but the muted ones.
    Hide,
}

pub const KEY: &str = "muted";
pub const WORDS: &[&str] = &["yes", "no"];

/// `q` with its `muted:` terms taken out, and what they asked for. The
/// index has no column for a mute, so the term is read here; every other
/// token is handed on as written. A value other than yes or no, or two
/// terms that disagree, is refused as a misspelled word is.
pub fn split_muted(q: &str) -> Result<(String, Option<MutedFilter>), String> {
    let mut rest = Vec::new();
    let mut asked: Option<MutedFilter> = None;
    for token in datalib_query::tokenize(q) {
        let term = match datalib_query::parse(&token).into_iter().next() {
            Some(datalib_query::Token::Term(t)) if t.key == KEY => t,
            _ => {
                rest.push(token);
                continue;
            }
        };
        let yes = match term.value.as_str() {
            "yes" => true,
            "no" => false,
            other => return Err(format!("`{KEY}:` takes one of yes, no, not `{other}`")),
        };
        let filter = if yes != term.negate {
            MutedFilter::Only
        } else {
            MutedFilter::Hide
        };
        if asked.is_some_and(|a| a != filter) {
            return Err(format!(
                "`{KEY}:yes` and `{KEY}:no` together keep nothing; use one"
            ));
        }
        asked = Some(filter);
    }
    Ok((rest.join(" "), asked))
}

/// The ids a list keeps for `filter`, given what is muted.
pub fn ids_for(filter: Option<MutedFilter>, mutes: &HashMap<String, MuteRow>) -> Ids {
    let muted = || {
        let mut ids: Vec<String> = mutes.keys().cloned().collect();
        ids.sort();
        ids
    };
    match filter {
        None => Ids::Any,
        Some(MutedFilter::Only) => Ids::Only(muted()),
        Some(MutedFilter::Hide) => Ids::Except(muted()),
    }
}

/// A muted row's chip: who muted it and when, on hover.
pub fn chip(mute: &MuteRow) -> Chip {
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
    pub problem_uuids: Vec<String>,
    /// `false` unmutes.
    pub muted: bool,
    /// The agent muting on a person's behalf; absent for the person.
    pub agent: Option<String>,
}

/// The most ids one request names: more than a grid selects, and short of
/// a body that is a mistake.
const MAX_IDS: usize = 100_000;

/// `POST /problems/mute`: `{problem_uuids, muted, agent?}`.
pub async fn handler(
    State(s): State<Index>,
    Json(body): Json<MuteBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    if body.problem_uuids.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "name at least one problem in `problem_uuids`".into(),
        ));
    }
    if body.problem_uuids.len() > MAX_IDS {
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
        .set(&body.problem_uuids, body.muted, agent)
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
        "problem_uuids": body.problem_uuids,
    })))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[test]
    fn a_muted_term_is_read_here_and_the_rest_handed_on() {
        assert_eq!(
            split_muted("source:enterprise muted:no \"warp core\""),
            Ok((
                "source:enterprise \"warp core\"".to_string(),
                Some(MutedFilter::Hide)
            ))
        );
        assert_eq!(
            split_muted("-muted:yes"),
            Ok((String::new(), Some(MutedFilter::Hide)))
        );
        assert_eq!(
            split_muted("muted:yes severity:error"),
            Ok(("severity:error".to_string(), Some(MutedFilter::Only)))
        );
        assert_eq!(
            split_muted("-muted:no"),
            Ok((String::new(), Some(MutedFilter::Only)))
        );
        assert_eq!(split_muted("source:x"), Ok(("source:x".to_string(), None)));
        assert!(split_muted("muted:maybe").unwrap_err().contains("yes, no"));
        assert!(split_muted("muted:yes muted:no").is_err());
    }

    /// The shape `datalib-http`'s read requires is the one this applet's
    /// open gives the store.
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
        let before = datalib_problem_mutes::DDL[0].replace("decided_how", "muted_how");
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

    /// A store from before rung 1 keeps its mutes under `decided_how`
    /// once this applet opens it; until then the published read refuses
    /// it rather than read a column it no longer names.
    #[tokio::test]
    async fn a_store_from_before_rung_1_is_refused_then_climbed() {
        let root = tempfile::tempdir().unwrap();
        store_before_rung_1(root.path(), &["warp-core"]).await;

        assert!(datalib_problem_mutes::read_published(root.path())
            .await
            .is_err());
        let mutes = Mutes::new(root.path());
        let all = mutes.all().await.unwrap();
        assert_eq!(all["warp-core"].decided_how, DecidedHow::Manual);
        let published = datalib_problem_mutes::read_published(root.path())
            .await
            .unwrap();
        assert_eq!(published.keys().collect::<Vec<_>>(), ["warp-core"]);
        let held = mutes.pool.lock().await.take();
        if let Some(pool) = held {
            pool.close().await;
        }
    }
}
