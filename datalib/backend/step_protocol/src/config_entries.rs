//! The config's groups and steps, as the runner hands them to a step whose
//! entry says `config_entries = true`: JSON in
//! [`DATALIB_DAG_CONFIG_ENTRIES`](crate::env::DATALIB_DAG_CONFIG_ENTRIES).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigEntries {
    /// Every `[[groups]]` entry, in the config's order.
    pub groups: Vec<ConfigGroup>,
    /// Every `[[steps]]` entry's id, in the config's order.
    pub steps: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigGroup {
    pub id: String,
    pub name: Option<String>,
    pub r#type: Option<String>,
}

impl ConfigEntries {
    /// What the runner handed this process; `None` when it handed nothing,
    /// so the step's entry does not say `config_entries = true`.
    pub fn from_env() -> Result<Option<ConfigEntries>, String> {
        let name = crate::env::DATALIB_DAG_CONFIG_ENTRIES;
        let Some(json) = std::env::var_os(name) else {
            return Ok(None);
        };
        let json = json
            .into_string()
            .map_err(|_| format!("{name} is not UTF-8"))?;
        serde_json::from_str(&json)
            .map(Some)
            .map_err(|e| format!("{name} is not the config's entries: {e}"))
    }
}
