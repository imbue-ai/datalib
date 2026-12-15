//! What a Slack message shows besides its `text` and `files`: its layout
//! `blocks` (a bot's sections, headers and context lines) and its
//! `attachments` (a forwarded message, a link preview, an integration's
//! card). TRANSLATE.md §"Blocks and attachments" has the rules.

use datalib_etl_render::blocks::{self, joined, labelled, strong, text, Block, Inline};
use datalib_etl_render::html::safe_url;
use datalib_handle::Handle;
use datalib_html_entities::decode;
use serde_json::Value;

use super::emoji::{self, emojize, CustomEmoji};
use super::mrkdwn::{read, Labels};

/// A link preview's description longer than this is left out: Slack cuts
/// it short too, and the page it describes is a click away.
const PREVIEW_TEXT_MAX: usize = 300;

/// What a message says: its text, unless its blocks replace it, then the
/// blocks, then the attachments. With it, a line for each part nothing
/// draws, such as `call block`.
pub fn says(raw: &Value, message: &str, labels: Labels<'_>) -> (Vec<Block>, Vec<String>) {
    let mut not_shown = Vec::new();
    let layout = list(raw, "blocks");
    // Rich text is left out: it repeats `text`.
    let drawn = draw_blocks(layout, labels, &mut not_shown);
    let has_rich_text = layout.iter().any(|b| block_type(b) == Some("rich_text"));
    // Slack shows the blocks and keeps `text` for the notification. Where
    // a block cannot be drawn, `text` is the only account of it left.
    let replaces_text = !drawn.is_empty() && !has_rich_text && not_shown.is_empty();
    let mut out = match replaces_text {
        true => Vec::new(),
        false => read(message, labels),
    };
    out.extend(drawn);
    for a in list(raw, "attachments") {
        out.extend(draw_attachment(a, labels, &mut not_shown));
    }
    (out, not_shown)
}

fn list<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn block_type(b: &Value) -> Option<&str> {
    b.get("type").and_then(Value::as_str)
}

fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn draw_blocks(layout: &[Value], labels: Labels<'_>, not_shown: &mut Vec<String>) -> Vec<Block> {
    let mut out = Vec::new();
    for b in layout {
        match draw_block(b, labels) {
            Ok(drawn) => out.extend(drawn),
            Err(kind) => not_shown.push(format!("{kind} block")),
        }
    }
    out
}

/// Nothing for a block that says nothing to draw; `Err` with its type
/// for one that says something this cannot draw.
fn draw_block(b: &Value, labels: Labels<'_>) -> Result<Vec<Block>, String> {
    let Some(kind) = block_type(b) else {
        return Err("untyped".to_string());
    };
    let texts = |key| list(b, key).iter().map(|t| text_object(t, labels));
    let own_text = || b.get("text").map(|t| text_object(t, labels));
    Ok(match kind {
        "rich_text" | "divider" | "actions" => Vec::new(),
        "header" => para(Inline::Strong(one_line(own_text().unwrap_or_default()))),
        "section" => {
            let mut out = own_text().unwrap_or_default();
            let items: Vec<Vec<Block>> = texts("fields").filter(|f| !f.is_empty()).collect();
            out.extend(bulleted(items));
            out
        }
        "context" => {
            let texts = texts("elements").filter(|t| !t.is_empty()).map(one_line);
            match joined(texts, text(" · ")) {
                line if line.is_empty() => Vec::new(),
                line => vec![Block::Para(line)],
            }
        }
        "image" => {
            let label = str_of(b, "title")
                .or_else(|| b.get("title").and_then(|t| str_of(t, "text")))
                .or_else(|| str_of(b, "alt_text"))
                .unwrap_or("image");
            let url = str_of(b, "image_url");
            vec![Block::Para(vec![text("Image: "), linked(label, url)])]
        }
        "video" => {
            let title = b.get("title").and_then(|t| str_of(t, "text"));
            let url = str_of(b, "title_url").or_else(|| str_of(b, "video_url"));
            let by = str_of(b, "provider_name").map(|p| text(format!(" ({})", decode(p))));
            let mut line = vec![text("Video: "), linked(title.unwrap_or("video"), url)];
            line.extend(by);
            vec![Block::Para(line)]
        }
        other => return Err(other.to_string()),
    })
}

