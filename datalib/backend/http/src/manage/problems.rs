//! The chips the server puts after a Manage row's name, for what is not a
//! problem in the index: the processes of a streaming step's last run that
//! failed and were started again, in grey, and on the System row the
//! config's own warnings. The red and yellow numbers are a search the UI
//! runs, the one a double-click on them opens (`ui/src/cards/problems.ts`).

use std::collections::HashMap;

use datalib_columns::{Chip, ChipKind};
use datalib_runs::MetricValue;

/// A streaming step's processes that failed and were started again in the
/// last run that invoked the step, which reports only its last process.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FailedPasses {
    pub count: i64,
    /// The invocation, or an older build's run, the count comes from, as a
    /// hover names it.
    pub reported_in: String,
}

/// `step id → its failed passes`.
pub fn failed_passes_by_step(latest: &[MetricValue]) -> HashMap<String, FailedPasses> {
    latest
        .iter()
        .filter(|m| m.name == datalib_metrics::FAILED_PROCESSES)
        .map(|m| {
            let passes = FailedPasses {
                count: m.value,
                reported_in: m.reported_in.to_string(),
            };
            (m.step.clone(), passes)
        })
        .collect()
}

pub fn chips(step: Option<&FailedPasses>) -> Vec<Chip> {
    step.map_or_else(Vec::new, |p| draw(p.count, &p.reported_in))
}

/// A group's: the sum over the steps under it.
pub fn group_chips<'a>(steps: impl Iterator<Item = &'a FailedPasses>) -> Vec<Chip> {
    draw(steps.map(|p| p.count).sum(), "each step's last invocation")
}

fn draw(count: i64, reported_in: &str) -> Vec<Chip> {
    let said = match count {
        0 => return Vec::new(),
        1 => "1 pass failed and was run again".to_string(),
        n => format!("{n} passes failed and were run again"),
    };
    vec![Chip {
        kind: ChipKind::Metric,
        text: count.to_string(),
        title: format!(
            "{said}, as of {reported_in}\n\
             Each is in the log, a double-click on the status away."
        ),
    }]
}

/// The System row's chip: the config's warnings, each in words on
/// hover. A warning drops nothing, so no entry's row says it; this is
/// where the app shows what `datalib-pipeline check` would print.
pub fn config_warning_chips(diagnostics: &[datalib_config::Diagnostic]) -> Vec<Chip> {
    let warnings: Vec<String> = diagnostics
        .iter()
        .filter(|d| d.severity == datalib_config::Severity::Warning)
        .map(datalib_config::Diagnostic::describe)
        .collect();
    if warnings.is_empty() {
        return Vec::new();
    }
    let n = warnings.len();
    let s = if n == 1 { "" } else { "s" };
    vec![Chip {
        kind: ChipKind::Warning,
        text: n.to_string(),
        title: format!(
            "{n} config warning{s} \u{2014} double-click to open the config:\n{}",
            warnings.join("\n")
        ),
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_pass_is_grey_and_says_where_to_read_of_it() {
        let failed = |step: &str, value: i64| MetricValue {
            reported_in: datalib_runs::ReportedIn::Run("r9".into()),
            step: step.into(),
            name: datalib_metrics::FAILED_PROCESSES.into(),
            value,
            ..Default::default()
        };
        let another_series = MetricValue {
            name: "rows_upserted_total".into(),
            ..failed("garmin/embed", 500)
        };
        let by = failed_passes_by_step(&[
            failed("garmin/ingest", 1),
            failed("garmin/forecast", 0),
            failed("garmin/render_markdown", 3),
            another_series,
        ]);
        let drawn = |chips: &[Chip]| -> Vec<(ChipKind, String)> {
            chips.iter().map(|c| (c.kind, c.text.clone())).collect()
        };
        let ingest = chips(by.get("garmin/ingest"));
        assert_eq!(drawn(&ingest), [(ChipKind::Metric, "1".to_string())]);
        assert_eq!(
            ingest[0].title,
            "1 pass failed and was run again, as of run r9\n\
             Each is in the log, a double-click on the status away."
        );
        assert!(chips(by.get("garmin/forecast")).is_empty());
        assert!(chips(by.get("garmin/embed")).is_empty());
        assert_eq!(
            drawn(&group_chips(by.values())),
            [(ChipKind::Metric, "4".to_string())]
        );
    }
}
