//! A term's value read against what the library holds, when the search
//! runs (`IndexRepo::read_values`): the spellings a folded key's value
//! has there, or whether a term matches any row at all; and, for one that
//! matches nothing, the refusal naming the values there are.
//!
//! A folded value is read as the spellings held, never matched with
//! `COLLATE NOCASE`, so the key's index still answers the search: an
//! index in SQLite's own order cannot be searched case-blind. The
//! spellings are read off that index, within [`case_ranges`].

use datalib_query::table::Case;
use datalib_schema::datalib_nodes::DatalibNodeColumn;
use datalib_sql::{sql, Sql};

use crate::db::ANY_VALUE;
use crate::keys::{Key, Values};
use crate::query::{Field, FilterTerm};
use crate::terms_keys::Cells;

/// How a term is read against the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Read {
    /// As the spellings of its value the key's values hold.
    Spellings,
    /// By whether its clause alone keeps a row.
    AnyRow,
}

/// How `term` on `key` is read against the library; `None` when it is
/// not: a value the parse read (a word, a time, a box), an id, `*`, a
/// cell a place key reads as a range of the map, or a value on a key whose
/// matches are not all in the index: a person key's, which also reaches
/// the handles the contacts store and the names beside them give it, and
/// one that finds what a person said in the Annotations app.
pub fn read_of<C>(key: &Key<C>, term: &FilterTerm<C>) -> Option<Read>
where
    C: datalib_query::table::Column,
{
    if !matches!(key.values(), Values::Held | Values::Defined(_)) || term.value == ANY_VALUE {
        return None;
    }
    if let Field::Terms(k) = term.field {
        let cell = k.cells != Cells::AsTerm && datalib_h3::parse(&term.value).is_some();
        if cell || k.person || k.said.is_some() {
            return None;
        }
    }
    Some(if key.case == Case::Folded && key.matches_whole() {
        Read::Spellings
    } else {
        Read::AnyRow
    })
}

/// Two ranges, in SQLite's byte order, that hold every spelling of
/// `typed` that differs from it only in the case of ASCII letters (the
/// letters `NOCASE` folds), and few other values: those whose first letter
/// is upper case lie between all upper case and only that letter upper
/// case, and the rest between only it lower case and all lower case. With
/// no letter, `typed` is its one spelling.
pub fn case_ranges(typed: &str) -> Vec<[String; 2]> {
    let (upper, lower) = (typed.to_ascii_uppercase(), typed.to_ascii_lowercase());
    let Some(i) = typed.find(|c: char| c.is_ascii_alphabetic()) else {
        return vec![[typed.to_string(), typed.to_string()]];
    };
    let first_upper = format!("{}{}", &upper[..=i], &lower[i + 1..]);
    let first_lower = format!("{}{}", &lower[..=i], &upper[i + 1..]);
    vec![[upper, first_upper], [first_lower, lower]]
}

/// The values of `column` in `table` that equal one bound value ignoring
/// case, read through `index`, which starts with the column. Its values
/// repeat over many rows, so they are read one at a time from the lowest
/// spelling (bound first) to the highest (bound second), one seek each.
pub fn column_spellings_sql(table: &str, column: &str, index: &str) -> String {
    format!(
        "WITH RECURSIVE held(v) AS (\
         SELECT min({column}) FROM {table} INDEXED BY {index} WHERE {column} >= ? \
         UNION ALL \
         SELECT (SELECT min({column}) FROM {table} INDEXED BY {index} WHERE {column} > held.v) \
         FROM held WHERE held.v < ?) \
         SELECT v FROM held WHERE v = ? COLLATE NOCASE"
    )
}

/// The names of the nodes a `channel:`-like key finds (its `search_key`
/// bound last) that equal one bound value ignoring case, within the
/// ranges ([`case_ranges`]) bound first as one JSON array. The last line
/// is `datalib_schema::data_nodes::NOT_INSIDE_A_DOCUMENT`, which the index
/// covers.
pub const NODE_NAME_SPELLINGS: Sql = sql!(
    "unified_grid_and_search_index.fold_node_name",
    "SELECT DISTINCT n.name FROM json_each(?) span \
     CROSS JOIN datalib_nodes n INDEXED BY nodes_outside_documents_by_name \
     WHERE n.name BETWEEN json_extract(span.value, '$[0]') AND json_extract(span.value, '$[1]') \
     AND n.name = ? COLLATE NOCASE AND n.search_key = ? \
     AND (n.document_uuid IS NULL OR n.document_uuid = n.uuid)"
);

