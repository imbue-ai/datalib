//! Notion entity ids. Notion's page, discussion and comment ids are
//! UUIDs it mints, unique across the service, so the scope is
//! provider-global. Each is a row's backpointer; `datalib_nodes.uuid` is
//! minted from it through `datalib_id`.

use datalib_id::{composite_key, IdNamespace, Identity, Minter};
use datalib_time::{record_stamp_ms, RecordStampPrecision};

pub const ID_NAMESPACE: IdNamespace = IdNamespace::Notion;

pub const KIND_PAGE: &str = "page";
pub const KIND_DISCUSSION: &str = "discussion";
pub const KIND_DATABASE: &str = "database";
pub const KIND_COMMENT: &str = "comment";
pub const KIND_USER: &str = "user";
pub const KIND_PEOPLE: &str = "people";
pub const KIND_HEADING: &str = "heading";
pub const KIND_OPENING: &str = "opening";

/// Millis: a stamp here is the record's own string, read back whole
/// by `record_stamp_ms`, so nothing is rounded away.
const IDS: Minter = Minter::new(ID_NAMESPACE, RecordStampPrecision::Millis);

fn stamp(created_time: Option<&str>) -> Option<i64> {
    created_time.and_then(record_stamp_ms)
}

/// `created_time` is the page's own, as the row stores it.
pub fn page(source_id: &str, page_id: &str, created_time: Option<&str>) -> Identity {
    IDS.mint(
        source_id,
        KIND_PAGE,
        page_id.to_string(),
        stamp(created_time),
    )
}

/// No stamp: a thread's `created_at` is its first comment's.
pub fn discussion(source_id: &str, discussion_id: &str) -> Identity {
    IDS.mint(source_id, KIND_DISCUSSION, discussion_id.to_string(), None)
}

/// No stamp: a database is a container, and its rows carry the times.
pub fn database(source_id: &str, database_id: &str) -> Identity {
    IDS.mint(source_id, KIND_DATABASE, database_id.to_string(), None)
}

pub fn comment(source_id: &str, comment_id: &str, created_time: Option<&str>) -> Identity {
    IDS.mint(
        source_id,
        KIND_COMMENT,
        comment_id.to_string(),
        stamp(created_time),
    )
}

/// The account's card, by the handle it goes by. No stamp: a person
/// carries no time of their own.
pub fn user(source_id: &str, handle: &str) -> Identity {
    IDS.mint(source_id, KIND_USER, handle.to_string(), None)
}

/// A heading in a page, by the key its render gives it: the page's id
/// and what the heading says. No stamp: a heading has no time of its own.
pub fn heading(source_id: &str, natural_key: String) -> Identity {
    IDS.mint(source_id, KIND_HEADING, natural_key, None)
}

/// What a page or a thread shows above its first part: `of_kind` is
/// [`KIND_PAGE`] or [`KIND_DISCUSSION`], `of_id` Notion's id. No stamp:
/// it has no time of its own.
pub fn opening(source_id: &str, of_kind: &str, of_id: &str) -> Identity {
    IDS.mint(
        source_id,
        KIND_OPENING,
        composite_key(&[of_kind, of_id]),
        None,
    )
}

/// The source's one `People` place.
pub fn people(source_id: &str) -> Identity {
    IDS.mint(source_id, KIND_PEOPLE, String::new(), None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_id::{entity_id_str, stamp_of};

    const AT: Option<&str> = Some("2023-11-14T22:13:20.000Z");

    #[test]
    fn natural_key_regenerates_the_uuid() {
        for got in [
            page("src", "p", AT),
            discussion("src", "d"),
            database("src", "db"),
            comment("src", "c", AT),
            user("src", "email:picard@enterprise.test"),
            people("src"),
            opening("src", KIND_PAGE, "p"),
        ] {
            assert_eq!(
                got.uuid,
                entity_id_str(
                    ID_NAMESPACE,
                    "src",
                    None,
                    got.entity_kind,
                    &got.natural_key,
                    got.at,
                ),
            );
        }
    }

    #[test]
    fn kinds_separate_the_same_notion_id() {
        assert_ne!(page("src", "x", AT).uuid, comment("src", "x", AT).uuid);
        assert_ne!(page("src", "x", None).uuid, discussion("src", "x").uuid);
        assert_ne!(
            opening("src", KIND_PAGE, "x").uuid,
            opening("src", KIND_DISCUSSION, "x").uuid
        );
    }

    #[test]
    fn pages_and_comments_carry_their_stamp_and_threads_none() {
        assert_eq!(
            stamp_of(&page("src", "p", AT).uuid),
            Some(1_700_000_000_000)
        );
        assert_eq!(
            stamp_of(&comment("src", "c", AT).uuid),
            Some(1_700_000_000_000)
        );
        assert_eq!(stamp_of(&discussion("src", "d").uuid), None);
    }
}
