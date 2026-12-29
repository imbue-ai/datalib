//! `datalib-step` — the step program Datalib ships.
//!
//! `datalib-step run <function> [<type>]` is a step: its config entry's
//! `command` names the function and its group's type, and the runner's
//! environment its id (`DATALIB_DAG_STEP`) and its params
//! (`DATALIB_DAG_PARAMS`). The other subcommands are utilities that are
//! not steps.

mod append;
mod check;
mod dispatch;
mod help;
mod methods;
mod occurrences;
mod prepare;
mod probe;
mod reset;
mod source_docs;
mod synth;
mod time_series;

// The modules that name no provider, in their own crate so a provider
// change recompiles only the modules above (`lib/src/lib.rs`).
use datalib_step_lib::{
    compact, config_backup, embed_images, embed_pictures, embed_prompts, embedding_map, events,
    exit_watchdog, function, hints, index_steps, index_text, ingest, markdown, modal, organize,
    planned_source, published, render, render_diff, source, source_type, step_entry,
    topo_sort_config, unified_grid_and_search_index,
};

#[cfg(test)]
mod agent_docs_test;
#[cfg(test)]
mod all_sources_test;
#[cfg(test)]
mod config_examples_test;
#[cfg(test)]
mod raw_stores_doc_test;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{CommandFactory, Parser, Subcommand};
use datalib_cli_help::Example;
use datalib_step_protocol::env::{DATALIB_DAG_DATA_ROOT, DATALIB_DAG_NOW, DATALIB_DAG_STEP};
use datalib_step_protocol::FailureKind;

use crate::events::Emitter;
use crate::function::Function;
use crate::source::{RunArgs, StepEnv};

/// Seconds between a step's checkpoints, at most; set in the config's `[env]`.
const CHECKPOINT_CADENCE_ENV: &str = datalib_env::DATALIB_STEP_CHECKPOINT_CADENCE;

const LONG_ABOUT: &str = "\
The step program Datalib ships: a step whose config entry says `command = \
\"datalib-step run <function> <type>\"` runs it, and it performs that function \
(ingest, render_markdown, unified_grid_and_search_index, …) for that type of source. To run one \
step in a data root, `datalib-pipeline sync <data_root> <group>/<function>` runs \
it, and every step that reads it after it, and records what it published. \
`datalib-step help <function>` shows how for each. Run by hand, with the \
variables `datalib-step help step-protocol` lists under \"Running \
datalib-step by hand\", it works the same, but no step that reads it learns \
what it wrote.

Its subcommands are tools you can run: ask a source which account its \
credentials reach, put the runtime and models in place ahead of a first \
sync, and keep a config in the order data flows.";

const EXAMPLES: &[Example] = &[
    Example {
        what: "how to set Datalib up from a shell, step by step",
        command: "datalib-step help",
    },
    Example {
        what: "what one source mirrors, how it signs in, and the least config it needs",
        command: "datalib-step help slack",
    },
    Example {
        what: "every option of one way in to a source",
        command: "datalib-step help email gmail",
    },
    Example {
        what: "config stanzas for one source, the least it needs and every option, and how to add one",
        command: "datalib-step examples slack",
    },
    Example {
        what: "the stanzas for one of a source's ways in, to read before adding it",
        command: "datalib-step examples email --method gmail",
    },
    Example {
        what: "add a source's least config to a config, wired into the index steps that read it",
        command: "datalib-step examples slack --append ~/datalib/config.toml",
    },
    Example {
        what: "the same for a source with more than one way in, under an id of your own",
        command: "datalib-step examples email --append ~/datalib/config.toml --method gmail --id work-mail",
    },
    Example {
        what: "ask which Slack account the credentials reach (writes nothing)",
        command: "datalib-step probe slack",
    },
    Example {
        what: "the same, with the source's ingest params as JSON in DATALIB_DAG_PARAMS, and the channels a picker would offer",
        command: "datalib-step probe slack --list channels",
    },
    Example {
        what: "ask a source with more than one way in through one of them, and list its labels",
        command: "datalib-step probe email --method gmail --list labels",
    },
    Example {
        what: "put the Node runtime for latchkey in place before the first sync",
        command: "datalib-step pull-runtime",
    },
    Example {
        what: "put it beside the binaries instead, for an install another user runs",
        command: "datalib-step pull-runtime --into /opt/datalib/runtime",
    },
    Example {
        what: "fetch the embedding model and its image projector before the first embed",
        command: "datalib-step pull-models",
    },
    Example {
        what: "embed the prompts piped to stdin, one {\"hash\", \"prompt\"} object a line, as the embed step would; vectors come out on stdout",
        command: "datalib-step embed-prompts",
    },
    Example {
        what: "embed the pictures piped to stdin, one {\"hash\", \"orientation\", \"picture\"} object a line, the picture in base64, as the embed_images step would",
        command: "datalib-step embed-pictures",
    },
    Example {
        what: "say whether a config lists each step below the steps it reads",
        command: "datalib-step topo-sort-config ~/datalib/config.toml --check",
    },
];

#[derive(Parser)]
#[command(
    name = "datalib-step",
    bin_name = "datalib-step",
    version = datalib_runtime::build_id::DATALIB_VERSION,
    about = "The step program Datalib ships, and tools for setting a source up",
    long_about = LONG_ABOUT,
    after_help = datalib_cli_help::render(EXAMPLES),
    disable_help_subcommand = true
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
    /// Fixed "now" timestamp (RFC 3339), stamped wherever this step
    /// type records times (raw bookkeeping, problem rows).
    /// Falls back to `$DATALIB_DAG_NOW` (the runner exports one
    /// value so the whole run agrees), then the local clock.
    #[arg(long, global = true)]
    now: Option<String>,
    #[command(flatten)]
    obs: datalib_obs::ObsArgs,
}