/// [`NODE_NAME_SPELLINGS`] for `subject:`, a document's name.
pub const DOCUMENT_NAME_SPELLINGS: Sql = sql!(
    "unified_grid_and_search_index.fold_document_name",
    "SELECT DISTINCT n.name FROM json_each(?) span \
     CROSS JOIN datalib_nodes n INDEXED BY nodes_outside_documents_by_name \
     WHERE n.name BETWEEN json_extract(span.value, '$[0]') AND json_extract(span.value, '$[1]') \
     AND n.name = ? COLLATE NOCASE AND n.is_document = 1 \
     AND (n.document_uuid IS NULL OR n.document_uuid = n.uuid)"
);

/// The index of `datalib_nodes` a folded column key reads its spellings
/// through: the one that starts with the column.
pub fn index_of(column: DatalibNodeColumn) -> Option<&'static str> {
    crate::db::index_starting_with(column)
}

/// The values a key holds, `held` with their counts, most rows first, and
/// after them those of the set `defined` that hold `typed` and no row
/// does; at most as many as the search bar suggests.
pub fn beside(
    held: Vec<(String, u64)>,
    defined: Vec<String>,
    typed: &str,
) -> Vec<(String, Option<u64>)> {
    let typed = typed.to_lowercase();
    let mut values: Vec<(String, Option<u64>)> =
        held.into_iter().map(|(v, n)| (v, Some(n))).collect();
    for v in defined {
        if v.to_lowercase().contains(&typed) && !values.iter().any(|(h, _)| *h == v) {
            values.push((v, Some(0)));
        }
    }
    values.truncate(crate::group::MAX_VALUES);
    values
}

/// Why `term` on `key` is refused: no row holds its value. `there` is the
/// values the key does hold, most rows first, as the search bar suggests
/// them.
pub fn not_held<C>(key: &Key<C>, term: &FilterTerm<C>, there: &[(String, Option<u64>)]) -> String {
    let typed = datalib_query::term(key.key, &term.value, false);
    let held: Vec<&str> = there.iter().map(|(v, _)| v.as_str()).collect();
    match held.len() {
        0 => format!(
            "`{typed}` matches nothing: no row in the library has a `{}:`",
            key.key
        ),
        n if n >= crate::group::MAX_VALUES => format!(
            "`{typed}` matches nothing in the library; the most common are {}",
            held.join(", ")
        ),
        _ => format!(
            "`{typed}` matches nothing in the library; try one of {}",
            held.join(", ")
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every spelling of a value that differs from it in case alone lies in
    /// one of its ranges.
    #[test]
    fn every_spelling_is_in_a_range() {
        for typed in ["photo", "Slack Thread", "#ops-2", "42", "x", "ÉcolE"] {
            let ranges = case_ranges(typed);
            let letters: Vec<usize> = typed
                .char_indices()
                .filter(|(_, c)| c.is_ascii_alphabetic())
                .map(|(i, _)| i)
                .collect();
            for flips in 0..(1u32 << letters.len()) {
                let mut spelled = typed.to_ascii_lowercase().into_bytes();
                for (bit, i) in letters.iter().enumerate() {
                    if flips & (1 << bit) != 0 {
                        spelled[*i] = spelled[*i].to_ascii_uppercase();
                    }
                }
                let spelled = String::from_utf8(spelled).unwrap();
                assert!(
                    ranges
                        .iter()
                        .any(|[lo, hi]| lo.as_bytes() <= spelled.as_bytes()
                            && spelled.as_bytes() <= hi.as_bytes()),
                    "{spelled} is in none of {ranges:?}"
                );
            }
        }
        assert_eq!(case_ranges("42"), [["42", "42"]]);
    }

    #[test]
    fn a_folded_column_key_has_an_index_to_read_its_spellings_from() {
        use crate::keys::Reads;
        for k in crate::keys::grid().iter() {
            if let (Reads::Column(column), Case::Folded) = (k.reads, k.case) {
                assert!(index_of(column.column).is_some(), "{}", k.key);
            }
        }
    }
}
