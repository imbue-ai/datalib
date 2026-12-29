//! The TNG Photos library's pictures, searched by meaning: its ingest,
//! render and the grid index run by the real binary, then
//! `embed_images` over what they made, with a stand-in for the model.
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use datalib_embedder::ModelPicture;
use datalib_etl::progress::Progress;
use datalib_etl::stop::StopFlag;
use datalib_search_index::InferenceCache;
use datalib_step_lib::embed_images::{embed_images_with, EmbedImage};

const GROUP: &str = "tng_photos";

/// A stand-in for the model: says which pictures it was handed, by hash.
#[derive(Clone, Default)]
struct Fake {
    handed: Arc<Mutex<Vec<String>>>,
}

impl EmbedImage for Fake {
    fn embed_picture(&mut self, picture: &ModelPicture) -> anyhow::Result<Vec<f32>> {
        self.handed.lock().unwrap().push(picture.hash());
        Ok(vec![1.0, 1.0])
    }
}

/// `datalib-step run <args>` as the step `step` reading `inputs`; its
/// stdout, the step protocol's lines.
fn step(root: &Path, step: &str, args: &[&str], params: serde_json::Value, inputs: &str) -> String {
    let out = Command::new(std::env::var_os("DATALIB_STEP_BIN").expect("DATALIB_STEP_BIN"))
        .arg("run")
        .args(args)
        .env("DATALIB_DAG_STEP", step)
        .env("DATALIB_DAG_PARAMS", params.to_string())
        .env("DATALIB_DAG_INPUTS", inputs)
        .env("DATALIB_DAG_DATA_ROOT", root)
        .env("DATALIB_CACHE_DIR", root.join("cache"))
        .stdin(Stdio::null())
        .output()
        .expect("spawn datalib-step");
    assert!(
        out.status.success(),
        "{step}: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// The fixture's bundle as real files under `dir`: bazel stages links.
fn library_in(dir: &Path) -> PathBuf {
    let db = PathBuf::from(std::env::var_os("APPLE_PHOTOS_TNG_DB").expect("APPLE_PHOTOS_TNG_DB"));
    let staged = db.parent().unwrap().parent().unwrap();
    let bundle = dir.join("Tng.photoslibrary");
    copy_tree(staged, &bundle);
    bundle
}

pub(crate) fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if std::fs::metadata(&path).unwrap().is_dir() {
            copy_tree(&path, &to.join(entry.file_name()));
        } else {
            std::fs::copy(&path, to.join(entry.file_name())).unwrap();
        }
    }
}

/// An Apple Photos photo was searched by its words alone: `embed_images`
/// could read only Lightroom's previews, and filed every Photos picture
/// as not embedded. Each photo is now embedded from the largest JPEG
/// Photos drew of it, and a photo Photos drew nothing of is a problem on
/// its document saying so.
#[tokio::test]
async fn a_photos_picture_is_embedded_from_the_jpeg_photos_drew() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("root");
    let library = library_in(d.path());
    let ingest = format!("{GROUP}/ingest");
    let render = format!("{GROUP}/render_markdown");
    step(
        &root,
        &ingest,
        &["ingest", "apple_photos"],
        serde_json::json!({"library": {"path": library}}),
        "",
    );
    step(
        &root,
        &render,
        &["render_markdown", "apple_photos"],
        serde_json::json!({"library_path": library}),
        &ingest,
    );
    let index = "unified_grid_and_search_index/unified_grid_and_search_index";
    step(
        &root,
        index,
        &["unified_grid_and_search_index"],
        serde_json::json!({}),
        &render,
    );

    let fake = Fake::default();
    let model = fake.clone();
    let done = embed_images_with(
        &root,
        GROUP,
        move || Ok(model),
        &Progress::noop(),
        &StopFlag::new(),
    )
    .await
    .unwrap();

    let derivatives = library.join("resources/derivatives");
    let shown = std::fs::read_dir(derivatives.join("1")).unwrap();
    let hash = |path: PathBuf| {
        let bytes = std::fs::read(path).unwrap();
        let tokens = datalib_runtime::models::IMAGE_TOKENS;
        ModelPicture::of(&bytes, 1, tokens).unwrap().hash()
    };
    let mut want: Vec<String> = shown.map(|e| hash(e.unwrap().path())).collect();
    want.push(hash(derivatives.join(
        "masters/1/1A2B3C4D-0002-4000-8000-000000000002_4_5005_c.jpeg",
    )));
    want.sort();
    let mut handed = fake.handed.lock().unwrap().clone();
    handed.sort();
    assert_eq!(
        handed, want,
        "each photo as Photos shows it, and Data's at ops as its small one"
    );
    assert_eq!(done.embedded, want.len());
    assert_eq!(done.not_embedded, done.pictures - want.len());
    assert!(done.not_embedded > 0, "the fixture has photos with no JPEG");

    let cache = InferenceCache::open(&datalib_runtime::layout::inference_cache_db(&root))
        .await
        .unwrap();
    let filed = cache
        .images(&datalib_search_index::image_key(), GROUP)
        .await
        .unwrap();
    cache.close().await;
    for image in filed.values().filter(|f| f.embedded.is_err()) {
        let why = image.embedded.as_ref().unwrap_err();
        assert!(
            why.starts_with("Photos has drawn no picture of it in "),
            "{why}"
        );
    }

    // The step itself, now owing nothing, so it never loads the model:
    // each photo with no picture is a problem on its document.
    let out = step(
        &root,
        &format!("{GROUP}/embed_images"),
        &["embed_images", "apple_photos"],
        serde_json::json!({}),
        index,
    );
    let no_picture: Vec<serde_json::Value> = out
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v["event"] == "problem" && v["reason"] == "no_picture")
        .collect();
    assert_eq!(no_picture.len(), done.not_embedded, "{out}");
    assert!(
        no_picture.iter().all(|p| p["sample"]
            .as_str()
            .is_some_and(|s| s.starts_with("Photos has drawn no picture of it in "))),
        "{no_picture:#?}"
    );
}
