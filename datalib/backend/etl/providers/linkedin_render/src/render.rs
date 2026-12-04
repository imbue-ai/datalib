//! Render LinkedIn's message-shaped feeds into markdown via the shared
//! chat renderer.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Context, Result};
use datalib_etl::blob_cas::BlobBundle;
use datalib_etl::progress::Progress;
use datalib_etl_chat_common::render::{render_all as cc_render_all, RenderProfile};
use datalib_etl_chat_common::types::{
    own_stamp_ms, AuthorKind, ItemKind, NamedPerson, NormalizedChat, NormalizedChatItem,
    NormalizedDoc, UpstreamRef,
};
use datalib_etl_chat_common::TextFormat;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::inputs::{changed_rows, keys_reading, Input, Inputs, RawRange, RenderUnit};
use datalib_handle::Handle;
use serde_json::Value;

use crate::ids;
use datalib_etl_linkedin::ingest::schema_raw::message_tables;
use datalib_etl_linkedin::ingest::{db_path_for, RawDb};

use crate::processor::{FeedOutcome, Source};
use datalib_schema::providers::Provider;

/// Bump when the item-shape / column mapping changes meaningfully.
/// v3: `account` is the export owner's primary email (else profile
/// name) on every row, in place of the source name on connections.
/// v4: ids are minted through `datalib_id`, every row carries its
///     backpointer, and a message's id carries its stamp in its leading
///     bits (`datalib_id`'s v8 layout). The raw `connections` key is the
///     profile URL now, so an existing root resets and downloads again;
///     every uuid moved.
/// v6: a connection's page uses the shared contact labels — Org, Title,
///     Email — rather than the export's column names.
/// v7: a post of several lines loses the quotes the export puts around
///     each line.
/// v8: a connection's photo reaches the index as the URL the app serves
///     it at.
/// v9: a photo no browser draws (the SVG ghost avatar) has no URL.
/// v10: a connection is its own conversation, the connections list is
///     the channel alone, and its email address has a column.
/// v11: a connection's page leads with its chip, and lists every handle
///     as one.
/// v12: a connection and a message's sender carry a `linkedin:` handle,
///     and the owner's posts and comments their primary address.
/// v13: a connection's photo is linked where the blob store holds it,
///     and one the store lacks is a `blob_missing` problem.
/// v14: the owner's address is marked as the account's own on their
///     posts, so search reads it as `me`.
/// v15: the tables no feed reads are counted on record.
/// v16: the profile's skills render, one page with a row per skill.
/// v17: the tables no feed reads are a note, not a warning.
/// v18: a connection has no photo: the ones earlier builds fetched are
///      no longer read.
/// v19: the connections sit under one People place.
/// v20: the skills page's row is its node, which names no account.
/// v21: each chat's render unit is its raw key, not its document uuid.
pub const RENDER_VERSION: u32 = 21;

fn profile() -> RenderProfile {
    RenderProfile {
        stamp_precision: ids::STAMP_PRECISION,
        provider: Provider::Linkedin,
        source_label: "LinkedIn".to_string(),
        chat_kind: crate::kinds::LINKEDIN_CHAT,
        message_kind: crate::kinds::LINKEDIN_MESSAGE,
        reaction_kind: crate::kinds::LINKEDIN_REACTION,
        chat_entity_kind: ids::KIND_CONVERSATION,
        render_version: RENDER_VERSION,
        text_format: TextFormat::Plain,
        layout: datalib_etl_chat_common::Layout::Chat,
        remote_media: None,
    }
}

