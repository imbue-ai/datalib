//! An `embed` or `embed_images` step that owes at least as many chunks or
//! pictures as its one parameter says sends them to the person's own Modal
//! account, to be embedded on rented GPUs (docs/dev/embed_on_modal.md).
//! The step keeps everything it does locally (what is owed, the prompts,
//! the pictures' bytes, the cache); only the embedding moves. A small
//! driver on the bundled Node (`modal/embed_on_modal.mjs`) runs one Modal
//! Sandbox per slice, each `datalib-step embed-prompts` or
//! `embed-pictures` in this release's `-cuda` image, and hands back each
//! slice's vectors as it returns. `modal_run.rs` runs that driver.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use datalib_etl::progress::Progress;
#[cfg(unix)]
use rustix::process::{Pid, Signal};
use serde::Deserialize;

/// What a step sends: the two differ in their names, in the command that
/// embeds them and in how they are cut into slices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum What {
    /// An `embed` step's chunks of text.
    Chunks,
    /// An `embed_images` step's pictures.
    Pictures,
}

impl What {
    /// The step's one parameter, as a person writes it.
    pub(crate) fn param(self) -> &'static str {
        match self {
            What::Chunks => "embed_on_modal_from_n_chunks",
            What::Pictures => "embed_on_modal_from_n_pictures",
        }
    }

    pub(crate) fn noun(self) -> &'static str {
        match self {
            What::Chunks => "chunks",
            What::Pictures => "pictures",
        }
    }

    fn step(self) -> crate::function::Function {
        match self {
            What::Chunks => crate::function::Function::Embed,
            What::Pictures => crate::function::Function::EmbedImages,
        }
    }

    /// The `datalib-step` command a Sandbox embeds them with.
    fn command(self) -> &'static str {
        match self {
            What::Chunks => "embed-prompts",
            What::Pictures => "embed-pictures",
        }
    }

    /// The running total of how many a run has embedded.
    pub(crate) fn metric(self) -> &'static str {
        match self {
            What::Chunks => "modal_chunks_total",
            What::Pictures => "modal_pictures_total",
        }
    }

    /// Vectors written to the cache together.
    pub(crate) fn kept_together(self) -> usize {
        match self {
            What::Chunks => 256,
            What::Pictures => 32,
        }
    }
}

/// The driver, run with `node --input-type=module --eval`.
const DRIVER: &str = include_str!("modal/embed_on_modal.mjs");

/// The threshold an `embed` or `embed_images` step's params name. Absent:
/// nothing of the source leaves the machine. Present: a run that owes at
/// least this many sends all of them to Modal.
pub fn threshold(what: What, params: serde_json::Value) -> Result<Option<u64>> {
    let takes = || {
        format!(
            "an `{}` step takes one parameter, `{}`, a whole number of {}",
            what.step(),
            what.param(),
            what.noun()
        )
    };
    if params.is_null() {
        return Ok(None);
    }
    let params: BTreeMap<String, serde_json::Value> =
        serde_json::from_value(params).with_context(takes)?;
    if let Some(other) = params.keys().find(|k| *k != what.param()) {
        bail!("{}, not `{other}`", takes());
    }
    params
        .get(what.param())
        .map(|n| n.as_u64().with_context(|| format!("{}, not {n}", takes())))
        .transpose()
}

/// Where what one run owes is embedded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Route {
    Here,
    Modal,
}

/// On Modal when the run owes at least the threshold; here otherwise,
/// and always when there is none.
pub(crate) fn route(threshold: Option<u64>, owed: usize) -> Route {
    match threshold {
        Some(n) if owed as u64 >= n => Route::Modal,
        _ => Route::Here,
    }
}

/// What Modal's own tools sign in with: `MODAL_TOKEN_ID` and
/// `MODAL_TOKEN_SECRET`, else the config file `modal setup` writes
/// (`MODAL_CONFIG_PATH`, else `~/.modal.toml`). The values are never read
/// here; the SDK reads them, and says so if a profile holds no token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SignIn {
    pub(crate) token_in_env: bool,
    pub(crate) config_file: Option<PathBuf>,
}

impl SignIn {
    pub(crate) fn of_this_process() -> SignIn {
        let set = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
        let config = std::env::var_os("MODAL_CONFIG_PATH")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os(datalib_env::HOME).map(|h| Path::new(&h).join(".modal.toml"))
            });
        SignIn {
            token_in_env: set("MODAL_TOKEN_ID") && set("MODAL_TOKEN_SECRET"),
            config_file: config.filter(|p| p.is_file()),
        }
    }

    pub(crate) fn signed_in(&self) -> bool {
        self.token_in_env || self.config_file.is_some()
    }
}

/// The loud failure for a run over the threshold that cannot reach Modal:
/// what to do about it, both ways. Embedding here instead would cost the
/// hours the person chose not to spend.
pub(crate) fn not_signed_in(
    what: What,
    group: &str,
    owed: usize,
    threshold: u64,
    detail: &str,
) -> String {
    let (step, noun, param) = (what.step(), what.noun(), what.param());
    format!(
        "`{group}/{step}` owes {owed} {noun}, at least its `{param}` of {threshold}, so they go \
         to Modal, and {detail}. Sign in with Modal's own CLI (`pip install modal`, then \
         `modal setup`, which writes ~/.modal.toml); or raise `{param}`, or take it out, \
         to embed this source's {noun} here"
    )
}

