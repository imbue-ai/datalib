//! Raw-store schema for the email provider. One schema for every download
//! mode — the mbox, Gmail API and Apple Mail modes synthesize a JMAP-shaped
//! envelope, so all four are identical from here on.
//!
//! The `.eml` in the CAS is the canonical body; everything here is metadata
//! around it, and there is deliberately no `email_attachments` table. What
//! each table holds is in `docs/user/sources/email.md` §"The raw store";
//! why the `.eml` hash lives on `email_blobs` rather than on `emails` is
//! in this provider's INGEST.md.

use std::borrow::Cow;
use std::path::Path;

use anyhow::Context as _;
use datalib_etl::blob_cas::{self, BlobCas, CasEdgeRow as _};
use datalib_etl::doltlite_raw::{self as dr, Migration, WirePayload};
use datalib_etl::raw_index::RawIndex;
use datalib_etl::read_marks::ReadMarkRow;
use datalib_etl_macros::{CasEdgeRow, RawTable};
use serde_json::{Map, Value};
use sqlx::SqliteConnection;

use super::labels;
use datalib_sql::{sql, sql_id, Sql};

/// Entity tables — what `dolt diff` should see across re-fetches.
/// Each gets a paired `<table>_bookkeeping` sidecar. `email_blobs` is
/// here too: the shared CAS-edge flush
/// ([`datalib_etl::blob_cas::flush_cas_edges`]) stamps
/// `email_blobs_bookkeeping` for error tracking, so the sidecar must
/// exist. So is the listing, whose sidecar counts the attempts to fetch
/// a listed message and holds the version its email satisfies.
pub const DATA_TABLES: &[&str] = &[
    "accounts",
    "mailboxes",
    "threads",
    "emails",
    "email_blobs",
    REMOTE_MEDIA,
    super::listed::LISTED,
];

/// The kind name of an email's RFC 5322 `.eml` source. The `.eml` itself
/// is in the CAS, its edge in `email_blobs`, keyed by JMAP's
/// `Email.blobId` or, for the other modes, the `.eml`'s blake3.
pub const BLOB_KIND_EML: &str = "email";

// ── entity rows ─────────────────────────────────────────────────────

/// `accounts` — one row per JMAP account or Mbox-config-supplied
/// account.
#[derive(Debug, Clone, RawTable)]
#[raw_table(table = "accounts")]
pub struct AccountRow {
    pub id_and_payload: WirePayload,
    pub name: Option<String>,
    pub email_address: Option<String>,
    pub is_personal: Option<i64>,
    pub is_read_only: Option<i64>,
}

impl AccountRow {
    pub fn from_jmap_payload(id: &str, payload: &Value) -> anyhow::Result<Self> {
        Ok(Self {
            id_and_payload: WirePayload {
                id: id.to_string(),
                payload: serde_json::to_string(payload)?,
            },
            name: payload
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            // A JMAP account names no address; Gmail's row says `email`,
            // the way the render reads it.
            email_address: ["emailAddress", "email"]
                .iter()
                .find_map(|key| payload.get(*key).and_then(|v| v.as_str()))
                .map(str::to_string),
            is_personal: payload
                .get("isPersonal")
                .and_then(|v| v.as_bool())
                .map(|b| b as i64),
            is_read_only: payload
                .get("isReadOnly")
                .and_then(|v| v.as_bool())
                .map(|b| b as i64),
        })
    }

    pub fn from_mbox_config(
        id: &str,
        name: Option<&str>,
        email_address: Option<&str>,
        is_personal: bool,
    ) -> Self {
        let payload = serde_json::json!({
            "id": id,
            "name": name,
            "emailAddress": email_address,
            "isPersonal": is_personal,
            "isReadOnly": false,
        });
        Self {
            id_and_payload: WirePayload {
                id: id.to_string(),
                payload: payload.to_string(),
            },
            name: name.map(str::to_string),
            email_address: email_address.map(str::to_string),
            is_personal: Some(is_personal as i64),
            is_read_only: Some(0),
        }
    }
}

/// `mailboxes` — one row per JMAP Mailbox, Gmail label, or Mbox-derived
/// label. The id is upstream's own where it has one (JMAP's `Mailbox.id`,
/// [`crate::ingest::labels::gmail_mailbox_id`]); a Takeout label only
/// has its name ([`crate::ingest::labels::mailbox_id`]).
#[derive(Debug, Clone, RawTable)]
#[raw_table(table = "mailboxes", index = "mailboxes_by_account:account_id")]
pub struct MailboxRow {
    pub id_and_payload: WirePayload,
    pub account_id: String,
    pub name: Option<String>,
    pub parent_id: Option<String>,
    pub role: Option<String>,
    pub sort_order: Option<i64>,
}

/// A mailbox's counts move with every message that arrives or is read,
/// and say nothing about the mailbox itself; kept in the content payload
/// they would make the Inbox row change on nearly every sync.
pub const MAILBOX_VOLATILE_PATHS: &[dr::VolatilePath] = &[
    &["totalEmails"],
    &["unreadEmails"],
    &["totalThreads"],
    &["unreadThreads"],
];

