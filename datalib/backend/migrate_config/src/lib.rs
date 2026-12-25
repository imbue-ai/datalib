//! `datalib-migrate-config` — rewrite a `config.toml` from a shape nothing
//! writes any more into the one the wizard writes.
//!
//! The runner refuses a retired shape, naming this tool, and the editor
//! cannot change it; the rewrite has to live somewhere, and this is that
//! somewhere. Its rewrites run in order, each from the shape before it,
//! so a config in any earlier shape comes out in the current one; a new
//! shape change adds a rewrite to the list below. Nothing pre-TOML is convertible any more: a root that still has a
//! `config.yaml` is set up again from the app.
//!
//! The rewrites, in the order they run:
//!
//! 1. `convert.rs`, whose header has the details: the `datalib-step
//!    download <type>` command lines, the `_api` / `_backup` type words,
//!    and the `sync` / `common.input_path` / `common.raw_path` params.
//! 2. `lowercase_ids.rs`: every id that names a folder becomes lower
//!    case.
//! 3. `qmd_steps.rs`: the `qmd_index` fan-in becomes `qmd_aggregator`,
//!    downstream of each source's own qmd steps.
//! 4. `index_name.rs`: the `unified_index` or `unified_document_index`
//!    group, its steps and its applet become
//!    `unified_grid_and_search_index`.
//! 5. `time_series_steps.rs`: a source with time series gets its
//!    `render_time_series` step and the config its time-series index.
//! 6. `time_series_embeds.rs`: a time-series source loses its `embed`
//!    step.
//! 7. `step_commands.rs`: a step of Datalib's own names `datalib-step`
//!    as its `command`.
//! 8. `todoist_since.rs`: a Todoist ingest's `completed_since` becomes
//!    `since`.
//! 9. `conversation_settings.rs`: the ChatGPT and Claude ingests' API
//!    settings take the names they share.
//! 10. `keyword_fold.rs` and `aggregator_drop.rs`: the search's own steps
//!     fold into the index step.
//! 11. `index_step_name.rs`: the index step's function, `grid_index`,
//!     becomes `unified_grid_and_search_index`.
//! 12. `input_patterns.rs`: the index steps read every source by
//!     pattern, which finds them by their current functions.
//! 13. `unread_inputs.rs`: the index step stops naming the
//!     `render_time_series` and `render_occurrences` steps it does not
//!     read.
//! 14. `lock_names.rs`: the `qmd_embed` lock is `embedder` and
//!     `qmd_keyword` goes.
//! 15. `explicit_steps.rs`: each step writes its `id`, its whole
//!     `datalib-step run …` command, and the locks and `reads` the runner
//!     used to work out for it, and the file its `[[programs]]`,
//!     `[[locks]]` and `[env]`.
//! 16. `backup_secrets.rs`: a WhatsApp or Signal ingest names the
//!     variable holding its backup secret.
//! 17. `check_verb.rs`: the `datalib-step` entry's `verbs` take `check`.
//! 18. `annotations_applet.rs`: a config with the contacts app or the
//!     grid applet gets the Annotations app, which holds the contacts'
//!     labels and the bookmarks.
//!
//! 19. `step_network.rs` and `applet_network.rs`: a step or an applet that
//!     does not say what it may reach over the network gets `"any"`.
//! 20. `config_entries.rs`: the index step is handed the config's groups
//!     and steps.
//! 21. `perseus_folder.rs`: a folder a Perseus render read becomes its
//!     ingest step's.
//!
//! Every rewrite after `convert.rs` is also one `datalib-http` makes by
//! itself ([`UNATTENDED`]), and every one before `explicit_steps.rs`
//! reads the shape from before it.

pub mod aggregator_drop;
pub mod annotations_applet;
pub mod applet_network;
pub mod backup_secrets;
pub mod check_verb;
pub mod config_entries;
pub mod conversation_settings;
pub mod convert;
pub mod explicit_steps;
pub mod held_network;
pub mod index_name;
pub mod index_step_name;
pub mod input_patterns;
pub mod keyword_fold;
pub mod lock_names;
pub mod lowercase_ids;
pub mod perseus_folder;
pub mod qmd_steps;
mod retired;
pub mod step_commands;
pub mod step_network;
pub mod time_series_embeds;
pub mod time_series_steps;
pub mod todoist_since;
pub mod unread_inputs;

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

pub use convert::Retired as LegacyFormat;

/// Which shape this text is in. Not TOML at all, and already current, are
/// both errors rather than silent no-ops: running the tool on the wrong
/// file is the likeliest mistake, and the message should say so.
pub fn detect(text: &str) -> Result<LegacyFormat> {
    if text.trim().is_empty() || !datalib_config::is_toml(text) {
        bail!(
            "this is not a TOML config. Pre-TOML `config.yaml` roots are no longer \
             convertible — set the root up again from the app, then delete the old file."
        );
    }
    if let Some(shape) = convert::retired_shape(text)? {
        return Ok(shape);
    }
    if lowercase_ids::is_retired(text)? {
        return Ok(LegacyFormat::UpperCaseId);
    }
    if qmd_steps::is_retired(text)? {
        return Ok(LegacyFormat::QmdIndex);
    }
    if index_name::is_retired(text)? {
        return Ok(LegacyFormat::UnifiedIndex);
    }
    if time_series_steps::is_retired(text)? {
        return Ok(LegacyFormat::NoTimeSeries);
    }
    if time_series_embeds::is_retired(text)? {
        return Ok(LegacyFormat::TimeSeriesEmbed);
    }
    if step_commands::is_retired(text)? {
        return Ok(LegacyFormat::ImplicitStepCommand);
    }
    if todoist_since::is_retired(text)? {
        return Ok(LegacyFormat::TodoistCompletedSince);
    }
    if conversation_settings::is_retired(text)? {
        return Ok(LegacyFormat::ConversationSettingNames);
    }
    if keyword_fold::is_retired(text)? {
        return Ok(LegacyFormat::KeywordIndexSteps);
    }
    if aggregator_drop::is_retired(text)? {
        return Ok(LegacyFormat::AggregatorStep);
    }
    if index_step_name::is_retired(text)? {
        return Ok(LegacyFormat::GridIndexStep);
    }
    if unread_inputs::is_retired(text)? {
        return Ok(LegacyFormat::UnreadGridInputs);
    }
    if lock_names::is_retired(text)? {
        return Ok(LegacyFormat::SearchLockNames);
    }
    if explicit_steps::is_retired(text)? {
        return Ok(LegacyFormat::InferredByTheRunner);
    }
    if backup_secrets::is_retired(text)? {
        return Ok(LegacyFormat::UnnamedBackupSecret);
    }
    if check_verb::is_retired(text)? {
        return Ok(LegacyFormat::UncheckedParams);
    }
    if step_network::is_retired(text)? {
        return Ok(LegacyFormat::NoStepNetwork);
    }
    if applet_network::is_retired(text)? {
        return Ok(LegacyFormat::NoAppletNetwork);
    }
    if config_entries::is_retired(text)? {
        return Ok(LegacyFormat::NoConfigEntries);
    }
    if perseus_folder::is_retired(text)? {
        return Ok(LegacyFormat::PerseusRenderFolder);
    }
    bail!("this config is already in the current shape — there is nothing to migrate")
}

