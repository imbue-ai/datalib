//! The photos and videos the account put on Google Maps, one feed in one
//! document. The export says nothing of which place or review a photo is
//! of.

use datalib_etl::bulk::BulkUpsertable;
use datalib_etl_chat_common::findings::unread_keys;
use datalib_etl_chat_common::types::{FileKey, NormalizedChat, NormalizedChatItem, SharedPlace};
use datalib_etl_google_takeout::ingest::schema_raw::{MapsPhotoFileRow, MapsPhotoRow};
use datalib_etl_render::inputs::Inputs;
use serde_json::Value;

use crate::feeds::{self, Row};
use crate::ids;
use crate::places::Spot;

pub fn build(source_id: &str, photos: &[Row]) -> Vec<NormalizedChat> {
    if photos.is_empty() {
        return Vec::new();
    }
    let inputs = Inputs::default();
    let items = photos
        .iter()
        .map(|row| {
            inputs.read(MapsPhotoRow::TABLE, &row.id);
            photo_item(source_id, row)
        })
        .collect();
    vec![feeds::timeline(
        source_id,
        feeds::MAPS,
        "Photos and videos",
        items,
        inputs,
    )]
}

/// A photo's sidecar. When the camera took it, its view count and its
/// upload time are the photo's metadata; the title and caption are what
/// is shown.
const PHOTO_KEYS: &[&str] = &[
    "title",
    "description",
    "creationTime",
    "photoTakenTime",
    "geoData",
    "geoDataExif",
    "imageViews",
    "url",
];
const PHOTO_NESTED: &[(&str, &[&str])] = &[
    ("creationTime", &["timestamp", "formatted"]),
    ("photoTakenTime", &["timestamp", "formatted"]),
];

fn photo_item(source_id: &str, row: &Row) -> NormalizedChatItem {
    let mut problems = unread_keys(&row.payload, PHOTO_KEYS, "");
    for (key, read) in PHOTO_NESTED {
        if let Some(v) = row.payload.get(*key) {
            problems.extend(unread_keys(v, read, &format!("/{key}")));
        }
    }
    let date_ms = feeds::stamp_ms(row, &mut problems);
    let mut item = feeds::own_item(
        ids::feed_item(source_id, ids::KIND_MAPS_PHOTO, &row.id, date_ms),
        date_ms,
        crate::kinds::GOOGLE_MAPS_PHOTO,
        problems,
    );
    item.place = taken_at(&row.payload);
    let caption = feeds::words(feeds::str_at(&row.payload, "/description"));
    let name = feeds::str_at(&row.payload, "/title").unwrap_or(&row.id);
    feeds::with_attachments(
        feeds::with_text(item, caption),
        vec![feeds::attachment(
            row.id.clone(),
            name,
            &row.id,
            FileKey::of::<MapsPhotoFileRow>(row.id.clone()),
        )],
    )
}

fn taken_at(sidecar: &Value) -> Option<SharedPlace> {
    let at = |axis: &str| sidecar.pointer(&format!("/geoData/{axis}"))?.as_f64();
    let spot = Spot::exact(at("latitude")?, at("longitude")?)?;
    Some(SharedPlace {
        name: None,
        lat: spot.lat,
        lon: spot.lon,
        live: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn photos_are_one_feed_each_where_it_was_taken() {
        let photo = |id: &str, when: &str, payload: Value| Row {
            id: id.to_string(),
            payload,
            when: Some(when.to_string()),
        };
        let photos = [
            photo(
                "2365-06-04-risa.jpg",
                "2365-06-04T19:30:00Z",
                json!({"title": "Risa", "geoData": {"latitude": 0.0, "longitude": 0.0}}),
            ),
            photo(
                "2364-06-04-tenfwd.jpg",
                "2364-06-04T19:30:00Z",
                json!({"title": "Ten Forward bar", "description": "View from the bar",
                       "geoData": {"latitude": 51.5, "longitude": -0.1}}),
            ),
        ];
        let chats = build("gt", &photos);
        let [chat] = chats.as_slice() else {
            panic!("one feed")
        };
        let [doc] = chat.render_units.as_slice() else {
            panic!("one document: {:?}", chat.render_units)
        };
        let [tenfwd, risa] = doc.items.as_slice() else {
            panic!("{:?}", doc.items)
        };
        assert_eq!(
            datalib_etl_render::blocks::draw(&tenfwd.text).trim_end(),
            "View from the bar"
        );
        let place = tenfwd.place.as_ref().expect("taken somewhere");
        assert_eq!((place.lat, place.lon), (51.5, -0.1));
        assert_eq!(risa.place, None, "0, 0 is no location");
        let file = &tenfwd.attachments[0];
        assert_eq!(file.ref_id.as_deref(), Some("2364-06-04-tenfwd.jpg"));
        assert_eq!(
            file.mime_type.as_deref(),
            Some("image/jpeg"),
            "typed by its file, not its title"
        );
        assert_eq!(chat.inputs.len(), 2);
    }
}
