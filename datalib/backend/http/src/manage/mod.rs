//! `GET /api/manage/rows`: the Manage screen's tree, assembled. One row
//! per entry in the config *file* — a group with its steps and applets
//! under it — plus one for `system/`, which no config names but which
//! is on disk like the rest; with the status, timestamps, sizes and
//! actions the screen draws, joined here from the config, the loop's
//! `steps` and `requests` tables, the run store, the usage sampler and
//! the applet supervisor, and typed by the columns the response declares.
//! What stays in the browser is what needs the wizard's descriptors:
//! whether the form can edit a row, what Browse opens, and an ingest
//! step's Download/Import label.

mod buttons;
mod dashboard;
mod group;
mod ingest_word;
mod items;
mod problems;
mod queue;
mod spend;
mod status;
mod summary;

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use datalib_columns::{
    source_catalog, Action, Chip, ColumnSpec, ColumnType, Identity, Quantity, Sample, Timeseries,
};
use datalib_config::written::{WrittenApplet, WrittenEntries, WrittenGroup, WrittenStep};
use datalib_config::{Diagnostic, EntryKind, Severity};
use datalib_supervisor_store::record::StepRow;
use datalib_supervisor_store::state::StateKind;
use datalib_supervisor_store::store::RequestRow;
use serde::{Deserialize, Serialize};

use crate::usage::OutputStorage;
use crate::{usage, AppState, DagRunInfo, DagSnapshot, SnapshotTimings};
use buttons::SyncOffer;
use group::{Child, ChildKind, ChildStamp, ChildStatus};
use status::{StatusView, StepEdges};

pub use dashboard::get_dashboard;
pub use items::{by_step as items_by_step, WINDOW as ITEMS_WINDOW};
pub use problems::{counts_by_step, writing, IndexCounts, ProblemCounts};
pub use queue::{owed_by_step, queue_drain, Owed, QueueDrain};
pub use spend::by_step as spend_by_step;
pub use status::dropped_detail;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RowKind {
    Group,
    Step,
    Applet,
    /// `system/`: the run log and the app's own stores. Not a config
    /// entry — nothing syncs, edits or removes it — but it takes disk
    /// and its log is browsable.
    System,
    /// A heading the config never wrote: Applets, over the applets filed
    /// under no group. It holds rows and does nothing itself.
    Section,
}

/// The Applets heading's row key and id. Not a path-safe group id, so no
/// group or entry can share it.
const APPLETS_SECTION_KEY: &str = "section:applets";

/// The built-in functions by what they do. Mirrors
/// `datalib_step::function::Function`; a step outside any group has no
/// function and is a custom executable, `other`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Ingest,
    Render,
    Index,
    Other,
}

impl Phase {
    fn of_function(function: Option<&str>) -> Self {
        match function {
            Some("ingest") => Phase::Ingest,
            Some("render_markdown") | Some("render_time_series") | Some("render_occurrences") => {
                Phase::Render
            }
            Some("unified_grid_and_search_index")
            | Some("time_series_index")
            | Some("embed")
            | Some("embed_images")
            | Some("embedding_map") => Phase::Index,
            _ => Phase::Other,
        }
    }

    /// The word behind the step-role glyph, and the glyph's token.
    fn label(self) -> &'static str {
        match self {
            Phase::Ingest => "Ingest",
            Phase::Render => "Render",
            Phase::Index => "Index",
            Phase::Other => "Step",
        }
    }
    fn icon(self) -> &'static str {
        match self {
            Phase::Ingest => "step:ingest",
            Phase::Render => "step:render",
            Phase::Index => "step:index",
            Phase::Other => "step:other",
        }
    }
}

/// The columns the rows carry, in the order the screen shows them.
pub fn columns() -> Vec<ColumnSpec> {
    vec![
        ColumnSpec::new("name", "Name", ColumnType::Identity)
            .describe("What the config calls it, led by the mark of the service a source mirrors or the glyph of what a step does; its id — for a group, the folder under the data root — is on hover. After it, in red and yellow, the errors (records dropped) and warnings (records kept with something lost) in its problems list, leaving out the ones you muted; double-click them for exactly those rows. In grey, what only its log holds: each time in its last run that its process failed and was started again because what it reads changed, and what a step that keeps no problems list counted. On System, the yellow number is the config's warnings; double-click it for the config.")
            .editable()
            .badges("problems"),
        ColumnSpec::new("actions", "Actions", ColumnType::Actions)
            .describe("Browse this row's data, sync it \u{2014} or stop the sync in progress \u{2014} and open its sync dashboard."),
        ColumnSpec::new("status", "Status", ColumnType::Status)
            .describe("What it is doing now, or did last, and when it got there. While it has work queued: how much the step says is still ahead of it (a group shows none, since its steps count different things), then when that is done at the pace work has come off the queue over the last two minutes (or since the step started; a group waits on its slowest step) \u{2014} or a word when there is no pace to go by: stalled, measuring, growing, flat. At rest after a run that stopped, failed or gave up, what it saw waiting and did not get to, which the next sync starts on: 412 owed (a group shows its first step that owes). Hover any part for why; double-click for the log."),
        ColumnSpec::new("items", "Items", ColumnType::Timeseries)
            .describe("How many things this source holds \u{2014} messages, readings, events \u{2014} whole store, as of its last render, with the last few days of syncs behind it. Hover for how many documents they sit in. Blank means it has never counted."),
        ColumnSpec::new("spend", "Modal spend", ColumnType::Timeseries)
            .hide_when_uniform()
            .describe("What this step's Modal Sandboxes cost, at Modal's list price, over the runs the run store keeps, with the total climbing run by run behind it. Only an `embed` step that sent chunks to Modal spends; a group shows its step's. Hover for the latest run's Sandboxes and Sandbox time. An estimate, set high on purpose; your Modal bill is the real figure."),
        ColumnSpec::new("last_synced", "Last synced", ColumnType::Timestamp)
            .hidden()
            .describe("When it last ran, whatever came of it. A source's is its ingest step's."),
        ColumnSpec::new("last_success", "Last success", ColumnType::Timestamp)
            .hidden()
            .describe("When it last ran without failing \u{2014} for a source, the last moment its mirror is known to have matched upstream. Older than Last synced when the runs since have failed; blank if none has succeeded."),
        ColumnSpec::new("disk", "Size", ColumnType::Timeseries)
            .describe("What this tree weighs, with the last few minutes behind it."),
    ]
}