/// `run`'s words and flags: what the step's `command` says, and the verb
/// the runner may append.
#[derive(clap::Args)]
struct Run {
    #[command(flatten)]
    args: RunArgs,
    /// Ingest only: HTTP playback fixture tree (hermetic runs); sets
    /// `DATALIB_HTTP_PLAYBACK` for every provider transport.
    #[arg(long)]
    playback_root: Option<PathBuf>,
    /// Appended by `datalib-pipeline reset`: empty what the step wrote and do
    /// nothing else (`step_protocol.md` § Verbs).
    #[arg(long, conflicts_with_all = ["prepare", "compact", "collect", "check"])]
    reset: bool,
    /// Appended each time the runner starts: bring what the step wrote to
    /// this build's shape where that can be done in place, fetch nothing,
    /// and say when it cannot, or when a newer build wrote it
    /// (`step_protocol.md` § Verbs).
    #[arg(long, conflicts_with_all = ["compact", "collect", "check"])]
    prepare: bool,
    /// Appended by `datalib-pipeline compact
    /// --drop-old-versions-on-derived-data`: fold the history of a store
    /// nothing reads the history of into one commit, collect any other,
    /// and give back the disk (`step_protocol.md` § Compact and collect).
    #[arg(long, conflicts_with_all = ["collect", "check"])]
    compact: bool,
    /// Appended by `datalib-pipeline compact`: delete what no commit of the
    /// step's store reaches, keeping every commit.
    #[arg(long, conflicts_with = "check")]
    collect: bool,
    /// Appended by `datalib-pipeline check` and the app's config save: plan
    /// the params a sync would, open and write nothing, and refuse them or
    /// print warnings (`step_protocol.md` § Check).
    #[arg(long)]
    check: bool,
}