pub fn convert(text: &str) -> Result<String> {
    let out = match detect(text)? {
        LegacyFormat::UpperCaseId
        | LegacyFormat::QmdIndex
        | LegacyFormat::UnifiedIndex
        | LegacyFormat::NoTimeSeries
        | LegacyFormat::TimeSeriesEmbed
        | LegacyFormat::ImplicitStepCommand
        | LegacyFormat::TodoistCompletedSince
        | LegacyFormat::ConversationSettingNames
        | LegacyFormat::KeywordIndexSteps
        | LegacyFormat::AggregatorStep
        | LegacyFormat::GridIndexStep
        | LegacyFormat::UnreadGridInputs
        | LegacyFormat::SearchLockNames
        | LegacyFormat::InferredByTheRunner
        | LegacyFormat::UnnamedBackupSecret
        | LegacyFormat::UncheckedParams
        | LegacyFormat::NoStepNetwork
        | LegacyFormat::NoAppletNetwork
        | LegacyFormat::NoConfigEntries
        | LegacyFormat::PerseusRenderFolder => text.to_string(),
        _ => convert::rewrite(text)?,
    };
    let out = lowercase_ids::rewrite(&out)?;
    let out = qmd_steps::rewrite(&out)?;
    let out = index_name::rewrite(&out)?;
    let out = if time_series_steps::is_retired(&out)? {
        time_series_steps::rewrite(&out)?
    } else {
        out
    };
    let out = time_series_embeds::rewrite(&out)?;
    let out = step_commands::rewrite(&out)?;
    let out = todoist_since::rewrite(&out)?;
    let out = conversation_settings::rewrite(&out)?;
    let out = keyword_fold::rewrite(&out)?;
    let out = aggregator_drop::rewrite(&out)?;
    let out = index_step_name::rewrite(&out)?;
    let out = input_patterns::rewrite(&out)?;
    let out = unread_inputs::rewrite(&out)?;
    let out = lock_names::rewrite(&out)?;
    let out = if explicit_steps::is_retired(&out)? {
        explicit_steps::rewrite(&out)?
    } else {
        out
    };
    let out = if backup_secrets::is_retired(&out)? {
        backup_secrets::rewrite(&out)?
    } else {
        out
    };
    let out = if check_verb::is_retired(&out)? {
        check_verb::rewrite(&out)?
    } else {
        out
    };
    let out = step_network::rewrite(&out)?;
    let out = applet_network::rewrite(&out)?;
    let out = config_entries::rewrite(&out)?;
    let out = perseus_folder::rewrite(&out)?;
    // The conversion is value-level, so anything the loader would refuse in
    // the result surfaces here rather than on the next run. Report what the
    // runner rejected and let the message speak.
    verify(&out).context("the converted config does not load")?;
    Ok(out)
}

/// The rewrite `datalib-http` makes unattended, to a config that still has
/// a `qmd_index` step, in either earlier shape. `None` when there is
/// nothing to do, including text that is not TOML: the loader reports
/// that. Refused when the result would drop an entry the original ran, or
/// drop more entries than the original, since nobody reviews this rewrite
/// before it lands. Both, because the original already loses its
/// `qmd_index`: a count alone misses a custom step lost in its place, and
/// the lost entries alone miss an added step that does not load.
pub fn upgrade_qmd_steps(text: &str) -> Result<Option<String>> {
    if !qmd_steps::is_retired(text).unwrap_or(false) {
        return Ok(None);
    }
    let out = qmd_steps::rewrite(text)?;
    let gone: Vec<String> = qmd_steps::retired_ids(text)?
        .into_iter()
        .map(|id| format!("step {id}"))
        .collect();
    refuse_a_loss_but(text, &out, |e| e.to_string(), &gone)?;
    Ok(Some(out))
}

/// The rewrite `datalib-http` makes unattended, to a config whose index
/// group still has one of its earlier names. `None` when there is nothing to do.
/// Refused, as [`upgrade_qmd_steps`] is, when the result would not load
/// every entry the original did, each under its new id.
pub fn upgrade_index_name(text: &str) -> Result<Option<String>> {
    if !index_name::is_retired(text).unwrap_or(false) {
        return Ok(None);
    }
    let out = index_name::rewrite(text)?;
    refuse_a_loss(text, &out, |e| {
        let (kind, id) = e.split_once(' ').unwrap_or(("", e));
        match index_name::renamed(id) {
            Some(new) => format!("{kind} {new}"),
            None => e.to_string(),
        }
    })?;
    Ok(Some(out))
}

/// The rewrite `datalib-http` makes unattended, to a config with an id
/// that names a folder and has capitals in it. `None` when there is
/// nothing to do. Refused, as [`upgrade_qmd_steps`] is, when the result
/// would not load every entry the original did, each under its new id.
pub fn upgrade_lowercase_ids(text: &str) -> Result<Option<String>> {
    if !lowercase_ids::is_retired(text).unwrap_or(false) {
        return Ok(None);
    }
    let out = lowercase_ids::rewrite(text)?;
    refuse_a_loss(text, &out, |e| e.to_ascii_lowercase())?;
    Ok(Some(out))
}

/// Give a config's time-series sources their `render_time_series` steps
/// and add the time-series index, when it has none (`time_series_steps.rs`).
pub fn upgrade_time_series_steps(text: &str) -> Result<Option<String>> {
    if !time_series_steps::is_retired(text).unwrap_or(false) {
        return Ok(None);
    }
    let out = time_series_steps::rewrite(text)?;
    refuse_a_loss(text, &out, str::to_string)?;
    Ok(Some(out))
}

/// Take the `embed` step out of every time-series source
/// (`time_series_embeds.rs`). Refused when the result would lose any
/// entry but those steps, or drop more entries than the original.
pub fn upgrade_time_series_embeds(text: &str) -> Result<Option<String>> {
    let Ok(gone) = time_series_embeds::removed(text) else {
        return Ok(None);
    };
    if gone.is_empty() {
        return Ok(None);
    }
    let out = time_series_embeds::rewrite(text)?;
    let gone: Vec<String> = gone.iter().map(|id| format!("step {id}")).collect();
    refuse_a_loss_but(text, &out, str::to_string, &gone)?;
    Ok(Some(out))
}

/// Write `command = "datalib-step"` on every step that leaves it out
/// (`step_commands.rs`). Refused, as [`upgrade_qmd_steps`] is, when the
/// result would not load every entry the original did.
pub fn upgrade_step_commands(text: &str) -> Result<Option<String>> {
    if !step_commands::is_retired(text).unwrap_or(false) {
        return Ok(None);
    }
    let out = step_commands::rewrite(text)?;
    refuse_a_loss(text, &out, str::to_string)?;
    Ok(Some(out))
}

/// Rename a Todoist ingest's `completed_since` to `since`
/// (`todoist_since.rs`). Refused, as [`upgrade_qmd_steps`] is, when the
/// result would not load every entry the original did.
pub fn upgrade_todoist_since(text: &str) -> Result<Option<String>> {
    if !todoist_since::is_retired(text).unwrap_or(false) {
        return Ok(None);
    }
    let out = todoist_since::rewrite(text)?;
    refuse_a_loss(text, &out, str::to_string)?;
    Ok(Some(out))
}

/// Name the default variable in a WhatsApp or Signal ingest that relies
/// on it (`backup_secrets.rs`). Refused, naming the step, when its
/// `backup` table is written inline.
pub fn upgrade_backup_secrets(text: &str) -> Result<Option<String>> {
    if !backup_secrets::is_retired(text).unwrap_or(false) {
        return Ok(None);
    }
    let out = backup_secrets::rewrite(text)?;
    refuse_a_loss(text, &out, str::to_string)?;
    Ok(Some(out))
}

/// Add `check` to `datalib-step`'s verbs (`check_verb.rs`). Refused,
/// naming the program, when its `verbs` spans lines.
/// Add the Annotations app to a config that runs the contacts app or the
/// grid applet: it holds the labels and bookmarks they no longer do
/// (`annotations_applet.rs`).
pub fn upgrade_annotations_applet(text: &str) -> Result<Option<String>> {
    if !annotations_applet::is_retired(text).unwrap_or(false) {
        return Ok(None);
    }
    let out = annotations_applet::rewrite(text)?;
    refuse_a_loss(text, &out, str::to_string)?;
    Ok(Some(out))
}

