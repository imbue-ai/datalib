//! Photo albums: one document per album, its description first and
//! then every photo in the order it was added.

use datalib_etl_chat_common::render::RenderProfile;
use datalib_etl_chat_common::types::{NormalizedChat, NormalizedChatItem, NormalizedDoc};
use datalib_etl_facebook::ingest::albums::photo_id;
use datalib_etl_facebook::ingest::schema_raw::ALBUMS_TABLE;
use datalib_etl_render::blocks::typed;

use crate::ids;
use datalib_etl_render::inputs::Inputs;
use serde_json::Value;

use crate::common::{
    chat_item, media_attachment, media_caption, profile, str_field, strip_mentions, ts_ms,
};
use crate::processor::Owner;

pub fn albums_profile() -> RenderProfile {
    profile(
        crate::kinds::FACEBOOK_ALBUM,
        crate::kinds::FACEBOOK_ALBUM_MESSAGE,
        ids::KIND_ALBUM,
    )
}

pub fn build_albums(albums: &[(String, Value)], owner: &Owner) -> Vec<NormalizedChat> {
    albums.iter().map(|(id, v)| album(id, v, owner)).collect()
}

fn album(row_id: &str, v: &Value, owner: &Owner) -> NormalizedChat {
    let name = str_field(v, "name").unwrap_or("Untitled album");
    let photos: Vec<&Value> = v
        .get("photos")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .collect();
    let first_photo_ms = photos
        .iter()
        .filter_map(|p| ts_ms(p, "creation_timestamp"))
        .min();
    let id = format!("album:{row_id}");
    let inputs = Inputs::default();
    inputs.read(ALBUMS_TABLE, row_id);

    let mut items = Vec::with_capacity(photos.len() + 1);
    if let Some(description) = str_field(v, "description") {
        let date_ms = first_photo_ms.or_else(|| ts_ms(v, "last_modified_timestamp"));
        let item_id = ids::album_description(&owner.source_id, row_id);
        items.push(chat_item(
            item_id,
            owner.author(),
            date_ms,
            typed(&strip_mentions(description)),
            Vec::new(),
        ));
    }
    for photo in &photos {
        let Some(att) = media_attachment(photo, row_id, &inputs) else {
            continue;
        };
        let uri = str_field(photo, "uri").unwrap_or_default();
        let date_ms = ts_ms(photo, "creation_timestamp");
        let item_id = ids::photo(&owner.source_id, row_id, photo_id(uri), date_ms);
        items.push(NormalizedChatItem {
            kind_label: Some(crate::kinds::FACEBOOK_PHOTO),
            ..chat_item(
                item_id,
                owner.author(),
                date_ms,
                media_caption(photo, Some(name))
                    .map(|c| typed(&c))
                    .unwrap_or_default(),
                vec![att],
            )
        });
    }
    items.sort_by_key(|i| i.date_ms);

    for input in &owner.inputs {
        inputs.read(&input.table, &input.id);
    }
    let album = ids::album(&owner.source_id, row_id);
    NormalizedChat {
        named_after: Vec::new(),
        account_handles: owner.account_handles(),
        inputs: inputs.declared(),
        id: id.clone(),
        containers: Vec::new(),
        filed_under: Vec::new(),
        kind: None,
        chat_uuid: album.uuid.clone(),
        display: name.to_string(),
        title: None,
        author: Some(owner.name.clone()),
        external_id: Some(album.natural_key),
        source_url: None,
        upstream_account: None,
        render_units: vec![NormalizedDoc {
            orphan_reactions: Vec::new(),
            document_uuid: album.uuid,
            source_ref: None,
            items,
        }],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_chat_common::types::{AuthorKind, ItemKind};
    use serde_json::json;

    #[test]
    fn description_then_photos_oldest_first() {
        let album = json!({
            "name": "Ten Forward Nights",
            "photos": [
                {"uri": "m/2.png", "creation_timestamp": 20, "title": "Ten Forward Nights", "description": "Guinan behind the bar."},
                {"uri": "m/1.png", "creation_timestamp": 10, "title": "Ten Forward Nights"},
            ],
            "cover_photo": {"uri": "m/1.png", "creation_timestamp": 10},
            "last_modified_timestamp": 30,
            "description": "Off-duty evenings on Deck 10.",
        });
        let owner = Owner {
            source_id: "fb".to_string(),
            name: "Jean-Luc Picard".to_string(),
            name_kind: AuthorKind::Named,
            handle: datalib_handle::Handle::facebook_name("Jean-Luc Picard"),
            account: None,
            inputs: Vec::new(),
        };
        let chats = build_albums(&[("a1".to_string(), album)], &owner);
        assert_eq!(chats.len(), 1);
        assert_eq!(chats[0].display, "Ten Forward Nights");
        let items = &chats[0].render_units[0].items;
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].kind, ItemKind::Text);
        assert_eq!(
            datalib_etl_render::blocks::draw(&items[0].text).trim_end(),
            "Off-duty evenings on Deck 10."
        );
        // The description is dated with the first photo, not the album's
        // last edit.
        assert_eq!(items[0].date_ms, Some(10_000));
        assert_eq!(items[1].attachments[0].ref_id.as_deref(), Some("m/1.png"));
        // A photo whose title is just the album name has no caption.
        assert_eq!(items[1].text, Vec::new());
        assert_eq!(
            datalib_etl_render::blocks::draw(&items[2].text).trim_end(),
            "Guinan behind the bar."
        );
    }
}
