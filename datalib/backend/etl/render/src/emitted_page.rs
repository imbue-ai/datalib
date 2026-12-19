//! What a render emitted and has not written yet: its documents and nodes
//! gathered into a page, so the render store writes them in a few
//! statements a table ([`IndexedMarkdownStore::put_nodes`]) rather than a
//! few a node.
//!
//! The page has to be written before any other write that touches what a
//! document's write touches, so the store ends as if each had been written
//! when it was emitted: a document's own problems, and the seal of a
//! checkpoint, which must never publish part of a page. A render unit's
//! inputs (`render_inputs`) may go to the store while the page waits: no
//! document or node write reads or writes that table.

use anyhow::{Context, Result};

use crate::indexed_markdown::IndexedMarkdownStore;
use crate::processor::Emitted;

/// What a page holds before it is written: the grid index's page.
pub const PAGE_EMITTED: usize = 500;
/// Nodes a page holds before it is written, so a page of long
/// conversations holds fewer of them in memory.
pub const PAGE_ROWS: usize = 20_000;

#[derive(Default)]
pub struct EmittedPage {
    emitted: Vec<Emitted>,
    rows: usize,
}

impl EmittedPage {
    /// Takes `out` into the page, and writes the page once it is full.
    pub fn push(&mut self, store: &IndexedMarkdownStore, out: Emitted) -> Result<()> {
        self.rows += match &out {
            Emitted::Document(md) => md.rows.len(),
            Emitted::Node(_) => 1,
            Emitted::Update(u) => u.document.rows.len() + u.gone.len(),
        };
        self.emitted.push(out);
        if self.emitted.len() >= PAGE_EMITTED || self.rows >= PAGE_ROWS {
            self.write(store)?;
        }
        Ok(())
    }

    /// Writes everything the page holds, and empties it.
    pub fn write(&mut self, store: &IndexedMarkdownStore) -> Result<()> {
        if self.emitted.is_empty() {
            return Ok(());
        }
        store.put_nodes(&self.emitted).with_context(|| {
            format!(
                "store a page of {} emitted, the first {}",
                self.emitted.len(),
                self.emitted[0].owner()
            )
        })?;
        self.emitted.clear();
        self.rows = 0;
        Ok(())
    }
}
