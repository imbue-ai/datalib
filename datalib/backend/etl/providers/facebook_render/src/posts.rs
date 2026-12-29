//! The owner's own posts — timeline posts, check-ins, photo posts, life
//! events, and posts left on other people's pages — one chat-style
//! thread per post.

use datalib_etl_chat_common::render::RenderProfile;
use datalib_etl_chat_common::types::{NormalizedChat, NormalizedChatItem};
use datalib_etl_render::blocks::{link, strong, text, Block, Inline};
use datalib_schema::problems::{Problem, Reason};
use serde_json::Value;

use crate::common::{
    attachment_entries, chat_item, data_values, first_line, label_value, media_attachment,
    media_caption, owners_chat, profile, str_field, strip_mentions, truncate, ts_ms,
    unread_attachment_keys, unread_keys, unread_labels,
};
use crate::edits::Version;
use crate::ids;
use crate::owner::Owner;

pub fn posts_profile() -> RenderProfile {
    profile(
        crate::kinds::FACEBOOK_POST,
        crate::kinds::FACEBOOK_POST_MESSAGE,
        ids::KIND_POST,
    )
}

/// A post's body as it is built: what the person wrote, and what this
/// file says around it.
#[derive(Default)]
struct Body(Vec<Block>);

impl Body {
    fn typed(&mut self, text: String) {
        self.0.push(Block::Plain(text));
    }

    fn line(&mut self, text: Vec<Inline>) {
        self.0.push(Block::Para(text));
    }

    fn has_typed(&self, text: &str) -> bool {
        self.0
            .iter()
            .any(|b| matches!(b, Block::Plain(t) if t == text))
    }

    /// What the post opens with, when that is something the person wrote.
    fn opening_words(&self) -> Option<&str> {
        match self.0.first() {
            Some(Block::Plain(text)) => Some(text),
            _ => None,
        }
    }
}

/// A post: its one item, and what its document is called.
pub struct Post {
    pub item: NormalizedChatItem,
    display: String,
}

impl Post {
    pub fn document(&self, row_id: &str, owner: &Owner) -> NormalizedChat {
        let id = ids::post(&owner.source_id, row_id);
        owners_chat(id, self.display.clone(), owner)
    }
}

/// The document of a post the export no longer has, which is called by
/// the words of its last saved version.
pub fn post_not_in_export(last: &Version, owner: &Owner) -> NormalizedChat {
    let display = display_for(None, Some(&last.text), "Edited Facebook post");
    owners_chat(ids::post(&owner.source_id, &last.row_id), display, owner)
}

/// The groups `records` of the membership file name, the longest first, so
/// that a group named inside another's name is not taken for it.
pub fn group_names<'a>(records: impl IntoIterator<Item = &'a Value>) -> Vec<&'a str> {
    let mut names: Vec<&str> = records
        .into_iter()
        .flat_map(|v| data_values(v, "name"))
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .collect();
    names.sort_by_key(|n| std::cmp::Reverse(n.len()));
    names.dedup();
    names
}

/// A group post names its group only in Facebook's sentence about it
/// ("X posted in Ten Forward Regulars."); the group is the joined one
/// that sentence names.
pub fn group_of<'a>(v: &Value, groups: &[&'a str]) -> Option<&'a str> {
    let title = str_field(v, "title")?;
    groups.iter().copied().find(|g| title.contains(g))
}

pub fn in_no_group() -> Problem {
    Problem::explained(
        Reason::NotFound,
        Some("group".to_string()),
        "the post names a group the export's list of groups lacks, so it is in no group here",
    )
}

/// The words of a timeline post an edit is a version of: what the post
/// says, and a life event's description.
pub fn timeline_text(v: &Value) -> String {
    let descriptions = attachment_entries(v)
        .filter_map(|entry| entry.get("life_event"))
        .filter_map(life_event_description);
    data_values(v, "post")
        .filter_map(Value::as_str)
        .chain(descriptions)
        .collect::<Vec<_>>()
        .join("\n")
}

fn life_event_description(event: &Value) -> Option<&str> {
    str_field(event, "description")
}

/// The words of a post on another page an edit is a version of.
pub fn other_page_text(v: &Value) -> &str {
    let said = label_value(v, "Message").and_then(|lv| str_field(lv, "value"));
    said.unwrap_or_default()
}

