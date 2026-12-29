//! `datalib-step run … --prepare` names, in `needs_file` lines, exactly
//! the pinned files the step's runs read, so the runner can put them in
//! place before a run that never downloads (docs/dev/step_protocol.md
//! §"Files your runs read").

use std::path::Path;
use std::process::{Command, Stdio};

use datalib_runtime::models::{PinnedModel, EMBED_MODELS};

fn prepare(root: &Path, step: &str, args: &[&str], params: &str) -> Vec<[String; 4]> {
    let out = Command::new(std::env::var_os("DATALIB_STEP_BIN").expect("DATALIB_STEP_BIN"))
        .arg("run")
        .args(args)
        .arg("--prepare")
        .env("DATALIB_DAG_STEP", step)
        .env("DATALIB_DAG_DATA_ROOT", root)
        .env("DATALIB_DAG_PARAMS", params)
        .stdin(Stdio::null())
        .output()
        .expect("run datalib-step --prepare");
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|event| event["event"] == "needs_file")
        .map(|event| {
            assert_eq!(event["from"], "huggingface", "{event}");
            ["repo", "revision", "file", "sha256"].map(|k| event[k].as_str().unwrap().to_string())
        })
        .collect()
}

fn named(pins: &[PinnedModel]) -> Vec<[String; 4]> {
    pins.iter()
        .map(|p| [p.repo, p.revision, p.file, p.sha256].map(str::to_string))
        .collect()
}

#[test]
fn each_steps_prepare_names_the_files_its_runs_read() {
    let td = tempfile::tempdir().unwrap();
    let root = td.path();

    assert_eq!(
        prepare(root, "mail/embed", &["embed", "email"], "{}"),
        named(EMBED_MODELS)
    );
    assert_eq!(
        prepare(
            root,
            "photos/embed_images",
            &["embed_images", "lightroom"],
            "{}"
        ),
        named(&datalib_step_lib::embed_images::IMAGE_MODELS)
    );
    assert_eq!(
        prepare(
            root,
            "greek/render_markdown",
            &["render_markdown", "perseus"],
            r#"{"alignment_pairs": [["perseus-grc2", "perseus-eng4"]]}"#
        ),
        named(&datalib_etl_perseus_render::render::align::embed::PINNED_FILES)
    );
    // A render that aligns nothing reads no model, and nor does any other.
    assert_eq!(
        prepare(
            root,
            "greek/render_markdown",
            &["render_markdown", "perseus"],
            "{}"
        ),
        Vec::<[String; 4]>::new()
    );
    assert_eq!(
        prepare(
            root,
            "mail/render_markdown",
            &["render_markdown", "email"],
            "{}"
        ),
        Vec::<[String; 4]>::new()
    );
}
