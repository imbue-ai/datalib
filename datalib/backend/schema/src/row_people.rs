// Who a row names besides its author, and the name it showed beside
// each: `datalib_nodes.people`, and `row_people` in the grid index, one line
// per person, with the handles of the account that holds a document. A
// row's author is its own columns (`datalib_nodes.author`, `author_handle`)
// and nowhere else. The person search terms (`To`, `Cc`, `Bcc`,
// `Mention`, `Subject`) are derived from this list, so a handle and the
// name shown beside it are written once, together.

use serde::{Deserialize, Serialize};
use strum::{EnumString, IntoStaticStr, VariantArray};

use crate::search_terms::{SearchTerm, SearchTermKind};

/// What a person is to the row that names them. Never its author, whom
/// the row's own columns name.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    EnumString,
    IntoStaticStr,
    VariantArray,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum PersonRole {
    To,
    Cc,
    Bcc,
    Mentioned,
    /// On a document's own row: someone a conversation with no title of
    /// its own is named after, as a DM's other party or a group's members.
    /// The grid's Subject cell draws them, and each gives the row a
    /// `Subject` term. Who took part, whether named after or not, is the
    /// row's `Participant` terms, which its render rolls up from the
    /// messages.
    Subject,
    /// Invited to an event, whatever they answered.
    Guest,
    /// Shown in a photo: tagged on their face, or by a person keyword.
    Pictured,
    /// Reacted to it, with the name shown beside the reaction.
    Reacted,
    /// On a document's own row: a handle the account that holds the
    /// document goes by. The index reads these as `me`
    /// (`account_handles`), and a source's account handles as one person.
    Account,
}

impl PersonRole {
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// `None` for a spelling this build does not know.
    pub fn parse(s: &str) -> Option<Self> {
        s.parse().ok()
    }

    /// The search term a person in this role gives the row.
    fn term_kind(self) -> Option<SearchTermKind> {
        match self {
            PersonRole::To => Some(SearchTermKind::To),
            PersonRole::Cc => Some(SearchTermKind::Cc),
            PersonRole::Bcc => Some(SearchTermKind::Bcc),
            PersonRole::Mentioned => Some(SearchTermKind::Mention),
            PersonRole::Subject => Some(SearchTermKind::Subject),
            PersonRole::Guest => Some(SearchTermKind::Participant),
            PersonRole::Pictured => Some(SearchTermKind::Pictured),
            PersonRole::Reacted | PersonRole::Account => None,
        }
    }
}

/// One person a row names: their handle where the source gave one, and
/// the name shown beside it where it showed one.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RowPerson {
    pub role: PersonRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl RowPerson {
    /// `None` when there is neither a handle nor a name. A blank name is
    /// no name.
    pub fn new(role: PersonRole, handle: Option<String>, name: Option<&str>) -> Option<Self> {
        let name = name.map(str::trim).filter(|n| !n.is_empty());
        if handle.is_none() && name.is_none() {
            return None;
        }
        Some(RowPerson {
            role,
            handle,
            name: name.map(str::to_string),
        })
    }

    /// The term this person gives the row: their handle; for a subject,
    /// a guest or someone in a photo with none, the name shown, which is
    /// what the page draws.
    /// A recipient or a mention with no handle has nothing to match
    /// exactly, and gives none; a reactor and the account give none.
    pub fn term(&self) -> Option<SearchTerm> {
        let kind = self.role.term_kind()?;
        let value = match (&self.handle, self.role) {
            (Some(handle), _) => handle.clone(),
            (None, PersonRole::Subject | PersonRole::Guest | PersonRole::Pictured) => {
                self.name.clone()?
            }
            (None, _) => return None,
        };
        Some(SearchTerm::new(kind, value))
    }
}

/// A row's people as `datalib_nodes.people` holds them: a JSON array, sorted
/// and each once, so an unchanged row writes the same bytes. `None` for
/// nobody.
pub fn encode_people(people: impl IntoIterator<Item = RowPerson>) -> Option<String> {
    let set: std::collections::BTreeSet<RowPerson> = people.into_iter().collect();
    (!set.is_empty()).then(|| serde_json::to_string(&set).expect("people serialize"))
}

/// `Err` for a list this build cannot read, such as a role it does not
/// know.
pub fn decode_people(json: &str) -> Result<Vec<RowPerson>, String> {
    serde_json::from_str(json).map_err(|e| format!("people {json:?}: {e}"))
}

