//! Sorts a source's raw rows into nodes and documents, and keeps them
//! right as the raw rows change. A source gives an ordered list of
//! [`Organize`] functions, each a pure function from one unit and what it
//! asks a [`Reader`] for to what that unit owns; [`run`] decides which
//! units to build. Why that is enough to be correct is in README.md.

mod documents;
mod nodes;
mod reader;
mod run;
mod store;
mod table;

pub use nodes::{Filing, Node, FILINGS, NODES};
pub use reader::{Ends, Known, Reader};
pub use run::{bring_up_to_date, run, run_changed, Batch, Limits, Observer, Organized, Report};
pub use table::{int, json, text, Column, Row, Table};

use async_trait::async_trait;
use datalib_etl_render::processor::{Emitted, NodeName};

/// Where the units of a function come from. A unit is there for as long
/// as one of these names it: it is built when a row that names it changes,
/// so those rows are never recorded as reads, and once none does, all it
/// wrote is deleted without asking `build`.
#[derive(Debug, Clone, Copy)]
pub enum Units {
    /// One for each row of a table, by its key.
    Rows(&'static Table),
    /// One for each distinct value of a table's column.
    Values(&'static Table, &'static str),
    /// This one, always: for a node there is one of.
    One(&'static str),
}

/// What a unit owns.
#[derive(Default)]
pub struct Output {
    pub rows: Vec<Row>,
    pub emitted: Vec<Emitted>,
}

impl Output {
    pub fn rows(rows: impl IntoIterator<Item = Row>) -> Self {
        Output {
            rows: rows.into_iter().collect(),
            ..Output::default()
        }
    }

    pub fn emitted<E: Into<Emitted>>(emitted: impl IntoIterator<Item = E>) -> Self {
        Output {
            emitted: emitted.into_iter().map(Into::into).collect(),
            ..Output::default()
        }
    }
}

/// One step of sorting a source: from a unit to what it owns.
///
/// `build` must be a function of the unit, `Source::params` and what it
/// awaits from the reader, and of nothing else: no clock, file, network
/// or random number. It may await only the reader.
#[async_trait]
pub trait Organize: Send + Sync {
    /// One word: what a unit owns is stored under this and the unit.
    fn name(&self) -> &'static str;
    /// Bump when `build` would answer differently for the same rows: every
    /// unit is built again, and what the old version alone wrote goes.
    fn version(&self) -> u32;
    fn units(&self) -> Vec<Units>;
    /// The tables this function alone writes, for the functions after it
    /// to read.
    fn helpers(&self) -> Vec<&'static Table> {
        Vec::new()
    }
    /// Units built together at first, before what they read is known.
    fn at_once(&self) -> usize {
        1_000
    }
    async fn build(&self, unit: &str, read: &Reader) -> anyhow::Result<Output>;
}

/// The nodes a raw record `(table, id)` belongs to, nearest first: where a
/// problem the download had with it is filed.
pub type NodesOfRecord = Box<dyn Fn(&str, &str) -> Vec<NodeName> + Send + Sync>;

/// Everything that sorts one source.
pub struct Source {
    pub source_id: String,
    /// Every raw table any of them reads.
    pub raw: Vec<&'static Table>,
    /// In order: one may read the helper tables of those before it.
    pub functions: Vec<Box<dyn Organize>>,
    /// Tables any of them may write.
    pub shared: Vec<&'static Table>,
    /// The settings `build` depends on, as text: when it moves, every unit
    /// of every function is built again.
    pub params: String,
    pub nodes_of_record: NodesOfRecord,
}

impl Source {
    /// One with no functions yet.
    pub fn of(source_id: &str) -> Self {
        Source {
            source_id: source_id.to_string(),
            raw: Vec::new(),
            functions: Vec::new(),
            shared: Vec::new(),
            params: String::new(),
            nodes_of_record: Box::new(|_, _| Vec::new()),
        }
    }
}

#[cfg(test)]
mod document_tests;
#[cfg(test)]
mod tests;
