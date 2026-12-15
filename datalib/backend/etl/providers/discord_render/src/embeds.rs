//! What a message shows besides its text and its files: link previews
//! and bots' cards (embeds), a forwarded message, stickers, a poll, a
//! bot's laid-out text, with no remote picture.

use serde_json::Value;

use datalib_etl_render::blocks::{
    self, bullets, joined, link, strong, text as plain, Block, Inline,
};
use datalib_etl_render::html::safe_url;

use crate::markdown::{read, Labels};

/// A link preview's description longer than this is left out: the page it
/// describes is a click away.
const PREVIEW_TEXT_MAX: usize = 300;

/// A component that is text, and one that holds others.
const TEXT_DISPLAY: i64 = 10;

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn list<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v.get(key).and_then(Value::as_array).into_iter().flatten()
}

fn para(words: impl Into<String>) -> Block {
    Block::Para(vec![plain(words)])
}

/// Each part, in order.
pub fn draw(message: &Value, labels: Labels<'_>) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::new();
    for snapshot in list(message, "message_snapshots") {
        if let Some(forwarded) = snapshot.get("message") {
            out.push(forward(forwarded, labels));
        }
    }
    out.extend(list(message, "components").flat_map(|c| laid_out_text(c, labels)));
    let content = text(message, "content").unwrap_or("");
    out.extend(list(message, "embeds").flat_map(|e| embed(e, content, labels)));
    for sticker in list(message, "sticker_items") {
        let name = text(sticker, "name").unwrap_or("sticker");
        out.push(para(format!("Sticker: {name}")));
    }
    if let Some(poll) = message.get("poll").filter(|p| p.is_object()) {
        out.extend(poll_of(poll));
    }
    out
}

fn read_field(v: &Value, key: &str, labels: Labels<'_>) -> Vec<Block> {
    text(v, key).map(|t| read(t, labels)).unwrap_or_default()
}

/// The text of a bot's laid-out message, wherever it sits in the layout.
fn laid_out_text(component: &Value, labels: Labels<'_>) -> Vec<Block> {
    let mut out = Vec::new();
    if component.get("type").and_then(Value::as_i64) == Some(TEXT_DISPLAY) {
        out.extend(read_field(component, "content", labels));
    }
    for key in ["components", "accessory"] {
        match component.get(key) {
            Some(Value::Array(inner)) => {
                out.extend(inner.iter().flat_map(|c| laid_out_text(c, labels)));
            }
            Some(inner @ Value::Object(_)) => out.extend(laid_out_text(inner, labels)),
            _ => {}
        }
    }
    out
}

fn forward(message: &Value, labels: Labels<'_>) -> Block {
    let mut parts = vec![para("Forwarded:")];
    parts.extend(read_field(message, "content", labels));
    parts.extend(draw(message, labels));
    Block::Quote(parts)
}

fn field<'a>(e: &'a Value, name: &str) -> Option<&'a str> {
    let named = list(e, "fields").find(|f| text(f, "name") == Some(name))?;
    text(named, "value")
}

fn poll_result(e: &Value) -> Vec<Block> {
    let question = field(e, "poll_question_text").unwrap_or("");
    let total = field(e, "total_votes").unwrap_or("0");
    let won = match field(e, "victor_answer_text") {
        Some(answer) => {
            let votes = field(e, "victor_answer_votes").unwrap_or("0");
            format!("{answer} ({votes} of {total})")
        }
        None => format!("no answer won ({total} votes)"),
    };
    vec![
        para(format!("Poll closed: {question}")),
        bullets(vec![vec![plain(won)]]),
    ]
}

fn stopped_message(e: &Value, labels: Labels<'_>) -> Block {
    let why: Vec<&str> = ["rule_name", "keyword_matched_content"]
        .iter()
        .filter_map(|name| field(e, name))
        .collect();
    let mut parts = vec![match why.is_empty() {
        true => para("AutoMod stopped this message"),
        false => para(format!("AutoMod stopped this message ({})", why.join(": "))),
    }];
    parts.extend(read_field(e, "description", labels));
    Block::Quote(parts)
}

