//! `account`: the account a source's download is signed in as, in the
//! one shape every raw store that records it shares. One row, keyed by
//! upstream's id for the account, its payload what upstream answered,
//! with the usual sidecar. A source signed in as another account
//! replaces the row.

use anyhow::{bail, Context, Result};
use datalib_etl_macros::WirePayloadRow;
use datalib_sql::{sql, sql_id, Sql};
use datalib_time::IsoOffsetTimestamp;
use serde_json::Value;
use sqlx::{Sqlite, SqliteConnection, SqlitePool, Transaction};

use crate::bulk::bulk_upsert_first_seen_in_tx;
use crate::doltlite_raw::{self as dr, quote_ident, WirePayload, WirePayloadRow as _};
use crate::download_problems::ProblemKey;
use crate::key_range::prefix_end;
use datalib_problems::ProblemRow;

pub const TABLE: &str = "account";

#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "account")]
pub struct AccountRow {
    pub id_and_payload: WirePayload,
}

/// Store `payload` as the account under upstream's `id` for it, and
/// delete any other. The account is asked for every run, so its sidecar
/// is stamped the first time only and an unchanged one commits nothing;
/// `volatile` is what was split out of `payload` for the sidecar.
pub async fn write(
    tx: &mut Transaction<'_, Sqlite>,
    id: &str,
    payload: &impl serde::Serialize,
    volatile: Option<&Value>,
    now: &IsoOffsetTimestamp,
) -> Result<()> {
    if id.is_empty() {
        bail!("the account names no id");
    }
    let row = AccountRow {
        id_and_payload: WirePayload {
            id: id.to_string(),
            payload: serde_json::to_string(payload).context("serialize the account")?,
        },
    };
    bulk_upsert_first_seen_in_tx(tx, &[row], now).await?;
    if let Some(volatile) = volatile {
        dr::set_volatile_payloads_in_tx(tx, TABLE, &[(id, volatile)]).await?;
    }
    for sql in [
        sql!(
            "etl.account.delete_other_sidecars",
            "DELETE FROM account_bookkeeping WHERE id <> ?"
        ),
        sql!(
            "etl.account.delete_others",
            "DELETE FROM account WHERE id <> ?"
        ),
    ] {
        sql.query()
            .bind(id)
            .execute(&mut **tx)
            .await
            .context("delete the account signed in before")?;
    }
    Ok(())
}

/// The account's id and payload; `None` before a run has stored one.
pub async fn load(pool: &SqlitePool) -> Result<Option<(String, Value)>> {
    let row: Option<(String, String)> = sql!(
        "etl.account.read",
        "SELECT id, json(payload) FROM account WHERE payload IS NOT NULL ORDER BY id LIMIT 1"
    )
    .query_as()
    .fetch_optional(pool)
    .await
    .context("read the account")?;
    row.map(|(id, payload)| {
        let payload = serde_json::from_str(&payload)
            .with_context(|| format!("account {id}: the payload does not parse"))?;
        Ok((id, payload))
    })
    .transpose()
}

/// For a rung: the rows of `from`, the table a source kept its account
/// in, move to `account`, which keeps only their `id` and `payload`, and
/// its sidecar is renamed to `account`'s; `from` and the indexes on it
/// are dropped, and its problems are keyed by the new table.
pub async fn carry_into_account(conn: &mut SqliteConnection, from: &str) -> Result<()> {
    if !dr::table_exists(&mut *conn, from).await? {
        return Ok(());
    }
    let (table, sidecar) = (
        quote_ident(from),
        quote_ident(&format!("{from}_bookkeeping")),
    );
    // Audited: the names are quoted.
    for statement in [
        AccountRow::ddl(),
        format!("INSERT INTO account (id, payload) SELECT id, payload FROM {table}"),
        format!("DROP TABLE {table}"),
        format!("ALTER TABLE {sidecar} RENAME TO account_bookkeeping"),
    ] {
        Sql::dynamic(sql_id!("etl.account.carry_into_account"), statement.clone())
            .query()
            .execute(&mut *conn)
            .await
            .with_context(|| format!("carry the account: {statement}"))?;
    }
    rekey_problems(conn, from, None).await
}

/// For a rung: the row a source keyed by the literal `me` takes the
/// value of its payload's `field` as its id, with its sidecar and its
/// `problems` rows.
pub async fn rekey_me(conn: &mut SqliteConnection, field: &str) -> Result<()> {
    if !dr::table_exists(&mut *conn, TABLE).await? {
        return Ok(());
    }
    let id: Option<Option<String>> = sql!(
        "etl.account.read_key_of_me",
        "SELECT json_extract(payload, '$.' || ?) FROM account WHERE id = 'me'"
    )
    .query_scalar()
    .bind(field)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(id) = id else { return Ok(()) };
    let id = id.with_context(|| format!("account me: the payload has no {field}"))?;
    let id = id.as_str();
    for sql in [
        sql!(
            "etl.account.rekey_me",
            "UPDATE account SET id = ? WHERE id = 'me'"
        ),
        sql!(
            "etl.account.rekey_me_sidecar",
            "UPDATE account_bookkeeping SET id = ? WHERE id = 'me'"
        ),
    ] {
        sql.query().bind(id).execute(&mut *conn).await?;
    }
    rekey_problems(conn, TABLE, Some(id)).await
}

