//! The tables a function reads and writes, declared once: the columns a
//! row is read with are the columns a change is looked for in, so a
//! function cannot be handed a field whose changes nobody follows.

use anyhow::{Context, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Holds {
    Text,
    Integer,
    Json,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Column {
    pub(crate) name: &'static str,
    pub(crate) holds: Holds,
    pub(crate) indexed: bool,
}

impl Column {
    const fn new(name: &'static str, holds: Holds) -> Self {
        Column {
            name,
            holds,
            indexed: false,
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
}

pub const fn text(name: &'static str) -> Column {
    Column::new(name, Holds::Text)
}

pub const fn int(name: &'static str) -> Column {
    Column::new(name, Holds::Integer)
}

pub const fn json(name: &'static str) -> Column {
    Column::new(name, Holds::Json)
}

/// A table, the column that names its rows, and the other columns this
/// source uses. A raw column left out is one it does not depend on.
#[derive(Debug)]
pub struct Table {
    pub name: &'static str,
    pub key: &'static str,
    pub columns: &'static [Column],
}

impl Table {
    pub(crate) fn position(&self, column: &str) -> Option<usize> {
        self.columns.iter().position(|c| c.name == column)
    }

    /// A row of this table to write, every column null.
    pub fn row(&'static self, key: impl Into<String>) -> Row {
        Row {
            table: self,
            key: key.into(),
            values: vec![None; self.columns.len()],
        }
    }
}

/// One row, every value as text. A column its table does not declare is a
/// mistake in the function that names it, and panics.
#[derive(Debug, Clone)]
pub struct Row {
    pub(crate) table: &'static Table,
    pub(crate) key: String,
    pub(crate) values: Vec<Option<String>>,
}

impl Row {
    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn is_of(&self, table: &Table) -> bool {
        self.table.name == table.name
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
        self.values[self.at(column)].as_deref()
    }

    pub fn json(&self, column: &str) -> Result<Option<serde_json::Value>> {
        self.get(column)
            .map(serde_json::from_str)
            .transpose()
            .with_context(|| format!("{}.{column} of {}", self.table.name, self.key))
    }

    pub fn set(mut self, column: &str, value: impl Into<Option<String>>) -> Self {
        let at = self.at(column);
        self.values[at] = value.into();
        self
    }

    /// The value a unit or a read can name the row by.
    pub(crate) fn by(&self, column: &str) -> Option<&str> {
        if column == self.table.key {
            Some(&self.key)
        } else {
            self.get(column)
        }
    }

    pub(crate) fn bytes(&self) -> usize {
        self.key.len() + self.values.iter().flatten().map(String::len).sum::<usize>()
    }
}
