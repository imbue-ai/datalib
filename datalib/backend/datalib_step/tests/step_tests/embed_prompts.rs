//! `datalib-step embed-prompts` end to end, the real binary on the TNG
//! fixture's prompts: each comes back in order under its hash, and its
//! vector is the one the fixture's embed put in the inference cache for
//! that hash. The cache may have been made on another device (Metal on a
//! mac, the CPU on CI), and keeps each vector in half precision, so the
//! two are held to a cosine, not to the bit. Each line names the model
//! under the key the cache files its vector by, though `--model` hands
//! it the file by a name of its own.
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::Value;

/// Enough prompts to fill more than one of the command's groups (64),
/// and no more: each one is embedded on the CPU.
const PROMPTS: usize = 65;

/// Two devices round differently. On a mac, the fixture's prompts come out
/// of Metal and the CPU as close as 0.99893 at worst, with flash attention
/// on or off. The same prompt with one space doubled comes out under
/// 0.9977, and another prompt's vector under 0.9967. `gpu_check` holds
/// two devices to the same bar.
const DEVICES_AGREE: f64 = 0.998;

fn runfile(var: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(var).unwrap_or_else(|| panic!("{var} is set")))
}

fn cosine(a: &[f32], b: &[f32]) -> f64 {
    let dot: f64 = a.iter().zip(b).map(|(x, y)| *x as f64 * *y as f64).sum();
    let norm = |v: &[f32]| v.iter().map(|x| (*x as f64).powi(2)).sum::<f64>().sqrt();
    dot / (norm(a) * norm(b))
}

/// The fixture's `PROMPTS` shortest prompts, as `(hash, prompt)`: the
/// embedding's cost grows with a prompt's length.
fn fixture_prompts() -> Vec<(String, String)> {
    let mut prompts: Vec<(String, String)> = std::fs::read_to_string(runfile("SEARCH_PROMPTS"))
        .unwrap()
        .lines()
        .map(|line| {
            let (hash, prompt) = line.split_once('\t').unwrap();
            (hash.to_string(), serde_json::from_str(prompt).unwrap())
        })
        .collect();
    prompts.sort_by_key(|(hash, prompt)| (prompt.len(), hash.clone()));
    prompts.truncate(PROMPTS);
    prompts
}

#[tokio::test]
async fn embed_prompts_gives_the_vectors_the_embed_step_cached() {
    let prompts = fixture_prompts();
    assert_eq!(prompts.len(), PROMPTS, "the fixture has too few prompts");
    let input: String = prompts
        .iter()
        .map(|(hash, prompt)| format!("{}\n", serde_json::json!({"hash": hash, "prompt": prompt})))
        .collect();

    let mut child = Command::new(runfile("DATALIB_STEP_BIN"))
        .args(["embed-prompts", "--cpu", "--model"])
        .arg(runfile("EMBED_MODEL"))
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
    assert!(out.status.success(), "embed-prompts failed: {stderr}");
    assert!(stderr.contains("embedding on CPU"), "{stderr}");

    let got: Vec<Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(got.len(), PROMPTS);

    let td = tempfile::tempdir().unwrap();
    let copy = td.path().join("inference_cache.sqlite");
    datalib_search_index::vector_file::copy_cache(&runfile("SEARCH_INDEX_CACHE"), &copy).unwrap();
    let cache = datalib_search_index::InferenceCache::open(&copy)
        .await
        .unwrap();
    let hashes: Vec<String> = prompts.iter().map(|(hash, _)| hash.clone()).collect();
    let cached = cache
        .get(&datalib_search_index::model_key(), &hashes)
        .await
        .unwrap();
    cache.close().await;
    let model = datalib_search_index::model_key();
    for ((hash, _), line) in prompts.iter().zip(&got) {
        assert_eq!(line["hash"], hash.as_str());
        assert_eq!(line["model"], model.as_str(), "named by its sha256");
        let vector: Vec<f32> = serde_json::from_value(line["vector"].clone()).unwrap();
        assert_eq!(vector.len(), 768);
        let held = cached
            .get(hash)
            .unwrap_or_else(|| panic!("no cached vector for {hash}"));
        let c = cosine(&vector, held);
        assert!(c > DEVICES_AGREE, "cosine {c} for {hash}");
    }
}

#[test]
fn embed_prompts_refuses_a_line_that_is_not_a_prompt() {
    let mut child = Command::new(runfile("DATALIB_STEP_BIN"))
        .args(["embed-prompts", "--cpu", "--model"])
        .arg(runfile("EMBED_MODEL"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"hello\n").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("line 1"), "{stderr}");
}
