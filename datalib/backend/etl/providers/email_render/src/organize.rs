//! A mail account's rows as nodes: each email in its thread, each thread
//! in its account and filed under every label any of its emails carries.
//! A label is named by its own id, so putting one on an email or taking
//! it off builds the thread again, and renaming one builds only labels.

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use datalib_etl_chat_common::normalize::iso_to_ms;
use datalib_etl_chat_common::render::name_shown;
use datalib_etl_organize::{
    json, text, Filing, Node, Organize, Output, Reader, Row, Source, Table, Units, FILINGS, NODES,
};
use datalib_handle::Handle;
use datalib_time::{record_stamp_from_unix_millis_at, written_offset_secs};
use serde_json::Value;

use crate::kinds;
use crate::render::ids;
use crate::render::parse::Shared;
use crate::render::render::{containers, NO_SUBJECT};

static ACCOUNTS: Table = Table {
    name: "accounts",
    key: "id",
    columns: &[json("payload")],
};
static MAILBOXES: Table = Table {
    name: "mailboxes",
    key: "id",
    columns: &[text("account_id"), json("payload")],
};
/// An email's mailboxes: each row is one label on one email.
static EMAIL_MAILBOXES: Table = Table {
    name: "email_mailboxes",
    key: "id",
    columns: &[text("email_id"), text("mailbox_id")],
};
static EMAILS: Table = Table {
    name: "emails",
    key: "id",
    columns: &[
        text("account_id"),
        text("thread_id"),
        text("received_at"),
        text("sent_at"),
        text("subject"),
        json("from_json"),
    ],
};

pub fn source(source_id: &str) -> Source {
    let id = || source_id.to_string();
    Source {
        raw: vec![&ACCOUNTS, &MAILBOXES, &EMAIL_MAILBOXES, &EMAILS],
        functions: vec![
            Box::new(Emails { source_id: id() }),
            Box::new(Threads { source_id: id() }),
            Box::new(Labels { source_id: id() }),
        ],
        shared: vec![&NODES, &FILINGS],
        ..Source::of(source_id)
    }
}

/// When `email` came, and that as its sender's clock wrote it.
fn received(email: &Row) -> (Option<i64>, Option<String>) {
    let ms = email.get("received_at").and_then(iso_to_ms);
    let offset = ["sent_at", "received_at"]
        .into_iter()
        .filter_map(|c| email.get(c))
        .find_map(written_offset_secs);
    let stamp = record_stamp_from_unix_millis_at(ms, offset, ids::STAMP_PRECISION);
    (ms, stamp)
}

struct Emails {
    source_id: String,
}

#[async_trait]
impl Organize for Emails {
    fn name(&self) -> &'static str {
        "email"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::Rows(&EMAILS)]
    }
    async fn build(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(row) = read.get(&EMAILS, unit).await? else {
            return Ok(Output::default());
        };
        let of = |column: &str| row.get(column).unwrap_or_default();
        let (account, thread) = (of("account_id"), of("thread_id"));
        let (ms, created_at) = received(&row);
        let from = row.json("from_json")?;
        let address = from.as_ref().and_then(|f| f.pointer("/0/email"));
        let author = address.and_then(Value::as_str).and_then(Handle::email);
        Ok(Output::rows(vec![Node {
            parent_uuid: Some(ids::thread(&self.source_id, account, thread).uuid),
            created_at,
            author_handle: author.map(|h| h.as_str().to_string()),
            raw: Some((EMAILS.name, unit.to_string())),
            ..Node::new(
                &ids::email(&self.source_id, account, unit, ms),
                kinds::EMAIL,
            )
        }
        .row()]))
    }
}

struct Threads {
    source_id: String,
}

#[async_trait]
impl Organize for Threads {
    fn name(&self) -> &'static str {
        "thread"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::Values(&EMAILS, "thread_id")]
    }
    async fn build(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        // Two accounts may each have a thread of this id.
        let mut by_account: BTreeMap<String, Vec<Row>> = BTreeMap::new();
        for email in read.list(&EMAILS, "thread_id", unit).await? {
            let account = email.get("account_id").unwrap_or_default().to_string();
            by_account.entry(account).or_default().push(email);
        }
        let mut out = Vec::new();
        for (account, mut emails) in by_account {
            let at = |e: &Row| e.get("received_at").map(str::to_string);
            emails.sort_by_cached_key(|e| (at(e), e.key().to_string()));
            let subject = emails[0].get("subject").filter(|s| !s.is_empty());
            let first = emails.iter().map(received).filter(|(ms, _)| ms.is_some());
            let first = first.min_by_key(|(ms, _)| *ms);
            let id = ids::thread(&self.source_id, &account, unit);
            let uuid = id.uuid.clone();
            out.push(
                Node {
                    name: Some(name_shown(subject.unwrap_or(NO_SUBJECT))),
                    parent_uuid: Some(ids::account(&self.source_id, &account).uuid),
                    is_document: true,
                    created_at: first.and_then(|(_, stamp)| stamp),
                    ..Node::new(&id, kinds::EMAIL_THREAD)
                }
                .row(),
            );
            let mut labels = BTreeSet::new();
            for email in &emails {
                let on = read.list(&EMAIL_MAILBOXES, "email_id", email.key()).await?;
                labels.extend(
                    on.iter()
                        .filter_map(|l| l.get("mailbox_id").map(str::to_string)),
                );
            }
            out.extend(labels.iter().map(|label| {
                let under = ids::mailbox(&self.source_id, &account, label);
                Filing {
                    node_uuid: uuid.clone(),
                    under_uuid: under.uuid,
                }
                .row()
            }));
        }
        Ok(Output::rows(out))
    }
}

/// Every account and label. A label's place comes from the names of the
/// others, and there are few, so one unit builds them all.
struct Labels {
    source_id: String,
}

#[async_trait]
impl Organize for Labels {
    fn name(&self) -> &'static str {
        "labels"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::One("labels")]
    }
    async fn build(&self, _: &str, read: &Reader) -> anyhow::Result<Output> {
        let mut shared = Shared::default();
        for row in read.whole(&ACCOUNTS).await? {
            let payload = row.json("payload")?;
            let id = row.key().to_string();
            shared.accounts.extend(payload.map(|p| (id, p)));
        }
        for row in read.whole(&MAILBOXES).await? {
            let Some(payload) = row.json("payload")? else {
                continue;
            };
            let account = row.get("account_id").unwrap_or_default().to_string();
            shared
                .mailbox_accounts
                .insert(row.key().to_string(), account);
            shared.mailboxes.push(payload);
        }
        let nodes = containers(&self.source_id, &shared);
        Ok(Output::rows(nodes.iter().map(|n| Node::of(n).row())))
    }
}
