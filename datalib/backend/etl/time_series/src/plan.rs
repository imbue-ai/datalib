//! What a write to a time-series store has to do, decided from the rows
//! alone: which rows and chunks to write, remove or leave. Writing only
//! what differs keeps a render that appended a day to one time series to
//! one chunk written.

use std::collections::BTreeMap;

use datalib_time_series_schema::{TimeSeriesChunkRow, TimeSeriesRow};

#[derive(Debug, PartialEq)]
pub struct Diff<T, K> {
    /// New, or different from what is held under the same key.
    pub write: Vec<T>,
    /// Held keys nothing wanted has.
    pub remove: Vec<K>,
    pub unchanged: usize,
}

fn diff<T: PartialEq + Clone, K: Ord>(
    held: &[T],
    wanted: &[T],
    key: impl Fn(&T) -> K,
) -> Diff<T, K> {
    let mut held: BTreeMap<K, &T> = held.iter().map(|h| (key(h), h)).collect();
    let mut write = Vec::new();
    for w in wanted {
        if held.remove(&key(w)) != Some(w) {
            write.push(w.clone());
        }
    }
    Diff {
        unchanged: wanted.len() - write.len(),
        remove: held.into_keys().collect(),
        write,
    }
}

/// One source's rows, by `time_series_id`.
pub fn rows(held: &[TimeSeriesRow], wanted: &[TimeSeriesRow]) -> Diff<TimeSeriesRow, String> {
    diff(held, wanted, |r| r.time_series_id.clone())
}

/// One time series' chunks, by `first_t`.
pub fn chunks(
    held: &[TimeSeriesChunkRow],
    wanted: &[TimeSeriesChunkRow],
) -> Diff<TimeSeriesChunkRow, i64> {
    diff(held, wanted, |c| c.first_t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_time_series_schema::{TimeKind, ValueType};

    fn row(id: &str) -> TimeSeriesRow {
        TimeSeriesRow {
            source_id: "g".into(),
            time_series_id: id.into(),
            about_uuid: None,
            about_name: None,
            name: id.into(),
            human_name: id.into(),
            unit: "1".into(),
            value_type: ValueType::Float,
            time_kind: TimeKind::Day,
            point_count: 1,
            first_t: Some(1),
            last_t: Some(1),
        }
    }

    #[test]
    fn only_what_differs_is_written_and_what_is_gone_is_removed() {
        let held = [row("hr"), row("steps"), row("vo2")];
        let mut relabelled = row("steps");
        relabelled.human_name = "Steps".into();
        let d = rows(&held, &[row("hr"), relabelled.clone(), row("new")]);
        assert_eq!(d.write, vec![relabelled, row("new")]);
        assert_eq!(d.remove, ["vo2"]);
        assert_eq!(d.unchanged, 1);
    }
}
