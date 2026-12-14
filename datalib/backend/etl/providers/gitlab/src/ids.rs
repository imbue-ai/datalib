//! GitLab entity ids. An MR and a note are each keyed by the numeric `id`
//! GitLab gives it, unique across the instance, not by its project and
//! `iid`, so a renamed or moved project keeps every id in it. No account:
//! the login that fetched an MR is not on the MR.

use datalib_id::{IdNamespace, Identity};
use datalib_time::record_stamp_ms;

pub const ID_NAMESPACE: IdNamespace = IdNamespace::Gitlab;

pub const KIND_MR: &str = "merge_request";
pub const KIND_NOTE: &str = "note";
pub const KIND_PROJECT: &str = "project";
pub const KIND_USER: &str = "user";
pub const KIND_PEOPLE: &str = "people";

/// `created_at` is the stamp GitLab wrote on the record, as the row
/// stores it, so the id carries it.
fn identity(
    source_id: &str,
    entity_kind: &'static str,
    id: i64,
    created_at: Option<&str>,
) -> Identity {
    Identity::mint(
        ID_NAMESPACE,
        source_id,
        None,
        entity_kind,
        id.to_string(),
        created_at.and_then(record_stamp_ms),
    )
}

/// `id` is the MR's own `id`, not its `iid`.
pub fn merge_request(source_id: &str, id: i64, created_at: Option<&str>) -> Identity {
    identity(source_id, KIND_MR, id, created_at)
}

/// `key` is GitLab's numeric id for the project, which a rename or a
/// move keeps. No stamp: a project is a container.
pub fn project(source_id: &str, key: &str) -> Identity {
    Identity::mint(
        ID_NAMESPACE,
        source_id,
        None,
        KIND_PROJECT,
        key.to_string(),
        None,
    )
}

pub fn note(source_id: &str, id: i64, created_at: Option<&str>) -> Identity {
    identity(source_id, KIND_NOTE, id, created_at)
}

/// The signed-in user's card, by their handle. No stamp: a card is not
/// a record GitLab dated.
pub fn user(source_id: &str, handle: &str) -> Identity {
    Identity::mint(
        ID_NAMESPACE,
        source_id,
        None,
        KIND_USER,
        handle.to_string(),
        None,
    )
}

/// The place the account's card is filed under, one per source.
pub fn people(source_id: &str) -> Identity {
    Identity::mint(
        ID_NAMESPACE,
        source_id,
        None,
        KIND_PEOPLE,
        KIND_PEOPLE.to_string(),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_id::{entity_id_str, stamp_of};

    const AT: Option<&str> = Some("2023-11-14T22:13:20.000Z");

    #[test]
    fn natural_key_regenerates_the_uuid() {
        for got in [merge_request("gl", 170100017, AT), note("gl", 17, None)] {
            assert_eq!(
                got.uuid,
                entity_id_str(
                    ID_NAMESPACE,
                    "gl",
                    None,
                    got.entity_kind,
                    &got.natural_key,
                    got.at,
                ),
            );
        }
    }

    #[test]
    fn kinds_separate_the_same_number() {
        assert_ne!(merge_request("gl", 7, AT).uuid, note("gl", 7, AT).uuid);
    }

    #[test]
    fn the_stamp_is_gitlabs_created_at() {
        assert_eq!(stamp_of(&note("gl", 1, AT).uuid), Some(1_700_000_000_000));
        assert_eq!(stamp_of(&note("gl", 1, Some("")).uuid), None);
    }
}
