//! Raw-store schema for the GitLab provider.

use datalib_etl::blob_cas::CasEdgeRow;
use datalib_etl::bulk::BulkUpsertable;
use datalib_etl::doltlite_raw::{self as dr, Migration, WirePayload, WirePayloadRow};
use datalib_etl_forge_ingest_common::{
    media, numeric_id, opt_str, rung_listed_minus_held, LISTED_DDL,
};
use datalib_etl_macros::{CasEdgeRow, WirePayloadRow};
use datalib_sql::sql;
use serde_json::Value;

/// Names of the entity tables, in the order they should be iterated
/// for full-table operations (truncate, full-DDL composition, etc.).
pub const DATA_TABLES: &[&str] = &[
    "self_identity",
    "merge_requests",
    "discussions",
    ATTACHMENTS,
    REMOTE_MEDIA,
];

pub const ATTACHMENTS: &str = "gitlab_attachments";
pub const REMOTE_MEDIA: &str = "gitlab_remote_media";

/// `gitlab_attachments` — an edge from a merge request to an image
/// uploaded to its description or a note (`super::uploads`), keyed by the
/// URL its project's `/uploads/…` path names. The download fetches each
/// as the source's own account.
#[derive(Debug, Clone, CasEdgeRow)]
#[cas_edge_row(table = "gitlab_attachments")]
pub struct GitlabAttachmentRow {
    pub id: String,
    pub merge_request_id: String,
    pub url: String,
    pub blake3: Option<String>,
}

/// `gitlab_remote_media` — an edge from a merge request to an image its
/// bodies load from another host (`datalib_etl::remote_media`), fetched
/// once a person lets it load.
#[derive(Debug, Clone, CasEdgeRow)]
#[cas_edge_row(table = "gitlab_remote_media")]
pub struct GitlabRemoteMediaRow {
    pub id: String,
    pub merge_request_id: String,
    pub url: String,
    pub blake3: Option<String>,
}

/// Per-fetch volatile fields split out of the `self_identity` content
/// payload into its sidecar (see
/// [`datalib_etl::doltlite_raw::split_volatile`]). `GET /user` answers
/// with `local_time` — the clock in the user's timezone at the instant
/// of the request — so leaving it in the content payload makes the one
/// row in this table differ on every single sync, forever. The
/// timezone it is rendered in *is* information and stays; the reading
/// of the clock is not.
pub const SELF_IDENTITY_VOLATILE_PATHS: &[dr::VolatilePath] = &[&["local_time"]];

/// `self_identity` — the authenticated GitLab user (the result of
/// `GET /user`), one row per account the source has signed in as.
/// Nothing removes a row.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "self_identity")]
pub struct SelfIdentityRow {
    pub id_and_payload: WirePayload,
    pub username: Option<String>,
    pub web_url: Option<String>,
}

impl SelfIdentityRow {
    pub fn from_payload(payload: &Value) -> anyhow::Result<Self> {
        let id = numeric_id(payload, "/user response")?;
        Ok(Self {
            id_and_payload: WirePayload {
                id,
                payload: serde_json::to_string(payload)?,
            },
            username: opt_str(payload, "username"),
            web_url: opt_str(payload, "web_url"),
        })
    }
}

/// `merge_requests` — one row per discovered merge request.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "merge_requests")]
pub struct MergeRequestRow {
    pub id_and_payload: WirePayload,
    pub project_full_path: String,
    pub mr_iid: i64,
    pub state: Option<String>,
    pub web_url: Option<String>,
    pub head_sha: Option<String>,
    pub base_sha: Option<String>,
    pub start_sha: Option<String>,
    pub source_branch: Option<String>,
    pub target_branch: Option<String>,
    pub updated_at: Option<String>,
    pub merged_at: Option<String>,
}

impl MergeRequestRow {
    pub fn from_payload(
        project_full_path: &str,
        mr_iid: u32,
        payload: &Value,
    ) -> anyhow::Result<Self> {
        let diff_refs = payload.get("diff_refs");
        Ok(Self {
            id_and_payload: WirePayload {
                id: mr_pk_recipe(project_full_path, mr_iid),
                payload: serde_json::to_string(payload)?,
            },
            project_full_path: project_full_path.to_string(),
            mr_iid: mr_iid as i64,
            state: opt_str(payload, "state"),
            web_url: opt_str(payload, "web_url"),
            head_sha: diff_refs.and_then(|d| opt_str(d, "head_sha")),
            base_sha: diff_refs.and_then(|d| opt_str(d, "base_sha")),
            start_sha: diff_refs.and_then(|d| opt_str(d, "start_sha")),
            source_branch: opt_str(payload, "source_branch"),
            target_branch: opt_str(payload, "target_branch"),
            updated_at: opt_str(payload, "updated_at"),
            merged_at: opt_str(payload, "merged_at"),
        })
    }
}

/// Index on `merge_requests(project_full_path, mr_iid)` — supports
/// the project-scoped lookups render uses to walk all MRs under a
/// given project without scanning.
pub const MERGE_REQUESTS_BY_PROJ_INDEX_DDL: &str =
    "CREATE INDEX IF NOT EXISTS merge_requests_by_proj ON merge_requests(project_full_path, mr_iid)";

