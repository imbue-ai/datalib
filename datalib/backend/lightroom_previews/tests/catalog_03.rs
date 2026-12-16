//! The previews of catalog 03 of lightroom_db_diff, as Lightroom wrote
//! them: the render `previews.db` names current for each image, read one
//! at a time and all at once, and the JPEG of the size the model reads.

use std::path::PathBuf;

use datalib_lightroom_previews::{bytes, smallest_at_least, Previews};

/// The Golden Gate photo, and the render `previews.db` names current for it.
const IMAGE: i64 = 86;
const FILE_UUID: &str = "90A53874-ACC1-45EE-A843-81BFFE893F0A";
const DIGEST: &str = "3219a2e16918837c891ac13b27c31f04";

fn catalog() -> PathBuf {
    let p = std::path::absolute(std::env::var("LIGHTROOM_CATALOG_03").unwrap()).unwrap();
    assert!(p.exists(), "{}", p.display());
    p
}

#[tokio::test]
async fn every_render_is_each_images_own() {
    let previews = Previews::open(&catalog()).await.unwrap().expect("previews");
    let all = previews.every_render().await.unwrap();
    assert_eq!(all.len(), 7, "catalog 03 has seven cache entries");
    for (image, render) in &all {
        assert_eq!(
            previews.render(*image).await.unwrap().as_ref(),
            Some(render),
            "image {image}"
        );
    }
    let golden_gate = &all[&IMAGE];
    assert_eq!(golden_gate.uuid, FILE_UUID);
    assert_eq!(golden_gate.digest, DIGEST);
    assert_eq!(golden_gate.orientation.as_deref(), Some("AB"));
    assert_eq!(previews.render(1).await.unwrap(), None, "no such image");
    previews.close().await;
}

/// Each image's current render has a size on disk, and it is a JPEG.
#[tokio::test]
async fn the_size_the_model_reads_is_a_jpeg_on_disk() {
    let previews = Previews::open(&catalog()).await.unwrap().expect("previews");
    let all = previews.every_render().await.unwrap();
    previews.close().await;
    let mut read = 0;
    for (image, render) in &all {
        let Some(level) = smallest_at_least(&render.levels, 1024) else {
            continue;
        };
        let jpeg = bytes(render, level).await.unwrap();
        let jpeg = jpeg.unwrap_or_else(|| panic!("image {image}: no file for {level:?}"));
        assert!(jpeg.starts_with(&[0xFF, 0xD8, 0xFF]), "image {image}");
        read += 1;
    }
    assert!(read > 0, "no render had a size");
}