/// Render every message-shaped table in the raw store under `raw_dir`.
/// No-op if the raw store is absent; each individual table is skipped if
/// it's missing or empty. Conversations from different feeds keep
/// distinct ids (namespaced by table) so they never collide.
pub fn render(
    source: &Source<'_>,
    progress: &Progress,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
) -> Result<FeedOutcome> {
    let Source {
        raw_dir,
        name: source_id,
        account,
        owner: _,
        account_inputs,
        range,
    } = *source;
    let db_path = db_path_for(raw_dir);
    if !db_path.exists() {
        return Ok(FeedOutcome::default());
    }

    // One open for every table, not one per table: reopening a doltlite
    // store while the last connection is still closing is what makes a
    // later `dolt_commit` fail.
    let Some((by_table, changed, new_head)) = tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async {
            // Read at a commit: this store belongs to the download step, and
            // nothing committed means nothing to render from.
            let Some(db) = RawDb::open_reader(&db_path, range.pin).await? else {
                return Ok(None);
            };
            let pin = db.pin().expect("a reader is pinned at open").clone();
            let mut loaded = Vec::new();
            for table in message_tables() {
                loaded.push((
                    table,
                    datalib_etl::doltlite_raw::load_payloads_with_id_if_present(db.pool(), table)
                        .await
                        .with_context(|| format!("load {table}"))?,
                ));
            }
            let changed = changed_rows(db.pool(), range, &pin, &message_tables()).await?;
            db.close().await;
            Ok::<_, anyhow::Error>(Some((loaded, changed, pin.commit().to_string())))
        })
    })?
    else {
        return Ok(FeedOutcome::default());
    };

    let mut chats: Vec<NormalizedChat> = Vec::new();
    for (table, rows) in &by_table {
        chats.extend(build_chats(source_id, table, rows, account, account_inputs));
    }

    // The conversation id lives inside the payload, so a changed row
    // maps to its chat only through the rows just loaded.
    let mut outcome = narrow_docs(&mut chats, chat_key, changed, range, new_head);

    let blobs: HashMap<String, BlobBundle> = HashMap::new();
    let s = cc_render_all(
        &profile(),
        &chats,
        source_id,
        &datalib_etl::blob_cas::step_of_tree(raw_dir),
        &blobs,
        progress,
        on_doc_complete,
    )?;
    outcome.render_units.extend(s.render_units);
    Ok(outcome)
}

pub(crate) fn chat_key(c: &NormalizedChat) -> (&str, &[Input]) {
    (c.id.as_str(), c.inputs.as_slice())
}

/// What to render: the documents the driver found stale, plus the ones a
/// new or changed row maps to through the rows just loaded. A removed
/// row's document reaches here through the driver, having declared the
/// row. `docs` keeps only those; the outcome names each with nothing.
pub(crate) fn narrow_docs<T>(
    docs: &mut Vec<T>,
    key_of: impl Fn(&T) -> (&str, &[Input]),
    changed: Option<HashMap<String, HashSet<String>>>,
    range: RawRange<'_>,
    new_head: String,
) -> FeedOutcome {
    let forward = changed.map(|changed| keys_reading(&changed, docs.iter().map(&key_of)));
    let render = range.narrow(forward.as_ref());
    let outcome = FeedOutcome {
        new_head: Some(new_head),
        lists_people: false,
        render_units: render
            .iter()
            .flatten()
            .map(|key| RenderUnit {
                key: key.clone(),
                inputs: Vec::new(),
            })
            .collect(),
    };
    if let Some(render) = &render {
        docs.retain(|d| render.contains(key_of(d).0));
    }
    outcome
}

/// Rows as `(row id, payload)`: the id is what the conversation declares
/// it read, beside the account rows every document carries.
fn build_chats(
    source_id: &str,
    table: &str,
    rows: &[(String, Value)],
    account: Option<&str>,
    account_inputs: &[Input],
) -> Vec<NormalizedChat> {
    // BTreeMap keeps conversation order stable across runs.
    // Rows as `(raw row id, payload)`: the id is the message's key.
    type Conversation<'a> = (Vec<(&'a str, &'a Value)>, Inputs);
    let mut by_conv: BTreeMap<String, Conversation<'_>> = BTreeMap::new();
    for (row_id, p) in rows {
        let conv = field(p, "CONVERSATION ID");
        let (rows, inputs) = by_conv.entry(conv.to_string()).or_default();
        inputs.read(table, row_id);
        rows.push((row_id.as_str(), p));
    }

    let mut chats = Vec::with_capacity(by_conv.len());
    for (conv, (rows, inputs)) in by_conv {
        for input in account_inputs {
            inputs.read(&input.table, &input.id);
        }
        let mut items: Vec<NormalizedChatItem> = rows
            .iter()
            .map(|(row_id, p)| {
                let from = field(p, "FROM");
                let date = field(p, "DATE");
                let content = field(p, "CONTENT");
                let mut problems = Vec::new();
                let date_ms = own_stamp_ms(Some(date), "DATE", parse_date_ms, &mut problems);
                let id = ids::message(source_id, table, row_id, date_ms);
                NormalizedChatItem {
                    reply_to: None,
                    message_uuid: id.uuid,
                    author_handle: Handle::linkedin_profile_url(field(p, "SENDER PROFILE URL")),
                    author_kind: match nonempty(from) {
                        Some(_) => AuthorKind::Named,
                        None => AuthorKind::Unknown,
                    },
                    author_display: nonempty(from).unwrap_or("Unknown").to_string(),
                    date_ms,
                    date_offset_secs: None,
                    text: nonempty(content).map(str::to_string),
                    kind: ItemKind::Text,
                    attachments: Vec::new(),
                    reactions: Vec::new(),
                    labels: Vec::new(),
                    system_note: None,
                    source_url: None,
                    kind_label: None,
                    source_ref: Some(UpstreamRef::new(id.entity_kind, id.natural_key)),
                    is_aside: false,
                    branch: Vec::new(),
                    unread: false,
                    replies: None,
                    recipients: Vec::new(),
                    mentions: Vec::new(),
                    problems,
                }
            })
            .collect();
        items.sort_by_key(|i| i.date_ms);

        let payloads: Vec<&Value> = rows.iter().map(|(_, p)| *p).collect();
        let title = nonempty(field(payloads[0], "CONVERSATION TITLE"));
        let display = title
            .map(str::to_string)
            .unwrap_or_else(|| participants(&payloads));
        let named_after = match title {
            Some(_) => Vec::new(),
            None => named_after(&payloads),
        };

        let conversation = ids::conversation(source_id, table, &conv);
        chats.push(NormalizedChat {
            named_after,
            account_handles: Vec::new(),
            inputs: inputs.declared(),
            id: format!("{table}:{conv}"),
            containers: Vec::new(),
            filed_under: Vec::new(),
            chat_uuid: conversation.uuid.clone(),
            display,
            title: None,
            author: None,
            account: account.map(str::to_string),
            project: None,
            external_id: Some(conversation.natural_key),
            // No public per-conversation URL in the message export.
            source_url: None,
            upstream_account: None,
            render_units: vec![NormalizedDoc {
                orphan_reactions: Vec::new(),
                document_uuid: conversation.uuid,
                source_ref: None,
                items,
            }],
        });
    }
    chats
}

