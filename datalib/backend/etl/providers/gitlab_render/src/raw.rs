//! GitLab's raw tables, and how a row of each reads into what the forges
//! share.

use datalib_etl_forge_render_common::organize::functions;
use datalib_etl_forge_render_common::{
    opt_str, str_field, Account, Author, ChangeRequest, Comment, ForgeProfile, List,
};
use datalib_etl_gitlab::ids;
use datalib_etl_gitlab::ingest::{schema_raw, uploads};
use datalib_etl_organize::{json, worked_out, Function, Table};
use datalib_handle::Handle;
use datalib_schema::providers::Provider;
use serde_json::Value;

use crate::kinds;

static MERGE_REQUESTS: Table = Table {
    name: "merge_requests",
    key: "id",
    columns: &[json("payload")],
};
/// A thread of notes to a row.
static DISCUSSIONS: Table = Table {
    name: "discussions",
    key: "id",
    columns: &[
        // The key of the merge request it is on.
        worked_out("change_request", "{project_full_path} || '!' || {mr_iid}"),
        json("payload"),
    ],
};

static FUNCTIONS: [Function; 9] = functions(&MERGE_REQUESTS, &[&DISCUSSIONS]);

pub static GITLAB: ForgeProfile = ForgeProfile {
    provider: Provider::Gitlab,
    source_label: "GitLab",
    render_version: 21,
    change_requests: &MERGE_REQUESTS,
    comments: &[&DISCUSSIONS],
    functions: &FUNCTIONS,
    change_request: merge_request,
    comments_of: |source_id, _, says, url| notes(source_id, says, url),
    account: |me| {
        Some(Account {
            handle: handle(opt_str(me, "web_url").as_deref(), &opt_str(me, "username")?)?,
            name: opt_str(me, "name"),
        })
    },
    kind: kinds::GITLAB_MR,
    container_kind: kinds::GITLAB_PROJECT,
    container_id: ids::project,
    part_id: ids::part,
    people_id: ids::people,
    user_id: ids::user,
    container_key: "project",
    number_key: "mr_iid",
    from_ref_key: "source_branch",
    to_ref_key: "target_branch",
    number_sigil: '!',
    hosts: &uploads::HOSTS,
    attachments: schema_raw::ATTACHMENTS,
    remote_media: schema_raw::REMOTE_MEDIA,
};

fn merge_request(source_id: &str, p: &Value) -> Option<ChangeRequest> {
    let created_at = opt_str(p, "created_at");
    let url = opt_str(p, "web_url");
    Some(ChangeRequest {
        id: ids::merge_request(source_id, p["id"].as_i64()?, created_at.as_deref()),
        container: p["project_id"].as_i64(),
        title: str_field(p, "title"),
        body: str_field(p, "description"),
        state: opt_str(p, "state"),
        head_sha: opt_str(&p["diff_refs"], "head_sha"),
        base_sha: opt_str(&p["diff_refs"], "base_sha"),
        from_ref: opt_str(p, "source_branch"),
        to_ref: opt_str(p, "target_branch"),
        author: author(p, url.as_deref()),
        url,
        created_at,
        updated_at: opt_str(p, "updated_at"),
        merged_at: opt_str(p, "merged_at"),
    })
}

/// The notes of the discussion `p`, on the merge request at `on`. Those
/// GitLab wrote, of a label changed or a draft toggled, are no one's. The
/// first a person wrote is what the others reply to.
fn notes(source_id: &str, p: &Value, on: Option<&str>) -> Vec<Comment> {
    let notes = p["notes"].as_array().map_or(&[][..], Vec::as_slice);
    let said = notes.iter().filter(|n| n["system"].as_bool() != Some(true));
    let said = said.filter_map(|n| Some((n, n["id"].as_i64()?)));
    let first = said.clone().next().map(|(_, id)| id);
    let alone = p["individual_note"].as_bool() == Some(true);
    said.map(|(n, id)| {
        let at = &n["position"];
        let path = opt_str(at, "new_path").or_else(|| opt_str(at, "old_path"));
        let (list, kind) = if !alone && path.is_some() {
            (List::Inline, kinds::GITLAB_INLINE_NOTE)
        } else {
            (List::General, kinds::GITLAB_DISCUSSION_NOTE)
        };
        let created_at = opt_str(n, "created_at");
        Comment {
            id: ids::note(source_id, id, created_at.as_deref()),
            kind,
            list,
            in_reply_to: first.filter(|f| *f != id).map(|f| f.to_string()),
            author: author(n, on),
            body: str_field(n, "body"),
            url: on.map(|url| format!("{url}#note_{id}")),
            path,
            line: at["new_line"].as_i64().or(at["old_line"].as_i64()),
            created_at,
            updated_at: opt_str(n, "updated_at"),
            state: None,
        }
    })
    .collect()
}

/// Whoever wrote `p`, which is at `url`: by their name, else their username.
fn author(p: &Value, url: Option<&str>) -> Author {
    let username = opt_str(&p["author"], "username");
    Author {
        handle: username.as_deref().and_then(|u| handle(url, u)),
        shown: opt_str(&p["author"], "name").or(username),
    }
}

/// An account on the instance `url` is on: a username is only unique within
/// one GitLab.
fn handle(url: Option<&str>, username: &str) -> Option<Handle> {
    let host = url?.split_once("://")?.1.split('/').next()?;
    Handle::gitlab(host, username)
}
