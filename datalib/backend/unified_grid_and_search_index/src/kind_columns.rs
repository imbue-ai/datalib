//! What only one kind of row has, as the grid searches, sorts, groups and
//! counts by it: a column of that kind's own table, which a row finds its
//! row of by `uuid` (`docs/dev/datalib_nodes.md` §"What only one kind of
//! row has"). `severity:error` compares `problem_nodes.severity`. A row
//! with no row in the table has no value: `severity:` finds it by none,
//! and `-severity:error` keeps it, as a column left null is kept.

use datalib_query::table::Column;
use datalib_schema::datalib_nodes::DatalibNodeColumn;
use datalib_schema::kinds::Kind;
use strum::VariantArray;

use crate::db::{is_one_of, ANY_VALUE};
use crate::query::{Field, ParsedQuery};

/// A kind's own table: one row for each node of that kind and for no
/// other, written with the node, and holding the node's source too.
#[derive(Debug)]
pub struct KindTable {
    pub kind: Kind,
    name: &'static str,
    /// The index holding the source and every [`KindColumn`] of the table,
    /// so that a count of the kind reads it alone.
    counted_by: &'static str,
}

pub static PROBLEMS: KindTable = KindTable {
    kind: datalib_etl_render::kinds::PROBLEM,
    name: "problem_nodes",
    counted_by: "problem_nodes_by_source",
};

#[derive(Debug)]
pub struct KindColumn {
    pub key: &'static str,
    table: &'static KindTable,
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
            table: &PROBLEMS,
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
        crate::held::column_spellings_sql(self.table.name, self.column, self.index)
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
    let (keeps, bound) = keeps(column, values);
    (
        format!(
            "uuid {not}IN (SELECT uuid FROM {} INDEXED BY {index} WHERE {keeps})",
            table.name
        ),
        bound,
    )
}

/// The rows of the kind's table whose `column` is one of `values`, as one
/// clause over that table.
fn keeps(column: &str, values: &[String]) -> (String, Vec<String>) {
    if values == [ANY_VALUE] {
        (format!("{column} != ''"), Vec::new())
    } else {
        (is_one_of(column, values.len()), values.to_vec())
    }
}

/// What `group_counts` runs for a search of one kind's nodes alone,
/// grouped by what that kind's table holds, with its parameters: the
/// groups read off the table's [`KindTable::counted_by`] index, and no
/// node's row. Every node of the kind has its row in the table, so this is
/// the same search over the same nodes. Each group's sample is its row with
/// the greatest uuid, as the index holds no time. `None` for a search
/// anything else is in, which the nodes' own indexes answer.
pub fn groups_off_the_kinds_table(
    q: &ParsedQuery,
    by: &[RowValue<DatalibNodeColumn>],
) -> Option<(String, Vec<String>)> {
    let table = by.iter().find_map(|v| match v {
        RowValue::OfKind(k) => Some(k.table),
        RowValue::Column(_) => None,
    })?;
    let of_this_table = |k: &KindColumn| std::ptr::eq(k.table, table);
    let values = by
        .iter()
        .map(|v| match v {
            RowValue::Column(DatalibNodeColumn::SourceId) => {
                Some(DatalibNodeColumn::SourceId.as_str())
            }
            RowValue::OfKind(k) if of_this_table(k) => Some(k.column),
            RowValue::Column(_) | RowValue::OfKind(_) => None,
        })
        .collect::<Option<Vec<_>>>()?;
    if !q.free_text.is_empty() {
        return None;
    }
    let mut of_the_kind = false;
    let mut clauses: Vec<String> = Vec::new();
    let mut params: Vec<String> = Vec::new();
    for t in &q.terms {
        let (clause, bound) = match t.field {
            Field::Column(key)
                if key.column == DatalibNodeColumn::Kind
                    && !t.negate
                    && t.values() == [table.kind.label()] =>
            {
                of_the_kind = true;
                continue;
            }
            // `db::build_where` spells a uuid one way before comparing it.
            Field::Column(key)
                if key.column == DatalibNodeColumn::SourceId
                    && !t.negate
                    && t.value != ANY_VALUE
                    && datalib_uuid_text::canonical(&t.value).is_none() =>
            {
                keeps(DatalibNodeColumn::SourceId.as_str(), &t.values())
            }
            Field::OfKind(k) if of_this_table(k) => {
                let (clause, bound) = keeps(k.column, &t.values());
                if t.negate {
                    (format!("NOT ({clause})"), bound)
                } else {
                    (clause, bound)
                }
            }
            Field::Muted => crate::query::muted_clause("uuid", t),
            _ => return None,
        };
        clauses.push(clause);
        params.extend(bound);
    }
    if !of_the_kind {
        return None;
    }
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", clauses.join(" AND "))
    };
    let positions: Vec<String> = (1..=values.len()).map(|i| i.to_string()).collect();
    Some((
        format!(
            "SELECT {}, count(*), max(uuid) FROM {} INDEXED BY {}{where_sql} \
             GROUP BY {} LIMIT {}",
            values.join(", "),
            table.name,
            table.counted_by,
            positions.join(", "),
            crate::group::MAX_GROUPS + 1
        ),
        params,
    ))
}

/// The values `column` takes among the rows `where_sql` keeps that hold
/// one `LIKE` pattern, bound before the filter's values, most rows first.
pub fn values_sql(datalib_nodes: &str, where_sql: &str, column: &KindColumn) -> String {
    let KindColumn { table, column, .. } = column;
    let table = table.name;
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
            let counted_by = INDEXES
                .iter()
                .find(|(_, ddl)| ddl.contains(&format!(" {} ", k.table.counted_by)))
                .map(|(_, ddl)| *ddl)
                .expect("the index a count reads");
            for column in [k.column, "source_id", "uuid"] {
                assert!(
                    counted_by.contains(&format!("{column},"))
                        || counted_by.contains(&format!("{column})")),
                    "{column} is not in {counted_by}"
                );
            }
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
