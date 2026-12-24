//! Sorts a source's raw rows into nodes, and keeps them right as the raw
//! rows change. A [`Source`] lists its tables and its [`Function`]s, each a
//! pure function from one unit and what it asks a [`Reader`] for to what
//! that unit owns; a [`Run`] decides which units to build. Why that is
//! enough to be correct is in README.md.

mod emitted;
mod reader;
mod run;
mod store;
mod table;

pub use reader::{Known, Reader};
pub use run::{Batch, Limits, Observer, Report, Run};
pub use store::shape_hash;
pub use table::{json, text, Column, Row, Table};

use async_trait::async_trait;
pub use datalib_etl_render::node_parts::NodeParts;
use datalib_etl_render::processor::NodeName;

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

impl Units {
    /// The rows that name them, and the column they do it by.
    pub(crate) fn named_by(self) -> Option<(&'static Table, &'static str)> {
        match self {
            Units::Rows(table) => Some((table, table.key)),
            Units::Values(table, column) => Some((table, column)),
            Units::One(_) => None,
        }
    }
}

/// What a unit owns: rows of the function's own table, and nodes, each
/// whole in itself. There is no way to hand over a document with what is in
/// it: a chat is one node, made knowing nothing of its messages but what
/// they add up to ([`Reader::adds_up`]).
#[derive(Default)]
pub struct Output {
    pub rows: Vec<Row>,
    pub nodes: Vec<NodeParts>,
}

impl Output {
    pub fn rows(rows: impl IntoIterator<Item = Row>) -> Self {
        Output {
            rows: rows.into_iter().collect(),
            ..Output::default()
        }
    }

    pub fn nodes(nodes: impl IntoIterator<Item = NodeParts>) -> Self {
        Output {
            nodes: nodes.into_iter().collect(),
            ..Output::default()
        }
    }
}

/// One step of sorting a source: what it is run once for, and the table it
/// alone writes, for the functions after it to read.
#[derive(Debug, Clone, Copy)]
pub struct Function {
    /// One word: what a unit owns is stored under this and the unit.
    pub name: &'static str,
    units: [Option<Units>; 3],
    writes: Option<Helper>,
}

/// A table a function writes, and what it (`*`) and each of its columns
/// hold, for whoever has the store and not the code.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Helper {
    pub table: &'static Table,
    pub says: &'static [(&'static str, &'static str)],
}

impl Function {
    pub const fn new(name: &'static str, units: Units) -> Self {
        Function {
            name,
            units: [Some(units), None, None],
            writes: None,
        }
    }

    /// Run once for each of these too.
    pub const fn and(self, units: Units) -> Self {
        let units = match self.units {
            [a, None, _] => [a, Some(units), None],
            [a, b, None] => [a, b, Some(units)],
            _ => panic!("a function's units come from three places at most"),
        };
        Function { units, ..self }
    }

    /// `says` is what the table (`*`), its key, its `unit` and each of its
    /// columns hold, in that order.
    pub const fn writes(
        self,
        table: &'static Table,
        says: &'static [(&'static str, &'static str)],
    ) -> Self {
        Function {
            writes: Some(Helper { table, says }),
            ..self
        }
    }

    pub(crate) fn helper(&self) -> Option<&'static Table> {
        self.writes.map(|h| h.table)
    }

    pub(crate) fn units(&self) -> impl Iterator<Item = Units> {
        self.units.into_iter().flatten()
    }

    /// Whether a row of `table` names a unit by its `column`.
    pub(crate) fn is_named_by(&self, table: &str, column: &str) -> bool {
        let mut by = self.units().filter_map(Units::named_by);
        by.any(|(t, c)| t.name == table && c == column)
    }

    pub(crate) fn writes_to(&self, table: &str) -> bool {
        self.helper().is_some_and(|t| t.name == table)
    }
}

/// Everything that sorts one source.
#[async_trait]
pub trait Source: Send + Sync {
    fn id(&self) -> &str;
    /// Bump when `build` would answer differently for the same rows: every
    /// unit is built again, and what the old version alone wrote goes.
    fn version(&self) -> u32;
    /// The settings `build` depends on: when they move, every unit is built
    /// again.
    fn params(&self) -> String {
        String::new()
    }
    /// Every raw table a function reads.
    fn raw(&self) -> Vec<&'static Table>;
    /// In order: one may read the tables of those before it.
    fn functions(&self) -> &'static [Function];
    /// What `unit` of the function `name` owns. A function of the unit, the
    /// settings and what it awaits from the reader, and of nothing else: no
    /// clock, file, network or random number. It may await only the reader.
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> anyhow::Result<Output>;
    /// The nodes a raw record belongs to, nearest first: where a problem
    /// the download had with it is filed.
    fn nodes_of_record(&self, _table: &str, _record: &str) -> Vec<NodeName> {
        Vec::new()
    }
}
