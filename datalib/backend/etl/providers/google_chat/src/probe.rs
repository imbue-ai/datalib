//! Read-only account probe: whether the sign-in reaches Google Chat, and
//! the spaces a picker offers. No message is read and nothing is stored.
//! Google Chat's API says nothing of who is signed in, so the account is
//! the latchkey account the source names.

use anyhow::{anyhow, bail, Result};
use serde_json::Value;

use datalib_etl_google_chat_config::GoogleChatConfig;
use datalib_probe::{
    OnProgress, ProbeAccount, ProbeAsk, ProbeItem, ProbeItemKind, ProbeList, ProbeProgress,
    ProbeReport,
};

use crate::ingest::api;

/// More pages of spaces than anyone has; a picker stops there.
const MAX_PAGES: u64 = 50;

pub async fn probe(
    config: &GoogleChatConfig,
    ask: ProbeAsk,
    progress: OnProgress<'_>,
) -> Result<ProbeReport> {
    // Not the whole of `validate`: a picker is loaded to fill in what
    // validation asks for.
    config
        .latchkey_settings
        .validate()
        .map_err(anyhow::Error::msg)?;
    if config.api.is_none() {
        bail!(
            "this google_chat source has no `api` table, so there is no connection to test. \
             Google Chat's API is the one way in; set `api` to select it."
        );
    }
    let latchkey = &config.latchkey_settings;
    let mut spaces = Vec::new();
    let mut token: Option<String> = None;
    for page in 0..MAX_PAGES {
        let answer = api::send(api::spaces_request(token.as_deref()), latchkey)
            .await
            .map_err(|e| anyhow!("{e}"))?;
        spaces.extend(
            answer
                .get("spaces")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .cloned(),
        );
        token = answer
            .get("nextPageToken")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .map(String::from);
        if matches!(ask, ProbeAsk::Account) || token.is_none() {
            break;
        }
        progress(ProbeProgress {
            done: page + 1,
            total: None,
        });
    }
    let items = match ask {
        ProbeAsk::Account => Vec::new(),
        ProbeAsk::List(ProbeList::Conversations) => space_items(&spaces),
        ProbeAsk::List(other) => bail!("a Google Chat source has no `{}` list", other.as_str()),
    };
    Ok(ProbeReport {
        mode: "api".to_string(),
        account: ProbeAccount {
            id: latchkey.account.clone().unwrap_or_default(),
            address: latchkey.account.clone().filter(|a| a.contains('@')),
            display_name: None,
            message_estimate: None,
        },
        items,
        notes: Vec::new(),
    })
}

/// The spaces with a name, by name; a direct message or a group chat has
/// none, and is named by its people only once its members are read.
fn space_items(spaces: &[Value]) -> Vec<ProbeItem> {
    let mut items: Vec<ProbeItem> = spaces
        .iter()
        .filter_map(|s| {
            let name = s.get("name")?.as_str()?;
            let shown = s.get("displayName").and_then(Value::as_str);
            let kind = s.get("spaceType").and_then(Value::as_str);
            let title = match (shown, kind) {
                (Some(shown), _) if !shown.is_empty() => shown.to_string(),
                (_, Some("DIRECT_MESSAGE")) => "Direct message".to_string(),
                _ => "Group chat".to_string(),
            };
            Some(ProbeItem {
                title: Some(title),
                ..ProbeItem::new(name, ProbeItemKind::Conversation)
            })
        })
        .collect();
    items.sort_by_key(|i| i.title.clone().map(|t| t.to_lowercase()));
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_space_is_its_name_and_a_direct_message_says_so() {
        let items = space_items(&[
            json!({"name": "spaces/B", "displayName": "Bridge Officers", "spaceType": "SPACE"}),
            json!({"name": "spaces/D", "spaceType": "DIRECT_MESSAGE"}),
            json!({"name": "spaces/G", "spaceType": "GROUP_CHAT"}),
        ]);
        let got: Vec<(&str, &str)> = items
            .iter()
            .map(|i| (i.path.as_str(), i.title.as_deref().unwrap()))
            .collect();
        assert_eq!(
            got,
            [
                ("spaces/B", "Bridge Officers"),
                ("spaces/D", "Direct message"),
                ("spaces/G", "Group chat")
            ]
        );
    }
}