impl MailboxRow {
    pub fn from_jmap_payload(account_id: &str, payload: &Value) -> anyhow::Result<Self> {
        let id = payload
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("mailbox payload missing id"))?;
        Ok(Self {
            id_and_payload: WirePayload {
                id: id.to_string(),
                payload: serde_json::to_string(payload)?,
            },
            account_id: account_id.to_string(),
            name: payload
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            parent_id: payload
                .get("parentId")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            role: payload
                .get("role")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            sort_order: payload.get("sortOrder").and_then(|v| v.as_i64()),
        })
    }
}

/// `threads` — one row per JMAP Thread or Mbox-derived thread
/// grouping. No index on `account_id`: its entries sort by the thread
/// id, which is random relative to the download's order, so every
/// checkpoint kept about one page of it per thread written. The few
/// per-account reads scan the table instead.
///
/// `email_count` counts the emails held; `upstream_email_count` is how
/// many messages upstream has in the thread, by the thread index
/// (`listed::THREAD_INDEX`) or, for an mbox, the files, so a thread held
/// in part shows as fewer. NULL with no label filter, and until the
/// index is whole.
#[derive(Debug, Clone, RawTable)]
#[raw_table(table = "threads")]
pub struct ThreadRow {
    pub id_and_payload: WirePayload,
    pub account_id: String,
    pub email_count: Option<i64>,
    pub upstream_email_count: Option<i64>,
}

impl ThreadRow {
    pub fn from_jmap_payload(id: &str, account_id: &str, payload: &Value) -> anyhow::Result<Self> {
        let email_count = payload
            .get("emailIds")
            .and_then(|v| v.as_array())
            .map(|a| a.len() as i64);
        Ok(Self {
            id_and_payload: WirePayload {
                id: id.to_string(),
                payload: serde_json::to_string(payload)?,
            },
            account_id: account_id.to_string(),
            email_count,
            upstream_email_count: payload.get("upstreamEmailCount").and_then(Value::as_i64),
        })
    }
}

/// `emails` — one row per email. Payload-shaped: the `id`/`payload`
/// pair (payload = JMAP `Email/get` envelope, envelope-only) plus
/// promoted metadata columns. For Gmail, `id` and `thread_id` are
/// Gmail's own ids, keyed by [`super::envelope::GmailId::key`] whether
/// the API or a Takeout named them. `label_ids` is set only for a message
/// Gmail's API answered for: its label ids as a sorted JSON array
/// ([`labels::gmail_label_ids`]). Whether it was read or muted is not here
/// but in `read_marks` ([`FetchedEmail`]): neither the payload's `keywords`
/// nor `label_ids` holds `$seen`, `$muted` or `UNREAD`.
///
/// `preview` is a line of the body as plain text, for a list of mail to
/// show without opening the `.eml`: upstream's where it gave one, else made
/// from the bytes. Empty for a message with no text, and NULL until the
/// bytes it could be made from are held. The payload leaves it out, as it
/// leaves out the body.
#[derive(Debug, Clone, RawTable)]
#[raw_table(
    table = "emails",
    index = "emails_by_thread:thread_id",
    index = "emails_by_account_received:account_id,received_at"
)]
pub struct EmailRow {
    pub id_and_payload: WirePayload,
    pub account_id: String,
    pub thread_id: String,
    pub message_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub references_header: Option<String>,
    pub received_at: Option<String>,
    pub sent_at: Option<String>,
    pub size_bytes: Option<i64>,
    pub subject: Option<String>,
    pub from_json: Option<String>,
    pub to_json: Option<String>,
    pub cc_json: Option<String>,
    pub has_attachment: Option<i64>,
    pub label_ids: Option<String>,
    pub preview: Option<String>,
}

/// The first message id in a column, in one form: without the angle brackets
/// that JMAP leaves off, a header has, and `In-Reply-To` with two ids in it
/// still has between them. The columns themselves hold what upstream sent.
#[macro_export]
macro_rules! first_message_id {
    ($column:literal) => {
        concat!(
            "nullif(substr(trim(replace(replace({",
            $column,
            "}, '<', ' '), '>', ' ')), 1, instr(trim(replace(replace({",
            $column,
            "}, '<', ' '), '>', ' ')) || ' ', ' ') - 1), '')"
        )
    };
}

/// An email by its message id, which is what a reply calls it.
pub const EMAILS_BY_MESSAGE_ID: RawIndex = RawIndex::new(
    "emails_by_message_id",
    "emails",
    first_message_id!("message_id"),
);

/// What `_source.via` says of a row the Gmail API answered for.
pub const GMAIL_API_VIA: &str = "gmail.googleapis.com";

