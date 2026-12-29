//! Sorts a source's raw rows into nodes, and keeps them right as the raw
//! rows change. A [`Source`] lists its tables and its [`Function`]s, each a
//! pure function from one unit and what it asks a [`Reader`] for to what
//! that unit owns; a [`Run`] decides which units to build. Why that is
//! enough to be correct is in README.md.

mod cursor;
mod emitted;
mod reader;
mod run;
mod store;
mod table;

pub use cursor::{raw_shapes, Cursor};
pub use reader::{rows_by, rows_of, values_of, Known, Reader};
pub use run::{Batch, Limits, Observer, Report, Run};
pub use store::{changed_rows, shape_hash};
pub use table::{blob, json, text, value, worked_out, Column, Row, Table};

use async_trait::async_trait;
pub use datalib_etl_render::node_parts::NodeParts;
use datalib_etl_render::problem::NodeName;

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

    /// The table whose rows they are.
    pub(crate) fn row(self) -> Option<&'static Table> {
        match self {
            Units::Rows(table) => Some(table),
            Units::Values(..) | Units::One(_) => None,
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

/// The most places the units of one function come from: a source of many
/// kinds of record that go the same way, as a Google Takeout is, has a table
/// for each.
const MOST_PLACES: usize = 12;

/// One step of sorting a source: what it is run once for, and the table it
/// alone writes, for the functions after it to read.
#[derive(Debug, Clone, Copy)]
pub struct Function {
    /// One word: what a unit owns is stored under this and the unit.
    pub name: &'static str,
    units: [Option<Units>; MOST_PLACES],
    writes: Option<&'static Table>,
}

impl Function {
    pub const fn new(name: &'static str, units: Units) -> Self {
        let none = Function {
            name,
            units: [None; MOST_PLACES],
            writes: None,
        };
        none.and(units)
    }

    /// Run once for each of these too.
    pub const fn and(mut self, units: Units) -> Self {
        let mut at = 0;
        while self.units[at].is_some() {
            at += 1;
            assert!(at < MOST_PLACES, "units from too many places");
        }
        self.units[at] = Some(units);
        self
    }

    pub const fn writes(self, table: &'static Table) -> Self {
        Function {
            writes: Some(table),
            ..self
        }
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
        self.writes.is_some_and(|t| t.name == table)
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
    /// Those of [`Source::raw`] a raw store may be without, such as a table
    /// only some versions of an app have: one that is not there is read as
    /// holding nothing. Any other missing is an error, unless all are, as in
    /// a store no download has filled yet; so is a column that is not
    /// [`Column::optional`].
    fn optional(&self) -> Vec<&'static Table> {
        Vec::new()
    }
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
