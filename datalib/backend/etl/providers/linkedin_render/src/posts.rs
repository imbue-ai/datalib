//! Render the user's own LinkedIn posts and the comments they left,
//! grouped into one chat-style thread per post.

use std::collections::BTreeMap;
use std::collections::HashMap;

use anyhow::{Context, Result};
use datalib_etl::blob_cas::BlobBundle;
use datalib_etl::progress::Progress;
use datalib_etl_chat_common::people::account_contact;
use datalib_etl_chat_common::render::{render_all as cc_render_all, RenderProfile};
use datalib_etl_chat_common::types::{
    own_stamp_ms, AuthorKind, ItemKind, NormalizedAttachment, NormalizedChat, NormalizedChatItem,
    NormalizedDoc, UpstreamRef,
};
use datalib_etl_chat_common::TextFormat;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::html::{escape_md_block, md_link_dest};
use datalib_etl_render::inputs::{changed_rows, Input, Inputs};
use datalib_handle::Handle;
use serde_json::Value;

use crate::ids;
use datalib_etl_linkedin::ingest::{db_path_for, RawDb};

use crate::processor::{FeedOutcome, Source};

use crate::render::{chat_key, field, narrow_docs, nonempty, parse_date_ms, RENDER_VERSION};
use datalib_schema::providers::Provider;

/// Author label for the export owner. Every share and comment in these
/// two feeds is something the user themselves wrote.
const ME: &str = "Me";

fn profile() -> RenderProfile {
    RenderProfile {
        stamp_precision: ids::STAMP_PRECISION,
        provider: Provider::Linkedin,
        source_label: "LinkedIn".to_string(),
        chat_kind: crate::kinds::LINKEDIN_POST,
        message_kind: crate::kinds::LINKEDIN_POST_MESSAGE,
        reaction_kind: crate::kinds::LINKEDIN_POST_REACTION,
        chat_entity_kind: ids::KIND_POST,
        render_version: RENDER_VERSION,
        text_format: TextFormat::Markdown,
        layout: datalib_etl_chat_common::Layout::Conversation,
        remote_media: None,
    }
}

pub fn render_posts(
    source: &Source<'_>,
    progress: &Progress,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
) -> Result<FeedOutcome> {
    let Source {
        raw_dir,
        name: source_id,
        account,
        owner,
        account_inputs,
        range,
    } = *source;
    let db_path = db_path_for(raw_dir);
    if !db_path.exists() {
        return Ok(FeedOutcome::default());
    }

    let Some((shares, comments, changed, new_head)) = tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async {
            // Read at a commit: this store belongs to the download step, and
            // nothing committed means nothing to render from.
            let Some(db) = RawDb::open_reader(&db_path, range.pin).await? else {
                return Ok(None);
            };
            let pin = db.pin().expect("a reader is pinned at open").clone();
            let shares =
                datalib_etl::doltlite_raw::load_payloads_with_id_if_present(db.pool(), "shares")
                    .await
                    .context("load shares")?;
            let comments =
                datalib_etl::doltlite_raw::load_payloads_with_id_if_present(db.pool(), "comments")
                    .await
                    .context("load comments")?;
            let changed = changed_rows(db.pool(), range, &pin, &["shares", "comments"]).await?;
            // Closed, not dropped: the next open of this store is a
            // second connection until this one is actually gone.
            db.close().await;
            Ok::<_, anyhow::Error>(Some((shares, comments, changed, pin.commit().to_string())))
        })
    })?
    else {
        return Ok(FeedOutcome::default());
    };

    let mut chats = build_post_chats(
        source_id,
        &shares,
        &comments,
        Owner {
            account,
            handle: owner,
        },
        account_inputs,
    );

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

/// Whose export this is: the `account` label, and the handle every share
/// and comment is written under.
#[derive(Clone, Copy, Default)]
struct Owner<'a> {
    account: Option<&'a str>,
    handle: Option<&'a Handle>,
}

/// One share + its comments, sharing a post key.
struct Thread<'a> {
    /// Representative full post URL for the linkout (first row seen).
    url: String,
    /// The rows this thread was built from.
    inputs: Inputs,
    share: Option<(&'a str, &'a Value)>,
    comments: Vec<(&'a str, &'a Value)>,
}

