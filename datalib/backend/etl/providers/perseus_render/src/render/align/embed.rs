//! Ancient-Greek-BERT sentence embedder via candle-transformers.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use candle_core::{DType, Device, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::bert::{BertModel, Config, DTYPE};
use datalib_runtime::models::PinnedModel;
use tokenizers::Tokenizer;

const REPO: &str = "pranaydeeps/Ancient-Greek-BERT";
/// One commit: `resolve/main/…` is a moving pointer, and a re-upload
/// would change every alignment score without a diff anywhere in this tree.
const REVISION: &str = "5e3e29ece1d63029baa226f11105b1e8277c4f07";

/// The model's three files. The weights' sha256 is HuggingFace's LFS oid
/// for the blob; the two small files were hashed after download.
const CONFIG: PinnedModel<'static> = PinnedModel {
    repo: REPO,
    revision: REVISION,
    file: "config.json",
    sha256: "257eaf6fc45aa72a3e0b19dc257d2557f37718524424eab217a83acb8a28bfeb",
};
const TOKENIZER: PinnedModel<'static> = PinnedModel {
    repo: REPO,
    revision: REVISION,
    file: "tokenizer.json",
    sha256: "67cf6361f5ffb48cc2068a82be13b63abbba1b7f84f226b1083257a7befe0a49",
};
const WEIGHTS: PinnedModel<'static> = PinnedModel {
    repo: REPO,
    revision: REVISION,
    file: "model.safetensors",
    sha256: "380c4da303a7a9fdac71c16f166d67633bcb258dfb0cf9c0a94e4af9bcdd0fc1",
};

#[derive(Clone)]
pub struct Embedder {
    inner: Arc<EmbedderInner>,
}

struct EmbedderInner {
    model: BertModel,
    tokenizer: Tokenizer,
    device: Device,
}

impl Embedder {
    pub async fn load() -> Result<Self> {
        let device = Device::Cpu;
        let [config_path, tokenizer_path, weights_path] = tokio::task::spawn_blocking(provision)
            .await
            .context("join the model fetch")??;

        let config: Config =
            serde_json::from_slice(&std::fs::read(&config_path).context("read config.json")?)
                .context("parse config.json")?;
        let tokenizer = Tokenizer::from_file(&tokenizer_path)
            .map_err(|e| anyhow::anyhow!("load tokenizer.json: {e}"))?;

        // Safety: mmap of an immutable on-disk file; standard candle
        // pattern. The lifetime of the mapping is tied to VarBuilder
        // which the BertModel keeps alive.
        let vb = unsafe {
            VarBuilder::from_mmaped_safetensors(
                std::slice::from_ref(&weights_path),
                DTYPE,
                &device,
            )?
        };
        let model = BertModel::load(vb, &config).context("BertModel::load")?;

        Ok(Self {
            inner: Arc::new(EmbedderInner {
                model,
                tokenizer,
                device,
            }),
        })
    }

    pub fn embed_one(&self, sentence: &str) -> Result<Vec<f32>> {
        let i = &self.inner;
        let enc = i
            .tokenizer
            .encode(sentence, true)
            .map_err(|e| anyhow::anyhow!("tokenize: {e}"))?;
        let ids = Tensor::new(enc.get_ids(), &i.device)?.unsqueeze(0)?;
        let type_ids = Tensor::new(enc.get_type_ids(), &i.device)?.unsqueeze(0)?;
        let mask = Tensor::new(enc.get_attention_mask(), &i.device)?.unsqueeze(0)?;
        let mask_f = mask.to_dtype(DType::F32)?;

        let hidden = i.model.forward(&ids, &type_ids, Some(&mask))?; // (1, T, D)
        let h = hidden.squeeze(0)?; // (T, D)
        let m = mask_f.squeeze(0)?.unsqueeze(1)?; // (T, 1)
        let summed = h.broadcast_mul(&m)?.sum(0)?; // (D,)
        let denom = mask_f.sum(1)?.squeeze(0)?.to_scalar::<f32>()?.max(1e-6);
        let pooled = (summed / denom as f64)?;
        let norm = pooled
            .sqr()?
            .sum_all()?
            .sqrt()?
            .to_scalar::<f32>()?
            .max(1e-9);
        let pooled = (pooled / norm as f64)?;
        let v: Vec<f32> = pooled.to_vec1()?;
        Ok(v)
    }
}

/// The model's files in the models folder every data root on this host
/// shares, sha256-verified, fetched the first time.
fn provision() -> Result<[PathBuf; 3]> {
    let dir = datalib_embedding_models::models_dir()?;
    let files = [CONFIG, TOKENIZER, WEIGHTS];
    let outcomes = datalib_embedding_models::ensure_models(
        datalib_embedding_models::HUGGINGFACE,
        &dir,
        &files,
        datalib_embedding_models::Fetch::from_env(),
    )
    .with_context(|| format!("put {REPO}@{REVISION} in place"))?;
    let missing = datalib_embedding_models::missing(&files, &outcomes);
    anyhow::ensure!(
        missing.is_empty(),
        "{REPO}@{REVISION} is missing {} from {} and fetching is off ({})",
        missing.join(", "),
        dir.display(),
        datalib_embedding_models::NO_FETCH_ENV
    );
    Ok(files.map(|f| dir.join(f.relative_path())))
}
