//! What a source's cards call the people its records name by handle alone.
//! A record keeps the handle, so a name that changes is one card written
//! again; the name is put beside it here, as a page, a quote or, where a
//! library asks for it, the search index is read.

use std::collections::BTreeSet;

use anyhow::{Context, Result};
use datalib_handle::Handle;
use datalib_schema::sections::TextForm;
use datalib_search_index::Names;
use datalib_sql::{sql, Sql};
use sqlx::sqlite::SqlitePool;

use crate::blocks::{self, Block, Inline};

/// A lookup index of the store's (`indexed_markdown::lookup_indexes`).
pub(crate) const CARDS_BY_KEY_INDEX: &str =
    "CREATE INDEX IF NOT EXISTS contact_records_by_key ON contact_records (contact_key)";

/// A source that names people by handle alone keys each person's card by
/// that handle (`NormalizedContact::key`).
const NAMES_ON_CARDS: Sql = sql!(
    "etl.render.store.read_names_on_cards",
    "SELECT contact_key, name FROM contact_records INDEXED BY contact_records_by_key \
     WHERE contact_key IN (SELECT value FROM json_each(?)) AND name IS NOT NULL"
);

const ALL_NAMES_ON_CARDS: Sql = sql!(
    "etl.render.store.list_names_on_cards",
    "SELECT contact_key, name FROM contact_records WHERE name IS NOT NULL \
     ORDER BY contact_key, name DESC"
);

/// The names on the cards of `handles`.
pub(crate) async fn on_cards(pool: &SqlitePool, handles: &BTreeSet<String>) -> Result<Names> {
    if handles.is_empty() {
        return Ok(Names::default());
    }
    let rows: Vec<(String, String)> = NAMES_ON_CARDS
        .query_as()
        .bind(serde_json::to_string(handles)?)
        .fetch_all(pool)
        .await
        .context("read the names on people's cards")?;
    Ok(rows.into_iter().collect())
}

/// The name on every card kept under a handle.
pub(crate) async fn all(pool: &SqlitePool) -> Result<Names> {
    let rows: Vec<(String, String)> = ALL_NAMES_ON_CARDS
        .query_as()
        .fetch_all(pool)
        .await
        .context("list the names on people's cards")?;
    let by_handle = rows
        .into_iter()
        .filter(|(key, _)| Handle::parse(key).is_some());
    Ok(by_handle.collect())
}

/// What to call `handle` where something has to be read: with no name, its
/// own value, which is all anyone knows of them.
pub(crate) fn call(names: &Names, handle: &Handle) -> String {
    let name = names.get(handle.as_str()).cloned();
    name.unwrap_or_else(|| handle.value().to_string())
}

/// Everyone some rows and pieces name by handle alone.
pub(crate) struct Unnamed<'a> {
    /// The name to fill, and whose.
    authors: Vec<(&'a mut Option<String>, &'a str)>,
    /// A piece's stored text, and the blocks it holds.
    texts: Vec<(&'a mut String, Vec<Block>)>,
    handles: BTreeSet<String>,
}

impl<'a> Unnamed<'a> {
    /// `authors` are names, each with its handle; `said` is each piece's
    /// `text_form` and `text`, as the store keeps them.
    pub(crate) fn among(
        authors: impl IntoIterator<Item = (&'a mut Option<String>, Option<&'a str>)>,
        said: impl IntoIterator<Item = (&'a str, &'a mut String)>,
    ) -> Result<Self> {
        let authors: Vec<(&mut Option<String>, &str)> = authors
            .into_iter()
            .filter(|(name, _)| name.is_none())
            .filter_map(|(name, handle)| Some((name, handle?)))
            .collect();
        let mut handles: BTreeSet<String> = authors.iter().map(|(_, h)| h.to_string()).collect();
        let mut texts = Vec::new();
        for (form, text) in said {
            // Only blocks hold a chip with no name; an event names its people.
            if TextForm::parse(form) != Some(TextForm::Blocks) {
                continue;
            }
            let mut says = blocks::read(form, text, None)?;
            let mut unnamed = false;
            each_chip(&mut says, &mut |shown, handle| {
                if shown.is_none() {
                    handles.insert(handle.to_string());
                    unnamed = true;
                }
            });
            if unnamed {
                texts.push((text, says));
            }
        }
        Ok(Unnamed {
            authors,
            texts,
            handles,
        })
    }

    pub(crate) fn handles(&self) -> &BTreeSet<String> {
        &self.handles
    }

    /// Gives each the name `names` has for them. One it has none for stays
    /// without.
    pub(crate) fn name(self, names: &Names) -> Result<()> {
        for (name, handle) in self.authors {
            *name = names.get(handle).cloned();
        }
        for (text, mut says) in self.texts {
            each_chip(&mut says, &mut |shown, handle| {
                if shown.is_none() {
                    *shown = names.get(handle).cloned();
                }
            });
            *text = serde_json::to_string(&says)?;
        }
        Ok(())
    }
}

fn each_chip(says: &mut [Block], f: &mut impl FnMut(&mut Option<String>, &str)) {
    for block in says {
        match block {
            Block::Heading(_, runs) | Block::Para(runs) | Block::Line { text: runs, .. } => {
                each_chip_of(runs, f);
            }
            Block::List { items, .. } => items.iter_mut().for_each(|item| each_chip(item, f)),
            Block::Table(rows) => {
                for cell in rows.iter_mut().flatten() {
                    each_chip_of(cell, f);
                }
            }
            Block::Quote(inside)
            | Block::Element { blocks: inside, .. }
            | Block::Marked { draws: inside, .. } => each_chip(inside, f),
            Block::Plain(_) | Block::Markdown(_) | Block::Rule | Block::Code { .. } => {}
        }
    }
}

fn each_chip_of(runs: &mut [Inline], f: &mut impl FnMut(&mut Option<String>, &str)) {
    for run in runs {
        match run {
            Inline::Chip { shown, handle } => f(shown, handle),
            Inline::Strong(inside)
            | Inline::Em(inside)
            | Inline::Link { text: inside, .. }
            | Inline::Element { text: inside, .. } => each_chip_of(inside, f),
            Inline::Text(_)
            | Inline::Name(_)
            | Inline::Code(_)
            | Inline::Entity { .. }
            | Inline::Time(_)
            | Inline::Image { .. }
            | Inline::Emoji { .. }
            | Inline::Break => {}
        }
    }
}
