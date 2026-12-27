//! The one row saying which of a raw store's tables no render reads. A source
//! that stores everything in an export and renders part of it would otherwise
//! hold data a person can only find by opening the store.

use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};

/// The raw "table" the row's key names.
pub const SCOPE: &str = "unrendered_tables";

/// The row for the `tables` no render reads and how many rows each holds,
/// naming a few of them. `None` when a render reads everything.
pub fn tables_not_read_row(source_id: &str, tables: &[(String, i64)]) -> Option<ProblemRow> {
    const NAMED: usize = 5;
    if tables.is_empty() {
        return None;
    }
    let rows: i64 = tables.iter().map(|(_, n)| n).sum();
    let names: Vec<&str> = tables.iter().take(NAMED).map(|(t, _)| t.as_str()).collect();
    let more = match tables.len().saturating_sub(NAMED) {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    let (rows, them) = match rows {
        1 => (
            "1 row".to_string(),
            "is stored, but no page shows it and search cannot find it",
        ),
        n => (
            format!("{n} rows"),
            "are stored, but no page shows them and search cannot find them",
        ),
    };
    let in_tables = match tables.len() {
        1 => "1 table".to_string(),
        n => format!("{n} tables"),
    };
    Some(ProblemRow::new(
        source_id,
        Stage::Render,
        Scope::Entity(&format!("{SCOPE}:all")),
        None,
        Severity::Warning,
        Problem::explained(
            Reason::DeliberateLoss,
            None,
            &format!("{rows} in {in_tables} {them}: {}{more}", names.join(", ")),
        ),
    ))
}

/// Whether `row` is the one [`tables_not_read_row`] makes, whose explanation
/// is its whole title: nothing of it was trimmed, it is stored whole.
pub fn is_its_row(row: &ProblemRow) -> bool {
    row.scope_key.strip_suffix(":all") == Some(SCOPE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_table_nothing_reads_is_named_with_its_rows() {
        let found = [("education".to_string(), 2)];
        let row = tables_not_read_row("li", &found).unwrap();
        assert_eq!(row.scope_key, "unrendered_tables:all");
        assert_eq!(row.severity, Severity::Warning);
        assert_eq!(
            row.sample,
            "2 rows in 1 table are stored, but no page shows them and search cannot find them: \
             education"
        );
        assert!(is_its_row(&row));
        assert!(tables_not_read_row("li", &[]).is_none());
    }
}