/// Write `network = "any"` on each step that names no `network`, which
/// is what it reaches without the line (`step_network.rs`). Refused,
/// naming the step, when its `command` spans lines.
pub fn upgrade_step_network(text: &str) -> Result<Option<String>> {
    if !step_network::is_retired(text).unwrap_or(false) {
        return Ok(None);
    }
    let out = step_network::rewrite(text)?;
    refuse_a_loss(text, &out, str::to_string)?;
    Ok(Some(out))
}

/// Give a Perseus source whose render read a folder itself an ingest step
/// that reads it (`perseus_folder.rs`). Refused, with what to write, where
/// it has one already.
pub fn upgrade_perseus_folder(text: &str) -> Result<Option<String>> {
    if !perseus_folder::is_retired(text).unwrap_or(false) {
        return Ok(None);
    }
    let out = perseus_folder::rewrite(text)?;
    refuse_a_loss(text, &out, str::to_string)?;
    Ok(Some(out))
}

/// Hand the index step the config's groups and steps (`config_entries.rs`).
pub fn upgrade_config_entries(text: &str) -> Result<Option<String>> {
    if !config_entries::is_retired(text).unwrap_or(false) {
        return Ok(None);
    }
    let out = config_entries::rewrite(text)?;
    refuse_a_loss(text, &out, str::to_string)?;
    Ok(Some(out))
}

/// Write `network = "any"` on each applet that names no `network`
/// (`applet_network.rs`).
pub fn upgrade_applet_network(text: &str) -> Result<Option<String>> {
    if !applet_network::is_retired(text).unwrap_or(false) {
        return Ok(None);
    }
    let out = applet_network::rewrite(text)?;
    refuse_a_loss(text, &out, str::to_string)?;
    Ok(Some(out))
}

pub fn upgrade_check_verb(text: &str) -> Result<Option<String>> {
    if !check_verb::is_retired(text).unwrap_or(false) {
        return Ok(None);
    }
    let out = check_verb::rewrite(text)?;
    refuse_a_loss(text, &out, str::to_string)?;
    Ok(Some(out))
}

/// Write into the file what the runner used to work out for
/// `datalib-step`'s steps (`explicit_steps.rs`). Refused when the result
/// would lose a group, applet or lock the original loaded, or drop more
/// entries than the original. The runner refuses every step of the
/// original, so its steps cannot be compared; the tests hold the rewrite
/// of every config this repo shipped to the runner it was written for.
pub fn upgrade_explicit_steps(text: &str) -> Result<Option<String>> {
    if !explicit_steps::is_retired(text).unwrap_or(false) {
        return Ok(None);
    }
    let out = explicit_steps::rewrite(text)?;
    refuse_a_loss_between(
        datalib_step_graph::config_check::check_text(text),
        datalib_step_graph::config_check::check_text(&out),
        str::to_string,
        &[],
    )?;
    Ok(Some(out))
}

/// What the loader makes of `text` once [`folded`] and then
/// `explicit_steps.rs` have brought it to the shape the runner reads,
/// which every other rewrite's text is a step or more short of.
pub(crate) fn check_as_current(text: &str) -> datalib_step_graph::config_check::ConfigCheck {
    let folded = folded(text);
    let current = match explicit_steps::is_retired(&folded) {
        Ok(true) => explicit_steps::rewrite(&folded).ok(),
        _ => None,
    };
    datalib_step_graph::config_check::check_text(current.as_deref().unwrap_or(&folded))
}

/// Fold each source's `keyword_index` into `grid_index`
/// (`keyword_fold.rs`). Refused, as [`upgrade_qmd_steps`] is, when the
/// result would not load every entry the original did. The loader refuses
/// a `keyword_index` already, so the steps it takes out were not loaded.
pub fn upgrade_keyword_fold(text: &str) -> Result<Option<String>> {
    if !keyword_fold::is_retired(text).unwrap_or(false) {
        return Ok(None);
    }
    let out = keyword_fold::rewrite(text)?;
    refuse_a_loss(text, &out, str::to_string)?;
    Ok(Some(out))
}

/// Take each `qmd_aggregator` out (`aggregator_drop.rs`). Refused, as
/// [`upgrade_qmd_steps`] is, when the result would not load every entry
/// the original did. The loader refuses the step already.
pub fn upgrade_aggregator_drop(text: &str) -> Result<Option<String>> {
    if !aggregator_drop::is_retired(text).unwrap_or(false) {
        return Ok(None);
    }
    let out = aggregator_drop::rewrite(text)?;
    refuse_a_loss(text, &out, str::to_string)?;
    Ok(Some(out))
}

/// Rename `qmd_embed` to `embedder` and drop `qmd_keyword`, in steps'
/// `locks` and in `[[locks]]` entries (`lock_names.rs`). Refused, as
/// [`upgrade_qmd_steps`] is, when the result would not load every entry
/// the original did.
pub fn upgrade_lock_names(text: &str) -> Result<Option<String>> {
    if !lock_names::is_retired(text).unwrap_or(false) {
        return Ok(None);
    }
    let out = lock_names::rewrite(text)?;
    refuse_a_loss(text, &out, str::to_string)?;
    Ok(Some(out))
}

/// Write a pattern (`*/render_markdown`) in each index step's `inputs`
/// where it names every step of that function (`input_patterns.rs`).
/// Refused, as [`upgrade_qmd_steps`] is, when the result would not load
/// every entry the original did.
pub fn upgrade_input_patterns(text: &str) -> Result<Option<String>> {
    if !input_patterns::is_retired(text).unwrap_or(false) {
        return Ok(None);
    }
    let out = input_patterns::rewrite(text)?;
    refuse_a_loss(text, &out, str::to_string)?;
    Ok(Some(out))
}

/// Take the `render_time_series` and `render_occurrences` inputs out of
/// the index step (`unread_inputs.rs`). Refused, as [`upgrade_qmd_steps`]
/// is, when the result would not load every entry the original did.
pub fn upgrade_unread_inputs(text: &str) -> Result<Option<String>> {
    if !unread_inputs::is_retired(text).unwrap_or(false) {
        return Ok(None);
    }
    let out = unread_inputs::rewrite(text)?;
    refuse_a_loss(text, &out, str::to_string)?;
    Ok(Some(out))
}

/// Give the ChatGPT and Claude ingests' API settings the names they
/// share (`conversation_settings.rs`). Refused, as [`upgrade_qmd_steps`]
/// is, when the result would not load every entry the original did.
pub fn upgrade_conversation_settings(text: &str) -> Result<Option<String>> {
    if !conversation_settings::is_retired(text).unwrap_or(false) {
        return Ok(None);
    }
    let out = conversation_settings::rewrite(text)?;
    refuse_a_loss(text, &out, str::to_string)?;
    Ok(Some(out))
}

/// Give the index step its group's name, `unified_grid_and_search_index`
/// (`index_step_name.rs`). Refused, as [`upgrade_qmd_steps`] is, when the
/// result would not load every entry the original did. The loader refuses
/// a `grid_index` already, so the step it renames was not loaded.
pub fn upgrade_index_step_name(text: &str) -> Result<Option<String>> {
    if !index_step_name::is_retired(text).unwrap_or(false) {
        return Ok(None);
    }
    let out = index_step_name::rewrite(text)?;
    refuse_a_loss(text, &out, str::to_string)?;
    Ok(Some(out))
}

/// Refuse `out` when it loads fewer entries than `text`, or loses one
/// `text` loaded, as `follow` names it after the rewrite.
fn refuse_a_loss(text: &str, out: &str, follow: impl Fn(&str) -> String) -> Result<()> {
    refuse_a_loss_but(text, out, follow, &[])
}