/// The failure when the image's `datalib-step` does not take the command at
/// all: one from a release before that command.
pub(crate) fn command_refused(what: What, image: &str, said: &str) -> String {
    format!(
        "{image} does not run `datalib-step {}` ({said}). A build between releases runs the \
         last release's image, which may be from before that command: set `{IMAGE_ENV}` to \
         an image of this build, or take out `{}` to embed here",
        what.command(),
        what.param()
    )
}

/// Sandboxes at once when the config's `[env]` names no number. Modal's
/// own concurrency limit for the account may hold a run to fewer; the
/// rest wait their turn there.
pub(crate) const DEFAULT_SANDBOXES: usize = 100;
/// The most Sandboxes a run of pictures has at once, whatever the config
/// allows: the driver holds every slice it has out in memory, at up to
/// [`Slicing::PICTURES`]' bytes, 640 MB for all of them.
const PICTURE_SANDBOXES: usize = 8;
/// The most slices of pictures on their way to a Sandbox at once. The
/// slices share the machine's uplink, and a Sandbox waiting for its slice
/// is billed like one embedding.
const PICTURE_UPLOADS: usize = 4;
/// What one prompt is expected to cost a T4 Sandbox: 40 ms, and 18.4 µs
/// for each byte of its chunk, fitted on EmbeddingGemma 2 to 501 slices
/// of a real library's re-embed, from placement to the answer read back
/// (docs/dev/audits/2026-12-16_modal_embedding_measurements.md). The
/// title and lead in front of a chunk, about the same for every prompt,
/// are in the 40 ms.
pub(crate) fn expected_work(chunk_bytes: usize) -> Duration {
    Duration::from_micros(40_000 + chunk_bytes as u64 * 184 / 10)
}

/// What one picture is expected to cost a T4 Sandbox: every picture is
/// scaled to the same 280 tokens, so its size does not matter. Not
/// measured: an M-series Mac's Metal takes about 0.6 s, and a T4 embeds text at
/// about the rate Metal does.
pub(crate) const EXPECTED_PICTURE_WORK: Duration = Duration::from_secs(1);

/// How what a run owes is cut into slices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Slicing {
    /// The least expected work a Sandbox is started for. A Sandbox spends
    /// 4 to 7 s between being placed and embedding, so a minute keeps that
    /// under a tenth of what it is paid for.
    pub(crate) least: Duration,
    /// The most. The fit missed one source by a factor of 1.6, so a slice
    /// expected to take 8 minutes still ends inside a Sandbox's 15.
    pub(crate) most: Duration,
    /// The most things, whatever their length: a slice's answer, about
    /// 8 KB for each, is read back as one file, 32 MB at this many.
    pub(crate) most_items: usize,
    /// The most bytes, unless one thing alone is longer. A picture's are its
    /// line's, up to 2.6 MB.
    pub(crate) most_bytes: usize,
}

impl Slicing {
    pub(crate) const CHUNKS: Slicing = Slicing {
        least: Duration::from_secs(60),
        most: Duration::from_secs(8 * 60),
        most_items: 4096,
        most_bytes: usize::MAX,
    };
    /// Five minutes rather than eight, since nothing has measured
    /// [`EXPECTED_PICTURE_WORK`]: pictures twice as slow as it says still
    /// end inside a Sandbox's 15.
    pub(crate) const PICTURES: Slicing = Slicing {
        least: Duration::from_secs(60),
        most: Duration::from_secs(5 * 60),
        most_items: 4096,
        most_bytes: 80 << 20,
    };
}

/// What one slice holds: the driver logs it beside how long its Sandbox
/// took.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Slice {
    pub(crate) items: usize,
    pub(crate) bytes: usize,
    pub(crate) expected: Duration,
}

/// Cuts what a run sends, in the order it goes to the driver, into slices
/// of about equal expected work: what the run owes spread over every
/// Sandbox allowed, within the [`Slicing`]'s bounds. Every slice but the
/// last holds at least `budget`, so a run makes no more slices than it
/// has Sandboxes unless a bound says otherwise.
#[derive(Debug)]
pub(crate) struct Slicer {
    pub(crate) budget: Duration,
    slicing: Slicing,
    filling: Slice,
}

impl Slicer {
    pub(crate) fn new(owed: Duration, sandboxes: usize, slicing: Slicing) -> Slicer {
        let sandboxes = u128::try_from(sandboxes.max(1)).unwrap_or(u128::MAX);
        let share = u64::try_from(owed.as_nanos().div_ceil(sandboxes)).unwrap_or(u64::MAX);
        Slicer {
            budget: Duration::from_nanos(share)
                .max(slicing.least)
                .min(slicing.most),
            slicing,
            filling: Slice::default(),
        }
    }

    /// The slice being filled, when a thing `bytes` long does not fit in
    /// what it already holds: to be ended before that thing is sent.
    pub(crate) fn make_room(&mut self, bytes: usize) -> Option<Slice> {
        let f = &self.filling;
        (f.items > 0 && f.bytes.saturating_add(bytes) > self.slicing.most_bytes)
            .then(|| std::mem::take(&mut self.filling))
    }

    /// Adds a thing `bytes` long expected to take `work`; the slice it
    /// completes, if it does.
    pub(crate) fn push(&mut self, bytes: usize, work: Duration) -> Option<Slice> {
        let f = &mut self.filling;
        f.items += 1;
        f.bytes += bytes;
        f.expected += work;
        (f.expected >= self.budget || f.items >= self.slicing.most_items)
            .then(|| std::mem::take(&mut self.filling))
    }