#[derive(Debug, Clone, Serialize)]
pub struct ManageRow {
    /// Identity: the tree this entry writes — for a group, the
    /// directory its steps write into — and what every action is
    /// keyed on.
    pub id: String,
    /// The grid's row id. The entry id for a step or an applet; for a
    /// group, `group:<id>`, because the `unified_grid_and_search_index` applet shares
    /// its group's id and both are rows.
    pub key: String,
    /// Where the row sits in the tree: `[key]` at the top level, or
    /// `[<group key>, key]` under its group.
    pub path: Vec<String>,
    pub kind: RowKind,
    /// A group's or a step's node, `datalib:node/<id as words>-<uuid>`
    /// (`datalib_uri::library::group_name`): what a chip names it by.
    /// Null for any other row.
    pub node: Option<String>,
    /// The group this entry is filed under, when the config declares
    /// it. An entry naming a group the config lacks is shown at the top
    /// level, where its dropped status says what is wrong.
    pub group: Option<String>,
    /// The group written on the entry, declared or not. What Edit
    /// looks up.
    pub written_group: Option<String>,
    pub inputs: Vec<String>,
    pub phase: Phase,
    pub function: Option<String>,
    /// A step's `params`, as JSON. `{}` off a step.
    pub params: serde_json::Value,
    /// The Name column: the label the config gives it, led by a group's
    /// mark or followed by a step's role glyph. Under a group a step is
    /// labelled by what it does there ("Render markdown", "Download").
    pub name: Identity,
    /// The source type, resolved. None for a group that mirrors nothing
    /// and the steps under it.
    pub r#type: Option<Identity>,
    /// The loader's reason this entry is not in the pipeline, or null
    /// if it is. A dropped entry still has a row — it is still in the
    /// file, and the file is what the user edits.
    pub dropped: Option<Diagnostic>,
    pub status: StatusView,
    /// For a group row, the child whose status it shows — the row a
    /// double-click on Status opens the log of.
    pub status_from: Option<String>,
    /// The work the step says is ahead of it, summed over a group.
    pub queue: Quantity,
    /// When that work is done at its recent pace — see `manage::queue`.
    pub eta: Quantity,
    /// At rest, what the step's own queue still held when its last run
    /// ended: work it owes the next sync. A group shows its first step
    /// that owes.
    pub owed: Quantity,
    /// The errors and warnings the step found, drawn after the name —
    /// see `manage::problems`. A group shows the sum of its steps'; the
    /// System row, the config's warnings.
    pub problems: Vec<Chip>,
    /// The problems grid's query for exactly the rows the red and yellow
    /// numbers count; `None` when they count none.
    pub problems_query: Option<String>,
    /// The items its store holds, as of the run it last counted in,
    /// with the series behind the number — see `manage::items`. No
    /// value, drawn blank, for a row that has never counted, which is
    /// every row but a render step and the group above it.
    pub items: Timeseries,
    /// What its Modal Sandboxes cost over the runs the store keeps — see
    /// `manage::spend`. Blank for every row but an `embed` step that sent
    /// chunks to Modal and the group above it.
    pub spend: Timeseries,
    pub last_synced: Option<String>,
    /// When it last succeeded; see `Status::last_success_at`.
    pub last_success: Option<String>,
    /// Bytes on disk, with the recent measurements behind the number.
    pub disk: Timeseries,
    /// The Sync column: a Sync button, or a Stop button while an open
    /// request wants this row.
    pub actions: Vec<Action>,
    /// What a sync of this row starts at: the step itself, or for a
    /// group its steps with no inputs. Empty exactly when the sync
    /// action says why.
    pub seeds: Vec<String>,
    pub reveal_blocked: Option<String>,
    /// The open requests this row has work left in: what the Stop action
    /// stops. Several for a step more than one source's sync reaches.
    pub stop_request_ids: Vec<String>,
    /// Who turned this step off, while it is off.
    pub turned_off_by: Option<String>,
    /// The run (the request) the step's last invocation served — where
    /// its log is. Empty when it has never run, or last ran under an older
    /// build, whose runs name no request.
    pub last_run_id: String,
    /// The open request this step is working in — where its live log is.
    pub live_run_id: Option<String>,
    /// Absolute path to reveal: the first output that exists.
    pub reveal_path: Option<String>,
    /// A download step's raw store, absolute, once it exists: what
    /// Browse opens on this row in the desktop app.
    pub raw_store_path: Option<String>,
}

