//! One device's values for one metric, ascending by time — what a
//! provider's parse produces and a plot consumes.

#[derive(Debug, Clone)]
pub struct Series {
    /// The provider's metric name; the key into its metric table.
    pub metric: String,
    /// Unix milliseconds, ascending.
    pub ts_ms: Vec<i64>,
    /// Values as stored, parallel to `ts_ms`. Conversion to the plotted
    /// unit is the metric table's job.
    pub values: Vec<f64>,
}

impl Series {
    pub fn new(metric: impl Into<String>) -> Self {
        Self {
            metric: metric.into(),
            ts_ms: Vec::new(),
            values: Vec::new(),
        }
    }

    pub fn push(&mut self, ts_ms: i64, value: f64) {
        self.ts_ms.push(ts_ms);
        self.values.push(value);
    }

    /// Put the points in time order, one moment said twice (as by a file and
    /// its repaired copy) keeping the later value.
    pub fn in_order(&mut self) {
        let points = self.ts_ms.iter().copied().zip(self.values.iter().copied());
        let mut points: Vec<(i64, f64)> = points.collect();
        points.sort_by_key(|(t, _)| *t);
        points.reverse();
        points.dedup_by_key(|(t, _)| *t);
        points.reverse();
        (self.ts_ms, self.values) = points.into_iter().unzip();
    }

    /// Only the points at a time that `wanted` says yes to.
    pub fn keep(&mut self, wanted: impl Fn(i64) -> bool) {
        let points = self.ts_ms.iter().copied().zip(self.values.iter().copied());
        (self.ts_ms, self.values) = points.filter(|(t, _)| wanted(*t)).unzip();
    }

    pub fn len(&self) -> usize {
        self.ts_ms.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ts_ms.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The clocks going back put an hour's readings after the hour they
    /// follow in the device's own count, and a pair of files can say one
    /// moment twice.
    #[test]
    fn readings_are_put_in_real_order_and_a_repeat_keeps_the_later() {
        let mut series = Series::new("m");
        for (t, v) in [(30, 3.0), (10, 1.0), (20, 2.0), (10, 9.0)] {
            series.push(t, v);
        }
        series.in_order();
        assert_eq!(series.ts_ms, [10, 20, 30]);
        assert_eq!(series.values, [9.0, 2.0, 3.0]);
    }
}