/// One embed, set off as a quote. Nothing for one that says no more than
/// the link in the message's text does.
fn embed(e: &Value, content: &str, labels: Labels<'_>) -> Vec<Block> {
    match text(e, "type") {
        Some("poll_result") => return poll_result(e),
        Some("auto_moderation_message") => return vec![stopped_message(e, labels)],
        _ => {}
    }
    let url = text(e, "url").and_then(safe_url);
    let rich = text(e, "type") == Some("rich");
    let named = |key, name| e.get(key).and_then(|v| text(v, name));
    let site = named("provider", "name");
    let mut head: Vec<Inline> = site
        .into_iter()
        .chain(named("author", "name"))
        .map(plain)
        .collect();
    head.extend(match (text(e, "title"), url) {
        (Some(title), Some(url)) => Some(Inline::Strong(vec![link(url, vec![plain(title)])])),
        (Some(title), None) => Some(strong(title)),
        (None, url) => url.filter(|u| !content.contains(u)).map(blocks::url),
    });
    let mut parts: Vec<Block> = Vec::new();
    if text(e, "description").is_some_and(|d| rich || d.chars().count() <= PREVIEW_TEXT_MAX) {
        parts.extend(read_field(e, "description", labels));
    }
    let fields: Vec<Vec<Block>> = list(e, "fields")
        .map(|f| {
            blocks::labelled(
                text(f, "name").unwrap_or(""),
                read_field(f, "value", labels),
            )
        })
        .collect();
    if !fields.is_empty() {
        parts.push(Block::List {
            start: None,
            items: fields,
        });
    }
    parts.extend(named("footer", "text").map(para));
    // The site's name alone is no more than its link.
    if parts.is_empty() && head.len() <= usize::from(site.is_some()) {
        return Vec::new();
    }
    if !head.is_empty() {
        let head = joined(head.into_iter().map(|run| vec![run]), plain(" · "));
        parts.insert(0, Block::Para(head));
    }
    vec![Block::Quote(parts)]
}