/// The data root as a whole, for the status bar.
#[derive(Debug, Clone, Serialize)]
pub struct RootStorage {
    pub root: OutputStorage,
    pub window_secs: u64,
    pub measured_at_utc: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ManageResponse {
    pub ok: bool,
    /// Why there are no rows: the file is not TOML at all. An entry
    /// with a problem is a row with a `dropped` reason, not an error.
    pub error: Option<String>,
    pub columns: Vec<ColumnSpec>,
    /// The rows form a tree; each carries its `path`.
    pub tree: bool,
    /// The run in flight, or the one that finished last.
    pub run: Option<DagRunInfo>,
    pub storage: RootStorage,
    pub rows: Vec<ManageRow>,
    /// Why no sync can be opened from this screen right now, when one
    /// cannot: the runner is missing or keeps stopping. Every row's Sync
    /// says the same.
    pub sync_paused: Option<String>,
}

/// A Manage answer that takes this long says where the time went: the
/// request line has only the total, and the run store's slow-statement
/// warnings do not say who asked.
const SLOW_ANSWER: Duration = Duration::from_secs(1);

/// Where one Manage answer spent its time, besides the walk.
#[derive(Debug, Default)]
struct Took {
    record: SnapshotTimings,
    requests: Duration,
    /// Everything after the run and request reads: the sampler's last
    /// numbers, the config's check, the join.
    assembly: Duration,
}

fn ms(d: Duration) -> u64 {
    d.as_millis() as u64
}

pub async fn get_manage_rows(
    State(s): State<AppState>,
    Query(p): Query<crate::RefreshParams>,
    headers: HeaderMap,
) -> Result<Json<ManageResponse>, (StatusCode, String)> {
    crate::refuse_refresh("/api/manage/rows", &p)?;
    answer(&s, &headers, false).await
}

/// `POST /api/manage/rows/refresh`: walk the disk, then answer as the
/// GET does.
pub async fn refresh_manage_rows(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ManageResponse>, crate::Refusal> {
    answer(&s, &headers, true).await
}

async fn answer(
    s: &AppState,
    headers: &HeaderMap,
    refresh: bool,
) -> Result<Json<ManageResponse>, crate::Refusal> {
    let started = Instant::now();
    if refresh {
        usage::sample_on_demand(&s.usage, &s.app, s.root.clone(), &s.root_tx).await;
    }
    let walk = started.elapsed();
    let (response, took) = manage_rows(s).await?;
    let summary_started = Instant::now();
    if response.ok {
        summary::record(
            &s.root,
            &response.rows,
            response.run.as_ref(),
            response.storage.root.bytes,
        );
    }
    let summary = summary_started.elapsed();
    let total = started.elapsed();
    if total >= SLOW_ANSWER {
        let card = headers
            .get(crate::ui_events::CARD_HEADER)
            .and_then(|v| v.to_str().ok());
        tracing::info!(
            ms = ms(total),
            refresh,
            walk_ms = ms(walk),
            loop_record_ms = ms(took.record.loop_store),
            run_progress_ms = ms(took.record.run_progress),
            run_metrics_ms = ms(took.record.run_metrics),
            requests_ms = ms(took.requests),
            assembly_ms = ms(took.assembly),
            summary_ms = ms(summary),
            card,
            "the Manage rows were slow to assemble"
        );
    }
    Ok(Json(response))
}

/// Every row of the Manage table as it stands: the config as written,
/// the loop's store, the disk. What the table and a chip both read.
async fn manage_rows(s: &AppState) -> Result<(ManageResponse, Took), crate::Refusal> {
    let config_path = s.config_path();
    let text = std::fs::read_to_string(&config_path).unwrap_or_default();
    let record = crate::dag_snapshot(&s.root, &s.sync)
        .await
        .map_err(crate::unread)?;
    // After `record`: a request its steps name was opened before the loop
    // saved those rows, so it is there to read, open or not.
    let requests_started = Instant::now();
    let requests = requests_named(s, &record).await;
    let assembly_started = Instant::now();
    let mut took = Took {
        record: record.took,
        requests: assembly_started - requests_started,
        assembly: Duration::ZERO,
    };
    let storage = s
        .usage
        .snapshot(s.root.as_path(), &usage::measured_trees(&config_path))
        .await;
    let root_storage = RootStorage {
        root: storage.root.clone(),
        window_secs: storage.window_secs,
        measured_at_utc: storage.measured_at_utc.clone(),
    };
    let written = match datalib_config::written::entries_as_written(&text) {
        Ok(w) => w,
        Err(e) => {
            took.assembly = assembly_started.elapsed();
            let response = ManageResponse {
                ok: false,
                error: Some(e),
                columns: columns(),
                tree: true,
                run: record.run,
                storage: root_storage,
                rows: Vec::new(),
                sync_paused: None,
            };
            return Ok((response, took));
        }
    };
    let diagnostics = datalib_step_graph::config_check::check_text(&text).diagnostics;
    let applet_errors = s.applets.frontend_view().applet_errors;

    let raw_stores = raw_stores(&storage.outputs);
    let trouble = s.sync.trouble();
    let sync_paused = trouble.as_deref();
    let rows = Snapshot {
        written: &written,
        diagnostics: &diagnostics,
        record: &record,
        requests: &requests,
        outputs: &storage.outputs,
        raw_stores: &raw_stores,
        applet_errors: &applet_errors,
        sync_paused,
    }
    .rows();
    took.assembly = assembly_started.elapsed();
    let response = ManageResponse {
        ok: true,
        error: None,
        columns: columns(),
        tree: true,
        run: record.run,
        storage: root_storage,
        rows,
        sync_paused: sync_paused.map(str::to_string),
    };
    Ok((response, took))
}

#[derive(Debug, Deserialize)]
pub struct EntitiesBody {
    /// Groups' and steps' nodes, by name.
    #[serde(default)]
    entities: Vec<String>,
    /// Groups and steps by their config ids, for a caller that has only
    /// the id (a typed `source:` term, a card's arguments): each answer's
    /// `row.node` is the node's name.
    #[serde(default)]
    groups: Vec<String>,
    #[serde(default)]
    steps: Vec<String>,
}

/// What a chip naming a group or a step shows: its name as the config
/// gives it now, its mark, what the mark stands for, and its status —
/// and its row of the Sources table, whose actions are the chip's menu.
#[derive(Debug, Clone, Serialize)]
pub struct EntityView {
    pub label: String,
    pub icon: Option<String>,
    pub detail: Option<String>,
    pub status: StatusView,
    pub row: ManageRow,
}

/// `POST /api/entities`: which group or step each `datalib:node/…` name
/// is now, by name, and each group and step asked for by its id, by id
/// (docs/dev/chips.md § Resolving). A name or an id the config has no
/// group or step for is absent from the answer.
pub async fn post_entities(
    State(s): State<AppState>,
    Json(body): Json<EntitiesBody>,
) -> Result<Json<serde_json::Value>, crate::Refusal> {
    let rows = manage_rows(&s).await?.0.rows;
    let answers: serde_json::Map<String, serde_json::Value> = body
        .entities
        .iter()
        .filter_map(|uri| {
            let wanted @ datalib_uri::Name::Node { .. } = datalib_uri::Name::parse(uri)? else {
                return None;
            };
            let row = rows.iter().find(|r| {
                r.node
                    .as_deref()
                    .and_then(datalib_uri::Name::parse)
                    .as_ref()
                    == Some(&wanted)
            })?;
            Some((
                uri.clone(),
                serde_json::to_value(entity_view(&rows, row)).ok()?,
            ))
        })
        .collect();
    let by_id = |kind: RowKind, ids: &[String]| -> serde_json::Map<String, serde_json::Value> {
        ids.iter()
            .filter_map(|id| {
                let row = rows.iter().find(|r| r.kind == kind && &r.id == id)?;
                Some((
                    id.clone(),
                    serde_json::to_value(entity_view(&rows, row)).ok()?,
                ))
            })
            .collect()
    };
    Ok(Json(serde_json::json!({
        "entities": answers,
        "groups": by_id(RowKind::Group, &body.groups),
        "steps": by_id(RowKind::Step, &body.steps),
    })))
}

/// A step is named under its group ("Slack · Download"), since a chip
/// shows it away from the table that nests it.
fn entity_view(rows: &[ManageRow], row: &ManageRow) -> EntityView {
    let group_label = |id: &str| {
        rows.iter()
            .find(|r| r.kind == RowKind::Group && r.id == id)
            .map(|r| r.name.label.clone())
    };
    let label = match row.group.as_deref().and_then(group_label) {
        Some(group) if row.kind == RowKind::Step => format!("{group} · {}", row.name.label),
        _ => row.name.label.clone(),
    };
    EntityView {
        label,
        icon: row.name.icon.clone(),
        detail: row.name.detail.clone(),
        status: row.status.clone(),
        row: row.clone(),
    }
}

fn raw_stores(outputs: &[OutputStorage]) -> HashMap<String, String> {
    outputs
        .iter()
        .filter(|o| o.present)
        .filter_map(|o| {
            let store = Path::new(&o.abs).join(datalib_core::layout::ENTITIES_DB);
            store
                .is_file()
                .then(|| (o.path.clone(), store.to_string_lossy().into_owned()))
        })
        .collect()
}

/// The requests `record`'s steps are being run for, by id.
async fn requests_named(s: &AppState, record: &DagSnapshot) -> HashMap<String, RequestRow> {
    let Ok(store) = s.sync.supervisor_store().await else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    for id in record.steps.values().flat_map(|st| &st.requests) {
        if out.contains_key(id) {
            continue;
        }
        if let Ok(Some(row)) = store.request(id).await {
            out.insert(id.to_string(), row);
        }
    }
    out
}

/// Everything one answer is assembled from, read once.
struct Snapshot<'a> {
    written: &'a WrittenEntries,
    diagnostics: &'a [Diagnostic],
    record: &'a DagSnapshot,
    requests: &'a HashMap<String, RequestRow>,
    outputs: &'a [OutputStorage],
    /// Each tree holding a raw store, by step id, to the store's path.
    raw_stores: &'a HashMap<String, String>,
    applet_errors: &'a std::collections::BTreeMap<String, String>,
    /// Why every Sync is disabled, over whatever each row would offer.
    sync_paused: Option<&'a str>,
}

/// A step or applet as written, in the one shape the group rules read.
#[derive(Clone)]
enum Entry<'a> {
    Step(&'a WrittenStep),
    Applet(&'a WrittenApplet),
}

impl Entry<'_> {
    fn group(&self) -> Option<&str> {
        match self {
            Entry::Step(s) => s.group.as_deref(),
            Entry::Applet(a) => a.group.as_deref(),
        }
    }
    fn entry_kind(&self) -> EntryKind {
        match self {
            Entry::Step(_) => EntryKind::Step,
            Entry::Applet(_) => EntryKind::Applet,
        }
    }
}

impl Child for Entry<'_> {
    fn id(&self) -> &str {
        match self {
            Entry::Step(s) => &s.id,
            Entry::Applet(a) => &a.id,
        }
    }
    fn kind(&self) -> ChildKind {
        match self {
            Entry::Step(_) => ChildKind::Step,
            Entry::Applet(_) => ChildKind::Applet,
        }
    }
    fn inputs(&self) -> &[String] {
        match self {
            Entry::Step(s) => &s.inputs,
            Entry::Applet(_) => &[],
        }
    }
}

