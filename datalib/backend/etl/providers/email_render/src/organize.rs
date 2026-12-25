//! A mail source as nodes: each email alone, its thread, and the account
//! with its labels.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Context;
use async_trait::async_trait;
use datalib_etl::blob_cas::CasEdgeRow;
use datalib_etl::bulk::BulkUpsertable;
use datalib_etl_chat_common::organize::{CHATS, MESSAGES};
use datalib_etl_chat_common::render::{chat_part, layout_params, InChat};
use datalib_etl_email::ingest::listed::LISTED;
use datalib_etl_email::ingest::schema_raw::{EmlBlobRow, REMOTE_MEDIA};
use datalib_etl_email::mailbox_labels::{paths_by_id, MailboxNode};
use datalib_etl_organize::{text, Function, NodeParts, Output, Reader, Row, Source, Table, Units};
use datalib_etl_render::processor::NodeName;
use datalib_id::composite_key;
use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
use datalib_schema::providers::Provider;

use crate::eml::Eml;
use crate::raw::{ACCOUNTS, EMAILS, EMLS, FILED, KEYWORDS, MAILBOXES, READ_MARKS};
use crate::render::{self, Beside, OutlinkFormat, RENDER_VERSION, SOURCE_LABEL};
use crate::{ids, labels};

const ONLY_RENDER_LABELS: &str = "only_render_labels";

/// The mailboxes `only_render_labels` names. A thread is shown when any of
/// its emails is in one.
static KEPT: Table = Table {
    name: "organize_kept_mailboxes",
    key: "mailbox",
    columns: &[
        // The label as the config has it: the names from the top down.
        text("path"),
    ],
};

static FUNCTIONS: &[Function] = &[
    Function::new("kept", Units::Rows(&MAILBOXES)).writes(&KEPT),
    // Whether the config names a label there is none of.
    Function::new("filter", Units::One("filter")),
    // The threads that are shown, one for each account with an email in it.
    Function::new("placed", Units::Values(&EMAILS, "thread_id")).writes(&CHATS),
    // The account and every label in it, whose place in the tree is in their
    // names.
    Function::new("account", Units::Rows(&ACCOUNTS))
        .and(Units::Values(&MAILBOXES, "account_id"))
        .and(Units::Values(&CHATS, "place")),
    // What `In-Reply-To` finds an email by.
    Function::new("named", Units::Rows(&EMAILS)).writes(&MESSAGES),
    Function::new("message", Units::Rows(&EMAILS)),
    Function::new("thread", Units::Rows(&CHATS)),
];

pub struct Email {
    pub source_id: String,
    /// The step whose blob store holds each `.eml`.
    pub files_in: String,
    pub outlink: Option<OutlinkFormat>,
    /// Sorted; every thread is shown when it is empty.
    pub only_labels: BTreeSet<String>,
}

#[async_trait]
impl Source for Email {
    fn id(&self) -> &str {
        &self.source_id
    }
    fn version(&self) -> u32 {
        RENDER_VERSION
    }
    fn params(&self) -> String {
        let Email {
            files_in,
            outlink,
            only_labels,
            ..
        } = self;
        let layout = layout_params();
        format!("{layout} files in {files_in} outlink {outlink:?} labels {only_labels:?}")
    }
    fn raw(&self) -> Vec<&'static Table> {
        vec![
            &ACCOUNTS,
            &MAILBOXES,
            &EMAILS,
            &FILED,
            &KEYWORDS,
            &EMLS,
            &READ_MARKS,
        ]
    }
    fn functions(&self) -> &'static [Function] {
        FUNCTIONS
    }
    fn nodes_of_record(&self, table: &str, record: &str) -> Vec<NodeName> {
        let email = match table {
            "emails" | LISTED => Some(record),
            t if t == EmlBlobRow::TABLE || t == REMOTE_MEDIA => EmlBlobRow::owner_id_of(record),
            _ => None,
        };
        let node = |id: &str| NodeName::Upstream(ids::KIND_EMAIL, id.to_string());
        email.map(node).into_iter().collect()
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        match name {
            "kept" => self.kept(unit, read).await,
            "filter" => self.filter(read).await,
            "placed" => self.placed(unit, read).await,
            "account" => self.account(unit, read).await,
            "named" => self.named(unit, read).await,
            "message" => self.message(unit, read).await,
            "thread" => self.thread(unit, read).await,
            other => anyhow::bail!("no function {other}"),
        }
    }
}

async fn email(unit: &str, read: &Reader) -> anyhow::Result<Row> {
    let row = read.get(&EMAILS, unit).await?;
    row.context("a unit is a row that is there")
}

/// A thread's row in `organize_chats`: two accounts may each have a thread
/// of one id.
fn thread_key(email: &Row) -> Option<String> {
    let said = |column| email.get(column).filter(|v| !v.is_empty());
    let (thread, account) = (said("thread_id")?, said("account_id")?);
    Some(format!("{thread}|{account}"))
}