/// Distinct participant names across a conversation, in first-seen
/// order, joined for the page title when LinkedIn gave no explicit one.
fn participants(rows: &[&Value]) -> String {
    let mut seen = Vec::new();
    for p in rows {
        for key in ["FROM", "TO"] {
            if let Some(name) = nonempty(field(p, key)) {
                if !seen.iter().any(|n| n == name) {
                    seen.push(name.to_string());
                }
            }
        }
    }
    if seen.is_empty() {
        "LinkedIn conversation".to_string()
    } else {
        seen.join(", ")
    }
}

/// The people an untitled conversation is named after: each sender and
/// addressee, in first-seen order, by their profile where the row gives
/// it. `TO` and `RECIPIENT PROFILE URLS` are read as pairs only when they
/// list as many entries.
fn named_after(rows: &[&Value]) -> Vec<NamedPerson> {
    let mut out: Vec<NamedPerson> = Vec::new();
    for p in rows {
        let from = [(field(p, "FROM"), field(p, "SENDER PROFILE URL"))];
        let to_names: Vec<&str> = field(p, "TO").split(',').collect();
        let to_urls: Vec<&str> = field(p, "RECIPIENT PROFILE URLS").split(',').collect();
        let paired = to_names.len() == to_urls.len();
        let to = to_names
            .iter()
            .enumerate()
            .map(|(i, n)| (*n, if paired { to_urls[i] } else { "" }));
        for (name, url) in from.into_iter().chain(to) {
            let Some(name) = nonempty(name) else { continue };
            let person = NamedPerson {
                shown: name.to_string(),
                handle: Handle::linkedin_profile_url(url),
            };
            let seen = out.iter().any(|o| match (&o.handle, &person.handle) {
                (Some(a), Some(b)) => a == b,
                _ => o.shown == person.shown,
            });
            if !seen {
                out.push(person);
            }
        }
    }
    out
}

pub(crate) fn field<'a>(p: &'a Value, key: &str) -> &'a str {
    p.get(key).and_then(Value::as_str).unwrap_or("")
}

pub(crate) fn nonempty(s: &str) -> Option<&str> {
    let t = s.trim();
    (!t.is_empty()).then_some(t)
}

