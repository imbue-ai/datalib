//! Raw-store schema for the Facebook export provider: how an export file
//! becomes a table name, the one CAS edge table, and the uuid namespace.
//! Every JSON file in the export lands as its own table (one row per
//! record), so the table names are mechanical rather than a manifest —
//! except Messenger's, whose conversations all land in two tables
//! (`messenger.rs`).

use datalib_etl_macros::CasEdgeRow;
use datalib_store_meta::Migration;
use uuid::Uuid;

/// The tables the render side reads, each pinned by a test to the
/// [`canonical_table`] of the path Facebook ships it at.
pub const POSTS_TABLE: &str = "your_facebook_activity_posts_your_posts_check_ins_photos_and_videos";
pub const OTHER_POSTS_TABLE: &str =
    "your_facebook_activity_posts_posts_on_other_pages_and_profiles";
pub const ALBUMS_TABLE: &str = "your_facebook_activity_posts_album";
pub const COMMENTS_TABLE: &str = "your_facebook_activity_comments_and_reactions_comments";
pub const REACTIONS_TABLE: &str =
    "your_facebook_activity_comments_and_reactions_likes_and_reactions";
pub const FRIENDS_TABLE: &str = "connections_friends_your_friends";
pub const PROFILE_TABLE: &str = "personal_information_profile_information_profile_information";
pub const GROUP_POSTS_TABLE: &str = "your_facebook_activity_groups_group_posts_and_comments";
pub const GROUP_COMMENTS_TABLE: &str = "your_facebook_activity_groups_your_comments_in_groups";
pub const GROUPS_JOINED_TABLE: &str =
    "your_facebook_activity_groups_your_group_membership_activity";
pub const POST_EDITS_TABLE: &str = "your_facebook_activity_posts_edits_you_made_to_posts";
pub const COMMENT_EDITS_TABLE: &str =
    "your_facebook_activity_comments_and_reactions_your_comment_edits";

/// The folders a JSON export has at its root, in both its formats. The
/// render makes pages of the files in them, so a folder added here is one
/// whose files may be shown.
pub const EXPORT_FOLDERS: &[&str] = &[
    "ads_information",
    "apps_and_websites_off_of_facebook",
    "connections",
    "logged_information",
    "personal_information",
    "preferences",
    SECURITY_FOLDER,
    ACTIVITY_FOLDER,
];
/// It holds cookies that sign in to the account.
pub const SECURITY_FOLDER: &str = "security_and_login_information";
/// What the account itself did.
pub const ACTIVITY_FOLDER: &str = "your_facebook_activity";

/// What the account wrote or reacted to, and who it befriended. An older
/// export gives some of these records an `fbid` and a newer one none, so
/// none is ever keyed by it. Each is known by the second it was made in,
/// the one field an edit, a rename or a new format leaves alone; but for a
/// reaction, which comes as two records of one second.
pub const NEVER_BY_FBID: &[&str] = &[
    POSTS_TABLE,
    OTHER_POSTS_TABLE,
    GROUP_POSTS_TABLE,
    COMMENTS_TABLE,
    GROUP_COMMENTS_TABLE,
    POST_EDITS_TABLE,
    COMMENT_EDITS_TABLE,
    FRIENDS_TABLE,
    REACTIONS_TABLE,
];

/// One row per Messenger conversation, keyed by its id; and one per
/// message, keyed `<thread id>:<timestamp_ms>:<n>`. No export path names
/// these, so no `canonical_table` can collide with them.
pub const MESSENGER_THREADS_TABLE: &str = "messenger_threads";
pub const MESSENGER_MESSAGES_TABLE: &str = "messenger_messages";

/// Each rung runs once on a store from before it; the README beside the
/// etl crate (§"The migration ladder") has the rules.
pub const LADDER: &[Migration] = &[
    Migration {
        version: 1,
        name: "Messenger conversations move to messenger_threads and messenger_messages",
        apply: |conn| Box::pin(super::migrate::messenger_tables(conn)),
    },
    Migration {
        version: 2,
        name: "albums are keyed by their media folder's id",
        apply: |conn| Box::pin(super::migrate::rekey_albums(conn)),
    },
    Migration {
        version: 3,
        name: "posts, comments, edits, reactions and friends are not keyed by fbid",
        apply: |conn| Box::pin(super::migrate::rekey_without_fbid(conn)),
    },
];