fn para(run: Inline) -> Vec<Block> {
    match &run {
        Inline::Strong(inside) if inside.is_empty() => Vec::new(),
        _ => vec![Block::Para(vec![run])],
    }
}

fn bulleted(items: Vec<Vec<Block>>) -> Option<Block> {
    (!items.is_empty()).then_some(Block::List { start: None, items })
}

/// A block's text object: `mrkdwn` read as a message's text is,
/// `plain_text` as typed.
fn text_object(t: &Value, labels: Labels<'_>) -> Vec<Block> {
    match str_of(t, "text") {
        None => Vec::new(),
        Some(text) if t.get("type").and_then(Value::as_str) == Some("plain_text") => {
            vec![Block::Para(plain(text, labels.emoji))]
        }
        Some(text) => read(text, labels),
    }
}

/// Plain text Slack wrote, entities and all.
fn plain(text: &str, custom: Option<CustomEmoji<'_>>) -> Vec<Inline> {
    let lines = decode(text);
    joined(
        lines.lines().map(|line| emoji::shown(line, custom)),
        Inline::Break,
    )
}

/// What `blocks` say where only one line fits.
fn one_line(blocks: Vec<Block>) -> Vec<Inline> {
    let lines = blocks.into_iter().map(|b| match b {
        Block::Para(line) => line,
        other => vec![text(blocks::words(&[other]).text)],
    });
    joined(lines, Inline::Break)
}

/// `label`, linked to `url` where that is an address a link may carry.
fn linked(label: &str, url: Option<&str>) -> Inline {
    let label = text(emojize(&decode(label)));
    match url.and_then(safe_url) {
        Some(url) => blocks::link(url, vec![label]),
        None => label,
    }
}

/// One attachment: its pretext, then the rest quoted, as Slack sets an
/// attachment off with a bar. Nothing once it is noted in `not_shown`.
fn draw_attachment(a: &Value, labels: Labels<'_>, not_shown: &mut Vec<String>) -> Vec<Block> {
    let flag = |key| a.get(key).and_then(Value::as_bool).unwrap_or(false);
    let forwarded = flag("is_share") || flag("is_msg_unfurl");
    let has = |key| a.get(key).is_some_and(|v| !v.is_null());
    let preview = !forwarded
        && !flag("is_app_unfurl")
        && str_of(a, "from_url").is_some()
        && !has("fields")
        && !has("blocks");
    let original = str_of(a, "from_url")
        .or_else(|| str_of(a, "original_url"))
        .and_then(safe_url);

    let mut head: Vec<Vec<Inline>> = Vec::new();
    head.extend(str_of(a, "service_name").map(|s| plain(s, None)));
    head.extend(author(a, labels));
    let title = str_of(a, "title").map(|t| one_line(read(t, labels)));
    let title_url = str_of(a, "title_link").and_then(safe_url);
    head.extend(
        match (title, title_url, original) {
            (Some(t), Some(url), _) => Some(Inline::Strong(vec![blocks::link(url, t)])),
            (Some(t), None, _) => Some(Inline::Strong(t)),
            (None, _, Some(url)) if forwarded => {
                Some(blocks::link(url, vec![text("original message")]))
            }
            (None, _, url) => url.map(blocks::url),
        }
        .map(|run| vec![run]),
    );

    let mut parts: Vec<Block> = Vec::new();
    if !head.is_empty() {
        parts.push(Block::Para(joined(head, text(" · "))));
    }
    let said = str_of(a, "text").filter(|t| !preview || t.chars().count() <= PREVIEW_TEXT_MAX);
    parts.extend(said.map(|t| read(t, labels)).unwrap_or_default());
    let fields = list(a, "fields").iter().map(|f| field(f, labels));
    parts.extend(bulleted(fields.filter(|f| !f.is_empty()).collect()));
    parts.extend(draw_blocks(list(a, "blocks"), labels, not_shown));
    let files = list(a, "files")
        .iter()
        .filter_map(|f| str_of(f, "title").or_else(|| str_of(f, "name")))
        .map(|name| vec![text("File: "), blocks::name(name)]);
    let files = joined(files, Inline::Break);
    if !files.is_empty() {
        parts.push(Block::Para(files));
    }

    if parts.is_empty() {
        parts.extend(
            str_of(a, "fallback")
                .map(|f| read(f, labels))
                .unwrap_or_default(),
        );
    }
    if parts.is_empty() {
        not_shown.push("attachment with nothing to show".to_string());
        return Vec::new();
    }
    let pretext = str_of(a, "pretext").map(|p| read(p, labels));
    let mut out = pretext.unwrap_or_default();
    out.push(Block::Quote(parts));
    out
}

