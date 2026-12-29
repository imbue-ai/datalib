//! How a problem reaches the log: every writer that stores a row it made
//! (not a copy), and that says something the row before it did not (see
//! `ProblemRow::is_news`), hands it to [`note_recorded`], and the step logs
//! the tally once, at its end, through [`log_recorded`] — one line per kind
//! of problem, at the highest severity among its rows. A problem that stands
//! is on the Manage row and says nothing more each run. The line carries the
//! count and the vocabulary, never a row's `sample` or key: those hold the
//! record's own contents and belong in the store, not the log.

use std::collections::BTreeMap;
use std::sync::Mutex;

use crate::{ProblemRow, Reason, Severity};

/// One kind of problem: every column of a row that comes from the code
/// rather than from the record.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Kind {
    pub source_id: String,
    pub reason: &'static str,
    pub rule: Option<String>,
    pub field: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Count {
    pub rows: usize,
    pub severity: Severity,
}

#[derive(Debug, Default)]
pub struct Tally(BTreeMap<Kind, Count>);

impl Tally {
    pub fn add<'a>(&mut self, rows: impl IntoIterator<Item = &'a ProblemRow>) {
        for row in rows {
            let kind = Kind {
                source_id: row.source_id.clone(),
                reason: Reason::as_str(row.reason),
                rule: row.rule.clone(),
                field: row.field.clone(),
            };
            let count = self.0.entry(kind).or_insert(Count {
                rows: 0,
                severity: row.severity,
            });
            count.rows += 1;
            count.severity = louder(count.severity, row.severity);
        }
    }

    pub fn take(&mut self) -> Vec<(Kind, Count)> {
        std::mem::take(&mut self.0).into_iter().collect()
    }
}

pub(crate) fn louder(a: Severity, b: Severity) -> Severity {
    match (a, b) {
        (Severity::Warning, Severity::Warning) => Severity::Warning,
        _ => Severity::Error,
    }
}

static RECORDED: Mutex<Tally> = Mutex::new(Tally(BTreeMap::new()));

/// Rows this process just stored and made itself, new or changed. A copy
/// of another step's rows (render taking the download's, the index taking
/// every source's) was already counted by the step that made them.
pub fn note_recorded<'a>(rows: impl IntoIterator<Item = &'a ProblemRow>) {
    RECORDED.lock().unwrap_or_else(|e| e.into_inner()).add(rows);
}

/// Logs what [`note_recorded`] has counted since the last call, and
/// resets the counts to zero.
pub fn log_recorded() {
    let lines = RECORDED.lock().unwrap_or_else(|e| e.into_inner()).take();
    for (k, c) in lines {
        let source = (!k.source_id.is_empty()).then_some(k.source_id.as_str());
        macro_rules! line {
            ($level:ident, $msg:literal) => {
                tracing::$level!(
                    event = "problems_recorded",
                    source,
                    reason = k.reason,
                    rule = k.rule.as_deref(),
                    field = k.field.as_deref(),
                    count = c.rows,
                    $msg
                )
            };
        }
        match c.severity {
            Severity::Error => line!(error, "records are missing; each is a problems row"),
            Severity::Warning => line!(
                warn,
                "records were degraded or left out; each is a problems row"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Problem, Scope, Stage};

    fn row(key: &str, severity: Severity, problem: Problem) -> ProblemRow {
        ProblemRow::new(
            "tng-takeout",
            Stage::Fetch,
            Scope::Entity(key),
            None,
            severity,
            problem,
        )
    }

    /// 321 saved places with no key were once 321 identical log lines,
    /// and a row's sample is the record's own text.
    #[test]
    fn one_line_per_kind_at_its_loudest_and_never_the_sample() {
        let mut t = Tally::default();
        let places: Vec<ProblemRow> = (0..321)
            .map(|i| {
                row(
                    &format!("skipped:places:{i}"),
                    Severity::Error,
                    Problem::field("google_maps_url", Reason::NoIdentity, "Quark's Bar"),
                )
            })
            .collect();
        t.add(&places);
        t.add(&[
            row(
                "skipped:watch:a",
                Severity::Warning,
                Problem::lossy("not_a_video", None, "/post/1"),
            ),
            row(
                "skipped:watch:b",
                Severity::Error,
                Problem::lossy("not_a_video", None, "/post/2"),
            ),
        ]);

        let lines = t.take();
        assert_eq!(lines.len(), 2, "{lines:?}");
        let by_reason = |r: &str| lines.iter().find(|(k, _)| k.reason == r).unwrap();
        let (place, n) = by_reason("no_identity");
        assert_eq!(
            (place.reason, place.field.as_deref(), n.rows, n.severity),
            ("no_identity", Some("google_maps_url"), 321, Severity::Error)
        );
        let (watch, n) = by_reason("deliberate_loss");
        assert_eq!(
            (watch.rule.as_deref(), n.rows, n.severity),
            (Some("not_a_video"), 2, Severity::Error),
            "the loudest row sets the level"
        );
        assert!(!format!("{lines:?}").contains("Quark"), "{lines:?}");
        assert!(t.take().is_empty(), "taking empties the tally");
    }
}
