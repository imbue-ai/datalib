//! What a group's row on the Manage screen says about the steps and
//! applets filed under it: the order they run in, the status the row
//! shows, the instants it calls "last synced" and "last success", and
//! the steps a sync of the group starts at. docs/dev/config_model.md
//! § "What the Manage screen and the wizard make of it" states the
//! rules in prose. A group's bytes come from its own measured series,
//! never a sum of its children's.

use datalib_supervisor_store::run_state::RunState;

use super::status::{compare_stamps, StatusView};

/// The grid's row id for a group. An applet may share its group's id —
/// the `unified_grid_and_search_index` applet sits under the `unified_grid_and_search_index` group — so
/// a group row needs a key no entry can have.
pub fn group_row_key(group_id: &str) -> String {
    format!("group:{group_id}")
}

/// The two kinds of entry filed under a group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildKind {
    Step,
    Applet,
}

pub trait Child {
    fn id(&self) -> &str;
    fn kind(&self) -> ChildKind;
    fn inputs(&self) -> &[String];
}

/// A group's children in pipeline order: a step that reads a sibling
/// comes after it, ties keep config order, and applets — never
/// scheduled — trail the steps.
pub fn pipeline_order<T: Child + Clone>(children: &[T]) -> Vec<T> {
    let steps: Vec<&T> = children
        .iter()
        .filter(|c| c.kind() == ChildKind::Step)
        .collect();
    let applets = children.iter().filter(|c| c.kind() == ChildKind::Applet);
    let sibling_ids: Vec<&str> = steps.iter().map(|s| s.id()).collect();
    let mut placed: Vec<T> = Vec::with_capacity(children.len());
    let mut done: Vec<&str> = Vec::new();
    while placed.len() < steps.len() {
        let ready = steps.iter().find(|s| {
            !done.contains(&s.id())
                && s.inputs().iter().all(|input| {
                    !sibling_ids.contains(&input.as_str()) || done.contains(&input.as_str())
                })
        });
        // A cycle within a group is a config the loader refuses, but
        // this runs against every entry as written: fall back to config
        // order rather than spin.
        let next = ready
            .or_else(|| steps.iter().find(|s| !done.contains(&s.id())))
            .expect("fewer placed than steps, so one is left");
        done.push(next.id());
        placed.push((*next).clone());
    }
    placed.extend(applets.cloned());
    placed
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChildStatus {
    pub id: String,
    pub kind: ChildKind,
    pub status: StatusView,
}

/// The worst a group's child can be, worst first: what a group row shows
/// is the first of these any child is, else its last step's.
const WORST_FIRST: &[&str] = &[
    "running",
    "waiting",
    "failed",
    "config_rejected",
    "interrupted",
    "queued",
    "stopped",
    // After stopped: a step blocked by one before it that stopped or
    // failed says less than that step does.
    "blocked",
    "config_blocked",
    "never_run",
];

/// The status a group row shows, and which child it is read from: its
/// worst child's (`WORST_FIRST`), else the last step in pipeline order —
/// the one whose state says how far the group's data got. A child
/// turned off is passed over (an embed step turned off says nothing
/// about the source), so the group reads Off only when every child is.
/// A child that has never run counts only when a step after it has run:
/// a render that ran over an Import that never did is worth saying, but
/// an embed step the sync has not reached yet does not unsay the sync
/// before it, so the group reads Never run then only when nothing under
/// it has run. A group with only applets reads its last applet.
/// `children` must already be in pipeline order.
pub fn group_status(children: &[ChildStatus]) -> Option<(StatusView, String)> {
    let on: Vec<&ChildStatus> = children.iter().filter(|c| c.status.key != "off").collect();
    if on.is_empty() {
        return children.first().map(read);
    }
    let has_run = |c: &&ChildStatus| c.kind == ChildKind::Step && c.status.key != "never_run";
    let counted: Vec<&ChildStatus> = on
        .iter()
        .enumerate()
        .filter(|(i, c)| c.status.key != "never_run" || on[i + 1..].iter().any(has_run))
        .map(|(_, c)| *c)
        .collect();
    let on = if counted.is_empty() { on } else { counted };
    for key in WORST_FIRST
        .iter()
        .filter(|k| **k != "never_run" || on.iter().any(has_run))
    {
        if let Some(child) = on.iter().find(|c| c.status.key == *key) {
            return Some(read(child));
        }
    }
    let last_step = on.iter().rfind(|c| c.kind == ChildKind::Step);
    last_step.or(on.last()).map(|c| read(c))
}

/// The child's view, with the child named in the detail so the group's
/// tooltip says where its word came from.
fn read(child: &ChildStatus) -> (StatusView, String) {
    let detail = match &child.status.detail {
        Some(d) => format!("{}: {d}", child.id),
        None => child.id.clone(),
    };
    let status = StatusView {
        detail: Some(detail),
        ..child.status.clone()
    };
    (status, child.id.clone())
}

/// Where one of a group's steps stands in the sync under way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InSync {
    /// Turned off, or this sync does not reach it.
    Outside,
    /// It has work left in an open request, or is running.
    Left,
    /// It ran in this run and has no work left.
    Complete,
}

