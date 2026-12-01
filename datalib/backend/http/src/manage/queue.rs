//! The Queue and ETA cells: how much work is ahead of a step, from the
//! `queued` gauges, and when that work is done at the pace work has come
//! off the queue lately. The pace is what came *off*, not how the queue
//! changed: a queue the runner keeps for a consumer rises seal by seal
//! and falls as the consumer's process reports reading it, or all at
//! once when that process ends, and its net change reads as growing at
//! every peak. A group waits on the
//! slowest of its steps and has no queue of its own: its steps count
//! different things. Once a step is at rest, what its queue still held
//! when it ended is what it owes.

use std::collections::{BTreeMap, HashMap};

use datalib_columns::Quantity;
use datalib_metrics::{DEQUEUED, DONE, DONE_BYTES, OWED, QUEUED, QUEUED_BYTES};
use datalib_runs::{MetricSample, MetricValue};
use serde::Serialize;

use crate::{secs_between, series_key, DagStepProgress};

/// How long a running step may go without a metric moving before its
/// ETA says it has stalled rather than guessing.
const STALL_AFTER_SECS: i64 = 60;

/// The shortest look at the queue an estimate is drawn from. Less than
/// this and one page arriving swings it by an order of magnitude.
const MEASURE_SECS: f64 = 15.0;

const STALLED: &str = "stalled";
const GROWING: &str = "growing";
const FLAT: &str = "flat";
const MEASURING: &str = "measuring";

pub(super) fn grouped(n: i64) -> String {
    let s = n.abs().to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    if n < 0 {
        format!("-{out}")
    } else {
        out
    }
}

/// The same words the ETA cell draws, for the hovers that explain it.
fn duration(secs: i64) -> String {
    if secs < 60 {
        format!("{secs} sec")
    } else if secs < 3600 {
        format!("{} min", (secs as f64 / 60.0).round() as i64)
    } else {
        format!("{:.1} h", secs as f64 / 3600.0)
    }
}

/// Whether a series key (`name` or `name{labels}`) is of this name.
fn is_named(key: &str, name: &str) -> bool {
    key.strip_prefix(name)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('{'))
}

fn is_queued(key: &str) -> bool {
    is_named(key, QUEUED)
}

/// What a step's queue counts while it runs: the `queued` series, or the
/// bytes of text it said it has ahead of it ([`QUEUED_BYTES`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    Count,
    Bytes,
}

impl Unit {
    /// Bytes once the step has reported them; they say how long its work
    /// takes better than any count.
    fn of(current: &BTreeMap<String, i64>) -> Self {
        if current.contains_key(QUEUED_BYTES) {
            Unit::Bytes
        } else {
            Unit::Count
        }
    }

    fn is_queue(self, key: &str) -> bool {
        match self {
            Unit::Count => is_queued(key),
            Unit::Bytes => key == QUEUED_BYTES,
        }
    }

    /// The running total of what came off the queue. `done_total` counts
    /// the step's own bar, so it is the pace only of the step's own queue,
    /// and says nothing about one the runner keeps.
    fn is_taken(self, key: &str, has_own_queue: bool) -> bool {
        match self {
            Unit::Count => is_named(key, DEQUEUED) || (has_own_queue && key == DONE),
            Unit::Bytes => key == DONE_BYTES,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Unit::Count => "count",
            Unit::Bytes => "bytes",
        }
    }

    /// `n` as the cells' hovers say it.
    fn say(self, n: i64) -> String {
        match self {
            Unit::Count => grouped(n),
            Unit::Bytes => super::human_bytes(n.max(0) as u64),
        }
    }
}

