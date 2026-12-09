//! The search index: each document's messages in a keyword index, its
//! chunks' embeddings, and where each falls in the document, keyed by
//! `document_uuid` and holding none of the text. The keyword tables live
//! in the grid index's file; the chunks and their vectors in a file of
//! their own, which each source's `embed` writes. A document comes in as
//! a value, so whoever has it in memory can index it; nothing here reads
//! a file. How it works and why: README.md.

use std::borrow::Cow;

pub mod cache;
pub mod chunk;
mod chunked;
mod file;
pub mod half;
pub mod holdings;
mod images;
pub mod owed;
pub mod prompt;
pub mod read;
mod store;
pub mod text;
pub mod vector_file;

pub use cache::InferenceCache;
pub use chunked::{ChunkedDoc, FiledChunk};
pub use holdings::{holdings, Holding};
pub use images::{FiledImage, PictureKey, OWN_PICTURE};
pub use owed::{owed, Owed};
pub use read::{Held, HeldChunk, HeldDoc, KeptRows, MessageHit, Reader};
pub use store::{Index, ReadAt, DDL as KEYWORD_DDL};

/// What every table of the index starts with. The index shares the grid
/// index's file as one of its parts, and the grid index's writer knows its
/// tables by this, to empty them alone when their shape moves
/// (`grid_index::Part`).
pub const TABLE_PREFIX: &str = "search_";

/// What the inference cache files a vector under: the pinned embedding
/// model's file and its sha256, so another model's vectors are never read
/// as this one's.
pub fn model_key() -> String {
    key_of(&datalib_runtime::models::EMBED_MODELS[0])
}

fn key_of(model: &datalib_runtime::models::PinnedModel) -> String {
    model_key_of(model.file, model.sha256)
}

/// The key of a model file by its name and sha256, in [`model_key`]'s
/// shape: what `datalib-step embed-prompts` names on each vector it makes.
pub fn model_key_of(file: &str, sha256: &str) -> String {
    format!("{file}@{sha256}")
}

/// What the inference cache files an image's vector under: the text model,
/// its image projector and the tokens an image is scaled to, since a
/// change to any of them is another vector. Kept apart from
/// [`model_key`], so an image's vectors are in a file of their own.
pub fn image_key() -> String {
    use datalib_runtime::models::{IMAGE_PROJECTOR, IMAGE_TOKENS};
    format!(
        "{}+{}+{IMAGE_TOKENS}tokens",
        model_key(),
        key_of(&IMAGE_PROJECTOR)
    )
}

/// The models whose vectors, chunks, images and vectors files the sweep
/// keeps: the pinned one, its image key, and any kept beside them to
/// compare with (`datalib_runtime::models::KEPT_EMBED_MODELS`), which
/// nothing embeds with any more.
pub fn kept_models() -> Vec<String> {
    [model_key(), image_key()]
        .into_iter()
        .chain(
            datalib_runtime::models::KEPT_EMBED_MODELS
                .iter()
                .map(key_of),
        )
        .collect()
}

/// What a document the search index filed was drawn from, and the
/// drawing it was made with. The keyword index and the chunks each file a
/// document under one, and draw it again when either part moves.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IndexKey {
    /// What it was drawn from: its rendering's `node_renders.text_hash_blake3`,
    /// and where it sits, since a page's text names its places
    /// ([`IndexKey::drawn_now_at`]).
    pub text_hash_blake3: String,
    /// The drawing: the [`text::INDEX_TEXT_VERSION`] it was drawn with.
    pub text_version: u32,
}

impl IndexKey {
    /// `text_hash_blake3`, drawn by this build.
    pub fn drawn_now(text_hash_blake3: impl Into<String>) -> Self {
        IndexKey {
            text_hash_blake3: text_hash_blake3.into(),
            text_version: text::INDEX_TEXT_VERSION,
        }
    }

    /// The rendering `text_hash_blake3` sitting at `places`, drawn by this
    /// build. A page's text opens with where it sits (`In: Bridge
    /// (Folder)`), which its rendering does not hold: a document moved, or
    /// whose place was renamed, is drawn again with the same rendering. One
    /// that sits nowhere is filed under its rendering's hash alone.
    pub fn drawn_now_at(text_hash_blake3: &str, places: &[text::Place]) -> Self {
        if places.is_empty() {
            return Self::drawn_now(text_hash_blake3);
        }
        let mut hash = blake3::Hasher::new();
        hash.update(text_hash_blake3.as_bytes());
        for place in places {
            hash.update(b"\x1e");
            for name in &place.path {
                hash.update(name.as_bytes());
                hash.update(b"\x1f");
            }
            hash.update(place.kind.as_bytes());
        }
        Self::drawn_now(hash.finalize().to_hex().to_string())
    }
}

/// A rendered document, its sections in order. Laid end to end, the
/// sections' texts are the document; every offset the index stores is a
/// byte offset into that.
#[derive(Debug, Clone)]
pub struct IndexDoc {
    pub source_id: String,
    pub document_uuid: String,
    /// The rendering the render store records, and this build's drawing.
    pub key: IndexKey,
    pub title: String,
    /// What every chunk of it says first, as its title frames it: a
    /// page's facts line ([`text::head`]). The first chunk has it in its
    /// text already.
    pub head: Option<String>,
    pub sections: Vec<IndexSection>,
}

#[derive(Debug, Clone)]
pub struct IndexSection {
    /// The message's `data-section-uuid`; `None` for text above the first
    /// message, or a document that has no messages.
    pub uuid: Option<String>,
    pub text: String,
    /// The item's envelope line, which a chunk that starts inside this
    /// section repeats so it still says who and when; `None` for a piece
    /// drawn as it is.
    pub lead: Option<String>,
}

impl IndexDoc {
    /// Whether its pieces are messages (items drawn with an envelope),
    /// rather than the parts of one page.
    pub fn is_conversation(&self) -> bool {
        self.sections.iter().any(|s| s.lead.is_some())
    }

    /// Its chunks with their hashes and prompts ([`chunk::prompted`]).
    pub fn prompted(&self, ends: chunk::TokenEnds) -> anyhow::Result<Vec<chunk::Prompted>> {
        chunk::prompted(
            &self.title,
            self.head.as_deref(),
            &self.sections_or_one(),
            ends,
        )
    }

    /// The prompts of chunks cut from it earlier ([`chunk::prompts`]),
    /// with no tokenizer.
    pub fn prompts(&self, chunks: &[chunk::Chunk]) -> anyhow::Result<Vec<chunk::Prompted>> {
        chunk::prompts(
            &self.title,
            self.head.as_deref(),
            &self.sections_or_one(),
            chunks,
        )
    }

    /// The sections, or one empty one, so the title is indexed for a
    /// document that has no text.
    fn sections_or_one(&self) -> Cow<'_, [IndexSection]> {
        if self.sections.is_empty() {
            Cow::Owned(vec![IndexSection {
                uuid: None,
                text: String::new(),
                lead: None,
            }])
        } else {
            Cow::Borrowed(&self.sections)
        }
    }
}