/// What to call the shared entries when nobody has named them. A
/// `name =` someone did set still wins, and the id stays visible beside
/// the name in the grid.
fn default_name(id: &str) -> String {
    match id {
        "unified_grid_and_search_index/unified_grid_and_search_index" => {
            "Grid and Search Index (table)"
        }
        "unified_grid_and_search_index/embedding_map" => "Grid and Search Index (map)",
        "unified_grid_and_search_index" => "Grid and Search Index (Applet)",
        "unified_time_series_index/time_series_index" => "Time Series Index",
        "unified_time_series_index" => "Time Series Index (Applet)",
        other => other,
    }
    .to_string()
}

/// A group's Name cell leads with its source's mark, the type's label
/// on hover. A group that mirrors nothing — the unified grid and search index — is the
/// search over every source, and is marked as that.
fn group_name(g: &WrittenGroup, r#type: Option<&Identity>) -> Identity {
    let (icon, detail) = match r#type {
        Some(t) => (t.icon.clone(), t.label.clone()),
        None => (Some("search".to_string()), "Search index".to_string()),
    };
    Identity {
        id: g.id.clone(),
        label: g.name.clone().unwrap_or_else(|| g.id.clone()),
        icon,
        detail: Some(detail),
        entity: None,
        group: None,
        step: None,
    }
}

/// What a step under a group is called in the Name column. Derived
/// from the function, never written: the group owns the name, and a
/// step's label says what it does with that group's data.
fn child_label(step: &WrittenStep, group_type: Option<&str>) -> String {
    match step.function.as_deref() {
        Some("ingest") => ingest_word::ingest_word(group_type, &step.params),
        Some("render_markdown") => "Render markdown",
        Some("render_time_series") => "Render time series",
        Some("render_occurrences") => "Render occurrences",
        Some("time_series_index") => "Time series index",
        Some("unified_grid_and_search_index") => "Grid and search index",
        Some("embed") => "Semantic indexing",
        Some("embed_images") => "Semantic indexing of pictures",
        Some("embedding_map") => "Embedding map",
        Some(other) => other,
        None => "Step",
    }
    .to_string()
}

fn stop_button(label: String, stopping: bool) -> Action {
    Action {
        id: "stop".into(),
        enabled: !stopping,
        hint: None,
        disabled_reason: stopping
            .then(|| format!("{label} \u{2014} its steps are checkpointing and exiting.")),
        label,
        danger: true,
        on: None,
    }
}

fn browse_action(label: &str, hint: &str, blocked: Option<String>) -> Action {
    Action {
        id: "browse".into(),
        label: label.into(),
        enabled: blocked.is_none(),
        hint: Some(hint.into()),
        disabled_reason: blocked,
        danger: false,
        on: None,
    }
}

/// The button that opens a group's sync dashboard: the group laid out
/// step by step, with charts over the run. A step opens its group's.
fn dashboard_action() -> Action {
    Action {
        id: "dashboard".into(),
        label: "Show sync dashboard".into(),
        enabled: true,
        hint: Some(
            "Open this source\u{2019}s sync laid out step by step: what each step has queued \
             and done, charted over the run, with its log and the same actions."
                .into(),
        ),
        disabled_reason: None,
        danger: false,
        on: None,
    }
}

/// A step's rows are its source's rows, so its Browse is its group's:
/// the same button, opening the same view, enabled or not for the same
/// reason.
fn inherit_browse(step: &mut ManageRow, group: &ManageRow) {
    let Some(from) = group.actions.iter().find(|a| a.id == "browse") else {
        return;
    };
    if let Some(to) = step.actions.iter_mut().find(|a| a.id == "browse") {
        *to = from.clone();
    }
}

/// The sentence the Status cell carries for an entry the loader dropped.
fn not_in_pipeline(d: &Diagnostic) -> String {
    format!("Not in the pipeline: {}", dropped_detail(d))
}

impl Snapshot<'_> {
    fn rows(&self) -> Vec<ManageRow> {
        let edges: Vec<StepEdges> = self
            .written
            .steps
            .iter()
            .map(|s| StepEdges {
                id: s.id.clone(),
                inputs: s.inputs.clone(),
            })
            .collect();
        let ctx = RowCtx {
            snap: self,
            edges: &edges,
        };

        let entries: Vec<Entry<'_>> = self
            .written
            .steps
            .iter()
            .map(Entry::Step)
            .chain(self.written.applets.iter().map(Entry::Applet))
            .collect();
        let mut entry_rows: Vec<(Entry<'_>, ManageRow)> = entries
            .iter()
            .map(|e| (e.clone(), ctx.entry_row(e)))
            .collect();

        let groups: Vec<ManageRow> = self
            .written
            .groups
            .iter()
            .map(|g| {
                let children: Vec<&(Entry<'_>, ManageRow)> = entry_rows
                    .iter()
                    .filter(|(_, r)| r.group.as_deref() == Some(g.id.as_str()))
                    .collect();
                ctx.group_row(g, &children)
            })
            .collect();
        for (g, group) in self.written.groups.iter().zip(&groups) {
            for (e, r) in entry_rows.iter_mut() {
                if matches!(e, Entry::Step(_)) && r.group.as_deref() == Some(g.id.as_str()) {
                    inherit_browse(r, group);
                }
            }
        }
        let (mut applets, rest): (Vec<ManageRow>, Vec<ManageRow>) = entry_rows
            .drain(..)
            .map(|(_, r)| r)
            .partition(|r| r.kind == RowKind::Applet && r.written_group.is_none());
        let mut rows = groups;
        rows.extend(rest);
        if !applets.is_empty() {
            for applet in &mut applets {
                applet.path.insert(0, APPLETS_SECTION_KEY.to_string());
            }
            rows.push(applets_section_row());
            rows.extend(applets);
        }
        rows.extend(self.system_rows());
        rows
    }

    /// The System group and its Logs child, after everything the
    /// config declares: `system/` as a whole, and the run store's
    /// directory inside it.
    fn system_rows(&self) -> [ManageRow; 2] {
        let dir = datalib_core::layout::SYSTEM_DIR;
        let log = datalib_core::layout::RUNS_DIR_REL;
        let dir_tree = self.outputs.iter().find(|o| o.path == dir);
        let log_tree = self.outputs.iter().find(|o| o.path == log);
        let dir_disk = dir_tree.filter(|t| t.present);
        let log_disk = log_tree.filter(|t| t.present);
        let sync = || Action {
            id: "sync".into(),
            label: "Sync now".into(),
            enabled: false,
            hint: None,
            disabled_reason: Some(
                "Nothing here runs on its own \u{2014} every run writes to it.".to_string(),
            ),
            danger: false,
            on: None,
        };
        let row = |id: &str,
                   path: Vec<String>,
                   name: Identity,
                   disk: Timeseries,
                   browse: Action,
                   on_disk: Option<&OutputStorage>| ManageRow {
            id: id.to_string(),
            key: id.to_string(),
            path,
            kind: RowKind::System,
            node: None,
            group: None,
            written_group: None,
            inputs: vec![],
            phase: Phase::Other,
            function: None,
            params: serde_json::Value::Object(Default::default()),
            name,
            r#type: None,
            dropped: None,
            status: StatusView::default(),
            status_from: None,
            queue: Quantity::default(),
            eta: Quantity::default(),
            owed: Quantity::default(),
            problems: vec![],
            problems_query: None,
            items: Timeseries::default(),
            spend: Timeseries::default(),
            last_synced: None,
            last_success: None,
            disk,
            actions: vec![browse, sync()],
            seeds: vec![],
            reveal_blocked: on_disk
                .is_none()
                .then(|| "Nothing on disk yet.".to_string()),
            stop_request_ids: Vec::new(),
            turned_off_by: None,
            last_run_id: String::new(),
            live_run_id: None,
            reveal_path: on_disk.map(|t| t.abs.clone()),
            raw_store_path: None,
        };
        let mut group = row(
            dir,
            vec![dir.to_string()],
            Identity {
                id: dir.to_string(),
                label: "System".into(),
                icon: Some("system".into()),
                detail: Some("System".into()),
                entity: None,
                group: None,
                step: None,
            },
            bytes_series(
                dir_disk,
                dir_tree,
                match dir_disk {
                    None => "Nothing on disk yet.".to_string(),
                    Some(t) => format!(
                        "{} in {dir}/ \u{2014} the run log {}, and the loop's record and the usage \
                         samples here.",
                        human_bytes(t.bytes),
                        human_bytes(log_disk.map_or(0, |l| l.bytes)),
                    ),
                },
            ),
            browse_action(
                "Browse the log",
                "Open every run\u{2019}s step states and log lines.",
                Some("The log under this group is what to browse.".to_string()),
            ),
            dir_disk,
        );
        let logs = row(
            log,
            vec![dir.to_string(), log.to_string()],
            Identity {
                id: log.to_string(),
                label: "Logs".into(),
                icon: None,
                detail: Some("Every run's step states and log lines".into()),
                entity: None,
                group: None,
                step: None,
            },
            bytes_series(
                log_disk,
                log_tree,
                match log_disk {
                    None => "Nothing on disk yet \u{2014} no run has been recorded.".to_string(),
                    Some(t) => format!(
                        "{} in {log}/ \u{2014} the store and the journal beside it.",
                        human_bytes(t.bytes)
                    ),
                },
            ),
            browse_action(
                "Browse the log",
                "Open every run\u{2019}s step states and log lines.",
                None,
            ),
            log_disk,
        );
        group.problems = problems::config_warning_chips(self.diagnostics);
        [group, logs]
    }
}

/// The Applets heading: after every group, so an applet filed under none
/// is not drawn as if it trailed the last one.
fn applets_section_row() -> ManageRow {
    let key = APPLETS_SECTION_KEY.to_string();
    ManageRow {
        id: key.clone(),
        key: key.clone(),
        path: vec![key],
        kind: RowKind::Section,
        node: None,
        group: None,
        written_group: None,
        inputs: vec![],
        phase: Phase::Other,
        function: None,
        params: serde_json::Value::Object(Default::default()),
        name: Identity {
            id: APPLETS_SECTION_KEY.to_string(),
            label: "Applets".into(),
            icon: Some("applet".into()),
            detail: Some("The applets the config files under no group".into()),
            entity: None,
            group: None,
            step: None,
        },
        r#type: None,
        dropped: None,
        status: StatusView::default(),
        status_from: None,
        queue: Quantity::default(),
        eta: Quantity::default(),
        owed: Quantity::default(),
        problems: vec![],
        problems_query: None,
        items: Timeseries::default(),
        spend: Timeseries::default(),
        last_synced: None,
        last_success: None,
        disk: Timeseries::default(),
        actions: vec![],
        seeds: vec![],
        reveal_blocked: Some("A heading, not a folder.".to_string()),
        stop_request_ids: Vec::new(),
        turned_off_by: None,
        last_run_id: String::new(),
        live_run_id: None,
        reveal_path: None,
        raw_store_path: None,
    }
}

struct RowCtx<'a> {
    snap: &'a Snapshot<'a>,
    edges: &'a [StepEdges],
}

