//! `datalib-step embed-pictures` end to end, the real binary and the real
//! model: a fixture picture comes back with the vector the fixture's
//! `embed_images` files for it.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use base64::prelude::{Engine, BASE64_STANDARD};
use datalib_embedder::ModelPicture;
use datalib_runtime::models;
use serde_json::Value;

const FILES: &str = "datalib/backend/etl/providers/discord/tests/fixtures/discord_tng/files";

/// `picture_vectors.tsv` may have been made on another device. No two of
/// its pictures are nearer each other than 0.82.
const DEVICES_AGREE: f64 = 0.998;

fn runfile(var: &str) -> PathBuf {
    std::fs::canonicalize(std::env::var_os(var).unwrap_or_else(|| panic!("{var} is set"))).unwrap()
}

/// The pinned files where the command looks for them.
fn models_in(dir: &Path) {
    for (model, var) in [
        (models::EMBED_MODELS[0], "EMBED_MODEL"),
        (models::IMAGE_PROJECTOR, "IMAGE_PROJECTOR"),
    ] {
        let at = dir.join(model.relative_path());
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(runfile(var), at).unwrap();
    }
}

#[test]
fn embed_pictures_gives_the_vector_the_picture_step_files() {
    let checked_in = std::fs::read_to_string(runfile("PICTURE_VECTORS")).unwrap();
    let mut lines = checked_in.lines();
    let model = lines.next().unwrap().strip_prefix("# ").unwrap();
    let held: HashMap<&str, &str> = lines.filter_map(|l| l.split_once('\t')).collect();

    let file = std::fs::read(Path::new(FILES).join("earth_from_orbit.jpg")).unwrap();
    let picture = ModelPicture::of(&file, 1, models::IMAGE_TOKENS).unwrap();
    let hash = picture.hash();
    let want: Vec<f64> = serde_json::from_str(held[hash.as_str()]).unwrap();
    let webp = BASE64_STANDARD.encode(picture.to_webp().unwrap());
    let input = format!("{}\n", serde_json::json!({"hash": hash, "webp": webp}));

    let dir = tempfile::tempdir().unwrap();
    models_in(dir.path());
    let mut child = Command::new(runfile("DATALIB_STEP_BIN"))
        .args(["embed-pictures", "--cpu"])
        .env(models::MODELS_DIR_ENV, dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");

    let got: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(got["model"], model);
    assert_eq!(got["hash"], hash.as_str());
    let vector: Vec<f64> = serde_json::from_value(got["vector"].clone()).unwrap();
    let c = cosine(&vector, &want);
    assert!(c > DEVICES_AGREE, "cosine {c}");
}

fn cosine(a: &[f64], b: &[f64]) -> f64 {
    assert_eq!(a.len(), b.len());
    let dot: f64 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let norm = |v: &[f64]| v.iter().map(|x| x * x).sum::<f64>().sqrt();
    dot / (norm(a) * norm(b))
}
