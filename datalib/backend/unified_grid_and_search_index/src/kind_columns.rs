//! What only one kind of row has, as the grid searches, sorts, groups and
//! counts by it: a column of that kind's own table, which a row finds its
//! row of by `uuid` (`docs/dev/datalib_nodes.md` §"What only one kind of
//! row has"). `severity:error` compares `problem_nodes.severity`. A row
//! with no row in the table has no value: `severity:` finds it by none,
//! and `-severity:error` keeps it, as a column left null is kept.

use datalib_query::table::Column;
use strum::VariantArray;

use crate::db::{is_one_of, ANY_VALUE};

#[derive(Debug)]
pub struct KindColumn {
    pub key: &'static str,
    table: &'static str,
    /// The row field holding its value, and the grid column's id.
    pub column: &'static str,
    /// The table's index that starts with the column.
    index: &'static str,
    /// The words it can hold, when it is a closed set.
    pub vocabulary: Option<fn() -> Vec<&'static str>>,
    /// A `datalib_nodes` row's value, as one SQL expression.
    pub value_sql: &'static str,
}

/// A key names one column, so the name is the identity.
impl PartialEq for KindColumn {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}

impl Eq for KindColumn {}

impl std::hash::Hash for KindColumn {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.key.hash(state);
    }
}

macro_rules! of_problems {
    ($key:literal, $column:literal, $index:literal, $vocabulary:expr) => {
        KindColumn {
            key: $key,
            table: "problem_nodes",
            column: $column,
            index: $index,
            vocabulary: $vocabulary,
            value_sql: concat!(
                "(SELECT k.",
                $column,
                " FROM problem_nodes k WHERE k.uuid = datalib_nodes.uuid)"
            ),
        }
    };
}

fn severities() -> Vec<&'static str> {
    datalib_etl_render::problem::Severity::VARIANTS
        .iter()
        .map(|s| s.as_str())
        .collect()
}

pub static SEVERITY: KindColumn = of_problems!(
    "severity",
    "severity",
    "problem_nodes_by_severity",
    Some(severities)
);
pub static CODE: KindColumn = of_problems!("code", "code", "problem_nodes_by_code", None);
pub static STEP: KindColumn = of_problems!("step", "step_id", "problem_nodes_by_step", None);

pub const KIND_COLUMNS: &[&KindColumn] = &[&SEVERITY, &CODE, &STEP];

impl KindColumn {
    /// [`crate::held::column_spellings_sql`] over its table, through the
    /// index on it.
    pub(crate) fn spellings_sql(&self) -> String {
        crate::held::column_spellings_sql(self.table, self.column, self.index)
    }
}

/// What a grid column's value is: a column of the table searched, or one
/// of the row's kind's table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RowValue<C> {
    Column(C),
    OfKind(&'static KindColumn),
}

impl<C: Column> RowValue<C> {
    /// The value, as one SQL expression over a row of the table.
    pub fn sql(self) -> &'static str {
        match self {
            RowValue::Column(c) => c.as_str(),
            RowValue::OfKind(k) => k.value_sql,
        }
    }
}

/// The rows whose `column` is one of `values`, as one clause over
/// `datalib_nodes` and the values it binds.
pub fn clause(column: &KindColumn, values: &[String], negate: bool) -> (String, Vec<String>) {
    let KindColumn {
        table,
        column,
        index,
        ..
    } = column;
    let not = if negate { "NOT " } else { "" };
    let (keeps, bound) = if values == [ANY_VALUE] {
        (format!("{column} != ''"), Vec::new())
    } else {
        (is_one_of(column, values.len()), values.to_vec())
    };
    (
        format!("uuid {not}IN (SELECT uuid FROM {table} INDEXED BY {index} WHERE {keeps})"),
        bound,
    )
}

/// The values `column` takes among the rows `where_sql` keeps that hold
/// one `LIKE` pattern, bound before the filter's values, most rows first.
pub fn values_sql(datalib_nodes: &str, where_sql: &str, column: &KindColumn) -> String {
    let KindColumn { table, column, .. } = column;
    let among = if where_sql.is_empty() {
        String::new()
    } else {
        format!(" AND k.uuid IN (SELECT uuid FROM {datalib_nodes}{where_sql})")
    };
    format!(
        "SELECT k.{column}, count(*) FROM {table} k \
         WHERE k.{column} != '' AND LOWER(k.{column}) LIKE ? ESCAPE '\\'{among} \
         GROUP BY 1 ORDER BY 2 DESC, 1 LIMIT {}",
        crate::group::MAX_VALUES
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_query::table;
    use datalib_schema::datalib_nodes::DatalibNode;
    use datalib_schema::problem_nodes::INDEXES;

    /// Each names a real column, and the index on it.
    #[test]
    fn every_column_is_one_its_table_has_and_is_indexed() {
        for k in KIND_COLUMNS {
            assert!(
                datalib_schema::problem_nodes::COLUMNS[0]
                    .1
                    .contains(&k.column),
                "{}",
                k.column
            );
            assert!(
                INDEXES
                    .iter()
                    .any(|(_, ddl)| ddl.contains(k.index)
                        && ddl.contains(&format!("({}, ", k.column))),
                "{}: {INDEXES:?}",
                k.index
            );
        }
    }

    /// One name, one meaning, whichever table the value is in.
    #[test]
    fn no_key_is_also_a_column_key() {
        for k in KIND_COLUMNS {
            assert_eq!(table::key::<DatalibNode>(k.key).map(|c| c.key), None);
        }
    }

    #[test]
    fn a_clause_reads_the_kinds_table_by_its_index() {
        let (sql, bound) = clause(&SEVERITY, &["error".to_string()], false);
        assert_eq!(
            sql,
            "uuid IN (SELECT uuid FROM problem_nodes INDEXED BY problem_nodes_by_severity \
             WHERE severity = ?)"
        );
        assert_eq!(bound, ["error"]);
        let (sql, bound) = clause(&STEP, &[ANY_VALUE.to_string()], true);
        assert!(
            sql.starts_with("uuid NOT IN (") && sql.ends_with("step_id != '')"),
            "{sql}"
        );
        assert!(bound.is_empty());
    }
}
