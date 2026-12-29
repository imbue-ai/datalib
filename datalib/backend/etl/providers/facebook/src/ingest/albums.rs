//! What an album and its photos are keyed by. The export gives neither an
//! id in its JSON, but names the files by them:
//! `posts/media/<album name>_<album id>/<photo id>.jpg`.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use serde_json::{json, Value};

use super::{content_id, trailing_digits};

/// The album's id, from the media folder most of its photos are in, else
/// its cover's. An album that names no such folder, as one with no photos
/// does, is keyed by its name: the one field left that adding a photo,
/// captioning one or editing the description leaves alone.
pub fn album_key(table: &str, album: &Value) -> Option<String> {
    let photos = album.get("photos").and_then(Value::as_array);
    let mut folders: BTreeMap<&str, usize> = BTreeMap::new();
    for id in photos.into_iter().flatten().filter_map(folder_id) {
        *folders.entry(id).or_default() += 1;
    }
    folders
        .into_iter()
        .max_by_key(|(id, photos)| (*photos, Reverse(*id)))
        .map(|(id, _)| id)
        .or_else(|| album.get("cover_photo").and_then(folder_id))
        .map(str::to_string)
        .or_else(|| {
            let name = album.get("name").and_then(Value::as_str)?;
            Some(content_id(table, &json!({ "name": name })))
        })
}

fn folder_id(media: &Value) -> Option<&str> {
    let (folder, _) = media.get("uri")?.as_str()?.rsplit_once('/')?;
    let folder = folder.rsplit('/').next()?;
    trailing_digits(folder)
}

/// A photo's id, from the `uri` of its file: the file's name without its
/// extension. The folder before it follows the album's name.
pub fn photo_id(uri: &str) -> &str {
    let file = uri.rsplit('/').next().unwrap_or(uri);
    file.rsplit_once('.').map_or(file, |(stem, _)| stem)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIR: &str = "your_facebook_activity/posts/media";

    fn album(name: &str, uris: &[&str], cover: Option<&str>) -> Value {
        let photos: Vec<Value> = uris
            .iter()
            .map(|u| json!({ "uri": format!("{DIR}/{u}") }))
            .collect();
        let mut album = json!({ "name": name, "photos": photos });
        if let Some(cover) = cover {
            album["cover_photo"] = json!({ "uri": format!("{DIR}/{cover}") });
        }
        album
    }

    fn key(album: &Value) -> Option<String> {
        album_key("t", album)
    }

    #[test]
    fn an_album_is_keyed_by_the_digits_of_its_media_folder() {
        let of = |uris: &[&str], cover| key(&album("Risa", uris, cover));
        assert_eq!(of(&["Risa_10/1.jpg"], None).as_deref(), Some("10"));
        assert_eq!(of(&["10/1.jpg"], None).as_deref(), Some("10"));
        assert_eq!(of(&[], Some("Risa_10/1.jpg")).as_deref(), Some("10"));
        assert_eq!(
            of(
                &["Risa_9/1.jpg", "Risa_10/2.jpg", "Risa_10/3.jpg"],
                Some("Risa_9/1.jpg")
            )
            .as_deref(),
            Some("10"),
            "the folder most of its photos are in"
        );
        assert_eq!(
            of(&["your_posts/1.jpg", "Risa_10/2.jpg"], None).as_deref(),
            Some("10"),
            "a folder with no id says nothing"
        );
    }

    #[test]
    fn an_album_with_no_media_folder_is_keyed_by_its_name() {
        let mut empty = album("Risa", &[], None);
        let before = key(&empty);
        assert_eq!(before.as_ref().map(String::len), Some(36));
        empty["description"] = json!("Shore leave.");
        empty["last_modified_timestamp"] = json!(30);
        assert_eq!(key(&empty), before);
        assert_ne!(key(&album("Vulcan", &[], None)), before);
        assert_eq!(key(&json!({ "photos": [] })), None);
    }

    #[test]
    fn a_photo_is_its_file_name_without_the_extension() {
        assert_eq!(photo_id("posts/media/Risa_10/200.jpg"), "200");
        assert_eq!(photo_id("200"), "200");
    }
}
