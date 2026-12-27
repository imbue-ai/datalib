//! The owner's comments and reactions. Neither names the post it was
//! left on in any way the export lets us resolve, so each feed is one
//! document rather than a thread per post.

use datalib_etl_chat_common::render::RenderProfile;
use datalib_etl_chat_common::types::{AuthorKind, NormalizedChat, NormalizedChatItem};
use datalib_etl_render::blocks::{self, typed, Block};
use datalib_handle::Handle;
use datalib_schema::problems::Problem;
use serde_json::Value;

use crate::common::{
    attachment_entries, chat_item, data_values, label_value, media_attachment, owners_chat,
    profile, str_field, strip_mentions, ts_ms, unread_attachment_keys, unread_keys, unread_labels,
};
use crate::ids;
use crate::owner::Owner;

pub fn comments_profile() -> RenderProfile {
    profile(
        crate::kinds::FACEBOOK_COMMENTS,
        crate::kinds::FACEBOOK_COMMENT,
        ids::KIND_FEED,
    )
}

pub fn reactions_profile() -> RenderProfile {
    profile(
        crate::kinds::FACEBOOK_REACTIONS,
        crate::kinds::FACEBOOK_REACTION,
        ids::KIND_FEED,
    )
}

/// The document one of the two feeds is.
pub fn feed(name: &str, display: &str, owner: &Owner) -> NormalizedChat {
    let id = ids::feed(&owner.source_id, name);
    owners_chat(id, display.to_string(), owner)
}

/// The words of a comment, as an edit is a version of them.
pub fn comment_text(v: &Value) -> &str {
    let comment = data_values(v, "comment").next();
    let said = comment.and_then(|c| str_field(c, "comment"));
    said.unwrap_or_default()
}

pub fn comment(row_id: &str, v: &Value, owner: &Owner) -> NormalizedChatItem {
    let by = data_values(v, "comment").next();
    let author = match by.and_then(|c| str_field(c, "author")) {
        Some(name) => (
            name.to_string(),
            Handle::facebook_name(name),
            AuthorKind::Named,
        ),
        None => owner.author(),
    };
    let mut text = match comment_text(v) {
        "" => Vec::new(),
        said => typed(&strip_mentions(said)),
    };
    if let Some(title) = str_field(v, "title") {
        text.push(Block::Para(vec![blocks::em(title)]));
    }
    let attachments = attachment_entries(v)
        .filter_map(|e| e.get("media"))
        .filter_map(media_attachment)
        .collect();
    for url in attachment_entries(v)
        .filter_map(|e| e.get("external_context"))
        .filter_map(|c| str_field(c, "url"))
    {
        let link = vec![blocks::text("🔗 "), blocks::url(url)];
        text.push(Block::Para(link));
    }
    let date_ms = ts_ms(v, "timestamp");
    let id = ids::comment(&owner.source_id, row_id, date_ms);
    NormalizedChatItem {
        problems: comment_unread(v),
        ..chat_item(id, author, date_ms, text, attachments)
    }
}

/// What render does not read of a comment record.
fn comment_unread(v: &Value) -> Vec<Problem> {
    let mut out = unread_keys(v, &["timestamp", "data", "title", "attachments"], "");
    let data = v.get("data").and_then(Value::as_array);
    for (i, d) in data.into_iter().flatten().enumerate() {
        let path = format!("/data/{i}");
        out.extend(unread_keys(d, &["comment"], &path));
        if let Some(c) = d.get("comment") {
            out.extend(unread_keys(
                c,
                &["author", "comment", "timestamp", "group"],
                &format!("{path}/comment"),
            ));
        }
    }
    out.extend(unread_attachment_keys(v));
    out
}

/// Which reaction, in lower case: the export's two shapes of one event
/// spell it apart.
fn reaction_kind(v: &Value) -> String {
    let from_labels = label_value(v, "Reaction").and_then(|lv| str_field(lv, "value"));
    let from_data = || str_field(data_values(v, "reaction").next()?, "reaction");
    let said = from_labels.or_else(from_data);
    said.unwrap_or("reaction").to_lowercase()
}

/// What the export's records of one reaction share: when, and which.
pub fn event(v: &Value) -> String {
    let at = ts_ms(v, "timestamp").map(|ms| ms.to_string());
    format!("{} {}", at.unwrap_or_default(), reaction_kind(v))
}

/// The reaction `records` are of. The export ships them in two shapes,
/// sometimes both for one event: `label_values` rows (with the reaction,
/// the URL and the target's name) and `data[].reaction` rows (with a
/// sentence of a title). It takes what each has to offer.
pub fn reaction(records: &[Value], owner: &Owner) -> Option<NormalizedChatItem> {
    let first = records.first()?;
    let (kind, ms) = (reaction_kind(first), ts_ms(first, "timestamp"));
    let title = records.iter().find_map(|v| str_field(v, "title"));
    let what = match (title, records.iter().find_map(target_name)) {
        (Some(title), _) => title.to_string(),
        (None, Some(target)) => format!("{}: {target}", capitalize(&kind)),
        (None, None) => capitalize(&kind),
    };
    let url = |v| label_value(v, "URL").and_then(|lv| str_field(lv, "value"));
    // The URL rides on `source_url` alone: the message header draws it as
    // the `↗` link, so the body need not repeat it.
    let text = typed(&format!("{} {what}", emoji_for(&kind)));
    let id = ids::reaction(&owner.source_id, &kind, ms);
    Some(NormalizedChatItem {
        source_url: records.iter().find_map(url).map(str::to_string),
        problems: records.iter().flat_map(reaction_unread).collect(),
        ..chat_item(id, owner.author(), ms, text, Vec::new())
    })
}

