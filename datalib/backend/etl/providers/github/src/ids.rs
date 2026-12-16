//! GitHub entity ids. A PR and a comment are each keyed by the numeric
//! `id` GitHub gives it, not by its repository and number, so a renamed
//! or transferred repository keeps every id in it. A PR's `id` is unique
//! across GitHub, and a comment's within its API namespace — issue
//! comments, reviews and review comments are three sequences that
//! overlap — so the kind is the API namespace. No account: the login
//! that fetched a PR is not on the PR.

use datalib_id::{composite_key, IdNamespace, Identity};
use datalib_time::record_stamp_ms;

pub const ID_NAMESPACE: IdNamespace = IdNamespace::Github;

pub const KIND_PR: &str = "pull_request";
pub const KIND_ISSUE_COMMENT: &str = "issue_comment";
pub const KIND_PR_REVIEW: &str = "pr_review";
pub const KIND_PR_REVIEW_COMMENT: &str = "pr_review_comment";
pub const KIND_REPOSITORY: &str = "repository";
pub const KIND_USER: &str = "user";
pub const KIND_PEOPLE: &str = "people";
/// A part of a PR's document Datalib composes: its opening, its
/// description, a list's heading, a thread of inline comments.
pub const KIND_PR_PART: &str = "pull_request_part";

/// `created_at` is the stamp GitHub wrote on the record, as the row
/// stores it — a PR's or a comment's own, never derived — so the id
/// carries it.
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

/// `id` is the PR's own `id`, not its number.
pub fn pull_request(source_id: &str, id: i64, created_at: Option<&str>) -> Identity {
    identity(source_id, KIND_PR, id, created_at)
}

/// `key` is GitHub's numeric id for the repository, which a rename
/// keeps. No stamp: a repository is a container.
pub fn repository(source_id: &str, key: &str) -> Identity {
    Identity::mint(
        ID_NAMESPACE,
        source_id,
        None,
        KIND_REPOSITORY,
        key.to_string(),
        None,
    )
}

pub fn comment(source_id: &str, kind: &'static str, id: i64, created_at: Option<&str>) -> Identity {
    identity(source_id, kind, id, created_at)
}

/// The signed-in user's card, by their handle. No stamp: a card is not
/// a record GitHub dated.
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

/// A part of the PR whose own `id` is `id`, named by `part`
/// (`["reviews"]`, `["inline", path, line]`). The PR has no record of
/// it, so it is keyed on the PR's `id`, and has no stamp.
pub fn part(source_id: &str, id: i64, part: &[&str]) -> Identity {
    let id = id.to_string();
    let mut key = vec![id.as_str()];
    key.extend_from_slice(part);
    Identity::mint(
        ID_NAMESPACE,
        source_id,
        None,
        KIND_PR_PART,
        composite_key(&key),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_id::{entity_id_str, stamp_of};

    const AT: Option<&str> = Some("2023-11-14T22:13:20Z");

    #[test]
    fn natural_key_regenerates_the_uuid() {
        for got in [
            pull_request("gh", 17014200, AT),
            comment("gh", KIND_ISSUE_COMMENT, 7, AT),
            comment("gh", KIND_PR_REVIEW, 7, None),
        ] {
            assert_eq!(
                got.uuid,
                entity_id_str(
                    ID_NAMESPACE,
                    "gh",
                    None,
                    got.entity_kind,
                    &got.natural_key,
                    got.at,
                ),
            );
        }
    }

    /// The three comment namespaces overlap on numeric id; a PR and a
    /// comment may share a number too.
    #[test]
    fn kinds_separate_the_same_number() {
        assert_ne!(
            comment("gh", KIND_ISSUE_COMMENT, 7, AT).uuid,
            comment("gh", KIND_PR_REVIEW_COMMENT, 7, AT).uuid
        );
        assert_ne!(
            pull_request("gh", 7, AT).uuid,
            comment("gh", KIND_ISSUE_COMMENT, 7, AT).uuid
        );
    }

    #[test]
    fn the_stamp_is_githubs_created_at() {
        assert_eq!(
            stamp_of(&pull_request("gh", 1, AT).uuid),
            Some(1_700_000_000_000)
        );
        assert_eq!(stamp_of(&pull_request("gh", 1, Some("")).uuid), None);
        assert_eq!(stamp_of(&pull_request("gh", 1, None).uuid), None);
    }
}