impl EmailRow {
    /// Promote metadata columns from a JMAP `Email/get` envelope (or a
    /// JMAP-shaped envelope synthesized by the mbox path), storing the
    /// whole envelope as the `payload`. Returns `None` if the required
    /// identifiers (`id`, `blobId`, `threadId`) are missing. Body
    /// parts in the JMAP response are deliberately ignored — render
    /// reads them out of the `.eml` blob.
    pub fn from_jmap_envelope(account_id: &str, envelope: &Value) -> Option<Self> {
        let preview = envelope
            .get("preview")
            .and_then(Value::as_str)
            .map(str::to_string);
        let envelope = without_what_the_row_keeps_elsewhere(envelope)?;
        let id = envelope.get("id")?.as_str()?.to_string();
        envelope.get("blobId")?.as_str()?;
        let thread_id = envelope.get("threadId")?.as_str()?.to_string();
        let message_id = first_str(envelope.get("messageId"));
        let in_reply_to = first_str(envelope.get("inReplyTo"));
        let references_header = envelope
            .get("references")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .filter(|s| !s.is_empty());
        let received_at = envelope
            .get("receivedAt")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let sent_at = envelope
            .get("sentAt")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let size = envelope.get("size").and_then(|v| v.as_i64());
        let subject = envelope
            .get("subject")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let from_json = envelope
            .get("from")
            .map(|v| serde_json::to_string(v).unwrap_or_default());
        let to_json = envelope
            .get("to")
            .map(|v| serde_json::to_string(v).unwrap_or_default());
        let cc_json = envelope
            .get("cc")
            .map(|v| serde_json::to_string(v).unwrap_or_default());
        let has_attachment = envelope
            .get("hasAttachment")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let gmail = envelope
            .get("_source")
            .filter(|s| s.get("via").and_then(Value::as_str) == Some(GMAIL_API_VIA));
        let label_ids = gmail
            .and_then(|_| {
                let keywords = object_keys(envelope.get("keywords"));
                labels::gmail_label_ids(
                    account_id,
                    object_keys(envelope.get("mailboxIds")),
                    &keywords,
                )
            })
            .map(|ids| Value::from(ids).to_string());
        Some(Self {
            id_and_payload: WirePayload {
                id,
                payload: serde_json::to_string(&*envelope).ok()?,
            },
            account_id: account_id.to_string(),
            thread_id,
            message_id,
            in_reply_to,
            references_header,
            received_at,
            sent_at,
            size_bytes: size,
            subject,
            from_json,
            to_json,
            cc_json,
            has_attachment: Some(has_attachment as i64),
            label_ids,
            preview,
        })
    }

    /// The email's primary key: the JMAP `Email.id`, or
    /// `envelope::email_id` for the Gmail API and mbox modes.
    pub fn id(&self) -> &str {
        &self.id_and_payload.id
    }

    pub fn mailbox_ids(&self) -> Vec<String> {
        self.payload_object_keys("mailboxIds")
    }

    pub fn keywords(&self) -> Vec<String> {
        self.payload_object_keys("keywords")
    }

    fn payload_object_keys(&self, field: &str) -> Vec<String> {
        serde_json::from_str::<Value>(&self.id_and_payload.payload)
            .ok()
            .as_ref()
            .and_then(|v| v.get(field))
            .and_then(|v| v.as_object())
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    }
}

/// JMAP's keyword for a message that has been read. The download reads it
/// off what upstream says, Gmail's `UNREAD` and an mbox's `Unread` label
/// turned into its absence, and keeps it as a read mark.
pub const SEEN: &str = "$seen";
const SEEN_POINTER: &str = "/keywords/$seen";

/// The keyword for a message of a muted thread: a JMAP server's own, an
/// mbox's `Muted` label. Kept as a read mark, as [`SEEN`] is. The Gmail API
/// names no such label: `gmail_api` asks a search instead.
pub const MUTED: &str = "$muted";
const MUTED_POINTER: &str = "/keywords/$muted";

fn without_what_the_row_keeps_elsewhere(envelope: &Value) -> Option<Cow<'_, Value>> {
    if envelope.get("preview").is_none()
        && envelope.pointer(SEEN_POINTER).is_none()
        && envelope.pointer(MUTED_POINTER).is_none()
    {
        return Some(Cow::Borrowed(envelope));
    }
    let mut copy = envelope.clone();
    copy.as_object_mut()?.remove("preview");
    if let Some(keywords) = copy.get_mut("keywords").and_then(Value::as_object_mut) {
        keywords.remove(SEEN);
        keywords.remove(MUTED);
    }
    Some(Cow::Owned(copy))
}

/// An email as upstream answered for it: the row, and whether it has been
/// read or muted, which the store keeps in `read_marks` rather than among
/// the keywords. A mark changes often and on its own; on the row it would
/// rewrite the whole envelope each time. `muted` is `None` when this answer
/// could not say.
#[derive(Debug, Clone)]
pub struct FetchedEmail {
    pub row: EmailRow,
    pub read: bool,
    pub muted: Option<bool>,
}

impl FetchedEmail {
    /// [`EmailRow::from_jmap_envelope`], read when the envelope carries
    /// `$seen` and muted when it carries `$muted`.
    pub fn from_jmap_envelope(account_id: &str, envelope: &Value) -> Option<Self> {
        Some(Self {
            read: envelope.pointer(SEEN_POINTER).is_some(),
            muted: Some(envelope.pointer(MUTED_POINTER).is_some()),
            row: EmailRow::from_jmap_envelope(account_id, envelope)?,
        })
    }

