//! The search grid's columns, by the ids the grid names them with, and the
//! `datalib_nodes` column behind each (`crate::view`).

use datalib_schema::datalib_nodes::DatalibNodeColumn;
use strum::{EnumString, IntoStaticStr, VariantArray};

use crate::kind_columns;
use crate::sort::SortBy;
use crate::view::View;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EnumString, IntoStaticStr, VariantArray)]
#[strum(serialize_all = "snake_case")]
pub enum GridColumn {
    Score,
    SourceRef,
    Kind,
    NameRef,
    AboveRef,
    CreatedAt,
    ModifiedAt,
    TouchedAt,
    Snippet,
    Author,
    AuthorRef,
    ContactRef,
    Email,
    Phone,
    SizeBytes,
    ItemCount,
    DeletedUpstreamAtUtc,
    DiffStatus,
    DiffChangedColumns,
    Severity,
    Code,
    StepId,
}

impl GridColumn {
    pub fn as_str(self) -> &'static str {
        self.into()
    }
}

impl View for GridColumn {
    type Column = DatalibNodeColumn;

    fn parse(id: &str) -> Option<Self> {
        id.parse().ok()
    }

    fn backing(self) -> (SortBy<DatalibNodeColumn>, Option<DatalibNodeColumn>) {
        use DatalibNodeColumn as G;
        let same = |c| (SortBy::Column(c), Some(c));
        match self {
            GridColumn::Score => (SortBy::Rank, None),
            GridColumn::SourceRef => same(G::SourceId),
            GridColumn::Kind => same(G::Kind),
            // The row's own name, which a row inside a document has
            // none of, so it sorts after every named row; the row's node
            // keeps what is under it.
            GridColumn::NameRef => (SortBy::Column(G::Name), Some(G::Uuid)),
            // The names above a row, read beside it: no column orders
            // them (the spec says so), and the nearest keeps its rows.
            GridColumn::AboveRef => (SortBy::Column(G::DocumentUuid), Some(G::DocumentUuid)),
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
            // `with:` finds a card by its name, address or number. The
            // Contact cell draws a card's own name.
            GridColumn::ContactRef => (SortBy::Column(G::Name), None),
            GridColumn::Email => (SortBy::Column(G::Email), None),
            GridColumn::Phone => (SortBy::Column(G::Phone), None),
            GridColumn::SizeBytes => same(G::SizeBytes),
            GridColumn::ItemCount => same(G::ItemCount),
            GridColumn::DeletedUpstreamAtUtc => same(G::DeletedUpstreamAtUtc),
            GridColumn::DiffStatus => same(G::DiffStatus),
            GridColumn::DiffChangedColumns => same(G::DiffChangedColumns),
            GridColumn::Severity => (SortBy::OfKind(&kind_columns::SEVERITY), None),
            GridColumn::Code => (SortBy::OfKind(&kind_columns::CODE), None),
            GridColumn::StepId => (SortBy::OfKind(&kind_columns::STEP), None),
        }
    }

    /// An author is found through the search terms: by the name shown,
    /// or, from the chip, by the handle where the row has one. A named
    /// row, or the node above a row, by its node (`crate::under_node`).
    fn terms_filter(self) -> Option<(&'static str, &'static str)> {
        match self {
            GridColumn::Author => Some(("from", "author")),
            GridColumn::AuthorRef => Some(("from", "author_term")),
            GridColumn::NameRef => Some(("under", "uuid")),
            GridColumn::AboveRef => Some(("under", "above_uuid")),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::{for_column, unkeyed};
    use datalib_query::table;
    use datalib_schema::datalib_nodes::DatalibNode;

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
    /// declared on `DatalibNode`'s columns; one lost there would turn every
    /// saved search that names it into a refusal.
    #[test]
    fn the_grid_keeps_the_keys_people_type() {
        use datalib_query::table::SearchTable;
        let keys: Vec<(&str, &[&str], &str)> = DatalibNode::KEYS
            .iter()
            .map(|k| (k.key, k.aliases, k.column.as_str()))
            .collect();
        let none: &[&str] = &[];
        assert_eq!(
            keys,
            [
                ("kind", none, "kind"),
                ("created_at", none, "created_at"),
                ("modified_at", none, "modified_at"),
                ("touched_at", none, "touched_at"),
                ("source", none, "source_id"),
                ("id", none, "upstream_id"),
                ("size_bytes", none, "size_bytes"),
                ("item_count", none, "item_count"),
                ("deleted_upstream", none, "deleted_upstream_at_utc"),
                ("change", none, "diff_status"),
                ("diff_changed_columns", none, "diff_changed_columns"),
            ]
        );
    }

    #[test]
    fn a_key_is_found_by_its_name_or_its_column() {
        let key = |typed| table::key::<DatalibNode>(typed).map(|k| k.column);
        for walks in ["channel", "project", "org", "account", "calendar"] {
            assert_eq!(key(walks), None, "`{walks}:` walks the tree");
        }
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
            for_column::<GridColumn>("name_ref"),
            Some(("under", "uuid"))
        );
        assert_eq!(
            for_column::<GridColumn>("above_ref"),
            Some(("under", "above_uuid"))
        );
        assert!(crate::view::filters_by_terms::<GridColumn>("author_ref"));
        assert!(!crate::view::filters_by_terms::<GridColumn>("name_ref"));
        for k in kind_columns::KIND_COLUMNS {
            assert_eq!(
                for_column::<GridColumn>(k.column),
                Some((k.key, k.column)),
                "a column of one kind's table is its own grid column"
            );
            assert!(!crate::view::filters_by_terms::<GridColumn>(k.column));
        }
        assert_eq!(for_column::<GridColumn>("score"), None);
        assert_eq!(for_column::<GridColumn>("snippet"), None);
    }
}
