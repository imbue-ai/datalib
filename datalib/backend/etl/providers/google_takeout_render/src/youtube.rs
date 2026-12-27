//! YouTube: the videos the account watched, and the channels it subscribes
//! to, which carry no date.

use datalib_etl_chat_common::types::NormalizedChatItem;
use datalib_etl_render::blocks::{self, text, Block, Inline};
use datalib_etl_render::order_key::OrderKey;
use serde_json::Value;

use crate::exports::first_link;
use crate::raw::Record;
use crate::render::{list, own_item, stamp_ms, str_at};
use crate::{ids, kinds};

pub fn watch(source_id: &str, record: &Record) -> NormalizedChatItem {
    let watched = &record.payload;
    let mut problems = Vec::new();
    let date_ms = stamp_ms(record.when(), &mut problems);
    let id = ids::feed_item(source_id, ids::KIND_YOUTUBE_WATCH, record.id(), date_ms);
    let video = link(watched, "/videoTitle", "/videoUrl");
    let channel = link(watched, "/channelTitle", "/channelUrl");
    let url = str_at(watched, "/videoUrl").or_else(|| first_link(watched));
    NormalizedChatItem {
        text: match (video, channel) {
            (Some(v), Some(c)) => vec![Block::Para(vec![text("Watched "), v, text(" · "), c])],
            (Some(v), None) => vec![Block::Para(vec![text("Watched "), v])],
            (None, _) => lines(watched),
        },
        source_url: url.map(str::to_string),
        problems,
        ..own_item(id, date_ms, kinds::YOUTUBE_WATCH)
    }
}

/// A channel, and where it comes among the others: by its name.
pub fn subscription(source_id: &str, record: &Record) -> (OrderKey, NormalizedChatItem) {
    let id = ids::feed_item(source_id, ids::KIND_YOUTUBE_SUBSCRIPTION, record.id(), None);
    let channel = link(&record.payload, "/channelTitle", "/channelUrl");
    let item = NormalizedChatItem {
        text: channel.map(|c| Block::Para(vec![c])).into_iter().collect(),
        source_url: str_at(&record.payload, "/channelUrl").map(str::to_string),
        ..own_item(id, None, kinds::YOUTUBE_SUBSCRIPTION)
    };
    let name = blocks::words(&item.text).text;
    (OrderKey::default().text(&name).text(record.id()), item)
}

/// What an entry that names no video says, a paragraph a line.
fn lines(payload: &Value) -> Vec<Block> {
    // Whole, spaces and all: a link follows the space before it.
    let run = |run: &Value| {
        let said = text(run["text"].as_str()?);
        Some(match str_at(run, "/href") {
            Some(url) => blocks::link(url, vec![said]),
            None => said,
        })
    };
    list(payload, "lines")
        .map(|line| {
            let runs = line.as_array().into_iter().flatten();
            Block::Para(runs.filter_map(run).collect())
        })
        .collect()
}

/// The title, linked where there is a URL.
fn link(payload: &Value, title: &str, url: &str) -> Option<Inline> {
    let title = text(str_at(payload, title)?);
    Some(match str_at(payload, url) {
        Some(url) => blocks::link(url, vec![title]),
        None => title,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raw::{SUBSCRIPTIONS, WATCHES};
    use serde_json::json;

    fn watched(payload: Value) -> NormalizedChatItem {
        watch("gt", &Record::holding(WATCHES.row("w1"), payload))
    }

    /// An entry that names no video had no row, and one with a row and no
    /// text would draw as nothing.
    #[test]
    fn an_entry_that_names_no_video_says_its_lines() {
        let item = watched(json!({"lines": [
            [{"text": "Viewed "}, {"text": "A post", "href": "https://www.youtube.com/post/x"}],
            [{"text": "Guinan"}]
        ]}));
        assert_eq!(blocks::words(&item.text).text, "Viewed A post\n\nGuinan");
        let url = item.source_url.as_deref();
        assert_eq!(url, Some("https://www.youtube.com/post/x"));
    }

    #[test]
    fn a_watch_links_the_video_and_its_channel() {
        let item = watched(json!({
            "videoTitle": "Captain's Log [Stardate 41153.7]",
            "videoUrl": "https://www.youtube.com/watch?v=trekS01E01",
            "channelTitle": "Starfleet Archives",
            "channelUrl": "https://www.youtube.com/channel/UCpicard001",
        }));
        assert_eq!(
            blocks::draw(&item.text).trim_end(), "Watched [Captain's Log \\[Stardate 41153.7\\]](https://www.youtube.com/watch?v=trekS01E01) \
                 · [Starfleet Archives](https://www.youtube.com/channel/UCpicard001)"
        );
    }

    #[test]
    fn subscriptions_are_in_title_order() {
        let order = |id: &str, title: &str| {
            let row = SUBSCRIPTIONS.row(id);
            subscription("gt", &Record::holding(row, json!({"channelTitle": title}))).0
        };
        assert!(order("b", "Data") < order("a", "Riker"));
    }
}