/// `text` as the later rewrites in [`UNATTENDED`] that take out a step the
/// loader refuses leave it: its `keyword_index` steps folded into the
/// index step, its `qmd_aggregator` taken out and its `grid_index`
/// renamed, or as it is where one has nothing to do or refuses. A rewrite
/// of an older shape still writes those steps; whether it loses an entry
/// is judged in the shape the chain ends in.
pub(crate) fn folded(text: &str) -> String {
    let folded = keyword_fold::rewrite(text).unwrap_or_else(|_| text.to_string());
    let folded = aggregator_drop::rewrite(&folded).unwrap_or(folded);
    index_step_name::rewrite(&folded).unwrap_or(folded)
}

/// One rewrite `datalib-http` makes without asking: what the old shape
/// has, for the log, what the rewrite does, and the rewrite.
pub struct Rewrite {
    pub why: &'static str,
    pub what: &'static str,
    pub run: fn(&str) -> Result<Option<String>>,
}

/// Every unattended rewrite, in the order they are made. `datalib-http`
/// runs these on its config, and a config the repo ships or documents is
/// tested to need none of them.
pub const UNATTENDED: [Rewrite; 22] = [
    Rewrite {
        why: "has an id with capitals in it",
        what: "every group, step and applet id, and every function, is lower case, \
               since each names a folder and a Mac's disk ignores letter case",
        run: upgrade_lowercase_ids,
    },
    Rewrite {
        why: "still has a `qmd_index` step",
        what: "`qmd_index` is now `qmd_aggregator`, reading each source's own \
               keyword_index and embed steps",
        run: upgrade_qmd_steps,
    },
    Rewrite {
        why: "still names its index group `unified_index` or `unified_document_index`",
        what: "the index group, its steps and its applet are now \
               `unified_grid_and_search_index`, named for the grid and the search it holds",
        run: upgrade_index_name,
    },
    Rewrite {
        why: "has a source with time series and no time-series index",
        what: "each source with time series has a `render_time_series` step, read by \
               the new `unified_time_series_index` group's `time_series_index`",
        run: upgrade_time_series_steps,
    },
    Rewrite {
        why: "has a time-series source with an `embed` step",
        what: "a time-series source's markdown is summaries of numbers, which its \
               keyword index already finds; its `embed` step is taken out",
        run: upgrade_time_series_embeds,
    },
    Rewrite {
        why: "has a step that does not name its program",
        what: "every step names its program in `command`; Datalib's own steps run \
               `datalib-step`",
        run: upgrade_step_commands,
    },
    Rewrite {
        why: "has a Todoist source whose window is `completed_since`",
        what: "Todoist's window is `since`, which takes the grammar every source's \
               `since` does",
        run: upgrade_todoist_since,
    },
    Rewrite {
        why: "has a ChatGPT or Claude source whose API settings have their old names",
        what: "ChatGPT's `max_pages`, `limit` and `sleep_between` are `max_listing_pages`, \
               `max_conversations_per_run` and `seconds_between_requests`, and Claude's \
               `refresh_most_recent_n_chat_count` is `refetch_newest_conversations`, \
               the names both sources share",
        run: upgrade_conversation_settings,
    },
    Rewrite {
        why: "has a `keyword_index` step",
        what: "`grid_index` puts every source it reads in the keyword search but those its \
               `not_searched` lists, which names each source that had no `keyword_index`; \
               each `embed` and the aggregator read `grid_index` instead",
        run: upgrade_keyword_fold,
    },
    Rewrite {
        why: "has a `qmd_aggregator` step",
        what: "`grid_index` keeps the vector cache to what a chunk names and reports what \
               search holds; the aggregator is taken out, and the embedding map reads every \
               `embed`",
        run: upgrade_aggregator_drop,
    },
    Rewrite {
        why: "has an index step whose function is `grid_index`",
        what: "the index step is `unified_grid_and_search_index`, named for its group and \
               the grid and the search it fills; each input that named it names the new id",
        run: upgrade_index_step_name,
    },
    Rewrite {
        why: "has an index step that names every source's step by id",
        what: "an index step reads every source's step of a function by pattern \
               (`*/render_markdown`), so a source added later is read without editing it",
        run: upgrade_input_patterns,
    },
    Rewrite {
        why: "has an index step that names a time-series or occurrences step",
        what: "the index step no longer names the `render_time_series` and \
               `render_occurrences` steps: their problems are read in their own stores, so \
               the inputs only made it run again after each of them",
        run: upgrade_unread_inputs,
    },
    Rewrite {
        why: "names the `qmd_embed` or `qmd_keyword` lock",
        what: "every embed holds the `embedder` lock, which was `qmd_embed`; \
               `qmd_keyword` is gone, since only the index step writes the grid index's file, \
               and a step that named it holds its default lock",
        run: upgrade_lock_names,
    },
    Rewrite {
        why: "has a step whose program's arguments, locks and reads the runner worked out",
        what: "every step writes its `id` and its whole `datalib-step run …` command, \
               and the locks and `reads` it holds; the runner no longer knows \
               datalib-step's steps from any other program's",
        run: upgrade_explicit_steps,
    },
    Rewrite {
        why: "has a WhatsApp or Signal source whose params name no variable for its backup secret",
        what: "a WhatsApp or Signal source names the variable holding its backup secret, \
               `WHATSAPP_BACKUP_DECRYPTION_KEY` or `SIGNAL_BACKUP_PASSPHRASE`, since a step \
               is handed only the variables its params name",
        run: upgrade_backup_secrets,
    },
    Rewrite {
        why: "has a datalib-step `[[programs]]` entry whose verbs leave out `check`",
        what: "datalib-step takes the `check` verb, so a save and `datalib-pipeline check` \
               ask each of its steps whether a sync would accept its params",
        run: upgrade_check_verb,
    },
    Rewrite {
        why: "has the contacts app or the grid applet, and no Annotations app",
        what: "labels on contacts and senders, and bookmarks, are the Annotations app's, so \
               it is turned on beside the applet that used to hold them",
        run: upgrade_annotations_applet,
    },
    Rewrite {
        why: "has a step that does not say what it may reach over the network",
        what: "every step names its `network`; one that named none gets `\"any\"`, which is \
               what it reached without the line",
        run: upgrade_step_network,
    },
    Rewrite {
        why: "has an applet that does not say what it may reach over the network",
        what: "every applet names its `network`; one that named none gets `\"any\"`, which \
               is what it reached without the line",
        run: upgrade_applet_network,
    },
    Rewrite {
        why: "has an index step that is not handed the config's groups and steps",
        what: "the grid index's step says `config_entries = true`: it is handed the \
               config's groups and steps, gives each a row, and runs again when they change",
        run: upgrade_config_entries,
    },
    Rewrite {
        why: "has a Perseus source whose render reads a folder of files itself",
        what: "a Perseus source's ingest step reads the folder (`fswalk.path`) into a store, \
               like any other source's, and its render reads that",
        run: upgrade_perseus_folder,
    },
];