/// `media_blobs` — the CAS edge from a record (`owner_id`, its row id)
/// to each media file it references, named by the export-relative `uri`
/// exactly as the JSON spells it (`name`).
#[derive(Debug, Clone, CasEdgeRow)]
#[cas_edge_row(table = "media_blobs")]
pub struct MediaBlobRow {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub blake3: Option<String>,
}

/// What the `ingested_files` scope of a record table starts with; the
/// table's name follows.
pub const CHUNK_SCOPE: &str = "facebook/";

/// The tables every store has: the media edge, and `ingested_files`,
/// which names the chunk files each record table was last read from.
pub fn store_ddl() -> Vec<String> {
    use datalib_etl::blob_cas::CasEdgeRow as _;
    use datalib_etl::bulk::BulkUpsertable as _;
    let mut out = MediaBlobRow::all_ddl();
    out.push(datalib_etl::doltlite_raw::bookkeeping_ddl_for(
        MediaBlobRow::TABLE,
    ));
    out.push(datalib_etl_files::file_checkpoint::INGESTED_FILES_DDL.to_string());
    out
}

/// The raw table for an export file, from its path relative to the
/// export root. The trailing `_<digits>` it drops is the chunk index
/// Facebook splits a long file on
/// (`your_posts__check_ins__photos_and_videos_1.json`, `album/0.json`),
/// and every chunk belongs in the one table.
pub use datalib_etl_files::export_files::table_name as canonical_table;

pub fn facebook_ns() -> Uuid {
    Uuid::new_v5(&Uuid::NAMESPACE_DNS, b"facebook.datalib")
}

pub fn ns_id(recipe: &str) -> String {
    Uuid::new_v5(&facebook_ns(), recipe.as_bytes())
        .as_hyphenated()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_render_tables_are_the_export_paths() {
        assert_eq!(
            canonical_table(
                "your_facebook_activity/posts/your_posts__check_ins__photos_and_videos_1.json"
            ),
            POSTS_TABLE
        );
        assert_eq!(
            canonical_table("your_facebook_activity/posts/posts_on_other_pages_and_profiles.json"),
            OTHER_POSTS_TABLE
        );
        assert_eq!(
            canonical_table("your_facebook_activity/posts/album/0.json"),
            ALBUMS_TABLE
        );
        assert_eq!(
            canonical_table("your_facebook_activity/posts/album/1.json"),
            ALBUMS_TABLE
        );
        assert_eq!(
            canonical_table("your_facebook_activity/comments_and_reactions/comments.json"),
            COMMENTS_TABLE
        );
        assert_eq!(
            canonical_table(
                "your_facebook_activity/comments_and_reactions/likes_and_reactions_1.json"
            ),
            REACTIONS_TABLE
        );
        assert_eq!(
            canonical_table(
                "your_facebook_activity/comments_and_reactions/likes_and_reactions.json"
            ),
            REACTIONS_TABLE
        );
        assert_eq!(
            canonical_table("connections/friends/your_friends.json"),
            FRIENDS_TABLE
        );
        assert_eq!(
            canonical_table("your_facebook_activity/groups/group_posts_and_comments.json"),
            GROUP_POSTS_TABLE
        );
        assert_eq!(
            canonical_table("your_facebook_activity/groups/your_comments_in_groups.json"),
            GROUP_COMMENTS_TABLE
        );
        assert_eq!(
            canonical_table("your_facebook_activity/groups/your_group_membership_activity.json"),
            GROUPS_JOINED_TABLE
        );
        assert_eq!(
            canonical_table("your_facebook_activity/posts/edits_you_made_to_posts.json"),
            POST_EDITS_TABLE
        );
        assert_eq!(
            canonical_table(
                "your_facebook_activity/comments_and_reactions/your_comment_edits.json"
            ),
            COMMENT_EDITS_TABLE
        );
        assert_eq!(
            canonical_table("personal_information/profile_information/profile_information.json"),
            PROFILE_TABLE
        );
    }

    #[test]
    fn a_trailing_word_that_is_not_a_chunk_index_stays() {
        assert_eq!(
            canonical_table("ads_information/story_views_in_past_7_days.json"),
            "ads_information_story_views_in_past_7_days"
        );
        assert_eq!(
            canonical_table("security_and_login_information/where_you're_logged_in.json"),
            "security_and_login_information_where_you_re_logged_in"
        );
        assert_eq!(canonical_table("7.json"), "t_7");
    }

    #[test]
    fn namespace_is_stable() {
        assert_eq!(ns_id("post:a"), ns_id("post:a"));
        assert_ne!(ns_id("post:a"), ns_id("post:b"));
        assert_eq!(ns_id("x").len(), 36);
    }
}
