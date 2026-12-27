//! What recorded tracks answer a search by place or time. A track is one
//! node with no place of its own, however far it went; where it was and
//! when is in `track_cells`. So a place and a time together find a track
//! only where it was there *then*, which the two clauses apart cannot say.
//!
//! It is read before the search, at the same commit, and the search adds
//! what was found by uuid. A library with no track there runs the
//! statement it would run without any.

use std::collections::{BTreeSet, HashMap};
use std::ops::RangeInclusive;

use datalib_h3::{CellIndex, Resolution};
use datalib_query::table::Column;
use datalib_schema::track_cells::LONGEST_BUCKET_MS;
use datalib_sql::{sql, Sql};
use sqlx::SqliteConnection;

use crate::query::{Field, ParsedQuery};
use crate::terms_keys::Cells;

/// Which resolutions the index holds tracks at: a source says its own, and
/// a cell is an integer that starts with its resolution.
const RESOLUTIONS_HELD: Sql = sql!(
    "unified_grid_and_search_index.list_track_resolutions",
    "SELECT json_extract(value, '$[0]') FROM json_each(?1) \
      WHERE EXISTS (SELECT 1 FROM track_cells INDEXED BY track_cells_by_place \
                    WHERE cell BETWEEN json_extract(value, '$[1]') \
                                   AND json_extract(value, '$[2]'))"
);

/// The tracks in any of `?1`'s ranges of cells from `?2` until `?3`, either
/// of which may be NULL.
const THERE: Sql = sql!(
    "unified_grid_and_search_index.list_tracks_there",
    "SELECT DISTINCT t.document_uuid \
       FROM json_each(?1) span CROSS JOIN track_cells t INDEXED BY track_cells_by_place \
      WHERE t.cell BETWEEN json_extract(span.value, '$[0]') AND json_extract(span.value, '$[1]') \
        AND (?2 IS NULL OR t.last_ms >= ?2) AND (?3 IS NULL OR t.first_ms < ?3)"
);

/// The tracks that recorded something from `?2` until `?3` and ended later,
/// at or after `?4`, which is `?3` as a node's stamp is written; the ones
/// that ended by then are found by when they ended. `?1` is as long before
/// `?2` as a row of the index can start and still reach it.
const STILL_GOING: Sql = sql!(
    "unified_grid_and_search_index.list_tracks_still_going",
    "WITH during AS MATERIALIZED ( \
         SELECT DISTINCT document_uuid FROM track_cells INDEXED BY track_cells_by_time \
          WHERE first_ms >= ?1 AND first_ms < ?3 AND last_ms >= ?2) \
     SELECT n.uuid FROM during CROSS JOIN datalib_nodes n ON n.uuid = during.document_uuid \
      WHERE n.touched_at_utc >= ?4"
);

/// What a query's place terms found, by the term's value, and what its time
/// did where it names no place.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tracks {
    by_place: HashMap<String, BTreeSet<String>>,
    still_going: BTreeSet<String>,
}

impl Tracks {
    /// Those that answer the place terms whose values are `places`, every
    /// one, or with none, the time.
    pub fn answering<'v>(&self, places: impl Iterator<Item = &'v str>) -> Vec<String> {
        let found = places.map(|value| self.by_place.get(value).cloned().unwrap_or_default());
        let of_all = found.reduce(|a, b| &a & &b);
        let of_all = of_all.unwrap_or_else(|| self.still_going.clone());
        of_all.into_iter().collect()
    }

    /// Those one place term found.
    pub fn there(&self, value: &str) -> Vec<String> {
        let found = self.by_place.get(value).into_iter().flatten();
        found.cloned().collect()
    }
}

/// From when until when a query asks, as its narrowest bounds; an excluded
/// one bounds the other end.
#[derive(Debug, Default, PartialEq, Eq)]
struct Window {
    from: Option<String>,
    until: Option<String>,
}

fn window<C: Column>(q: &ParsedQuery<C>) -> Window {
    let mut asked = Window::default();
    for term in &q.terms {
        let starts = match term.field {
            Field::After => !term.negate,
            Field::Before => term.negate,
            _ => continue,
        };
        let Some(at) = datalib_time::normalize_user_time_to_utc(&term.value) else {
            continue;
        };
        if starts {
            asked.from = asked.from.max(Some(at));
        } else {
            let first = asked.until.take().map_or(at.clone(), |had| had.min(at));
            asked.until = Some(first);
        }
    }
    asked
}