#[derive(Subcommand)]
enum Cmd {
    /// Be a step: perform `<function>` for a group of `<type>`, writing the
    /// tree the step's id names. A config entry's `command` says this; the
    /// runner sets the id (`DATALIB_DAG_STEP`) and the params
    /// (`DATALIB_DAG_PARAMS`, JSON).
    Run(Run),
    /// How to set Datalib up from a shell: the steps, the source types,
    /// the step functions, and the docs whole (`help agent`, and `help
    /// docs` for the rest).
    Help {
        /// A doc (`agent`, `docs` lists the others), a source type
        /// (`slack`) and optionally one of its methods (`slack api`), a
        /// function (`embed`) or one of these commands (`probe`). None: the
        /// overview.
        topic: Vec<String>,
    },
    /// One source's config stanzas: for each of its ingest methods, the
    /// least a config needs and one that sets every option, with how to
    /// add one to a config, rename its group and wire it into the index.
    /// `--method` prints one method's; `--append` adds the least one to a
    /// config instead.
    Examples {
        /// Source type (`slack`, `email`, …).
        source_type: String,
        /// Add the minimal stanza to this config, above the index groups,
        /// and add its steps to the `inputs` of the index steps that read
        /// them. Refused, writing nothing, when the config already has the
        /// group or would not then check clean. The previous file is kept
        /// as `<file>.<UTC time>.bak`, one per append.
        #[arg(long, value_name = "CONFIG")]
        append: Option<PathBuf>,
        /// Which ingest method's stanzas, for a source with more than one
        /// (`gmail`, `jmap` or `mbox` for email): without --append, print
        /// only that method's; with it, append that method's minimal one.
        #[arg(long)]
        method: Option<String>,
        /// With --append: the group's id, in place of the type's name. It
        /// is the folder under the data root its data goes in.
        #[arg(long, requires = "append")]
        id: Option<String>,
        /// With --append: add the group and its `ingest` step alone, no
        /// render step, and no grid and search index when the config has
        /// none. Nothing renders or indexes the source; it is read from its
        /// raw store.
        #[arg(long, requires = "append")]
        ingest_only: bool,
    },
    /// Utility (not a pipeline step): ask a provider which account
    /// these credentials reach — and, with `--list`, one list a picker
    /// offers — and print one JSON object on stdout. Progress goes to
    /// stderr while a list pages. The source's ingest params, when it
    /// needs any, are JSON in `DATALIB_DAG_PARAMS`, as a step's are: not
    /// an argument, since params carry tokens and argv is readable by every
    /// user on the machine. Writes nothing and needs no data root.
    Probe {
        /// Source type (`slack`, `claude`, …): the provider to ask.
        source_type: String,
        /// Which live way in to ask through (`gmail` or `jmap` for
        /// email). Needed only when the source has more than one and the
        /// params name none.
        #[arg(long)]
        method: Option<String>,
        /// The list to load as well: `channels`, `conversations`,
        /// `labels`, `mailboxes`, `calendars` or `addressbooks`.
        #[arg(long)]
        list: Option<String>,
    },
    /// Utility (not a pipeline step): put the embedding model and its
    /// image projector in place, sha256-verified — what an `embed` or
    /// `embed_images` step does before it embeds, runnable ahead of time
    /// (an image build, a first-run warmup). Needs no data root.
    PullModels,
    /// Utility (not a pipeline step): embed prompts read from stdin, one
    /// `{"hash", "prompt"}` JSON object a line, and write one
    /// `{"hash", "vector", "cut", "model"}` object a line to stdout, in
    /// order, through the embedder the `embed` step uses; `model` is the
    /// key the inference cache files the vector under. Needs no data root.
    EmbedPrompts {
        /// A model file to load as it is, with no check that it is the
        /// pinned one.
        #[arg(long)]
        model: Option<PathBuf>,
        /// Run on the CPU even where there is a GPU.
        #[arg(long)]
        cpu: bool,
        /// Prompts and tokens per call to the model, as `8:2048`; default
        /// is the device's own.
        #[arg(long, value_parser = parse_batching)]
        batching: Option<datalib_embedder::Batching>,
    },
    /// Utility (not a pipeline step): embed pictures read from stdin, one
    /// `{"hash", "webp"}` JSON object a line, with the pixels the model
    /// reads as a lossless WebP in base64 and their BLAKE3, and write one
    /// `{"hash", "vector", "model"}` object a line to stdout, in order,
    /// through the embedder the `embed_images` step uses. Needs no data
    /// root.
    EmbedPictures {
        /// Run on the CPU even where there is a GPU.
        #[arg(long)]
        cpu: bool,
    },
    /// Utility (not a pipeline step): put the Node runtime for latchkey in
    /// place — the tree beside the binaries when one is shipped, else the
    /// release asset `runtime.manifest` names, fetched sha256-verified
    /// into `$XDG_CACHE_HOME/datalib/runtime` (`~/.cache/datalib/runtime`
    /// by default) — run `node --version` through it and read the
    /// latchkey it holds. What every sync does on its first `latchkey`,
    /// runnable ahead of time. Needs no
    /// data root and no latchkey key. Every install on the machine shares
    /// that cache, which keeps one release's runtime and removes the rest;
    /// to try a release beside another, set `XDG_CACHE_HOME` for it.
    PullRuntime {
        /// Put the runtime here instead of the cache, replacing what is
        /// there: `runtime/` beside the binaries, or one level up, is
        /// where they look first, whatever `HOME` is. For an install that
        /// runs as another user than the one who installed it.
        #[arg(long)]
        into: Option<PathBuf>,
    },
    /// Utility (not a pipeline step): put the CUDA module in place — the
    /// one in `lib/` beside the binary, else the release asset
    /// `runtime.manifest` names, fetched sha256-verified into
    /// `$XDG_CACHE_HOME/datalib/cuda` (`~/.cache/datalib/cuda` by default)
    /// — and say where it is and whether this machine has the NVIDIA
    /// driver to run it. What an `embed` on a machine with an NVIDIA GPU
    /// does first, runnable ahead of time, and here even without the
    /// driver, for which an embed never fetches. x86_64 gnu Linux only.
    /// Needs no data root.
    PullCuda,
    /// Utility (not a pipeline step): rewrite a config file in the order
    /// data flows — each step below the steps it reads, each group's
    /// entries together — moving an entry only when it has to, and
    /// its comments with it. The previous text is kept as
    /// `<file>.<UTC time>.bak`.
    /// Needs no data root.
    TopoSortConfig {
        /// The config file: `<data root>/config.toml`.
        path: PathBuf,
        /// Only say whether it is in order: exit 1 if not, and write nothing.
        #[arg(long)]
        check: bool,
    },
    /// Utility (not a pipeline step): each document's markdown as its
    /// source's render store spells it, the text the viewer shows. With
    /// `--out`, one file per document at `<out>/<source>/<id>.md`, for an
    /// export or another tool; without, printed: one document's text alone,
    /// or each as `=== <source> <id>` and its text. Reads the render stores
    /// and writes nothing under the data root.
    Markdown {
        /// The data root.
        data_root: PathBuf,
        /// Only this source (its group id).
        #[arg(long)]
        source: Option<String>,
        /// Only this document (its id).
        #[arg(long)]
        document: Option<String>,
        /// Read the source's render store as it was at this commit.
        #[arg(long, requires = "source")]
        at: Option<String>,
        /// The folder to write the documents into.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Utility (not a pipeline step): print what the search index draws
    /// of each document, by the call the keyword and embed passes make:
    /// for each, `=== <source> <id> <title>`, then each piece as `---
    /// <item>` and its text. Reads the render stores and writes nothing.
    IndexText {
        /// The data root.
        data_root: PathBuf,
        /// Only this source (its group id).
        #[arg(long)]
        source: Option<String>,
        /// Only this document (its id), with --source.
        #[arg(long, requires = "source")]
        document: Option<String>,
        /// Read the source's render store as it was at this commit, to see
        /// what a sync changed: draw it at two commits and diff them.
        #[arg(long, requires = "source")]
        at: Option<String>,
        /// Print the chunks as they are embedded, each `--- chunk <n>
        /// <hash>` and its prompt, instead of the pieces.
        #[arg(long)]
        chunks: bool,
        /// Print each document as one line of JSON (`source_id`,
        /// `document_uuid`, `title`, `context`, `sections`), for a program:
        /// a document may hold lines that read like the headers above.
        #[arg(long, conflicts_with = "chunks")]
        json: bool,
    },
    /// Dev utility (not a pipeline step): build HTTP playback fixtures
    /// for one source from a raw fixture tree (`--params-file` naming a
    /// `{"fixture_path": …}`), for later replay via `--playback-root`.
    Synthesize {
        /// Source type, as a group's `type` would name it.
        source_type: String,
        /// Group id (the `<group>/…` directory prefix). Explicit
        /// here — a dev invocation has no step id to take it from.
        #[arg(long)]
        name: String,
        /// Output directory for the playback fixture tree.
        #[arg(long)]
        out: PathBuf,
        /// A JSON file naming the raw fixture tree, `{"fixture_path": …}`.
        #[arg(long = "params-file")]
        params_file: Option<PathBuf>,
    },
}

fn asked_to_stop(stop: &datalib_etl::stop::StopFlag) -> bool {
    stop.requested() && stop.gave_up().is_none()
}

/// What a step that did not finish reports: the version its store is
/// at. Nothing for a command that is not a step.
async fn published_claims(env: Option<&StepEnv>, data_root: &Path) -> Vec<events::OutputClaim> {
    match env {
        Some(env) => published::claims(env, data_root).await,
        None => Vec::new(),
    }
}

/// The seconds `DATALIB_STEP_CHECKPOINT_CADENCE` holds; `None` for
/// anything this build cannot read.
fn decode_cadence(raw: &str) -> Option<f64> {
    let secs: f64 = raw.trim().parse().ok()?;
    (secs.is_finite() && secs >= 0.0).then_some(secs)
}

/// The cadence the config asked for, as the `etl` type.
///
/// `None` on anything unreadable rather than a failure: a malformed value
/// from a newer config should not take the run down, and the step's own
/// default is a safe answer. It is logged, though — a fallback that fires
/// silently is the kind this repo has been burned by.
fn checkpoint_cadence() -> Option<datalib_etl::checkpointer::Cadence> {
    let raw = std::env::var(CHECKPOINT_CADENCE_ENV).ok()?;
    match decode_cadence(&raw) {
        Some(secs) => Some(datalib_etl::checkpointer::Cadence {
            at_most_every: std::time::Duration::from_secs_f64(secs),
        }),
        None => {
            tracing::warn!(
                raw = %raw,
                "{CHECKPOINT_CADENCE_ENV} is not a readable cadence; using the default"
            );
            None
        }
    }
}

/// How long a step may keep running after SIGINT before it is exited
/// without its final commit. Inside the runner's 15s (`CANCEL_GRACE`),
/// with room for the commit itself.
const INTERRUPT_GRACE: std::time::Duration = std::time::Duration::from_secs(10);

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    match &cli.cmd {
        Cmd::Help { topic } => std::process::exit(print_help(topic)),
        Cmd::Markdown {
            data_root,
            source,
            document,
            at,
            out,
        } => std::process::exit(markdown::run_cli(
            data_root,
            &markdown::Ask {
                source: source.as_deref(),
                document: document.as_deref(),
                at: at.as_deref(),
                out: out.as_deref(),
            },
        )),
        Cmd::IndexText {
            data_root,
            source,
            document,
            at,
            chunks,
            json,
        } => std::process::exit(index_text::run_cli(
            data_root,
            &index_text::Ask {
                source: source.as_deref(),
                document: document.as_deref(),
                at: at.as_deref(),
                chunks: *chunks,
                json: *json,
            },
        )),
        Cmd::Examples {
            source_type,
            append: Some(config),
            method,
            id,
            ingest_only,
        } => std::process::exit(append::run_cli(
            source_type,
            config,
            method.as_deref(),
            id.as_deref(),
            *ingest_only,
        )),
        Cmd::Examples {
            source_type,
            method,
            ..
        } => std::process::exit(print_page(help::examples_page(
            source_type,
            method.as_deref(),
        ))),
        _ => {}
    }
    // A probe run by hand says on stderr only what went wrong; the
    // step's own default keeps everything, for the runner to store.
    let mut obs = cli.obs.clone();
    if matches!(cli.cmd, Cmd::Probe { .. }) {
        obs.log_level.get_or_insert_with(|| "warn".to_string());
    }
    let _obs_guard = datalib_obs::init(&obs, "datalib-step").ok();
    datalib_sql_work::install();
    // Before the first `latchkey` spawn, wherever it comes
    // from: a release tarball without `runtime/` beside its binaries
    // fetches the one its manifest names, once per machine.
    datalib_fetch::enable_runtime_fetch();
    // And before the first embed: a gnu x86_64 tarball has no CUDA module
    // beside its binaries, and fetches the one its manifest names where
    // there is an NVIDIA driver.
    datalib_fetch::enable_cuda_fetch();
    datalib_embedder::look_for_cuda_module(datalib_runtime::cuda_module::find);