/// Shares and comments as `(row id, payload)`: the ids are what each
/// thread declares it read, beside the account rows every document
/// carries.
fn build_post_chats(
    source_id: &str,
    shares: &[(String, Value)],
    comments: &[(String, Value)],
    owner: Owner<'_>,
    account_inputs: &[Input],
) -> Vec<NormalizedChat> {
    // BTreeMap keeps thread order stable across runs.
    let mut by_post: BTreeMap<String, Thread> = BTreeMap::new();

    for (i, (row_id, s)) in shares.iter().enumerate() {
        let link = field(s, "ShareLink");
        let key = thread_key(link, &format!("share:{i}"));
        let t = by_post.entry(key).or_insert_with(|| Thread {
            url: link.to_string(),
            inputs: Inputs::default(),
            share: None,
            comments: Vec::new(),
        });
        if t.url.is_empty() {
            t.url = link.to_string();
        }
        t.inputs.read("shares", row_id);
        // Keep the first share if a key somehow repeats (shouldn't).
        t.share.get_or_insert((row_id.as_str(), s));
    }
    for (i, (row_id, c)) in comments.iter().enumerate() {
        let link = field(c, "Link");
        let key = thread_key(link, &format!("comment:{i}"));
        let t = by_post.entry(key).or_insert_with(|| Thread {
            url: link.to_string(),
            inputs: Inputs::default(),
            share: None,
            comments: Vec::new(),
        });
        if t.url.is_empty() {
            t.url = link.to_string();
        }
        t.inputs.read("comments", row_id);
        t.comments.push((row_id.as_str(), c));
    }

    let mut chats = Vec::with_capacity(by_post.len());
    for (key, thread) in by_post {
        for input in account_inputs {
            thread.inputs.read(&input.table, &input.id);
        }
        let mut items: Vec<NormalizedChatItem> = Vec::new();

        // Opening message: the post itself, or a note that the original
        // isn't in the export when we only have comments on it.
        if let Some((row_id, s)) = thread.share {
            let date = field(s, "Date");
            let mut body = share_commentary(s).unwrap_or_default();
            // Append the shared link / media so a link-only repost still
            // has a non-empty body.
            for k in ["SharedUrl", "MediaUrl"] {
                if let Some(u) = nonempty(field(s, k)) {
                    if !body.is_empty() {
                        body.push_str("\n\n");
                    }
                    body.push_str(u);
                }
            }
            items.push(me_item(
                |at| ids::share(source_id, row_id, at),
                owner.handle,
                date,
                body,
                &thread.url,
            ));
        } else {
            // Earliest *real* comment date, or `None` when none of the
            // comments carry one — the placeholder then has no
            // timestamp to report rather than a fabricated epoch.
            let earliest = thread
                .comments
                .iter()
                .filter_map(|(_, c)| parse_date_ms(field(c, "Date")))
                .min();
            items.push(post_placeholder(source_id, &key, earliest, &thread.url));
        }

        // Comments, oldest-first.
        let mut crows = thread.comments.clone();
        crows.sort_by_key(|(_, c)| parse_date_ms(field(c, "Date")));
        for (row_id, c) in crows {
            let date = field(c, "Date");
            let body = nonempty(field(c, "Message")).unwrap_or("").to_string();
            items.push(me_item(
                |at| ids::comment(source_id, row_id, at),
                owner.handle,
                date,
                body,
                &thread.url,
            ));
        }

        let post = ids::post(source_id, &key);
        let comment_payloads: Vec<&Value> = thread.comments.iter().map(|(_, c)| *c).collect();
        chats.push(NormalizedChat {
            named_after: Vec::new(),
            contacts: account_contact(source_id, owner.handle.cloned())
                .into_iter()
                .collect(),
            inputs: thread.inputs.declared(),
            id: format!("posts:{key}"),
            containers: Vec::new(),
            filed_under: Vec::new(),
            chat_uuid: post.uuid.clone(),
            display: thread_title(thread.share.map(|(_, s)| s), &comment_payloads),
            title: None,
            author: None,
            account: owner.account.map(str::to_string),
            project: None,
            external_id: Some(post.natural_key),
            // Whole-post linkout on the thread header / chat-level row.
            source_url: nonempty(&thread.url).map(str::to_string),
            upstream_account: None,
            org_uuid: None,
            org_name: None,
            render_units: vec![NormalizedDoc {
                orphan_reactions: Vec::new(),
                document_uuid: post.uuid,
                source_ref: None,
                items,
            }],
        });
    }
    chats
}