fn poll_of(poll: &Value) -> Vec<Block> {
    let question = poll.get("question").and_then(|q| text(q, "text"));
    let counts: Vec<(i64, i64)> = poll
        .get("results")
        .into_iter()
        .flat_map(|r| list(r, "answer_counts"))
        .filter_map(|c| Some((c.get("id")?.as_i64()?, c.get("count")?.as_i64()?)))
        .collect();
    let answers = list(poll, "answers").map(|answer| {
        let id = answer.get("answer_id").and_then(Value::as_i64);
        let said = answer.get("poll_media").and_then(|m| text(m, "text"));
        let count = counts.iter().find(|(a, _)| Some(*a) == id).map(|(_, n)| *n);
        let count = count.map(|n| format!(" ({n})")).unwrap_or_default();
        vec![plain(format!("{}{count}", said.unwrap_or("")))]
    });
    vec![
        para(format!("Poll: {}", question.unwrap_or(""))),
        bullets(answers.collect()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_render::inputs::Inputs;
    use serde_json::json;
    use std::collections::BTreeMap;

    fn drawn(message: Value) -> Vec<String> {
        let inputs = Inputs::default();
        let none = BTreeMap::new();
        let lookup = inputs.lookup("users", &none);
        let labels = Labels {
            users: lookup,
            channels: lookup,
            roles: lookup,
        };
        draw(&message, labels)
    }

    #[test]
    fn a_link_preview_names_its_page_and_draws_no_picture() {
        let got = drawn(json!({"content": "https://a.test/warp", "embeds": [{
            "type": "article", "url": "https://a.test/warp", "title": "Warp *theory*",
            "description": "Faster.", "provider": {"name": "Starfleet"},
            "thumbnail": {"url": "https://evil.test/track.png"}}]}));
        assert_eq!(
            got,
            ["> Starfleet · **[Warp \\*theory\\*](https://a.test/warp)**\n>\n> Faster."]
        );
    }

    /// A preview with nothing but the link already in the text says
    /// nothing more.
    #[test]
    fn a_bare_preview_is_left_out() {
        let got = drawn(json!({"content": "see https://a.test/x.png", "embeds": [
            {"type": "image", "url": "https://a.test/x.png"}]}));
        assert!(got.is_empty(), "{got:?}");
        let got = drawn(json!({"content": "https://a.test/dance", "embeds": [
            {"type": "gifv", "url": "https://a.test/dance", "provider": {"name": "Gifs"},
             "video": {"url": "https://a.test/v.mp4"}}]}));
        assert!(got.is_empty(), "{got:?}");
    }

    /// Discord says these two in fields named for its own app to read.
    #[test]
    fn a_polls_result_and_a_blocked_message_are_sentences() {
        let field = |name: &str, value: &str| json!({"name": name, "value": value});
        let mut fields = vec![
            field("poll_question_text", "Where *to*?"),
            field("victor_answer_votes", "5"),
            field("total_votes", "8"),
            field("victor_answer_id", "1"),
            field("victor_answer_text", "Earth"),
        ];
        let result = |fields: &[Value]| {
            drawn(json!({"content": "", "embeds": [{"type": "poll_result", "fields": fields}]}))
        };
        assert_eq!(
            result(&fields),
            ["Poll closed: Where \\*to\\*?\n- Earth (5 of 8)"]
        );
        fields.truncate(3);
        assert_eq!(
            result(&fields),
            ["Poll closed: Where \\*to\\*?\n- no answer won (8 votes)"]
        );
        let blocked = drawn(json!({"content": "", "embeds": [{
            "type": "auto_moderation_message", "description": "buy **latinum**",
            "fields": [field("rule_name", "No commerce"), field("channel_id", "7001"),
                       field("keyword_matched_content", "latinum")]}]}));
        assert_eq!(
            blocked,
            ["> AutoMod stopped this message (No commerce: latinum)\n>\n> buy **latinum**"]
        );
    }

    #[test]
    fn a_bots_card_keeps_its_fields_and_footer() {
        let got = drawn(json!({"content": "", "embeds": [{
            "type": "rich", "title": "Red alert", "url": "javascript:alert(1)",
            "description": "x".repeat(400),
            "fields": [{"name": "Deck", "value": "**7**\nport side"}],
            "footer": {"text": "Ship's computer"}}]}));
        assert!(got[0].starts_with("> **Red alert**\n"), "{got:?}");
        assert!(got[0].contains("> - **Deck** **7**"), "{got:?}");
        assert!(got[0].ends_with("> Ship's computer"), "{got:?}");
    }

    #[test]
    fn a_forward_is_quoted_whole() {
        let got = drawn(json!({"content": "", "message_snapshots": [{"message": {
            "content": "Tea. Earl Grey.\nHot.", "embeds": [], "attachments": []}}]}));
        assert_eq!(got, ["> Forwarded:\n>\n> Tea. Earl Grey.  \n> Hot."]);
    }

    #[test]
    fn a_poll_a_sticker_and_laid_out_text_are_words() {
        let got = drawn(json!({"content": "",
            "sticker_items": [{"id": "1", "name": "Salute", "format_type": 1}],
            "components": [{"type": 17, "components": [{"type": 10, "content": "All hands."}]}],
            "poll": {"question": {"text": "Poker?"},
                "answers": [{"answer_id": 1, "poll_media": {"text": "Yes"}},
                            {"answer_id": 2, "poll_media": {"text": "No"}}],
                "results": {"answer_counts": [{"id": 1, "count": 4}]}}}));
        assert_eq!(
            got,
            [
                "All hands.",
                "Sticker: Salute",
                "Poll: Poker?\n- Yes (4)\n- No"
            ]
        );
    }
}