    // `probe` is answered before any of the step machinery below: it
    // owns no tree, claims no outputs and must leave stdout holding
    // exactly one JSON object, so an `outcome` event line after it
    // would corrupt the only thing its caller reads.
    if let Cmd::Probe {
        source_type,
        method,
        list,
    } = &cli.cmd
    {
        probe::run_cli(source_type, method.as_deref(), list.as_deref()).await;
    }
    // `pull-models` likewise: nothing here is a step.
    if let Cmd::PullModels = &cli.cmd {
        let dir = match datalib_embedding_models::models_dir() {
            Ok(dir) => dir,
            Err(e) => {
                datalib_obs::status_line!("error: {e:#}");
                std::process::exit(1);
            }
        };
        // Off the async runtime: the fetch is blocking I/O, and reqwest's
        // blocking client refuses to be dropped on a runtime thread.
        let ensure = {
            let dir = dir.clone();
            tokio::task::spawn_blocking(move || {
                datalib_embedding_models::ensure_models(
                    datalib_embedding_models::HUGGINGFACE,
                    &dir,
                    datalib_runtime::models::PINNED_MODELS,
                    datalib_embedding_models::Fetch::from_env(),
                )
            })
            .await
            .expect("pull-models task panicked")
        };
        match ensure {
            Ok(outcomes) => {
                for (model, outcome) in datalib_runtime::models::PINNED_MODELS.iter().zip(&outcomes)
                {
                    datalib_obs::status_line!(
                        "{:?}: {}",
                        outcome,
                        dir.join(model.relative_path()).display()
                    );
                }
                let all_present = outcomes
                    .iter()
                    .all(|o| *o != datalib_embedding_models::Outcome::Missing);
                std::process::exit(if all_present { 0 } else { 1 });
            }
            Err(e) => {
                datalib_obs::status_line!("error: {e:#}");
                std::process::exit(1);
            }
        }
    }
    // `embed-prompts` likewise; its stdout holds only vectors.
    if let Cmd::EmbedPrompts {
        model,
        cpu,
        batching,
    } = &cli.cmd
    {
        let (model, cpu, batching) = (model.clone(), *cpu, *batching);
        let embedded = tokio::task::spawn_blocking(move || embed_prompts_cli(model, cpu, batching))
            .await
            .expect("embed-prompts task panicked");
        match embedded {
            Ok(n) => {
                datalib_obs::status_line!("embedded {n} prompts");
                std::process::exit(0);
            }
            Err(e) => {
                datalib_obs::status_line!("error: {e:#}");
                std::process::exit(1);
            }
        }
    }
    if let Cmd::EmbedPictures { cpu } = cli.cmd {
        let embedded = tokio::task::spawn_blocking(move || embed_pictures_cli(cpu))
            .await
            .expect("embed-pictures task panicked");
        match embedded {
            Ok(n) => {
                datalib_obs::status_line!("embedded {n} pictures");
                std::process::exit(0);
            }
            Err(e) => {
                datalib_obs::status_line!("error: {e:#}");
                std::process::exit(1);
            }
        }
    }
    // `pull-runtime` likewise. Off the async runtime for the same
    // reason as `pull-models`.
    if let Cmd::PullRuntime { into } = &cli.cmd {
        let into = into.clone();
        let out = tokio::task::spawn_blocking(move || pull_runtime(into.as_deref()))
            .await
            .expect("pull-runtime task panicked");
        match out {
            Ok(report) => {
                datalib_obs::status_line!("{report}");
                std::process::exit(0);
            }
            Err(e) => {
                datalib_obs::status_line!("error: {e:#}");
                std::process::exit(1);
            }
        }
    }
    if let Cmd::PullCuda = &cli.cmd {
        let out = tokio::task::spawn_blocking(pull_cuda)
            .await
            .expect("pull-cuda task panicked");
        match out {
            Ok(report) => {
                datalib_obs::status_line!("{report}");
                std::process::exit(0);
            }
            Err(e) => {
                datalib_obs::status_line!("error: {e:#}");
                std::process::exit(1);
            }
        }
    }
    // `topo-sort-config` likewise: it reads and writes one file.
    if let Cmd::TopoSortConfig { path, check } = &cli.cmd {
        std::process::exit(topo_sort_config::run_cli(path, *check));
    }

    let step_id = std::env::var(DATALIB_DAG_STEP).unwrap_or_else(|_| "step".to_string());
    let data_root = std::env::var_os(DATALIB_DAG_DATA_ROOT)
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .expect("no data root: set DATALIB_DAG_DATA_ROOT or run inside one");
    let emitter = Emitter::new(step_id);
    // The step's own commit, before anything else it says, so the run
    // store files every line of this process against the right source.
    emitter.declare_version();
    // A store's migration rung can run for many minutes; whatever verb
    // opened the store, the step's row says which rung and statement.
    let rung_progress = emitter.progress();
    datalib_store_meta::ladder::report_to(move |msg| rung_progress.set_message(msg));
    // Read before anything runs, so a failed step can still say what it
    // published; an env that does not parse fails the step below.
    let step_env = match &cli.cmd {
        Cmd::Run(run) => Some(StepEnv::from_env(&run.args)),
        _ => None,
    };
    let known_env = step_env.as_ref().and_then(|e| e.as_ref().ok()).cloned();