/// `mint` gets the item's stamp once it is parsed, so the id carries
/// what the row stores.
fn me_item(
    mint: impl FnOnce(Option<i64>) -> datalib_id::Identity,
    author_handle: Option<&Handle>,
    date: &str,
    body: String,
    url: &str,
) -> NormalizedChatItem {
    let mut text = escape_md_block(&body);
    if let Some(u) = nonempty(url) {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&format!("[🔗 View on LinkedIn]({})", md_link_dest(u)));
    }
    let mut problems = Vec::new();
    let date_ms = own_stamp_ms(Some(date), "Date", parse_date_ms, &mut problems);
    let id = mint(date_ms);
    NormalizedChatItem {
        reply_to: None,
        message_uuid: id.uuid,
        author_handle: author_handle.cloned(),
        author_kind: AuthorKind::Account,
        author_display: ME.to_string(),
        date_ms,
        date_offset_secs: None,
        text: nonempty(&text).map(str::to_string),
        kind: ItemKind::Text,
        attachments: linkout(url),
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
}

fn post_placeholder(
    source_id: &str,
    key: &str,
    date_ms: Option<i64>,
    url: &str,
) -> NormalizedChatItem {
    let note = match nonempty(url) {
        Some(u) => format!("Original post not included in the LinkedIn export — {u}"),
        None => "Original post not included in the LinkedIn export.".to_string(),
    };
    let id = ids::post_origin(source_id, key, date_ms);
    NormalizedChatItem {
        reply_to: None,
        message_uuid: id.uuid,
        author_handle: None,
        author_kind: AuthorKind::Named,
        author_display: "LinkedIn".to_string(),
        date_ms,
        date_offset_secs: None,
        text: None,
        kind: ItemKind::System,
        attachments: linkout(url),
        reactions: Vec::new(),
        labels: Vec::new(),
        system_note: Some(note),
        source_url: None,
        kind_label: None,
        source_ref: Some(UpstreamRef::new(id.entity_kind, id.natural_key)),
        is_aside: false,
        branch: Vec::new(),
        unread: false,
        replies: None,
        recipients: Vec::new(),
        mentions: Vec::new(),
        problems: Vec::new(),
    }
}

/// A path-less attachment whose only job is to carry the post URL into
/// the grid row's `source_url`. The chat renderer draws attachments only
/// for attachment-kind items, so this stays invisible in the transcript.
fn linkout(url: &str) -> Vec<NormalizedAttachment> {
    match nonempty(url) {
        Some(u) => vec![NormalizedAttachment {
            href: None,
            file_name: None,
            mime_type: None,
            byte_len: None,
            source_url: Some(u.to_string()),
            ref_id: None,
            key: None,
        }],
        None => Vec::new(),
    }
}

fn thread_key(link: &str, fallback: &str) -> String {
    post_urn(link)
        .or_else(|| nonempty(link).map(str::to_string))
        .unwrap_or_else(|| fallback.to_string())
}

/// Canonical post identity (`urn:li:<type>:<id>`) parsed from a LinkedIn
/// post URL. Handles both percent-encoded
/// (`…/urn%3Ali%3Ashare%3A123`) and already-decoded (`urn:li:share:123`)
/// forms; group posts keep their `<group>-<id>` numeric tail.
fn post_urn(link: &str) -> Option<String> {
    let decoded = link.replace("%3A", ":").replace("%3a", ":");
    let start = decoded.find("urn:li:")?;
    let tail: String = decoded[start..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '-'))
        .collect();
    let parts: Vec<&str> = tail.splitn(4, ':').collect();
    match parts.as_slice() {
        ["urn", "li", ty, id] if !ty.is_empty() && !id.is_empty() => Some(tail.clone()),
        _ => None,
    }
}

/// A post's text. The export writes a post of several lines with each
/// line in quotes of its own inside the quoted CSV field, so it reads
/// `first"` / `""` / `"second` once parsed; those quotes are undone when
/// every line has them. A quote inside a line is the post's own.
fn share_commentary(share: &Value) -> Option<String> {
    let text = nonempty(field(share, "ShareCommentary"))?;
    Some(without_line_quotes(text).unwrap_or_else(|| text.to_string()))
}