/// Base-10 units, matching what a file manager shows — the question
/// behind the column is "how much of my disk is this".
fn human_bytes(n: u64) -> String {
    if n < 1000 {
        return format!("{n} B");
    }
    let units = ["kB", "MB", "GB", "TB"];
    let mut v = n as f64 / 1000.0;
    let mut i = 0;
    while v >= 1000.0 && i < units.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if v < 10.0 {
        format!("{v:.1} {}", units[i])
    } else {
        format!("{} {}", v.round() as u64, units[i])
    }
}

/// A Size cell: bytes on disk, with the sampler's recent walks behind
/// the number. `present` is what exists now; `tree` is the series, which
/// outlives a tree that has just been removed.
fn bytes_series(
    present: Option<&OutputStorage>,
    tree: Option<&OutputStorage>,
    detail: String,
) -> Timeseries {
    let samples = tree
        .map(|o| {
            o.history
                .iter()
                .map(|s| Sample {
                    at: s.at.clone(),
                    value: s.bytes as i64,
                })
                .collect()
        })
        .unwrap_or_default();
    Timeseries {
        value: present.map(|t| t.bytes as i64),
        unit: "bytes".into(),
        samples,
        detail: Some(detail),
        window_secs: usage::HISTORY_WINDOW.as_secs(),
    }
}

/// The breakdown behind a size: per output, split into parts where the
/// backend found a split — entities vs attachments — which answers "why
/// is this so big" far more often than the total does.
fn breakdown(present: &[&OutputStorage]) -> String {
    present
        .iter()
        .map(|o| {
            if o.parts.is_empty() {
                format!("{}: {}", o.path, human_bytes(o.bytes))
            } else {
                let parts = o
                    .parts
                    .iter()
                    .map(|x| format!("{} {}", x.label, human_bytes(x.bytes)))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("{}: {parts}", o.path)
            }
        })
        .collect::<Vec<_>>()
        .join(" \u{b7} ")
}

