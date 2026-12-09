//! The model files Datalib runs, pinned, and the one folder they are kept
//! in.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// One model file, pinned to a HuggingFace repo *revision* and the sha256
/// of the blob at that revision, so a re-upload upstream cannot change
/// what Datalib computes with it. The embedding model's pins are the
/// same table `third-party/embedding_models/BUILD.bazel` fetches the
/// build's copies from (`//tools:model_pins_test` holds the two equal).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinnedModel<'a> {
    pub repo: &'a str,
    pub revision: &'a str,
    pub file: &'a str,
    pub sha256: &'a str,
}

/// Where every pin is downloaded from in use; a test passes its own server.
pub const HUGGINGFACE: &str = "https://huggingface.co";

impl PinnedModel<'_> {
    /// Where the file is under the models folder ([`models_dir`]):
    /// `<repo>/<revision>/<file>`, so two builds pinned to different
    /// revisions of one file keep both.
    pub fn relative_path(&self) -> PathBuf {
        Path::new(self.repo).join(self.revision).join(self.file)
    }

    /// The file at its revision on `host`, such as [`HUGGINGFACE`].
    pub fn url(&self, host: &str) -> String {
        format!(
            "{host}/{}/resolve/{}/{}",
            self.repo, self.revision, self.file
        )
    }

    /// Why this pin is not one to download, if it is not: the runner
    /// downloads what a step names, so a pin must not be able to name a
    /// path outside its folder, nor a URL but the file's. `repo` is
    /// `<owner>/<name>`, `revision` a commit, `file` a path in the repo,
    /// every part of them made of letters, digits, `-`, `_` and `.` and
    /// none of them `.` or `..`, and `sha256` a digest.
    pub fn check(&self) -> Result<(), String> {
        let repo: Vec<&str> = self.repo.split('/').collect();
        if repo.len() != 2 || !repo.iter().all(|part| is_a_name(part)) {
            return Err(format!("repo {:?} is not <owner>/<name>", self.repo));
        }
        if !is_hex(self.revision, 40) {
            return Err(format!(
                "revision {:?} is not a commit (40 hex digits)",
                self.revision
            ));
        }
        if !self.file.split('/').all(is_a_name) {
            return Err(format!("file {:?} is not a path in the repo", self.file));
        }
        if !is_hex(self.sha256, 64) {
            return Err(format!(
                "sha256 {:?} is not a sha256 (64 hex digits)",
                self.sha256
            ));
        }
        Ok(())
    }
}

