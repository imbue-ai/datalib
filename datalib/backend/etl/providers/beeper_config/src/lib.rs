//! Provider-owned config schema for the `beeper` source.
//! Schema-only (serde + anyhow), so `datalib-step` can name `BeeperConfig`
//! without linking the provider.

use std::path::PathBuf;

use datalib_source_common::{RenderCommon, SourceCommon};
use serde::{Deserialize, Serialize};

/// This source's config stanzas, for `datalib-step help`.
pub const EXAMPLES: &[datalib_source_common::ConfigExample] = &[
    datalib_source_common::ConfigExample {
        kind: datalib_source_common::ExampleKind::Minimal,
        method: "texts",
        toml: include_str!("../examples/minimal_texts.toml"),
    },
    datalib_source_common::ConfigExample {
        kind: datalib_source_common::ExampleKind::Complete,
        method: "texts",
        toml: include_str!("../examples/complete_texts.toml"),
    },
];

/// The beeper-owned slice of a `beeper` source. `texts` — the Beeper
/// Texts desktop app's own database — is its one way in; an `ingest`
/// step without it is refused (`IngestMethods` below).
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BeeperConfig {
    /// The options every source takes: an attachment size limit, when to
    /// give up on failing requests, and the debugging event tape.
    #[serde(default)]
    pub common: SourceCommon,
    #[serde(default)]
    pub texts: Option<BeeperSync>,
}

impl BeeperConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        Ok(())
    }
}

/// Params for the beeper **render** step. Split from [`BeeperConfig`]
/// (the download-step params) so each step's params carry only what
/// that step reads.
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BeeperRenderConfig {
    #[serde(default)]
    pub common: RenderCommon,
    /// Canonical chat network names to render (`"signal"`,
    /// `"googlechat"`, `"slack"`, …). Unset renders every network the
    /// mirror holds; the download mirrors them all either way.
    #[serde(default)]
    pub networks: Option<Vec<String>>,
}

/// The `texts` table: where Beeper Texts' data directory is, and whether
/// to copy its cached media.
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BeeperSync {
    /// Beeper Texts' data directory. Defaults to
    /// `~/Library/Application Support/BeeperTexts` on macOS.
    #[serde(default)]
    pub path: Option<PathBuf>,
    /// Copy the app's cached media files into the blob store. Off = the
    /// messages still name their attachments, with no bytes.
    #[serde(default = "default_true")]
    pub media: bool,
    /// Before copying, page each chat back through the Beeper Client API,
    /// so Beeper fetches the older messages it has not downloaded, as far
    /// back as each network lets it. Needs the app (or Beeper Server)
    /// running with its API's connections allowed, and a token in the
    /// environment variable `token_env_var` names.
    #[serde(default)]
    pub fetch_history: bool,
    /// The environment variable holding a token for the Beeper Client
    /// API, made in Beeper's settings under Beeper Desktop API. Defaults
    /// to `BEEPER_API_TOKEN`. Unused without `fetch_history`.
    #[serde(default)]
    pub token_env_var: Option<String>,
    /// Where the Beeper Client API answers. Defaults to the desktop app's,
    /// `http://127.0.0.1:23373`; Beeper Server prints its own.
    #[serde(default)]
    pub url: Option<String>,
}

fn default_true() -> bool {
    true
}

impl BeeperSync {
    pub fn path(&self) -> Option<PathBuf> {
        self.path
            .as_deref()
            .map(datalib_source_common::expand_tilde)
    }
}

// Beeper Texts' own SQLite, read off this machine: nothing reaches a
// service.
impl datalib_source_common::IngestMethods for BeeperConfig {
    const METHODS: &'static [datalib_source_common::IngestMethod] =
        &[datalib_source_common::IngestMethod::local("texts")];
}