/// The index's table of every person each row's `people` names, with the
/// name shown beside them; its author is on the row (`nodes_by_author`
/// reads them). Written and deleted with the row's terms
/// (`datalib_etl_render::search_terms`), so a row added or removed changes
/// only its own lines. `role` is a [`PersonRole`] spelling.
pub const ROW_PEOPLE_DDL: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS row_people (row_id INTEGER NOT NULL, role TEXT NOT NULL, \
     handle TEXT, name TEXT)",
    "CREATE INDEX IF NOT EXISTS row_people_by_row ON row_people (row_id)",
    "CREATE INDEX IF NOT EXISTS row_people_by_handle ON row_people (handle, name)",
    // The numbers that may be one, read by the last digits they share
    // (`datalib_handle::SHARED_DIGITS`), as the cards' are.
    "CREATE INDEX IF NOT EXISTS row_people_by_last_digits ON row_people (substr(handle, -7)) \
     WHERE substr(handle, 1, 4) = 'tel:'",
    // Each document's account handles, which `account_handles` gathers.
    "CREATE INDEX IF NOT EXISTS row_people_accounts ON row_people (handle, row_id) \
     WHERE role = 'account'",
];

/// The source of each row [`ROW_PEOPLE_DDL`] holds a line of, by the row's
/// id: how often a source showed a name reads it here rather than from
/// `datalib_nodes`, whose rows are so wide that each one read is a page
/// from the disk. Apart from `row_people`, and a part of the index's file
/// of its own, so that adding it refills it alone.
pub const ROW_SOURCES_DDL: &str = "CREATE TABLE IF NOT EXISTS row_sources (\
     row_id INTEGER PRIMARY KEY, source_id TEXT NOT NULL)";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strum_and_serde_agree() {
        for role in PersonRole::VARIANTS {
            let json = serde_json::to_string(role).unwrap();
            assert_eq!(json, format!("\"{}\"", role.as_str()));
            assert_eq!(PersonRole::parse(role.as_str()), Some(*role));
        }
    }

    fn person(role: PersonRole, handle: Option<&str>, name: Option<&str>) -> RowPerson {
        RowPerson::new(role, handle.map(str::to_string), name).unwrap()
    }

    /// The list is a set: written in any order, once each, it reads back
    /// the same, so an unchanged row writes the same bytes.
    #[test]
    fn people_are_one_sorted_set_and_read_back() {
        let riker = person(
            PersonRole::To,
            Some("email:riker@e.org"),
            Some("Will Riker"),
        );
        let data = person(PersonRole::Cc, Some("email:data@e.org"), None);
        let one = encode_people([riker.clone(), data.clone(), riker.clone()]).unwrap();
        let other = encode_people([data.clone(), riker.clone()]).unwrap();
        assert_eq!(one, other);
        assert_eq!(decode_people(&one).unwrap(), [riker, data]);
        assert_eq!(encode_people([]), None);
    }

    /// A role a newer build wrote is refused by name, never read as
    /// another.
    #[test]
    fn a_role_this_build_does_not_know_is_refused() {
        let err = decode_people(r#"[{"role":"reviewer","handle":"x:y"}]"#).unwrap_err();
        assert!(err.contains("reviewer"), "{err}");
    }

    /// A recipient or mention is found by handle alone; a subject with no
    /// handle is found by the name the chat showed, as the Subject cell
    /// draws them; someone with neither is nobody.
    #[test]
    fn each_role_gives_its_term() {
        let terms: Vec<(SearchTermKind, String)> = [
            person(PersonRole::To, Some("email:a@e.org"), Some("A")),
            person(PersonRole::Bcc, None, Some("B")),
            person(PersonRole::Mentioned, Some("slack:T/U1"), None),
            person(PersonRole::Subject, Some("tel:+12025550101"), Some("Troi")),
            person(PersonRole::Subject, None, Some("Guinan")),
            person(PersonRole::Reacted, Some("tel:+12025550102"), Some("Data")),
            person(PersonRole::Account, Some("me:self"), None),
        ]
        .iter()
        .filter_map(RowPerson::term)
        .map(|t| (t.kind, t.value))
        .collect();
        assert_eq!(
            terms,
            [
                (SearchTermKind::To, "email:a@e.org".to_string()),
                (SearchTermKind::Mention, "slack:T/U1".to_string()),
                (SearchTermKind::Subject, "tel:+12025550101".to_string()),
                (SearchTermKind::Subject, "Guinan".to_string()),
            ]
        );
        assert_eq!(RowPerson::new(PersonRole::To, None, Some("  ")), None);
    }

    /// The partial index the account lines are read through names the
    /// role as this build spells it.
    #[test]
    fn the_account_index_names_the_accounts_role() {
        let wanted = format!("WHERE role = '{}'", PersonRole::Account.as_str());
        assert!(
            ROW_PEOPLE_DDL.iter().any(|d| d.contains(&wanted)),
            "{wanted}"
        );
    }

    /// The people of a conversation it is named after are its subject, the
    /// word the term they give it and the grid's Subject cell use; a render
    /// that still says `member` wrote before the word was one.
    #[test]
    fn a_conversations_named_after_are_its_subject() {
        assert_eq!(PersonRole::Subject.as_str(), "subject");
        assert_eq!(PersonRole::parse("member"), None);
        let json = encode_people([person(PersonRole::Subject, None, Some("Guinan"))]).unwrap();
        assert_eq!(json, r#"[{"role":"subject","name":"Guinan"}]"#);
    }
}
