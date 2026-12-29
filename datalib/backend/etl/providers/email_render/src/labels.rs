//! An account's mailboxes as places: a JMAP mailbox under its parent, a
//! Gmail label or an mbox's under the label its name says it is in.

use std::collections::{BTreeMap, HashMap};

use datalib_etl_email::ingest::labels;
use datalib_etl_email::mailbox_labels::MailboxNode;
use datalib_etl_organize::Row;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};

use crate::{ids, kinds};

/// A row of `mailboxes`, as what resolves a label's path takes it.
pub fn mailbox(row: &Row) -> MailboxNode {
    MailboxNode {
        id: row.key().to_string(),
        name: row.get("name").unwrap_or_default().to_string(),
        parent_id: row.get("parent_id").map(String::from),
    }
}

/// The name a mailbox's label chip shows; none for one that says
/// nothing on a single email. Gmail's All Mail (a Takeout label) holds
/// every message; Fastmail's Archive, the same role, is a real folder.
pub fn chip_name(row: &Row) -> Option<String> {
    match (row.get("name"), row.get("role")) {
        (Some("All Mail"), Some("archive")) => None,
        (name, _) => name.filter(|n| !n.is_empty()).map(String::from),
    }
}

/// The JMAP keywords a person reads as labels, in a fixed order: Gmail's
/// Starred and Important arrive as `$flagged` and `$important`.
pub fn flags(keywords: &[Row]) -> Vec<String> {
    [("$flagged", "Starred"), ("$important", "Important")]
        .into_iter()
        .filter(|(k, _)| keywords.iter().any(|row| row.get("keyword") == Some(k)))
        .map(|(_, label)| label.to_string())
        .collect()
}

pub fn node(source_id: &str, account_id: &str, mailbox_id: &str) -> DataNodeRow {
    let id = ids::mailbox(source_id, account_id, mailbox_id);
    DataNodeRow::new(id.uuid, source_id, kinds::EMAIL_LABEL)
        .upstream(id.entity_kind, id.natural_key, account_id.to_string())
        .place()
}

/// Every one of an account's mailboxes, an empty one too as the mail client
/// lists it, and the labels that are only a part of others' names.
pub fn tree(source_id: &str, account: &DataNodeRow, mailboxes: &[MailboxNode]) -> Vec<DataNodeRow> {
    let account_id = account.upstream_account.as_deref().unwrap_or_default();
    let all = Mailboxes {
        source_id,
        account_id,
        by_id: mailboxes.iter().map(|m| (m.id.as_str(), m)).collect(),
        slashed: mailboxes
            .iter()
            .filter(|m| nests_by_slash(account_id, &m.id))
            .map(|m| (m.name.as_str(), m))
            .collect(),
    };
    let mut out: BTreeMap<String, DataNodeRow> = BTreeMap::new();
    for mailbox in mailboxes {
        let mut at = Lineage::top().below(account);
        for node in all.path(mailbox) {
            let node = node.under(&at);
            at = at.below(&node);
            out.entry(node.uuid.clone()).or_insert(node);
        }
    }
    out.into_values().collect()
}

/// Whether a mailbox's `/` means nesting: Gmail's labels and the
/// name-keyed ones of an mbox or Apple Mail. A JMAP mailbox nests by
/// `parentId`, and a `/` in its name is just a character.
fn nests_by_slash(account_id: &str, mailbox_id: &str) -> bool {
    mailbox_id.starts_with(&labels::gmail_mailbox_prefix(account_id))
        || mailbox_id.starts_with(labels::NAME_KEYED_PREFIX)
}

struct Mailboxes<'a> {
    source_id: &'a str,
    account_id: &'a str,
    by_id: HashMap<&'a str, &'a MailboxNode>,
    /// Those whose `/` means nesting, by name.
    slashed: HashMap<&'a str, &'a MailboxNode>,
}

impl Mailboxes<'_> {
    fn node(&self, mailbox: &MailboxNode, name: &str) -> DataNodeRow {
        let node = node(self.source_id, self.account_id, &mailbox.id);
        node.named((!name.is_empty()).then(|| name.to_string()))
    }

    /// The labels from the top down to `mailbox`.
    fn path(&self, mailbox: &MailboxNode) -> Vec<DataNodeRow> {
        if nests_by_slash(self.account_id, &mailbox.id) {
            return self.path_of_name(mailbox);
        }
        let mut chain = vec![mailbox];
        while let Some(parent) = chain[chain.len() - 1].parent_id.as_deref() {
            let Some(parent) = self.by_id.get(parent) else {
                break;
            };
            // A mailbox that is somehow inside itself.
            if chain.iter().any(|m| m.id == parent.id) {
                break;
            }
            chain.push(parent);
        }
        let down = chain.into_iter().rev();
        down.map(|m| self.node(m, &m.name)).collect()
    }

    /// `Work/Clients/Acme` is in the label `Work/Clients`, or where the
    /// account has none of that name in a node keyed by the path, which a
    /// rename replaces.
    fn path_of_name(&self, mailbox: &MailboxNode) -> Vec<DataNodeRow> {
        let ends = mailbox.name.match_indices('/').map(|(at, _)| at);
        let mut out: Vec<DataNodeRow> = Vec::new();
        for path in ends.map(|end| &mailbox.name[..end]) {
            let name = last_segment(path);
            out.push(match self.slashed.get(path) {
                Some(held) => self.node(held, name),
                None => {
                    let id = ids::label_path(self.source_id, self.account_id, path);
                    DataNodeRow::new(id.uuid, self.source_id, kinds::EMAIL_LABEL)
                        .named(Some(name.to_string()))
                        .place()
                }
            });
        }
        out.push(self.node(mailbox, last_segment(&mailbox.name)));
        out
    }
}

fn last_segment(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raw::{KEYWORDS, MAILBOXES};

    #[test]
    fn starred_and_important_lead_in_a_fixed_order() {
        let keywords = |all: &[&str]| -> Vec<Row> {
            let row = |k: &&str| KEYWORDS.row("E1").set("keyword", k.to_string());
            all.iter().map(row).collect()
        };
        let all = keywords(&["$answered", "$important", "$flagged"]);
        assert_eq!(flags(&all), ["Starred", "Important"]);
        assert!(flags(&keywords(&["$answered"])).is_empty());
    }

    /// Gmail's All Mail says nothing about one email; Fastmail's Archive
    /// carries the same role and is a folder a person filed it in.
    #[test]
    fn all_mail_has_no_chip_and_archive_keeps_its_own() {
        let row = |name: &str| MAILBOXES.row("M1").set("name", name.to_string());
        let archive = |name| chip_name(&row(name).set("role", "archive".to_string()));
        assert_eq!(archive("All Mail"), None);
        assert_eq!(archive("Archive").as_deref(), Some("Archive"));
        let nested = chip_name(&row("Work/Projects"));
        assert_eq!(nested.as_deref(), Some("Work/Projects"));
    }
}
