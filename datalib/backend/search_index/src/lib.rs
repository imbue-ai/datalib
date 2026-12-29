//! The search index: each document's messages in a keyword index, its
//! chunks' embeddings, and where each falls in its node, keyed by the
//! node's uuid and holding none of the text. The keyword tables live
//! in the grid index's file; the chunks and their vectors in a file of
//! their own, which each source's `embed` writes. A document comes in as
//! a value, so whoever has it in memory can index it; nothing here reads
//! a file. How it works and why: README.md.

mod bm25;
pub mod cache;
pub mod chunk;
mod chunked;
mod file;
pub mod half;
pub mod holdings;
mod images;
mod names;
pub mod owed;
pub mod prompt;
pub mod read;
mod store;
mod symbols;
pub mod text;
pub mod vector_file;

pub use bm25::WordCounts;
pub use cache::InferenceCache;
pub use chunked::{ChunkedDoc, FiledChunk, OwedChunk};
pub use holdings::{holdings, Holding};
pub use images::{FiledImage, PictureKey, OWN_PICTURE};
pub use names::{names_of, Names, DDL as NAMES_DDL};
pub use owed::{owed, Owed};
pub use read::{
    Held, HeldChunk, HeldDoc, HeldPassage, Kept, KeptDocuments, MessageHit, Passage, Reader, Term,
    WordsQuery,
};
pub use store::{Index, ReadAt, DDL as KEYWORD_DDL};
pub use symbols::without_symbols;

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
    /// front matter and name, and where it sits, since its title and its
    /// context name them ([`IndexKey::drawn_now_of`]).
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

    /// The rendering `text_hash_blake3` with `front`, its front matter as
    /// stored, and `name`, its row's, sitting at `places`, drawn by this
    /// build. The hash covers none of them: a document's title and facts
    /// (`State: open`) come from its front matter or its name, and every
    /// section's context names its title and where it sits (`Bridge`), so a
    /// pull request closed, a document renamed, or one moved, is drawn
    /// again though its pieces did not change; and by the names it is
    /// drawn with, where there are any.
    pub fn drawn_now_of(
        names: &Names,
        text_hash_blake3: &str,
        front: Option<&str>,
        name: Option<&str>,
        places: &[text::Place],
    ) -> Self {
        let mut hash = blake3::Hasher::new();
        hash.update(text_hash_blake3.as_bytes());
        hash.update(b"\x1d");
        hash.update(front.unwrap_or_default().as_bytes());
        hash.update(b"\x1d");
        hash.update(name.unwrap_or("\0").as_bytes());
        for place in places {
            hash.update(b"\x1e");
            for name in &place.path {
                hash.update(name.as_bytes());
                hash.update(b"\x1f");
            }
            hash.update(place.kind.as_bytes());
        }
        if let Some(names) = names.hash() {
            hash.update(names.as_bytes());
        }
        Self::drawn_now(hash.finalize().to_hex().to_string())
    }
}

/// A rendered document, its sections in order. Laid end to end, the
/// sections' texts are the document; the index files them node by node
/// ([`IndexDoc::nodes`]), and every offset it stores is a byte offset
/// into one node's sections laid end to end.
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
    pub head: Option<text::Head>,
    /// What every section is found by besides its own words
    /// ([`text::context`]): the keyword index's `context` column. It is
    /// in no prompt, so it moves no vector.
    pub context: String,
    pub sections: Vec<IndexSection>,
}

