//! The time-series stores: a source's (`<group>/render_time_series`),
//! which holds its time series and their points as chunks, and the
//! index (`unified_time_series_index/time_series_index`), which holds
//! every source's rows and the commit of the source store to read the
//! points at. `chunk` encodes points, `plan` decides what a write has to
//! change, `store` runs the statements, `read` answers a range.
//! `docs/dev/time_series.md` is the design.

pub mod chunk;
pub mod index;
pub mod plan;
pub mod read;
pub mod store;

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{bail, Result};
use datalib_problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
use datalib_time_series_schema::{TimeSeries, TimeSeriesRow, Unit, Unreadable};
use sqlx::SqliteConnection;

/// The problem rows for the records a source's time series could not be
/// read from: a warning each, at the record's node, since the record's
/// time series are left out and the rest are not. The step writes them
/// into its store (`datalib_step_problems::replace`).
pub fn unreadable_problems(source_id: &str, unreadable: &[Unreadable]) -> Vec<ProblemRow> {
    unreadable
        .iter()
        .map(|u| ProblemRow {
            // Set after the id is minted: a person's mute is on the id.
            item_uuid: Some(u.node_uuid.clone()),
            ..ProblemRow::new(
                source_id,
                Stage::TimeSeries,
                Scope::Entity(&u.record),
                None,
                Severity::Warning,
                Problem::explained(Reason::RenderFailed, None, &u.why),
            )
        })
        .collect()
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Summary {
    /// Time series whose row was written.
    pub written: usize,
    pub removed: usize,
    /// Time series that were made again and of which nothing was written.
    pub unchanged: usize,
    pub chunks_written: usize,
    pub chunks_removed: usize,
}

impl std::ops::AddAssign for Summary {
    fn add_assign(&mut self, more: Summary) {
        self.written += more.written;
        self.removed += more.removed;
        self.unchanged += more.unchanged;
        self.chunks_written += more.chunks_written;
        self.chunks_removed += more.chunks_removed;
    }
}

/// Why `wanted` cannot be stored as `source_id`'s time series, if it
/// cannot: a time series of another source, an id or a name used twice,
/// a unit that is not UCUM, points out of order.
pub fn problem(wanted: &[TimeSeries], source_id: &str) -> Option<String> {
    let mut ids = BTreeSet::new();
    let mut names = BTreeSet::new();
    for s in wanted {
        let what = &s.time_series_id;
        if s.source_id != source_id {
            return Some(format!("{what} is {}'s, not {source_id}'s", s.source_id));
        }
        if !ids.insert(what) {
            return Some(format!("{what} is there twice"));
        }
        if !names.insert((&s.about_uuid, &s.name)) {
            return Some(format!("the name {:?} is used twice", s.name));
        }
        if let Err(e) = Unit::parse(&s.unit) {
            return Some(format!("{what}: {e}"));
        }
        if let Some(p) = s.points.problem() {
            return Some(format!("{what}: {p}"));
        }
    }
    None
}

/// Every `t` there is.
pub const EVER: (i64, i64) = (i64::MIN, i64::MAX);

/// Make what the store holds of `source_id` exactly `wanted`, writing only
/// what differs: of the time series about one node, or of them all, and of
/// their points in `spans`, each some whole months ([`chunk::month_of`]) or
/// [`EVER`]. The rest is left. One left with no points is removed.
pub async fn apply(
    conn: &mut SqliteConnection,
    source_id: &str,
    about: Option<&str>,
    spans: &[(i64, i64)],
    wanted: &[TimeSeries],
) -> Result<Summary> {
    if let Some(p) = problem(wanted, source_id) {
        bail!("cannot store {source_id}'s time series: {p}");
    }
    let mut held = store::rows(&mut *conn).await?;
    held.retain(|r| about.is_none() || r.about_uuid.as_deref() == about);
    let held = held.into_iter().map(|r| (r.time_series_id.clone(), r));
    let held: BTreeMap<String, TimeSeriesRow> = held.collect();
    let by_id = wanted.iter().map(|s| (&s.time_series_id, s));
    let wanted: BTreeMap<&String, &TimeSeries> = by_id.collect();

    let mut summary = Summary::default();
    for id in held
        .keys()
        .chain(wanted.keys().copied())
        .collect::<BTreeSet<_>>()
    {
        let mut had = Vec::new();
        for &(from, to) in spans {
            had.extend(store::chunks(conn, id, from, to).await?);
        }
        let want = wanted
            .get(id)
            .map(|s| chunk::cut(id, &s.points, chunk::CHUNK_POINTS));
        let d = plan::chunks(&had, &want.unwrap_or_default());
        for &first_t in &d.remove {
            store::remove_chunk(conn, id, first_t).await?;
        }
        for c in &d.write {
            store::write_chunk(conn, c).await?;
        }
        summary.chunks_written += d.write.len();
        summary.chunks_removed += d.remove.len();

        let was = held.get(id);
        let row = wanted.get(id).map(|s| s.row()).or_else(|| was.cloned());
        let row = row.expect("it is held or wanted");
        match store::adds_up(conn, id).await? {
            None if was.is_some() => {
                store::remove_row(conn, id).await?;
                summary.removed += 1;
            }
            None => {}
            Some((point_count, first_t, last_t)) => {
                let row = TimeSeriesRow {
                    point_count,
                    first_t: Some(first_t),
                    last_t: Some(last_t),
                    ..row
                };
                if was != Some(&row) {
                    store::write_row(conn, &row).await?;
                    summary.written += 1;
                } else if d.write.is_empty() && d.remove.is_empty() {
                    summary.unchanged += 1;
                }
            }
        }
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_time_series_schema::{Points, TimeKind};
    use sqlx::SqlitePool;

    pub(crate) fn series(id: &str, source: &str, points: Points) -> TimeSeries {
        TimeSeries {
            time_series_id: format!("{source}/{id}"),
            source_id: source.into(),
            about_uuid: None,
            about_name: None,
            name: id.into(),
            human_name: id.into(),
            unit: "kg".into(),
            time_kind: TimeKind::Day,
            points,
        }
    }

    pub(crate) async fn holding(pool: &SqlitePool, all: &[TimeSeries], source: &str) -> Summary {
        let mut tx = pool.begin().await.unwrap();
        let done = apply(&mut tx, source, None, &[EVER], all).await.unwrap();
        tx.commit().await.unwrap();
        done
    }

    async fn points_of(pool: &SqlitePool, id: &str) -> Points {
        let conn = &mut *pool.acquire().await.unwrap();
        let chunks = store::chunks(conn, id, EVER.0, EVER.1).await.unwrap();
        read::decoded(&chunks).unwrap()
    }

    /// A second render that appends to one time series must write only
    /// its last chunk, and the store must read back exactly what was
    /// wanted.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_second_write_writes_only_the_chunk_that_moved() {
        let dir = tempfile::tempdir().unwrap();
        let pool = store::open(&dir.path().join(store::DB), kind())
            .await
            .unwrap();
        let n = chunk::CHUNK_POINTS as i64 * 2 + 5;
        let weight = series(
            "weight",
            "g",
            Points::floats((0..n).map(|t| (t, 80.0 + t as f64 / 10.0))),
        );
        let hr = series("hr", "g", Points::integers([(1, 48)]));
        let first = holding(&pool, &[weight.clone(), hr.clone()], "g").await;
        assert_eq!((first.written, first.chunks_written), (2, 4));

        let longer = series(
            "weight",
            "g",
            Points::floats((0..=n).map(|t| (t, 80.0 + t as f64 / 10.0))),
        );
        let second = holding(&pool, &[longer.clone(), hr.clone()], "g").await;
        assert_eq!(
            second,
            Summary {
                written: 1,
                removed: 0,
                unchanged: 1,
                chunks_written: 1,
                chunks_removed: 0,
            }
        );

        let rows = store::rows(&pool).await.unwrap();
        let w = rows.iter().find(|r| r.name == "weight").unwrap();
        assert_eq!(w, &longer.row());
        assert_eq!(points_of(&pool, &w.time_series_id).await, longer.points);

        let again = holding(&pool, &[longer.clone(), hr.clone()], "g").await;
        assert_eq!(
            (again.written, again.unchanged, again.chunks_written),
            (0, 2, 0)
        );

        let third = holding(&pool, &[longer], "g").await;
        assert_eq!((third.removed, third.chunks_removed), (1, 1));
        assert_eq!(store::rows(&pool).await.unwrap().len(), 1);
        assert!(points_of(&pool, "g/hr").await.is_empty());
        pool.close().await;
    }

    #[test]
    fn what_cannot_be_stored_is_named() {
        let ok = series("weight", "g", Points::floats([(1, 80.0)]));
        assert_eq!(problem(std::slice::from_ref(&ok), "g"), None);
        assert!(problem(std::slice::from_ref(&ok), "y")
            .unwrap()
            .contains("g's, not y's"));
        assert!(problem(&[ok.clone(), ok.clone()], "g")
            .unwrap()
            .contains("twice"));
        let bpm = TimeSeries {
            unit: "bpm".into(),
            ..ok.clone()
        };
        assert!(problem(&[bpm], "g").unwrap().contains("bpm"));
        let backwards = TimeSeries {
            points: Points::floats([(2, 1.0), (1, 1.0)]),
            ..ok
        };
        assert!(problem(&[backwards], "g").unwrap().contains("followed by"));
    }

    pub(crate) fn kind() -> datalib_etl::doltlite_raw::StoreKind {
        datalib_etl::doltlite_raw::StoreKind::TimeSeries
    }
}
