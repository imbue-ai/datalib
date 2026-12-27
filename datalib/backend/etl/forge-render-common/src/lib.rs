//! What the forge providers' render crates (github, gitlab) share. A pull
//! request and a merge request are one thing, a change request, and their
//! comments, reviews and discussion notes are all [`Comment`]s. A provider
//! says how a payload reads into those and what its forge calls things
//! ([`ForgeProfile`]); [`organize::Forge`] is the source made of it.

pub mod organize;
pub mod page;

pub use datalib_etl_contact_common::Account;
use datalib_etl_forge_ingest_common::media::Hosts;
use datalib_etl_organize::{Function, Table};
use datalib_handle::Handle;
use datalib_id::Identity;
use datalib_schema::kinds::Kind;
use datalib_schema::providers::Provider;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One forge, by what tells it from another.
#[derive(Debug, Clone, Copy)]
pub struct ForgeProfile {
    pub provider: Provider,
    pub source_label: &'static str,
    pub render_version: u32,
    /// The raw table of change requests, whose key is the repository, the
    /// sigil and the number.
    pub change_requests: &'static Table,
    /// Those of comments. Each has a `change_request`, the key of the one
    /// it is on.
    pub comments: &'static [&'static Table],
    /// [`organize::functions`] of those.
    pub functions: &'static [Function],

    /// What the payloads of those say; none for one that is not a record.
    pub change_request: fn(&str, &Value) -> Option<ChangeRequest>,
    /// Of a row of the table named, on the change request at the URL given.
    pub comments_of: fn(&str, &str, &Value, Option<&str>) -> Vec<Comment>,
    pub account: fn(&Value) -> Option<Account>,

    pub kind: Kind,
    pub container_kind: Kind,
    /// The id of a repository, from the forge's own for it.
    pub container_id: fn(&str, &str) -> Identity,
    /// The id of a part of a page Datalib composes (its description, a
    /// list, a thread of inline comments), from the change request's own
    /// and what the part is.
    pub part_id: fn(&str, &str, &[&str]) -> Identity,
    pub people_id: fn(&str) -> Identity,
    pub user_id: fn(&str, &str) -> Identity,

    /// Front matter keys: the repository, the number, and the two refs the
    /// change goes from and to.
    pub container_key: &'static str,
    pub number_key: &'static str,
    pub from_ref_key: &'static str,
    pub to_ref_key: &'static str,
    /// What goes before the number in the title: `#` or `!`.
    pub number_sigil: char,

    /// What the forge's bodies mean by a URL, and the edges an image is
    /// keyed on: the forge's uploads, and remote media
    /// (`datalib_etl_forge_ingest_common::media`).
    pub hosts: &'static Hosts,
    pub attachments: &'static str,
    pub remote_media: &'static str,
}

/// Who wrote something, as the forge shows them; the handle makes it a chip.
#[derive(Debug, Clone, Default)]
pub struct Author {
    pub shown: Option<String>,
    pub handle: Option<Handle>,
}

/// What the payload of a pull request or a merge request says.
#[derive(Debug, Clone)]
pub struct ChangeRequest {
    /// Keyed by the forge's own numeric `id` for it: unlike its number, a
    /// renamed or moved repository keeps it.
    pub id: Identity,
    /// The forge's own id for the repository, which a rename keeps; none
    /// where it gives none.
    pub container: Option<i64>,
    pub title: String,
    pub body: String,
    pub state: Option<String>,
    pub url: Option<String>,
    pub head_sha: Option<String>,
    pub base_sha: Option<String>,
    pub from_ref: Option<String>,
    pub to_ref: Option<String>,
    pub author: Author,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub merged_at: Option<String>,
}

/// The list of its change request's page a comment is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum List {
    /// A review, with its state.
    Reviews,
    /// The conversation on the change request as a whole.
    General,
    /// Anchored to a line of the diff.
    Inline,
}

/// A comment, review or note on a change request.
#[derive(Debug, Clone)]
pub struct Comment {
    /// Keyed by the forge's own numeric `id`.
    pub id: Identity,
    pub kind: Kind,
    pub list: List,
    /// The first comment of the thread this one is a reply in, by the
    /// forge's id.
    pub in_reply_to: Option<String>,
    pub author: Author,
    pub body: String,
    pub url: Option<String>,
    pub path: Option<String>,
    pub line: Option<i64>,
    /// `None` for a review its author has not submitted.
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    /// A review's state (`APPROVED`, `CHANGES_REQUESTED`, …).
    pub state: Option<String>,
}

/// A payload's string field, empty when absent.
pub fn str_field(p: &Value, key: &str) -> String {
    opt_str(p, key).unwrap_or_default()
}

pub fn opt_str(p: &Value, key: &str) -> Option<String> {
    p.get(key).and_then(|v| v.as_str()).map(String::from)
}
