//! The order a search's rows come in when the grid asks for one: its
//! columns, most significant first, each ascending or descending. With
//! none, rows come in the table's own order (`SearchTable::ORDER`), or in
//! the search's rank for free text.

use datalib_query::table::{Column, Direction, SearchTable};
use datalib_schema::datalib_nodes::{DatalibNode, DatalibNodeColumn};

use crate::kind_columns::KindColumn;

/// What one step of an order sorts by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SortBy<C> {
    /// the search's relevance, which no column holds. A search without free
    /// text has none, and comes in its default order instead.
    Rank,
    Column(C),
    /// What only one kind of row has (`crate::kind_columns`).
    OfKind(&'static KindColumn),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Sort<C = DatalibNodeColumn> {
    pub by: SortBy<C>,
    pub descending: bool,
}

impl<C: Column> Sort<C> {
    /// `created_at:desc,author` — each column in turn breaking the ties
    /// of the one before, each named as the caller's `resolve` reads a
    /// grid column's id. Rank sorts alone.
    pub fn parse_order(
        s: &str,
        resolve: impl Fn(&str) -> Option<SortBy<C>>,
    ) -> Result<Vec<Self>, String> {
        let order: Vec<Self> = s
            .split(',')
            .map(|one| {
                let (column, direction) = one.split_once(':').unwrap_or((one, "asc"));
                let descending = match direction {
                    "asc" => false,
                    "desc" => true,
                    _ => return Err(format!("unknown sort {one:?}")),
                };
                let by = resolve(column).ok_or_else(|| format!("unknown sort {one:?}"))?;
                Ok(Sort { by, descending })
            })
            .collect::<Result<_, _>>()?;
        if order.len() > 1 && order.iter().any(|s| s.by == SortBy::Rank) {
            return Err("score sorts alone: it is the search's rank, not a column".to_string());
        }
        Ok(order)
    }

    fn direction(self) -> &'static str {
        if self.descending {
            "DESC"
        } else {
            "ASC"
        }
    }
}

/// The `ORDER BY` an order means, with the primary key breaking the last
/// ties so the order is total, or `None` for none, or for the search's rank,
/// which no column holds. A row with no value comes last whichever way
/// the column runs, so "oldest first" opens on the oldest and not on the
/// undated. `NOCASE` only compares text: numbers and stamps sort as they
/// did. It and the blanks term cost a whole library's sort about twice
/// what an index gives, about a second at a million rows, and the list
/// is kept per commit.
pub fn order_by<C: Column>(order: &[Sort<C>]) -> Option<String> {
    let first = order.first()?;
    let keys: Vec<String> = order
        .iter()
        .map(|s| {
            let value = match s.by {
                SortBy::Rank => return None,
                SortBy::Column(c) => <C::Table as SearchTable>::sorts_by(c).as_str(),
                SortBy::OfKind(k) => k.value_sql,
            };
            Some(format!(
                "NULLIF({value}, '') IS NULL, {value} COLLATE NOCASE {}",
                s.direction()
            ))
        })
        .collect::<Option<_>>()?;
    Some(format!(
        "{}, {} {}",
        keys.join(", "),
        <C::Table as SearchTable>::PRIMARY_KEY.as_str(),
        first.direction()
    ))
}

/// The stamp a grid order runs newest first by, as its `_utc` column:
/// the order whose head is what is still to come, so the grid can open
/// below it at now. `None` for any other order, oldest first included,
/// whose now lies at the far end of the rows. No order is the grid's
/// own, newest touched first; the search's rank is no stamp.
pub fn newest_first_by_date(order: &[Sort]) -> Option<DatalibNodeColumn> {
    let column = match order.first() {
        None => {
            let (column, direction) = DatalibNode::ORDER[0];
            (direction == Direction::Desc).then_some(column)?
        }
        Some(Sort {
            by: SortBy::Column(c),
            descending: true,
        }) => DatalibNode::sorts_by(*c),
        Some(_) => return None,
    };
    matches!(
        column,
        DatalibNodeColumn::CreatedAtUtc
            | DatalibNodeColumn::ModifiedAtUtc
            | DatalibNodeColumn::TouchedAtUtc
    )
    .then_some(column)
}

/// The table's own order, which its indexes are built for.
pub fn default_order<T: SearchTable>() -> String {
    T::ORDER
        .iter()
        .map(|(c, d)| format!("{} {}", c.as_str(), d.sql()))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid_columns::GridColumn;
    use crate::view;

    fn grid_order(s: &str) -> Result<Vec<Sort>, String> {
        view::order::<GridColumn>(s)
    }
    use datalib_schema::datalib_nodes::DatalibNode;

    #[test]
    fn a_sort_reads_as_column_and_direction() {
        assert_eq!(
            grid_order("created_at:desc"),
            Ok(vec![Sort {
                by: SortBy::Column(DatalibNodeColumn::CreatedAt),
                descending: true
            }])
        );
        assert_eq!(grid_order("kind").map(|o| o[0].descending), Ok(false));
        assert!(grid_order("kind:sideways").is_err());
        assert!(grid_order("no_such_column").is_err());
    }

    /// Each column breaks the ties of the one before, and the primary key
    /// the last. A stamp sorts by its UTC twin.
    #[test]
    fn an_order_reads_most_significant_first() {
        let order = grid_order("author:desc,created_at").unwrap();
        assert_eq!(
            order_by(&order).as_deref(),
            Some(
                "NULLIF(author, '') IS NULL, author COLLATE NOCASE DESC, \
                 NULLIF(created_at_utc, '') IS NULL, created_at_utc COLLATE NOCASE ASC, \
                 uuid DESC"
            )
        );
        assert_eq!(order_by::<DatalibNodeColumn>(&[]), None);
        assert_eq!(order_by(&grid_order("score").unwrap()), None);
    }

    /// Score is the search's rank: nothing to break its ties with in SQL, and
    /// nothing it could break the ties of.
    #[test]
    fn an_order_that_does_not_read_says_why() {
        assert!(grid_order("kind,score:desc").unwrap_err().contains("score"));
        assert!(grid_order("kind,nope").unwrap_err().contains("\"nope\""));
    }

    /// Only a newest-first order by a date has what is to come at its
    /// head, so only that one opens at now.
    #[test]
    fn only_a_newest_first_date_order_names_its_stamp() {
        assert_eq!(
            newest_first_by_date(&[]),
            Some(DatalibNodeColumn::TouchedAtUtc)
        );
        let lead = |s: &str| newest_first_by_date(&grid_order(s).unwrap());
        assert_eq!(
            lead("modified_at:desc,author"),
            Some(DatalibNodeColumn::ModifiedAtUtc)
        );
        assert_eq!(lead("created_at"), None);
        assert_eq!(lead("author:desc,created_at:desc"), None);
        assert_eq!(lead("score:desc"), None);
    }

    #[test]
    fn the_grids_own_order_is_newest_first() {
        assert_eq!(
            default_order::<DatalibNode>(),
            "touched_at_utc DESC, is_document DESC, uuid DESC"
        );
    }
}