/// Who wrote what an attachment carries: a person the viewer can resolve
/// when Slack names their user id, else the name Slack showed.
fn author(a: &Value, labels: Labels<'_>) -> Option<Vec<Inline>> {
    let name = str_of(a, "author_name").or_else(|| str_of(a, "author_subname"));
    let user = str_of(a, "author_id").filter(|id| id.starts_with(['U', 'W']));
    // A message forwarded from another workspace names its author there.
    let team = str_of(a, "channel_team").unwrap_or(labels.team_id);
    match user.and_then(|u| Handle::slack(team, u).map(|h| (u, h))) {
        Some((user, handle)) => {
            let shown = name
                .map(|n| decode(n).into_owned())
                .or_else(|| labels.users.get(user).cloned())
                .unwrap_or_else(|| user.to_string());
            Some(vec![blocks::chip(&emojize(&shown), &handle)])
        }
        None => name.map(|n| plain(n, None)),
    }
}

/// A card's field, `title: value`.
fn field(f: &Value, labels: Labels<'_>) -> Vec<Block> {
    let value = str_of(f, "value")
        .map(|v| read(v, labels))
        .unwrap_or_default();
    match str_of(f, "title").map(decode) {
        Some(title) if value.is_empty() => vec![Block::Para(vec![strong(title)])],
        Some(title) => labelled(&format!("{title}:"), value),
        None => value,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::LazyLock;

    use datalib_etl_render::inputs::Inputs;
    use serde_json::json;

    use super::*;

    static USERS: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
        BTreeMap::from([
            ("U_DATA".to_string(), "Lt. Cmdr. Data".to_string()),
            ("U_WORF".to_string(), "Worf".to_string()),
        ])
    });
    static NONE: LazyLock<BTreeMap<String, String>> = LazyLock::new(BTreeMap::new);
    static INPUTS: LazyLock<Inputs> = LazyLock::new(Inputs::default);

    fn labels() -> Labels<'static> {
        Labels {
            users: INPUTS.lookup("users", &USERS),
            channels: INPUTS.lookup("channels", &NONE),
            team_id: "T01",
            emoji: None,
        }
    }

    fn data_chip() -> &'static str {
        "[@Lt. Cmdr. Data](slack://user?team=T01&id=U_DATA \"@Lt. Cmdr. Data (slack:T01/U_DATA)\")"
    }

    /// A forward once left its message blank: the quote names who wrote
    /// it, as a person, says what they wrote and links the original.
    #[test]
    fn a_forward_quotes_its_author_text_and_original() {
        let drawn = draw(
            &json!({"attachments": [{
                "is_share": true,
                "author_id": "U_WORF",
                "author_name": "Worf",
                "author_subname": "worf",
                "channel_team": "T01",
                "text": "I recommend *raising shields*, <@U_DATA>.\n\nNow.",
                "from_url": "https://enterprise-d.slack.example/archives/C_BRIDGE/p1",
                "files": [{"name": "shields.png", "title": "Shield grid"}],
            }]}),
            labels(),
        );
        assert_eq!(
            drawn.attachments,
            format!(
                "> [Worf](slack://user?team=T01&id=U_WORF \"Worf (slack:T01/U_WORF)\") · \
                 [original message](https://enterprise-d.slack.example/archives/C_BRIDGE/p1)\n\
                 >\n\
                 > I recommend **raising shields**, {}.\n\
                 >\n\
                 > Now.\n\
                 >\n\
                 > File: Shield grid",
                data_chip()
            )
        );
        assert!(drawn.not_shown.is_empty());
        assert!(!drawn.replaces_text);
    }

    /// A link preview is the service and its linked title, and its
    /// description only while it is short; its image is not fetched.
    #[test]
    fn a_link_preview_is_its_service_and_linked_title() {
        let preview = |text: &str| {
            draw(
                &json!({"attachments": [{
                    "from_url": "https://memory-alpha.example/wiki/Romulan",
                    "service_name": "Memory Alpha",
                    "title": "Romulan Star Empire",
                    "title_link": "https://memory-alpha.example/wiki/Romulan",
                    "image_url": "https://memory-alpha.example/romulan.png",
                    "text": text,
                }]}),
                labels(),
            )
            .attachments
        };
        assert_eq!(
            preview("An interstellar state."),
            "> Memory Alpha · **[Romulan Star Empire](https://memory-alpha.example/wiki/Romulan)**\n\
             >\n\
             > An interstellar state."
        );
        assert_eq!(
            preview(&"Long. ".repeat(60)),
            "> Memory Alpha · **[Romulan Star Empire](https://memory-alpha.example/wiki/Romulan)**"
        );
        assert_eq!(
            draw(
                &json!({"attachments": [{"from_url": "https://memory-alpha.example/a"}]}),
                labels()
            )
            .attachments,
            "> <https://memory-alpha.example/a>",
            "a preview with no title is its address"
        );
    }

    /// An integration's card: pretext above the quote, the linked title,
    /// the text and each field as `title: value`.
    #[test]
    fn a_card_draws_pretext_title_text_and_fields() {
        let drawn = draw(
            &json!({"attachments": [{
                "pretext": "Sensor sweep complete",
                "title": "Romulan signature",
                "title_link": "https://sensors.enterprise.example/sweeps/4",
                "text": "Bearing confirmed by <@U_DATA>.",
                "fields": [
                    {"title": "Bearing", "value": "271 mark 4", "short": true},
                    {"title": "Confidence", "value": "*87%*\nrising", "short": true},
                ],
                "fallback": "Sensor sweep: Romulan signature",
                "actions": [{"type": "button", "text": "Hail"}],
            }]}),
            labels(),
        );
        assert_eq!(
            drawn.attachments,
            format!(
                "Sensor sweep complete\n\
                 \n\
                 > **[Romulan signature](https://sensors.enterprise.example/sweeps/4)**\n\
                 >\n\
                 > Bearing confirmed by {}.\n\
                 >\n\
                 > - **Bearing:** 271 mark 4\n\
                 > - **Confidence:** **87%**\n\
                 >   rising",
                data_chip()
            )
        );
        assert!(drawn.not_shown.is_empty());
    }

    /// Only an attachment that draws nothing falls back to its
    /// `fallback`, and one without that is still flagged.
    #[test]
    fn a_fallback_stands_in_only_for_an_empty_attachment() {
        let drawn = draw(
            &json!({"attachments": [
                {"fallback": "Red alert", "actions": [{"type": "button"}]},
                {"actions": [{"type": "button"}]},
            ]}),
            labels(),
        );
        assert_eq!(drawn.attachments, "> Red alert");
        assert_eq!(drawn.not_shown, ["attachment with nothing to show"]);
    }

    /// A bot's blocks are what Slack shows; its `text` is only the
    /// notification's summary, so the blocks take its place. Mentions in
    /// them become people, and plain text stays as typed.
    #[test]
    fn a_bots_blocks_replace_its_text() {
        let drawn = draw(
            &json!({"blocks": [
                {"type": "header", "text": {"type": "plain_text", "text": "Warp core *report* :rocket:"}},
                {"type": "section", "text": {"type": "mrkdwn", "text": "Checked by <@U_DATA>"},
                 "accessory": {"type": "button"},
                 "fields": [
                    {"type": "mrkdwn", "text": "*Efficiency*\n99.7%"},
                    {"type": "plain_text", "text": "Dilithium: aligned"},
                 ]},
                {"type": "divider"},
                {"type": "context", "elements": [
                    {"type": "image", "image_url": "https://x.example/i.png", "alt_text": "badge"},
                    {"type": "mrkdwn", "text": "Main Engineering"},
                    {"type": "plain_text", "text": "Stardate 47988"},
                ]},
                {"type": "actions", "elements": []},
            ]}),
            labels(),
        );
        assert_eq!(
            drawn.blocks,
            format!(
                "**Warp core \\*report\\* 🚀**\n\
                 \n\
                 Checked by {}\n\
                 \n\
                 - **Efficiency**\n  99.7%\n\
                 - Dilithium: aligned\n\
                 \n\
                 Main Engineering · Stardate 47988",
                data_chip()
            )
        );
        assert!(drawn.replaces_text);
        assert_eq!(drawn.body("Warp core report".into()), drawn.blocks);
        assert_eq!(
            drawn.headline.as_deref(),
            Some("Warp core *report* :rocket:"),
            "a thread's title reads what the blocks show, not the summary"
        );
    }

    /// Rich text is the message's `text` again, so where a message has it
    /// the text stays and the other blocks follow. A block nothing draws
    /// keeps the text too, as the one account of it, and is flagged by
    /// its kind.
    #[test]
    fn text_stays_beside_rich_text_or_a_block_not_drawn() {
        let with_rich_text = draw(
            &json!({"blocks": [
                {"type": "rich_text", "elements": []},
                {"type": "context", "elements": [{"type": "mrkdwn", "text": "edited"}]},
            ]}),
            labels(),
        );
        assert!(!with_rich_text.replaces_text);
        assert_eq!(with_rich_text.body("Engage.".into()), "Engage.\n\nedited");

        let with_call = draw(
            &json!({"blocks": [
                {"type": "call", "call_id": "R1"},
                {"type": "section", "text": {"type": "mrkdwn", "text": "Passcode: 1701"}},
                {"type": "table", "rows": []},
            ]}),
            labels(),
        );
        assert!(!with_call.replaces_text);
        assert_eq!(with_call.not_shown, ["call block", "table block"]);
        assert_eq!(
            with_call.body("Picard started a call".into()),
            "Picard started a call\n\nPasscode: 1701"
        );
    }

    /// An image or a video block is a link to it, never an image the
    /// page loads; a link that is not a web address stays text.
    #[test]
    fn an_image_or_video_block_is_a_link() {
        let drawn = draw(
            &json!({"blocks": [
                {"type": "image", "image_url": "https://x.example/warp.png", "alt_text": "Warp [core]"},
                {"type": "video", "title": {"type": "plain_text", "text": "Holodeck"},
                 "title_url": "https://video.example/1", "provider_name": "Holonet"},
                {"type": "video", "title": {"type": "plain_text", "text": "Q"},
                 "title_url": "javascript:alert(1)"},
                {"type": "image", "image_url": "javascript:alert(1)", "alt_text": "Q again"},
            ]}),
            labels(),
        );
        assert_eq!(
            drawn.blocks,
            "Image: [Warp \\[core\\]](https://x.example/warp.png)\n\
             \n\
             Video: [Holodeck](https://video.example/1) (Holonet)\n\
             \n\
             Video: Q\n\
             \n\
             Image: Q again"
        );
        assert!(drawn.not_shown.is_empty());
    }

    /// An app's unfurl carries blocks of its own, drawn as a message's
    /// would be, inside the quote.
    #[test]
    fn an_attachments_blocks_are_drawn_in_its_quote() {
        let drawn = draw(
            &json!({"attachments": [{
                "is_app_unfurl": true,
                "blocks": [
                    {"type": "section", "text": {"type": "mrkdwn", "text": "*Ticket 1701*\nShield grid"}},
                    {"type": "input", "label": {"type": "plain_text", "text": "Reply"}},
                ],
            }]}),
            labels(),
        );
        assert_eq!(drawn.attachments, "> **Ticket 1701**\n> Shield grid");
        assert_eq!(drawn.not_shown, ["input block"]);
    }

    #[test]
    fn a_message_with_neither_draws_nothing() {
        let drawn = draw(&json!({"text": "Engage."}), labels());
        assert_eq!(drawn, Drawn::default());
        assert_eq!(drawn.body("Engage.".into()), "Engage.");
    }
}
