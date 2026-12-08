//! What a render emitted and has not written yet: its documents gathered
//! into a page, so the render store writes them in a few statements a
//! table ([`IndexedMarkdownStore::put_documents`]) rather than a few a
//! document.
//!
//! The page has to be written before any other write that touches what a
//! document's write touches, so the store ends as if each document had
//! been written when it was emitted: a node, a document's own problems,
//! and the seal of a checkpoint, which must never publish part of a page.
//! A render unit's inputs (`render_inputs`) are the one write that may go
//! to the store while documents wait here: no document write reads or
//! writes that table.

use anyhow::{Context, Result};

use crate::grid_index::RenderedDocument;
use crate::indexed_markdown::IndexedMarkdownStore;
use crate::processor::Emitted;

/// Documents a page holds before it is written: the grid index's page.
pub const PAGE_DOCUMENTS: usize = 500;
/// Grid rows a page holds before it is written, so a page of long
/// conversations holds fewer of them in memory.
pub const PAGE_ROWS: usize = 20_000;

#[derive(Default)]
pub struct EmittedPage {
    documents: Vec<RenderedDocument>,
    rows: usize,
}

impl EmittedPage {
    /// Takes `out`: a document into the page, written once the page is
    /// full; a node at once, after the documents emitted before it.
    pub fn push(&mut self, store: &IndexedMarkdownStore, out: Emitted) -> Result<()> {
        match out {
            Emitted::Document(md) => {
                self.rows += md.rows.len();
                self.documents.push(md);
                if self.documents.len() >= PAGE_DOCUMENTS || self.rows >= PAGE_ROWS {
                    self.write(store)?;
                }
                Ok(())
            }
            Emitted::Node(node) => {
                self.write(store)?;
                store
                    .put_nodes(std::slice::from_ref(&node))
                    .with_context(|| format!("store node {}", node.uuid()))
            }
        }
    }

    /// Writes every document the page holds, and empties it.
    pub fn write(&mut self, store: &IndexedMarkdownStore) -> Result<()> {
        if self.documents.is_empty() {
            return Ok(());
        }
        store.put_documents(&self.documents).with_context(|| {
            format!(
                "store a page of {} document(s), the first {}",
                self.documents.len(),
                self.documents[0].document_uuid
            )
        })?;
        self.documents.clear();
        self.rows = 0;
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.documents.is_empty()
    }
}
