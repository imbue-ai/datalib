//! What a row of a mirrored app's database says, however it says it: a
//! column of Lightroom's declares no type, so a number may be stored as
//! text (`'0.0'`) and nothing as `''`.

use datalib_etl_organize::Row;

/// The text in `column`, if there is any.
pub fn said(row: &Row, column: &str) -> Option<String> {
    let text = row.get(column)?.trim();
    (!text.is_empty()).then(|| text.to_string())
}

pub fn number(row: &Row, column: &str) -> Option<f64> {
    row.get(column)?.trim().parse().ok()
}

/// A row's own number, or the number another row names it by.
pub fn id(row: &Row, column: &str) -> Option<i64> {
    number(row, column).map(|n| n as i64)
}

/// Whether a flag is set; an empty one is not.
pub fn is_set(row: &Row, column: &str) -> bool {
    number(row, column).is_some_and(|n| n != 0.0)
}
