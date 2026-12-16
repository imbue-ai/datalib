//! The search index: each document's messages in a keyword index, its
//! chunks' embeddings, and where each falls in its node, keyed by the
//! node's uuid and holding none of the text. The keyword tables live
//! in the grid index's file; the chunks and their vectors in a file of
//! their own, which each source's `embed` writes. A document comes in as
//! a value, so whoever has it in memory can index it; nothing here reads
//! a file. How it works and why: README.md.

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
pub use chunked::{ChunkedDoc, FiledChunk, OwedChunk};
pub use holdings::{holdings, Holding};
pub use images::{FiledImage, PictureKey, OWN_PICTURE};
pub use owed::{owed, Owed};
pub use read::{Held, HeldChunk, HeldDoc, KeptRows, MessageHit, Reader};
pub use store::{Filed, Index, ReadAt, DDL as KEYWORD_DDL};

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

/// What a document the search index filed is: the [`NodeDigest`] of its
/// nodes as drawn, and the drawing's version. The keyword index and the
/// chunks each file a document under one, and cut it again when it moves.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IndexKey {
    /// [`NodeDigest::hex`] of its nodes.
    pub digest: String,
    /// The drawing: the [`text::INDEX_TEXT_VERSION`] it was drawn with.
    pub text_version: u32,
}

impl IndexKey {
    /// `digest`, drawn by this build.
    pub fn drawn_now(digest: impl Into<String>) -> Self {
        IndexKey {
            digest: digest.into(),
            text_version: text::INDEX_TEXT_VERSION,
        }
    }
}

/// The XOR of each of a document's nodes' marks, a mark being blake3 of
/// the node's uuid and its [`IndexNode::hash`]. The same nodes give the
/// same digest in any order, so the keyword index keeps it up to date one
/// node at a time ([`NodeDigest::toggle`]) and it still equals the digest
/// of the document drawn whole.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NodeDigest([u8; 32]);

impl NodeDigest {
    pub fn of<'a>(nodes: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        let mut digest = Self::default();
        for (uuid, hash) in nodes {
            digest.toggle(uuid, hash);
        }
        digest
    }

    /// Adds the node, or takes it out again where it is in.
    pub fn toggle(&mut self, uuid: &str, hash: &str) {
        let mut mark = blake3::Hasher::new();
        mark.update(&(uuid.len() as u64).to_le_bytes());
        mark.update(uuid.as_bytes());
        mark.update(hash.as_bytes());
        for (d, m) in self.0.iter_mut().zip(mark.finalize().as_bytes()) {
            *d ^= m;
        }
    }

    pub fn hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The digest `hex` spells; `None` where it spells none.
    pub fn parse(hex: &str) -> Option<Self> {
        if hex.len() != 64 || !hex.is_ascii() {
            return None;
        }
        let mut out = [0u8; 32];
        for (i, b) in out.iter_mut().enumerate() {
            *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?;
        }
        Some(Self(out))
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
    /// What it is filed under: the digest of its nodes and this build's
    /// drawing ([`IndexDoc::drawn`]).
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
}

impl IndexNode<'_> {
    /// blake3 of everything its keyword rows and its chunks' prompts are
    /// made from, as hex: its sections, where it sits in its document, the
    /// document's title and head, and the drawing. Equal hashes, equal
    /// rows and prompts.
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
        // Only a head is dropped for being crowded (`chunk::chunks`), so a
        // document with none is cut the same either way, and a message
        // that makes it crowded moves no other node's hash.
        let crowded = self.frame.crowded && self.frame.head.is_some();
        field(&[u8::from(self.frame.opens), u8::from(crowded)]);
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

/// Whether `section` may start a node of its document: an item with a
/// uuid of its own and words to cut. The first that names a uuid does
/// ([`IndexDoc::nodes`]).
pub fn starts_node(section: &IndexSection, document_uuid: &str) -> bool {
    section.lead.is_some()
        && !section.text.trim().is_empty()
        && section.uuid.as_deref().is_some_and(|u| u != document_uuid)
}

impl IndexDoc {
    /// The document drawn as `sections`, filed under the digest of its
    /// nodes.
    pub fn drawn(
        source_id: String,
        document_uuid: String,
        title: String,
        head: Option<String>,
        sections: Vec<IndexSection>,
    ) -> Self {
        let mut doc = IndexDoc {
            source_id,
            document_uuid,
            key: IndexKey::default(),
            title,
            head,
            sections,
        };
        let digest = NodeDigest::of(
            doc.nodes()
                .iter()
                .map(|n| (n.uuid, n.hash()))
                .collect::<Vec<_>>()
                .iter()
                .map(|(u, h)| (*u, h.as_str())),
        );
        doc.key = IndexKey::drawn_now(digest.hex());
        doc
    }

    /// [`text::frame`] of it.
    pub fn frame(&self) -> String {
        text::frame(
            &self.title,
            self.head.as_deref(),
            self.sections.first().is_some_and(|s| s.lead.is_some()),
        )
    }

    /// Whether its pieces are messages (items drawn with an envelope),
    /// rather than the parts of one page.
    pub fn is_conversation(&self) -> bool {
        self.sections.iter().any(|s| s.lead.is_some())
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
        let starts_node = |s: &IndexSection| starts_node(s, &self.document_uuid);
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
            head: self.head.as_deref(),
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

/// Some of a document's nodes drawn again around what changed in it, and
/// the nodes it no longer has: the rest are as the index holds them. Only
/// for a document of messages with no head ([`text::frame`]), whose nodes
/// are cut the same wherever they sit.
#[derive(Debug, Clone)]
pub struct IndexNodes {
    pub source_id: String,
    pub document_uuid: String,
    pub title: String,
    pub nodes: Vec<DrawnNode>,
    /// The uuids of nodes the index may hold that the document no longer
    /// has.
    pub gone: Vec<String>,
}

/// One node of [`IndexNodes`].
#[derive(Debug, Clone)]
pub struct DrawnNode {
    pub uuid: String,
    pub sections: Vec<IndexSection>,
    /// It opens the document, so its first section carries the title.
    pub opens: bool,
}

impl IndexNodes {
    /// Its nodes as [`IndexDoc::nodes`] gives them.
    pub fn nodes(&self) -> Vec<IndexNode<'_>> {
        self.nodes
            .iter()
            .map(|n| IndexNode {
                uuid: &n.uuid,
                sections: &n.sections,
                frame: chunk::Frame {
                    title: &self.title,
                    head: None,
                    opens: n.opens,
                    crowded: false,
                },
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chunk::{four_bytes_a_token, Frame};

    fn section(uuid: Option<&str>, text: &str, lead: Option<&str>) -> IndexSection {
        IndexSection {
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
            head: head.map(str::to_string),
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
                Frame::whole(&doc.title, doc.head.as_deref()),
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
