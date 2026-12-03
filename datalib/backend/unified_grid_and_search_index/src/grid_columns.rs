//! The search grid's columns, by the ids the grid names them with, and the
//! `grid_rows` column behind each (`crate::view`).

use datalib_schema::grid_rows::GridRowColumn;
use strum::{EnumString, IntoStaticStr, VariantArray};

use crate::sort::SortBy;
use crate::view::View;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EnumString, IntoStaticStr, VariantArray)]
#[strum(serialize_all = "snake_case")]
pub enum GridColumn {
    Score,
    SourceRef,
    Kind,
    ConversationName,
    SubjectRef,
    DocumentRef,
    Project,
    Channel,
    CreatedAt,
    ModifiedAt,
    TouchedAt,
    Snippet,
    Author,
    AuthorRef,
    ContactRef,
    Email,
    Phone,
    Account,
    OrgName,
    ByteSize,
    ItemCount,
    DiffStatus,
    DiffChangedColumns,
}

impl GridColumn {
    pub fn as_str(self) -> &'static str {
        self.into()
    }
}

impl View for GridColumn {
    type Column = GridRowColumn;

    fn parse(id: &str) -> Option<Self> {
        id.parse().ok()
    }

    fn backing(self) -> (SortBy<GridRowColumn>, Option<GridRowColumn>) {
        use GridRowColumn as G;
        let same = |c| (SortBy::Column(c), Some(c));
        match self {
            GridColumn::Score => (SortBy::Rank, None),
            GridColumn::SourceRef => same(G::SourceId),
            GridColumn::Kind => same(G::Kind),
            GridColumn::ConversationName => (
                SortBy::Column(G::ConversationName),
                Some(G::ConversationUuid),
            ),
            // The Subject cell is an identity, the conversation's name or
            // a card's chip: sorted by the name, kept to its conversation.
            GridColumn::SubjectRef => (
                SortBy::Column(G::ConversationName),
                Some(G::ConversationUuid),
            ),
            // A document's title is not in `grid_rows`; its conversation's
            // name is the same words for most documents, so it sorts by
            // that. No key names a document, so nothing filters on it.
            GridColumn::DocumentRef => (SortBy::Column(G::ConversationName), None),
            GridColumn::Project => same(G::Project),
            // What the cell shows (a calendar, an address book) is no
            // channel `channel:` finds, so nothing filters on it.
            GridColumn::Channel => (SortBy::Column(G::Channel), None),
            GridColumn::CreatedAt => same(G::CreatedAt),
            GridColumn::ModifiedAt => same(G::ModifiedAt),
            GridColumn::TouchedAt => same(G::TouchedAt),
            // The cell shows the search's matched words, or the preview: no value
            // to match.
            GridColumn::Snippet => (SortBy::Column(G::Preview), None),
            GridColumn::Author => same(G::Author),
            // The Author cell is an identity: sorted and filtered by the
            // name it shows, as the Source cell is by its id.
            GridColumn::AuthorRef => same(G::Author),
            // A card's own columns: sorted, and filtered by no key, since
            // `with:` finds a card by its name, address or number.
            GridColumn::ContactRef => (SortBy::Column(G::Contact), None),
            GridColumn::Email => (SortBy::Column(G::Email), None),
            GridColumn::Phone => (SortBy::Column(G::Phone), None),
            GridColumn::Account => same(G::Account),
            GridColumn::OrgName => same(G::OrgName),
            GridColumn::ByteSize => same(G::ByteSize),
            GridColumn::ItemCount => same(G::ItemCount),
            GridColumn::DiffStatus => same(G::DiffStatus),
            GridColumn::DiffChangedColumns => same(G::DiffChangedColumns),
        }
    }

    /// An author is found through the search terms: by the name shown,
    /// or, from the chip, by the handle where the row has one. A
    /// conversation by its node (`crate::under_node`).
    fn terms_filter(self) -> Option<(&'static str, &'static str)> {
        match self {
            GridColumn::Author => Some(("from", "author")),
            GridColumn::AuthorRef => Some(("from", "author_term")),
            GridColumn::ConversationName | GridColumn::SubjectRef => {
                Some(("datalib_node_id", "conversation_uuid"))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::{for_column, unkeyed};
    use datalib_query::table;
    use datalib_schema::grid_rows::GridRow;

    #[test]
    fn every_column_spells_as_it_parses() {
        for column in GridColumn::VARIANTS {
            assert_eq!(GridColumn::parse(column.as_str()), Some(*column));
        }
    }

    #[test]
    fn every_filtered_column_has_a_key() {
        assert_eq!(unkeyed(GridColumn::VARIANTS), Vec::<String>::new());
    }

    /// The keys people type, and how each reads its value. They are
    /// declared on `GridRow`'s columns; one lost there would turn every
    /// saved search that names it into a refusal.
    #[test]
    fn the_grid_keeps_the_keys_people_type() {
        use datalib_query::table::SearchTable;
        let keys: Vec<(&str, &[&str], &str, bool)> = GridRow::KEYS
            .iter()
            .map(|k| (k.key, k.aliases, k.column.as_str(), k.uuid))
            .collect();
        let none: &[&str] = &[];
        assert_eq!(
            keys,
            [
                ("kind", none, "kind", false),
                ("created_at", none, "created_at", false),
                ("modified_at", none, "modified_at", false),
                ("touched_at", none, "touched_at", false),
                ("account", none, "account", true),
                ("project", none, "project", true),
                ("org", &["org_name"], "org_name", false),
                ("source", &["source_id"], "source_id", false),
                ("id", none, "upstream_id", false),
                ("notion_page", none, "notion_page_uuid", true),
                ("byte_size", none, "byte_size", false),
                ("item_count", none, "item_count", false),
                ("change", none, "diff_status", false),
                ("diff_changed_columns", none, "diff_changed_columns", false),
            ]
        );
    }

    #[test]
    fn a_key_is_found_by_its_name_or_its_column() {
        let key = |typed| table::key::<GridRow>(typed).map(|k| k.column);
        assert_eq!(key("channel"), None, "`channel:` walks the tree");
        assert_eq!(key("author"), None, "`author:` is `from:`, a terms key");
        assert_eq!(
            for_column::<GridColumn>("author_ref"),
            Some(("from", "author_term"))
        );
        assert_eq!(key("subj"), None);
        assert_eq!(
            for_column::<GridColumn>("source_ref"),
            Some(("source", "source_id"))
        );
        assert_eq!(
            for_column::<GridColumn>("conversation_name"),
            Some(("datalib_node_id", "conversation_uuid"))
        );
        assert_eq!(for_column::<GridColumn>("score"), None);
        assert_eq!(for_column::<GridColumn>("snippet"), None);
    }
}