    pub fn mark(&self) -> ReadMarkRow {
        ReadMarkRow::read(self.row.id(), self.read).with_muted(self.muted)
    }
}

/// What can change about a JMAP email once it exists (RFC 8621 §4): the
/// mailboxes it is filed under, and its keywords.
#[derive(Debug, Clone)]
pub struct Filing {
    pub id: String,
    pub thread_id: String,
    pub mailbox_ids: Map<String, Value>,
    pub keywords: Map<String, Value>,
}

impl Filing {
    /// `None` when the answer lacks any of the four.
    pub fn from_jmap(answer: &Value) -> Option<Self> {
        Some(Self {
            id: answer.get("id")?.as_str()?.to_string(),
            thread_id: answer.get("threadId")?.as_str()?.to_string(),
            mailbox_ids: answer.get("mailboxIds")?.as_object()?.clone(),
            keywords: answer.get("keywords")?.as_object()?.clone(),
        })
    }

    /// The held envelope as a whole `Email/get` would answer it now.
    pub fn onto(&self, mut envelope: Value) -> Value {
        envelope["mailboxIds"] = Value::Object(self.mailbox_ids.clone());
        envelope["keywords"] = Value::Object(self.keywords.clone());
        envelope
    }
}

fn object_keys(v: Option<&Value>) -> Vec<&str> {
    v.and_then(Value::as_object)
        .map(|m| m.keys().map(String::as_str).collect())
        .unwrap_or_default()
}

fn first_str(v: Option<&Value>) -> Option<String> {
    v.and_then(|v| v.as_array())
        .and_then(|arr| arr.first())
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

// ── join tables ─────────────────────────────────────────────────────

/// `email_mailboxes` — N:M: an email can live in multiple mailboxes
/// simultaneously (Fastmail and friends model labels as mailboxes;
/// Gmail does the same via `X-Gmail-Labels:`). Synthesized `id` PK
/// (`"{email_id}#{mailbox_id}"`) so the generic bulk-upsert's single
/// conflict column applies; refreshed delete-then-insert per email
/// upsert. No bookkeeping sidecar.
#[derive(Debug, Clone, RawTable)]
#[raw_table(
    table = "email_mailboxes",
    index = "email_mailboxes_by_mailbox:mailbox_id",
    index = "email_mailboxes_by_email:email_id"
)]
pub struct EmailMailboxRow {
    pub id: String,
    pub email_id: String,
    pub mailbox_id: String,
}

impl EmailMailboxRow {
    pub fn new(email_id: &str, mailbox_id: &str) -> Self {
        Self {
            id: format!("{email_id}#{mailbox_id}"),
            email_id: email_id.to_string(),
            mailbox_id: mailbox_id.to_string(),
        }
    }
}

/// `email_keywords` — N:M: JMAP keywords (`$flagged`, `$important`,
/// user keywords), every one but `$seen`, which is a read mark. An mbox's
/// come from its Gmail labels (`Starred` → `$flagged`, `Important` →
/// `$important`); its `Status:`, `X-Status:` and `X-Keywords:` headers
/// are not read. Synthesized `id` PK like [`EmailMailboxRow`].
#[derive(Debug, Clone, RawTable)]
#[raw_table(
    table = "email_keywords",
    index = "email_keywords_by_keyword:keyword",
    index = "email_keywords_by_email:email_id"
)]
pub struct EmailKeywordRow {
    pub id: String,
    pub email_id: String,
    pub keyword: String,
}

impl EmailKeywordRow {
    pub fn new(email_id: &str, keyword: &str) -> Self {
        Self {
            id: format!("{email_id}#{keyword}"),
            email_id: email_id.to_string(),
            keyword: keyword.to_string(),
        }
    }
}

// ── CAS edge ────────────────────────────────────────────────────────

/// `email_blobs` — CAS edge from an email (`owner_id`) to its `.eml`
/// bytes, named by the `blobId` its payload names (`name`): one row per
/// email, the last `.eml` written for it. `blake3` is NULL until the
/// blob download pass stores the bytes.
#[derive(Debug, Clone, CasEdgeRow)]
#[cas_edge_row(table = "email_blobs")]
pub struct EmlBlobRow {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub blake3: Option<String>,
}

impl EmlBlobRow {
    pub fn new(email_id: &str, blob_id: &str) -> Self {
        Self {
            id: Self::pk_recipe(email_id, blob_id),
            owner_id: email_id.to_string(),
            name: blob_id.to_string(),
            blake3: None,
        }
    }
}

/// `email_remote_media` — CAS edge from an email to a remote image its
/// HTML loads (`datalib_etl::remote_media`), keyed by the URL as it is fetched. One row
/// per email and URL, listed once the email's `.eml` is held;
/// `blake3` is NULL until a person lets it load and the download fetches
/// it (`remote_images`).
#[derive(Debug, Clone, CasEdgeRow)]
#[cas_edge_row(table = "email_remote_media")]
pub struct RemoteMediaRow {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub blake3: Option<String>,
}