/// Each problem keyed `<from>:<id>` is keyed `account:<id>`; given `me`,
/// only the one keyed `<from>:me`, which is keyed `account:<me>`.
async fn rekey_problems(conn: &mut SqliteConnection, from: &str, me: Option<&str>) -> Result<()> {
    if !dr::table_exists(&mut *conn, "problems").await? {
        return Ok(());
    }
    let prefix = ProblemKey::records_of(from);
    let end = prefix_end(&prefix).context("a prefix with an end")?;
    let rows = sql!(
        "etl.account.list_problems_of_table",
        "SELECT * FROM problems WHERE scope_key >= ? AND scope_key < ?"
    )
    .query()
    .bind(&prefix)
    .bind(&end)
    .fetch_all(&mut *conn)
    .await?;
    for r in &rows {
        let row = ProblemRow::from_row(r)?;
        let id = match (&row.scope_key[prefix.len()..], me) {
            (id, None) => id,
            ("me", Some(me)) => me,
            _ => continue,
        };
        let new = row.clone().rekeyed(ProblemKey::record(TABLE, id).as_str());
        sql!(
            "etl.account.rekey_problem",
            "UPDATE OR REPLACE problems SET problem_uuid = ?, scope_key = ? WHERE problem_uuid = ?"
        )
        .query()
        .bind(&new.problem_uuid)
        .bind(&new.scope_key)
        .bind(&row.problem_uuid)
        .execute(&mut *conn)
        .await
        .with_context(|| format!("rekey the problem of {}", row.scope_key))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doltlite_raw::{bookkeeping_ddl_for, commit_run, open, open_migrating, Migration};
    use datalib_sql::{test_sql, test_sql_id};

    async fn new_store(path: &std::path::Path) -> SqlitePool {
        let ddl = [AccountRow::ddl(), bookkeeping_ddl_for(TABLE)];
        let ddl: Vec<&str> = ddl.iter().map(String::as_str).collect();
        open(path, &ddl).await.unwrap()
    }

    async fn strings(pool: &SqlitePool, sql: Sql) -> Vec<String> {
        sql.query_scalar().fetch_all(pool).await.unwrap()
    }

    /// The forges', Notion's and Granola's rungs: each keeps the account,
    /// its sidecar and its problem under the key upstream gives it, the
    /// problem's id minted from its new key, and leaves only `id` and
    /// `payload`, no old table and no index named for one.
    #[tokio::test]
    async fn a_rung_carries_the_account_with_its_sidecar_and_its_problem() {
        let account = AccountRow::ddl();
        let account_sidecar = bookkeeping_ddl_for(TABLE);
        let old_sidecar = bookkeeping_ddl_for("self_identity");
        let old = "CREATE TABLE IF NOT EXISTS self_identity (id TEXT PRIMARY KEY, \
                   payload TEXT NULL, login TEXT NULL)";
        let index = "CREATE INDEX IF NOT EXISTS self_identity_login ON self_identity(login)";
        let rung = |name, apply| Migration {
            version: 1,
            name,
            apply,
        };
        let cases = [
            (
                "1701",
                vec![old, old_sidecar.as_str(), index],
                r#"INSERT INTO self_identity VALUES ('1701', jsonb('{"id": 1701}'), 'picard')"#,
                rung("the forges'", |c| {
                    Box::pin(carry_into_account(c, "self_identity"))
                }),
                "self_identity",
                "1701",
            ),
            (
                "me",
                vec![old, old_sidecar.as_str(), index],
                r#"INSERT INTO self_identity VALUES ('me', jsonb('{"id": "b1"}'), NULL)"#,
                rung("Notion's", |c| {
                    Box::pin(async move {
                        carry_into_account(c, "self_identity").await?;
                        rekey_me(c, "id").await
                    })
                }),
                "self_identity",
                "b1",
            ),
            (
                "me",
                vec![account.as_str(), account_sidecar.as_str()],
                r#"INSERT INTO account VALUES ('me', jsonb('{"email": "picard@enterprise"}'))"#,
                rung("Granola's", |c| Box::pin(rekey_me(c, "email"))),
                TABLE,
                "picard@enterprise",
            ),
        ];
        for (old_id, ddl, row, rung, table, want) in cases {
            let d = tempfile::tempdir().unwrap();
            let p = d.path().join("raw.doltlite_db");
            let pool = open(&p, &ddl).await.unwrap();
            let problem = |uuid: &str, key: &str| {
                format!(
                    "INSERT INTO problems (problem_uuid, source_id, stage, severity, outcome, \
                     reason, scope_kind, scope_key, sample, first_seen_at_utc, changed_at_utc) \
                     VALUES ('{uuid}', '', 'fetch', 'warning', 'ok', 'not_found', 'entity', \
                     '{key}', 'gone', '2364-04-01', '2364-04-01')"
                )
            };
            for statement in [
                row.to_string(),
                format!(
                    "INSERT INTO {table}_bookkeeping (id, attempt_count, fetched_at_utc) \
                     VALUES ('{old_id}', 0, '2364-04-01T00:00:00')"
                ),
                problem("p1", &format!("{table}:{old_id}")),
                problem("p2", &format!("other:{old_id}")),
            ] {
                Sql::dynamic(test_sql_id!(), statement)
                    .query()
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            commit_run(&pool, "rows").await.unwrap();
            pool.close().await;
            let ddl = [account.as_str(), account_sidecar.as_str()];
            let pool = open_migrating(&p, &ddl, &[rung]).await.expect("the rung");

            let (id, _) = load(&pool).await.unwrap().expect("the account");
            assert_eq!(id, want);
            let columns = test_sql!("SELECT name FROM pragma_table_info('account') ORDER BY cid");
            assert_eq!(strings(&pool, columns).await, ["id", "payload"]);
            let left = test_sql!(
                "SELECT name FROM sqlite_master WHERE tbl_name LIKE 'self_identity%' \
                 OR (type = 'index' AND sql IS NOT NULL AND tbl_name LIKE 'account%')"
            );
            assert_eq!(strings(&pool, left).await, Vec::<String>::new());
            let sidecar = test_sql!(
                "SELECT id FROM account_bookkeeping WHERE fetched_at_utc = '2364-04-01T00:00:00'"
            );
            assert_eq!(strings(&pool, sidecar).await, [want]);
            let keys: Vec<(String, String)> =
                test_sql!("SELECT problem_uuid, scope_key FROM problems ORDER BY scope_key")
                    .query_as()
                    .fetch_all(&pool)
                    .await
                    .unwrap();
            let key = format!("account:{want}");
            let minted = datalib_id::problem_id(
                "",
                "fetch",
                "entity",
                &key,
                None,
                None,
                "not_found",
                None,
                None,
            );
            assert_eq!(
                keys,
                [(minted, key), ("p2".to_string(), format!("other:{old_id}"))],
                "another table's problem is left alone"
            );
            pool.close().await;
        }
    }

    /// A stored account that would not parse read as no account in
    /// ChatGPT, which skipped the check that keeps one account's export
    /// from pruning another's conversations. `1e999` passes SQLite's
    /// `json()` and overflows serde_json's f64.
    #[tokio::test]
    async fn an_account_that_does_not_parse_is_an_error() {
        let d = tempfile::tempdir().unwrap();
        let pool = new_store(&d.path().join("raw.doltlite_db")).await;
        test_sql!(r#"INSERT INTO account VALUES ('u1', '{"id": "u1", "warp": 1e999}')"#)
            .query()
            .execute(&pool)
            .await
            .unwrap();
        let err = load(&pool).await.unwrap_err();
        assert!(format!("{err:#}").contains("account u1"), "{err:#}");
        pool.close().await;
    }

    /// A source signed in as another account keeps that one alone.
    #[tokio::test]
    async fn writing_an_account_replaces_the_one_before() {
        let d = tempfile::tempdir().unwrap();
        let pool = new_store(&d.path().join("raw.doltlite_db")).await;
        let now = datalib_time::parse_strict("2364-04-01T00:00:00+00:00").unwrap();
        let clock = serde_json::json!({"clock": 1});
        for (id, volatile) in [("u1", None), ("u2", Some(&clock))] {
            let mut tx = pool.begin().await.unwrap();
            let payload = serde_json::json!({ "id": id });
            write(&mut tx, id, &payload, volatile, &now).await.unwrap();
            tx.commit().await.unwrap();
        }
        let (id, payload) = load(&pool).await.unwrap().expect("the account");
        assert_eq!(
            (id.as_str(), payload),
            ("u2", serde_json::json!({"id": "u2"}))
        );
        let sidecars: Vec<(String, Option<String>)> =
            test_sql!("SELECT id, json(volatile_payload) FROM account_bookkeeping")
                .query_as()
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(
            sidecars,
            [("u2".to_string(), Some(r#"{"clock":1}"#.to_string()))]
        );
        pool.close().await;
    }
}
