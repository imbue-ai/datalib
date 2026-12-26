//! What the search index files a document's text under
//! (`node_renders.text_hash_blake3`): a digest of everything a render
//! store holds of the document, its rows, its pieces, its folds and the
//! heading drawn over it, combined so that order does not matter. Each
//! thing's digest is XORed in, so a write that replaces some of a
//! document's nodes takes their old digests out and puts their new ones in,
//! and ends with the key that writing the whole document gives.

use datalib_schema::datalib_nodes::{DatalibNode, DDL as DATALIB_NODES_DDL};
use datalib_schema::folds::{FoldRow, DDL as FOLDS_DDL};
use datalib_schema::sections::{SectionRow, DDL as SECTIONS_DDL};
use serde::Serialize;

/// The shape of the rows a key is a digest of. A key made of another shape
/// is not what these rows give, so it is worked out again from them.
static SHAPE: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    let tables = [DATALIB_NODES_DDL, SECTIONS_DDL, FOLDS_DDL];
    let ddl = tables.iter().flat_map(|t| t.iter()).map(|(_, ddl)| *ddl);
    datalib_store_meta::schema_hash(ddl)[..8].to_string()
});

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DocumentKey([u8; 32]);

/// What a digest is of, so a row and a piece that serialize alike differ.
#[derive(Clone, Copy)]
enum Part {
    Row,
    Section,
    Fold,
    Heading,
}

impl DocumentKey {
    /// `text` as [`DocumentKey::text`] wrote it; `None` for anything else,
    /// such as a key an earlier build wrote.
    pub fn parse(text: &str) -> Option<Self> {
        let (shape, hex) = text.split_once(':')?;
        let bytes = blake3::Hash::from_hex(hex).ok()?;
        if shape != *SHAPE {
            return None;
        }
        Some(Self(*bytes.as_bytes()))
    }

    pub fn text(&self) -> String {
        format!("{}:{}", *SHAPE, blake3::Hash::from_bytes(self.0).to_hex())
    }

    /// Puts `row` in, or takes it out when it is in.
    pub fn row(&mut self, row: &DatalibNode) {
        self.toggle(Part::Row, row);
    }

    pub fn section(&mut self, row: &SectionRow) {
        self.toggle(Part::Section, row);
    }

    pub fn fold(&mut self, row: &FoldRow) {
        self.toggle(Part::Fold, row);
    }

    pub fn heading(&mut self, heading: Option<&str>) {
        if let Some(heading) = heading {
            self.toggle(Part::Heading, &heading);
        }
    }

    /// Puts in all `moved` holds, or takes out what is in already.
    pub fn toggle_all(&mut self, moved: &DocumentKey) {
        for (k, d) in self.0.iter_mut().zip(moved.0) {
            *k ^= d;
        }
    }

    fn toggle(&mut self, part: Part, value: &impl Serialize) {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&[part as u8]);
        let bytes = serde_json::to_vec(value).expect("a stored row serializes");
        hasher.update(&bytes);
        self.toggle_all(&Self(*hasher.finalize().as_bytes()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn section(order_key: &str, text: &str) -> SectionRow {
        SectionRow {
            document_uuid: "d".into(),
            order_key: order_key.into(),
            uuid: Some(order_key.into()),
            text: text.into(),
            text_form: "plain".into(),
            ..SectionRow::default()
        }
    }

    #[test]
    fn the_key_of_the_same_pieces_in_any_order_is_the_same() {
        let (a, b) = (section("1", "Engage."), section("2", "Make it so."));
        let mut one = DocumentKey::default();
        one.section(&a);
        one.section(&b);
        let mut other = DocumentKey::default();
        other.section(&b);
        other.section(&a);
        assert_eq!(one, other);
        assert_ne!(one, DocumentKey::default());
    }

    /// What a write of part of a document does: the old piece out, the
    /// new one in, ending where writing the whole document again ends.
    #[test]
    fn replacing_a_piece_gives_the_key_of_the_document_written_whole() {
        let (a, b, b2) = (
            section("1", "Engage."),
            section("2", "Make it so."),
            section("2", "Belay that."),
        );
        let mut replaced = DocumentKey::default();
        replaced.section(&a);
        replaced.section(&b);
        replaced.section(&b);
        replaced.section(&b2);
        let mut whole = DocumentKey::default();
        whole.section(&a);
        whole.section(&b2);
        assert_eq!(replaced, whole);
        assert_eq!(DocumentKey::parse(&whole.text()), Some(whole));
    }

    #[test]
    fn a_heading_is_not_a_piece_that_says_the_same() {
        let mut heading = DocumentKey::default();
        heading.heading(Some("plain"));
        let mut piece = DocumentKey::default();
        piece.section(&section("1", "plain"));
        assert_ne!(heading, piece);
    }
}