/// `discussions` — one row per discussion thread on an MR.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "discussions")]
pub struct DiscussionRow {
    pub id_and_payload: WirePayload,
    pub project_full_path: String,
    pub mr_iid: i64,
    pub discussion_id: String,
    pub individual_note: Option<i64>,
    pub max_note_updated_at: Option<String>,
}

impl DiscussionRow {
    pub fn from_payload(
        project_full_path: &str,
        mr_iid: u32,
        payload: &Value,
    ) -> anyhow::Result<Self> {
        let discussion_id = payload
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("discussion missing id"))?
            .to_string();
        let max_note_updated_at = payload
            .get("notes")
            .and_then(|v| v.as_array())
            .and_then(|arr| {
                arr.iter()
                    .filter_map(|n| n.get("updated_at").and_then(|v| v.as_str()))
                    .max()
                    .map(String::from)
            });
        Ok(Self {
            id_and_payload: WirePayload {
                id: discussion_pk_recipe(project_full_path, mr_iid, &discussion_id),
                payload: serde_json::to_string(payload)?,
            },
            project_full_path: project_full_path.to_string(),
            mr_iid: mr_iid as i64,
            discussion_id,
            individual_note: payload
                .get("individual_note")
                .and_then(|v| v.as_bool())
                .map(|b| b as i64),
            max_note_updated_at,
        })
    }
}

/// Index on `discussions(project_full_path, mr_iid)` — supports the
/// "all discussions for one MR" scan that render uses to assemble
/// the per-MR rendered thread.
pub const DISCUSSIONS_BY_MR_INDEX_DDL: &str =
    "CREATE INDEX IF NOT EXISTS discussions_by_mr ON discussions(project_full_path, mr_iid)";

/// Recipe for the [`MERGE_REQUESTS_DDL`] primary key.
pub fn mr_pk_recipe(project_full_path: &str, mr_iid: u32) -> String {
    format!("{project_full_path}!{mr_iid}")
}

/// Recipe for the [`DISCUSSIONS_DDL`] primary key.
pub fn discussion_pk_recipe(project_full_path: &str, mr_iid: u32, discussion_id: &str) -> String {
    format!("{project_full_path}!{mr_iid}#{discussion_id}")
}

/// The raw store's migration ladder (etl/README.md §"The migration
/// ladder").
pub const LADDER: &[Migration] = &[
    Migration {
        version: 1,
        name: "what is held is the sidecar's held_version; the listing cursors are coverage",
        apply: |conn| {
            Box::pin(rung_listed_minus_held(
                conn,
                MergeRequestRow::TABLE,
                super::stamp,
            ))
        },
    },
    Migration {
        version: 2,
        name: "the images each stored merge request's bodies load",
        apply: |conn| {
            Box::pin(media::add_and_list::<
                GitlabAttachmentRow,
                GitlabRemoteMediaRow,
            >(
                conn,
                &super::uploads::HOSTS,
                sql!(
                    "gitlab.migrate.list_records_of_merge_requests",
                    "SELECT id, json(payload) FROM merge_requests \
                     UNION ALL SELECT project_full_path || '!' || mr_iid, json(payload) \
                       FROM discussions"
                ),
            ))
        },
    },
];

/// Compose the full DDL list passed to
/// [`datalib_etl::doltlite_raw::open`]: every entity table DDL,
/// each entity's CREATE-INDEX statements, the listing and the coverage
/// the shared sync keeps, and the paired `<table>_bookkeeping` DDL
/// produced by the shared layer.
pub fn full_ddl() -> Vec<String> {
    let mut out: Vec<String> = vec![
        SelfIdentityRow::ddl(),
        MergeRequestRow::ddl(),
        MERGE_REQUESTS_BY_PROJ_INDEX_DDL.to_string(),
        DiscussionRow::ddl(),
        DISCUSSIONS_BY_MR_INDEX_DDL.to_string(),
        LISTED_DDL.to_string(),
        datalib_etl_web::coverage::DDL.to_string(),
    ];
    out.extend(GitlabAttachmentRow::all_ddl());
    out.extend(GitlabRemoteMediaRow::all_ddl());
    for table in DATA_TABLES {
        out.push(dr::bookkeeping_ddl_for(table));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn self_identity(local_time: &str) -> serde_json::Value {
        json!({
            "id": 20370006,
            "username": "thadd3us",
            "web_url": "https://gitlab.com/thadd3us",
            "local_time": local_time,
        })
    }

    /// `GET /user` answers with the clock in the user's timezone, so
    /// two syncs five minutes apart differ — and this table has exactly
    /// one row, which would then be modified on every sync forever.
    #[test]
    fn the_clock_does_not_move_the_content_payload() {
        let (early, early_volatile) =
            dr::split_volatile(&self_identity("5:13 AM"), SELF_IDENTITY_VOLATILE_PATHS);
        let (late, late_volatile) =
            dr::split_volatile(&self_identity("5:18 AM"), SELF_IDENTITY_VOLATILE_PATHS);

        assert_eq!(early, late, "local_time reached the content payload");
        assert_ne!(
            early_volatile, late_volatile,
            "the clock went nowhere — it belongs in the sidecar, not dropped"
        );
        assert_eq!(
            late["username"], "thadd3us",
            "the split took more than the clock"
        );
    }
}
