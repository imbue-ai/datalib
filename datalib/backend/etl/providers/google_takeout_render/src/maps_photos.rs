//! The photos and videos the account put on Google Maps. The export says
//! nothing of which place or review a photo is of.

use datalib_etl::blob_cas::CasEdgeRow as _;
use datalib_etl_chat_common::findings::unread_keys;
use datalib_etl_chat_common::types::{FileKey, NormalizedChatItem, SharedPlace};
use datalib_etl_google_takeout::ingest::schema_raw::MapsPhotoFileRow;
use serde_json::Value;

use crate::places::Spot;
use crate::raw::Record;
use crate::render::{attachment, own_item, stamp_ms, str_at, with_files, words};
use crate::{ids, kinds};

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

pub fn photo(source_id: &str, record: &Record) -> NormalizedChatItem {
    let (id, sidecar) = (record.id(), &record.payload);
    let mut problems = unread_keys(sidecar, PHOTO_KEYS, "");
    for (key, read) in PHOTO_NESTED {
        if let Some(v) = sidecar.get(*key) {
            problems.extend(unread_keys(v, read, &format!("/{key}")));
        }
    }
    let date_ms = stamp_ms(record.when(), &mut problems);
    let node = ids::feed_item(source_id, ids::KIND_MAPS_PHOTO, id, date_ms);
    let item = NormalizedChatItem {
        place: taken_at(sidecar),
        text: words(str_at(sidecar, "/description")),
        problems,
        ..own_item(node, date_ms, kinds::GOOGLE_MAPS_PHOTO)
    };
    // A photo's id is its file's name.
    let edge = MapsPhotoFileRow::pk_recipe(id, id);
    let name = str_at(sidecar, "/title").unwrap_or(id);
    let file = attachment(edge, name, id, FileKey::of::<MapsPhotoFileRow>(id));
    with_files(item, vec![file])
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
    use crate::raw::PHOTOS;
    use datalib_etl_render::blocks::draw;
    use serde_json::json;

    #[test]
    fn a_photo_is_where_it_was_taken() {
        let photo =
            |id: &str, payload: Value| photo("gt", &Record::holding(PHOTOS.row(id), payload));
        let risa = json!({"title": "Risa", "geoData": {"latitude": 0.0, "longitude": 0.0}});
        let risa = photo("2365-06-04-risa.jpg", risa);
        assert_eq!(risa.place, None, "0, 0 is no location");
        let tenfwd = photo(
            "2364-06-04-tenfwd.jpg",
            json!({"title": "Ten Forward bar", "description": "View from the bar",
                   "geoData": {"latitude": 51.5, "longitude": -0.1}}),
        );
        assert_eq!(draw(&tenfwd.text).trim_end(), "View from the bar");
        let place = tenfwd.place.as_ref().expect("taken somewhere");
        assert_eq!((place.lat, place.lon), (51.5, -0.1));
        let mime = tenfwd.attachments[0].mime_type.as_deref();
        assert_eq!(mime, Some("image/jpeg"), "typed by its file, not its title");
    }
}