impl RemoteMediaRow {
    pub fn new(email_id: &str, url: &str) -> Self {
        Self {
            id: Self::pk_recipe(email_id, url),
            owner_id: email_id.to_string(),
            name: url.to_string(),
            blake3: None,
        }
    }
}

pub const REMOTE_MEDIA: &str = "email_remote_media";

/// Which `.eml` each email's remote images were listed from: an email
/// whose held `.eml` is not the one here is read again.
pub const REMOTE_SCANS_DDL: &str = "CREATE TABLE IF NOT EXISTS email_remote_scans (
    email_id   TEXT PRIMARY KEY NOT NULL,
    eml_blake3 TEXT NOT NULL
)";

/// The raw store's migration ladder (etl/README.md §"The migration
/// ladder").
pub const LADDER: &[Migration] = &[
    Migration {
        version: 1,
        name: "mailbox counts leave the content row",
        apply: |conn| {
            Box::pin(async move {
                for sql in [
                    sql!(
                        "email.migrate_mailbox_counts.drop_total_emails",
                        "ALTER TABLE mailboxes DROP COLUMN total_emails"
                    ),
                    sql!(
                        "email.migrate_mailbox_counts.drop_unread_emails",
                        "ALTER TABLE mailboxes DROP COLUMN unread_emails"
                    ),
                    sql!(
                        "email.migrate_mailbox_counts.strip_payload_counts",
                        "UPDATE mailboxes SET payload = jsonb_remove(payload, \
                     '$.totalEmails', '$.unreadEmails', '$.totalThreads', '$.unreadThreads')"
                    ),
                ] {
                    sql.query().execute(&mut *conn).await?;
                }
                Ok(())
            })
        },
    },
    Migration {
        version: 2,
        name: "what upstream listed is stored apart from what is held",
        apply: |conn| Box::pin(super::listed::migrate_from_cursors(conn)),
    },
    Migration {
        version: 3,
        name: "what is held is the listing sidecar's held_version",
        apply: |conn| Box::pin(super::listed::migrate_held_into_the_sidecar(conn)),
    },
    Migration {
        version: 4,
        name: "threads lose their account index",
        apply: |conn| {
            Box::pin(async move {
                sql!(
                    "email.migrate_drop_threads_by_account_index",
                    "DROP INDEX IF EXISTS threads_by_account"
                )
                .query()
                .execute(&mut *conn)
                .await?;
                Ok(())
            })
        },
    },
    Migration {
        version: 5,
        name: "a Gmail store walks its labels again for what the label filter dropped",
        apply: |conn| Box::pin(super::listed::migrate_relist_gmail_scopes(conn)),
    },
    Migration {
        version: 6,
        name: "Gmail's labels on each email, and its message count on each thread",
        apply: |conn| Box::pin(super::listed::migrate_gmail_labels_and_thread_counts(conn)),
    },
    Migration {
        version: 7,
        name: "a Gmail thread id is Gmail's hex, as a message id is",
        apply: |conn| Box::pin(super::listed::migrate_gmail_thread_ids_to_hex(conn)),
    },
    Migration {
        version: 8,
        name: "whether an email was read moves from $seen to read_marks",
        apply: |conn| Box::pin(move_seen_into_read_marks(conn)),
    },
    Migration {
        version: 9,
        name: "whether an email is muted joins read_marks",
        apply: |conn| Box::pin(add_muted_to_read_marks(conn)),
    },
    Migration {
        version: 10,
        name: "a label known only by its name is keyed by the blake3 of it",
        apply: |conn| Box::pin(super::labels::rekey_name_keyed_mailboxes(conn)),
    },
    Migration {
        version: 11,
        name: "the remote images an email loads, and which emails were read for them",
        apply: |conn| Box::pin(add_remote_media_tables(conn)),
    },
    Migration {
        version: 12,
        name: "every email is read again for the images its styles load",
        apply: |conn| {
            Box::pin(async move {
                sql!(
                    "email.migrate_read_every_email_again",
                    "DELETE FROM email_remote_scans"
                )
                .query()
                .execute(&mut *conn)
                .await?;
                Ok(())
            })
        },
    },
    Migration {
        version: 13,
        name: "an email keeps one .eml edge, and its blob id is its payload's",
        apply: |conn| Box::pin(keep_one_eml_edge_per_email(conn)),
    },
    Migration {
        version: 14,
        name: "every mbox is read again, to keep its labels out of the stored .eml",
        apply: |conn| Box::pin(forget_mbox_read_stamps(conn)),
    },
    Migration {
        version: 15,
        name: "emails.size is size_bytes",
        apply: |conn| {
            Box::pin(dr::rename_columns(
                conn,
                "emails",
                &[("size", "size_bytes")],
            ))
        },
    },
    Migration {
        version: 16,
        name: "a kept listing's stamp is its version; listed_whole is messages_listings",
        apply: |conn| {
            Box::pin(async move {
                dr::rename_columns(conn, "listed_messages", &[("stamp", "version")]).await?;
                dr::rename_record_table(conn, "listed_whole", "messages_listings").await?;
                dr::rename_columns(conn, "messages_listings", &[("scope", "id")]).await
            })
        },
    },
    Migration {
        version: 17,
        name: "a whole read's settings are kept in read_settings, not as a file named ''",
        apply: |conn| Box::pin(keep_read_settings_apart(conn)),
    },
    Migration {
        version: 18,
        name: "every stored .eml is typed message/rfc822",
        apply: |conn| Box::pin(type_every_eml_as_a_message(conn)),
    },
];

