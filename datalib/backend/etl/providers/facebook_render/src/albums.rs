//! Photo albums: one document per album, its description first and
//! then every photo in the order it was added.

use std::collections::HashSet;

use datalib_etl_chat_common::render::RenderProfile;
use datalib_etl_chat_common::types::{NormalizedChat, NormalizedChatItem};
use datalib_etl_facebook::ingest::albums::photo_id;
use datalib_etl_render::blocks::typed;
use datalib_schema::problems::Problem;
use serde_json::Value;

use crate::common::{
    chat_item, media_attachment, media_caption, owners_chat, profile, str_field, strip_mentions,
    ts_ms, unread_keys, MEDIA_KEYS,
};
use crate::ids;
use crate::owner::Owner;

pub fn albums_profile() -> RenderProfile {
    profile(
        crate::kinds::FACEBOOK_ALBUM,
        crate::kinds::FACEBOOK_ALBUM_MESSAGE,
        ids::KIND_ALBUM,
    )
}

fn photos_of(v: &Value) -> impl Iterator<Item = &Value> {
    let photos = v.get("photos").and_then(Value::as_array);
    photos.into_iter().flatten()
}

fn name_of(v: &Value) -> &str {
    str_field(v, "name").unwrap_or("Untitled album")
}

pub fn album(row_id: &str, v: &Value, owner: &Owner) -> NormalizedChat {
    let id = ids::album(&owner.source_id, row_id);
    owners_chat(id, name_of(v).to_string(), owner)
}

/// What render does not read of an album or its photos. The cover is one
/// of the photos.
pub fn album_unread(v: &Value) -> Vec<Problem> {
    let read = &[
        "name",
        "photos",
        "cover_photo",
        "last_modified_timestamp",
        "description",
    ];
    let mut out = unread_keys(v, read, "");
    for (i, photo) in photos_of(v).enumerate() {
        out.extend(unread_keys(photo, MEDIA_KEYS, &format!("/photos/{i}")));
    }
    out
}

/// What is in an album, in the order its page has it: the description,
/// dated by the oldest photo, then every photo, each once.
pub fn album_items(row_id: &str, v: &Value, owner: &Owner) -> Vec<NormalizedChatItem> {
    let first_photo_ms = photos_of(v)
        .filter_map(|p| ts_ms(p, "creation_timestamp"))
        .min();
    let description = str_field(v, "description").map(|said| {
        let date_ms = first_photo_ms.or_else(|| ts_ms(v, "last_modified_timestamp"));
        let id = ids::album_description(&owner.source_id, row_id);
        let text = typed(&strip_mentions(said));
        chat_item(id, owner.author(), date_ms, text, Vec::new())
    });
    let photos = photos_of(v).filter_map(|photo| {
        let file = media_attachment(photo)?;
        let date_ms = ts_ms(photo, "creation_timestamp");
        let id = photo_id(str_field(photo, "uri")?);
        let id = ids::photo(&owner.source_id, row_id, id, date_ms);
        let caption = media_caption(photo, Some(name_of(v)));
        let text = caption.map(|c| typed(&c)).unwrap_or_default();
        Some(NormalizedChatItem {
            kind_label: Some(crate::kinds::FACEBOOK_PHOTO),
            ..chat_item(id, owner.author(), date_ms, text, vec![file])
        })
    });
    let mut items: Vec<NormalizedChatItem> = description.into_iter().chain(photos).collect();
    let mut once = HashSet::new();
    items.retain(|i| once.insert(i.message_uuid.clone()));
    items.sort_by_key(|i| i.date_ms);
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::owner::picard;
    use datalib_etl_chat_common::types::ItemKind;
    use datalib_etl_render::blocks::draw;
    use serde_json::json;

    /// Facebook has shipped photos under other keys before. An album whose
    /// photos moved was a page with nothing on it, and nothing said so.
    #[test]
    fn a_field_of_an_album_render_does_not_read_is_a_problem() {
        let problems = album_unread(&json!({
            "name": "Holodeck Three",
            "photos_v2": [{"uri": "m/1.png"}],
        }));
        let [problem] = problems.as_slice() else {
            panic!("{problems:?}")
        };
        assert!(format!("{problem:?}").contains("photos_v2"), "{problem:?}");
    }

    #[test]
    fn description_then_photos_oldest_first() {
        let album = json!({
            "name": "Ten Forward Nights",
            "photos": [
                {"uri": "m/2.png", "creation_timestamp": 20, "title": "Ten Forward Nights", "description": "Guinan behind the bar."},
                {"uri": "m/1.png", "creation_timestamp": 10, "title": "Ten Forward Nights"},
                {"uri": "m/1.png", "creation_timestamp": 10, "title": "Ten Forward Nights"},
            ],
            "cover_photo": {"uri": "m/1.png", "creation_timestamp": 10},
            "last_modified_timestamp": 30,
            "description": "Off-duty evenings on Deck 10.",
        });
        let items = album_items("a1", &album, &picard());
        assert_eq!(items.len(), 3, "a photo listed twice is one");
        assert_eq!(items[0].kind, ItemKind::Text);
        assert_eq!(
            draw(&items[0].text).trim_end(),
            "Off-duty evenings on Deck 10."
        );
        // The description is dated with the first photo, not the album's
        // last edit.
        assert_eq!(items[0].date_ms, Some(10_000));
        assert_eq!(items[1].attachments[0].ref_id.as_deref(), Some("m/1.png"));
        // A photo whose title is just the album name has no caption.
        assert_eq!(items[1].text, Vec::new());
        assert_eq!(draw(&items[2].text).trim_end(), "Guinan behind the bar.");
    }
}