/// How fast a step's queues have been worked off lately.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct QueueDrain {
    /// Work that came off the queues over `secs`.
    pub taken: i64,
    pub secs: f64,
    /// What the queues held when that stretch began.
    pub queued_then: i64,
    /// Read off running totals of what came off — `dequeued_total` beside
    /// the runner's queues, `done_total` beside the step's own — rather than summed
    /// from the drops the queue's samples recorded.
    pub counted: bool,
    /// Nothing came off in the recent window, so the stretch reaches back
    /// to when the step started: a consumer whose process runs longer
    /// than the window and does not report what it has read takes its
    /// work off only when that process ends.
    pub since_start: bool,
}

/// A step's drain from its queue series' samples (oldest first within a
/// series, from [`datalib_runs::QUEUE_WINDOW`] back plus the one before),
/// its current values (`name{labels}` → value), when it started, and
/// `now`. `None` for a step with no queue, or nothing to measure from.
pub fn queue_drain(
    samples: &[&MetricSample],
    current: &BTreeMap<String, i64>,
    started: Option<&str>,
    now: &str,
) -> Option<QueueDrain> {
    let unit = Unit::of(current);
    let queues: Vec<&String> = current.keys().filter(|k| unit.is_queue(k)).collect();
    if queues.is_empty() {
        return None;
    }
    let mut by_series: BTreeMap<String, Vec<(&str, i64)>> = BTreeMap::new();
    for m in samples {
        by_series
            .entry(series_key(&m.name, &m.labels))
            .or_default()
            .push((m.ts_utc.as_str(), m.value));
    }
    let value_at = |key: &str, t: &str| -> i64 {
        by_series
            .get(key)
            .and_then(|pts| pts.iter().rev().find(|(ts, _)| *ts <= t))
            .map_or(0, |(_, v)| *v)
    };
    let (window_start, _) = datalib_time::parse_strict(now)
        .ok()?
        .bump_micros(-(datalib_runs::QUEUE_WINDOW.as_micros() as i64))
        .to_utc_and_offset();
    let opened = started.or_else(|| samples.iter().map(|m| m.ts_utc.as_str()).min())?;
    let start = window_start.as_str().max(opened);
    let queued_then = queues.iter().map(|k| value_at(k, start)).sum();
    let secs = secs_between(start, now)?.max(0.0);

    let has_own_queue = current.contains_key(QUEUED);
    let counters: Vec<&String> = current
        .keys()
        .filter(|k| unit.is_taken(k, has_own_queue))
        .collect();
    if !counters.is_empty() {
        let taken_since =
            |t: &str| -> i64 { counters.iter().map(|k| current[*k] - value_at(k, t)).sum() };
        let taken = taken_since(start);
        if taken <= 0 {
            if let Some(from) = started.filter(|s| *s < start) {
                return Some(QueueDrain {
                    taken: taken_since(from),
                    secs: secs_between(from, now)?.max(0.0),
                    queued_then,
                    counted: true,
                    since_start: true,
                });
            }
        }
        return Some(QueueDrain {
            taken,
            secs,
            queued_then,
            counted: true,
            since_start: false,
        });
    }
    // A step that reports only its queue: add up every fall in it.
    let taken = queues
        .iter()
        .map(|k| {
            let later = by_series
                .get(k.as_str())
                .into_iter()
                .flatten()
                .filter(|(ts, _)| *ts > start)
                .map(|(_, v)| *v);
            let path: Vec<i64> = std::iter::once(value_at(k, start))
                .chain(later)
                .chain(std::iter::once(current[*k]))
                .collect();
            path.windows(2).map(|w| (w[0] - w[1]).max(0)).sum::<i64>()
        })
        .sum();
    Some(QueueDrain {
        taken,
        secs,
        queued_then,
        counted: false,
        since_start: false,
    })
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Cells {
    pub queue: Quantity,
    pub eta: Quantity,
}

fn blank(unit: &str) -> Quantity {
    Quantity {
        unit: unit.into(),
        ..Default::default()
    }
}

fn noted(note: &str, detail: String) -> Quantity {
    Quantity {
        value: None,
        unit: "seconds".into(),
        note: Some(note.into()),
        detail: Some(detail),
    }
}

/// What a step's process is doing, as far as its two cells care.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activity {
    Running,
    /// Read every seal so far, with no process: its queue is how far
    /// behind its producer it is, and there is no pace to estimate from.
    CaughtUp,
    /// Not started, or finished.
    Idle,
}