    // SIGINT (terminal Ctrl-C, or forwarded by the runner on cancel) or
    // SIGTERM (a process manager stopping a step run by hand, as
    // `datalib-pipeline` and `datalib-http` take it too): raise the stop flag and let the step end at a boundary of its own
    // choosing — a fetch loop stops taking units, the seal path seals at
    // the next consistent point, `finish` commits — then report
    // `cancelled`. Nothing is committed *from here*: a commit made by a
    // signal handler publishes whatever is half-written. A step that has
    // not ended by the grace is exited anyway; the runner kills what is
    // left at `CANCEL_GRACE` (15s), so this stays inside that.
    let stop = datalib_etl::stop::StopFlag::new();
    let sig_stop = stop.clone();
    let sig_emitter = emitter.clone();
    // On Windows, Ctrl-Break stands in for SIGTERM.
    #[cfg(unix)]
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("install the SIGTERM handler");
    #[cfg(windows)]
    let mut sigterm = tokio::signal::windows::ctrl_break().expect("install the Ctrl-Break handler");
    tokio::spawn(async move {
        let asked = tokio::select! {
            r = tokio::signal::ctrl_c() => r.is_ok(),
            _ = sigterm.recv() => true,
        };
        if asked {
            sig_stop.request();
            tracing::info!("interrupted; stopping at the next consistent point");
            tokio::time::sleep(INTERRUPT_GRACE).await;
            tracing::warn!(
                "still running {}s after the interrupt; exiting without a final commit",
                INTERRUPT_GRACE.as_secs()
            );
            sig_emitter.outcome(&[], Some(FailureKind::Cancelled));
            std::process::exit(130);
        }
    });

    // The runner holds the other end of stdin. A runner that dies
    // without running any code of its own — SIGKILL, an abort, the OOM
    // killer — signals nothing, and nothing else ever signals a step, so
    // the step notices the pipe close itself and raises the SIGINT the
    // runner would have sent. Installed after the handler above, which
    // is what then seals and exits.
    if let Err(e) = datalib_parent_watch::exit_with_parent(interrupt_own_group) {
        datalib_obs::status_line!("error: {e}");
        std::process::exit(2);
    }

    let now = cli
        .now
        .clone()
        .or_else(|| std::env::var(DATALIB_DAG_NOW).ok())
        .unwrap_or_else(|| datalib_time::IsoOffsetTimestamp::now_local().to_rfc3339_secs());
    // Every stamp a step writes is split off this one string, so a
    // shape it cannot split is refused here rather than stored as-is.
    if let Err(e) = datalib_time::validate_iso_offset(&now) {
        datalib_obs::status_line!(
            "--now / ${DATALIB_DAG_NOW} must be RFC 3339 with an offset: {e}"
        );
        std::process::exit(2);
    }
    let control = datalib_etl::control::DownloadControl {
        checkpoint_cadence: checkpoint_cadence(),
        stop: stop.clone(),
    };

    let result = {
        // Dropped on a panic's unwind too, so a step that dies still says
        // what it recorded.
        let _log = LogRecordedProblems;
        run(cli, step_env, &data_root, &now, &control, &emitter).await
    };
    report_statements(&emitter);
    match result {
        // A run that ended because it was asked to is not a success, even
        // though it committed: it did not finish, and saying so is how the
        // runner knows not to mark it done. What it committed stands, and
        // the version it reports is how that reaches its consumers. A
        // download that stopped itself is not this: it ends `incomplete`.
        Ok(outputs) if asked_to_stop(&stop) => {
            emitter.outcome(&outputs, Some(FailureKind::Cancelled));
            std::process::exit(130);
        }
        // Likewise an error after the stop: the transport refuses new
        // requests once the flag is up, so a phase that does not read the
        // flag ends with `Interrupted`. That is the stop, not a failure.
        Err(e) if asked_to_stop(&stop) => {
            tracing::info!("stopped: {e:#}");
            emitter.outcome(
                &published_claims(known_env.as_ref(), &data_root).await,
                Some(FailureKind::Cancelled),
            );
            std::process::exit(130);
        }
        Ok(outputs) => {
            emitter.outcome(&outputs, None);
            exit_watchdog::arm(exit_watchdog::GRACE);
        }
        Err(e) => {
            let kind = hints::classify(&e);
            // A failed-but-incremental step may still have committed
            // partial output, and reports what it published.
            emitter.outcome(
                &published_claims(known_env.as_ref(), &data_root).await,
                Some(kind),
            );
            // `tracing::error!` alone, never a `status_line!` beside it.
            // Both land on the same stderr, so a second copy is a second
            // row in the run store -- one with no `target`, because a
            // line that is not a tracing envelope is filed as plain text
            // -- and a second copy of every cause in the step's error
            // message, which the runner builds from those same lines.
            // The fmt layer writes through indicatif, so the progress
            // bars are already suspended across the write.
            for (i, cause) in e.chain().enumerate() {
                let prefix = if i == 0 { "error" } else { "caused by" };
                tracing::error!("{prefix}: {cause}");
            }
            std::process::exit(1);
        }
    }
}

/// The fix-it hint for a failed step, with the source's page's sign-in
/// commands, which only this crate can read.
fn emit_hint_on_failure(
    emitter: &Emitter,
    source_type: source_type::SourceType,
    res: &Result<Vec<events::OutputClaim>>,
) {
    if res.is_err() {
        let sign_in = datalib_agent_docs::sources::sign_in(source_type.as_str());
        hints::emit_hint_on_failure(emitter, source_type, &sign_in, res);
    }
}

/// What every SQL statement this step ran did, by the name it carries, as
/// the step's metrics (`datalib_metrics::SQL_RUNS` and its kin).
fn report_statements(emitter: &Emitter) {
    let progress = emitter.progress();
    for s in datalib_sql_work::series(&datalib_sql_work::totals()) {
        let labels: Vec<(&str, &str)> = s.labels.iter().map(|(k, v)| (*k, v.as_str())).collect();
        progress.metric(s.name, &labels, s.value as i64);
    }
}

