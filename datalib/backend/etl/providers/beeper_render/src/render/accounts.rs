//! The accounts Beeper bridges, as levels of the Library tree. Beeper
//! signs one person in to several networks, each an account its app lists
//! on its own, and each chat is on exactly one of them: so an account is
//! a place under the source, and its chats sit in it.

use std::collections::{BTreeMap, BTreeSet};

use datalib_schema::data_nodes::DataNodeRow;

use super::ids;
use super::normalize::network_label;
use super::parse::Room;

/// The render unit every account is emitted under. It reads the rooms
/// whole, since each room names its account.
pub const ACCOUNTS_RENDER_UNIT: &str = "accounts";
pub const ACCOUNTS_READ: &[&str] = &["threads"];

/// What each account is called: its network's name, and where the source
/// holds two accounts on one network, the login after the bridge's name in
/// its id (`Slack T1701D-U0PICARD`), so the two can be told apart.
pub fn names<'r>(rooms: impl IntoIterator<Item = &'r Room>) -> BTreeMap<String, String> {
    let accounts: BTreeSet<(&str, &str)> = rooms
        .into_iter()
        .filter_map(|r| Some((r.network.as_str(), r.account_id.as_deref()?)))
        .collect();
    let mut on_network: BTreeMap<&str, usize> = BTreeMap::new();
    for (network, _) in &accounts {
        *on_network.entry(network).or_default() += 1;
    }
    accounts
        .iter()
        .map(|&(network, account)| {
            let label = network_label(network);
            let name = match on_network[network] {
                1 => label.to_string(),
                _ => format!("{label} {}", login_of(account)),
            };
            (account.to_string(), name)
        })
        .collect()
}

/// The part of an `index.db` account id after its bridge's name:
/// `T1701D-U0PICARD` of `slackgo.T1701D-U0PICARD`, `ba_TNG` of
/// `local-signal_ba_TNG`; the whole id when it is the bridge's name alone.
fn login_of(account_id: &str) -> &str {
    account_id
        .split_once(['.', '_'])
        .map_or(account_id, |(_bridge, login)| login)
}

/// The account's node. Like Slack's workspaces it owns itself: each is
/// emitted once ([`nodes`]), and a chat only says where it sits.
pub fn node(source_id: &str, account_id: &str, name: &str) -> DataNodeRow {
    let id = ids::account(source_id, account_id);
    DataNodeRow::new("", id.uuid, source_id, crate::kinds::ACCOUNT)
        .named(Some(name.to_string()))
        .upstream(id.entity_kind, id.natural_key, account_id.to_string())
        .place()
        .owning_itself()
}

/// Every account a room this source renders is on, each once.
pub fn nodes(source_id: &str, names: &BTreeMap<String, String>) -> Vec<DataNodeRow> {
    names
        .iter()
        .map(|(account, name)| node(source_id, account, name))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room(network: &str, account: &str) -> Room {
        Room {
            room_uuid: format!("!{account}"),
            network: network.into(),
            native_room_id: format!("!{account}"),
            external_room_id: None,
            external_workspace_id: None,
            account_id: Some(account.into()),
            title: None,
            is_dm: false,
            source_url: None,
        }
    }

    /// An account is called by its network, and by its login too where
    /// the source holds a second account on that network.
    #[test]
    fn an_account_is_named_for_its_network_and_its_login_when_shared() {
        let rooms = [
            room("signal", "local-signal_ba_TNG"),
            room("signal", "local-signal_ba_TNG"),
            room("slack", "slackgo.T1701D-U0PICARD"),
            room("slack", "slackgo.T1701D-U0RIKER"),
            room("googlechat", "googlechat"),
        ];
        let names = names(&rooms);
        assert_eq!(
            names.into_iter().collect::<Vec<_>>(),
            [
                ("googlechat".to_string(), "Google Chat".to_string()),
                ("local-signal_ba_TNG".to_string(), "Signal".to_string()),
                (
                    "slackgo.T1701D-U0PICARD".to_string(),
                    "Slack T1701D-U0PICARD".to_string()
                ),
                (
                    "slackgo.T1701D-U0RIKER".to_string(),
                    "Slack T1701D-U0RIKER".to_string()
                ),
            ]
        );
    }
}