/// A step's two cells from what it has reported this run. A step that
/// reports no `queued` series has neither; one at rest keeps its queue
/// only while something is still in it.
pub fn step_cells(p: Option<&DagStepProgress>, activity: Activity) -> Cells {
    let Some(p) = p else {
        return Cells {
            queue: blank("count"),
            eta: blank("seconds"),
        };
    };
    let unit = match activity {
        Activity::Running => Unit::of(&p.metrics),
        Activity::CaughtUp | Activity::Idle => Unit::Count,
    };
    let queued: Vec<(&String, i64)> = p
        .metrics
        .iter()
        .filter(|(n, _)| unit.is_queue(n))
        .map(|(n, v)| (n, *v))
        .collect();
    let total: i64 = queued.iter().map(|(_, v)| v).sum();
    if queued.is_empty() || (activity == Activity::Idle && total == 0) {
        return Cells {
            queue: blank("count"),
            eta: blank("seconds"),
        };
    }
    let queue = Quantity {
        value: Some(total),
        unit: unit.name().into(),
        note: None,
        detail: Some(match unit {
            Unit::Count => queue_detail(&queued),
            Unit::Bytes => "Bytes of document text the step has still to work through.".into(),
        }),
    };
    let eta = if activity == Activity::Running {
        eta(
            unit,
            total,
            p.queue_drain,
            p.progress_age_secs,
            p.log_age_secs,
        )
    } else {
        blank("seconds")
    };
    Cells { queue, eta }
}