    /// The last slice, unless it is empty.
    pub(crate) fn finish(&mut self) -> Option<Slice> {
        (self.filling.items > 0).then(|| std::mem::take(&mut self.filling))
    }
}

fn sandboxes(said: Option<String>) -> usize {
    let Some(said) = said else {
        return DEFAULT_SANDBOXES;
    };
    match said.trim().parse::<usize>() {
        Ok(n) if n > 0 => n,
        _ => {
            tracing::warn!(said = %said, "not a number of Modal Sandboxes; using {DEFAULT_SANDBOXES}");
            DEFAULT_SANDBOXES
        }
    }
}

/// Overrides for measuring: the image, the GPU and how many Sandboxes run
/// at once. Read by the step, never by a sync's runner.
pub(crate) const IMAGE_ENV: &str = "DATALIB_MODAL_IMAGE";
pub(crate) const GPU_ENV: &str = "DATALIB_MODAL_GPU";
pub(crate) const SANDBOXES_ENV: &str = "DATALIB_MODAL_SANDBOXES";

/// What the driver is asked to do, as it reads it (JSON).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Options {
    /// This release's `-cuda` image.
    pub(crate) image: String,
    /// The cheapest per token at 8 prompts a call (§ "Measured on Modal").
    pub(crate) gpu: String,
    /// The command each Sandbox runs, in the image.
    pub(crate) command: Vec<String>,
    /// The Modal App the Sandboxes are filed under.
    pub(crate) app: String,
    /// How the step cuts what is owed into slices; the driver cuts where
    /// the step says.
    #[serde(skip)]
    pub(crate) slicing: Slicing,
    /// Sandboxes at once: the config's `DATALIB_STEP_MODAL_MAX_SANDBOXES`, else
    /// [`DEFAULT_SANDBOXES`].
    pub(crate) sandboxes: usize,
    /// Slices on their way into a Sandbox at once, from asking for it to
    /// the slice being there.
    pub(crate) uploads: usize,
    /// One Sandbox's longest life: the image's pull, the model's load,
    /// and a slice of long prompts, with room.
    pub(crate) timeout_ms: u64,
    /// The first wait before a call is made again; each is twice the last,
    /// up to half a minute.
    pub(crate) pause_ms: u64,
    /// How much waiting a running Sandbox that does not answer gets. Each
    /// call also spends the SDK's own ten seconds of retries, so it comes to
    /// about two minutes.
    pub(crate) reach_ms: u64,
    /// How much waiting a network that is gone gets before a Sandbox that
    /// could not be made is a failure.
    pub(crate) offline_ms: u64,
}

impl Options {
    pub(crate) fn for_this_build(what: What) -> Options {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        let said = sandboxes(
            var(SANDBOXES_ENV).or_else(|| var(datalib_env::DATALIB_STEP_MODAL_MAX_SANDBOXES)),
        );
        let (slicing, sandboxes, uploads) = match what {
            What::Chunks => (Slicing::CHUNKS, said, said),
            What::Pictures => (
                Slicing::PICTURES,
                said.min(PICTURE_SANDBOXES),
                PICTURE_UPLOADS,
            ),
        };
        Options {
            image: var(IMAGE_ENV).unwrap_or_else(|| {
                format!(
                    "ghcr.io/imbue-ai/datalib:{}-cuda",
                    datalib_runtime::build_id::DATALIB_VERSION
                )
            }),
            gpu: var(GPU_ENV).unwrap_or_else(|| "T4".to_string()),
            // The models folder is found through `XDG_CACHE_HOME`, named here
            // rather than left to `HOME`, which a Sandbox may set otherwise:
            // `/root/.cache/datalib/models`, where the image bakes the model
            // in. The last release's image keeps it in `/root/.cache/qmd/models`
            // and its binary looks there for the same setting.
            command: [
                "/usr/bin/env",
                "XDG_CACHE_HOME=/root/.cache",
                "/opt/datalib/datalib-step",
                what.command(),
            ]
            .map(String::from)
            .to_vec(),
            app: "datalib-embed".to_string(),
            slicing,
            sandboxes,
            uploads,
            timeout_ms: 15 * 60 * 1000,
            pause_ms: 1000,
            reach_ms: 60 * 1000,
            offline_ms: 10 * 60 * 1000,
        }
    }
}

/// The driver's Node and Modal's SDK, from a runtime tree
/// (`scripts/stage_runtime.sh`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Driver {
    pub(crate) node: PathBuf,
    pub(crate) sdk_entry: PathBuf,
    pub(crate) options: Options,
    /// More variables for the driver, on top of what it is handed: a
    /// test's, for its stand-in SDK. Empty for a sync.
    pub(crate) env: Vec<(String, String)>,
}

impl Driver {
    /// From the runtime this build runs latchkey from: beside the
    /// binaries, or fetched as a release's.
    pub(crate) fn from_runtime(what: What) -> Result<Driver> {
        use datalib_runtime::node_runtime as nr;
        // Resolving latchkey puts the runtime in place, fetching it if the
        // install is a tarball's; the tree is the same one.
        nr::latchkey_command().map_err(|e| anyhow::anyhow!("{e}"))?;
        let root = nr::runtime_root().context("no runtime root after a resolution")?;
        Driver::in_tree(&root, Options::for_this_build(what))
    }

