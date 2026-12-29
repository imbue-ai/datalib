//! The account's own posts and the comments it left, as one document for
//! each post.

use datalib_etl_chat_common::render::RenderProfile;
use datalib_etl_chat_common::types::{
    own_stamp_ms, AuthorKind, ItemKind, NormalizedAttachment, NormalizedChat, NormalizedChatItem,
};
use datalib_etl_chat_common::Layout;
use datalib_etl_render::blocks::{self, typed, Block};
use datalib_handle::Handle;
use datalib_id::Identity;
use serde_json::Value;

use crate::ids;
use crate::raw::{field, parse_date_ms};

pub fn profile() -> RenderProfile {
    RenderProfile {
        chat_kind: crate::kinds::LINKEDIN_POST,
        message_kind: crate::kinds::LINKEDIN_POST_MESSAGE,
        reaction_kind: crate::kinds::LINKEDIN_POST_REACTION,
        chat_entity_kind: ids::KIND_POST,
        layout: Layout::Conversation,
        ..crate::render::profile()
    }
}

/// The post a share is, or a comment is on, by the link on its row; one
/// with no link is on a post of its own.
pub fn post_of(link: Option<&str>, table: &str, row: &str) -> String {
    match link {
        Some(link) => post_urn(link).unwrap_or_else(|| link.to_string()),
        None => format!("{table}:{row}"),
    }
}

/// The post itself, with the link and the picture it shares, so that a
/// repost of only a link says something.
pub fn share(source_id: &str, id: &str, row: &Value, me: Option<Handle>) -> NormalizedChatItem {
    let mut body = typed(&commentary(row).unwrap_or_default());
    for column in ["SharedUrl", "MediaUrl"] {
        body.extend(typed(field(row, column).unwrap_or("")));
    }
    let mint = |at| ids::share(source_id, id, at);
    by_me(mint, me, row, body, field(row, "ShareLink"))
}

pub fn comment(source_id: &str, id: &str, row: &Value, me: Option<Handle>) -> NormalizedChatItem {
    let body = typed(row["Message"].as_str().unwrap_or(""));
    let mint = |at| ids::comment(source_id, id, at);
    by_me(mint, me, row, body, field(row, "Link"))
}

/// Everything in the two CSVs is the account's own.
fn by_me(
    mint: impl FnOnce(Option<i64>) -> Identity,
    me: Option<Handle>,
    row: &Value,
    mut text: Vec<Block>,
    url: Option<&str>,
) -> NormalizedChatItem {
    if let Some(url) = url {
        let view = blocks::link(url, vec![blocks::text("🔗 View on LinkedIn")]);
        text.push(Block::Para(vec![view]));
    }
    let mut problems = Vec::new();
    let date_ms = own_stamp_ms(field(row, "Date"), "Date", parse_date_ms, &mut problems);
    NormalizedChatItem {
        author_handle: me,
        author_kind: AuthorKind::Account,
        text,
        attachments: linkout(url),
        problems,
        ..NormalizedChatItem::new(mint(date_ms), date_ms)
    }
}

/// What stands for a post the export leaves out, being someone else's: it
/// is dated by the first comment on it.
pub fn left_out(
    source_id: &str,
    post: &str,
    first_comment: Option<i64>,
    url: Option<&str>,
) -> NormalizedChatItem {
    let note = "Original post not included in the LinkedIn export";
    let note = match url {
        Some(url) => format!("{note} — {url}"),
        None => format!("{note}."),
    };
    let id = ids::post_origin(source_id, post, first_comment);
    NormalizedChatItem {
        author_kind: AuthorKind::Named,
        author_display: "LinkedIn".to_string(),
        kind: ItemKind::System,
        attachments: linkout(url),
        system_note: Some(note),
        ..NormalizedChatItem::new(id, first_comment)
    }
}

/// An attachment with no file, which only carries the post's URL to the
/// node's `source_url`: a chat draws the attachments of attachment items
/// alone.
fn linkout(url: Option<&str>) -> Vec<NormalizedAttachment> {
    let carry = |url: &str| NormalizedAttachment {
        href: None,
        file_name: None,
        mime_type: None,
        byte_len: None,
        source_url: Some(url.to_string()),
        ref_id: None,
        key: None,
    };
    url.map(carry).into_iter().collect()
}

/// The post's own node, from its share and the first comment on it.
pub fn post(
    source_id: &str,
    post: &str,
    share: Option<&Value>,
    comment: Option<&Value>,
    me: Option<Handle>,
) -> NormalizedChat {
    let link = |row: Option<&Value>, column| row.and_then(|r| field(r, column)).map(String::from);
    NormalizedChat {
        account_handles: me.into_iter().collect(),
        source_url: link(share, "ShareLink").or_else(|| link(comment, "Link")),
        ..NormalizedChat::new(ids::post(source_id, post), title(share, comment))
    }
}

fn title(share: Option<&Value>, comment: Option<&Value>) -> String {
    let kind = if share.is_some() { "Post" } else { "Comment" };
    let said = share.and_then(commentary);
    let said = said.or_else(|| Some(field(comment?, "Message")?.to_string()));
    match said.as_deref().and_then(|text| text.lines().next()) {
        Some(line) => format!("{kind}: {}", truncate(line.trim(), 80)),
        None => format!("LinkedIn {}", kind.to_lowercase()),
    }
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
fn commentary(share: &Value) -> Option<String> {
    let text = field(share, "ShareCommentary")?;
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

    /// Regression: a post of several paragraphs rendered with a stray
    /// `"` ending its first line and a `""` line between paragraphs.
    #[test]
    fn a_multi_line_post_loses_the_exports_line_quotes() {
        let read = |text: &str| commentary(&json!({ "ShareCommentary": text })).unwrap();
        assert_eq!(
            read("Engage.\"\n\"\"\n\"Make it \"so\"."),
            "Engage.\n\nMake it \"so\"."
        );
        for as_written in ["\"Fascinating\" barely covers it.", "Line one\nLine two"] {
            assert_eq!(read(as_written), as_written);
        }
    }

    /// What was typed is escaped on the page, and as typed in the title.
    #[test]
    fn a_post_in_markup_renders_escaped() {
        let url = "https://www.linkedin.com/feed/update/urn%3Ali%3AugcPost%3A1";
        let said = json!({"ShareLink": url, "ShareCommentary": "<script>x</script> & co"});
        let item = share("li", url, &said, None);
        assert_eq!(
            blocks::draw(&item.text).trim_end(),
            format!("&lt;script&gt;x&lt;/script&gt; &amp; co\n\n[🔗 View on LinkedIn]({url})")
        );
        assert_eq!(title(Some(&said), None), "Post: <script>x</script> & co");
    }

    #[test]
    fn a_post_is_called_what_it_or_its_first_comment_says() {
        let share = json!({"ShareCommentary": "Engage.\nAgain."});
        let (bare, comment) = (json!({}), json!({"Message": "Great point!"}));
        for (share, comment, want) in [
            (Some(&share), Some(&comment), "Post: Engage."),
            (Some(&bare), Some(&comment), "Post: Great point!"),
            (Some(&bare), None, "LinkedIn post"),
            (None, Some(&comment), "Comment: Great point!"),
            (None, Some(&bare), "LinkedIn comment"),
        ] {
            assert_eq!(title(share, comment), want);
        }
    }
}