fn queue_detail(queued: &[(&String, i64)]) -> String {
    if queued.len() == 1 {
        return "Work the step says is still ahead of it.".into();
    }
    let parts = queued
        .iter()
        .map(|(name, v)| {
            match name
                .strip_prefix("queued{from=")
                .and_then(|s| s.strip_suffix('}'))
            {
                Some(from) => format!("{} from {from}", grouped(*v)),
                None => format!("{} of its own", grouped(*v)),
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("Work still ahead of the step: {parts}.")
}

fn eta(
    unit: Unit,
    total: i64,
    drain: Option<QueueDrain>,
    progress_age: Option<i64>,
    log_age: Option<i64>,
) -> Quantity {
    if total == 0 {
        return blank("seconds");
    }
    if let Some(age) = progress_age.filter(|a| *a >= STALL_AFTER_SECS) {
        let since = duration(age);
        let why = match log_age {
            Some(l) if l < STALL_AFTER_SECS => format!(
                "but it is still logging (last line {} ago) \u{2014} busy, not advancing",
                duration(l)
            ),
            Some(l) => format!("and it last logged {} ago \u{2014} silent", duration(l)),
            None => "and it has logged nothing".into(),
        };
        return noted(
            STALLED,
            format!(
                "No metric has moved for {since}, {why}. Double-click for the step's dashboard."
            ),
        );
    }
    let Some(d) = drain.filter(|d| d.secs >= MEASURE_SECS) else {
        return noted(
            MEASURING,
            format!(
                "The estimate is the pace work comes off the queue, and it takes {} seconds of \
                 watching.",
                MEASURE_SECS as i64
            ),
        );
    };
    let over = if d.since_start {
        format!(
            "since the step started {} ago",
            duration(d.secs.round() as i64)
        )
    } else {
        format!("over the last {}", duration(d.secs.round() as i64))
    };
    if d.taken <= 0 {
        if d.counted {
            return noted(
                MEASURING,
                format!(
                    "{} queued, and none of it has come off yet this run; the estimate starts \
                     with the first that does.",
                    unit.say(total)
                ),
            );
        }
        let (note, how) = if total > d.queued_then {
            (
                GROWING,
                format!("grew by {}", unit.say(total - d.queued_then)),
            )
        } else {
            (FLAT, "did not move".to_string())
        };
        return noted(
            note,
            format!(
                "{} queued. Nothing came off the queue {over} \u{2014} it {how} \u{2014} so there \
                 is no pace to finish at yet.",
                unit.say(total)
            ),
        );
    }
    let per_sec = d.taken as f64 / d.secs;
    let secs = (total as f64 / per_sec).ceil() as i64;
    Quantity {
        value: Some(secs),
        unit: "seconds".into(),
        note: None,
        detail: Some(format!(
            "{} queued; {} came off it {over}. At that pace it is empty in about {}.",
            unit.say(total),
            unit.say(d.taken),
            duration(secs)
        )),
    }
}

/// What a step's own queue still held when its last invocation ended —
/// the runner's `owed`, which the runner does not empty with the queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owed {
    pub count: i64,
    /// The invocation that ended with it (or an older build's run), as a
    /// hover names it.
    pub ended: String,
}

/// `step id → what it owes`, from the newest [`OWED`] sample per step.
pub fn owed_by_step(latest: &[MetricValue]) -> HashMap<String, Owed> {
    latest
        .iter()
        .filter(|m| m.name == OWED && m.labels.is_empty())
        .map(|m| {
            (
                m.step.clone(),
                Owed {
                    count: m.value,
                    ended: m.reported_in.to_string(),
                },
            )
        })
        .collect()
}

/// A step's "owed" cell: blank while it works, since its queue says what
/// is ahead of it then, and blank when it owes nothing.
pub fn owed_cell(owed: Option<&Owed>, activity: Activity) -> Quantity {
    match owed.filter(|o| o.count > 0 && activity == Activity::Idle) {
        None => blank("count"),
        Some(o) => Quantity {
            value: Some(o.count),
            unit: "count".into(),
            note: None,
            detail: Some(format!(
                "{} the step saw waiting and did not get to before {} ended: what its \
                 own queue still held. The next sync starts on it.",
                grouped(o.count),
                o.ended
            )),
        },
    }
}

/// A group's "owed" cell: its first step that owes, by the label that
/// step goes by. There is no sum, for the reason there is no queue.
pub fn group_owed(children: &[(&str, &Quantity)]) -> Quantity {
    children
        .iter()
        .find(|(_, q)| q.value.is_some())
        .map(|(label, q)| Quantity {
            detail: q.detail.as_ref().map(|d| format!("{label}: {d}")),
            ..(*q).clone()
        })
        .unwrap_or_else(|| blank("count"))
}

/// How often a running step's shown ETA is logged.
const LOG_SHOWN_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// Log the queue and ETA a running step's row shows, at most once a
/// minute per step. The ETA is worked out each time the rows are read
/// and kept nowhere, so without this a run's log cannot say what a
/// person was told.
pub fn log_shown(step: &str, cells: &Cells) {
    static LAST: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>,
    > = std::sync::OnceLock::new();
    let mut last = LAST.get_or_init(Default::default).lock().unwrap();
    let now = std::time::Instant::now();
    if last.get(step).is_some_and(|t| now - *t < LOG_SHOWN_EVERY) {
        return;
    }
    last.insert(step.to_string(), now);
    tracing::debug!(
        event = "eta_shown",
        step,
        queued = cells.queue.value,
        eta_s = cells.eta.value,
        note = cells.eta.note.as_deref(),
        "{step}: {} queued, ETA {}",
        cells.queue.value.map_or("-".to_string(), grouped),
        cells.eta.value.map_or_else(
            || cells.eta.note.clone().unwrap_or_else(|| "-".into()),
            duration
        ),
    );
}

/// A group's cells from its steps', each with the label it goes by.
/// There is no queue: one step counts files, the next documents, and a
/// sum of the two means nothing. The ETA waits on the slowest step, and a
/// stall anywhere outranks every estimate: a stuck step is the one thing
/// the group's figure must not hide.
pub fn group_cells(children: &[(&str, &Cells)]) -> Cells {
    let said = |(l, c): &(&str, &Cells)| {
        c.eta
            .detail
            .as_ref()
            .map(|d| format!("{l}: {d}"))
            .unwrap_or_default()
    };
    let noted_as = |note: &str| {
        children
            .iter()
            .find(|(_, c)| c.eta.note.as_deref() == Some(note))
    };
    let slowest = children
        .iter()
        .filter(|(_, c)| c.eta.value.is_some())
        .max_by_key(|(_, c)| c.eta.value);
    let eta = if let Some(stalled) = noted_as(STALLED) {
        noted(STALLED, said(stalled))
    } else if let Some(slowest) = slowest {
        Quantity {
            detail: Some(said(slowest)),
            ..slowest.1.eta.clone()
        }
    } else if let Some(c) = [GROWING, MEASURING, FLAT].into_iter().find_map(noted_as) {
        Quantity {
            detail: Some(said(c)),
            ..c.1.eta.clone()
        }
    } else {
        blank("seconds")
    };
    Cells {
        queue: blank("count"),
        eta,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn progress(metrics: &[(&str, i64)], drain: Option<(i64, f64)>) -> DagStepProgress {
        DagStepProgress {
            msg: None,
            metrics: metrics.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
            errors: 0,
            progress_age_secs: Some(0),
            log_age_secs: Some(0),
            queue_drain: drain.map(|(taken, secs)| QueueDrain {
                taken,
                secs,
                queued_then: 0,
                counted: true,
                since_start: false,
            }),
            updated_at_utc: String::new(),
        }
    }

    const NOW: &str = "2026-09-30T10:05:00.000000+00:00";
    const STARTED: &str = "2026-09-30T10:00:00.000000+00:00";

    /// `mm:ss` past 10:00, as the store stamps it.
    fn at(mm_ss: &str) -> String {
        format!("2026-09-30T10:{mm_ss}.000000+00:00")
    }

    fn sample(name: &str, labels: &str, mm_ss: &str, value: i64) -> MetricSample {
        MetricSample {
            name: name.into(),
            labels: labels.into(),
            ts_utc: at(mm_ss),
            value,
            ..Default::default()
        }
    }

    /// A consumer's queue as the runner keeps it: seals pile on, and the
    /// end of one process takes the whole pile off at once. 40 came off in
    /// the last two minutes (at 03:40), and 60 are on it now.
    fn sawtooth() -> Vec<MetricSample> {
        let from = "from=a/ingest";
        vec![
            sample("queued", from, "02:30", 10),
            sample("dequeued_total", from, "02:30", 0),
            sample("queued", from, "03:20", 40),
            sample("queued", from, "03:40", 0),
            sample("dequeued_total", from, "03:40", 40),
            sample("queued", from, "04:30", 60),
        ]
    }

    fn current(pairs: &[(&str, i64)]) -> BTreeMap<String, i64> {
        pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }

    #[test]
    fn a_sawtooth_is_paced_by_what_came_off_it_not_by_its_net_change() {
        let samples = sawtooth();
        let refs: Vec<&MetricSample> = samples.iter().collect();
        let now = current(&[
            ("queued{from=a/ingest}", 60),
            ("dequeued_total{from=a/ingest}", 40),
        ]);
        let d = queue_drain(&refs, &now, Some(STARTED), NOW).unwrap();
        // The window opens at 03:00, when 10 were queued; the queue has
        // grown since, which a net reading calls "growing".
        assert_eq!((d.taken, d.secs, d.queued_then), (40, 120.0, 10));
        assert!(d.counted);
        let c = step_cells(
            Some(&DagStepProgress {
                queue_drain: Some(d),
                ..progress(&[("queued{from=a/ingest}", 60)], None)
            }),
            Activity::Running,
        );
        // 40 in 120s is 1 every 3s; 60 queued is 180s.
        assert_eq!(c.eta.value, Some(180));

        // A step that reports only the queue: the fall at 03:40 is summed
        // from its samples, and reads the same.
        let queue_only: Vec<&MetricSample> =
            samples.iter().filter(|m| m.name == "queued").collect();
        let d = queue_drain(
            &queue_only,
            &current(&[("queued{from=a/ingest}", 60)]),
            Some(STARTED),
            NOW,
        )
        .unwrap();
        assert_eq!((d.taken, d.counted), (40, false));
    }

    /// A process that runs longer than the window takes nothing off
    /// inside it; the pace then comes from the whole of the step's run.
    #[test]
    fn a_window_with_nothing_taken_off_reaches_back_to_the_start() {
        let samples = [
            sample("dequeued_total", "from=a", "00:30", 0),
            sample("dequeued_total", "from=a", "01:00", 100),
            sample("queued", "from=a", "01:00", 0),
            sample("queued", "from=a", "02:00", 50),
        ];
        let refs: Vec<&MetricSample> = samples.iter().collect();
        let now = current(&[("queued{from=a}", 50), ("dequeued_total{from=a}", 100)]);
        let d = queue_drain(&refs, &now, Some(STARTED), NOW).unwrap();
        assert_eq!((d.taken, d.secs, d.since_start), (100, 300.0, true));
    }

    /// The index's queue counted documents, and the first source it read
    /// held its largest: "1.9 h left" for a pass that took 14 minutes. A
    /// step that says its bytes is queued and paced in them while it runs,
    /// and its document queues are left out of both cells.
    #[test]
    fn a_running_step_that_reports_bytes_is_queued_and_paced_in_bytes() {
        let from = "from=a/render_markdown";
        let started = at("04:30");
        let samples = [
            sample("queued", from, "04:30", 1000),
            sample("queued_bytes", "", "04:30", 900_000),
            sample("done_bytes_total", "", "04:30", 0),
            sample("queued_bytes", "", "04:45", 600_000),
            sample("done_bytes_total", "", "04:45", 300_000),
        ];
        let refs: Vec<&MetricSample> = samples.iter().collect();
        let metrics = [
            ("queued{from=a/render_markdown}", 990),
            ("queued_bytes", 600_000),
            ("done_bytes_total", 300_000),
        ];
        let d = queue_drain(&refs, &current(&metrics), Some(&started), NOW).unwrap();
        assert_eq!((d.taken, d.secs), (300_000, 30.0));
        let running = step_cells(
            Some(&DagStepProgress {
                queue_drain: Some(d),
                ..progress(&metrics, None)
            }),
            Activity::Running,
        );
        // 300 kB in 30 s is 10 kB a second; 600 kB left is 60 s.
        assert_eq!(
            (running.queue.value, running.queue.unit.as_str()),
            (Some(600_000), "bytes")
        );
        assert_eq!(running.eta.value, Some(60));
        assert!(
            running
                .eta
                .detail
                .as_deref()
                .unwrap()
                .contains("600 kB queued"),
            "{:?}",
            running.eta.detail
        );
        let waiting = step_cells(Some(&progress(&metrics, None)), Activity::CaughtUp);
        assert_eq!(
            (waiting.queue.value, waiting.queue.unit.as_str()),
            (Some(990), "count")
        );
    }

    /// A consumer 30 seconds into one long process over a seal of 1,000,
    /// which has said it read 300 of them: the runner has taken them off
    /// its queue and counted them as come off, so the ETA has a figure
    /// within the measuring window instead of "measuring" until the
    /// process ends.
    #[test]
    fn a_consumer_mid_pass_gets_an_estimate_from_what_it_has_read() {
        let from = "from=lightroom/render_markdown";
        let started = at("04:30");
        let samples = [
            sample("queued", from, "04:30", 1000),
            sample("dequeued_total", from, "04:30", 0),
            sample("queued", from, "04:45", 850),
            sample("dequeued_total", from, "04:45", 150),
        ];
        let refs: Vec<&MetricSample> = samples.iter().collect();
        let now = current(&[
            ("queued{from=lightroom/render_markdown}", 700),
            ("dequeued_total{from=lightroom/render_markdown}", 300),
        ]);
        let d = queue_drain(&refs, &now, Some(&started), NOW).unwrap();
        assert_eq!((d.taken, d.secs, d.since_start), (300, 30.0, false));
        let c = step_cells(
            Some(&DagStepProgress {
                queue_drain: Some(d),
                ..progress(&[("queued{from=lightroom/render_markdown}", 700)], None)
            }),
            Activity::Running,
        );
        // 300 in 30s is 10 a second; 700 left is 70s.
        assert_eq!((c.queue.value, c.eta.value), (Some(700), Some(70)));
    }

    /// `done_total` counts the step's own bar, so it paces the step's own
    /// queue — and is not taken for the pace of a queue the runner keeps.
    #[test]
    fn done_paces_only_the_steps_own_queue() {
        let samples = [
            sample("done_total", "", "02:00", 10),
            sample("queued", "from=a", "02:00", 5),
        ];
        let refs: Vec<&MetricSample> = samples.iter().collect();
        let own = queue_drain(
            &refs,
            &current(&[("queued", 5), ("done_total", 70)]),
            Some(STARTED),
            NOW,
        )
        .unwrap();
        assert_eq!((own.taken, own.counted), (60, true));
        let theirs = queue_drain(
            &refs,
            &current(&[("queued{from=a}", 5), ("done_total", 70)]),
            Some(STARTED),
            NOW,
        )
        .unwrap();
        assert!(!theirs.counted);
    }

    #[test]
    fn queue_sums_every_queued_series_and_ignores_the_rest() {
        let p = progress(
            &[
                ("rows", 1234),
                ("queued", 5),
                ("queued{from=a/ingest}", 7),
                ("queued_rows", 9),
            ],
            None,
        );
        let c = step_cells(Some(&p), Activity::Running);
        assert_eq!(c.queue.value, Some(12));
        assert!(c.queue.detail.unwrap().contains("7 from a/ingest"));
    }

    #[test]
    fn nothing_taken_off_yet_gets_a_word_not_a_figure() {
        let none_yet = step_cells(
            Some(&progress(&[("queued", 50)], Some((0, 60.0)))),
            Activity::Running,
        );
        assert_eq!(none_yet.eta.note.as_deref(), Some(MEASURING));
        let young = step_cells(
            Some(&progress(&[("queued", 50)], Some((10, 5.0)))),
            Activity::Running,
        );
        assert_eq!(young.eta.note.as_deref(), Some(MEASURING));
        let mut drops_only = progress(&[("queued", 50)], Some((0, 60.0)));
        drops_only.queue_drain = drops_only.queue_drain.map(|d| QueueDrain {
            counted: false,
            queued_then: 20,
            ..d
        });
        assert_eq!(
            step_cells(Some(&drops_only), Activity::Running)
                .eta
                .note
                .as_deref(),
            Some(GROWING)
        );
    }

    #[test]
    fn a_stall_outranks_the_estimate() {
        let mut p = progress(&[("queued", 300)], Some((300, 60.0)));
        p.progress_age_secs = Some(90);
        p.log_age_secs = Some(5);
        let c = step_cells(Some(&p), Activity::Running);
        assert_eq!(c.eta.note.as_deref(), Some(STALLED));
        assert!(c.eta.detail.unwrap().contains("busy, not advancing"));
    }

    #[test]
    fn a_finished_step_shows_nothing_once_its_queue_is_empty() {
        let p = progress(&[("queued", 0)], Some((10, 60.0)));
        assert_eq!(
            step_cells(Some(&p), Activity::Idle),
            Cells {
                queue: blank("count"),
                eta: blank("seconds"),
            }
        );
        // Work waiting on a step that has not started is still worth
        // showing, with no estimate.
        let waiting = step_cells(
            Some(&progress(&[("queued{from=a}", 4)], None)),
            Activity::Idle,
        );
        assert_eq!(waiting.queue.value, Some(4));
        assert_eq!(waiting.eta, blank("seconds"));
    }

    /// A step between two of its processes has caught up with its
    /// producer's seals and has no process: its empty queue still shows,
    /// and its ETA never reads stalled, however long the producer takes
    /// to seal again.
    #[test]
    fn a_caught_up_step_shows_its_empty_queue_and_no_estimate() {
        let caught_up = step_cells(
            Some(&progress(&[("queued{from=a}", 0)], None)),
            Activity::CaughtUp,
        );
        assert_eq!(caught_up.queue.value, Some(0));
        assert_eq!(caught_up.eta, blank("seconds"));

        let quiet = DagStepProgress {
            progress_age_secs: Some(600),
            ..progress(&[("queued{from=a}", 3)], None)
        };
        assert_eq!(
            step_cells(Some(&quiet), Activity::Running)
                .eta
                .note
                .as_deref(),
            Some(STALLED)
        );
        let c = step_cells(Some(&quiet), Activity::CaughtUp);
        assert_eq!((c.queue.value, c.eta), (Some(3), blank("seconds")));
    }

    #[test]
    fn a_group_has_no_queue_and_waits_on_its_slowest_step() {
        let fast = step_cells(
            Some(&progress(&[("queued", 10)], Some((60, 60.0)))),
            Activity::Running,
        );
        let slow = step_cells(
            Some(&progress(&[("queued", 100)], Some((10, 60.0)))),
            Activity::Running,
        );
        let g = group_cells(&[("Ingest", &fast), ("Render", &slow)]);
        assert_eq!(g.queue, blank("count"));
        assert_eq!(g.eta.value, slow.eta.value);
        assert!(g.eta.detail.unwrap().starts_with("Render: "));

        let mut stuck = progress(&[("queued", 1)], None);
        stuck.progress_age_secs = Some(300);
        let stuck = step_cells(Some(&stuck), Activity::Running);
        let g = group_cells(&[("Ingest", &stuck), ("Render", &slow)]);
        assert_eq!(g.eta.note.as_deref(), Some(STALLED));
    }

    /// What a step owes is said only at rest: while it works, its queue
    /// says what is ahead, and the count from its last run is stale. A
    /// group shows its first step that owes, by name, and sums nothing.
    #[test]
    fn what_a_step_owes_shows_at_rest_and_a_group_shows_its_first() {
        let owed = |count| Owed {
            count,
            ended: "run r7".into(),
        };
        let at_rest = owed_cell(Some(&owed(412)), Activity::Idle);
        assert_eq!(at_rest.value, Some(412));
        assert!(at_rest
            .detail
            .as_deref()
            .unwrap()
            .contains("before run r7 ended"));
        for activity in [Activity::Running, Activity::CaughtUp] {
            assert_eq!(owed_cell(Some(&owed(412)), activity), blank("count"));
        }
        assert_eq!(owed_cell(Some(&owed(0)), Activity::Idle), blank("count"));
        assert_eq!(owed_cell(None, Activity::Idle), blank("count"));

        let render = owed_cell(Some(&owed(3)), Activity::Idle);
        let none = blank("count");
        let g = group_owed(&[("Ingest", &none), ("Render", &render), ("Index", &at_rest)]);
        assert_eq!(g.value, Some(3));
        assert!(g.detail.unwrap().starts_with("Render: 3 the step saw"));
        assert_eq!(group_owed(&[("Ingest", &none)]), blank("count"));
    }
}