/// A JMAP download stored each `.eml` under the type the server answered
/// with, and Fastmail answers `text/plain`; the blob store takes apart
/// only a row typed as a message, so no picture or attachment in one
/// could be read. Every `.eml` an edge names is typed as one in the blob
/// store beside this store, the one file a rung here writes besides its
/// own.
async fn type_every_eml_as_a_message(conn: &mut SqliteConnection) -> anyhow::Result<()> {
    let emls: Vec<String> = sql!(
        "email.migrate_type_emls.list_eml_hashes",
        "SELECT DISTINCT blake3 FROM email_blobs WHERE blake3 IS NOT NULL"
    )
    .query_scalar()
    .fetch_all(&mut *conn)
    .await
    .context("list the stored .eml files")?;
    if emls.is_empty() {
        return Ok(());
    }
    let main: String = sql!(
        "email.migrate_type_emls.locate_store_file",
        "SELECT file FROM pragma_database_list WHERE name = 'main'"
    )
    .query_scalar()
    .fetch_one(&mut *conn)
    .await
    .context("find the file this store is")?;
    let cas = BlobCas::open(&blob_cas::cas_path_for(Path::new(&main))).await?;
    let retyped = cas.retype(&emls, "message/rfc822").await;
    cas.close().await;
    tracing::info!(
        retyped = retyped?,
        "typed every stored .eml as message/rfc822"
    );
    Ok(())
}

/// The edge an email's `blob_id` named is its `.eml`; one a relabel left
/// behind goes, with its sidecar row and its problems. The column goes
/// after it: the payload's `blobId` says the same.
async fn keep_one_eml_edge_per_email(conn: &mut SqliteConnection) -> anyhow::Result<()> {
    sql!(
        "email.migrate_one_eml_edge.delete_problems",
        "DELETE FROM problems
          WHERE scope_kind = ?
            AND scope_key IN (SELECT 'email_blobs:' || b.id FROM email_blobs b
                                JOIN emails e ON e.id = b.owner_id
                               WHERE b.name != e.blob_id)"
    )
    .query()
    .bind(datalib_problems::ScopeKind::Entity.as_str())
    .execute(&mut *conn)
    .await?;
    dr::run_statements(&mut *conn, &ONE_EML_EDGE_PER_EMAIL).await?;
    Ok(())
}

const ONE_EML_EDGE_PER_EMAIL: [dr::Statement; 3] = [
    dr::Statement {
        what: "deleting the sidecar rows of the .eml edges an email no longer names",
        sql: "DELETE FROM email_blobs_bookkeeping
       WHERE id IN (SELECT b.id FROM email_blobs b JOIN emails e ON e.id = b.owner_id
                     WHERE b.name != e.blob_id)",
    },
    dr::Statement {
        what: "deleting the .eml edges an email no longer names",
        sql: "DELETE FROM email_blobs
       WHERE id IN (SELECT b.id FROM email_blobs b JOIN emails e ON e.id = b.owner_id
                     WHERE b.name != e.blob_id)",
    },
    dr::Statement {
        what: "dropping emails.blob_id",
        sql: "ALTER TABLE emails DROP COLUMN blob_id",
    },
];

/// Made here rather than left to the DDL, which would clear every
/// store-wide cursor for a new table and walk the mailbox again. Both are
/// filled from the `.eml` files the store already holds, by the next run.
async fn add_remote_media_tables(conn: &mut SqliteConnection) -> anyhow::Result<()> {
    datalib_etl::remote_media::add_tables::<RemoteMediaRow>(conn).await?;
    Sql::ddl(sql_id!("email.migrate_add_remote_scans"), REMOTE_SCANS_DDL)
        .query()
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// The column is made here because a mark is written from `$muted` below,
/// before an open adds what the DDL declares. A store that rung 8
/// migrated in this same open has it already. An mbox is read again for
/// its `Muted` labels, which no row kept; the Gmail API's are asked for
/// every run, and a JMAP server's were the keyword moved here.
async fn add_muted_to_read_marks(conn: &mut SqliteConnection) -> anyhow::Result<()> {
    let has_column: bool = sql!(
        "email.migrate_muted.has_muted_column",
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('read_marks') WHERE name = 'muted')"
    )
    .query_scalar()
    .fetch_one(&mut *conn)
    .await?;
    if !has_column {
        sql!(
            "email.migrate_muted.add_muted_column",
            "ALTER TABLE read_marks ADD COLUMN muted INTEGER NULL"
        )
        .query()
        .execute(&mut *conn)
        .await?;
    }
    dr::run_statements(&mut *conn, &MUTED_INTO_READ_MARKS).await?;
    forget_mbox_read_stamps(conn).await
}