fn millis(at: &Option<String>) -> Option<i64> {
    let at = datalib_time::parse_strict(at.as_deref()?).ok()?;
    Some(at.to_unix_millis())
}

/// The cells of a place term's value.
fn cells(on: Cells, value: &str) -> Option<Vec<CellIndex>> {
    match on {
        Cells::AsTerm => None,
        Cells::Inside => Some(vec![datalib_h3::parse(value)?]),
        Cells::Circle => Some(datalib_h3::circle_cells(&datalib_h3::parse_circle(value)?)),
        Cells::Box => Some(datalib_h3::box_cells(&datalib_h3::parse_box(value)?)),
    }
}

/// What `q` asks of the tracks in the index `conn` reads.
pub async fn read<C: Column>(
    conn: &mut SqliteConnection,
    q: &ParsedQuery<C>,
) -> Result<Tracks, sqlx::Error> {
    let places: Vec<(Cells, &str, bool)> = q
        .terms
        .iter()
        .filter_map(|term| match term.field {
            Field::Terms(key) if key.cells != Cells::AsTerm => {
                Some((key.cells, term.value.as_str(), term.negate))
            }
            _ => None,
        })
        .collect();
    let asked = window(q);
    let (from, until) = (millis(&asked.from), millis(&asked.until));
    let mut found = Tracks::default();
    let by_time_alone = places.iter().all(|(_, _, negated)| *negated);
    if !places.is_empty() {
        let held = held(conn).await?;
        for (on, value, _) in places {
            let ranges: Vec<RangeInclusive<i64>> = held
                .iter()
                .flat_map(|at| {
                    let cells = cells(on, value).unwrap_or_default();
                    datalib_h3::merged_ranges_at(&cells, *at)
                })
                .collect();
            if ranges.is_empty() {
                continue;
            }
            let there = THERE.query_scalar().bind(crate::db::spans(&ranges));
            let there: Vec<String> = there.bind(from).bind(until).fetch_all(&mut *conn).await?;
            let there = there.into_iter().collect();
            found.by_place.insert(value.to_string(), there);
        }
    }
    if let (true, Some(until)) = (by_time_alone, until) {
        let from = from.unwrap_or(i64::MIN / 2);
        let going = STILL_GOING
            .query_scalar()
            .bind(from - LONGEST_BUCKET_MS)
            .bind(from)
            .bind(until)
            .bind(asked.until);
        let going: Vec<String> = going.fetch_all(&mut *conn).await?;
        found.still_going = going.into_iter().collect();
    }
    Ok(found)
}

async fn held(conn: &mut SqliteConnection) -> Result<Vec<Resolution>, sqlx::Error> {
    let each = Resolution::range(Resolution::Zero, Resolution::Fifteen).map(|r| {
        let all = datalib_h3::all_stored_at(r);
        [i64::from(u8::from(r)), *all.start(), *all.end()]
    });
    let each: Vec<[i64; 3]> = each.collect();
    let each = serde_json::to_string(&each).expect("integers encode");
    let held = RESOLUTIONS_HELD.query_scalar::<i64>().bind(each);
    let held = held.fetch_all(conn).await?.into_iter();
    let held = held.filter_map(|r| Resolution::try_from(u8::try_from(r).ok()?).ok());
    Ok(held.collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::parse_query;

    #[test]
    fn a_window_is_its_narrowest_bounds_and_an_excluded_one_is_the_other_end() {
        let asked = window(&parse_query(
            "after:2364-04-01T00:00:00Z after:2364-04-13T00:00:00Z \
             before:2364-05-01T00:00:00Z -after:2364-04-20T00:00:00Z -before:2364-04-02T00:00:00Z",
        ));
        let stamp = |day: &str| Some(format!("2364-04-{day}T00:00:00.000000Z"));
        assert_eq!((asked.from, asked.until), (stamp("13"), stamp("20")));
        assert_eq!(window(&parse_query("riker")), Window::default());
    }
}
