//! Which sentences of a section say the same in two editions.

pub mod dp;
pub mod embed;
pub mod split;

use std::sync::OnceLock;

use anyhow::{anyhow, Result};

pub use embed::Embedder;
pub use split::Sentence;

/// The pinned files a render with `config` may read: the model, when it
/// aligns any pair. Its `--prepare` names them, and the runner puts them
/// in place before it runs.
pub fn needed_files(
    config: &datalib_etl_perseus_config::PerseusRenderConfig,
) -> &'static [datalib_runtime::models::PinnedModel<'static>] {
    if config.alignment_pairs.is_empty() {
        &[]
    } else {
        &embed::PINNED_FILES
    }
}

/// Sentences of one text and those of another they say the same as, each by
/// where it is in its own.
pub type Group = (Vec<usize>, Vec<usize>);

/// The model, read the first time two texts need it.
#[derive(Default)]
pub struct Aligner(OnceLock<Result<Embedder, String>>);

impl Aligner {
    fn model(&self) -> Result<&Embedder> {
        let read = self.0.get_or_init(|| {
            tracing::info!("perseus alignment: loading the model");
            Embedder::load().map_err(|e| format!("{e:#}"))
        });
        read.as_ref().map_err(|e| anyhow!("{e}"))
    }

    /// A text and its language, beside another. One sentence each needs no
    /// model.
    pub fn align(&self, a: (&str, &str), b: (&str, &str)) -> Result<Vec<Group>> {
        let [a, b] = [a, b].map(|(lang, text)| split::split_for(lang, text));
        if a.is_empty() || b.is_empty() {
            return Ok(Vec::new());
        }
        if a.len() == 1 && b.len() == 1 {
            return Ok(vec![(vec![0], vec![0])]);
        }
        let model = self.model()?;
        let embedded = |of: &[Sentence]| -> Result<Vec<Vec<f32>>> {
            of.iter().map(|s| model.embed_one(&s.text)).collect()
        };
        let lengths =
            |of: &[Sentence]| -> Vec<usize> { of.iter().map(|s| s.text.chars().count()).collect() };
        let groups = dp::align(&embedded(&a)?, &embedded(&b)?, &lengths(&a), &lengths(&b));
        Ok(groups.into_iter().map(|g| (g.grc, g.eng)).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_sentence_beside_one_needs_no_model() {
        let aligner = Aligner::default();
        let groups = aligner.align(("grc", "Μία πρότασις."), ("eng", "One sentence."));
        assert_eq!(groups.unwrap(), [(vec![0], vec![0])]);
        assert!(aligner.0.get().is_none());
        assert_eq!(aligner.align(("grc", ""), ("eng", "One.")).unwrap(), []);
    }
}