fn is_a_name(part: &str) -> bool {
    !part.is_empty()
        && part != "."
        && part != ".."
        && part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Names the models folder in place of the cache's: a test or an image
/// build that lays the models out elsewhere.
pub const MODELS_DIR_ENV: &str = "DATALIB_MODELS_DIR";

/// The folder every pinned model file is in, shared by every data root on
/// this machine: `$DATALIB_MODELS_DIR`, else `models/` in Datalib's cache
/// (`cache::cache_dir`). `None` when neither is set, nor `$HOME`.
pub fn models_dir() -> Option<PathBuf> {
    models_dir_from(std::env::var_os(MODELS_DIR_ENV), crate::cache::cache_dir())
}

fn models_dir_from(named: Option<OsString>, cache: Option<PathBuf>) -> Option<PathBuf> {
    match named {
        Some(dir) if !dir.is_empty() => Some(PathBuf::from(dir)),
        _ => Some(cache?.join("models")),
    }
}

/// EmbeddingGemma 2's text model (every embed and every query), then its
/// image projector, which turns an image into input the text model reads:
/// what `datalib-step pull-models` puts in place, and so what the docker
/// image carries.
pub const PINNED_MODELS: &[PinnedModel<'static>] = &[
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
];

/// The embedding model alone, first in [`PINNED_MODELS`]: all an embed or
/// a query loads.
pub const EMBED_MODELS: &[PinnedModel<'static>] = PINNED_MODELS.split_at(1).0;

/// The text model's image projector, second in [`PINNED_MODELS`]: what an
/// image embed loads beside [`EMBED_MODELS`]. A text embed and a query
/// never load it.
pub const IMAGE_PROJECTOR: PinnedModel<'static> = PINNED_MODELS[1];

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
pub const KEPT_EMBED_MODELS: &[PinnedModel<'static>] = &[PinnedModel {
    repo: "ggml-org/embeddinggemma-300M-GGUF",
    revision: "0f741b5a6585bd53aeb15cd1372c56f2a0f65e12",
    file: "embeddinggemma-300M-Q8_0.gguf",
    sha256: "b5ce9d77a3fc4b3b39ccb5643c36777911cc4eb46a66962eadfa3f5f60490d63",
}];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pin_is_kept_under_its_repo_and_revision() {
        assert_eq!(
            PINNED_MODELS[0].relative_path(),
            Path::new(
                "ggml-org/embeddinggemma-2-GGUF/6ea3e3a309d12a4779cfda98b8c19800d2d5da71/embeddinggemma-2-Q8_0.gguf"
            )
        );
        assert_eq!(
            PINNED_MODELS[0].url(HUGGINGFACE),
            "https://huggingface.co/ggml-org/embeddinggemma-2-GGUF/resolve/6ea3e3a309d12a4779cfda98b8c19800d2d5da71/embeddinggemma-2-Q8_0.gguf"
        );
    }

    /// Every pin Datalib keeps is one the runner would download.
    #[test]
    fn every_pin_passes_the_check() {
        for pin in PINNED_MODELS.iter().chain(KEPT_EMBED_MODELS) {
            assert_eq!(pin.check(), Ok(()), "{pin:?}");
        }
    }

    /// A pin that could name a path outside its folder, or another URL,
    /// is refused, saying which field.
    #[test]
    fn a_pin_that_could_name_another_path_is_refused() {
        let good = PINNED_MODELS[0];
        let refused = [
            (
                "revision",
                PinnedModel {
                    revision: "main",
                    ..good
                },
            ),
            (
                "revision",
                PinnedModel {
                    revision: &"A".repeat(40),
                    ..good
                },
            ),
            (
                "repo",
                PinnedModel {
                    repo: "ggml-org",
                    ..good
                },
            ),
            (
                "repo",
                PinnedModel {
                    repo: "../ggml-org",
                    ..good
                },
            ),
            (
                "repo",
                PinnedModel {
                    repo: "a/b/c",
                    ..good
                },
            ),
            (
                "repo",
                PinnedModel {
                    repo: "evil.com:80/x",
                    ..good
                },
            ),
            (
                "file",
                PinnedModel {
                    file: "../../.ssh/id",
                    ..good
                },
            ),
            (
                "file",
                PinnedModel {
                    file: "onnx/../x",
                    ..good
                },
            ),
            (
                "file",
                PinnedModel {
                    file: "/etc/passwd",
                    ..good
                },
            ),
            (
                "file",
                PinnedModel {
                    file: "a?b",
                    ..good
                },
            ),
            ("file", PinnedModel { file: "", ..good }),
            (
                "sha256",
                PinnedModel {
                    sha256: "abc",
                    ..good
                },
            ),
        ];
        for (field, pin) in refused {
            let why = pin.check().expect_err(&format!("{pin:?}"));
            assert!(why.starts_with(field), "{why}");
        }
        let nested = PinnedModel {
            file: "onnx/model.onnx",
            ..good
        };
        assert_eq!(nested.check(), Ok(()), "a file in a folder of the repo");
    }

    /// `pull-models` once fetched the text model alone, so the docker
    /// image could not embed a picture with fetching off.
    #[test]
    fn the_pinned_models_are_what_an_image_embed_loads() {
        assert_eq!(PINNED_MODELS, &[EMBED_MODELS[0], IMAGE_PROJECTOR]);
    }

    /// The models are in Datalib's cache unless `DATALIB_MODELS_DIR` names
    /// another folder; an empty one names none.
    #[test]
    fn the_models_dir_is_in_the_cache_unless_named() {
        let cache = Some(PathBuf::from("/h/.cache/datalib"));
        assert_eq!(
            models_dir_from(None, cache.clone()),
            Some(PathBuf::from("/h/.cache/datalib/models"))
        );
        assert_eq!(
            models_dir_from(Some("".into()), cache.clone()),
            Some(PathBuf::from("/h/.cache/datalib/models"))
        );
        assert_eq!(
            models_dir_from(Some("/t/models".into()), cache),
            Some(PathBuf::from("/t/models"))
        );
        assert_eq!(models_dir_from(None, None), None);
    }
}
