//! The embedding model search runs, pinned.

/// One GGUF model, pinned to a HuggingFace repo *revision* and the sha256
/// of the blob at that revision — the same table
/// `third-party/embedding_models/BUILD.bazel` fetches the build's copies from
/// (`//tools:model_pins_test` holds the two equal), so a re-upload
/// upstream cannot change every embedding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinnedModel {
    pub repo: &'static str,
    pub revision: &'static str,
    pub file: &'static str,
    pub sha256: &'static str,
}

impl PinnedModel {
    /// The model's file name in the models dir: `hf_<owner>_<file>`,
    /// node-llama-cpp's download naming, under which qmd's copies are
    /// already on disk.
    pub fn cache_name(&self) -> String {
        let owner = self.repo.split('/').next().unwrap_or(self.repo);
        format!("hf_{owner}_{}", self.file)
    }

    pub fn url(&self) -> String {
        format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            self.repo, self.revision, self.file
        )
    }
}

/// The embedding model, EmbeddingGemma 2's text model (every embed and
/// every query); its image projector, which turns an image into input the
/// text model reads; then the two other models qmd 2.8.3 could load,
/// query expansion and reranker (neither loaded). Only [`SHIPPED_MODELS`]
/// are ever fetched or shipped.
pub const PINNED_MODELS: &[PinnedModel] = &[
    PinnedModel {
        repo: "ggml-org/embeddinggemma-2-GGUF",
        revision: "6ea3e3a309d12a4779cfda98b8c19800d2d5da71",
        file: "embeddinggemma-2-Q8_0.gguf",
        sha256: "2188ac1deca4b77dffefd603c2776a9d76d9d74ec01841392982ebb840b09135",
    },
    PinnedModel {
        repo: "ggml-org/embeddinggemma-2-GGUF",
        revision: "6ea3e3a309d12a4779cfda98b8c19800d2d5da71",
        file: "mmproj-embeddinggemma-2-Q8_0.gguf",
        sha256: "0531309472a6bc6f4b146c3736eee7795ec9db1903c25490d3c937490cef6dd8",
    },
    PinnedModel {
        repo: "tobil/qmd-query-expansion-1.7B-gguf",
        revision: "7816de0b72572c6c860ca1eddf97ba9e7fb8cc65",
        file: "qmd-query-expansion-1.7B-q4_k_m.gguf",
        sha256: "000dfb1c06efa6a049e9f64ba921c3740e2454f62abab6fa10e77bd30bb2bcc0",
    },
    PinnedModel {
        repo: "ggml-org/Qwen3-Reranker-0.6B-Q8_0-GGUF",
        revision: "a02f48bb4f057028298c21fa033da2b30d7742d5",
        file: "qwen3-reranker-0.6b-q8_0.gguf",
        sha256: "22c9979ce4fbcdc5acdc310c6641c32797eff1aa980b8f7a2db8a8ea23429a48",
    },
];

/// The embedding model alone, first in [`PINNED_MODELS`]: all an embed or
/// a query loads.
pub const EMBED_MODELS: &[PinnedModel] = PINNED_MODELS.split_at(1).0;

/// The text model's image projector, second in [`PINNED_MODELS`]: what an
/// image embed loads beside [`EMBED_MODELS`]. A text embed and a query
/// never load it.
pub const IMAGE_PROJECTOR: PinnedModel = PINNED_MODELS[1];

/// The text model and its image projector, the first two of
/// [`PINNED_MODELS`]: what `datalib-step pull-models` puts in place, and
/// so what the docker image carries.
pub const SHIPPED_MODELS: &[PinnedModel] = PINNED_MODELS.split_at(2).0;

/// The tokens an image is scaled to, as near as its shape allows: the
/// reference processor's `max_soft_tokens`. An image's vector is made at
/// this budget, and another would be another vector, so it is pinned
/// with the projector, and the inference cache keys image vectors by it
/// (`datalib_search_index::image_key`).
pub const IMAGE_TOKENS: u32 = 280;

/// Models nothing embeds with any more whose vectors the inference cache
/// keeps beside the pinned one's, so the two can be compared on one
/// library; neither fetched nor shipped. A model leaves this list when
/// the comparison is done, and the next sweep deletes its vectors.
pub const KEPT_EMBED_MODELS: &[PinnedModel] = &[PinnedModel {
    repo: "ggml-org/embeddinggemma-300M-GGUF",
    revision: "0f741b5a6585bd53aeb15cd1372c56f2a0f65e12",
    file: "embeddinggemma-300M-Q8_0.gguf",
    sha256: "b5ce9d77a3fc4b3b39ccb5643c36777911cc4eb46a66962eadfa3f5f60490d63",
}];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_names_match_node_llama_cpp_convention() {
        let names: Vec<String> = PINNED_MODELS.iter().map(|m| m.cache_name()).collect();
        assert_eq!(
            names,
            [
                "hf_ggml-org_embeddinggemma-2-Q8_0.gguf",
                "hf_ggml-org_mmproj-embeddinggemma-2-Q8_0.gguf",
                "hf_tobil_qmd-query-expansion-1.7B-q4_k_m.gguf",
                "hf_ggml-org_qwen3-reranker-0.6b-q8_0.gguf",
            ]
        );
        assert_eq!(
            PINNED_MODELS[0].url(),
            "https://huggingface.co/ggml-org/embeddinggemma-2-GGUF/resolve/6ea3e3a309d12a4779cfda98b8c19800d2d5da71/embeddinggemma-2-Q8_0.gguf"
        );
    }

    /// `pull-models` once fetched the text model alone, so the docker
    /// image could not embed a picture with fetching off.
    #[test]
    fn shipped_models_are_what_an_image_embed_loads() {
        assert_eq!(SHIPPED_MODELS, &[EMBED_MODELS[0], IMAGE_PROJECTOR]);
    }
}
