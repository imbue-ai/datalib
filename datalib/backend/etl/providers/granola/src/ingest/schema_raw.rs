//! The raw store: one `(id, payload)` table per thing Granola's tools
//! answer, each keyed by Granola's own id. A meeting is held at the
//! `updated_at` the listing named, in its `_bookkeeping` sidecar's
//! `held_version` (`datalib_etl_web::owed`); a transcript comes with its
//! meeting and is held with it.

use std::marker::PhantomData;

use datalib_etl::account;
use datalib_etl::bulk::BulkUpsertable;
use datalib_etl::doltlite_raw::{self as dr, Migration, VolatilePath};
use sqlx::query::Query;
use sqlx::sqlite::SqliteArguments;
use sqlx::Sqlite;

/// One table: its name, what it gives up to the sidecar
/// (`<table>_bookkeeping.volatile_payload`), and the fields never
/// stored at all.
#[derive(Debug, Clone, Copy)]
pub struct Kind {
    pub table: &'static str,
    pub volatile: &'static [VolatilePath<'static>],
    pub secret: &'static [&'static str],
}

/// `get_account_info`, keyed by its `email`: it names no other id. Its
/// `current_time` is the server's clock at the call. The sign-out link
/// signs the account out of every client sharing latchkey's
/// authorization, and is no business of a mirror's.
pub const ACCOUNT: Kind = Kind {
    table: account::TABLE,
    volatile: &[&["current_time"]],
    secret: &["sign_out_url"],
};

/// `meetings`: one row per meeting, keyed by the id Granola's MCP server
/// gives it. The payload is `{"meeting": "<meeting …>…</meeting>"}`, the
/// element `get_meetings` answered with, verbatim.
pub const MEETINGS: Kind = Kind {
    table: "meetings",
    volatile: &[],
    secret: &[],
};

/// `transcripts`: one row per meeting that has one, keyed by the
/// meeting's id. The payload is `{"pages": [...]}`, every page of
/// `get_meeting_transcript` as it answered, in order.
pub const TRANSCRIPTS: Kind = Kind {
    table: "transcripts",
    volatile: &[],
    secret: &[],
};

pub const KINDS: &[Kind] = &[ACCOUNT, MEETINGS, TRANSCRIPTS];

/// One row of a `Kind`'s table, written through the shared bulk upsert.
/// `T` names the table at the type level, which the upsert needs.
pub struct Row<T> {
    pub id: String,
    pub payload: String,
    table: PhantomData<fn() -> T>,
}

impl<T> Row<T> {
    pub fn new(id: String, payload: String) -> Self {
        Self {
            id,
            payload,
            table: PhantomData,
        }
    }
}

pub trait Table {
    const KIND: Kind;
}

impl<T: Table> BulkUpsertable for Row<T> {
    const TABLE: &'static str = T::KIND.table;
    const TYPED_COLUMNS: &'static [&'static str] = &[];

    fn id(&self) -> &str {
        &self.id
    }

    fn bind_into<'q>(
        &'q self,
        q: Query<'q, Sqlite, SqliteArguments>,
    ) -> Query<'q, Sqlite, SqliteArguments> {
        q.bind(&self.id).bind(&self.payload)
    }
}

pub enum MeetingsT {}
impl Table for MeetingsT {
    const KIND: Kind = MEETINGS;
}
pub enum TranscriptsT {}
impl Table for TranscriptsT {
    const KIND: Kind = TRANSCRIPTS;
}

pub const LADDER: &[Migration] = &[Migration {
    version: 1,
    name: "the account is keyed by its address",
    apply: |conn| Box::pin(account::rekey_me(conn, "email")),
}];

pub fn full_ddl() -> Vec<String> {
    let mut out: Vec<String> = KINDS
        .iter()
        .map(|k| dr::wire_payload_table_ddl(k.table, &[]))
        .collect();
    out.extend(KINDS.iter().map(|k| dr::bookkeeping_ddl_for(k.table)));
    out
}
