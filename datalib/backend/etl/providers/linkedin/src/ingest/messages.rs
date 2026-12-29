//! What a message is keyed by. LinkedIn gives one no id, and the rest of
//! its row changes with no change to the message: `FOLDER` when the
//! conversation is archived, its title, and each person's name and
//! profile link.

use std::collections::HashMap;

use anyhow::{Context, Result};
use datalib_sql::{sql_id, Sql};
use serde_json::Value;
use sqlx::SqliteConnection;

use super::row_id;
use super::schema_raw::{message_tables, ns_id};

/// The ids of one message table's rows, in the order given: each from its
/// conversation, time and text, and its place among the rows alike in all
/// three. A row given twice has one id, and one with none of the three is
/// keyed as any other table's row is.
pub fn message_ids(table: &str, rows: &[Value]) -> Vec<String> {
    let mut alike: HashMap<[&str; 3], Vec<&Value>> = HashMap::new();
    rows.iter()
        .map(|row| {
            let said = ["CONVERSATION ID", "DATE", "CONTENT"]
                .map(|column| row.get(column).and_then(Value::as_str).unwrap_or(""));
            if said.iter().all(|value| value.is_empty()) {
                return row_id(table, row, None);
            }
            let alike = alike.entry(said).or_default();
            let n = alike.iter().position(|r| *r == row).unwrap_or_else(|| {
                alike.push(row);
                alike.len() - 1
            });
            let [conversation, date, content] = said;
            ns_id(&format!(
                "{table}\u{0}{conversation}\u{0}{date}\u{0}{content}\u{0}{n}"
            ))
        })
        .collect()
}

/// A rung: a build before it keyed a message by a hash of its whole row.
pub async fn rekey_messages(conn: &mut SqliteConnection) -> Result<()> {
    for table in message_tables() {
        if !datalib_etl::doltlite_raw::table_exists(&mut *conn, table).await? {
            continue;
        }
        // Audited: `table` is one of this crate's own names.
        let stored: Vec<(String, String)> = Sql::dynamic(
            sql_id!("linkedin.migrate.read_messages"),
            format!("SELECT id, json(payload) FROM {table} WHERE payload IS NOT NULL ORDER BY id"),
        )
        .query_as()
        .fetch_all(&mut *conn)
        .await
        .with_context(|| format!("read {table}"))?;
        let rows = stored
            .iter()
            .map(|(_, payload)| Ok(serde_json::from_str(payload)?))
            .collect::<Result<Vec<Value>>>()?;
        for ((old, _), new) in stored.iter().zip(message_ids(table, &rows)) {
            Sql::dynamic(
                sql_id!("linkedin.migrate.rekey_message"),
                format!("UPDATE {table} SET id = ? WHERE id = ?"),
            )
            .query()
            .bind(new)
            .bind(old)
            .execute(&mut *conn)
            .await
            .with_context(|| format!("rekey {table}"))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn message(date: &str, content: &str, from: &str, folder: &str) -> Value {
        json!({
            "CONVERSATION ID": "c1", "DATE": date, "CONTENT": content,
            "FROM": from, "FOLDER": folder,
        })
    }

    #[test]
    fn a_message_keeps_its_id_when_the_rest_of_its_row_changes() {
        let before = [
            message("1", "Engage.", "Jean-Luc Picard", "INBOX"),
            message("2", "Engage.", "Jean-Luc Picard", "INBOX"),
            message("2", "Aye.", "Data", "INBOX"),
        ];
        let after = [
            message("2", "Aye.", "Lt. Cmdr. Data", "ARCHIVE"),
            message("2", "Engage.", "Captain Picard", "ARCHIVE"),
            message("1", "Engage.", "Captain Picard", "ARCHIVE"),
        ];
        for table in message_tables() {
            let (before, mut after) = (message_ids(table, &before), message_ids(table, &after));
            after.reverse();
            assert_eq!(before, after, "{table}");
            assert_ne!(before[0], before[1], "another time");
            assert_ne!(before[1], before[2], "other words");
        }
        assert_ne!(
            message_ids("messages", &before),
            message_ids("guide_messages", &before)
        );
    }

    /// Two people can say one thing in one second; a row the file holds
    /// twice is still one row.
    #[test]
    fn rows_alike_in_all_three_are_told_apart_by_their_place() {
        let (riker, worf) = (
            message("1", "Aye.", "Riker", "INBOX"),
            message("1", "Aye.", "Worf", "INBOX"),
        );
        let ids = message_ids("messages", &[riker.clone(), worf, riker]);
        assert_ne!(ids[0], ids[1]);
        assert_eq!(ids[0], ids[2]);
    }

    #[test]
    fn a_row_with_none_of_the_three_is_keyed_by_all_of_it() {
        let ids = message_ids("messages", &[json!({"A": "1"}), json!({"A": "2"})]);
        assert_ne!(ids[0], ids[1]);
        assert_eq!(ids[1], message_ids("messages", &[json!({"A": "2"})])[0]);
    }
}
