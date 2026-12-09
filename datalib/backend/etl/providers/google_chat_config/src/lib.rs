//! Provider-owned config schema for the `google_chat` source. Schema-only
//! (serde + anyhow), so whatever has to understand a config can name
//! `GoogleChatConfig` without linking the provider.

use datalib_source_common::{LatchkeySettings, SourceCommon};
use serde::{Deserialize, Serialize};

/// This source's config stanzas, for `datalib-step help`.
pub const EXAMPLES: &[datalib_source_common::ConfigExample] = &[
    datalib_source_common::ConfigExample {
        kind: datalib_source_common::ExampleKind::Minimal,
        method: "api",
        toml: include_str!("../examples/minimal_api.toml"),
    },
    datalib_source_common::ConfigExample {
        kind: datalib_source_common::ExampleKind::Complete,
        method: "api",
        toml: include_str!("../examples/complete_api.toml"),
    },
];

#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoogleChatConfig {
    #[serde(default)]
    pub common: SourceCommon,
    /// Which stored latchkey account this source signs in as.
    #[serde(default)]
    pub latchkey_settings: LatchkeySettings,
    /// Google Chat's API as your own Workspace account, the one way in.
    #[serde(default)]
    pub api: Option<GoogleChatSync>,
}

impl GoogleChatConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        self.latchkey_settings
            .validate()
            .map_err(anyhow::Error::msg)?;
        if let Some(api) = &self.api {
            api.validate()?;
        }
        Ok(())
    }
}

/// What to copy.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoogleChatSync {
    /// Copy only these spaces: each a space's display name, its
    /// `spaces/<id>`, or a pasted link to it. Unset copies every space the
    /// account is in, direct messages included.
    #[serde(default)]
    pub spaces: Option<Vec<String>>,
    /// Oldest message to fetch: a day (`2026-09-01`), an RFC 3339
    /// instant, or an offset from the run's start (`-30d`). An offset
    /// slides forward each run; a message it leaves behind stays in the
    /// mirror. Unset fetches the whole history, 100 messages a request.
    #[serde(default)]
    pub since: Option<String>,
    /// Download the files people uploaded to messages. Off keeps each
    /// file's name and details. A Drive file a message links is never
    /// downloaded.
    #[serde(default = "yes")]
    pub media: bool,
    /// How many minutes after a space's edits, reactions and deletions
    /// were last read before a run reads them again, when the space has
    /// no new message. A space with a new message has them read on the
    /// same run. Unset is 360; `0` reads them on every run.
    #[serde(default)]
    pub refresh_every_minutes: Option<i64>,
    /// How many hours after a space's members were last listed before a
    /// run lists them again. A change of members the space's events
    /// report has them listed on the same run. Unset is 6; `0` lists them
    /// on every run.
    #[serde(default)]
    pub list_every_hours: Option<i64>,
}

pub const DEFAULT_REFRESH_EVERY_MINUTES: i64 = 360;
pub const DEFAULT_LIST_EVERY_HOURS: i64 = 6;

fn yes() -> bool {
    true
}

impl Default for GoogleChatSync {
    fn default() -> Self {
        Self {
            spaces: None,
            since: None,
            media: true,
            refresh_every_minutes: None,
            list_every_hours: None,
        }
    }
}

impl GoogleChatSync {
    pub fn validate(&self) -> anyhow::Result<()> {
        datalib_time::TimeWindow::check("api", self.since.as_deref(), None)
            .map_err(anyhow::Error::msg)?;
        for (name, value) in [
            ("api.refresh_every_minutes", self.refresh_every_minutes),
            ("api.list_every_hours", self.list_every_hours),
        ] {
            datalib_source_common::not_negative(name, value).map_err(anyhow::Error::msg)?;
        }
        if self.spaces.as_ref().is_some_and(Vec::is_empty) {
            anyhow::bail!(
                "`api.spaces` is an empty list, so nothing would be copied. Name the spaces \
                 to copy, or leave `spaces` out to copy every one."
            );
        }
        Ok(())
    }
}

/// No render knobs.
pub type GoogleChatRenderConfig = datalib_source_common::BareRenderConfig;

impl datalib_source_common::IngestMethods for GoogleChatConfig {
    const METHODS: &'static [datalib_source_common::IngestMethod] =
        &[datalib_source_common::IngestMethod::origin("api")];
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api(json: &str) -> anyhow::Result<()> {
        let cfg: GoogleChatConfig = serde_json::from_str(&format!(r#"{{"api":{json}}}"#))?;
        cfg.validate()
    }

    /// The serde defaults and the `Default` impl have to agree, or a
    /// config that omits a knob behaves differently from one built in
    /// code. An empty table copies every space, with its files.
    #[test]
    fn an_empty_api_table_copies_every_space() {
        let cfg: GoogleChatConfig = serde_json::from_str(r#"{"api":{}}"#).unwrap();
        cfg.validate().unwrap();
        let api = cfg.api.unwrap();
        assert!(api.media && api.spaces.is_none());
        let default = GoogleChatSync::default();
        assert_eq!(
            serde_json::to_value(&api).unwrap(),
            serde_json::to_value(&default).unwrap()
        );
    }

    #[test]
    fn a_config_that_copies_nothing_is_refused() {
        let e = api(r#"{"spaces":[]}"#).unwrap_err().to_string();
        assert!(e.contains("api.spaces"), "{e}");
        api(r#"{"spaces":["Bridge Officers"]}"#).unwrap();
    }

    #[test]
    fn since_takes_the_shared_window_grammar() {
        for ok in ["2364-01-01", "2364-01-01T09:00:00Z", "1900-01-01", "-90d"] {
            api(&format!(r#"{{"since":"{ok}"}}"#)).unwrap_or_else(|e| panic!("{ok}: {e}"));
        }
        let e = api(r#"{"since":"stardate 41153.7"}"#)
            .unwrap_err()
            .to_string();
        assert!(e.contains("`api.since`"), "{e}");
    }

    #[test]
    fn an_unknown_key_is_refused() {
        assert!(api(r#"{"rooms":["x"]}"#).is_err());
        assert!(api(r#"{"list_every_hours":-1}"#).is_err());
    }
}