/// What [`upgrade_unattended`] made of a config.
pub struct Unattended {
    /// The text after every rewrite that applied.
    pub text: String,
    /// The `what` of each rewrite that changed the text.
    pub done: Vec<&'static str>,
    /// The `why` of each rewrite that refused, and its reason. The text
    /// is left as that rewrite found it.
    pub refused: Vec<(&'static str, anyhow::Error)>,
}

/// Run [`UNATTENDED`] over `text`, each on the last one's result.
pub fn upgrade_unattended(text: &str) -> Unattended {
    let mut out = Unattended {
        text: text.to_string(),
        done: Vec::new(),
        refused: Vec::new(),
    };
    for rewrite in &UNATTENDED {
        match (rewrite.run)(&out.text) {
            Ok(Some(next)) => {
                out.text = next;
                out.done.push(rewrite.what);
            }
            Ok(None) => {}
            Err(e) => out.refused.push((rewrite.why, e)),
        }
    }
    out
}

/// [`refuse_a_loss`], for a rewrite whose job is to take out `meant`.
fn refuse_a_loss_but(
    text: &str,
    out: &str,
    follow: impl Fn(&str) -> String,
    meant: &[String],
) -> Result<()> {
    refuse_a_loss_between(check_as_current(text), check_as_current(out), follow, meant)
}

fn refuse_a_loss_between(
    before: datalib_step_graph::config_check::ConfigCheck,
    after: datalib_step_graph::config_check::ConfigCheck,
    follow: impl Fn(&str) -> String,
    meant: &[String],
) -> Result<()> {
    let kept = loaded(&after.cfg);
    let lost: Vec<String> = loaded(&before.cfg)
        .into_iter()
        .map(|e| follow(&e))
        .filter(|e| !kept.contains(e) && !meant.contains(e))
        // A lock `explicit_steps.rs` declares because a step holds it
        // goes with the step that held it.
        .filter(|e| {
            !explicit_steps::RETIRED_DEFAULT_LOCKS
                .iter()
                .any(|(name, _, _)| *e == format!("lock {name}"))
        })
        .collect();
    if !lost.is_empty() || after.dropped() > before.dropped() {
        bail!(
            "the rewritten config would not load every entry the original does{}:\n{}",
            if lost.is_empty() {
                String::new()
            } else {
                format!(" ({})", lost.join(", "))
            },
            after.render(std::path::Path::new(datalib_config::CONFIG_FILE_NAME))
        );
    }
    Ok(())
}

/// Every entry that reached the graph, by kind and id.
fn loaded(cfg: &datalib_config::DagConfig) -> Vec<String> {
    let groups = cfg.groups.iter().map(|g| format!("group {}", g.id));
    let steps = cfg.steps.iter().map(|s| format!("step {}", s.id));
    let applets = cfg.applets.iter().map(|a| format!("applet {}", a.id));
    let locks = cfg.locks.iter().map(|l| format!("lock {}", l.name));
    groups.chain(steps).chain(applets).chain(locks).collect()
}

fn verify(toml_text: &str) -> Result<()> {
    let cfg = datalib_config::parse(toml_text)?;
    let specs = datalib_step_graph::config_check::to_specs(&cfg)?;
    datalib_step_graph::Graph::build(specs)?;
    Ok(())
}

pub fn resolve_input(arg: &Path) -> PathBuf {
    if arg.is_dir() {
        arg.join(datalib_config::CONFIG_FILE_NAME)
    } else {
        arg.to_path_buf()
    }
}

pub fn default_output(input: &Path) -> PathBuf {
    input.with_file_name(datalib_config::CONFIG_FILE_NAME)
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNGROUPED: &str = r#"data_root = "/tmp/dl"

[[steps]]
id = "slack/raw"
name = "Work Slack"
command = "datalib-step download slack_api"
[steps.params.sync]
channels = ["chat-qi"]

[[steps]]
id = "slack/rendered_md"
command = "datalib-step render slack_api"
inputs = ["slack/raw"]

[[steps]]
id = "unified_index/grid"
command = "datalib-step grid_index"
inputs = ["slack/rendered_md"]

[[steps]]
id = "exports/csv"
command = "my-exporter --flag"
inputs = ["slack/rendered_md"]

[[applets]]
id = "unified_index"
command = "datalib-applet unified_index"

[[applets]]
id = "slack_view"
command = "datalib-applet slack"
[applets.params]
tree = "slack/rendered_md"
"#;

    /// The first grouped shape: grouped, but with the function and the
    /// provider still on the command line and the old function names.
    const GROUPED_WITH_COMMANDS: &str = r#"
[[groups]]
id = "slack"
name = "Work Slack"
type = "slack_api"

[[steps]]
group = "slack"
function = "raw"
command = "datalib-step download slack_api"

[[steps]]
group = "slack"
function = "rendered_md"
command = "datalib-step render slack_api"
inputs = ["slack/raw"]

[[groups]]
id = "unified_index"

[[steps]]
group = "unified_index"
function = "grid"
command = "datalib-step grid_index"
inputs = ["slack/rendered_md"]

[[steps]]
group = "unified_index"
function = "qmd"
command = "datalib-step qmd_index"
inputs = ["slack/rendered_md"]

[[applets]]
group = "unified_index"
id = "unified_index"
command = "datalib-applet unified_index"
"#;

    /// The next grouped shape: command-less, but with the type spelled
    /// for the method and the method as a `sync` table or a
    /// `common.input_path`.
    const GROUPED_PRE_METHOD_TABLES: &str = r#"
[[groups]]
id = "slack"
type = "slack_api"

[[steps]]
group = "slack"
function = "ingest"
[steps.params.sync]
channels = ["chat-qi"]

[[steps]]
group = "slack"
function = "render_markdown"
inputs = ["slack/ingest"]

[[groups]]
id = "claude-export"
type = "claude_export"

[[steps]]
group = "claude-export"
function = "ingest"
[steps.params.common]
input_path = "~/claude-export"
raw_path = "/big/disk/claude-export/ingest"
blob_size_limit_bytes = 5000000

[[steps]]
group = "claude-export"
function = "render_markdown"
inputs = ["claude-export/ingest"]
[steps.params.common]
raw_path = "/big/disk/claude-export/ingest"

[[groups]]
id = "mail"
type = "email"

[[steps]]
group = "mail"
function = "ingest"
[steps.params]
only_extract_labels = ["Inbox"]
[steps.params.common]
input_path = "~/Takeout/mail.mbox"
[steps.params.mbox]
display_name = "Me"

[[groups]]
id = "signal"
type = "signal_backup"

[[steps]]
group = "signal"
function = "ingest"
[steps.params.sync]
snapshot_dir = "~/backups/Signal"
aep_env_var = "AEP"

[[groups]]
id = "takeout"
type = "google_takeout"

[[steps]]
group = "takeout"
function = "ingest"
[steps.params.common]
input_path = "~/Takeout"
[steps.params.sync]
google_chat = true

[[groups]]
id = "contacts"
type = "carddav"

[[steps]]
group = "contacts"
function = "ingest"
[steps.params.sync]
server_url = "https://contacts.icloud.com/"

[[groups]]
id = "pdfs"
type = "pdf"

[[steps]]
group = "pdfs"
function = "ingest"
[steps.params]
ignore = ["drafts/**"]
[steps.params.common]
input_path = "~/Documents"

[[groups]]
id = "gmail"
type = "email"

[[steps]]
group = "gmail"
function = "ingest"
[steps.params.gmail_api]
user_id = "me"

[[groups]]
id = "linkedin"
type = "linkedin"

[[steps]]
group = "linkedin"
function = "ingest"
[steps.params]
fetch_photos = true
[steps.params.common]
input_path = "~/LinkedIn"

[[groups]]
id = "unified_index"

[[steps]]
group = "unified_index"
function = "grid_index"
inputs = ["slack/render_markdown"]
"#;

    /// The top-level tables come through a rewrite unchanged, and the
    /// checkpoint cadence moves into `[env]`. A rewrite that dropped one would silently reset the
    /// retention or the checkpoint cadence a person had set.
    #[test]
    fn top_level_tables_survive_the_rewrite() {
        let text = format!(
            "{UNGROUPED}\n[checkpoint_cadence]\nat_most_every_secs = 30.0\n\n[run_history]\nmax_runs = 7\nmax_age_days = 3\n"
        );
        let out = convert(&text).unwrap();
        let cfg: datalib_config::DagConfig = toml::from_str(&out).unwrap();
        assert_eq!(
            cfg.run_history,
            Some(datalib_config::RunHistory {
                max_runs: 7,
                max_age_days: 3,
                ..datalib_config::RunHistory::default()
            })
        );
        assert_eq!(
            cfg.env
                .get(datalib_env::DATALIB_STEP_CHECKPOINT_CADENCE)
                .map(String::as_str),
            Some("30")
        );
    }

    #[test]
    fn detects_each_retired_shape() {
        assert_eq!(detect(UNGROUPED).unwrap(), LegacyFormat::StepSubcommands);
        assert_eq!(
            detect(GROUPED_WITH_COMMANDS).unwrap(),
            LegacyFormat::StepSubcommands
        );
        assert_eq!(
            detect(GROUPED_PRE_METHOD_TABLES).unwrap(),
            LegacyFormat::TypesAndMethodTables
        );
    }

    /// The type and method-table rewrite, per provider shape: a `sync`
    /// table renamed, a `common.input_path` moved into a method table's
    /// `path` (merging with a table that was already there), the feed
    /// toggles folded into `export`, and `common` dropped once empty.
    #[test]
    fn renames_types_and_moves_methods_into_their_tables() {
        let out = convert(GROUPED_PRE_METHOD_TABLES).unwrap();
        // `carddav` is still a word in the output — as contacts' method
        // table, not as a type.
        for old in ["slack_api", "claude_export", "signal_backup", "carddav"] {
            assert!(
                !out.contains(&format!("type = \"{old}\"")),
                "{old} survived: {out}"
            );
        }
        assert!(!out.contains("input_path"), "{out}");
        assert!(!out.contains("raw_path"), "{out}");
        assert!(!out.contains("[steps.params.sync]"), "{out}");
        assert!(out.contains("type = \"slack\""), "{out}");
        assert!(
            out.contains("[steps.params.api]\nchannels = [\"chat-qi\"]"),
            "{out}"
        );
        assert!(out.contains("type = \"claude\""), "{out}");
        assert!(
            out.contains("[steps.params.export]\npath = \"~/claude-export\""),
            "{out}"
        );
        // The other `common` key stays where it was.
        assert!(
            out.contains("[steps.params.common]\nblob_size_limit_bytes = 5000000"),
            "{out}"
        );
        assert!(
            out.contains(
                "[steps.params.mbox]\ndisplay_name = \"Me\"\npath = \"~/Takeout/mail.mbox\""
            ),
            "{out}"
        );
        assert!(out.contains("only_extract_labels = [\"Inbox\"]"), "{out}");
        assert!(out.contains("type = \"signal\""), "{out}");
        assert!(
            out.contains(
                "[steps.params.backup]\naep_env_var = \"AEP\"\npath = \"~/backups/Signal\""
            ),
            "{out}"
        );
        assert!(
            out.contains("[steps.params.export]\ngoogle_chat = true\npath = \"~/Takeout\""),
            "{out}"
        );
        assert!(out.contains("type = \"contacts\""), "{out}");
        assert!(out.contains("[steps.params.carddav]\nserver_url"), "{out}");
        assert!(out.contains("ignore = [\"drafts/**\"]"), "{out}");
        assert!(
            out.contains("[steps.params.fswalk]\npath = \"~/Documents\""),
            "{out}"
        );
        let (cfg, diags) = datalib_config::parse_graded(&out);
        assert!(diags.is_empty(), "{diags:?}\n{out}");
        assert!(!out.contains("gmail_api"), "{out}");
        assert!(
            out.contains("[steps.params.gmail]\nuser_id = \"me\""),
            "{out}"
        );
        assert!(
            out.contains("[steps.params.export]\npath = \"~/LinkedIn\""),
            "{out}"
        );
        assert!(!out.contains("fetch_photos"), "{out}");
        assert_eq!(cfg.groups.len(), 10);
        // Running it again finds nothing to do.
        let err = detect(&out).unwrap_err().to_string();
        assert!(err.contains("already"), "{err}");
    }

    /// A tree staged by hand is the ingest step's `fswalk.path`.
    #[test]
    fn a_perseus_input_path_is_the_ingest_steps_folder() {
        let out = convert(
            "[[groups]]\nid = \"p\"\ntype = \"perseus\"\n\n[[steps]]\ngroup = \"p\"\n\
             function = \"ingest\"\n[steps.params.common]\ninput_path = \"/tei\"\n",
        )
        .unwrap();
        assert!(
            out.contains("[steps.params.fswalk]\npath = \"/tei\""),
            "{out}"
        );
    }

    /// Running the tool twice is the likeliest mistake, so an
    /// already-converted config says exactly that.
    #[test]
    fn an_already_migrated_config_says_so() {
        let err = detect(&convert(UNGROUPED).unwrap())
            .unwrap_err()
            .to_string();
        assert!(err.contains("already"), "{err}");
        // A config with only custom steps has nothing to regroup either.
        let err = detect("[[steps]]\nid = \"x/out\"\ncommand = \"c\"\nnetwork = \"any\"\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("already"), "{err}");
    }

    /// A YAML config is not converted: it is refused with a message that
    /// says what to do instead.
    #[test]
    fn yaml_and_empty_input_are_refused() {
        for text in ["", "sources:\n  - name: slack\n", "steps:\n  - id: x\n"] {
            let err = detect(text).unwrap_err().to_string();
            assert!(err.contains("not a TOML config"), "{text:?} -> {err}");
        }
    }

    /// The whole conversion, checked on the text the runner would read:
    /// `convert` verifies its own output loads, so reaching the asserts
    /// proves that much already.
    #[test]
    fn groups_the_built_in_steps_and_leaves_custom_ones_alone() {
        let out = convert(UNGROUPED).unwrap();
        assert!(out.contains("data_root = \"/tmp/dl\""), "{out}");
        assert!(out.contains("[[groups]]"), "{out}");
        assert!(out.contains("id = \"slack\""), "{out}");
        assert!(out.contains("type = \"slack\""), "{out}");
        // The name moves from the download step to the group.
        assert_eq!(out.matches("name = \"Work Slack\"").count(), 1, "{out}");
        assert!(
            out.contains("id = \"slack/ingest\"\ncommand = \"datalib-step run ingest slack\""),
            "{out}"
        );
        assert!(
            out.contains(
                "id = \"slack/render_markdown\"\ncommand = \"datalib-step run render_markdown slack\""
            ),
            "{out}"
        );
        assert!(
            out.contains(
                "id = \"unified_grid_and_search_index/unified_grid_and_search_index\"\n\
                 command = \"datalib-step run unified_grid_and_search_index\""
            ),
            "{out}"
        );
        assert!(!out.contains("id = \"slack/raw\""), "{out}");
        assert!(
            !out.contains("download") && !out.contains("slack_api"),
            "the provider word leaves: {out}"
        );
        // …and the method table with it, under its current name.
        assert!(
            out.contains("[steps.params.api]\nchannels = [\"chat-qi\"]"),
            "{out}"
        );
        assert!(!out.contains("sync"), "{out}");
        // Everything that named an old id follows it to the new one.
        assert!(out.contains("inputs = [\"slack/ingest\"]"), "{out}");
        assert!(out.contains("tree = \"slack/render_markdown\""), "{out}");
        assert!(!out.contains("rendered_md"), "{out}");
        // A custom step keeps its verbatim id, and the group it is not in.
        assert!(out.contains("id = \"exports/csv\""), "{out}");
        assert!(out.contains("command = \"my-exporter --flag\""), "{out}");
        // Applets are filed under the group their tree or id names.
        let (cfg, diags) = datalib_config::parse_graded(&out);
        assert!(diags.is_empty(), "{diags:?}\n{out}");
        let by_id = |id: &str| cfg.applets.iter().find(|a| a.id == id).unwrap().clone();
        assert_eq!(
            by_id("unified_grid_and_search_index").group.as_deref(),
            Some("unified_grid_and_search_index")
        );
        assert_eq!(by_id("slack_view").group.as_deref(), Some("slack"));
        assert_eq!(cfg.groups.len(), 2);
        assert_eq!(cfg.steps.len(), 4);
    }

    /// The grouped-with-commands shape rewrites the same way: the groups
    /// are kept as declared, the functions are renamed, and each command
    /// loses its subcommand.
    #[test]
    fn a_grouped_config_with_subcommands_loses_them_and_renames_its_functions() {
        let out = convert(GROUPED_WITH_COMMANDS).unwrap();
        assert!(
            !out.contains("download") && !out.contains("render slack"),
            "{out}"
        );
        assert!(
            !out.contains("\"raw\"") && !out.contains("rendered_md"),
            "{out}"
        );
        assert!(!out.contains("qmd_aggregator"), "{out}");
        assert!(out.contains("\"*/render_markdown\""), "{out}");
        assert!(!out.contains("keyword_index"), "{out}");
        let (cfg, diags) = datalib_config::parse_graded(&out);
        assert!(diags.is_empty(), "{diags:?}\n{out}");
        assert_eq!(cfg.groups.len(), 2);
        assert_eq!(cfg.groups[0].name.as_deref(), Some("Work Slack"));
        assert_eq!(cfg.groups[0].r#type.as_deref(), Some("slack"));
        assert!(
            cfg.steps
                .iter()
                .all(|s| s.command.starts_with("datalib-step run ")),
            "{out}"
        );
    }

    /// The old wizard named only the render step when the name box was
    /// left blank — `<fetch id> (render markdown)` — so the group's name
    /// must come from the download step, and the render step's only once
    /// that suffix is gone. An unnamed source stays unnamed.
    #[test]
    fn the_groups_name_comes_from_the_download_step_not_the_render_one() {
        let out = convert(
            "[[steps]]\nid = \"slack/rendered_md\"\nname = \"Work Slack (render markdown)\"\n\
             command = \"datalib-step render slack_api\"\ninputs = [\"slack/raw\"]\n\n\
             [[steps]]\nid = \"slack/raw\"\ncommand = \"datalib-step download slack_api\"\n",
        )
        .unwrap();
        assert!(out.contains("name = \"Work Slack\""), "{out}");
        assert!(!out.contains("(render markdown)"), "{out}");

        let out = convert(
            "[[steps]]\nid = \"slack/raw\"\ncommand = \"datalib-step download slack_api\"\n\n\
             [[steps]]\nid = \"slack/rendered_md\"\nname = \"slack/raw (render markdown)\"\n\
             command = \"datalib-step render slack_api\"\ninputs = [\"slack/raw\"]\n",
        )
        .unwrap();
        assert!(!out.contains("name ="), "{out}");
    }

    /// Two steps of one source that disagree about its type cannot share a
    /// group, and guessing which is right would be worse than stopping.
    #[test]
    fn a_source_whose_steps_disagree_on_type_is_refused() {
        let err = convert(
            "[[steps]]\nid = \"a/raw\"\ncommand = \"datalib-step download slack_api\"\n\n\
             [[steps]]\nid = \"a/rendered_md\"\ncommand = \"datalib-step render email\"\n\
             inputs = [\"a/raw\"]\n",
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("slack"), "{err}");
        assert!(err.contains("email"), "{err}");
    }

    const SHARED_QMD_INDEX: &str = r#"
[[groups]]
id = "mail"
type = "email"

[[steps]]
group = "mail"
function = "ingest"
[steps.params.mbox]
path = "/m"

[[steps]]
group = "mail"
function = "render_markdown"
inputs = ["mail/ingest"]

[[groups]]
id = "unified_index"

[[steps]]
group = "unified_index"
function = "qmd_index"
inputs = ["mail/render_markdown"]
"#;

    /// What the server rewrites by itself: the shared qmd index, and
    /// nothing it has already rewritten, nor text the loader should be the
    /// one to report on.
    #[test]
    fn the_unattended_upgrade_rewrites_only_the_shared_qmd_index() {
        let out = upgrade_qmd_steps(SHARED_QMD_INDEX).unwrap().unwrap();
        assert!(out.contains("function = \"keyword_index\""), "{out}");
        assert!(out.contains("function = \"embed\""), "{out}");
        let check = check_as_current(&out);
        assert!(check.is_clean(), "{:?}\n{out}", check.diagnostics);
        assert_eq!(upgrade_qmd_steps(&out).unwrap(), None);
        assert_eq!(upgrade_qmd_steps("not [ toml").unwrap(), None);
        assert_eq!(upgrade_qmd_steps("").unwrap(), None);
    }

    /// A rewrite nobody reviews must not cost an entry the original ran.
    /// Here a custom step already writes under `mail/embed/`, so the embed
    /// step the rewrite adds nests with it, and the loader drops the
    /// custom step, which sits below it once the file is sorted. The
    /// original drops one entry too (`qmd_index`), so a count of the
    /// dropped entries does not see the loss.
    #[test]
    fn the_unattended_upgrade_refuses_a_rewrite_that_drops_an_entry() {
        let extra = "mail/embed/extra";
        let clash = format!(
            "{SHARED_QMD_INDEX}\n[[steps]]\nid = \"{extra}\"\ncommand = \"x\"\ninputs = [\"unified_index/qmd_index\"]\n"
        );
        let runs = |text: &str| {
            let check = check_as_current(text);
            check.cfg.steps.iter().any(|s| s.id == extra)
        };
        assert!(runs(&clash));
        assert!(
            !runs(&qmd_steps::rewrite(&clash).unwrap()),
            "the fixture must make the rewrite drop the custom step"
        );
        let err = upgrade_qmd_steps(&clash).unwrap_err().to_string();
        assert!(err.contains("would not load"), "{err}");
        assert!(err.contains(&format!("step {extra}")), "{err}");
    }

    /// A Todoist source written with `completed_since` is renamed by the
    /// server, every entry still loading, and then has nothing left to do.
    /// `datalib-step` refuses the old key (`todoist_config`'s tests).
    #[test]
    fn a_todoist_source_with_completed_since_is_upgraded_to_since() {
        let before = "[[groups]]\nid = \"tasks\"\ntype = \"todoist\"\n\n[[steps]]\n\
                      group = \"tasks\"\nfunction = \"ingest\"\ncommand = \"datalib-step\"\n\
                      [steps.params.api]\ncompleted_since = \"2364-01-01\"\n";
        let loads = |text: &str| {
            let check = check_as_current(text);
            check.cfg.steps.iter().any(|s| s.id == "tasks/ingest")
        };
        let out = upgrade_todoist_since(before).unwrap().unwrap();
        assert!(out.contains("\nsince = \"2364-01-01\"\n"), "{out}");
        assert!(loads(&out), "{out}");
        assert_eq!(upgrade_todoist_since(&out).unwrap(), None);
        assert_eq!(
            convert(before).unwrap(),
            step_network::rewrite(&explicit_steps::rewrite(&out).unwrap()).unwrap()
        );
    }

    /// A ChatGPT source written with the old setting names is renamed by
    /// the server, every entry still loading, and then has nothing left to
    /// do. `datalib-step` refuses the old keys (the config crates' tests).
    #[test]
    fn a_chatgpt_source_with_the_old_setting_names_is_upgraded() {
        let before = "[[groups]]\nid = \"gpt\"\ntype = \"chatgpt\"\n\n[[steps]]\n\
                      group = \"gpt\"\nfunction = \"ingest\"\ncommand = \"datalib-step\"\n\
                      [steps.params.api]\nlimit = 10\n";
        let loads = |text: &str| {
            let check = check_as_current(text);
            check.cfg.steps.iter().any(|s| s.id == "gpt/ingest")
        };
        let out = upgrade_conversation_settings(before).unwrap().unwrap();
        assert!(out.contains("\nmax_conversations_per_run = 10\n"), "{out}");
        assert!(loads(&out), "{out}");
        assert_eq!(upgrade_conversation_settings(&out).unwrap(), None);
        assert_eq!(
            convert(before).unwrap(),
            step_network::rewrite(&explicit_steps::rewrite(&out).unwrap()).unwrap()
        );
    }

    /// The server runs the unattended rewrites in turn; each one after the
    /// first carries on from what the one before wrote, and then has
    /// nothing left to do.
    #[test]
    fn the_unattended_upgrades_chain_to_the_current_shape() {
        let out = upgrade_qmd_steps(SHARED_QMD_INDEX).unwrap().unwrap();
        let out = upgrade_index_name(&out).unwrap().unwrap();
        let out = upgrade_step_commands(&out).unwrap().unwrap();
        assert_eq!(upgrade_step_commands(&out).unwrap(), None);
        let out = upgrade_keyword_fold(&out).unwrap().unwrap();
        let out = upgrade_aggregator_drop(&out).unwrap().unwrap();
        let out = upgrade_index_step_name(&out).unwrap().unwrap();
        assert_eq!(upgrade_index_step_name(&out).unwrap(), None);
        let out = upgrade_input_patterns(&out).unwrap().unwrap_or(out);
        let check = check_as_current(&out);
        assert!(check.is_clean(), "{:?}\n{out}", check.diagnostics);
        assert!(check
            .cfg
            .steps
            .iter()
            .any(|s| s.id == "unified_grid_and_search_index/unified_grid_and_search_index"));
        assert!(!out.contains("grid_index"), "{out}");
        assert!(!out.contains("qmd_aggregator"), "{out}");
        assert!(!out.contains("\"unified_index"), "{out}");
        assert_eq!(upgrade_index_name(&out).unwrap(), None);
        assert_eq!(upgrade_index_name("not [ toml").unwrap(), None);
        let out = upgrade_explicit_steps(&out).unwrap().unwrap();
        assert_eq!(upgrade_explicit_steps(&out).unwrap(), None);
        let out = upgrade_step_network(&out).unwrap().unwrap();
        assert_eq!(upgrade_step_network(&out).unwrap(), None);
        let out = upgrade_config_entries(&out).unwrap().unwrap();
        assert_eq!(upgrade_config_entries(&out).unwrap(), None);
        assert!(
            datalib_step_graph::config_check::check_text(&out).is_clean(),
            "{out}"
        );
        assert_eq!(convert(SHARED_QMD_INDEX).unwrap(), out);
    }

    /// A custom step that already writes where a renamed step will is a
    /// clash the loader resolves by dropping one of them, so the rename is
    /// refused rather than made.
    #[test]
    fn the_index_name_upgrade_refuses_a_rename_that_drops_a_step() {
        let current = upgrade_qmd_steps(SHARED_QMD_INDEX).unwrap().unwrap();
        let clash = format!(
            "{current}\n[[steps]]\ngroup = \"unified_index\"\nfunction = \"grid_index\"\n\
             inputs = [\"mail/render_markdown\"]\n\n\
             [[steps]]\nid = \"unified_grid_and_search_index/unified_grid_and_search_index\"\n\
             command = \"x\"\ninputs = [\"mail/render_markdown\"]\n"
        );
        let loads = |text: &str| {
            let check = check_as_current(text);
            check
                .cfg
                .steps
                .iter()
                .any(|s| s.id == "unified_grid_and_search_index/unified_grid_and_search_index")
        };
        assert!(loads(&clash), "the custom step runs before the rename");
        let err = upgrade_index_name(&clash).unwrap_err().to_string();
        assert!(err.contains("would not load"), "{err}");
    }

    /// The unattended pass names what it did, and does nothing to a config
    /// already in the current shape: the second pass over its own result
    /// is empty.
    #[test]
    fn the_unattended_pass_names_each_rewrite_and_leaves_a_current_config_alone() {
        let old = "[[groups]]\nid = \"mail\"\ntype = \"email\"\n\n\
                   [[steps]]\ngroup = \"mail\"\nfunction = \"ingest\"\n";
        let first = upgrade_unattended(old);
        assert!(first.refused.is_empty());
        assert_eq!(
            first.done,
            [UNATTENDED[5].what, UNATTENDED[14].what, UNATTENDED[18].what]
        );
        assert!(
            first
                .text
                .contains("command = \"datalib-step run ingest email\""),
            "{}",
            first.text
        );
        let second = upgrade_unattended(&first.text);
        assert!(second.done.is_empty() && second.refused.is_empty());
        assert_eq!(second.text, first.text);
    }

    /// A config from before #1766 had the index step name the time-series
    /// and occurrences renders, by pattern or by id. The unattended pass
    /// takes exactly those inputs out, leaves every other line alone, and
    /// then has nothing left to do; the tool names the shape too. A config
    /// whose index step is still `grid_index` is renamed first, and loses
    /// the same inputs in the same pass.
    #[test]
    fn the_unattended_pass_takes_out_the_inputs_the_index_step_does_not_read() {
        let current = "[[groups]]\nid = \"riker\"\ntype = \"garmin\"\n\n\
                       [[steps]]\ngroup = \"riker\"\nfunction = \"ingest\"\ncommand = \"datalib-step\"\n\n\
                       [[steps]]\ngroup = \"riker\"\nfunction = \"render_markdown\"\n\
                       command = \"datalib-step\"\ninputs = [\"riker/ingest\"]\n\n\
                       [[steps]]\ngroup = \"riker\"\nfunction = \"render_time_series\"\n\
                       command = \"datalib-step\"\ninputs = [\"riker/ingest\"]\n\n\
                       [[groups]]\nid = \"unified_grid_and_search_index\"\n\n\
                       [[steps]]\ngroup = \"unified_grid_and_search_index\"\n\
                       function = \"unified_grid_and_search_index\"\n\
                       command = \"datalib-step\"\ninputs = [\"*/render_markdown\"]\n\n\
                       [[groups]]\nid = \"unified_time_series_index\"\n\n\
                       [[steps]]\ngroup = \"unified_time_series_index\"\nfunction = \"time_series_index\"\n\
                       command = \"datalib-step\"\ninputs = [\"*/render_time_series\"]\n";
        let old = current.replace(
            "inputs = [\"*/render_markdown\"]",
            "inputs = [\"*/render_markdown\", \"riker/render_time_series\", \"*/render_occurrences\"]",
        );
        assert_eq!(detect(&old).unwrap(), LegacyFormat::UnreadGridInputs);
        let first = upgrade_unattended(&old);
        assert!(first.refused.is_empty());
        let current = config_entries::rewrite(
            &step_network::rewrite(&explicit_steps::rewrite(current).unwrap()).unwrap(),
        )
        .unwrap();
        assert_eq!(
            first.done,
            [
                UNATTENDED[12].what,
                UNATTENDED[14].what,
                UNATTENDED[18].what,
                UNATTENDED[20].what
            ]
        );
        assert_eq!(first.text, current);
        assert_eq!(convert(&old).unwrap(), current);
        let second = upgrade_unattended(&first.text);
        assert!(second.done.is_empty() && second.refused.is_empty());

        let older = old.replace(
            "function = \"unified_grid_and_search_index\"",
            "function = \"grid_index\"",
        );
        let both = upgrade_unattended(&older);
        assert!(both.refused.is_empty(), "{:?}", both.refused);
        assert_eq!(
            both.done,
            [
                UNATTENDED[10].what,
                UNATTENDED[12].what,
                UNATTENDED[14].what,
                UNATTENDED[18].what,
                UNATTENDED[20].what
            ]
        );
        assert_eq!(both.text, current);
        assert_eq!(convert(&older).unwrap(), current);
    }

    #[test]
    fn a_directory_resolves_to_the_config_inside_it() {
        let td = tempfile::tempdir().unwrap();
        assert_eq!(resolve_input(td.path()), td.path().join("config.toml"));
        // A file path is taken as-is, whatever it's called.
        let f = td.path().join("old.toml");
        std::fs::write(&f, "steps = []\n").unwrap();
        assert_eq!(resolve_input(&f), f);
        assert_eq!(default_output(&f), td.path().join("config.toml"));
    }
}
