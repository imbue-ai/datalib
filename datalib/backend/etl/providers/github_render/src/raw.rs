//! GitHub's raw tables, and how a row of each reads into what the forges
//! share.

use datalib_etl_forge_render_common::organize::functions;
use datalib_etl_forge_render_common::{
    opt_str, str_field, Account, Author, ChangeRequest, Comment, ForgeProfile, List,
};
use datalib_etl_github::ids;
use datalib_etl_github::ingest::{schema_raw, uploads};
use datalib_etl_organize::{json, worked_out, Column, Function, Table};
use datalib_handle::Handle;
use datalib_schema::providers::Provider;
use serde_json::Value;

use crate::kinds;

static PULL_REQUESTS: Table = Table {
    name: "pull_requests",
    key: "id",
    columns: &[json("payload")],
};
/// The conversation on a pull request as a whole.
static ISSUE_COMMENTS: Table = Table {
    name: "issue_comments",
    key: "id",
    columns: COMMENT,
};
static REVIEWS: Table = Table {
    name: "pr_reviews",
    key: "id",
    columns: COMMENT,
};
/// Comments on a line of the diff.
static REVIEW_COMMENTS: Table = Table {
    name: "pr_review_comments",
    key: "id",
    columns: COMMENT,
};
const COMMENT: &[Column] = &[
    // The key of the pull request it is on.
    worked_out("change_request", "{repo_full_name} || '#' || {pr_number}"),
    json("payload"),
];

const COMMENTS: &[&Table] = &[&ISSUE_COMMENTS, &REVIEWS, &REVIEW_COMMENTS];
static FUNCTIONS: [Function; 9] = functions(&PULL_REQUESTS, COMMENTS);

pub static GITHUB: ForgeProfile = ForgeProfile {
    provider: Provider::Github,
    source_label: "GitHub",
    render_version: 22,
    change_requests: &PULL_REQUESTS,
    comments: COMMENTS,
    functions: &FUNCTIONS,
    change_request: pull_request,
    comments_of: |source_id, table, says, _| comment(source_id, table, says).into_iter().collect(),
    account: |me| {
        Some(Account {
            handle: Handle::github(&opt_str(me, "login")?)?,
            name: opt_str(me, "name"),
        })
    },
    kind: kinds::GITHUB_PR,
    container_kind: kinds::GITHUB_REPOSITORY,
    container_id: ids::repository,
    part_id: ids::part,
    people_id: ids::people,
    user_id: ids::user,
    container_key: "repo",
    number_key: "pr_number",
    from_ref_key: "head_ref",
    to_ref_key: "base_ref",
    number_sigil: '#',
    hosts: &uploads::HOSTS,
    attachments: schema_raw::ATTACHMENTS,
    remote_media: schema_raw::REMOTE_MEDIA,
};

fn pull_request(source_id: &str, p: &Value) -> Option<ChangeRequest> {
    let created_at = opt_str(p, "created_at");
    let (head, base) = (&p["head"], &p["base"]);
    Some(ChangeRequest {
        id: ids::pull_request(source_id, p["id"].as_i64()?, created_at.as_deref()),
        container: base["repo"]["id"].as_i64(),
        title: str_field(p, "title"),
        body: str_field(p, "body"),
        state: opt_str(p, "state"),
        url: opt_str(p, "html_url"),
        head_sha: opt_str(head, "sha"),
        base_sha: opt_str(base, "sha"),
        from_ref: opt_str(head, "ref"),
        to_ref: opt_str(base, "ref"),
        author: author(p),
        created_at,
        updated_at: opt_str(p, "updated_at"),
        merged_at: opt_str(p, "merged_at"),
    })
}

fn comment(source_id: &str, table: &str, p: &Value) -> Option<Comment> {
    let (list, kind, entity, stamp) = match table {
        "issue_comments" => {
            let kind = kinds::GITHUB_PR_COMMENT;
            (List::General, kind, ids::KIND_ISSUE_COMMENT, "created_at")
        }
        "pr_reviews" => {
            let kind = kinds::GITHUB_REVIEW;
            (List::Reviews, kind, ids::KIND_PR_REVIEW, "submitted_at")
        }
        _ => {
            let kind = kinds::GITHUB_REVIEW_COMMENT;
            (
                List::Inline,
                kind,
                ids::KIND_PR_REVIEW_COMMENT,
                "created_at",
            )
        }
    };
    let created_at = opt_str(p, stamp);
    let line = p["line"].as_i64().or(p["original_line"].as_i64());
    Some(Comment {
        id: ids::comment(source_id, entity, p["id"].as_i64()?, created_at.as_deref()),
        kind,
        list,
        in_reply_to: p["in_reply_to_id"].as_i64().map(|id| id.to_string()),
        author: author(p),
        body: str_field(p, "body"),
        url: opt_str(p, "html_url"),
        path: opt_str(p, "path"),
        line,
        created_at,
        updated_at: opt_str(p, "updated_at"),
        state: opt_str(p, "state"),
    })
}

fn author(p: &Value) -> Author {
    let login = opt_str(&p["user"], "login");
    Author {
        handle: login.as_deref().and_then(Handle::github),
        shown: login,
    }
}
