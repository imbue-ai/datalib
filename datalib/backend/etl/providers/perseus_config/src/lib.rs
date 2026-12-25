//! Provider-owned config schema for the `perseus` source.
//! Schema-only (serde + anyhow).

use datalib_source_common::{LocalPath, RenderCommon, SourceCommon};
use serde::{Deserialize, Serialize};

/// This source's config stanzas, for `datalib-step help`.
pub const EXAMPLES: &[datalib_source_common::ConfigExample] = &[
    datalib_source_common::ConfigExample {
        kind: datalib_source_common::ExampleKind::Minimal,
        method: "github",
        toml: include_str!("../examples/minimal_github.toml"),
    },
    datalib_source_common::ConfigExample {
        kind: datalib_source_common::ExampleKind::Complete,
        method: "github",
        toml: include_str!("../examples/complete_github.toml"),
    },
    datalib_source_common::ConfigExample {
        kind: datalib_source_common::ExampleKind::Minimal,
        method: "fswalk",
        toml: include_str!("../examples/minimal_fswalk.toml"),
    },
    datalib_source_common::ConfigExample {
        kind: datalib_source_common::ExampleKind::Complete,
        method: "fswalk",
        toml: include_str!("../examples/complete_fswalk.toml"),
    },
];

/// The perseus-owned slice of a `perseus` source: `github` fetches TEI
/// files from PerseusDL, `fswalk` reads those a person put in a folder.
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PerseusConfig {
    /// Settings every download takes: the attachment size limit, when
    /// to give up, the JSONL tape, and whether to download at all.
    #[serde(default)]
    pub common: SourceCommon,
    #[serde(default)]
    pub github: Option<PerseusSync>,
    /// A folder of TEI files: every `.xml` file right in it, named as
    /// PerseusDL names them (`tlg0003.tlg001.perseus-grc2.xml`).
    #[serde(default)]
    pub fswalk: Option<LocalPath>,
}

impl PerseusConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        let sync = self.github.as_ref();
        if sync.is_some() && self.fswalk.is_some() {
            anyhow::bail!("perseus takes one of `github` and `fswalk`, not both");
        }
        if sync.is_some_and(|sync| !sync.alignment_pairs.is_empty()) {
            anyhow::bail!(
                "perseus `github.alignment_pairs` is a render knob — put \
                 `alignment_pairs` in the render step's params instead"
            );
        }
        Ok(())
    }
}

/// Params for the perseus **render** step. Split from [`PerseusConfig`]
/// (the download-step params) so each step's params carry only what
/// that step reads.
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PerseusRenderConfig {
    #[serde(default)]
    pub common: RenderCommon,
    /// Edition pairs to sentence-align within each section, as
    /// `[edition_a, edition_b]`. Empty = no alignment (the fast default).
    #[serde(default)]
    pub alignment_pairs: Vec<[String; 2]>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PerseusSync {
    /// TEI files to fetch, as paths inside PerseusDL/canonical-greekLit's
    /// `data/` folder. Empty fetches the default Thucydides editions.
    #[serde(default)]
    pub files: Vec<String>,
    /// Where `alignment_pairs` used to go. It now belongs on the render
    /// step's params; an older config that still sets it here loads, and
    /// the ingest step refuses it with a pointer to the render step. Out
    /// of the schema, so `datalib-step help` does not offer it.
    #[serde(default)]
    #[schemars(skip)]
    pub alignment_pairs: Vec<[String; 2]>,
}

impl datalib_source_common::IngestMethods for PerseusConfig {
    const METHODS: &'static [datalib_source_common::IngestMethod] = &[
        datalib_source_common::IngestMethod::origin("github"),
        datalib_source_common::IngestMethod::local("fswalk"),
    ];
}