fn without_line_quotes(text: &str) -> Option<String> {
    if !text.contains('\n') {
        return None;
    }
    let whole = format!("\"{text}\"");
    let lines = whole
        .split('\n')
        .map(|line| line.strip_prefix('"')?.strip_suffix('"'))
        .collect::<Option<Vec<&str>>>()?;
    Some(lines.join("\n"))
}

fn thread_title(share: Option<&Value>, comments: &[&Value]) -> String {
    let commentary = share.and_then(share_commentary);
    let snippet = commentary
        .as_deref()
        .or_else(|| comments.first().and_then(|c| nonempty(field(c, "Message"))));
    match snippet {
        Some(text) => {
            let line = text.lines().next().unwrap_or(text).trim();
            let prefix = if share.is_some() { "Post" } else { "Comment" };
            format!("{prefix}: {}", truncate(line, 80))
        }
        None if share.is_some() => "LinkedIn post".to_string(),
        None => "LinkedIn comment".to_string(),
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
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

    #[test]
    fn parses_post_urns_in_both_encodings() {
        assert_eq!(
            post_urn(
                "https://www.linkedin.com/feed/update/urn%3Ali%3AugcPost%3A7458194261025673216"
            ),
            Some("urn:li:ugcPost:7458194261025673216".to_string())
        );
        assert_eq!(
            post_urn("https://www.linkedin.com/feed/update/urn:li:share:7448081445065035776"),
            Some("urn:li:share:7448081445065035776".to_string())
        );
        // Group posts keep their <group>-<id> numeric tail.
        assert_eq!(
            post_urn("https://www.linkedin.com/feed/update/urn%3Ali%3AgroupPost%3A8702844-6496601618866335744"),
            Some("urn:li:groupPost:8702844-6496601618866335744".to_string())
        );
        // No URN → none (callers fall back to the raw link).
        assert_eq!(post_urn("https://example.com/p/1"), None);
        assert_eq!(post_urn(""), None);
    }

    fn share(link: &str, date: &str, commentary: &str) -> Value {
        json!({
            "Date": date, "ShareLink": link, "ShareCommentary": commentary,
            "SharedUrl": "", "MediaUrl": "", "Visibility": "PUBLIC",
        })
    }
    /// Regression: a post of several paragraphs rendered with a stray
    /// `"` ending its first line and a `""` line between paragraphs.
    #[test]
    fn a_multi_line_post_loses_the_exports_line_quotes() {
        assert_eq!(
            share_commentary(&share("l", "d", "Engage.\"\n\"\"\n\"Make it \"so\".")).as_deref(),
            Some("Engage.\n\nMake it \"so\".")
        );
        assert_eq!(
            share_commentary(&share("l", "d", "\"Fascinating\" barely covers it.")).as_deref(),
            Some("\"Fascinating\" barely covers it."),
            "one line is left as written"
        );
        assert_eq!(
            share_commentary(&share("l", "d", "Line one\nLine two")).as_deref(),
            Some("Line one\nLine two"),
            "lines without the quotes are left as written"
        );
    }

    fn comment(link: &str, date: &str, msg: &str) -> Value {
        json!({ "Date": date, "Link": link, "Message": msg })
    }

    #[test]
    fn groups_share_and_comment_on_same_post() {
        let ugc = "https://www.linkedin.com/feed/update/urn%3Ali%3AugcPost%3A7458194261025673216";
        let shares = vec![share(ugc, "2026-05-07 16:41:18", "My post body")];
        let comments = vec![comment(ugc, "2026-05-08 09:00:00", "Following up")];

        let chats = build_post_chats(
            "li",
            &with_ids(&shares),
            &with_ids(&comments),
            Owner::default(),
            &[],
        );
        assert_eq!(chats.len(), 1, "share + comment on same URN merge");
        let items = &chats[0].render_units[0].items;
        assert_eq!(items.len(), 2, "post + one comment");
        // Post opens the thread, oldest-first.
        assert!(items[0].text.as_deref().unwrap().contains("My post body"));
        assert!(items[1].text.as_deref().unwrap().contains("Following up"));
        // Every item carries the linkout in source_url.
        for it in items {
            assert_eq!(
                it.attachments[0].source_url.as_deref(),
                Some(ugc),
                "linkout on every item"
            );
            assert!(
                it.text.as_deref().unwrap().contains("View on LinkedIn"),
                "inline linkout in body"
            );
        }
        assert_eq!(chats[0].display, "Post: My post body");
        // Whole-post linkout on the thread header / chat-level row.
        assert_eq!(chats[0].source_url.as_deref(), Some(ugc));
    }

    /// A post and a comment are what was typed: escaped on the page,
    /// as typed in the thread's title.
    #[test]
    fn a_post_in_markup_renders_escaped() {
        let ugc = "https://www.linkedin.com/feed/update/urn%3Ali%3AugcPost%3A1";
        let shares = vec![share(ugc, "2026-05-07 16:41:18", "<script>x</script> & co")];
        let comments = vec![comment(ugc, "2026-05-08 09:00:00", "# <b>co</b>")];
        let chats = build_post_chats(
            "li",
            &with_ids(&shares),
            &with_ids(&comments),
            Owner::default(),
            &[],
        );
        let items = &chats[0].render_units[0].items;
        assert_eq!(
            items[0].text.as_deref(),
            Some(&*format!(
                "&lt;script&gt;x&lt;/script&gt; &amp; co\n\n[🔗 View on LinkedIn]({ugc})"
            ))
        );
        assert!(items[1]
            .text
            .as_deref()
            .unwrap()
            .starts_with("\\# &lt;b&gt;co&lt;/b&gt;\n"));
        assert_eq!(chats[0].display, "Post: <script>x</script> & co");
    }

    /// The owner's posts and comments are written under the export's
    /// address, so they are a chip like anyone else's message.
    #[test]
    fn the_owners_items_carry_the_owners_handle() {
        let ugc = "https://www.linkedin.com/feed/update/urn%3Ali%3AugcPost%3A1";
        let picard = Handle::email("jlpicard@starfleet.gov").unwrap();
        let owner = Owner {
            account: Some("jlpicard@starfleet.gov"),
            handle: Some(&picard),
        };
        let chats = build_post_chats(
            "li",
            &with_ids(&[share(ugc, "2026-05-07 16:41:18", "Engage.")]),
            &with_ids(&[comment(ugc, "2026-05-08 09:00:00", "Make it so.")]),
            owner,
            &[],
        );
        for item in &chats[0].render_units[0].items {
            assert_eq!(item.author_handle.as_ref(), Some(&picard));
            assert_eq!(item.author_display, "Me");
        }
    }

    #[test]
    fn comment_only_thread_notes_missing_original() {
        let act = "https://www.linkedin.com/feed/update/urn%3Ali%3Aactivity%3A7401794121226567681";
        let chats = build_post_chats(
            "li",
            &[],
            &with_ids(&[comment(act, "2026-04-30 15:32:07", "Great point!")]),
            Owner::default(),
            &[],
        );
        assert_eq!(chats.len(), 1);
        let items = &chats[0].render_units[0].items;
        assert_eq!(items.len(), 2, "placeholder + one comment");
        assert!(matches!(items[0].kind, ItemKind::System));
        assert!(items[0]
            .system_note
            .as_deref()
            .unwrap()
            .contains("not included in the LinkedIn export"));
        assert_eq!(items[0].attachments[0].source_url.as_deref(), Some(act));
        assert!(items[1].text.as_deref().unwrap().contains("Great point!"));
        assert_eq!(chats[0].display, "Comment: Great point!");
        assert_eq!(chats[0].source_url.as_deref(), Some(act));
    }

    #[test]
    fn distinct_posts_stay_separate() {
        let a = "https://www.linkedin.com/feed/update/urn%3Ali%3Ashare%3A111";
        let b = "https://www.linkedin.com/feed/update/urn%3Ali%3Ashare%3A222";
        let chats = build_post_chats(
            "li",
            &with_ids(&[
                share(a, "2026-01-01 00:00:00", "A"),
                share(b, "2026-01-02 00:00:00", "B"),
            ]),
            &[],
            Owner::default(),
            &[],
        );
        assert_eq!(chats.len(), 2, "two distinct posts → two threads");
    }
}
