//! Puts the vectors `embed_prompts` wrote into a copy of the inference
//! cache `search_prompts` filed the fixture's chunks in, under the model
//! the search looks them up by: the fixture's `inference_cache.sqlite`
//! and the model's vectors file the cache writes beside it, rebuilt in seconds
//! whenever the search index changes, while the embedding itself stays
//! cached. `model-key` prints that model's key, which a checked-in file of
//! vectors records (examples/pride_and_prejudice/text_vectors.py).
//!
//! Usage: cache_vectors <vectors> <chunks.sqlite> <inference_cache.sqlite>
//!        cache_vectors model-key

use std::io::Write;
use std::path::Path;

use anyhow::{bail, Context, Result};
use datalib_search_index::InferenceCache;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let (vectors, chunks, out) = match args.as_slice() {
        [_, mode] if mode == "model-key" => {
            let key = datalib_search_index::model_key();
            return Ok(writeln!(std::io::stdout(), "{key}")?);
        }
        [_, vectors, chunks, out] => (vectors, chunks, out),
        _ => bail!(
            "usage: cache_vectors <vectors> <chunks.sqlite> <inference_cache.sqlite>\n       \
             cache_vectors model-key"
        ),
    };
    let text = std::fs::read_to_string(vectors).with_context(|| format!("read {vectors}"))?;
    let mut rows: Vec<(String, Vec<f32>)> = Vec::new();
    for line in text.lines() {
        let (hash, v) = line.split_once('\t').context("a line with no tab")?;
        rows.push((hash.to_string(), serde_json::from_str(v)?));
    }
    // The copy keeps its source's mode, and a Bazel input is read-only.
    std::fs::write(
        out,
        std::fs::read(chunks).with_context(|| format!("read {chunks}"))?,
    )
    .with_context(|| format!("write {out}"))?;
    let cache = InferenceCache::open(Path::new(out)).await?;
    let put = cache.put(&datalib_search_index::model_key(), &rows).await;
    cache.close().await;
    put
}