/// The next run reads every mbox through again. The ladder runs before an
/// open adds the tables the shape declares, so a store from before the
/// stamps' table was in it has none to forget.
async fn forget_mbox_read_stamps(conn: &mut SqliteConnection) -> anyhow::Result<()> {
    let has_stamps: bool = sql!(
        "email.migrate.has_ingested_files",
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'ingested_files')"
    )
    .query_scalar()
    .fetch_one(&mut *conn)
    .await?;
    if has_stamps {
        sql!(
            "email.migrate.forget_mbox_read_stamps",
            "DELETE FROM ingested_files WHERE scope = ?"
        )
        .query()
        .bind(super::mbox::READ_SCOPE)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Only the settings' hash was kept, as a file with an empty path (no
/// scanned file has one), so the next read of every mbox and Takeout seed
/// is made again to record them.
async fn keep_read_settings_apart(conn: &mut SqliteConnection) -> anyhow::Result<()> {
    // `READ_SETTINGS_DDL` stays plain text: a store's recorded shape is a
    // hash over its DDL.
    Sql::ddl(
        sql_id!("email.migrate.create_read_settings"),
        datalib_etl_files::read_stamp::READ_SETTINGS_DDL,
    )
    .query()
    .execute(&mut *conn)
    .await?;
    let has_stamps: bool = sql!(
        "email.migrate.read_settings.has_ingested_files",
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'ingested_files')"
    )
    .query_scalar()
    .fetch_one(&mut *conn)
    .await?;
    if has_stamps {
        sql!(
            "email.migrate.delete_settings_file_rows",
            "DELETE FROM ingested_files WHERE rel_path = ''"
        )
        .query()
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Every email gets a mark, read where it had `$seen`; then `$seen` leaves
/// the keyword rows and the payload, and `UNREAD` the Gmail label ids. The
/// table is made here rather than by the DDL, which would clear the
/// cursors and leave unread every email upstream does not name again.
async fn move_seen_into_read_marks(conn: &mut SqliteConnection) -> anyhow::Result<()> {
    for ddl in ReadMarkRow::all_ddl() {
        // Audited: the DDL is the derive's, from a literal table name.
        Sql::dynamic(sql_id!("email.migrate_seen.create_read_marks"), ddl)
            .query()
            .execute(&mut *conn)
            .await?;
    }
    dr::run_statements(&mut *conn, &SEEN_INTO_READ_MARKS).await?;
    Ok(())
}

/// Each statement goes over every email once. The keyword is matched as a
/// set, never looked up per email: with no `ANALYZE` statistics SQLite may
/// answer `k.email_id = e.id AND k.keyword = '$seen'` from the keyword
/// index, walking every `$seen` row for each email.
const SEEN_INTO_READ_MARKS: [dr::Statement; 4] = [
    dr::Statement {
        what: "a read mark for every email",
        sql: "INSERT OR REPLACE INTO read_marks (id, read_through, read)
     SELECT e.id, NULL, e.id IN (SELECT email_id FROM email_keywords WHERE keyword = '$seen')
       FROM emails e",
    },
    dr::Statement {
        what: "removing $seen from the keywords",
        sql: "DELETE FROM email_keywords WHERE keyword = '$seen'",
    },
    // Through `json` and back, so the payload is the bytes a fresh
    // download writes and a re-fetch of the email changes nothing.
    dr::Statement {
        what: "removing $seen from every read email's payload",
        sql: "UPDATE emails
         SET payload = jsonb(json(jsonb_remove(payload, '$.keywords.\"$seen\"')))
      WHERE payload -> '$.keywords.\"$seen\"' IS NOT NULL",
    },
    dr::Statement {
        what: "removing UNREAD from the Gmail labels",
        sql: "UPDATE emails SET label_ids = (SELECT json_group_array(value) FROM json_each(emails.label_ids)
                                     WHERE value != 'UNREAD')
      WHERE EXISTS (SELECT 1 FROM json_each(emails.label_ids) WHERE value = 'UNREAD')",
    },
];

const MUTED_INTO_READ_MARKS: [dr::Statement; 3] = [
    dr::Statement {
        what: "marking muted emails",
        sql: "UPDATE read_marks SET muted = 1
      WHERE id IN (SELECT email_id FROM email_keywords WHERE keyword = '$muted')",
    },
    dr::Statement {
        what: "removing $muted from the keywords",
        sql: "DELETE FROM email_keywords WHERE keyword = '$muted'",
    },
    dr::Statement {
        what: "removing $muted from every muted email's payload",
        sql: "UPDATE emails
         SET payload = jsonb(json(jsonb_remove(payload, '$.keywords.\"$muted\"')))
      WHERE payload -> '$.keywords.\"$muted\"' IS NOT NULL",
    },
];

pub fn full_ddl() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    out.extend(AccountRow::all_ddl());
    out.extend(MailboxRow::all_ddl());
    out.extend(ThreadRow::all_ddl());
    out.extend(EmailRow::all_ddl());
    out.push(EMAILS_BY_MESSAGE_ID.create_sql());
    out.extend(EmailMailboxRow::all_ddl());
    out.extend(EmailKeywordRow::all_ddl());
    out.extend(ReadMarkRow::all_ddl());
    out.extend(EmlBlobRow::all_ddl());
    out.extend(RemoteMediaRow::all_ddl());
    out.push(REMOTE_SCANS_DDL.to_string());
    out.push(datalib_etl_files::file_checkpoint::INGESTED_FILES_DDL.to_string());
    out.push(datalib_etl_files::read_stamp::READ_SETTINGS_DDL.to_string());
    out.extend(super::listed::DDL.iter().map(|ddl| ddl.to_string()));
    for table in DATA_TABLES {
        out.push(dr::bookkeeping_ddl_for(table));
    }
    out
}

