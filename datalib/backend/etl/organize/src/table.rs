//! The tables a function reads and writes, declared once: the columns a
//! row is read with are the columns a change is looked for in, so a
//! function cannot be handed a field whose changes nobody follows.

use std::collections::BTreeSet;
use std::str::FromStr;
use std::sync::Arc;

use anyhow::{Context, Result};
use datalib_etl::doltlite_raw::quote_ident;
use datalib_etl::raw_index::{self, RawIndex};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Holds {
    Text,
    Json,
    /// Bytes, as text in hex.
    Blob,
    /// What SQL over the row's columns comes to, as a [`RawIndex`] writes
    /// it, and the index that is on it.
    Value(&'static str, Option<&'static str>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Column {
    pub(crate) name: &'static str,
    pub(crate) holds: Holds,
    pub(crate) indexed: bool,
    pub(crate) optional: bool,
}

impl Column {
    const fn new(name: &'static str, holds: Holds) -> Self {
        Column {
            name,
            holds,
            indexed: false,
            optional: false,
        }
    }

    /// Of a table this crate writes: give it an index, so it can be
    /// listed by. A raw table's indexes are its own.
    pub const fn indexed(self) -> Self {
        Column {
            indexed: true,
            ..self
        }
    }

    /// Of a raw table: one some stores lack, such as one a later version of
    /// an app added. It is null where it is not there.
    pub const fn optional(self) -> Self {
        Column {
            optional: true,
            ..self
        }
    }

    /// The raw columns it is read from.
    pub(crate) fn raw(&self) -> Vec<&'static str> {
        match self.holds {
            Holds::Value(value, _) => raw_index::columns(value).collect(),
            Holds::Text | Holds::Json | Holds::Blob => vec![self.name],
        }
    }
}

pub const fn text(name: &'static str) -> Column {
    Column::new(name, Holds::Text)
}

pub const fn json(name: &'static str) -> Column {
    Column::new(name, Holds::Json)
}

/// Of a raw table: read with [`Row::bytes`].
pub const fn blob(name: &'static str) -> Column {
    Column::new(name, Holds::Blob)
}

/// Of a raw table: what `index` is on, and called what it is, so that rows
/// can be listed by it. The raw store's own schema says what that name means.
pub const fn value(index: &'static RawIndex) -> Column {
    Column::new(index.name, Holds::Value(index.on, Some(index.name)))
}

/// Of a raw table: what `value`, written as a [`RawIndex`]'s `on`, comes to.
/// With no index, rows cannot be listed by it.
pub const fn worked_out(name: &'static str, value: &'static str) -> Column {
    Column::new(name, Holds::Value(value, None))
}

/// A table, the column that names its rows, and the other columns this
/// source uses. A raw column left out is one it does not depend on.
///
/// The key of a table this crate writes names one row. A raw table that is
/// itself keyed by several columns, as a join table is, is declared with the
/// one it is read by, which must lead its primary key or an index: a key
/// then names several rows, and [`Reader::list`](crate::Reader::list) gives
/// them all.
#[derive(Debug)]
pub struct Table {
    pub name: &'static str,
    pub key: &'static str,
    pub columns: &'static [Column],
}

impl Table {
    /// A table keyed by its `id` column.
    pub const fn by_id(name: &'static str, columns: &'static [Column]) -> Self {
        let key = "id";
        Table { name, key, columns }
    }

    pub(crate) fn position(&self, column: &str) -> Option<usize> {
        self.columns.iter().position(|c| c.name == column)
    }

    /// The SQL of a column that is a value worked out from others, and its
    /// index.
    pub(crate) fn value(&self, column: &str) -> Option<(&'static str, Option<&'static str>)> {
        match self.columns[self.position(column)?].holds {
            Holds::Value(value, index) => Some((value, index)),
            Holds::Text | Holds::Json | Holds::Blob => None,
        }
    }

    /// The SQL of `column`, in a table that has this one's columns behind
    /// `prefix`.
    pub(crate) fn sql(&self, column: &str, prefix: &str) -> String {
        match self.value(column) {
            Some((value, _)) => format!("({})", raw_index::sql(value, prefix)),
            None => quote_ident(&format!("{prefix}{column}")),
        }
    }

    /// A row of this table to write, every column null.
    pub fn row(&'static self, key: impl Into<String>) -> Row {
        Row::new(self, key.into(), vec![None; self.columns.len()])
    }
}

/// One row, every value as text. A column its table does not declare is a
/// mistake in the function that names it, and panics.
#[derive(Debug, Clone)]
pub struct Row {
    pub(crate) table: &'static Table,
    /// Shared by every unit that reads the row, so a clone costs nothing.
    pub(crate) held: Arc<Held>,
}

/// In the order rows are listed in: by key, then by what they hold.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Held {
    key: String,
    pub values: Vec<Option<Box<str>>>,
}

impl Row {
    pub(crate) fn new(table: &'static Table, key: String, values: Vec<Option<Box<str>>>) -> Self {
        let held = Arc::new(Held { key, values });
        Row { table, held }
    }

    pub fn key(&self) -> &str {
        &self.held.key
    }

    fn at(&self, column: &str) -> usize {
        self.table.position(column).unwrap_or_else(|| {
            panic!(
                "{} declares no column {column:?}, so a change to it would go unseen",
                self.table.name
            )
        })
    }

    pub fn get(&self, column: &str) -> Option<&str> {
        self.held.values[self.at(column)].as_deref()
    }

    /// A column that holds a number.
    pub fn number<T: FromStr>(&self, column: &str) -> Result<Option<T>>
    where
        T::Err: std::error::Error + Send + Sync + 'static,
    {
        let value = self.get(column).map(str::parse).transpose();
        value.with_context(|| format!("{column} is no number"))
    }

    /// What a [`blob`] column holds.
    pub fn bytes(&self, column: &str) -> Option<Vec<u8>> {
        let hex = self.get(column)?;
        Some(hex::decode(hex).expect("what SQLite's hex() gives"))
    }

    pub fn set(mut self, column: &str, value: impl Into<Option<String>>) -> Self {
        let at = self.at(column);
        Arc::make_mut(&mut self.held).values[at] = value.into().map(String::into_boxed_str);
        self
    }

    /// The value a unit or a read can name the row by.
    pub fn by(&self, column: &str) -> Option<&str> {
        if column == self.table.key {
            Some(self.key())
        } else {
            self.get(column)
        }
    }

    pub(crate) fn size(&self) -> usize {
        self.key().len()
            + self
                .held
                .values
                .iter()
                .flatten()
                .map(|v| v.len())
                .sum::<usize>()
    }
}

/// What a source reads that this raw store is without: a table
/// ([`Source::optional`](crate::Source::optional)) or a column
/// ([`Column::optional`]).
#[derive(Debug, Default)]
pub struct Lacks {
    pub tables: BTreeSet<&'static str>,
    pub columns: BTreeSet<(&'static str, &'static str)>,
}

impl Lacks {
    /// Whether no row can be found by `column` of `table`.
    pub fn any(&self, table: &str, column: &str) -> bool {
        self.tables.contains(table) || self.column(table, column)
    }

    pub fn column(&self, table: &str, column: &str) -> bool {
        self.columns
            .iter()
            .any(|(t, c)| *t == table && *c == column)
    }
}