impl RowCtx<'_> {
    /// The reason this entry is not in the pipeline, or None if it is.
    /// Keyed on the kind as well as the id: a group and an applet may
    /// share an id, and a problem with one is not a problem with the
    /// other.
    fn dropped(&self, id: &str, kind: EntryKind) -> Option<&Diagnostic> {
        self.snap.diagnostics.iter().find(|d| {
            d.severity != Severity::Warning
                && d.entry
                    .as_ref()
                    .is_some_and(|e| e.kind == kind && e.id.as_deref() == Some(id))
        })
    }

    fn declared_group(&self, written: Option<&str>) -> Option<String> {
        let g = written?;
        self.snap
            .written
            .groups
            .iter()
            .any(|x| x.id == g)
            .then(|| g.to_string())
    }

    fn step(&self, id: &str) -> Option<&StepRow> {
        self.snap.record.steps.get(id)
    }

    fn step_problems(&self, id: &str) -> problems::StepProblems {
        problems::StepProblems::of(
            id,
            self.snap.record.problems.get(id),
            &self.snap.record.problem_rows,
        )
    }

    fn step_status(&self, id: &str, dropped: Option<&Diagnostic>) -> StatusView {
        let mut view = status::step_status(self.step(id), &self.snap.record.open_requests, dropped);
        // The step's own words, while it runs.
        if let Some(msg) = self
            .snap
            .record
            .progress
            .get(id)
            .and_then(|p| p.msg.as_ref())
        {
            view.detail = Some(msg.clone());
        }
        view
    }

    /// Sync, or Stop while the row has work left in an open request: the
    /// one button beside Browse. With it, the requests Stop stops.
    fn sync_action(&self, id: &str, offer: SyncOffer) -> (Action, Vec<String>) {
        let step = self.step(id);
        let requests: Vec<&RequestRow> = step
            .map(|s| s.requests.as_slice())
            .unwrap_or_default()
            .iter()
            .filter_map(|r| self.snap.requests.get(r))
            .collect();
        if !requests.is_empty() {
            return self.stop_action(&requests);
        }
        // Running for no open request: its request was stopped, or it was
        // turned off, and it is checkpointing on its way out.
        if step.is_some_and(|s| s.state == Some(StateKind::Running)) {
            return (stop_button("Stopping the sync".into(), true), Vec::new());
        }
        let offer = match self.snap.sync_paused {
            Some(why) => Err(why.to_string()),
            None => offer,
        };
        let (hint, blocked) = match offer {
            Ok(hint) => (Some(hint), None),
            Err(why) => (None, Some(why)),
        };
        let sync = Action {
            id: "sync".into(),
            label: "Sync now".into(),
            enabled: blocked.is_none(),
            hint,
            disabled_reason: blocked,
            danger: false,
            on: None,
        };
        (sync, Vec::new())
    }

    /// Stop for the requests a row serves. A step several sources feed —
    /// the index — serves each of their syncs, and its Stop stops them all.
    fn stop_action(&self, requests: &[&RequestRow]) -> (Action, Vec<String>) {
        let mut roots: Vec<String> = Vec::new();
        let mut openers: Vec<&str> = Vec::new();
        for r in requests {
            for root in &r.roots {
                if !roots.contains(root) {
                    roots.push(root.clone());
                }
            }
            if r.opened_by != "ui" && !openers.contains(&r.opened_by.as_str()) {
                openers.push(&r.opened_by);
            }
        }
        let of = self.sources_named(&roots);
        let whose = match openers.as_slice() {
            [] => String::new(),
            by => format!(", started by {}", by.join(" and ")),
        };
        // Once asked to stop there is nothing more to ask.
        let stopping = requests.iter().all(|r| r.stop_requested_by.is_some());
        let verb = if stopping { "Stopping" } else { "Stop" };
        (
            stop_button(format!("{verb} the sync of {of}{whose}"), stopping),
            requests.iter().map(|r| r.id.clone()).collect(),
        )
    }

    /// The sources a request's roots belong to, by the names the config
    /// gives their groups: "Work Gmail", "Work Gmail and Notes", "5 sources".
    fn sources_named(&self, roots: &[String]) -> String {
        let written = self.snap.written;
        let mut names: Vec<String> = Vec::new();
        for root in roots {
            let group = written
                .steps
                .iter()
                .find(|s| &s.id == root)
                .and_then(|s| s.group.as_deref());
            let name = group
                .and_then(|g| written.groups.iter().find(|x| x.id == g))
                .map(|g| g.name.clone().unwrap_or_else(|| g.id.clone()))
                .unwrap_or_else(|| root.clone());
            if !names.contains(&name) {
                names.push(name);
            }
        }
        match names.as_slice() {
            [one] => one.clone(),
            [a, b] => format!("{a} and {b}"),
            _ => format!("{} sources", names.len()),
        }
    }

    fn entry_row(&self, e: &Entry<'_>) -> ManageRow {
        let id = e.id().to_string();
        let dropped = self.dropped(&id, e.entry_kind());
        let dropped_why = dropped.map(not_in_pipeline);
        let group = self.declared_group(e.group());
        // A step writes exactly one tree, and it is the step's id.
        let tree = match e {
            Entry::Step(_) => self.snap.outputs.iter().find(|o| o.path == id),
            Entry::Applet(_) => None,
        };
        let on_disk = tree.filter(|o| o.present);

        let (status, sync_offer, seeds, last_run_id, live_run_id) = match e {
            Entry::Step(s) => {
                let status = self.step_status(&id, dropped);
                let fed_by = status::sources_feeding(self.edges, &id);
                let sync_offer = match &dropped_why {
                    Some(why) => Err(why.clone()),
                    None => buttons::step_sync(
                        s.inputs.is_empty(),
                        self.step(&id).and_then(|st| st.state),
                        &fed_by,
                    ),
                };
                let seeds = vec![id.clone()];
                let last_run_id = self
                    .step(&id)
                    .and_then(|st| st.last_invocation.as_ref())
                    .and_then(|r| r.requests.first().cloned())
                    .unwrap_or_default();
                let live_run_id = self.step(&id).and_then(|st| st.requests.first().cloned());
                (status, sync_offer, seeds, last_run_id, live_run_id)
            }
            Entry::Applet(_) => {
                // An applet's health is its own thing: it isn't
                // scheduled, so the loop's store says nothing about
                // it. The supervisor does. There is no history to show,
                // which is why the timestamp stays null.
                let status = if let Some(d) = dropped {
                    status::view("config_rejected", None, Some(not_in_pipeline(d)))
                } else if let Some(err) = self.snap.applet_errors.get(&id) {
                    StatusView {
                        key: "failed".into(),
                        label: "Failed to start".into(),
                        detail: Some(err.clone()),
                        ..Default::default()
                    }
                } else {
                    StatusView {
                        key: "succeeded".into(),
                        label: "Up".into(),
                        detail: Some("The gateway has this applet up.".into()),
                        ..Default::default()
                    }
                };
                (
                    status,
                    Err(
                        "Applets aren't scheduled \u{2014} the server starts one when something asks for it."
                            .to_string(),
                    ),
                    vec![],
                    String::new(),
                    None,
                )
            }
        };

        let reveal_blocked = match e {
            Entry::Applet(_) => {
                Some("An applet owns no files \u{2014} it serves endpoints.".to_string())
            }
            Entry::Step(_) if on_disk.is_none() => {
                Some("Nothing on disk yet \u{2014} this hasn't produced anything.".to_string())
            }
            Entry::Step(_) => None,
        };

        let (name, params, function, phase, r#type) = match e {
            Entry::Step(s) => {
                let phase = Phase::of_function(s.function.as_deref());
                // Under a group the name is the group's; the step's
                // label says what it does there. At the top level the
                // step is its own thing and keeps the name the config
                // gave it.
                let group_type = s
                    .group
                    .as_deref()
                    .and_then(|g| self.snap.written.groups.iter().find(|x| x.id == g))
                    .and_then(|g| g.r#type.as_deref());
                let label = if group.is_some() {
                    child_label(s, group_type)
                } else {
                    s.name.clone().unwrap_or_else(|| default_name(&id))
                };
                let r#type = group_type.map(|t| source_catalog::source_type(t, &s.params));
                let name = Identity {
                    id: id.clone(),
                    label,
                    icon: Some(phase.icon().into()),
                    detail: Some(phase.label().into()),
                    entity: None,
                    group: None,
                    step: None,
                };
                (name, s.params.clone(), s.function.clone(), phase, r#type)
            }
            Entry::Applet(a) => (
                Identity {
                    id: id.clone(),
                    label: default_name(&id),
                    icon: Some("applet".into()),
                    detail: Some("Applet".into()),
                    entity: None,
                    group: None,
                    step: None,
                },
                serde_json::Value::Object(Default::default()),
                None,
                Phase::Other,
                a.r#type
                    .as_deref()
                    .map(|t| source_catalog::source_type(t, &serde_json::Value::Null)),
            ),
        };

        let disk = match e {
            Entry::Applet(_) => bytes_series(None, None, "An applet owns no artifacts.".into()),
            Entry::Step(_) => bytes_series(
                on_disk,
                tree,
                match on_disk {
                    None => {
                        "Nothing on disk yet \u{2014} this hasn't produced anything.".to_string()
                    }
                    Some(o) if o.parts.is_empty() => human_bytes(o.bytes),
                    Some(o) => format!("{} \u{2014} {}", human_bytes(o.bytes), breakdown(&[o])),
                },
            ),
        };

        let activity = match status.key.as_str() {
            "running" => queue::Activity::Running,
            "waiting" => queue::Activity::CaughtUp,
            _ => queue::Activity::Idle,
        };
        let cells = match e {
            Entry::Step(_) => queue::step_cells(self.snap.record.progress.get(&id), activity),
            Entry::Applet(_) => queue::step_cells(None, queue::Activity::Idle),
        };
        if activity == queue::Activity::Running {
            queue::log_shown(&id, &cells);
        }
        let owed = match e {
            Entry::Step(_) => queue::owed_cell(self.snap.record.owed.get(&id), activity),
            Entry::Applet(_) => queue::owed_cell(None, activity),
        };
        let (problems, problems_query) = match e {
            Entry::Step(_) => {
                let p = self.step_problems(&id);
                (problems::chips(&p), problems::query(&p))
            }
            Entry::Applet(_) => (vec![], None),
        };
        let items = match e {
            Entry::Step(_) => self.snap.record.items.get(&id).cloned(),
            Entry::Applet(_) => None,
        }
        .unwrap_or_default();
        let spend = match e {
            Entry::Step(_) => self.snap.record.spend.get(&id).cloned(),
            Entry::Applet(_) => None,
        }
        .unwrap_or_default();
        // A step under a group takes its group's Browse once the group
        // row is built (`inherit_browse`); this is the answer for one
        // outside any group.
        let browse = match e {
            // The contacts app's rows are its own: Browse opens its table,
            // read live from the app (`contactsView()` in the UI).
            Entry::Applet(a) if a.id == crate::CONTACTS_APPLET => browse_action(
                "Browse your contacts",
                "Open every contact in the contacts app.",
                None,
            ),
            // So are the Annotations app's: Browse opens its card
            // (`annotationsView()`).
            Entry::Applet(a) if a.id == crate::ANNOTATIONS_APPLET => browse_action(
                "Browse your annotations",
                "Open your labels, what agents suggested, and the newest annotations.",
                None,
            ),
            // So are the time-series index's: Browse opens the Time series
            // card (`timeSeriesView()`).
            Entry::Applet(a) if a.id == crate::step_program::TIME_SERIES_INDEX_GROUP => {
                browse_action(
                    "Browse time series",
                    "Open every time series your sources keep, on one chart.",
                    None,
                )
            }
            _ => browse_action(
                "Browse this data",
                "Open this source\u{2019}s rows in the grid.",
                Some(match e {
                    Entry::Step(_) => {
                        "A step outside any group has no source to browse.".to_string()
                    }
                    Entry::Applet(_) => {
                        "An applet serves endpoints; it has no rows of its own.".to_string()
                    }
                }),
            ),
        };
        let (sync, stop_request_ids) = self.sync_action(&id, sync_offer);
        let dashboard = (matches!(e, Entry::Step(_)) && group.is_some()).then(dashboard_action);
        let choose_again = buttons::choose_again(
            &status.key,
            self.step(&id).and_then(|st| st.last_invocation.as_ref()),
        );
        let turned_off_by = self.step(&id).and_then(|st| st.turned_off_by.clone());
        let switch = match e {
            Entry::Step(_) => Some(buttons::switch(
                false,
                usize::from(turned_off_by.is_some()),
                1,
                turned_off_by.as_deref(),
                dropped_why.clone(),
            )),
            Entry::Applet(_) => None,
        };
        ManageRow {
            key: id.clone(),
            path: match &group {
                Some(g) => vec![group::group_row_key(g), id.clone()],
                None => vec![id.clone()],
            },
            kind: match e {
                Entry::Step(_) => RowKind::Step,
                Entry::Applet(_) => RowKind::Applet,
            },
            node: match e {
                Entry::Step(_) => Some(datalib_uri::library::step_name(&id)),
                Entry::Applet(_) => None,
            },
            written_group: e.group().map(str::to_string),
            group,
            inputs: e.inputs().to_vec(),
            phase,
            function,
            params,
            name,
            r#type,
            dropped: dropped.cloned(),
            last_synced: status.at.clone(),
            last_success: status.last_success_at.clone(),
            status,
            status_from: None,
            queue: cells.queue,
            eta: cells.eta,
            owed,
            problems,
            problems_query,
            items,
            spend,
            disk,
            actions: [browse, sync]
                .into_iter()
                .chain(choose_again)
                .chain(dashboard)
                .chain(switch)
                .collect(),
            seeds,
            reveal_blocked,
            stop_request_ids,
            turned_off_by,
            last_run_id,
            live_run_id,
            reveal_path: on_disk.map(|o| o.abs.clone()),
            raw_store_path: self.snap.raw_stores.get(&id).cloned(),
            id,
        }
    }

    /// The row for one `[[groups]]` entry, read off its children's rows.
    fn group_row(&self, g: &WrittenGroup, children: &[&(Entry<'_>, ManageRow)]) -> ManageRow {
        let r#type = g.r#type.as_deref().map(|t| {
            let ingest = children
                .iter()
                .find_map(|(e, r)| match e {
                    Entry::Step(s) if r.phase == Phase::Ingest => Some(&s.params),
                    _ => None,
                })
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            source_catalog::source_type(t, &ingest)
        });
        let entries: Vec<Entry<'_>> = children.iter().map(|(e, _)| e.clone()).collect();
        let ordered = group::pipeline_order(&entries);
        let row_of = |id: &str| -> &ManageRow {
            &children
                .iter()
                .find(|(e, _)| e.id() == id)
                .expect("ordered children come from this group's rows")
                .1
        };
        let steps: Vec<&Entry<'_>> = ordered
            .iter()
            .filter(|c| c.kind() == ChildKind::Step)
            .collect();
        let dropped = self.dropped(&g.id, EntryKind::Group);
        let dropped_why = dropped.map(not_in_pipeline);

        let agg = group::group_status(
            &ordered
                .iter()
                .map(|c| ChildStatus {
                    id: c.id().to_string(),
                    kind: c.kind(),
                    status: row_of(c.id()).status.clone(),
                })
                .collect::<Vec<_>>(),
        );
        let (mut status, status_from) = if let Some(d) = dropped {
            (status::step_status(None, &BTreeSet::new(), Some(d)), None)
        } else if let Some((status, from)) = agg {
            (status, Some(from))
        } else {
            (
                status::view(
                    "never_run",
                    None,
                    Some("Nothing is filed under this group yet.".into()),
                ),
                None,
            )
        };
        let record = self.snap.record;
        let run_under_way = record.run.as_ref().is_some_and(|r| r.finished_at.is_none());
        let progress = group::sync_progress(
            &steps
                .iter()
                .map(|c| {
                    let id = c.id();
                    group::InSync::of(
                        row_of(id).status.key != "off",
                        record.steps.get(id).is_some_and(|r| !r.requests.is_empty()),
                        record
                            .states
                            .get(id)
                            .filter(|_| run_under_way)
                            .and_then(|s| datalib_supervisor_store::run_state::RunState::parse(s)),
                    )
                })
                .collect::<Vec<_>>(),
        );
        if let Some(label) = status_from
            .as_deref()
            .and_then(|from| group::busy_label(&status, &row_of(from).name.label, progress))
        {
            status.label = label;
        }

        // The folder the group's steps write into, measured as a tree
        // of its own by the usage walker — not the sum of two series
        // sampled at different instants. It also counts anything else
        // in the folder, which is the right answer for "what does this
        // source weigh".
        let tree = self.snap.outputs.iter().find(|o| o.path == g.id);
        let on_disk = tree.filter(|t| t.present);
        let child_trees: Vec<&OutputStorage> = children
            .iter()
            .filter_map(|(e, _)| {
                self.snap
                    .outputs
                    .iter()
                    .find(|o| o.path == e.id() && o.present)
            })
            .collect();
        let disk = bytes_series(
            on_disk,
            tree,
            match on_disk {
                None => {
                    "Nothing on disk yet \u{2014} this group hasn't produced anything.".to_string()
                }
                Some(t) => format!(
                    "{} in {}/ \u{2014} {}",
                    human_bytes(t.bytes),
                    g.id,
                    breakdown(&child_trees)
                ),
            },
        );

        let is_dropped = |c: &Entry<'_>| row_of(c.id()).dropped.is_some();
        // A diff group has no source step of its own: a sync of it is a
        // sync of what its step reads, which is its source's ingest.
        let source_seeds = if g.r#type.as_deref() == Some(crate::step_program::DIFF_GROUP_TYPE) {
            group::diff_group_seeds(&ordered, is_dropped)
        } else {
            group::group_seeds(&ordered, is_dropped)
        };
        let has_source = !source_seeds.is_empty();
        // With no source step to start from, a sync of the group is a
        // sync of its own steps: those out of date rerun.
        let seeds = if has_source {
            source_seeds
        } else {
            steps
                .iter()
                .filter(|c| !is_dropped(c))
                .map(|c| c.id().to_string())
                .collect()
        };
        let sync_offer = match &dropped_why {
            Some(why) => Err(why.clone()),
            None => {
                let states: Vec<Option<StateKind>> = seeds
                    .iter()
                    .map(|id| self.step(id).and_then(|st| st.state))
                    .collect();
                buttons::group_sync(has_source, &states)
            }
        };
        // A group's rows reach the index through its `render_markdown`
        // step, so having one is exactly the condition for having
        // anything to browse. The index group has no type and no render
        // step: browsing it is the projection across every source.
        let browse = if g.r#type.is_none() {
            browse_action(
                "Browse every source",
                "Open every source\u{2019}s rows in one grid.",
                dropped_why.clone(),
            )
        } else {
            let has_render = ordered
                .iter()
                .any(|c| c.kind() == ChildKind::Step && row_of(c.id()).phase == Phase::Render);
            browse_action(
                "Browse this data",
                "Open this source\u{2019}s rows in the grid.",
                dropped_why.clone().or_else(|| {
                    (!has_render).then(|| {
                        "This source has no render step, so none of what it downloads reaches \
                         the grid. Its files are on disk \u{2014} open the folder instead."
                            .to_string()
                    })
                }),
            )
        };
        // While a child reads Stop, the group's Stop stops every sync any
        // child still has work in.
        let child_rows: Vec<&ManageRow> = ordered.iter().map(|c| row_of(c.id())).collect();
        let mut served: Vec<&RequestRow> = Vec::new();
        for id in child_rows
            .iter()
            .flat_map(|r| self.step(&r.id))
            .flat_map(|st| &st.requests)
        {
            if let Some(r) = self.snap.requests.get(id) {
                if !served.iter().any(|x| x.id == r.id) {
                    served.push(r);
                }
            }
        }
        let (sync, stop_request_ids) = if !served.is_empty() {
            self.stop_action(&served)
        } else if let Some(stop) = child_rows
            .iter()
            .find_map(|r| r.actions.iter().find(|a| a.id == "stop"))
        {
            (stop.clone(), Vec::new())
        } else {
            self.sync_action(&g.id, sync_offer)
        };
        // A step the OS refused offers its picker on the group's row too,
        // where a source is usually looked at.
        let choose_again = child_rows.iter().find_map(|r| {
            r.actions
                .iter()
                .find(|a| a.id == buttons::CHOOSE_AGAIN)
                .cloned()
        });
        // A group is off when every step under it is.
        let turned_off: Vec<Option<String>> = steps
            .iter()
            .map(|c| row_of(c.id()).turned_off_by.clone())
            .collect();
        let turned_off_by = match turned_off.first() {
            Some(first) if turned_off.iter().all(Option::is_some) => first.clone(),
            _ => None,
        };
        let switch = buttons::switch(
            true,
            turned_off.iter().filter(|p| p.is_some()).count(),
            turned_off.len(),
            turned_off_by.as_deref(),
            dropped_why.clone().or_else(|| {
                steps
                    .is_empty()
                    .then(|| "Nothing under this group runs.".into())
            }),
        );
        let child_cells: Vec<(&str, queue::Cells)> = ordered
            .iter()
            .map(|c| row_of(c.id()))
            .map(|r| {
                (
                    r.name.label.as_str(),
                    queue::Cells {
                        queue: r.queue.clone(),
                        eta: r.eta.clone(),
                    },
                )
            })
            .collect();
        let cells =
            queue::group_cells(&child_cells.iter().map(|(l, c)| (*l, c)).collect::<Vec<_>>());
        let owed = queue::group_owed(
            &ordered
                .iter()
                .map(|c| row_of(c.id()))
                .map(|r| (r.name.label.as_str(), &r.owed))
                .collect::<Vec<_>>(),
        );
        let step_problems: Vec<problems::StepProblems> =
            steps.iter().map(|c| self.step_problems(c.id())).collect();
        let problems = problems::group_chips(&step_problems);
        let problems_query = problems::group_query(&step_problems);
        // Only the render step counts items, so the group shows that one
        // child's cell rather than a sum over children that would double
        // it the day a second step reported one.
        let items = ordered
            .iter()
            .map(|c| &row_of(c.id()).items)
            .find(|t| t.value.is_some())
            .cloned()
            .unwrap_or_default();
        // Likewise only the embed step spends.
        let spend = ordered
            .iter()
            .map(|c| &row_of(c.id()).spend)
            .find(|t| t.value.is_some())
            .cloned()
            .unwrap_or_default();
        let stamp_of = |at: fn(&StatusView) -> Option<String>| {
            if dropped.is_some() {
                return None;
            }
            group::group_instant(
                &ordered
                    .iter()
                    .map(|c| ChildStamp {
                        is_ingest: row_of(c.id()).phase == Phase::Ingest
                            && c.kind() == ChildKind::Step,
                        at: at(&row_of(c.id()).status),
                    })
                    .collect::<Vec<_>>(),
            )
        };
        let last_synced = stamp_of(|s| s.at.clone());
        let last_success = stamp_of(|s| s.last_success_at.clone());
        // The status is read off one child, but its last success is the
        // group's: a failed render must not lend the row its own stamp.
        status.last_success_at = last_success.clone();

        ManageRow {
            id: g.id.clone(),
            key: group::group_row_key(&g.id),
            path: vec![group::group_row_key(&g.id)],
            kind: RowKind::Group,
            node: Some(datalib_uri::library::group_name(&g.id)),
            group: None,
            written_group: None,
            inputs: vec![],
            phase: Phase::Other,
            function: None,
            params: serde_json::Value::Object(Default::default()),
            name: group_name(g, r#type.as_ref()),
            r#type,
            dropped: dropped.cloned(),
            status,
            status_from,
            queue: cells.queue,
            eta: cells.eta,
            owed,
            problems,
            problems_query,
            items,
            spend,
            last_synced,
            last_success,
            disk,
            actions: [browse, sync]
                .into_iter()
                .chain(choose_again)
                .chain([dashboard_action(), switch])
                .collect(),
            seeds,
            reveal_blocked: on_disk.is_none().then(|| {
                "Nothing on disk yet \u{2014} this group hasn't produced anything.".to_string()
            }),
            stop_request_ids,
            turned_off_by,
            // A group's log is a child's; `status_from` names which.
            last_run_id: String::new(),
            live_run_id: None,
            reveal_path: on_disk.map(|t| t.abs.clone()),
            raw_store_path: None,
        }
    }
}