/// [`full_ddl`] with the listing tables as rung 16 finds them, for a test
/// that builds a store from before that rung.
#[cfg(test)]
pub(crate) fn full_ddl_before_rung_16() -> Vec<String> {
    let (now, then) = (super::listed::DDL, super::listed::SECOND_RUNG_DDL);
    full_ddl()
        .into_iter()
        .map(|ddl| match ddl {
            d if d == now[0] => then[0].to_string(),
            d if d == now[1] => then[2].to_string(),
            d => d,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl::blob_cas::CasEdgeRow;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use sqlx::Row;
    use std::str::FromStr;

    use datalib_sql::{test_sql, test_sql_id, Sql};
    /// Every write of an email deletes its mailbox and keyword rows by
    /// `email_id`, and render loads them the same way. Without an index
    /// each of those scans the whole table, which makes a full sync
    /// quadratic in the mailbox's size.
    #[tokio::test]
    async fn the_email_id_lookups_are_searched_by_index() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(SqliteConnectOptions::from_str("sqlite::memory:").unwrap())
            .await
            .unwrap();
        let ddl = [
            EmailMailboxRow::all_ddl(),
            EmailKeywordRow::all_ddl(),
            <EmlBlobRow as CasEdgeRow>::all_ddl(),
        ];
        for sql in ddl.concat() {
            Sql::dynamic(test_sql_id!(), sql)
                .query()
                .execute(&pool)
                .await
                .unwrap();
        }
        for sql in [
            test_sql!("DELETE FROM email_mailboxes WHERE email_id = ?"),
            test_sql!("DELETE FROM email_keywords WHERE email_id = ?"),
            test_sql!("DELETE FROM email_blobs WHERE owner_id = ?"),
            test_sql!(
                "SELECT id FROM email_mailboxes WHERE email_id IN (SELECT value FROM json_each(?))"
            ),
            test_sql!(
                "SELECT id FROM email_keywords WHERE email_id IN (SELECT value FROM json_each(?))"
            ),
        ] {
            let plan: Vec<String> =
                Sql::dynamic(test_sql_id!(), format!("EXPLAIN QUERY PLAN {sql}"))
                    .query()
                    .bind("[]")
                    .fetch_all(&pool)
                    .await
                    .unwrap()
                    .iter()
                    .map(|r| r.get::<String, _>("detail"))
                    .collect();
            assert!(
                plan.iter().all(|d| !d.starts_with("SCAN email")),
                "{sql} scans its table: {plan:?}"
            );
        }
    }

    async fn store_with_full_ddl() -> sqlx::SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(SqliteConnectOptions::from_str("sqlite::memory:").unwrap())
            .await
            .unwrap();
        for sql in full_ddl() {
            Sql::dynamic(test_sql_id!(), sql)
                .query()
                .execute(&pool)
                .await
                .unwrap();
        }
        pool
    }

    /// Rung 8 once matched `$seen` per email, and SQLite answered that from
    /// the keyword index: every `$seen` row walked for each email, hours on
    /// a store of 276k emails (#1679). Under a correlated subquery only a
    /// row's own JSON may be searched, never a table.
    #[tokio::test]
    async fn the_read_mark_rungs_never_search_a_table_per_email() {
        let pool = store_with_full_ddl().await;
        for sql in SEEN_INTO_READ_MARKS
            .iter()
            .chain(&MUTED_INTO_READ_MARKS)
            .map(|s| s.sql)
        {
            let plan: Vec<(i64, i64, String)> =
                Sql::dynamic(test_sql_id!(), format!("EXPLAIN QUERY PLAN {sql}"))
                    .query()
                    .fetch_all(&pool)
                    .await
                    .unwrap()
                    .iter()
                    .map(|r| (r.get("id"), r.get("parent"), r.get("detail")))
                    .collect();
            let under_a_correlated_subquery = |mut parent: i64| {
                while let Some((_, grandparent, detail)) =
                    plan.iter().find(|(id, ..)| *id == parent)
                {
                    if detail.starts_with("CORRELATED") {
                        return true;
                    }
                    parent = *grandparent;
                }
                false
            };
            for (_, parent, detail) in &plan {
                let reads_a_table = (detail.starts_with("SEARCH") || detail.starts_with("SCAN"))
                    && !detail.contains("json_each");
                assert!(
                    !(reads_a_table && under_a_correlated_subquery(*parent)),
                    "{sql} reads a table once per row: {plan:?}"
                );
            }
        }
    }
}