pub fn timeline_post(row_id: &str, v: &Value, owner: &Owner) -> Post {
    let mut body = Body::default();
    for post in data_values(v, "post").filter_map(Value::as_str) {
        body.typed(strip_mentions(post));
    }
    let mut attachments = Vec::new();
    let mut places: Vec<Place> = Vec::new();
    for entry in attachment_entries(v) {
        if let Some(media) = entry.get("media") {
            if let Some(att) = media_attachment(media) {
                attachments.push(att);
                if let Some(caption) = media_caption(media, None) {
                    if !body.has_typed(&caption) {
                        body.typed(caption);
                    }
                }
            }
        }
        if let Some(place) = entry.get("place") {
            place_line(place, &mut places);
        }
        if let Some(event) = entry.get("life_event") {
            let title = str_field(event, "title").unwrap_or("Life event");
            body.line(vec![strong(title)]);
            if let Some(d) = life_event_description(event) {
                body.typed(strip_mentions(d));
            }
            if let Some(place) = event.get("place") {
                place_line(place, &mut places);
            }
        }
        if let Some(ext) = entry.get("external_context") {
            let name = str_field(ext, "name");
            let url = str_field(ext, "url");
            match (name, url) {
                (Some(n), Some(u)) => body.line(vec![link(u, vec![text(n)])]),
                (None, Some(u)) => body.typed(u.to_string()),
                (Some(n), None) => body.typed(n.to_string()),
                (None, None) => {}
            }
        }
        if let Some(text) = str_field(entry, "text") {
            body.typed(strip_mentions(text));
        }
    }
    for place in places {
        body.line(place.line());
    }
    let tags: Vec<&str> = v
        .get("tags")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|t| str_field(t, "name"))
        .collect();
    if !tags.is_empty() {
        body.line(vec![text(format!("— with {}", tags.join(", ")))]);
    }

    let title = str_field(v, "title").map(str::to_string);
    let date_ms = ts_ms(v, "timestamp");
    let display = display_for(title.as_deref(), body.opening_words(), "Facebook post");
    let item_id = ids::post_text(&owner.source_id, row_id, date_ms);
    let mut item = chat_item(item_id, owner.author(), date_ms, body.0, attachments);
    item.problems = timeline_post_unread(v);
    Post { item, display }
}

/// What render does not read of a timeline post. `update_timestamp` is
/// read and left out: on a real export it is the post's own time on all
/// but one post in sixty-three, so it says nothing about an edit.
fn timeline_post_unread(v: &Value) -> Vec<Problem> {
    let mut out = unread_keys(
        v,
        &["timestamp", "attachments", "data", "title", "tags"],
        "",
    );
    let data = v.get("data").and_then(Value::as_array);
    for (i, d) in data.into_iter().flatten().enumerate() {
        out.extend(unread_keys(
            d,
            &["post", "update_timestamp", "backdated_timestamp"],
            &format!("/data/{i}"),
        ));
    }
    let tags = v.get("tags").and_then(Value::as_array);
    for (i, t) in tags.into_iter().flatten().enumerate() {
        out.extend(unread_keys(t, &["name"], &format!("/tags/{i}")));
    }
    out.extend(unread_attachment_keys(v));
    out
}

/// The labels of a post on someone else's page that render reads, or
/// leaves out on purpose: which app wrote it, the language Facebook
/// guessed, whether to translate it.
const OTHER_PAGE_LABELS: &[&str] = &[
    "Message",
    "Media",
    "Feeling/activity",
    "Last modified",
    "Detected dialect",
    "App used at creation time",
    "Third-party app used at creation time",
    "Translation should be skipped",
    "Location tag",
    "Profile type at creation",
    "Text effects disabled",
    "Number of times you saw the recommendations opt-out prompt",
];