    pub(crate) fn in_tree(root: &Path, options: Options) -> Result<Driver> {
        use datalib_runtime::node_runtime as nr;
        let node = root.join(nr::NODE_REL);
        let sdk_entry = root
            .join("modal")
            .join(nr::MODAL_SDK_VERSION)
            .join(nr::MODAL_SDK_ENTRY_REL);
        if !node.is_file() || !sdk_entry.is_file() {
            bail!(
                "the runtime at {} holds no Modal SDK ({}): a runtime staged before this \
                 build; stage it again with scripts/stage_runtime.sh",
                root.display(),
                sdk_entry.display()
            );
        }
        Ok(Driver {
            node,
            sdk_entry,
            options,
            env: Vec::new(),
        })
    }

    /// The driver, ready to spawn, its pipes open: stdin for prompts,
    /// stdout for vectors, stderr for what it is doing. It is handed only
    /// the environment a child needs and Modal's own sign-in variables.
    /// `spool` holds what the Sandboxes brought back until the step has
    /// taken it.
    pub(crate) fn command(&self, spool: &Path) -> Result<tokio::process::Command> {
        let mut cmd = std::process::Command::new(&self.node);
        cmd.args(["--disable-sigusr1", "--input-type=module", "--eval", DRIVER])
            .env(SDK_ENTRY_ENV, &self.sdk_entry)
            .env(SPOOL_ENV, spool)
            .env(
                OPTIONS_ENV,
                serde_json::to_string(&self.options).context("driver options")?,
            )
            .env(
                BUILDER_VERSION_ENV,
                datalib_runtime::node_runtime::MODAL_IMAGE_BUILDER_VERSION,
            );
        datalib_env::inherit_only(&mut cmd, datalib_env::Child::Modal, &[]);
        cmd.envs(self.env.iter().map(|(k, v)| (k, v)));
        let mut cmd = tokio::process::Command::from(cmd);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        Ok(cmd)
    }
}

/// How the step tells the driver where the SDK is and what to do.
const SDK_ENTRY_ENV: &str = "DATALIB_MODAL_SDK_ENTRY";
const OPTIONS_ENV: &str = "DATALIB_MODAL_OPTIONS";
const SPOOL_ENV: &str = "DATALIB_MODAL_SPOOL";
/// Modal's own variable, which wins over the profile's
/// `image_builder_version` and the workspace's default.
const BUILDER_VERSION_ENV: &str = "MODAL_IMAGE_BUILDER_VERSION";

/// A line of the driver's stdout.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub(crate) enum Reply {
    /// `model` is the key of the model the Sandbox's `datalib-step`
    /// loaded, `None` from one that names none.
    Vector {
        hash: String,
        vector: Vec<f32>,
        /// A prompt longer than the model's context, cut to fit.
        #[serde(default)]
        cut: bool,
        model: Option<String>,
    },
    /// A slice that failed twice: its prompts are still owed.
    Failed { failed: Vec<String>, error: String },
    /// One Sandbox ended: how long it lived, from when Modal placed it to
    /// its end, and whether its slice came back. One per attempt.
    Sandbox { sandbox_ms: u64, ok: bool },
    /// Nothing could start, or (`refused`) the image's `datalib-step` does
    /// not take the command, which no other Sandbox's would either.
    Fatal {
        fatal: String,
        sign_in: bool,
        #[serde(default)]
        refused: bool,
    },
}

/// Whether a vector the driver brought back was made by `wanted`, the model
/// this build files vectors under; when not, why, naming the model it was
/// made by and what to do. The Sandboxes run the image this build's version
/// names, the last release's on a build between releases, which embeds
/// with that release's model.
pub(crate) fn check_model(
    what: What,
    got: Option<&str>,
    wanted: &str,
    image: &str,
) -> std::result::Result<(), String> {
    let made_by = match got {
        Some(got) if got == wanted => return Ok(()),
        Some(got) => format!("embedded with {got}"),
        None => "named no model it embedded with, as a release before replies named one does"
            .to_string(),
    };
    Err(format!(
        "a Modal Sandbox on {image} {made_by}, not {wanted}, the model this build files \
         vectors under, so none of that Sandbox's vectors were cached. A build between \
         releases runs the last release's image, whose model may be another: set \
         `{IMAGE_ENV}` to an image of this build, or take out `{}` to embed here",
        what.param()
    ))
}

/// The Sandboxes a run started, as they ended.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Usage {
    pub(crate) sandboxes: u64,
    pub(crate) failed: u64,
    pub(crate) sandbox_ms: u64,
}

impl Usage {
    pub(crate) fn add(&mut self, sandbox_ms: u64, ok: bool) {
        self.sandboxes += 1;
        self.failed += u64::from(!ok);
        self.sandbox_ms += sandbox_ms;
    }
}

