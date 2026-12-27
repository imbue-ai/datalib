//! What a run of readings comes to, kept so that two runs add up: a device's
//! are its months' added together, so a new reading costs the readings of one
//! month and not all there are.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use datalib_etl_organize::{text, Row, Table};
use datalib_time::parse_strict;

use crate::series::Series;
use crate::text::iso;

/// What each device's readings of one month come to on one metric.
pub static MONTHS: Table = Table {
    name: "organize_months",
    // The month, as the raw table's index names it, and the metric.
    key: "id",
    columns: &[
        // What its readings call the device.
        text("device").indexed(),
        // The provider's name for what is measured.
        text("metric"),
        text("points"),
        // In the unit the page shows.
        text("min"),
        text("max"),
        text("sum"),
        // When the first and the last were taken, and the value then.
        text("first_at"),
        text("last_at"),
        text("last_value"),
        // How often each time between two readings was seen, as a JSON object
        // from milliseconds to a count: medians do not add up, and these do.
        text("gaps"),
    ],
};

/// What a device's readings on one metric come to.
#[derive(Debug, Clone, PartialEq)]
pub struct Sum {
    pub metric: String,
    pub points: i64,
    pub min: f64,
    pub max: f64,
    pub sum: f64,
    /// When the first and the last were taken, in unix milliseconds.
    pub span: (i64, i64),
    pub last: f64,
    gaps: BTreeMap<i64, i64>,
}

impl Sum {
    /// Of a series that holds a reading, in the unit `to_si` gives.
    pub fn of(series: &Series, to_si: fn(f64) -> f64) -> Option<Self> {
        let values = series.values.iter().map(|v| to_si(*v));
        let mut gaps = BTreeMap::new();
        for pair in series.ts_ms.windows(2) {
            *gaps.entry(pair[1] - pair[0]).or_default() += 1;
        }
        Some(Sum {
            metric: series.metric.clone(),
            points: series.len() as i64,
            min: values.clone().fold(f64::INFINITY, f64::min),
            max: values.clone().fold(f64::NEG_INFINITY, f64::max),
            sum: values.sum(),
            span: (*series.ts_ms.first()?, *series.ts_ms.last()?),
            last: to_si(*series.values.last()?),
            gaps,
        })
    }

    /// With the readings of `later`, which start after these do. Where a clock
    /// was put back across a month's end the two overlap, and the one time
    /// between them is wrong.
    fn and(mut self, later: Sum) -> Self {
        *self.gaps.entry(later.span.0 - self.span.1).or_default() += 1;
        for (gap, times) in later.gaps {
            *self.gaps.entry(gap).or_default() += times;
        }
        if later.span.1 >= self.span.1 {
            self.span.1 = later.span.1;
            self.last = later.last;
        }
        self.points += later.points;
        self.min = self.min.min(later.min);
        self.max = self.max.max(later.max);
        self.sum += later.sum;
        self
    }

    /// What `months`, rows of [`MONTHS`], come to: one for each metric.
    pub fn of_months(months: &[Row]) -> Result<Vec<Self>> {
        let mut months: Vec<Sum> = months.iter().map(Sum::read).collect::<Result<_>>()?;
        months.sort_by_key(|m| m.span);
        let mut all: BTreeMap<String, Sum> = BTreeMap::new();
        for month in months {
            let sum = match all.remove(&month.metric) {
                Some(before) => before.and(month),
                None => month,
            };
            all.insert(sum.metric.clone(), sum);
        }
        Ok(all.into_values().collect())
    }

    pub fn mean(&self) -> f64 {
        self.sum / self.points as f64
    }

    /// The median time between two readings, in milliseconds. Median rather
    /// than mean because a single multi-day outage would otherwise swamp a
    /// sensor that reports every few minutes.
    pub fn median_gap(&self) -> Option<i64> {
        let mut left = self.gaps.values().sum::<i64>() / 2;
        let mut gaps = self.gaps.iter();
        let middle = gaps.find(|(_, times)| {
            left -= *times;
            left < 0
        });
        middle.map(|(gap, _)| *gap)
    }

    /// The row of [`MONTHS`] for the month `unit` of `device`.
    pub fn row(&self, unit: &str, device: &str) -> Result<Row> {
        let at = |ms| iso(ms).with_context(|| format!("no calendar has the time {ms}"));
        Ok(MONTHS
            .row(format!("{unit}#{}", self.metric))
            .set("device", device.to_string())
            .set("metric", self.metric.clone())
            .set("points", self.points.to_string())
            .set("min", self.min.to_string())
            .set("max", self.max.to_string())
            .set("sum", self.sum.to_string())
            .set("first_at", at(self.span.0)?)
            .set("last_at", at(self.span.1)?)
            .set("last_value", self.last.to_string())
            .set("gaps", serde_json::to_string(&self.gaps)?))
    }

    fn read(row: &Row) -> Result<Self> {
        let text = |c| row.get(c).with_context(|| format!("a month has no {c}"));
        let real = |c| text(c)?.parse::<f64>().with_context(|| c);
        let at = |c| anyhow::Ok(parse_strict(text(c)?)?.to_unix_millis());
        Ok(Sum {
            metric: text("metric")?.to_string(),
            points: text("points")?.parse()?,
            min: real("min")?,
            max: real("max")?,
            sum: real("sum")?,
            span: (at("first_at")?, at("last_at")?),
            last: real("last_value")?,
            gaps: serde_json::from_str(text("gaps")?)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sum(readings: &[(i64, f64)]) -> Sum {
        let mut series = Series::new("m");
        readings.iter().for_each(|(t, v)| series.push(*t, *v));
        Sum::of(&series, |v| v).unwrap()
    }

    #[test]
    fn months_add_up_to_what_all_their_readings_come_to() {
        let all: Vec<(i64, f64)> = [0, 60, 120, 180, 900, 960, 1_000]
            .iter()
            .map(|t| (t * 1_001, (*t % 7) as f64))
            .collect();
        for cut in 1..all.len() {
            for other in cut..all.len() {
                let parts = [&all[other..], &all[..cut], &all[cut..other]];
                let parts = parts.iter().filter(|p| !p.is_empty());
                let rows = parts
                    .enumerate()
                    .map(|(i, p)| sum(p).row(&i.to_string(), "d"));
                let rows: Vec<Row> = rows.collect::<Result<_>>().unwrap();
                assert_eq!(Sum::of_months(&rows).unwrap(), [sum(&all)]);
            }
        }
        assert_eq!(Sum::of(&Series::new("m"), |v| v), None);
    }

    #[test]
    fn the_median_gap_ignores_a_single_long_outage() {
        // Five gaps of a minute and one of ten days.
        let mut at: Vec<(i64, f64)> = (0..6).map(|i| (i * 60_000, 0.0)).collect();
        at.push((864_300_000, 0.0));
        assert_eq!(sum(&at).median_gap(), Some(60_000));
        assert_eq!(sum(&at[..1]).median_gap(), None);
        // Of an even number, the later of the two in the middle.
        assert_eq!(sum(&[(0, 0.0), (1, 0.0), (6, 0.0)]).median_gap(), Some(5));
    }
}