/// What a reply calls an email in its thread by.
fn called(email: &Row, message_id: Option<&str>) -> Option<String> {
    let id = message_id.and_then(render::message_id_key)?;
    Some(composite_key(&[&thread_key(email)?, id]))
}

/// The mailboxes each of `emails` is in.
async fn mailboxes_of(emails: &[Row], read: &Reader) -> anyhow::Result<Vec<Vec<String>>> {
    let emails = emails.iter().map(Row::key);
    let filed = read.lists(&FILED, "email_id", emails).await?;
    let mailbox = |row: &Row| row.get("mailbox_id").map(String::from);
    let of_email = |rows: &Vec<Row>| rows.iter().filter_map(mailbox).collect();
    Ok(filed.iter().map(of_email).collect())
}

/// The names an email's label chips show, one that is held no more by its id.
async fn chips_of(mailboxes: &[String], read: &Reader) -> anyhow::Result<Vec<String>> {
    let ids = mailboxes.iter().map(String::as_str);
    let rows = read.lists(&MAILBOXES, "id", ids).await?;
    let shown = mailboxes.iter().zip(&rows).filter_map(|(id, row)| {
        let name = row.first().map(labels::chip_name);
        name.unwrap_or_else(|| Some(id.clone()))
    });
    let shown: BTreeSet<String> = shown.collect();
    Ok(shown.into_iter().collect())
}

/// The bytes of an email's one `.eml`, read, and its key in the blob store;
/// or what is said of an email that lacks it.
struct Held {
    key: String,
    eml: Eml,
    is_lost: bool,
}

async fn eml_of(email: &str, read: &Reader) -> anyhow::Result<Held> {
    let edge = read.get(&EMLS, email).await?;
    let said = |column| edge.as_ref().and_then(|row| row.get(column));
    let key = said("name").unwrap_or_default().to_string();
    let bytes = match said("blake3") {
        Some(hash) => read.bytes(hash).await?,
        // Not fetched yet, which the download says.
        None => None,
    };
    Ok(Held {
        key,
        is_lost: bytes.is_none() && said("blake3").is_some(),
        eml: bytes.map(|b| Eml::parse(&b)).unwrap_or_default(),
    })
}

impl Email {
    async fn kept(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        if self.only_labels.is_empty() {
            return Ok(Output::default());
        }
        let mut chain: Vec<MailboxNode> = Vec::new();
        let mut next = Some(unit.to_string());
        while let Some(id) = next.filter(|id| chain.iter().all(|m| m.id != *id)) {
            let mailbox = read.get(&MAILBOXES, &id).await?;
            chain.extend(mailbox.as_ref().map(labels::mailbox));
            next = mailbox.and_then(|m| m.get("parent_id").map(String::from));
        }
        let path = paths_by_id(&chain).remove(unit).unwrap_or_default();
        let is_named = self.only_labels.iter().any(|label| label.trim() == path);
        Ok(Output::rows(
            is_named.then(|| KEPT.row(unit).set("path", path)),
        ))
    }

    async fn filter(&self, read: &Reader) -> anyhow::Result<Output> {
        let kept = read.whole(&KEPT).await?;
        let is_kept = |label: &str| kept.iter().any(|row| row.get("path") == Some(label.trim()));
        for label in self.only_labels.iter().filter(|label| !is_kept(label)) {
            let what = format!(
                "{label:?}: no mailbox with this label path, so it selects no thread; \
                 check spelling / parent path"
            );
            let field = Some(ONLY_RENDER_LABELS.to_string());
            read.report(ProblemRow::new(
                &self.source_id,
                Stage::Render,
                Scope::Entity(&format!("config:{ONLY_RENDER_LABELS}:{label}")),
                None,
                Severity::Warning,
                Problem::explained(Reason::NotFound, field, &what),
            ));
        }
        Ok(Output::default())
    }

    async fn placed(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let emails = read.list(&EMAILS, "thread_id", unit).await?;
        let mailboxes = match self.only_labels.is_empty() {
            true => vec![Vec::new(); emails.len()],
            false => mailboxes_of(&emails, read).await?,
        };
        let shown = read.settle(|known| {
            let is_kept = |id: &String| known.get(&KEPT, id).is_some();
            // Every one is asked for, so that they are read together.
            let is_shown = |ids: &Vec<String>| ids.iter().filter(|id| is_kept(id)).count() > 0;
            let shown = mailboxes.iter().map(is_shown);
            Ok(shown.collect::<Vec<bool>>())
        });
        let shown = shown.await?;
        let mut rows = BTreeMap::new();
        for (email, is_shown) in emails.iter().zip(shown) {
            let Some(key) = thread_key(email) else {
                continue;
            };
            if is_shown || self.only_labels.is_empty() {
                let account = email.get("account_id").map(String::from);
                rows.insert(key.clone(), CHATS.row(key).set("place", account));
            }
        }
        Ok(Output::rows(rows.into_values()))
    }

