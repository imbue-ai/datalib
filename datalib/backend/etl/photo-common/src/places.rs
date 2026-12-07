//! The containers of a photo library as places: the library at the top,
//! the sections it lists photos under (Folders, Keywords, People, Albums),
//! and each folder, keyword, person and album, under the one above it.
//! Every container is a place, so a node's lineage is its parent's place
//! and nothing read together. Each source mints its containers' uuids and
//! kinds; this keeps each once and says where its children sit.

use std::collections::BTreeMap;

use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::kinds::Kind;

/// The containers put so far, each once, by uuid.
#[derive(Default)]
pub struct Places(BTreeMap<String, DataNodeRow>);

impl Places {
    /// `node` under `at`, kept if it is new; where its children sit.
    pub fn put(&mut self, node: DataNodeRow, at: &Lineage) -> Lineage {
        let node = node.under(at);
        let below = at.below(&node);
        self.0.entry(node.uuid.clone()).or_insert(node);
        below
    }

    /// Each node of `chain` under the one before it, the first under
    /// `at`; where the last one's children sit.
    pub fn chain(&mut self, at: Lineage, chain: impl IntoIterator<Item = DataNodeRow>) -> Lineage {
        chain.into_iter().fold(at, |at, node| self.put(node, &at))
    }

    pub fn get_mut(&mut self, uuid: &str) -> Option<&mut DataNodeRow> {
        self.0.get_mut(uuid)
    }

    pub fn into_nodes(self) -> Vec<DataNodeRow> {
        self.0.into_values().collect()
    }
}

/// A container: a place of `kind`, named, owning nothing.
pub fn place(uuid: String, source_id: &str, kind: Kind, name: Option<String>) -> DataNodeRow {
    DataNodeRow::new("", uuid, source_id, kind)
        .named(name)
        .place()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHELF: Kind = Kind::new("Test Shelf");

    /// A container reached twice, once from each of two photos, is kept
    /// once, where it was first put; a chain hangs each node under the one
    /// before it.
    #[test]
    fn a_container_is_kept_once_and_a_chain_nests() {
        let mut places = Places::default();
        let top = places.put(
            place("lib".into(), "s", SHELF, Some("Library".into())),
            &Lineage::top(),
        );
        let chain = |places: &mut Places| {
            places.chain(
                top.clone(),
                [
                    place("a".into(), "s", SHELF, Some("Trips".into())),
                    place("b".into(), "s", SHELF, Some("Risa".into())),
                ],
            )
        };
        let first = chain(&mut places);
        let second = chain(&mut places);
        assert_eq!(first.parent_uuid, second.parent_uuid);
        assert_eq!(first.parent_uuid.as_deref(), Some("b"));
        let nodes = places.into_nodes();
        assert_eq!(nodes.len(), 3);
        let parent = |uuid: &str| {
            nodes
                .iter()
                .find(|n| n.uuid == uuid)
                .unwrap()
                .parent_uuid
                .clone()
        };
        assert_eq!(parent("b").as_deref(), Some("a"));
        assert_eq!(parent("a").as_deref(), Some("lib"));
        assert!(nodes.iter().all(|n| n.is_place && !n.read_together));
    }
}
