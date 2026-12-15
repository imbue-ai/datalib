//! A stored card, vCard or Google's, → datalib_nodes + rendered markdown.

pub mod google;
pub mod parse;
// `render/render.rs` inside `render/` is the layout every provider's
// render crate shares, not an accident: the directory is the render
// stage, and the file is the rendering step within it, beside
// `parse.rs`. Allowed here rather than repo-wide so a module named like
// its parent anywhere else still fails clippy's `module_inception`.
pub mod ids;
#[allow(clippy::module_inception)]
pub mod render;

use datalib_etl_render::processor::NodeName;

/// What a raw record is on the render side: a card of Google's, then the
/// address book its key begins with. A book's id and a card's address may
/// each hold a `#`, so each place the key could be cut is tried.
pub fn nodes_of_record(source_id: &str, table: &str, id: &str) -> Vec<NodeName> {
    if table == "addressbooks" {
        return vec![ids::addressbook(source_id, id).into()];
    }
    let card = google::document_of(source_id, table, id).map(NodeName::Uuid);
    let books = id
        .match_indices('#')
        .map(|(at, _)| ids::addressbook(source_id, &id[..at]).into());
    card.into_iter().chain(books).collect()
}
