//! What search sees of the fixture, one snapshot per source: every chunk
//! of every document, as the prompt the model embeds. A change to a
//! renderer, to the drawing (`search_index/src/text.rs`) or to where
//! chunks fall (`chunk.rs`) shows up here in review, rather than as a
//! search that quietly finds less. Drawn by `datalib-step index-text
//! --chunks`, the command a person runs, over the fixture's rendered root.
//! Every prompt it prints fits the model's context, counted by the model's
//! own tokenizer.

use std::collections::BTreeMap;
use std::process::Command;

#[test]
fn every_sources_index_text_is_this() {
    let td = tempfile::tempdir().unwrap();
    let tarball = std::env::var_os("INGESTED_RENDERED_TAR").expect("INGESTED_RENDERED_TAR");
    tar::Archive::new(std::fs::File::open(tarball).unwrap())
        .unpack(td.path())
        .unwrap();
    // A models folder holding the model: `--chunks` cuts the chunks with
    // its tokenizer.
    let model =
        std::fs::canonicalize(std::env::var_os("EMBED_MODEL").expect("EMBED_MODEL")).unwrap();
    let models = td.path().join("models");
    let at = models.join(datalib_runtime::models::EMBED_MODELS[0].relative_path());
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&model, &at).unwrap();
    let out = Command::new(std::env::var_os("DATALIB_STEP_BIN").expect("DATALIB_STEP_BIN"))
        .env(datalib_runtime::models::MODELS_DIR_ENV, &models)
        .arg("index-text")
        .arg(td.path().join("root"))
        .arg("--chunks")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    every_prompt_fits_the_model(&text, &model);

    let mut by_source: BTreeMap<String, String> = BTreeMap::new();
    let mut source = String::new();
    for line in text.split_inclusive('\n') {
        if let Some(head) = line.strip_prefix("=== ") {
            source = head.split(' ').next().unwrap_or_default().to_string();
        }
        by_source
            .entry(source.clone())
            .or_default()
            .push_str(&without_hash(line));
    }
    assert!(
        by_source.len() >= 20,
        "the fixture's sources: {:?}",
        by_source.keys().collect::<Vec<_>>()
    );
    for (source, text) in by_source {
        insta::assert_snapshot!(format!("index_text__{source}"), text);
    }
}

/// `--json` says what the plain form says, each piece in a string of its
/// own: put back together, it is the plain form.
#[test]
fn json_holds_what_the_plain_form_prints() {
    let td = tempfile::tempdir().unwrap();
    let tarball = std::env::var_os("INGESTED_RENDERED_TAR").expect("INGESTED_RENDERED_TAR");
    tar::Archive::new(std::fs::File::open(tarball).unwrap())
        .unpack(td.path())
        .unwrap();
    let printed = |json: &[&str]| {
        let out = Command::new(std::env::var_os("DATALIB_STEP_BIN").expect("DATALIB_STEP_BIN"))
            .arg("index-text")
            .arg(td.path().join("root"))
            .args(json)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let mut documents = 0;
    let mut rebuilt = String::new();
    for line in printed(&["--json"]).lines() {
        let doc: serde_json::Value = serde_json::from_str(line).unwrap();
        let said = |v: &serde_json::Value| v.as_str().unwrap().to_string();
        rebuilt += &format!(
            "=== {} {} {}\n--- context\n{}\n",
            said(&doc["source_id"]),
            said(&doc["document_uuid"]),
            said(&doc["title"]),
            said(&doc["context"])
        );
        for s in doc["sections"].as_array().unwrap() {
            rebuilt += &format!(
                "--- {}\n{}",
                s["uuid"].as_str().unwrap_or("-"),
                said(&s["text"])
            );
        }
        documents += 1;
    }
    assert!(documents > 100, "{documents} documents printed");
    assert!(
        rebuilt == printed(&[]),
        "the two forms say different things"
    );
}

/// Each `--- chunk` block's prompt, BOS and EOS added, is within the
/// model's context: the chunker counts its budget in the model's tokens,
/// so no chunk is cut short when it is embedded.
fn every_prompt_fits_the_model(text: &str, model: &std::path::Path) {
    let tokenizer = datalib_embedder::Tokenizer::open(model).unwrap();
    let context = datalib_embedder::CONTEXT_TOKENS as usize;
    let mut prompts = 0;
    for block in text.split("\n--- chunk ").skip(1) {
        let (head, rest) = block.split_once('\n').unwrap_or((block, ""));
        let prompt = rest.split("\n=== ").next().unwrap_or_default();
        let prompt = prompt.strip_suffix('\n').unwrap_or(prompt);
        let tokens = tokenizer.ends(prompt).unwrap().len() + 2;
        assert!(
            tokens <= context,
            "chunk {head}: {tokens} tokens, past the model's {context}"
        );
        prompts += 1;
    }
    assert!(
        prompts > 400,
        "{prompts} prompts read: the parse found too few"
    );
}

/// `--- chunk 3 <hash>` as `--- chunk 3`: the hash is of the prompt below
/// it, sizes and all, so it moves with a size the snapshot hides.
fn without_hash(line: &str) -> String {
    match line.strip_prefix("--- chunk ") {
        Some(rest) => format!(
            "--- chunk {}\n",
            rest.split(' ').next().unwrap_or_default().trim_end()
        ),
        None => line.to_string(),
    }
}