/// Modal's list prices for a Sandbox, in dollars a second, from
/// <https://modal.com/pricing>: each GPU at its standard price, and CPU and
/// memory at the Sandbox's rate, three times a Function's. When the page
/// changes, so does this table.
const GPU_USD_PER_SEC: &[(&str, f64)] = &[
    ("T4", 0.000164),
    ("L4", 0.000222),
    ("A10", 0.000306),
    ("A10G", 0.000306),
    ("L40S", 0.000542),
    ("A100", 0.000583),
    ("A100-40GB", 0.000583),
    ("A100-80GB", 0.000694),
    ("RTX-PRO-6000", 0.000842),
    ("H100", 0.001097),
    ("H200", 0.001261),
    ("B200", 0.001736),
    ("B300", 0.001972),
];
const CPU_USD_PER_CORE_SEC: f64 = 0.00003942;
const MEMORY_USD_PER_GIB_SEC: f64 = 0.00000667;
/// The CPU and memory a Sandbox is assumed to use beside its GPU, set high
/// on purpose: `embed-prompts` keeps one core feeding the GPU and holds the
/// model and a slice in memory, and nothing has measured either. Modal
/// bills what is used, so too much here makes the estimate high, never low.
const ASSUMED_CORES: f64 = 1.0;
const ASSUMED_GIB: f64 = 2.0;

/// A GPU as Modal's SDK names it (`T4`, `A100-80GB`, `H100:2`): its price
/// a second for the count asked for, or `None` for one the table lacks.
fn gpu_usd_per_sec(gpu: &str) -> Option<f64> {
    let (kind, count) = match gpu.split_once(':') {
        Some((kind, n)) => (kind, n.trim().parse::<u32>().ok()?),
        None => (gpu, 1),
    };
    let kind = kind.trim().trim_end_matches('!').to_ascii_uppercase();
    GPU_USD_PER_SEC
        .iter()
        .find(|(name, _)| *name == kind)
        .map(|(_, usd)| usd * f64::from(count))
}

/// What `usage` cost at list price, in millionths of a dollar: each
/// Sandbox's GPU, and the CPU and memory it is assumed to use, for as long
/// as it lived. Meant to run high; Modal's own bill is the one to trust.
/// `None` for a GPU the table has no price for.
pub(crate) fn estimated_micro_usd(usage: &Usage, options: &Options) -> Option<u64> {
    let per_sec = gpu_usd_per_sec(&options.gpu)?
        + ASSUMED_CORES * CPU_USD_PER_CORE_SEC
        + ASSUMED_GIB * MEMORY_USD_PER_GIB_SEC;
    Some((per_sec * usage.sandbox_ms as f64 / 1000.0 * 1e6).round() as u64)
}

/// One line for the Manage row and the log: what went to Modal, on what,
/// for how long, and about what it cost.
pub(crate) fn summary(what: What, embedded: usize, usage: &Usage, options: &Options) -> String {
    let sandboxes = match usage.failed {
        0 => format!("{} {} Sandbox(es)", usage.sandboxes, options.gpu),
        n => format!(
            "{} {} Sandbox(es), {n} of them failed",
            usage.sandboxes, options.gpu
        ),
    };
    let cost = match estimated_micro_usd(usage, options) {
        Some(micro) => format!("about {} at list price", usd(micro)),
        None => format!("no price known for a {} GPU", options.gpu),
    };
    format!(
        "embedded {embedded} {} on Modal: {sandboxes}, {} of Sandbox time, {cost}",
        what.noun(),
        duration(usage.sandbox_ms)
    )
}

fn usd(micro: u64) -> String {
    let dollars = micro as f64 / 1e6;
    if dollars < 0.01 {
        format!("${dollars:.4}")
    } else {
        format!("${dollars:.2}")
    }
}

fn duration(ms: u64) -> String {
    let secs = ms / 1000;
    match secs {
        0..=99 => format!("{:.1} s", ms as f64 / 1000.0),
        100..=5999 => format!("{} min {} s", secs / 60, secs % 60),
        _ => format!("{} h {} min", secs / 3600, secs / 60 % 60),
    }
}

/// The run's Modal numbers so far, each a running total: the dashboard
/// draws them and `/metrics` exports them.
pub(crate) fn report(progress: &Progress, usage: &Usage, options: &Options) {
    let gpu = [("gpu", options.gpu.as_str())];
    progress.metric(
        datalib_metrics::MODAL_SANDBOXES,
        &gpu,
        usage.sandboxes as i64,
    );
    progress.metric("modal_sandboxes_failed_total", &gpu, usage.failed as i64);
    progress.metric(
        datalib_metrics::MODAL_SANDBOX_SECONDS,
        &gpu,
        (usage.sandbox_ms / 1000) as i64,
    );
    if let Some(micro) = estimated_micro_usd(usage, options) {
        progress.metric(datalib_metrics::MODAL_COST, &gpu, micro as i64);
    }
}

/// Sends SIGTERM to the driver, which ends the Sandboxes it started and
/// exits.
#[cfg(unix)]
pub(crate) fn interrupt(child: &tokio::process::Child) {
    // A pid this process spawned and has not reaped, so it is still the
    // driver's.
    if let Some(pid) = child
        .id()
        .and_then(|p| i32::try_from(p).ok())
        .and_then(Pid::from_raw)
    {
        let _ = rustix::process::kill_process(pid, Signal::TERM);
    }
}

/// Windows has no SIGTERM to send, so the driver is ended where it
/// stands, and each Sandbox it placed stops at its own `timeoutMs`.
#[cfg(windows)]
pub(crate) fn interrupt(child: &tokio::process::Child) {
    if let Some(handle) = child.raw_handle() {
        // Safety: the handle is the child's, open until it is reaped.
        unsafe {
            windows_sys::Win32::System::Threading::TerminateProcess(handle as _, 143);
        }
    }
}