    async fn account(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let account = read.get(&ACCOUNTS, unit).await?;
        let account = render::account(&self.source_id, unit, account.as_ref());
        let mailboxes = read.list(&MAILBOXES, "account_id", unit).await?;
        let mailboxes: Vec<MailboxNode> = mailboxes.iter().map(labels::mailbox).collect();
        let tree = labels::tree(&self.source_id, &account, &mailboxes);
        let nodes = std::iter::once(&account).chain(&tree);
        let nodes = nodes.map(|node| NodeParts::place(node, Provider::Email, SOURCE_LABEL));
        Ok(Output::nodes(nodes.collect::<anyhow::Result<Vec<_>>>()?))
    }

    async fn named(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let email = email(unit, read).await?;
        let row = called(&email, email.get("message_id")).map(|called| {
            let node = render::identity(&self.source_id, &email).0.uuid;
            MESSAGES
                .row(unit)
                .set("called", called)
                .set("node_uuid", node)
        });
        Ok(Output::rows(row))
    }

    /// The email that `email` answers. A mailing list's copy and one's own of
    /// one email share a `Message-ID`: either will do.
    async fn answered(&self, email: &Row, read: &Reader) -> anyhow::Result<Option<String>> {
        let Some(called) = called(email, email.get("in_reply_to")) else {
            return Ok(None);
        };
        let found = read.list(&MESSAGES, "called", &called).await?;
        let other = found.iter().find(|m| m.key() != email.key());
        Ok(other.and_then(|m| m.get("node_uuid")).map(String::from))
    }

    async fn message(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let email = email(unit, read).await?;
        let Some(key) = thread_key(&email) else {
            let what = "it names no account or no thread, so nothing says where it is";
            let what = Problem::explained(Reason::NoIdentity, None, what);
            read.report_row(&EMAILS, unit, Severity::Error, what);
            return Ok(Output::default());
        };
        if read.get(&CHATS, &key).await?.is_none() {
            return Ok(Output::default());
        }
        let filed = mailboxes_of(std::slice::from_ref(&email), read).await?;
        let mailboxes = chips_of(&filed.concat(), read).await?;
        let keywords = read.list(&KEYWORDS, "email_id", unit).await?;
        let mark = read.get(&READ_MARKS, unit).await?;
        let reply_to = self.answered(&email, read).await?;
        let held = eml_of(unit, read).await?;
        let beside = Beside {
            mailboxes,
            flags: labels::flags(&keywords),
            is_unread: mark.is_some_and(|m| m.get("read") == Some("0")),
            reply_to,
            outlink: self.outlink,
            eml_key: held.key,
            is_eml_lost: held.is_lost,
        };
        let (source, files_in) = (&self.source_id, &self.files_in);
        let (items, files) = render::items(source, files_in, &email, &held.eml, beside);
        let account = email.get("account_id").unwrap_or_default();
        let thread = email.get("thread_id").unwrap_or_default();
        let chat = InChat {
            profile: &render::profile(),
            source_id: source,
            files_in,
            document_uuid: ids::thread(source, account, thread).uuid,
            place_uuid: ids::account(source, account).uuid,
            upstream_account: Some(account.to_string()),
        };
        let received = render::identity(source, &email).1;
        let mut nodes = Vec::new();
        for (line, item) in items.into_iter().enumerate() {
            nodes.extend(chat.message(item, render::order(&email, received, line), &files)?);
        }
        Ok(Output::nodes(nodes))
    }

    async fn thread(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let placed = read.get(&CHATS, unit).await?;
        let placed = placed.context("a unit is a row that is there")?;
        let account = placed.get("place").context("its account")?;
        let thread = unit.strip_suffix(account).and_then(|t| t.strip_suffix('|'));
        let thread = thread.context("a thread in an account")?;
        let mut emails = read.list(&EMAILS, "thread_id", thread).await?;
        emails.retain(|e| e.get("account_id") == Some(account));
        emails.sort_by_cached_key(|e| {
            let received = render::identity(&self.source_id, e).1;
            (received.unwrap_or(i64::MIN), e.key().to_string())
        });
        let first = emails.first().context("a thread that is shown has one")?;
        let account = read.get(&ACCOUNTS, account).await?;
        let mailboxes = mailboxes_of(&emails, read).await?;
        let filed = BTreeSet::from_iter(mailboxes.concat());
        let mut talked = Vec::new();
        if !render::has_subject(first) {
            for email in &emails {
                talked.push(eml_of(email.key(), read).await?.eml);
                if !talked.last().is_some_and(Eml::is_chat) {
                    talked.clear();
                    break;
                }
            }
        }
        let talked = render::talked_with(&talked);
        let mut chat = render::thread(&self.source_id, first, account.as_ref(), filed, talked);
        if let Some(outlink) = self.outlink {
            let names = chips_of(&mailboxes[0], read).await?;
            chat.source_url = outlink.link(first, &names);
        }
        let sum = read.adds_up(&chat.chat_uuid).await?;
        let own = chat_part(&render::profile(), &self.source_id, &chat, sum)?;
        Ok(Output::nodes([own]))
    }
}