/// Those of a document's pieces that changed, for a document whose
/// [`IndexDoc::frame`] did not.
#[derive(Debug, Clone)]
pub struct ChangedNodes {
    /// The document, with the sections of the pieces that changed and no
    /// others.
    pub doc: IndexDoc,
    /// The pieces that changed, by uuid, the ones that are gone included.
    pub uuids: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct IndexSection {
    /// The message's `data-section-uuid`; `None` for text above the first
    /// message, or a document that has no messages.
    pub uuid: Option<String>,
    /// Its place among the document's sections, which sort by it.
    pub order_key: String,
    pub text: String,
    /// Where in `text` each heading of the top two levels starts, as its
    /// renderer or the reader of its markup said: a chunk may start there.
    pub parts: Vec<usize>,
    /// The item's envelope line, which a chunk that starts inside this
    /// section repeats so it still says who and when; `None` for a piece
    /// drawn as it is.
    pub lead: Option<String>,
}

/// What a [`IndexDoc::nodes`] node is cut and filed as when its document
/// has no text at all: one empty section, so the title is still indexed.
static ONE_EMPTY: [IndexSection; 1] = [IndexSection {
    uuid: None,
    order_key: String::new(),
    text: String::new(),
    parts: Vec::new(),
    lead: None,
}];

/// One node of a document as search files it: an item and the pieces
/// after it up to the next item, or the document's own text before its
/// first item. The cutter closes a chunk at every item (`chunk.rs`), so a
/// chunk falls inside one node, and a node is cut, filed and indexed
/// alone: an appended message is one new node, and the others stay as
/// they were.
#[derive(Debug, Clone, Copy)]
pub struct IndexNode<'a> {
    /// The item's `datalib_nodes.uuid`, or the document's for its own text.
    pub uuid: &'a str,
    pub sections: &'a [IndexSection],
    pub frame: chunk::Frame<'a>,
    /// Its document's [`IndexDoc::context`].
    pub context: &'a str,
}