/// The input line for one prompt.
pub(crate) fn request_line(hash: &str, prompt: &str) -> String {
    let mut line = serde_json::json!({"hash": hash, "prompt": prompt}).to_string();
    line.push('\n');
    line
}

/// The input line that ends a slice: what was sent since the last one goes
/// to a Sandbox of its own.
pub(crate) fn slice_end_line(slice: &Slice) -> String {
    let mut line = serde_json::json!({"slice": {
        "items": slice.items,
        "bytes": slice.bytes,
        "expected_ms": slice.expected.as_millis() as u64,
    }})
    .to_string();
    line.push('\n');
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hundred Sandboxes can finish together, and the driver held every
    /// answer at once: 2.4 GB of a real embed.
    #[tokio::test]
    async fn answers_the_step_has_not_taken_are_not_held_in_memory() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
        const SANDBOXES: usize = 12;
        const PROMPTS: usize = 3_500;
        let fake = crate::modal_fake::FakeModal::new();
        let modal = fake.modal_with(0, true, &[("FAKE_EMBED_DIMS", "768")], SANDBOXES);
        let spool = tempfile::tempdir().unwrap();
        let mut driver = (modal.driver)()
            .unwrap()
            .command(spool.path())
            .unwrap()
            .spawn()
            .unwrap();
        let mut stderr = driver.stderr.take().unwrap();
        let said = tokio::spawn(async move {
            let mut said = String::new();
            stderr.read_to_string(&mut said).await.unwrap();
            said
        });
        let mut owed = String::new();
        for s in 0..SANDBOXES {
            for p in 0..PROMPTS {
                owed += &format!("{{\"hash\":\"{s}-{p}\",\"prompt\":\"Ten Forward\"}}\n");
            }
            owed += &format!(
                "{{\"slice\":{{\"items\":{PROMPTS},\"bytes\":22000,\"expected_ms\":1}}}}\n"
            );
        }
        let mut stdin = driver.stdin.take().unwrap();
        stdin.write_all(owed.as_bytes()).await.unwrap();
        drop(stdin);

        // Every Sandbox has answered and ended before the step takes a line.
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while fake.sandboxes().len() < SANDBOXES {
            assert!(
                std::time::Instant::now() < deadline,
                "{} of {SANDBOXES} Sandboxes ended",
                fake.sandboxes().len()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let mut lines = tokio::io::BufReader::new(driver.stdout.take().unwrap()).lines();
        let (mut vectors, mut bytes) = (0, 0);
        while let Some(line) = lines.next_line().await.unwrap() {
            if line.contains("\"vector\"") {
                vectors += 1;
                bytes += line.len();
            }
        }
        assert!(
            driver.wait().await.unwrap().success(),
            "{}",
            said.await.unwrap()
        );
        assert_eq!(vectors, SANDBOXES * PROMPTS);
        let (peak, answers) = (fake.driver_peak_mb(), bytes as u64 >> 20);
        assert!(
            peak < answers,
            "the driver held {peak} MB at its peak, of {answers} MB of answers"
        );
    }

    #[test]
    fn the_threshold_routes_a_run_by_what_it_owes() {
        assert_eq!(route(None, 1_000_000), Route::Here);
        assert_eq!(route(Some(5000), 4999), Route::Here);
        assert_eq!(route(Some(5000), 5000), Route::Modal);
        assert_eq!(route(Some(0), 1), Route::Modal);
    }

    #[test]
    fn params_take_a_whole_number_and_nothing_else() {
        for (what, other) in [
            (What::Chunks, What::Pictures),
            (What::Pictures, What::Chunks),
        ] {
            let read = |v| threshold(what, v);
            assert_eq!(read(serde_json::Value::Null).unwrap(), None);
            assert_eq!(read(serde_json::json!({})).unwrap(), None);
            assert_eq!(
                read(serde_json::json!({what.param(): 5000})).unwrap(),
                Some(5000)
            );
            for bad in [
                serde_json::json!({what.param(): "lots"}),
                serde_json::json!({what.param(): -1}),
                serde_json::json!({what.param(): 2.5}),
                serde_json::json!({"embed_on_modal": 1}),
                serde_json::json!({other.param(): 1}),
            ] {
                let err = format!("{:#}", read(bad.clone()).unwrap_err());
                assert!(err.contains(what.param()), "{bad}: {err}");
            }
        }
    }

    // An older workspace's default builder version is refused by the SDK
    // before any Sandbox starts.
    #[test]
    fn the_driver_asks_for_the_builder_version_the_sdk_supports() {
        let driver = Driver {
            node: PathBuf::from("node"),
            sdk_entry: PathBuf::from("index.js"),
            options: Options::for_this_build(What::Chunks),
            env: Vec::new(),
        };
        let cmd = driver.command(Path::new("spool")).unwrap();
        let set: Vec<_> = cmd
            .as_std()
            .get_envs()
            .filter(|(k, _)| *k == BUILDER_VERSION_ENV)
            .map(|(_, v)| v.map(|v| v.to_owned()))
            .collect();
        assert_eq!(
            set,
            [Some(std::ffi::OsString::from(
                datalib_runtime::node_runtime::MODAL_IMAGE_BUILDER_VERSION
            ))]
        );
    }

    #[test]
    fn the_driver_replies_parse_by_shape() {
        let v: Reply =
            serde_json::from_str(r#"{"hash":"h","vector":[0.5],"cut":false,"model":"m@1"}"#)
                .unwrap();
        assert_eq!(
            v,
            Reply::Vector {
                hash: "h".into(),
                vector: vec![0.5],
                cut: false,
                model: Some("m@1".into()),
            }
        );
        for unnamed in [
            r#"{"hash":"h","vector":[0.5],"cut":false,"model":null}"#,
            r#"{"hash":"h","vector":[0.5],"cut":false}"#,
        ] {
            let v: Reply = serde_json::from_str(unnamed).unwrap();
            assert!(matches!(v, Reply::Vector { model: None, .. }), "{unnamed}");
        }
        let f: Reply = serde_json::from_str(r#"{"failed":["a"],"error":"boom"}"#).unwrap();
        assert!(matches!(f, Reply::Failed { .. }));
        let x: Reply = serde_json::from_str(r#"{"fatal":"no","sign_in":true}"#).unwrap();
        assert!(matches!(x, Reply::Fatal { sign_in: true, .. }));
    }

    /// Only the model this build files under passes; another, or none,
    /// is refused, naming what came, what was wanted and both ways out.
    #[test]
    fn a_vector_passes_only_from_the_model_this_build_files_under() {
        let image = "ghcr.io/imbue-ai/datalib:0.59.0-cuda";
        let check = |got| check_model(What::Chunks, got, "new@2", image);
        assert_eq!(check(Some("new@2")), Ok(()));
        for (got, says) in [
            (Some("old@1"), "embedded with old@1"),
            (None, "named no model"),
        ] {
            let err = check(got).unwrap_err();
            for want in [says, "not new@2", image, IMAGE_ENV, What::Chunks.param()] {
                assert!(err.contains(want), "{got:?}: wants {want}: {err}");
            }
        }
    }

    #[test]
    fn sign_in_is_a_token_pair_or_the_config_file() {
        let none = SignIn {
            token_in_env: false,
            config_file: None,
        };
        assert!(!none.signed_in());
        assert!(SignIn {
            token_in_env: true,
            ..none.clone()
        }
        .signed_in());
        assert!(SignIn {
            config_file: Some("/home/u/.modal.toml".into()),
            ..none
        }
        .signed_in());
        let said = not_signed_in(
            What::Chunks,
            "gmail",
            7000,
            5000,
            "this machine is not signed in to Modal",
        );
        for want in [
            "gmail/embed",
            "7000",
            "5000",
            "modal setup",
            What::Chunks.param(),
        ] {
            assert!(said.contains(want), "{want}: {said}");
        }
        // Named there, a token reaches every child of the sync: custom and
        // package steps, applets and latchkey.
        assert!(!said.contains("DATALIB_CHILD_ENV"), "{said}");
    }

    #[test]
    fn a_sandbox_reply_parses_beside_the_others() {
        let r: Reply = serde_json::from_str(r#"{"sandbox_ms":61500,"ok":false}"#).unwrap();
        assert_eq!(
            r,
            Reply::Sandbox {
                sandbox_ms: 61500,
                ok: false
            }
        );
    }

    /// An hour of one T4 Sandbox: the GPU's $0.5904, and the assumed core
    /// ($0.141912) and 2 GiB ($0.048024) at the Sandbox's list price.
    #[test]
    fn the_estimate_prices_the_gpu_and_the_assumed_use() {
        let options = Options::for_this_build(What::Chunks);
        let mut usage = Usage::default();
        usage.add(3_600_000, true);
        let t4 = Options {
            gpu: "T4".into(),
            ..options.clone()
        };
        assert_eq!(estimated_micro_usd(&usage, &t4), Some(780_336));
        let two = Options {
            gpu: "t4:2".into(),
            ..options.clone()
        };
        assert_eq!(estimated_micro_usd(&usage, &two), Some(780_336 + 590_400));
        let unknown = Options {
            gpu: "Z9".into(),
            ..options
        };
        assert_eq!(estimated_micro_usd(&usage, &unknown), None);
    }

    #[test]
    fn the_summary_says_what_ran_how_long_and_what_it_cost() {
        let options = Options {
            gpu: "T4".into(),
            ..Options::for_this_build(What::Chunks)
        };
        let mut usage = Usage::default();
        usage.add(90_000, true);
        usage.add(150_000, false);
        usage.add(120_000, true);
        assert_eq!(
            summary(What::Chunks, 8192, &usage, &options),
            "embedded 8192 chunks on Modal: 3 T4 Sandbox(es), 1 of them failed, \
             6 min 0 s of Sandbox time, about $0.08 at list price"
        );
        let unpriced = Options {
            gpu: "Z9".into(),
            ..options
        };
        assert!(
            summary(What::Pictures, 1, &usage, &unpriced).ends_with("no price known for a Z9 GPU")
        );
    }

    /// The fit's own numbers: a prompt of 289 bytes, the shortest
    /// source's average, is expected to cost 45 ms; one of 2,515, the
    /// longest's, 86 ms.
    #[test]
    fn a_prompt_is_expected_to_cost_its_count_and_its_bytes() {
        assert_eq!(expected_work(0), Duration::from_millis(40));
        assert_eq!(expected_work(289).as_millis(), 45);
        assert_eq!(expected_work(2515).as_millis(), 86);
    }

    fn cut(slicer: &mut Slicer, chunks: impl IntoIterator<Item = usize>) -> Vec<Slice> {
        let mut out: Vec<Slice> = chunks
            .into_iter()
            .filter_map(|c| slicer.push(c, expected_work(c)))
            .collect();
        out.extend(slicer.finish());
        out
    }

    /// Half the prompts short and half long, the long ones first: each
    /// slice is about the same work, so the slices of long prompts hold
    /// fewer of them, and the run makes no more slices than Sandboxes.
    #[test]
    fn uneven_prompts_cut_into_slices_of_about_equal_work() {
        let chunks: Vec<usize> = [3000; 2000].into_iter().chain([100; 2000]).collect();
        let owed: Duration = chunks.iter().map(|&c| expected_work(c)).sum();
        let mut slicer = Slicer::new(owed, 4, Slicing::CHUNKS);
        let budget = slicer.budget;
        let slices = cut(&mut slicer, chunks);
        assert_eq!(slices.len(), 4, "{slices:?}");
        assert_eq!(slices.iter().map(|s| s.items).sum::<usize>(), 4000);
        for s in &slices[..3] {
            assert!(s.expected >= budget, "{s:?}");
            assert!(s.expected < budget + expected_work(3000), "{s:?}");
        }
        assert!(slices[0].items < slices[3].items, "{slices:?}");
    }

    /// What is owed spread over the Sandboxes allowed, but no less than a
    /// minute of work and no more than eight.
    #[test]
    fn a_slices_budget_is_a_share_of_the_run_within_bounds() {
        let budget = |owed_secs: u64, sandboxes| {
            Slicer::new(Duration::from_secs(owed_secs), sandboxes, Slicing::CHUNKS).budget
        };
        assert_eq!(budget(200, 100), Duration::from_secs(60));
        assert_eq!(budget(20_000, 100), Duration::from_secs(200));
        assert_eq!(budget(38_000, 100), Duration::from_secs(380));
        assert_eq!(budget(100_000, 100), Duration::from_secs(480));
        assert_eq!(
            budget(20_000, 0),
            Duration::from_secs(480),
            "0 is taken as 1"
        );
    }

    /// Short prompts fill a slice by their count before their work: its
    /// answer is read back as one file.
    #[test]
    fn a_slice_holds_at_most_its_prompts() {
        let mut slicer = Slicer::new(Duration::from_secs(10_000), 1, Slicing::CHUNKS);
        let slices = cut(&mut slicer, [10; 5000]);
        let counts: Vec<usize> = slices.iter().map(|s| s.items).collect();
        assert_eq!(counts, [4096, 904]);
    }

    /// Large pictures fill a slice by their bytes before their work, since
    /// the driver holds every slice it has out; one larger than that is a
    /// slice of its own.
    #[test]
    fn a_slice_of_pictures_holds_at_most_its_bytes() {
        const MB: usize = 1 << 20;
        let mut slicer = Slicer::new(Duration::from_secs(10_000), 1, Slicing::PICTURES);
        let mut slices: Vec<Slice> = Vec::new();
        for bytes in [vec![25 * MB; 7], vec![100 * MB, MB]].concat() {
            slices.extend(slicer.make_room(bytes));
            slices.extend(slicer.push(bytes, EXPECTED_PICTURE_WORK));
        }
        slices.extend(slicer.finish());
        let held: Vec<(usize, usize)> = slices.iter().map(|s| (s.items, s.bytes / MB)).collect();
        assert_eq!(held, [(3, 75), (3, 75), (1, 25), (1, 100), (1, 1)]);
    }

    /// A run of pictures keeps to what the driver can hold in memory,
    /// however many Sandboxes the config allows.
    #[test]
    fn pictures_run_in_fewer_sandboxes_than_text() {
        let o = Options::for_this_build(What::Pictures);
        assert!(o.sandboxes <= PICTURE_SANDBOXES, "{o:?}");
        assert!(o.uploads <= PICTURE_UPLOADS, "{o:?}");
        assert_eq!(o.command.last().unwrap(), "embed-pictures");
    }

    #[test]
    fn a_slice_end_line_says_what_the_slice_holds() {
        let line = slice_end_line(&Slice {
            items: 3,
            bytes: 900,
            expected: Duration::from_micros(136_560),
        });
        assert!(line.ends_with('\n') && line.matches('\n').count() == 1);
        let said: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(
            said,
            serde_json::json!({"slice": {"items": 3, "bytes": 900, "expected_ms": 136}})
        );
    }

    #[test]
    fn the_number_of_sandboxes_is_the_configs_or_the_default() {
        assert_eq!(sandboxes(None), DEFAULT_SANDBOXES);
        assert_eq!(sandboxes(Some("40".into())), 40);
        for bad in ["0", "-3", "lots", ""] {
            assert_eq!(sandboxes(Some(bad.into())), DEFAULT_SANDBOXES, "{bad:?}");
        }
    }

    #[test]
    fn the_image_is_this_releases_cuda_variant() {
        let o = Options::for_this_build(What::Chunks);
        if std::env::var_os(IMAGE_ENV).is_none() {
            assert_eq!(
                o.image,
                format!(
                    "ghcr.io/imbue-ai/datalib:{}-cuda",
                    datalib_runtime::build_id::DATALIB_VERSION
                )
            );
        }
        assert_eq!(
            o.command,
            [
                "/usr/bin/env",
                "XDG_CACHE_HOME=/root/.cache",
                "/opt/datalib/datalib-step",
                "embed-prompts",
            ]
        );
    }
}
