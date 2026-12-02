//! How the contacts store spelled a label in its `labels` table, which
//! nothing reads or writes now but the migration rung that filled it and
//! the Annotations app's one copy of it; labels are the Annotations app's
//! (`datalib_annotations`), which names one by the same rule.

use anyhow::{Context, Result};
use datalib_sql::sql;

/// A label as a person or an agent may write it: as typed, trimmed, its
/// inner whitespace one space ("Bridge crew"). `None` for one that is
/// empty, longer than 64 characters or holds a control character.
pub fn normalize_label(raw: &str) -> Option<String> {
    let label = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let ok =
        !label.is_empty() && label.chars().count() <= 64 && !label.chars().any(char::is_control);
    ok.then_some(label)
}

/// `label` as the table already spells it, where some row has it in
/// another case, so a label never split in two by case.
pub(crate) async fn spelled_as_held(
    conn: &mut sqlx::SqliteConnection,
    label: &str,
) -> Result<String> {
    let held: Option<String> = sql!(
        "contacts_app.migrate.find_label_spelling",
        "SELECT label FROM labels WHERE label = ? COLLATE NOCASE ORDER BY label LIMIT 1"
    )
    .query_scalar()
    .bind(label)
    .fetch_optional(&mut *conn)
    .await
    .context("read how a label is spelled")?;
    Ok(held.unwrap_or_else(|| label.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_label_is_a_word_or_phrase_as_typed() {
        assert_eq!(
            normalize_label("  Bridge \t Crew "),
            Some("Bridge Crew".into())
        );
        assert_eq!(normalize_label("senior-staff"), Some("senior-staff".into()));
        assert_eq!(normalize_label("  "), None);
        assert_eq!(normalize_label(&"x".repeat(65)), None);
    }
}
