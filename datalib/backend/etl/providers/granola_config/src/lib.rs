//! Provider-owned config schema for the `granola` source. Schema-only
//! (serde + anyhow), so `datalib-step` can name `GranolaConfig` without
//! linking the provider.

use datalib_source_common::{LatchkeySettings, SourceCommon};
use serde::{Deserialize, Serialize};

/// This source's config stanzas, for `datalib-step help`.
pub const EXAMPLES: &[datalib_source_common::ConfigExample] = &[
    datalib_source_common::ConfigExample {
        kind: datalib_source_common::ExampleKind::Minimal,
        method: "mcp",
        toml: include_str!("../examples/minimal_mcp.toml"),
    },
    datalib_source_common::ConfigExample {
        kind: datalib_source_common::ExampleKind::Complete,
        method: "mcp",
        toml: include_str!("../examples/complete_mcp.toml"),
    },
];

#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GranolaConfig {
    #[serde(default)]
    pub common: SourceCommon,
    /// Which stored latchkey account this source signs in as.
    #[serde(default)]
    pub latchkey_settings: LatchkeySettings,
    /// Granola's MCP server, the one way in.
    #[serde(default)]
    pub mcp: Option<GranolaSync>,
}

impl GranolaConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        self.latchkey_settings
            .validate()
            .map_err(anyhow::Error::msg)?;
        if let Some(mcp) = &self.mcp {
            datalib_time::TimeWindow::check("mcp", mcp.since.as_deref(), None)
                .map_err(anyhow::Error::msg)?;
        }
        Ok(())
    }
}

/// Which meetings to copy.
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GranolaSync {
    /// Copy only meetings on or after this: a day (`2024-01-01`), an RFC
    /// 3339 instant, or an offset from the run's start (`-90d`). A
    /// meeting's day is its calendar start, or when its note was made
    /// when it had no calendar event. Omit it for every meeting Granola
    /// keeps.
    #[serde(default)]
    pub since: Option<String>,
    /// Copy the notes your workspace has made visible to everyone, too,
    /// not only yours and the ones shared with you. Off by default: a
    /// colleague's meeting you were not in stays out of your library.
    #[serde(default)]
    pub workspace_notes: bool,
}

/// No render knobs.
pub type GranolaRenderConfig = datalib_source_common::BareRenderConfig;

impl datalib_source_common::IngestMethods for GranolaConfig {
    const METHODS: &'static [datalib_source_common::IngestMethod] =
        &[datalib_source_common::IngestMethod::origin("mcp")];
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The serde defaults and the `Default` impl have to agree, or a
    /// config that omits a knob behaves differently from one built in
    /// code.
    #[test]
    fn an_empty_mcp_table_copies_every_meeting_of_yours() {
        let cfg: GranolaConfig = serde_json::from_str(r#"{"mcp":{}}"#).unwrap();
        assert!(cfg.validate().is_ok());
        let mcp = cfg.mcp.unwrap();
        let default = GranolaSync::default();
        assert_eq!(mcp.since, default.since);
        assert_eq!(mcp.workspace_notes, default.workspace_notes);
        assert!(!mcp.workspace_notes);
    }

    /// `mcp.since` takes the window grammar every source shares, so an
    /// offset loads, and a typo is refused at load naming the key.
    #[test]
    fn since_takes_the_shared_window_grammar() {
        let since = |s: &str| {
            let cfg: GranolaConfig =
                serde_json::from_str(&format!(r#"{{"mcp":{{"since":"{s}"}}}}"#)).unwrap();
            cfg.validate()
        };
        for ok in ["2364-01-01", "2364-01-01T09:00:00Z", "-90d"] {
            since(ok).unwrap_or_else(|e| panic!("{ok}: {e}"));
        }
        let e = since("stardate 41153.7").unwrap_err().to_string();
        assert!(e.contains("`mcp.since`"), "{e}");
    }

    #[test]
    fn an_unknown_key_is_refused() {
        assert!(serde_json::from_str::<GranolaConfig>(r#"{"mcp":{"folders":["x"]}}"#).is_err());
        assert!(serde_json::from_str::<GranolaConfig>(r#"{"api":{}}"#).is_err());
    }
}