impl IndexNode<'_> {
    /// blake3 of everything its chunks' prompts are made from, as hex: its
    /// sections, where it sits in its document, the document's title, head
    /// and context, and the drawing. Equal hashes, equal prompts.
    pub fn hash(&self) -> String {
        let mut hash = blake3::Hasher::new();
        let mut field = |bytes: &[u8]| {
            hash.update(&(bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
        };
        field(&text::INDEX_TEXT_VERSION.to_le_bytes());
        field(self.frame.title.as_bytes());
        field(self.frame.head.unwrap_or("\0").as_bytes());
        field(&[u8::from(self.frame.head.is_some())]);
        field(&[u8::from(self.frame.opens), u8::from(self.frame.crowded)]);
        field(self.context.as_bytes());
        for s in self.sections {
            field(s.uuid.as_deref().unwrap_or_default().as_bytes());
            field(&[u8::from(s.uuid.is_some()), u8::from(s.lead.is_some())]);
            field(s.lead.as_deref().unwrap_or_default().as_bytes());
            field(s.text.as_bytes());
        }
        hash.finalize().to_hex().to_string()
    }

    /// Its chunks with their hashes and prompts ([`chunk::prompted`]),
    /// each span counted from the start of its first section.
    pub fn prompted(&self, ends: chunk::TokenEnds) -> anyhow::Result<Vec<chunk::Prompted>> {
        chunk::prompted(self.frame, self.sections, ends)
    }

    /// The prompts of chunks cut from it earlier ([`chunk::prompts`]),
    /// with no tokenizer.
    pub fn prompts(&self, chunks: &[chunk::Chunk]) -> anyhow::Result<Vec<chunk::Prompted>> {
        chunk::prompts(self.frame, self.sections, chunks)
    }

    /// Whether any of its text is more than whitespace: only then is it
    /// cut into a chunk.
    fn has_words(&self) -> bool {
        self.sections.iter().any(|s| !s.text.trim().is_empty())
    }
}

impl IndexDoc {
    /// blake3 of what every one of its keyword rows is made from beside
    /// its own piece, as hex. While it stands, a piece that changed is
    /// filed again alone.
    pub fn frame(&self) -> String {
        let (line, on) = match &self.head {
            Some(head) => (head.line.as_str(), head.on.as_deref()),
            None => ("", None),
        };
        let mut hash = blake3::Hasher::new();
        hash.update(&self.key.text_version.to_le_bytes());
        for part in [&self.title, &self.context, line, on.unwrap_or_default()] {
            hash.update(&(part.len() as u64).to_le_bytes());
            hash.update(part.as_bytes());
        }
        hash.finalize().to_hex().to_string()
    }

    /// Its nodes in order ([`IndexNode`]). A node starts at each item with
    /// a uuid of its own and words to cut; the text before the first is
    /// the document's own node, named by its uuid. A document with no
    /// text is one node of one empty section.
    pub fn nodes(&self) -> Vec<IndexNode<'_>> {
        let sections: &[IndexSection] = if self.sections.is_empty() {
            &ONE_EMPTY
        } else {
            &self.sections
        };
        let starts_node = |s: &IndexSection| {
            s.lead.is_some()
                && !s.text.trim().is_empty()
                && s.uuid.as_deref().is_some_and(|u| u != self.document_uuid)
        };
        let mut named: std::collections::HashSet<&str> = std::collections::HashSet::new();
        let mut starts: Vec<(usize, &str)> = Vec::new();
        for (i, s) in sections.iter().enumerate() {
            let uuid = s.uuid.as_deref().filter(|_| starts_node(s));
            match uuid {
                Some(uuid) if named.insert(uuid) => starts.push((i, uuid)),
                _ if i == 0 => starts.push((0, &self.document_uuid)),
                _ => {}
            }
        }
        let frame = chunk::Frame {
            title: &self.title,
            head: self.head.as_ref().map(|h| h.line.as_str()),
            opens: false,
            crowded: false,
        };
        let mut nodes: Vec<IndexNode<'_>> = starts
            .iter()
            .enumerate()
            .map(|(n, &(from, uuid))| {
                let to = starts.get(n + 1).map_or(sections.len(), |&(to, _)| to);
                IndexNode {
                    uuid,
                    sections: &sections[from..to],
                    frame: chunk::Frame {
                        opens: from == 0,
                        ..frame
                    },
                    context: &self.context,
                }
            })
            .collect();
        let with_words = nodes.iter().filter(|n| n.has_words()).count();
        for node in &mut nodes {
            node.frame.crowded = with_words > usize::from(node.has_words());
        }
        nodes
    }

    /// Every node's chunks with their hashes and prompts, in order: what
    /// the model is shown for the whole document.
    pub fn prompted(&self, ends: chunk::TokenEnds) -> anyhow::Result<Vec<chunk::Prompted>> {
        let mut out = Vec::new();
        for node in self.nodes() {
            out.extend(node.prompted(ends)?);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chunk::{four_bytes_a_token, Frame};

    fn section(uuid: Option<&str>, text: &str, lead: Option<&str>) -> IndexSection {
        IndexSection {
            order_key: String::new(),
            parts: Vec::new(),
            uuid: uuid.map(str::to_string),
            text: text.to_string(),
            lead: lead.map(str::to_string),
        }
    }

    fn page(head: Option<&str>, sections: Vec<IndexSection>) -> IndexDoc {
        IndexDoc {
            source_id: "notes".into(),
            document_uuid: "d".into(),
            key: IndexKey::drawn_now("h"),
            title: "Warp core".into(),
            head: head.map(|line| text::Head {
                line: line.into(),
                on: Some("d".into()),
            }),
            context: "Warp core\nEngineering".into(),
            sections,
        }
    }

    /// Documents whose nodes fall every way the cutter can meet them: a
    /// page with a head and pieces of its own, items with pieces after
    /// them, a long item cut inside itself, a blank item, an item named
    /// twice, one named as its document, one with no uuid, and a head
    /// that would be a chunk alone.
    fn shapes() -> Vec<IndexDoc> {
        let head = "Source: Notes\nIn: Engineering (Folder)";
        let long = format!(
            "Data\n\n{}\n\n",
            "The plasma flow holds steady. ".repeat(400)
        );
        vec![
            page(
                Some(head),
                vec![
                    section(
                        Some("d"),
                        &format!("{head}\n\n# Warp core\nAll stable.\n"),
                        None,
                    ),
                    section(Some("b1"), "## Checks\nDilithium aligned.\n", None),
                    section(Some("m1"), "Geordi\n\nLooks good.\n\n", Some("Geordi")),
                    section(None, "A note after the message.\n", None),
                    section(Some("m2"), &long, Some("Data")),
                    section(Some("m3"), "   \n", Some("Worf")),
                    section(Some("m1"), "Geordi\n\nAgain.\n\n", Some("Geordi")),
                    section(Some("d"), "Picard\n\nEngage.\n\n", Some("Picard")),
                    section(None, "Troi\n\nI sense it.\n\n", Some("Troi")),
                    section(Some("m4"), "Riker\n\nAgreed.\n\n", Some("Riker")),
                ],
            ),
            page(
                None,
                vec![
                    section(Some("m1"), "Geordi\n\nFirst.\n\n", Some("Geordi")),
                    section(Some("m2"), "Data\n\nSecond.\n\n", Some("Data")),
                ],
            ),
            page(
                Some(head),
                vec![section(None, &format!("{head}\n\n"), None)],
            ),
            page(
                Some(&"Source: Notes ".repeat(80)),
                vec![
                    section(
                        None,
                        &format!("{}\n\n# Body\nText.\n", "Source: Notes ".repeat(80)),
                        None,
                    ),
                    section(Some("m1"), "Geordi\n\nOne.\n\n", Some("Geordi")),
                ],
            ),
            page(
                Some(head),
                vec![
                    section(None, &format!("{head}\n\n"), None),
                    section(Some("m1"), "Geordi\n\nOne.\n\n", Some("Geordi")),
                ],
            ),
            page(None, Vec::new()),
        ]
    }

    /// Cut node by node, a document gives exactly the prompts cutting it
    /// whole gave, in the same order: no vector is made again.
    #[test]
    fn a_document_cut_by_node_prompts_as_it_did_whole() {
        for doc in shapes() {
            let sections = if doc.sections.is_empty() {
                ONE_EMPTY.to_vec()
            } else {
                doc.sections.clone()
            };
            let whole = chunk::prompted(
                Frame::whole(&doc.title, doc.head.as_ref().map(|h| h.line.as_str())),
                &sections,
                &four_bytes_a_token,
            )
            .unwrap();
            let by_node = doc.prompted(&four_bytes_a_token).unwrap();
            let prompts = |p: &[chunk::Prompted]| -> Vec<String> {
                p.iter().map(|p| p.prompt.clone()).collect()
            };
            assert_eq!(prompts(&by_node), prompts(&whole), "{:?}", doc.sections);
        }
    }

    /// The nodes partition the document's sections, in order, each named
    /// once.
    #[test]
    fn the_nodes_cover_every_section_once() {
        for doc in shapes().into_iter().filter(|d| !d.sections.is_empty()) {
            let nodes = doc.nodes();
            let covered: usize = nodes.iter().map(|n| n.sections.len()).sum();
            assert_eq!(covered, doc.sections.len());
            let mut names: Vec<&str> = nodes.iter().map(|n| n.uuid).collect();
            names.sort_unstable();
            names.dedup();
            assert_eq!(names.len(), nodes.len(), "{names:?}");
        }
        let first = &shapes()[0];
        let names: Vec<&str> = first.nodes().iter().map(|n| n.uuid).collect();
        assert_eq!(names, ["d", "m1", "m2", "m4"]);
    }

    /// A message appended to a conversation is a node of its own: the
    /// nodes before it keep their hashes.
    #[test]
    fn an_appended_message_moves_no_other_nodes_hash() {
        let message = |i: usize| {
            section(
                Some(&format!("m{i}")),
                &format!("Riker\n\nMessage {i}.\n\n"),
                Some("Riker"),
            )
        };
        let thread = |n: usize| page(None, (0..n).map(message).collect());
        let hashes = |d: &IndexDoc| -> Vec<String> { d.nodes().iter().map(|n| n.hash()).collect() };
        let (before, after) = (hashes(&thread(5)), hashes(&thread(6)));
        assert_eq!(after.len(), 6);
        assert_eq!(before[..], after[..5]);
    }
}