/// A post on someone else's page or profile: the `label_values` shape.
pub fn other_page_post(row_id: &str, v: &Value, owner: &Owner) -> Post {
    let mut body = Body::default();
    let said = other_page_text(v);
    if !said.is_empty() {
        body.typed(strip_mentions(said));
    }
    let mut attachments = Vec::new();
    for media in label_value(v, "Media")
        .and_then(|lv| lv.get("media"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(att) = media_attachment(media) {
            attachments.push(att);
            if let Some(caption) = media_caption(media, None) {
                if !body.has_typed(&caption) {
                    body.typed(caption);
                }
            }
        }
    }
    if let Some(feeling) = label_value(v, "Feeling/activity").and_then(|lv| str_field(lv, "value"))
    {
        body.line(vec![text(format!("— {feeling}"))]);
    }
    let date_ms = ts_ms(v, "timestamp");
    for place in tagged_places(v) {
        body.line(place.line());
    }
    if let Some(edited) = label_value(v, "Last modified")
        .and_then(|lv| lv.get("timestamp_value"))
        .and_then(Value::as_i64)
        .filter(|s| *s > 0 && Some(*s * 1000) != date_ms)
        .and_then(|s| datalib_time::IsoOffsetTimestamp::from_unix_millis(s * 1000))
    {
        let at = Inline::Time(edited.to_rfc9557_secs());
        body.line(vec![Inline::Em(vec![text("Edited "), at])]);
    }
    let display = display_for(None, body.opening_words(), "Facebook post on another page");
    let item_id = ids::post_text(&owner.source_id, row_id, date_ms);
    let mut item = chat_item(item_id, owner.author(), date_ms, body.0, attachments);
    item.problems = unread_keys(v, &["fbid", "label_values", "media", "timestamp"], "");
    item.problems.extend(unread_labels(v, OTHER_PAGE_LABELS));
    Post { item, display }
}

/// The places a post on another page is tagged with: a `Location tag`
/// section with one entry a place, its name and what else is known of it
/// each under a label.
fn tagged_places(v: &Value) -> Vec<Place> {
    let entries = |v: &Value| {
        let dict = v.get("dict").and_then(Value::as_array);
        dict.cloned().unwrap_or_default()
    };
    let sections = v.get("label_values").and_then(Value::as_array);
    let tagged = sections
        .into_iter()
        .flatten()
        .filter(|lv| str_field(lv, "title") == Some("Location tag"));
    tagged
        .flat_map(entries)
        .filter_map(|place| {
            let said = entries(&place);
            let (name, rest): (Vec<&Value>, Vec<&Value>) = said
                .iter()
                .partition(|lv| str_field(lv, "label") == Some("Name"));
            let values = |of: Vec<&Value>| {
                let values = of.into_iter().filter_map(|lv| str_field(lv, "value"));
                values.collect::<Vec<_>>().join(", ")
            };
            let (name, address) = (values(name), values(rest));
            (!name.is_empty()).then_some(Place {
                name,
                url: None,
                address: (!address.is_empty()).then_some(address),
            })
        })
        .collect()
}

/// Where a post says it was.
#[derive(Debug, PartialEq)]
struct Place {
    name: String,
    url: Option<String>,
    address: Option<String>,
}

impl Place {
    /// `📍 Name — address`.
    fn line(&self) -> Vec<Inline> {
        let name = text(&self.name);
        let name = match &self.url {
            Some(url) => link(url, vec![name]),
            None => name,
        };
        let mut line = vec![text("📍 "), name];
        line.extend(self.address.iter().map(|a| text(format!(" — {a}"))));
        line
    }
}

/// Adds `place`, once: a check-in carries the same place twice, with and
/// without its page URL and its address.
fn place_line(place: &Value, places: &mut Vec<Place>) {
    let own = |key| str_field(place, key).map(str::to_string);
    let Some(name) = own("name") else {
        return;
    };
    let (url, address) = (own("url"), own("address"));
    match places.iter_mut().find(|p| p.name == name) {
        Some(p) => {
            p.url = p.url.take().or(url);
            p.address = p.address.take().or(address);
        }
        None => places.push(Place { name, url, address }),
    }
}

/// The post's title is Facebook's own summary ("X added 3 new photos.");
/// the first line of what the person wrote, when the post opens with it,
/// is better.
fn display_for(title: Option<&str>, opening_words: Option<&str>, fallback: &str) -> String {
    let snippet = opening_words.map(first_line).unwrap_or_default();
    if !snippet.is_empty() {
        return truncate(snippet, 80);
    }
    title
        .map(|t| truncate(t, 80))
        .unwrap_or_else(|| fallback.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::owner::picard;
    use datalib_etl_chat_common::types::{AuthorKind, ItemKind};
    use datalib_etl_render::blocks::draw;
    use serde_json::json;

    fn timeline(post: &Value) -> Post {
        timeline_post("r1", post, &picard())
    }

    #[test]
    fn a_check_in_reads_as_text_plus_one_place_line() {
        let place = json!({"name": "Ten Forward", "address": "Deck 10"});
        let mut with_url = place.clone();
        with_url["url"] = json!("https://www.facebook.com/pages/Ten-Forward/1");
        let post = timeline(&json!({
            "timestamp": 12_600_000_000_i64,
            "attachments": [{"data": [{"place": place}]}, {"data": [{"place": with_url}]}],
            "data": [{"post": "Tea, Earl Grey, hot."}, {}],
            "title": "Jean-Luc Picard was at Ten Forward.",
        }));
        assert_eq!(post.item.kind, ItemKind::Text);
        assert_eq!(
            draw(&post.item.text).trim_end(),
            "Tea, Earl Grey, hot.\n\n\
             📍 [Ten Forward](https://www.facebook.com/pages/Ten-Forward/1) — Deck 10"
        );
        assert_eq!(post.display, "Tea, Earl Grey, hot.");
        assert_eq!(post.item.date_ms, Some(12_600_000_000_000));
    }

    /// A post is the owner's, so its author is their chip, by the same
    /// `facebook:name/` handle their Messenger messages carry; a store
    /// with no profile knows its owner only as "Me", which names nobody.
    #[test]
    fn a_post_is_written_by_the_owners_handle() {
        let post = json!({"timestamp": 1, "data": [{"post": "Engage."}]});
        let handle = timeline(&post).item.author_handle;
        assert_eq!(
            handle.as_ref().map(|h| h.as_str()),
            Some("facebook:name/Jean-Luc Picard")
        );
        let nobody = Owner::from_profile("fb", None);
        let item = timeline_post("r1", &post, &nobody).item;
        assert_eq!(item.author_handle, None);
        assert_eq!(item.author_kind, AuthorKind::Account);
    }

    /// What the person wrote and the place's name are text: escaped on
    /// the page, as written in the thread's title, which escapes itself.
    #[test]
    fn a_post_in_markup_renders_escaped() {
        let post = timeline(&json!({
            "timestamp": 1,
            "attachments": [{"data": [{"place": {
                "name": "<script>x</script> & co",
                "url": "https://www.facebook.com/pages/x/1",
            }}]}],
            "data": [{"post": "<script>x</script> & co"}],
        }));
        assert_eq!(
            draw(&post.item.text).trim_end(),
            "&lt;script&gt;x&lt;/script&gt; &amp; co\n\n\
             📍 [&lt;script&gt;x&lt;/script&gt; &amp; co](https://www.facebook.com/pages/x/1)"
        );
        assert_eq!(post.display, "<script>x</script> & co");
    }

    #[test]
    fn photos_make_an_attachment_item_captioned_once() {
        let post = timeline(&json!({
            "timestamp": 1,
            "attachments": [{"data": [
                {"media": {"uri": "your_facebook_activity/posts/media/a/1.jpg", "title": "Album"}},
                {"media": {"uri": "your_facebook_activity/posts/media/a/2.jpg", "title": "Album"}},
            ]}],
            "data": [{}],
            "title": "Jean-Luc Picard added 2 new photos.",
        }));
        let item = &post.item;
        assert_eq!(item.kind, ItemKind::Attachment);
        assert_eq!(item.attachments.len(), 2);
        assert_eq!(
            item.attachments[0].ref_id.as_deref(),
            Some("your_facebook_activity/posts/media/a/1.jpg")
        );
        assert_eq!(item.attachments[0].mime_type.as_deref(), Some("image/jpeg"));
        // Two photos titled "Album" contribute one caption, not two.
        assert_eq!(draw(&item.text).trim_end(), "Album");
        assert_eq!(post.display, "Album");
    }

    #[test]
    fn a_life_event_keeps_its_title_and_place_and_tags() {
        let post = timeline(&json!({
            "timestamp": 1,
            "attachments": [{"data": [{"life_event": {
                "title": "Took command",
                "description": "A new ship. @[1:2048:Data]",
                "place": {"name": "Farpoint Station"},
            }}]}],
            "tags": [{"name": "Data"}],
            "data": [{"backdated_timestamp": 5}, {}],
            "title": "Jean-Luc Picard added a life event: Took command",
        }));
        assert_eq!(
            draw(&post.item.text).trim_end(),
            "**Took command**\n\nA new ship. Data\n\n📍 Farpoint Station\n\n— with Data"
        );
        // A body that opens with the event heading is not a snippet; the
        // title names the thread.
        assert_eq!(
            post.display,
            "Jean-Luc Picard added a life event: Took command"
        );
    }

    #[test]
    fn a_post_on_another_page_reads_the_label_values() {
        let post = json!({
            "timestamp": 7,
            "label_values": [
                {"label": "Message", "value": "Happy birthday, Number One."},
                {"label": "Media", "media": [{"uri": "your_facebook_activity/posts/media/p/1.jpg"}]},
                {"label": "Feeling/activity", "value": "feeling grateful"},
            ],
            "fbid": "400000000000001",
        });
        let post = other_page_post("400000000000001", &post, &picard());
        assert_eq!(post.item.kind, ItemKind::Attachment);
        assert_eq!(
            draw(&post.item.text).trim_end(),
            "Happy birthday, Number One.\n\n— feeling grateful"
        );
        let document = post.document("400000000000001", &picard());
        assert_eq!(document.external_id.as_deref(), Some("400000000000001"));
    }
}