/// Parse LinkedIn's `2026-06-16 22:11:33 UTC` timestamp to unix millis,
/// or `None` on any shape we don't recognize — which the caller records
/// through `own_stamp_ms`.
pub(crate) fn parse_date_ms(s: &str) -> Option<i64> {
    let s = s.trim().trim_end_matches(" UTC").trim();
    datalib_time::parse_custom_strftime_assumed_utc(s, "%Y-%m-%d %H:%M:%S")
        .ok()
        .map(|t| t.to_unix_millis())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn with_ids(rows: &[Value]) -> Vec<(String, Value)> {
        rows.iter()
            .enumerate()
            .map(|(i, v)| (format!("row-{i}"), v.clone()))
            .collect()
    }

    fn msg(conv: &str, from: &str, to: &str, date: &str, content: &str) -> Value {
        json!({
            "CONVERSATION ID": conv, "CONVERSATION TITLE": "",
            "FROM": from, "TO": to, "DATE": date, "CONTENT": content,
            "SENDER PROFILE URL": "",
        })
    }

    #[test]
    fn groups_by_conversation_and_sorts() {
        let payloads = vec![
            msg("c1", "A", "B", "2026-06-16 22:11:33 UTC", "second"),
            msg("c1", "B", "A", "2026-06-16 04:58:21 UTC", "first"),
            msg("c2", "A", "C", "2026-01-01 00:00:00 UTC", "other"),
        ];
        let chats = build_chats("li", "messages", &with_ids(&payloads), None, &[]);
        assert_eq!(chats.len(), 2);
        let c1 = chats.iter().find(|c| c.id == "messages:c1").unwrap();
        assert_eq!(c1.render_units[0].items.len(), 2);
        assert_eq!(c1.render_units[0].items[0].text.as_deref(), Some("first"));
        assert_eq!(c1.display, "A, B");
        let named: Vec<&str> = c1.named_after.iter().map(|p| p.shown.as_str()).collect();
        assert_eq!(
            named,
            ["A", "B"],
            "an untitled conversation is named after its people"
        );
    }

    /// A message's sender is a chip by their profile, the same handle
    /// their connection carries; a sender with no profile URL has none.
    #[test]
    fn a_senders_profile_url_is_their_handle() {
        let mut picard = msg(
            "c1",
            "Jean-Luc Picard",
            "B",
            "2026-01-01 00:00:00 UTC",
            "Engage.",
        );
        picard["SENDER PROFILE URL"] = json!("https://www.linkedin.com/in/jlpicard");
        let payloads = vec![
            picard,
            msg("c1", "Q", "A", "2026-01-01 00:01:00 UTC", "Hm."),
        ];
        let chats = build_chats("li", "messages", &with_ids(&payloads), None, &[]);
        let handles: Vec<_> = chats[0].render_units[0]
            .items
            .iter()
            .map(|i| i.author_handle.clone())
            .collect();
        assert_eq!(handles, [Handle::linkedin("jlpicard"), None]);
    }

    /// An untitled conversation names its people by their profiles, so
    /// the Subject cell draws them as the same chips their connections
    /// are; a titled one names nobody.
    #[test]
    fn an_untitled_conversation_is_named_after_its_people_by_profile() {
        let mut m = msg(
            "c1",
            "Jean-Luc Picard",
            "William Riker",
            "2026-01-01 00:00:00 UTC",
            "Engage.",
        );
        m["SENDER PROFILE URL"] = json!("https://www.linkedin.com/in/jlpicard");
        m["RECIPIENT PROFILE URLS"] = json!("https://www.linkedin.com/in/wriker");
        let chats = build_chats("li", "messages", &with_ids(&[m.clone()]), None, &[]);
        let named: Vec<_> = chats[0]
            .named_after
            .iter()
            .map(|p| (p.shown.as_str(), p.handle.clone()))
            .collect();
        assert_eq!(
            named,
            [
                ("Jean-Luc Picard", Handle::linkedin("jlpicard")),
                ("William Riker", Handle::linkedin("wriker")),
            ]
        );
        m["CONVERSATION TITLE"] = json!("Bridge");
        let chats = build_chats("li", "messages", &with_ids(&[m]), None, &[]);
        assert!(chats[0].named_after.is_empty());
    }

    #[test]
    fn parses_timestamp() {
        let expected = chrono::NaiveDate::from_ymd_opt(2026, 6, 16)
            .unwrap()
            .and_hms_opt(22, 11, 33)
            .unwrap()
            .and_utc()
            .timestamp_millis();
        assert_eq!(parse_date_ms("2026-06-16 22:11:33 UTC"), Some(expected));
        // The `posts` feed sometimes omits the trailing " UTC".
        assert_eq!(parse_date_ms("2026-06-16 22:11:33"), Some(expected));
    }

    /// A date we can't read must produce no timestamp, not the epoch.
    #[test]
    fn unparseable_dates_yield_none_not_the_epoch() {
        for bad in ["", "   ", "not a date", "2026-06-16", "16/06/2026 22:11:33"] {
            assert_eq!(
                parse_date_ms(bad),
                None,
                "parse_date_ms({bad:?}) fabricated a stamp"
            );
        }
    }

    #[test]
    fn undated_message_gets_a_null_timestamp() {
        let payloads = vec![msg("c1", "A", "B", "", "undated")];
        let chats = build_chats("li", "messages", &with_ids(&payloads), None, &[]);
        assert_eq!(chats[0].render_units[0].items[0].date_ms, None);
    }
}