/// Every problem this step stored, logged once at its end at the row's
/// severity (`datalib_problems::log_recorded`).
struct LogRecordedProblems;

impl Drop for LogRecordedProblems {
    fn drop(&mut self) {
        datalib_schema::problems::log_recorded();
        datalib_etl_web::outbound::say_totals();
    }
}

async fn run(
    cli: Cli,
    step_env: Option<Result<StepEnv>>,
    data_root: &Path,
    now: &str,
    control: &datalib_etl::control::DownloadControl,
    emitter: &Emitter,
) -> Result<Vec<events::OutputClaim>> {
    match cli.cmd {
        Cmd::Synthesize {
            source_type,
            name,
            out,
            params_file,
        } => {
            let params = source::read_params(params_file.as_deref())?;
            synth::run(&source_type, &name, &params, data_root, &out, emitter)
        }
        // Handled in `main` before the step machinery starts; see
        // there for why it cannot come through the outcome path.
        Cmd::Probe { .. } => unreachable!("probe is answered in main"),
        Cmd::Help { .. } => unreachable!("help is answered in main"),
        Cmd::IndexText { .. } => unreachable!("index-text is answered in main"),
        Cmd::Markdown { .. } => unreachable!("markdown is answered in main"),
        Cmd::Examples { .. } => unreachable!("examples is answered in main"),
        Cmd::PullModels => unreachable!("pull-models is answered in main"),
        Cmd::EmbedPrompts { .. } => unreachable!("embed-prompts is answered in main"),
        Cmd::EmbedPictures { .. } => unreachable!("embed-pictures is answered in main"),
        Cmd::PullRuntime { .. } => unreachable!("pull-runtime is answered in main"),
        Cmd::PullCuda => unreachable!("pull-cuda is answered in main"),
        Cmd::TopoSortConfig { .. } => {
            unreachable!("topo-sort-config is answered in main")
        }
        Cmd::Run(run) => {
            let env = step_env.expect("`run` reads its step env in main")?;
            datalib_schema::problems::set_step_source(&env.group);
            if run.reset {
                return reset::run(&env, data_root, emitter).await;
            }
            if run.prepare {
                return prepare::run(&env, data_root, emitter).await;
            }
            if run.compact {
                return compact::run(&env, data_root, compact::Verb::Compact, emitter).await;
            }
            if run.collect {
                return compact::run(&env, data_root, compact::Verb::Collect, emitter).await;
            }
            if run.check {
                let params = source::params_from_env()?;
                let warnings = check::check(&env, params, data_root).map_err(anyhow::Error::msg)?;
                emitter.warnings(warnings);
                return Ok(Vec::new());
            }
            let params = source::params_from_env()?;
            run_function(
                env,
                run.playback_root,
                params,
                data_root,
                now,
                control,
                emitter,
            )
            .await
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_function(
    env: StepEnv,
    playback_root: Option<PathBuf>,
    params: serde_json::Value,
    data_root: &Path,
    now: &str,
    control: &datalib_etl::control::DownloadControl,
    emitter: &Emitter,
) -> Result<Vec<events::OutputClaim>> {
    match env.function {
        Function::Ingest => {
            if let Some(pb) = playback_root {
                let pb = pb.canonicalize().context("playback root")?;
                std::env::set_var(datalib_etl_web::playback::PLAYBACK_ENV, pb);
            }
            let planned = dispatch::plan(
                env.source_type()?,
                planned_source::Phase::Ingest,
                &env.group,
                data_root.join(&env.step),
                params,
            )?;
            let res = ingest::run(&planned, data_root, &env.step, now, control, emitter).await;
            emit_hint_on_failure(emitter, planned.source_type, &res);
            res
        }
        Function::RenderMarkdown if env.is_diff_group() => {
            let raw_rel = env.raw_store_rel()?;
            let (pair, params) = render_diff::split_params(params)?;
            let source_type = env.diff_source_type()?;
            let pinned = prepare::pinned_raw(
                &data_root.join(&raw_rel),
                source_type,
                &pair.from,
                &pair.to,
                &data_root.join(&env.step),
            )
            .await?;
            let pair = pair.reading_at(pinned.from.clone(), pinned.to.clone());
            let planned = dispatch::plan(
                source_type,
                planned_source::Phase::Render,
                &env.group,
                pinned.tree.clone(),
                params,
            )?;
            let res =
                render_diff::run(planned, &env, data_root, now, emitter, control, &pair).await;
            drop(pinned);
            res
        }
        Function::RenderMarkdown => {
            let raw_rel = env.raw_store_rel()?;
            let planned = dispatch::plan(
                env.source_type()?,
                planned_source::Phase::Render,
                &env.group,
                data_root.join(&raw_rel),
                params,
            )?;
            let source_type = planned.source_type;
            let raw_db = datalib_etl::doltlite_raw::db_path_for(&planned.raw_path);
            let res = async {
                prepare::require_raw_shape(&raw_db, source_type.as_str()).await?;
                render::run(planned, &env, &raw_rel, data_root, now, emitter, control).await
            }
            .await;
            emit_hint_on_failure(emitter, source_type, &res);
            res
        }
        Function::UnifiedGridAndSearchIndex => {
            writes_the_index_tree(&env, &unified_grid_and_search_index::out_rel())?;
            let params = unified_grid_and_search_index::Params::from_json(params)?;
            unified_grid_and_search_index::run(
                data_root,
                &env,
                &params,
                Some(now),
                emitter,
                &control.stop,
            )
            .await
        }
        Function::Embed => {
            index_steps::run_embed(data_root, &env, params, emitter, &control.stop).await
        }
        Function::EmbedImages => {
            datalib_step_lib::embed_images::run(data_root, &env, params, emitter, &control.stop)
                .await
        }
        Function::EmbeddingMap => {
            writes_the_index_tree(&env, &embedding_map::out_rel())?;
            embedding_map::run(data_root, now, emitter).await
        }
        Function::RenderTimeSeries => time_series::run_render(&env, data_root, now, emitter).await,
        Function::RenderOccurrences => {
            occurrences::run(&env, data_root, now, params, emitter).await
        }
        Function::TimeSeriesIndex => {
            anyhow::ensure!(
                env.step == time_series::index_rel(),
                "`time_series_index` writes {:?} and nothing else, but this step's id is {:?}: \
                 declare it under the `{}` group",
                time_series::index_rel(),
                env.step,
                datalib_core::layout::UNIFIED_TIME_SERIES_INDEX_DIR
            );
            time_series::run_index(&env, data_root, emitter).await
        }
    }
}

/// Put the runtime in place — resolving latchkey fetches it on a miss,
/// now that the fetcher is enabled, or `into` names where — then run
/// `node --version` through it, so the report names the tree that will
/// serve the next sync and proves its Node starts, and read the latchkey
/// it holds. The .app's post-bundle check (`datalib/tauri/check-app.sh`)
/// runs this.
fn pull_runtime(into: Option<&Path>) -> Result<String> {
    use datalib_runtime::node_runtime as nr;
    let root = match into {
        Some(dir) => install_runtime(dir)?,
        None => {
            nr::latchkey_command()?;
            nr::runtime_root().context("no runtime root after a successful resolution")?
        }
    };
    let node = nr::node_in(&root).with_context(|| format!("{} holds no node", root.display()))?;
    let node = version_through_runtime(node)?;
    let latchkey = latchkey_version(&root)?;
    Ok(format!(
        "runtime: {}\nnode --version: {node}\nlatchkey: {latchkey}",
        root.display()
    ))
}

/// The CUDA module in place, as an embed on a machine with a driver finds
/// it, but whether or not this one has the driver. Not loaded: without
/// the driver and cuBLAS it cannot be.
fn pull_cuda() -> Result<String> {
    use datalib_runtime::cuda_module::{find, DRIVER_LIBRARY};
    let module = find(|_| true).map_err(anyhow::Error::msg)?;
    let driver = if datalib_embedder::can_load(DRIVER_LIBRARY) {
        "present"
    } else {
        "absent: an embed here runs on the CPU"
    };
    Ok(format!(
        "cuda module: {}
NVIDIA driver ({DRIVER_LIBRARY}): {driver}",
        module.display()
    ))
}

/// The manifest's runtime at `dir`: fetched into a scratch directory
/// beside it, then renamed over whatever `dir` held, so a reader sees
/// the old tree or the new one and never half of either.
fn install_runtime(dir: &Path) -> Result<PathBuf> {
    use datalib_runtime::node_runtime::{manifest, FetchOutcome, MANIFEST_FILE};
    let manifest = manifest().map_err(|e| match e {
        FetchOutcome::BadManifest(e) => anyhow::anyhow!("the runtime manifest is unreadable: {e}"),
        _ => anyhow::anyhow!(
            "no `{MANIFEST_FILE}` beside this binary, so nothing says which runtime to fetch"
        ),
    })?;
    let name = dir
        .file_name()
        .with_context(|| format!("{} names no directory", dir.display()))?
        .to_string_lossy();
    let scratch = dir.with_file_name(format!(".{name}.fetch"));
    let fetched = datalib_fetch::runtime::ensure_runtime(manifest, &scratch)?;
    let old = dir.with_file_name(format!(".{name}.old-{}", std::process::id()));
    if dir.exists() {
        std::fs::rename(dir, &old).with_context(|| format!("move {} aside", dir.display()))?;
    }
    std::fs::rename(&fetched, dir)
        .with_context(|| format!("rename {} -> {}", fetched.display(), dir.display()))?;
    for leftover in [&old, &scratch] {
        if leftover.exists() {
            std::fs::remove_dir_all(leftover)
                .with_context(|| format!("remove {}", leftover.display()))?;
        }
    }
    Ok(dir.to_path_buf())
}

/// The latchkey the tree holds, read from its `package.json` rather than
/// by running it: `latchkey --version` looks up its encryption key first,
/// fails where there is no key and no keychain, and on a mac makes one.
fn latchkey_version(root: &Path) -> Result<String> {
    use datalib_runtime::node_runtime as nr;
    let version = nr::LATCHKEY_VERSION;
    let package = root.join("latchkey").join(version);
    anyhow::ensure!(
        package.join(nr::LATCHKEY_ENTRY_REL).is_file(),
        "{} holds no latchkey {version}",
        root.display()
    );
    let manifest = package.join("node_modules/latchkey/package.json");
    let text = std::fs::read_to_string(&manifest)
        .with_context(|| format!("read {}", manifest.display()))?;
    let said: serde_json::Value =
        serde_json::from_str(&text).with_context(|| format!("parse {}", manifest.display()))?;
    let said = said["version"]
        .as_str()
        .with_context(|| format!("{} has no version", manifest.display()))?;
    anyhow::ensure!(
        said == version,
        "{} is latchkey {said}, not the {version} this build pins",
        manifest.display()
    );
    Ok(format!("{said} ({})", package.display()))
}

fn version_through_runtime(mut cmd: std::process::Command) -> Result<String> {
    let out = cmd
        .arg("--version")
        .output()
        .with_context(|| datalib_runtime::node_runtime::display_command(&cmd))?;
    anyhow::ensure!(
        out.status.success(),
        "`{}` failed ({}): {}",
        datalib_runtime::node_runtime::display_command(&cmd),
        out.status,
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

// Links in the docs it prints point at the commit this binary was built
// from, so they show the docs that describe it.
fn print_help(topic: &[String]) -> i32 {
    let mut cmd = Cli::command();
    cmd.build();
    if let [name] = topic {
        if let Some(sub) = cmd.find_subcommand_mut(name) {
            let _ = sub.print_long_help();
            return 0;
        }
    }
    let commands: Vec<String> = cmd
        .get_subcommands()
        .map(|c| c.get_name().to_string())
        .filter(|name| name != "help")
        .collect();
    let git_ref = datalib_runtime::build_id::git_hash().unwrap_or_else(|| "main".to_string());
    print_page(help::page(topic, &commands, &git_ref))
}

#[allow(clippy::disallowed_macros)]
fn print_page(page: Result<String, String>) -> i32 {
    match page {
        Ok(text) => {
            println!("{text}");
            0
        }
        Err(e) => {
            eprintln!("{e}");
            2
        }
    }
}

/// The index steps have one reader each — the `unified_grid_and_search_index` applet
/// — which finds them from the data root alone, so their trees are
/// fixed. A config that files them under another group would have
/// the runner tracking a tree nothing ever writes.
fn writes_the_index_tree(env: &StepEnv, expected: &str) -> Result<()> {
    anyhow::ensure!(
        env.step == expected,
        "`{}` writes {expected:?} and nothing else, but this step's id is {:?}: declare it \
         under the `unified_grid_and_search_index` group",
        env.function,
        env.step
    );
    Ok(())
}

/// Windows: the runner holds each step in a Job Object that ends with it
/// (`datalib_dag::subprocess`), so there is no group to stop, only this
/// process to end.
#[cfg(windows)]
fn interrupt_own_group() {
    datalib_parent_watch::report("the parent is gone; exiting");
    std::process::exit(130);
}

/// SIGINT this process' own group — itself and whatever it spawned,
/// because the runner starts every step as its own group leader, so this
/// reaches a `latchkey curl` the step would otherwise leave behind.
#[cfg(unix)]
fn interrupt_own_group() {
    // `report`, not `eprintln!`: by now stderr is a pipe to the dead
    // runner, and `eprintln!` panics on the failed write — which would
    // leave this process running, one line from the exit that ends it.
    //
    let group_leader = rustix::process::getpgrp() == rustix::process::getpid();
    if !group_leader {
        // Only the runner sets the variable that got us here, and it
        // makes every step a leader. Signalling group 0 from anywhere
        // else would reach an unrelated group — a terminal's, say.
        datalib_parent_watch::report("the runner is gone; exiting");
        std::process::exit(130);
    }
    datalib_parent_watch::report("the runner is gone; stopping this step and what it spawned");
    // A member that has already exited is not reported, so ESRCH is benign.
    let _ = rustix::process::kill_current_process_group(rustix::process::Signal::INT);
}

fn parse_batching(s: &str) -> Result<datalib_embedder::Batching, String> {
    let (prompts, tokens) = s.split_once(':').ok_or("PROMPTS:TOKENS, as 8:2048")?;
    Ok(datalib_embedder::Batching {
        prompts: prompts.parse().map_err(|e| format!("prompts: {e}"))?,
        tokens: tokens.parse().map_err(|e| format!("tokens: {e}"))?,
    })
}

fn device(cpu: bool) -> datalib_embedder::Device {
    if cpu {
        datalib_embedder::Device::Cpu
    } else {
        datalib_embedder::Device::Best
    }
}

fn embed_prompts_cli(
    model: Option<PathBuf>,
    cpu: bool,
    batching: Option<datalib_embedder::Batching>,
) -> anyhow::Result<usize> {
    let open = move || {
        // The pinned model is sha256-verified where it is found; a file
        // named by path is hashed here, so its key says what it is.
        let (model, key) = match model {
            Some(file) => {
                let key = embed_prompts::key_of_file(&file)?;
                (file, key)
            }
            None => {
                let dir = datalib_embedding_models::models_dir()?;
                (
                    index_steps::embed_model(&dir)?,
                    datalib_search_index::model_key(),
                )
            }
        };
        let device = device(cpu);
        let batching = batching.unwrap_or_else(|| {
            datalib_embedder::Batching::for_device(&datalib_embedder::device_for(device))
        });
        let e = datalib_embedder::Embedder::open_with(&model, device, 0, batching)?;
        let b = e.batching();
        datalib_obs::status_line!(
            "embedding on {} ({}), {} prompts / {} tokens per call",
            e.device(),
            datalib_embedder::cuda_module_report().unwrap_or("no CUDA module looked for"),
            b.prompts,
            b.tokens
        );
        Ok(embed_prompts::Loaded {
            embedder: e,
            model: key,
        })
    };
    let stdin = std::io::stdin().lock();
    let stdout = std::io::stdout().lock();
    embed_prompts::run(stdin, stdout, open)
}

fn embed_pictures_cli(cpu: bool) -> anyhow::Result<usize> {
    let open = || {
        let dir = datalib_embedding_models::models_dir()?;
        let paths = datalib_embedding_models::find(&dir, &embed_images::IMAGE_MODELS)?;
        let embedder = embed_images::open_embedder(&paths[0], &paths[1], device(cpu))?;
        datalib_obs::status_line!(
            "embedding on {} ({})",
            embedder.device(),
            datalib_embedder::cuda_module_report().unwrap_or("no CUDA module looked for"),
        );
        Ok(embed_prompts::Loaded {
            embedder,
            model: datalib_search_index::image_key(),
        })
    };
    let stdin = std::io::stdin().lock();
    let stdout = std::io::stdout().lock();
    embed_pictures::run(stdin, stdout, open)
}

#[cfg(test)]
mod cli_tests {
    use clap::{CommandFactory, Parser};

    /// What the runner sends: the command's words, then a verb.
    #[test]
    fn a_step_command_with_a_verb_parses() {
        let cli = super::Cli::try_parse_from([
            "datalib-step",
            "run",
            "render_markdown",
            "diff",
            "--source-type",
            "slack",
            "--prepare",
        ])
        .unwrap();
        let super::Cmd::Run(run) = cli.cmd else {
            panic!("not run")
        };
        assert_eq!(run.args.function, "render_markdown");
        assert_eq!(run.args.group_type.as_deref(), Some("diff"));
        assert_eq!(run.args.source_type.as_deref(), Some("slack"));
        assert!(run.prepare && !run.reset);
        let cli = super::Cli::try_parse_from([
            "datalib-step",
            "run",
            "unified_grid_and_search_index",
            "--reset",
        ])
        .unwrap();
        let super::Cmd::Run(run) = cli.cmd else {
            panic!("not run")
        };
        assert!(run.reset && run.args.group_type.is_none());
        // The retired spellings are refused, not taken for something else.
        assert!(
            super::Cli::try_parse_from(["datalib-step", "run", "ingest", "--migrate"]).is_err()
        );
        assert!(super::Cli::try_parse_from(["datalib-step"]).is_err());
    }

    #[test]
    fn a_checkpoint_cadence_is_read_or_left_to_the_default() {
        assert_eq!(super::decode_cadence("15.5"), Some(15.5));
        for bad in ["", "fifteen", "-1", "nan", "inf", "2,15"] {
            assert_eq!(super::decode_cadence(bad), None, "{bad:?} must not parse");
        }
    }

    #[test]
    fn the_help_examples_parse() {
        super::Cli::command().debug_assert();
        datalib_cli_help::assert_examples_parse(super::Cli::command(), super::EXAMPLES);
    }

    #[test]
    fn version_flag_prints_the_workspace_version() {
        datalib_cli_help::assert_version_flag_prints(
            super::Cli::command(),
            datalib_runtime::build_id::DATALIB_VERSION,
        );
    }
}