/// What render does not read of a reaction record, in either shape.
fn reaction_unread(v: &Value) -> Vec<Problem> {
    let read = &["timestamp", "fbid", "label_values", "data", "title"];
    let mut out = unread_keys(v, read, "");
    out.extend(unread_labels(v, &["Reaction", "URL", "Name", "Owner"]));
    let data = v.get("data").and_then(Value::as_array);
    for (i, d) in data.into_iter().flatten().enumerate() {
        let path = format!("/data/{i}");
        out.extend(unread_keys(d, &["reaction"], &path));
        if let Some(r) = d.get("reaction") {
            let path = format!("{path}/reaction");
            out.extend(unread_keys(r, &["reaction", "actor"], &path));
        }
    }
    out
}

/// The target's name: a bare `Name` label, or one nested under an
/// `Owner` dict, whichever the row carries.
fn target_name(v: &Value) -> Option<String> {
    if let Some(name) = label_value(v, "Name").and_then(|lv| str_field(lv, "value")) {
        return Some(name.to_string());
    }
    let owner = v
        .get("label_values")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|lv| lv.get("title").and_then(Value::as_str) == Some("Owner"))?;
    fn find_name(v: &Value) -> Option<String> {
        match v {
            Value::Array(items) => items.iter().find_map(find_name),
            Value::Object(map) => {
                if map.get("label").and_then(Value::as_str) == Some("Name") {
                    return str_field(v, "value").map(str::to_string);
                }
                map.get("dict").and_then(find_name)
            }
            _ => None,
        }
    }
    find_name(owner)
}

fn emoji_for(kind: &str) -> &'static str {
    match kind {
        "like" => "👍",
        "love" => "❤️",
        "care" => "🤗",
        "haha" => "😆",
        "wow" => "😮",
        "sad" => "😢",
        "angry" | "anger" => "😡",
        _ => "👍",
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::owner::picard;
    use datalib_etl_chat_common::types::ItemKind;
    use datalib_etl_render::blocks::draw;
    use serde_json::json;

    // 2369-03, in seconds.
    const MARCH: i64 = 12_598_000_000;

    #[test]
    fn a_comment_keeps_the_title() {
        let first = json!({
            "timestamp": MARCH,
            "data": [{"comment": {"timestamp": MARCH, "comment": "Enjoy the chair, @[1:2048:Will].", "author": "Jean-Luc Picard"}}],
            "title": "Jean-Luc Picard commented on William Riker's post.",
        });
        let first = comment("c1", &first, &picard());
        assert_eq!(
            draw(&first.text).trim_end(),
            "Enjoy the chair, Will.\n\n*Jean-Luc Picard commented on William Riker's post.*"
        );
        assert_eq!(first.author_display, picard().name);
        let second = json!({
            "timestamp": MARCH,
            "attachments": [{"data": [{"media": {"uri": "m/4.png"}}]}],
            "data": [{"comment": {"timestamp": MARCH, "comment": "Same view.", "author": "Jean-Luc Picard"}}],
        });
        let second = comment("c2", &second, &picard());
        assert_eq!(second.kind, ItemKind::Attachment);
        assert_eq!(second.attachments[0].ref_id.as_deref(), Some("m/4.png"));
    }

    /// A reaction whose time moved to a key render does not read was left
    /// out of the feed, and nothing said so.
    #[test]
    fn a_reaction_in_a_shape_render_does_not_read_is_shown_with_a_problem() {
        let record = json!({"reacted_at": MARCH, "label_values": [
            {"label": "Reaction", "value": "Love"},
            {"label": "Mood", "value": "Content"},
        ]});
        let item = reaction(&[record], &picard()).expect("shown");
        let problems = format!("{:?}", item.problems);
        assert_eq!(item.problems.len(), 2, "{problems}");
        assert!(problems.contains("reacted_at"), "{problems}");
        assert!(problems.contains("label_values:Mood"), "{problems}");
    }

    #[test]
    fn the_two_reaction_shapes_merge_into_one_item() {
        let labels = json!({"timestamp": MARCH, "media": [], "label_values": [
            {"label": "Reaction", "value": "Like"},
            {"label": "URL", "value": "https://www.facebook.com/will.riker/posts/1"},
            {"label": "Name", "value": "William Riker"},
        ], "fbid": "500"});
        let data = json!({
            "timestamp": MARCH,
            "data": [{"reaction": {"reaction": "LIKE", "actor": "Jean-Luc Picard"}}],
            "title": "Jean-Luc Picard liked William Riker's post.",
        });
        assert_eq!(event(&labels), event(&data));
        let item = reaction(&[labels, data], &picard()).expect("shown");
        assert_eq!(
            draw(&item.text).trim_end(),
            "👍 Jean-Luc Picard liked William Riker's post."
        );
        assert_eq!(
            item.source_url.as_deref(),
            Some("https://www.facebook.com/will.riker/posts/1")
        );
    }

    /// No title in either shape: the reaction and the owner's name.
    #[test]
    fn a_reaction_with_no_sentence_names_whose_it_was_on() {
        let record = json!({"timestamp": MARCH, "label_values": [
            {"label": "Reaction", "value": "Love"},
            {"dict": [{"dict": [{"label": "Name", "value": "Guinan"}], "title": ""}], "title": "Owner"},
        ]});
        let item = reaction(&[record], &picard()).expect("shown");
        assert_eq!(draw(&item.text).trim_end(), "❤️ Love: Guinan");
    }
}
