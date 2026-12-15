//! A problem's id is what went wrong with which record, and leaves out
//! where in the record: two images one deck lacks are one problem. Code
//! that finds problems reports each place it meets one; every store folds
//! them here as it writes, so a record with a thing wrong twice never
//! fails the write.

use std::collections::HashMap;

use crate::{recorded::louder, ProblemRow};

/// How many places' samples a folded row quotes.
const QUOTED: usize = 3;

/// `rows` with those sharing an id made one, in the order each id was
/// first seen. The one row says how many there were and quotes the first
/// few samples that differ; it keeps the first's path and the loudest
/// severity.
pub fn one_per_id(rows: impl IntoIterator<Item = ProblemRow>) -> Vec<ProblemRow> {
    let mut found: Vec<Vec<ProblemRow>> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    for row in rows {
        let i = *at.entry(row.problem_uuid.clone()).or_insert_with(|| {
            found.push(Vec::new());
            found.len() - 1
        });
        found[i].push(row);
    }
    found.into_iter().map(folded).collect()
}

fn folded(mut rows: Vec<ProblemRow>) -> ProblemRow {
    if rows.len() == 1 {
        return rows.remove(0);
    }
    let times = rows.len();
    let mut samples: Vec<&str> = Vec::new();
    for row in &rows {
        if !samples.contains(&row.sample.as_str()) {
            samples.push(&row.sample);
        }
    }
    let more = samples.len().saturating_sub(QUOTED);
    samples.truncate(QUOTED);
    let mut sample = format!("{times} times: {}", samples.join("; "));
    if more > 0 {
        sample.push_str(&format!("; and {more} more"));
    }
    let severity = rows.iter().map(|r| r.severity).reduce(louder);
    let first = rows.remove(0);
    ProblemRow {
        sample,
        severity: severity.unwrap_or(first.severity),
        ..first
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Outcome, Problem, Reason, Scope, Severity, Stage};

    fn missing(deck: &str, image: usize) -> ProblemRow {
        let path = format!("/slides/{image}/image");
        ProblemRow::new(
            "tng-drive",
            Stage::Render,
            Scope::Markdown(deck),
            None,
            Outcome::Nulled,
            Problem::field("image", Reason::BlobMissing, &path).at(path.clone()),
            None,
        )
    }

    #[test]
    fn rows_about_one_thing_are_one_row_that_says_how_many() {
        let once = missing("away-team", 0);
        assert_eq!(one_per_id([once.clone()]), vec![once]);

        let rows = one_per_id([
            missing("away-team", 0),
            missing("warp-core", 7),
            missing("away-team", 1),
        ]);
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[0].sample, "2 times: /slides/0/image; /slides/1/image");
        assert_eq!(rows[0].path.as_deref(), Some("/slides/0/image"));
        assert_eq!(rows[1], missing("warp-core", 7));
    }

    /// A deck can lack hundreds of images; the row stays readable.
    #[test]
    fn a_long_run_quotes_the_first_few() {
        let rows = one_per_id((0..156).map(|i| missing("away-team", i)));
        assert_eq!(
            rows[0].sample,
            "156 times: /slides/0/image; /slides/1/image; /slides/2/image; and 153 more"
        );
    }

    #[test]
    fn the_loudest_severity_is_kept() {
        let info = ProblemRow {
            severity: Severity::Info,
            ..missing("away-team", 0)
        };
        let error = ProblemRow {
            severity: Severity::Error,
            ..missing("away-team", 1)
        };
        assert_eq!(one_per_id([info, error])[0].severity, Severity::Error);
    }
}
