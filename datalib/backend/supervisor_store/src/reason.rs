//! The sentence that says what a request or a job is for, which the run
//! store records and the app's Runs view shows.

use crate::store::{JobKind, JobRow, RequestRow};

/// How many steps a reason names before it only counts the rest.
const REASON_NAMES: usize = 3;

/// Why the launch's pass over the steps is running.
const PREPARE_REASON: &str = "the loop started: each step whose program takes --prepare \
     makes what it stored usable, and nothing is downloaded";

impl RequestRow {
    /// What it is for, as a sentence: who asked, and for which steps.
    pub fn reason(&self) -> String {
        let roots: Vec<&str> = self.roots.iter().map(String::as_str).collect();
        format!("a sync asked for by {}: {}", self.opened_by, named(&roots))
    }
}

impl JobRow {
    /// What it is for, as a sentence: what it does, who asked, and for
    /// which steps or groups.
    pub fn reason(&self) -> String {
        let by = &self.opened_by;
        let targets: Vec<&str> = self.targets.iter().map(String::as_str).collect();
        let scope = if targets.is_empty() {
            "every step".to_string()
        } else {
            named(&targets)
        };
        match self.kind {
            Some(JobKind::Collect) => format!("freeing disk space, asked for by {by}: {scope}"),
            Some(JobKind::Compact) => format!(
                "freeing disk space and dropping old versions of rendered documents, \
                 asked for by {by}: {scope}"
            ),
            Some(JobKind::Reset) => format!("a reset asked for by {by}: {scope}"),
            Some(JobKind::Purge) => {
                format!("deleting what a removed source left, asked for by {by}: {scope}")
            }
            Some(JobKind::Prepare) => PREPARE_REASON.to_string(),
            None => format!("a kind of job this build does not know, asked for by {by}"),
        }
    }
}

/// The first few names, then a count of the rest.
fn named(names: &[&str]) -> String {
    let shown = names
        .iter()
        .take(REASON_NAMES)
        .copied()
        .collect::<Vec<_>>()
        .join(", ");
    match names.len().saturating_sub(REASON_NAMES) {
        0 => shown,
        rest => format!("{shown} and {rest} more"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(by: &str, roots: &[&str]) -> RequestRow {
        RequestRow {
            id: "r".into(),
            roots: roots.iter().map(|r| r.to_string()).collect(),
            opened_by: by.into(),
            opened_at: "2026-09-23T10:00:00+00:00".into(),
            closed_at: None,
            stop_requested_by: None,
            closed: None,
            failed_step: None,
        }
    }

    fn job(kind: JobKind, targets: &[&str]) -> JobRow {
        JobRow {
            id: "w".into(),
            kind: Some(kind),
            targets: targets.iter().map(|t| t.to_string()).collect(),
            opened_by: "ui".into(),
            opened_at: "2026-09-23T10:00:00+00:00".into(),
            closed_at: None,
            closed: None,
            request: None,
        }
    }

    /// Guards the line a Runs list shows for a request: who asked, and for
    /// what, the first few steps named.
    #[test]
    fn a_requests_reason_names_who_asked_and_for_what() {
        assert_eq!(
            request("ui", &["gmail/ingest"]).reason(),
            "a sync asked for by ui: gmail/ingest"
        );
        assert_eq!(
            request(
                "upgrade",
                &[
                    "a/ingest",
                    "b/ingest",
                    "c/render_markdown",
                    "d/render_markdown"
                ]
            )
            .reason(),
            "a sync asked for by upgrade: a/ingest, b/ingest, c/render_markdown and 1 more"
        );
    }

    /// Guards the free-disk run that was logged as a sync "with no sync
    /// request open": a job says what it does and who asked.
    #[test]
    fn a_jobs_reason_says_what_it_does_and_who_asked() {
        assert_eq!(
            job(JobKind::Collect, &[]).reason(),
            "freeing disk space, asked for by ui: every step"
        );
        assert_eq!(
            job(JobKind::Reset, &["slack/ingest"]).reason(),
            "a reset asked for by ui: slack/ingest"
        );
    }
}