impl InSync {
    /// `run_state` is the step's state in the run under way, absent when
    /// it has not run in it or no run is under way.
    pub fn of(on: bool, has_work_left: bool, run_state: Option<RunState>) -> Self {
        match run_state {
            _ if !on => InSync::Outside,
            _ if has_work_left => InSync::Left,
            Some(s) if s.is_terminal() => InSync::Complete,
            Some(_) => InSync::Left,
            None => InSync::Outside,
        }
    }
}

/// How many of the steps this sync reaches it has finished, and how many
/// it reaches; `None` when it reaches none.
pub fn sync_progress(steps: &[InSync]) -> Option<(usize, usize)> {
    let reached = steps.iter().filter(|s| **s != InSync::Outside).count();
    let complete = steps.iter().filter(|s| **s == InSync::Complete).count();
    (reached > 0).then_some((complete, reached))
}

/// What a group row says while it is busy: the word of the step it reads
/// its status from, that step's name, and how far the sync has got
/// through the group ("Running: Download · 1/3 complete"). `None` for a
/// group at rest, which keeps its child's word alone.
pub fn busy_label(
    status: &StatusView,
    step_name: &str,
    progress: Option<(usize, usize)>,
) -> Option<String> {
    if !matches!(status.key.as_str(), "running" | "waiting" | "queued") {
        return None;
    }
    let named = format!("{}: {step_name}", status.label);
    Some(match progress {
        Some((complete, reached)) => format!("{named} \u{b7} {complete}/{reached} complete"),
        None => named,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChildStamp {
    pub is_ingest: bool,
    pub at: Option<String>,
}

/// A group's instant for one of its children's stamps — last synced,
/// last success: its ingest step's, else the newest any child reports.
/// The ingest step is what "synced" means for a source, so a render
/// that ran later does not move the group's stamp.
pub fn group_instant(children: &[ChildStamp]) -> Option<String> {
    if let Some(ingest) = children.iter().find(|c| c.is_ingest) {
        return ingest.at.clone();
    }
    children
        .iter()
        .filter_map(|c| c.at.as_deref())
        .max_by(|a, b| compare_stamps(Some(a), Some(b)))
        .map(str::to_string)
}

/// The steps a sync of the group starts at: its steps with no declared
/// inputs, less any the loader dropped. `datalib-pipeline sync` takes
/// exactly these, and everything downstream follows.
pub fn group_seeds<T: Child>(children: &[T], is_dropped: impl Fn(&T) -> bool) -> Vec<String> {
    children
        .iter()
        .filter(|c| c.kind() == ChildKind::Step && c.inputs().is_empty() && !is_dropped(c))
        .map(|c| c.id().to_string())
        .collect()
}

/// The steps a sync of a diff group starts at: what its step reads —
/// its source's ingest step — since a diff group has no source step of
/// its own and its render runs in the source's chain. Dropped steps
/// are left out as above.
pub fn diff_group_seeds<T: Child>(children: &[T], is_dropped: impl Fn(&T) -> bool) -> Vec<String> {
    let mut seeds: Vec<String> = children
        .iter()
        .filter(|c| c.kind() == ChildKind::Step && !is_dropped(c))
        .flat_map(|c| c.inputs().iter().cloned())
        .collect();
    seeds.sort();
    seeds.dedup();
    seeds
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, PartialEq)]
    struct C {
        id: String,
        kind: ChildKind,
        inputs: Vec<String>,
    }
    impl Child for C {
        fn id(&self) -> &str {
            &self.id
        }
        fn kind(&self) -> ChildKind {
            self.kind
        }
        fn inputs(&self) -> &[String] {
            &self.inputs
        }
    }
    fn step(id: &str, inputs: &[&str]) -> C {
        C {
            id: id.into(),
            kind: ChildKind::Step,
            inputs: inputs.iter().map(|s| s.to_string()).collect(),
        }
    }
    fn applet(id: &str) -> C {
        C {
            id: id.into(),
            kind: ChildKind::Applet,
            inputs: vec![],
        }
    }
    fn ids(v: &[C]) -> Vec<&str> {
        v.iter().map(|c| c.id.as_str()).collect()
    }

    fn view(key: &str, at: Option<&str>, detail: Option<&str>) -> StatusView {
        StatusView {
            key: key.into(),
            label: key.into(),
            at: at.map(str::to_string),
            detail: detail.map(str::to_string),
            ..Default::default()
        }
    }
    fn child(id: &str, key: &str, kind: ChildKind, at: Option<&str>) -> ChildStatus {
        ChildStatus {
            id: id.into(),
            kind,
            status: view(key, at, None),
        }
    }
    use ChildKind::{Applet, Step};

    /// The scaffold files the `unified_grid_and_search_index` applet under the
    /// `unified_grid_and_search_index` group; both are rows, and the grid keys rows by id.
    #[test]
    fn group_row_key_cannot_collide_with_an_applet_that_shares_the_groups_id() {
        assert_ne!(
            group_row_key("unified_grid_and_search_index"),
            "unified_grid_and_search_index"
        );
    }

    #[test]
    fn pipeline_order_puts_a_step_after_the_sibling_it_reads_whatever_the_config_order() {
        let out = pipeline_order(&[
            step("s/render_markdown", &["s/ingest"]),
            step("s/ingest", &[]),
        ]);
        assert_eq!(ids(&out), ["s/ingest", "s/render_markdown"]);
    }

    #[test]
    fn pipeline_order_keeps_config_order_between_steps_that_do_not_read_each_other() {
        let out = pipeline_order(&[
            step("u/unified_grid_and_search_index", &["a/render_markdown"]),
            step("u/embedding_map", &["a/render_markdown"]),
        ]);
        assert_eq!(
            ids(&out),
            ["u/unified_grid_and_search_index", "u/embedding_map"]
        );
    }

    #[test]
    fn pipeline_order_trails_the_applets_which_are_never_scheduled() {
        let out = pipeline_order(&[
            applet("u"),
            step("u/embedding_map", &[]),
            step("u/unified_grid_and_search_index", &[]),
        ]);
        assert_eq!(
            ids(&out),
            ["u/embedding_map", "u/unified_grid_and_search_index", "u"]
        );
    }

    #[test]
    fn pipeline_order_does_not_spin_on_a_cycle() {
        let out = pipeline_order(&[step("s/a", &["s/b"]), step("s/b", &["s/a"])]);
        assert_eq!(ids(&out), ["s/a", "s/b"]);
    }

    #[test]
    fn a_step_is_complete_once_it_ran_in_this_run_and_has_no_work_left() {
        use InSync::{Complete, Left, Outside};
        assert_eq!(InSync::of(true, false, Some(RunState::Succeeded)), Complete);
        assert_eq!(
            InSync::of(true, false, Some(RunState::SkippedUpToDate)),
            Complete
        );
        assert_eq!(InSync::of(true, false, Some(RunState::Failed)), Complete);
        assert_eq!(InSync::of(true, false, Some(RunState::Running)), Left);
        // Ran earlier in this run, and an open request has more for it.
        assert_eq!(InSync::of(true, true, Some(RunState::Succeeded)), Left);
        assert_eq!(InSync::of(true, true, None), Left);
        assert_eq!(InSync::of(true, false, None), Outside);
        assert_eq!(InSync::of(false, true, Some(RunState::Running)), Outside);
    }

    #[test]
    fn sync_progress_counts_only_the_steps_the_sync_reaches() {
        use InSync::{Complete, Left, Outside};
        assert_eq!(
            sync_progress(&[Complete, Left, Left, Outside]),
            Some((1, 3))
        );
        assert_eq!(sync_progress(&[Left, Left, Left]), Some((0, 3)));
        assert_eq!(sync_progress(&[Outside, Outside]), None);
        assert_eq!(sync_progress(&[]), None);
    }

    /// A busy group said only "Running", leaving which step, and how far
    /// the sync had got through the group, to the tooltip.
    #[test]
    fn a_busy_group_names_its_step_and_how_far_the_sync_has_got() {
        let running = StatusView {
            label: "Running".into(),
            ..view("running", None, None)
        };
        assert_eq!(
            busy_label(&running, "Download", Some((0, 3))).as_deref(),
            Some("Running: Download \u{b7} 0/3 complete")
        );
        let queued = StatusView {
            label: "Queued".into(),
            ..view("queued", None, None)
        };
        assert_eq!(
            busy_label(&queued, "Render markdown", Some((1, 3))).as_deref(),
            Some("Queued: Render markdown \u{b7} 1/3 complete")
        );
        assert_eq!(
            busy_label(&queued, "Render markdown", None).as_deref(),
            Some("Queued: Render markdown")
        );
        for at_rest in [
            "succeeded",
            "failed",
            "skipped_up_to_date",
            "never_run",
            "off",
        ] {
            assert_eq!(
                busy_label(&view(at_rest, None, None), "Download", Some((3, 3))),
                None
            );
        }
    }

    #[test]
    fn group_status_is_empty_for_a_group_with_nothing_under_it() {
        assert_eq!(group_status(&[]), None);
    }

    #[test]
    fn group_status_is_running_while_any_child_runs_whichever_it_is() {
        let got = group_status(&[
            child("s/ingest", "succeeded", Step, None),
            child("s/render_markdown", "running", Step, None),
        ])
        .unwrap();
        assert_eq!(got.0.key, "running");
        assert_eq!(got.1, "s/render_markdown");
    }

    #[test]
    fn group_status_is_failed_when_any_child_failed_even_if_a_later_one_is_up_to_date() {
        let got = group_status(&[
            child("s/ingest", "failed", Step, None),
            child("s/render_markdown", "skipped_up_to_date", Step, None),
        ])
        .unwrap();
        assert_eq!(got.0.key, "failed");
        assert_eq!(got.1, "s/ingest");
    }

    /// A failed download read "Queued" for minutes while the steps after
    /// it waited their turn on what it last saved, hiding the failure.
    #[test]
    fn group_status_is_failed_over_a_later_child_that_is_queued() {
        let got = group_status(&[
            child("s/ingest", "failed", Step, None),
            child("s/render_markdown", "succeeded", Step, None),
            child("s/embed", "queued", Step, None),
        ])
        .unwrap();
        assert_eq!(got.0.key, "failed");
        assert_eq!(got.1, "s/ingest");
    }

    /// A stopped download reads through to its group the way a failed
    /// one does: "blocked" on the render step after it would say less.
    #[test]
    fn group_status_is_stopped_when_a_child_was_stopped() {
        let got = group_status(&[
            child("s/ingest", "stopped", Step, None),
            child("s/render_markdown", "blocked", Step, None),
        ])
        .unwrap();
        assert_eq!(got.0.key, "stopped");
        assert_eq!(got.1, "s/ingest");
    }

    /// The fetch succeeded and the render is still queued: the group
    /// has not finished, and the last step is what says so.
    #[test]
    fn group_status_otherwise_reads_the_last_step_in_pipeline_order() {
        let got = group_status(&[
            child("s/ingest", "succeeded", Step, None),
            child("s/render_markdown", "queued", Step, None),
        ])
        .unwrap();
        assert_eq!(got.0.key, "queued");
        assert_eq!(got.1, "s/render_markdown");
    }

    /// A source added while another source's sync runs: its ingest waits
    /// for that sync to end and its render has never run. The row said
    /// "Never run" beside a Stop button, with nothing to say why.
    #[test]
    fn group_status_is_queued_while_an_earlier_step_waits_to_run() {
        let got = group_status(&[
            child("s/ingest", "queued", Step, None),
            child("s/render_markdown", "never_run", Step, None),
        ])
        .unwrap();
        assert_eq!(got.0.key, "queued");
        assert_eq!(got.1, "s/ingest");
    }

    /// A source with its embed step turned off read "Off" while its
    /// download sat in the queue, hiding that anything was about to run.
    #[test]
    fn group_status_is_queued_over_a_child_that_is_turned_off() {
        let got = group_status(&[
            child("s/ingest", "queued", Step, None),
            child("s/embed", "off", Step, None),
        ])
        .unwrap();
        assert_eq!(got.0.key, "queued");
        assert_eq!(got.1, "s/ingest");
    }

    /// The demo, baked without its embed steps, read "Never run" on every
    /// source beside "Synced seconds ago": a step that has never run
    /// unsaid the sync its siblings had finished.
    #[test]
    fn group_status_passes_over_a_child_that_has_never_run() {
        let got = group_status(&[
            child("s/ingest", "succeeded", Step, None),
            child("s/render_markdown", "succeeded", Step, None),
            child("s/embed", "never_run", Step, None),
        ])
        .unwrap();
        assert_eq!(got.0.key, "succeeded");
        assert_eq!(got.1, "s/render_markdown");

        let nothing_yet = group_status(&[
            child("s/ingest", "never_run", Step, None),
            child("s/embed", "never_run", Step, None),
        ])
        .unwrap();
        assert_eq!(nothing_yet.0.key, "never_run");
        assert_eq!(nothing_yet.1, "s/embed");
    }

    /// On the demo a source's Import had never run and held the error,
    /// while its render and embed had run: the row read Succeeded, and a
    /// green mark on its chip would have said more than that.
    #[test]
    fn group_status_is_never_run_when_a_step_never_ran_and_one_after_it_did() {
        let got = group_status(&[
            child("s/ingest", "never_run", Step, None),
            child("s/render_markdown", "succeeded", Step, None),
            child("s/embed", "succeeded", Step, None),
        ])
        .unwrap();
        assert_eq!(got.0.key, "never_run");
        assert_eq!(got.1, "s/ingest");
    }

    /// The group reads the worst of its steps, not its last: a download
    /// the loop never saw end is not unsaid by the render after it.
    #[test]
    fn group_status_is_interrupted_or_not_loaded_over_a_later_success() {
        for key in ["interrupted", "config_rejected"] {
            let got = group_status(&[
                child("s/ingest", key, Step, None),
                child("s/render_markdown", "succeeded", Step, None),
            ])
            .unwrap();
            assert_eq!(got.0.key, key);
            assert_eq!(got.1, "s/ingest");
        }
    }

    /// An applet trails the steps and is never scheduled, so its running
    /// does not make an embed step the sync has not reached count.
    #[test]
    fn group_status_passes_over_a_never_run_step_followed_only_by_an_applet() {
        let got = group_status(&[
            child("s/ingest", "succeeded", Step, None),
            child("s/embed", "never_run", Step, None),
            child("s_view", "succeeded", Applet, None),
        ])
        .unwrap();
        assert_eq!(got.0.key, "succeeded");
        assert_eq!(got.1, "s/ingest");
    }

    /// A source at rest with its embed step turned off read "Off", as
    /// though the whole source were, when everything it runs had
    /// succeeded.
    #[test]
    fn group_status_passes_over_a_child_that_is_turned_off() {
        let got = group_status(&[
            child("s/ingest", "succeeded", Step, None),
            child("s/render_markdown", "skipped_up_to_date", Step, None),
            child("s/embed", "off", Step, None),
        ])
        .unwrap();
        assert_eq!(got.0.key, "skipped_up_to_date");
        assert_eq!(got.1, "s/render_markdown");

        let failed = group_status(&[
            child("s/ingest", "failed", Step, None),
            child("s/embed", "off", Step, None),
        ])
        .unwrap();
        assert_eq!(failed.0.key, "failed");
    }

    #[test]
    fn group_status_is_off_when_every_child_is() {
        let got = group_status(&[
            child("s/ingest", "off", Step, None),
            child("s/render_markdown", "off", Step, None),
        ])
        .unwrap();
        assert_eq!(got.0.key, "off");
        assert_eq!(got.1, "s/ingest");
    }

    #[test]
    fn group_status_reads_the_last_step_not_a_trailing_applet() {
        let got = group_status(&[
            child("u/unified_grid_and_search_index", "succeeded", Step, None),
            child("u/embedding_map", "skipped_up_to_date", Step, None),
            child("u", "succeeded", Applet, None),
        ])
        .unwrap();
        assert_eq!(got.1, "u/embedding_map");
    }

    #[test]
    fn group_status_falls_back_to_an_applet_when_the_group_has_only_applets() {
        let got = group_status(&[child("view", "succeeded", Applet, None)]).unwrap();
        assert_eq!(got.1, "view");
    }

    /// The group row is the only place an applet's health shows while
    /// the group is folded.
    #[test]
    fn group_status_counts_an_applet_that_failed_to_start_as_a_failure() {
        let got = group_status(&[
            child("s/ingest", "succeeded", Step, None),
            child("s/render_markdown", "succeeded", Step, None),
            child("s_view", "failed", Applet, None),
        ])
        .unwrap();
        assert_eq!(got.0.key, "failed");
        assert_eq!(got.1, "s_view");
    }

    #[test]
    fn group_status_names_the_child_in_the_detail() {
        let with_detail = ChildStatus {
            id: "s/ingest".into(),
            kind: Step,
            status: view("failed", None, Some("boom")),
        };
        assert_eq!(
            group_status(&[with_detail]).unwrap().0.detail.as_deref(),
            Some("s/ingest: boom")
        );
        let plain = child("s/ingest", "succeeded", Step, None);
        assert_eq!(
            group_status(&[plain]).unwrap().0.detail.as_deref(),
            Some("s/ingest")
        );
    }

    #[test]
    fn group_status_keeps_the_childs_instant_which_feeds_last_synced() {
        let got = group_status(&[child(
            "s/ingest",
            "succeeded",
            Step,
            Some("2026-09-10T10:00:00+02:00"),
        )])
        .unwrap();
        assert_eq!(got.0.at.as_deref(), Some("2026-09-10T10:00:00+02:00"));
    }

    fn stamp(is_ingest: bool, at: Option<&str>) -> ChildStamp {
        ChildStamp {
            is_ingest,
            at: at.map(str::to_string),
        }
    }

    #[test]
    fn group_instant_is_the_ingest_steps_instant_even_when_the_render_ran_later() {
        let got = group_instant(&[
            stamp(true, Some("2026-09-10T10:00:00+02:00")),
            stamp(false, Some("2026-09-10T10:05:00+02:00")),
        ]);
        assert_eq!(got.as_deref(), Some("2026-09-10T10:00:00+02:00"));
    }

    #[test]
    fn group_instant_is_none_while_the_ingest_step_has_never_run_whatever_the_render_says() {
        let got = group_instant(&[
            stamp(true, None),
            stamp(false, Some("2026-09-10T10:05:00+02:00")),
        ]);
        assert_eq!(got, None);
    }

    /// Stamps in different offsets: the comparison is on the instant.
    #[test]
    fn group_instant_is_the_newest_childs_instant_for_a_group_with_no_ingest_step() {
        let got = group_instant(&[
            stamp(false, Some("2026-09-10T10:00:00+02:00")),
            stamp(false, Some("2026-09-10T09:30:00+00:00")),
            stamp(false, None),
        ]);
        assert_eq!(got.as_deref(), Some("2026-09-10T09:30:00+00:00"));
    }

    #[test]
    fn group_instant_is_none_when_nothing_has_run() {
        assert_eq!(group_instant(&[stamp(false, None)]), None);
    }

    #[test]
    fn group_seeds_is_the_groups_steps_with_no_inputs() {
        let got = group_seeds(
            &[
                step("s/ingest", &[]),
                step("s/render_markdown", &["s/ingest"]),
                applet("v"),
            ],
            |_| false,
        );
        assert_eq!(got, ["s/ingest"]);
    }

    #[test]
    fn group_seeds_leaves_out_a_step_the_loader_dropped() {
        let got = group_seeds(&[step("s/ingest", &[])], |c| c.id == "s/ingest");
        assert!(got.is_empty());
    }

    #[test]
    fn group_seeds_is_empty_for_a_group_whose_steps_all_read_something() {
        let got = group_seeds(
            &[step(
                "u/unified_grid_and_search_index",
                &["a/render_markdown"],
            )],
            |_| false,
        );
        assert!(got.is_empty());
    }

    #[test]
    fn a_diff_groups_sync_starts_at_its_sources_ingest() {
        let got = diff_group_seeds(&[step("s-diff/render_markdown", &["s/ingest"])], |_| false);
        assert_eq!(got, ["s/ingest"]);
        let dropped = diff_group_seeds(&[step("s-diff/render_markdown", &["s/ingest"])], |_| true);
        assert!(dropped.is_empty());
    }
}
