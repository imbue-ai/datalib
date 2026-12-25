//! The raw tables the render reads (docs/user/sources/claude.md).

use datalib_etl_claude::ingest::schema_raw as raw;
use datalib_etl_organize::{json, text, Column, Table};

const fn by_id(name: &'static str, columns: &'static [Column]) -> Table {
    Table {
        name,
        key: "id",
        columns,
    }
}

pub static USERS: Table = by_id(raw::USERS, &[text("email"), text("full_name")]);
pub static ORGS: Table = by_id(raw::ORGS, &[text("name")]);
/// A conversation with everything said in it.
pub static CONVERSATIONS: Table = by_id(raw::CONVERSATIONS, &[text("org_uuid"), json("payload")]);
/// A Cowork task, without its log.
pub static COWORK_SESSIONS: Table =
    by_id(raw::COWORK_SESSIONS, &[text("org_uuid"), json("payload")]);
/// The log of each task, by `session_id`.
pub static COWORK_EVENTS: Table = by_id(raw::COWORK_EVENTS, &[text("session_id"), json("payload")]);
pub static PROJECTS: Table = by_id(
    raw::PROJECTS,
    &[text("org_uuid"), text("org_name"), json("payload")],
);
pub static PROJECT_DOCS: Table = by_id(raw::PROJECT_DOCS, &[text("project_uuid"), json("payload")]);
/// Which blob each file is, by conversation and file.
pub static ATTACHMENTS: Table = by_id(raw::ATTACHMENTS, &[text("blake3")]);
