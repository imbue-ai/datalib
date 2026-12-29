//! FTS5's own `bm25()`, given how many rows hold each phrase. `bm25()`
//! counts them itself for every statement, reading the whole list of the
//! rows that hold a word, and a search asks several statements of the same
//! words: finding a message that holds fourteen of them took 6 ms, and
//! scoring it 120. [`WordCounts`] keeps the counts from one search to the
//! next.
//!
//! The formula and its constants are those of `fts5Bm25Function` in
//! SQLite, which is in the public domain.

use std::collections::HashMap;
use std::ffi::{c_int, c_void, CStr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use libsqlite3_sys as ffi;
use sqlx::sqlite::SqliteConnection;

/// How many of the index's rows each FTS5 query matches, kept across the
/// readers of one index until a write raises its generation.
#[derive(Debug, Clone, Default)]
pub struct WordCounts(Arc<Mutex<Counts>>);

#[derive(Debug, Default)]
struct Counts {
    generation: i64,
    matching: HashMap<String, i64>,
}

impl WordCounts {
    pub(crate) fn get(&self, generation: i64, query: &str) -> Option<i64> {
        self.at(generation).matching.get(query).copied()
    }

    pub(crate) fn put(&self, generation: i64, query: &str, rows: i64) {
        self.at(generation).matching.insert(query.into(), rows);
    }

    fn at(&self, generation: i64) -> MutexGuard<'_, Counts> {
        let mut counts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if counts.generation != generation {
            *counts = Counts {
                generation,
                matching: HashMap::new(),
            };
        }
        counts
    }
}

/// What a statement's rows are scored with.
struct Weights {
    average_words: f64,
    idf: Vec<f64>,
}

/// Lets statements on `conn` call, of the row they matched:
///
/// - `bm25_counted(table, counts, weight…)`: `bm25(table, weight…)`, where
///   `counts` is a JSON array of how many rows hold each of the query's
///   phrases, in the order the query names them;
/// - `in_own_words(table)`: whether one of the query's phrases is in its
///   title or body, not only its context.
pub async fn register(conn: &mut SqliteConnection) -> Result<(), sqlx::Error> {
    let mut handle = conn.lock_handle().await?;
    let db = handle.as_raw_handle().as_ptr();
    // SAFETY: `db` is the live connection sqlx just lent us.
    let rc = unsafe { create_functions(db) };
    if rc == ffi::SQLITE_OK {
        Ok(())
    } else {
        Err(sqlx::Error::Configuration(
            format!("add bm25_counted to the connection: sqlite rc {rc}").into(),
        ))
    }
}

/// # Safety
/// `db` is a live connection no one else is using.
unsafe fn create_functions(db: *mut ffi::sqlite3) -> c_int {
    let mut api: *mut ffi::fts5_api = std::ptr::null_mut();
    let mut statement = std::ptr::null_mut();
    // The one way FTS5 hands out its API: a statement that writes it where
    // a bound pointer says. sqlx cannot bind one, so the name `sql!` would
    // give the statement is written out.
    let mut rc = ffi::sqlite3_prepare_v2(
        db,
        c"/* sql:search_index.bm25.read_fts5_api */ SELECT fts5(?1)".as_ptr(),
        -1,
        &mut statement,
        std::ptr::null_mut(),
    );
    if rc == ffi::SQLITE_OK {
        ffi::sqlite3_bind_pointer(
            statement,
            1,
            (&raw mut api).cast(),
            c"fts5_api_ptr".as_ptr(),
            None,
        );
        ffi::sqlite3_step(statement);
        rc = ffi::sqlite3_finalize(statement);
    }
    if rc != ffi::SQLITE_OK {
        return rc;
    }
    let Some(create) = api.as_ref().and_then(|api| api.xCreateFunction) else {
        return ffi::SQLITE_ERROR;
    };
    let functions: [(&CStr, ffi::fts5_extension_function); 2] = [
        (c"bm25_counted", Some(bm25_counted)),
        (c"in_own_words", Some(in_own_words)),
    ];
    for (name, function) in functions {
        let rc = create(api, name.as_ptr(), std::ptr::null_mut(), function, None);
        if rc != ffi::SQLITE_OK {
            return rc;
        }
    }
    ffi::SQLITE_OK
}

/// # Safety
/// `it` is a `Box<T>` given up with `Box::into_raw`, and this is its last use.
unsafe extern "C" fn free<T>(it: *mut c_void) {
    drop(Box::from_raw(it.cast::<T>()));
}

/// # Safety
/// FTS5 calls this, for a row its statement matched.
unsafe extern "C" fn bm25_counted(
    api: *const ffi::Fts5ExtensionApi,
    fts: *mut ffi::Fts5Context,
    ctx: *mut ffi::sqlite3_context,
    args: c_int,
    values: *mut *mut ffi::sqlite3_value,
) {
    let row = Row { api: &*api, fts };
    let values = match usize::try_from(args) {
        Ok(n) if n > 0 => std::slice::from_raw_parts(values, n),
        _ => &[],
    };
    match score(&row, values) {
        Ok(score) => ffi::sqlite3_result_double(ctx, -score),
        Err(rc) => ffi::sqlite3_result_error_code(ctx, rc),
    }
}

/// # Safety
/// FTS5 calls this, for a row its statement matched.
unsafe extern "C" fn in_own_words(
    api: *const ffi::Fts5ExtensionApi,
    fts: *mut ffi::Fts5Context,
    ctx: *mut ffi::sqlite3_context,
    _: c_int,
    _: *mut *mut ffi::sqlite3_value,
) {
    let row = Row { api: &*api, fts };
    let own = || -> Result<bool, c_int> {
        for at in 0..row.instances()? {
            if row.instance(at)?.1 < CONTEXT {
                return Ok(true);
            }
        }
        Ok(false)
    };
    match own() {
        Ok(own) => ffi::sqlite3_result_int(ctx, own.into()),
        Err(rc) => ffi::sqlite3_result_error_code(ctx, rc),
    }
}

/// `search_fts`'s columns are the row's title, its body and its context.
const CONTEXT: usize = 2;

/// # Safety
/// `values` are the live arguments of the call `row` is of.
unsafe fn score(row: &Row, values: &[*mut ffi::sqlite3_value]) -> Result<f64, c_int> {
    const K1: f64 = 1.2;
    const B: f64 = 0.75;
    let Some((counts, column_weights)) = values.split_first() else {
        return Err(ffi::SQLITE_MISMATCH);
    };
    let weights = match row.kept::<Weights>()? {
        Some(weights) => weights,
        None => row.keep(row.weights(&counts_in(*counts)?)?)?,
    };
    let mut said = vec![0.0; weights.idf.len()];
    for at in 0..row.instances()? {
        let (phrase, column) = row.instance(at)?;
        let weight = column_weights
            .get(column)
            .map_or(1.0, |v| ffi::sqlite3_value_double(*v));
        *said.get_mut(phrase).ok_or(ffi::SQLITE_ERROR)? += weight;
    }
    let length = row.words()? / weights.average_words;
    Ok(said
        .iter()
        .zip(&weights.idf)
        .map(|(said, idf)| idf * ((said * (K1 + 1.0)) / (said + K1 * (1.0 - B + B * length))))
        .sum())
}

/// # Safety
/// `value` is a live argument of the call being answered.
unsafe fn counts_in(value: *mut ffi::sqlite3_value) -> Result<Vec<i64>, c_int> {
    let text = ffi::sqlite3_value_text(value);
    if text.is_null() {
        return Err(ffi::SQLITE_MISMATCH);
    }
    serde_json::from_slice(CStr::from_ptr(text.cast()).to_bytes()).map_err(|_| ffi::SQLITE_MISMATCH)
}

/// How much a phrase `holding` of `rows` rows hold says about one of them.
/// FTS5's floor keeps a phrase most rows hold from counting against them.
fn idf(rows: i64, holding: i64) -> f64 {
    let idf = ((rows as f64 - holding as f64 + 0.5) / (holding as f64 + 0.5)).ln();
    if idf > 0.0 {
        idf
    } else {
        1e-6
    }
}

/// The row a call is for, asked through FTS5's API. A method FTS5 does not
/// have is `SQLITE_ERROR`.
struct Row<'a> {
    api: &'a ffi::Fts5ExtensionApi,
    fts: *mut ffi::Fts5Context,
}

fn done(rc: c_int) -> Result<(), c_int> {
    if rc == ffi::SQLITE_OK {
        Ok(())
    } else {
        Err(rc)
    }
}

const MISSING: c_int = ffi::SQLITE_ERROR;

/// # Safety
/// Of every method: `api` and `fts` are those of the call FTS5 is making.
impl<'a> Row<'a> {
    unsafe fn weights(&self, counts: &[i64]) -> Result<Weights, c_int> {
        let phrases = self.api.xPhraseCount.ok_or(MISSING)?(self.fts);
        if usize::try_from(phrases) != Ok(counts.len()) {
            return Err(ffi::SQLITE_MISMATCH);
        }
        let mut rows = 0;
        done(self.api.xRowCount.ok_or(MISSING)?(self.fts, &mut rows))?;
        let mut words = 0;
        done(self.api.xColumnTotalSize.ok_or(MISSING)?(
            self.fts, -1, &mut words,
        ))?;
        Ok(Weights {
            average_words: words as f64 / rows as f64,
            idf: counts.iter().map(|holding| idf(rows, *holding)).collect(),
        })
    }

    /// What [`Row::keep`] kept for this statement.
    unsafe fn kept<T>(&self) -> Result<Option<&'a T>, c_int> {
        let kept = self.api.xGetAuxdata.ok_or(MISSING)?(self.fts, 0);
        Ok(kept.cast::<T>().as_ref())
    }

    unsafe fn keep<T>(&self, it: T) -> Result<&'a T, c_int> {
        let it = Box::into_raw(Box::new(it));
        // FTS5 frees it with the statement, or at once if it can't keep it.
        done(self.api.xSetAuxdata.ok_or(MISSING)?(
            self.fts,
            it.cast(),
            Some(free::<T>),
        ))?;
        Ok(&*it)
    }

    unsafe fn instances(&self) -> Result<c_int, c_int> {
        let mut n = 0;
        done(self.api.xInstCount.ok_or(MISSING)?(self.fts, &mut n))?;
        Ok(n)
    }

    /// The phrase an instance is of, and the column it is in.
    unsafe fn instance(&self, at: c_int) -> Result<(usize, usize), c_int> {
        let (mut phrase, mut column, mut offset) = (0, 0, 0);
        done(self.api.xInst.ok_or(MISSING)?(
            self.fts,
            at,
            &mut phrase,
            &mut column,
            &mut offset,
        ))?;
        let index = |i: c_int| usize::try_from(i).map_err(|_| MISSING);
        Ok((index(phrase)?, index(column)?))
    }

    unsafe fn words(&self) -> Result<f64, c_int> {
        let mut words = 0;
        done(self.api.xColumnSize.ok_or(MISSING)?(
            self.fts, -1, &mut words,
        ))?;
        Ok(f64::from(words))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use datalib_sql::{test_sql_id, Sql};
    use sqlx::Connection;

    use crate::read::{Term, WordsQuery};

    async fn index_of(rows: &[(&str, &str, &str)]) -> SqliteConnection {
        let mut conn = SqliteConnection::connect("sqlite::memory:").await.unwrap();
        let ddl = crate::store::DDL.iter().find(|d| d.contains("USING fts5"));
        run(&mut conn, ddl.unwrap()).await;
        for (title, body, context) in rows {
            Sql::dynamic(
                test_sql_id!(),
                "INSERT INTO search_fts (title, body, context) VALUES (?, ?, ?)",
            )
            .query()
            .bind(title)
            .bind(body)
            .bind(context)
            .execute(&mut conn)
            .await
            .unwrap();
        }
        register(&mut conn).await.unwrap();
        conn
    }

    async fn run(conn: &mut SqliteConnection, text: &str) {
        Sql::dynamic(test_sql_id!(), text)
            .query()
            .execute(conn)
            .await
            .unwrap();
    }

    async fn counts(conn: &mut SqliteConnection, query: &WordsQuery) -> Vec<i64> {
        let mut counts = Vec::new();
        for phrase in &query.phrases {
            let held = Sql::dynamic(
                test_sql_id!(),
                "SELECT count(*) FROM search_fts WHERE search_fts MATCH ?",
            );
            counts.push(
                held.query_scalar()
                    .bind(phrase)
                    .fetch_one(&mut *conn)
                    .await
                    .unwrap(),
            );
        }
        counts
    }

    async fn scores(conn: &mut SqliteConnection, query: &WordsQuery) -> Vec<(i64, f64, f64)> {
        let counts = counts(conn, query).await;
        Sql::dynamic(
            test_sql_id!(),
            "SELECT rowid, bm25(search_fts, 2.0, 1.0, 0.3), \
                    bm25_counted(search_fts, ?2, 2.0, 1.0, 0.3) \
               FROM search_fts WHERE search_fts MATCH ?1 ORDER BY rowid",
        )
        .query_as()
        .bind(&query.text)
        .bind(serde_json::to_string(&counts).unwrap())
        .fetch_all(conn)
        .await
        .unwrap()
    }

    const ROWS: [(&str, &str, &str); 7] = [
        ("Warp core", "", "Engineering"),
        ("", "the warp core is offline", "Warp core"),
        ("", "the core of the matter", "Warp core"),
        ("", "tea, Earl Grey, hot", "Ten Forward warp"),
        ("", "the bridge", "Bridge"),
        ("", "warp warp warp, said the Traveler", "Bridge"),
        ("", "a warp core breach in the warp core", "Engineering"),
    ];

    fn quoted(words: &[&str]) -> Vec<Term> {
        words.iter().map(|w| format!("\"{w}\"").into()).collect()
    }

    /// Every query a search writes scores as FTS5's own function does,
    /// which finds a query's phrases, and counts them, for itself.
    #[tokio::test]
    async fn every_query_scores_as_bm25_does() {
        let mut conn = index_of(&ROWS).await;
        let words = quoted(&["warp", "core", "the"]);
        let spelled = [
            Term::any_of(vec![r#""warp core""#.into(), r#""core breach""#.into()]),
            "\"the\"".to_string().into(),
        ];
        let queries = [
            WordsQuery::every(&words).unwrap(),
            WordsQuery::every(&quoted(&["warp core"])).unwrap(),
            WordsQuery::every(&spelled).unwrap(),
            WordsQuery::every(&spelled[..1]).unwrap(),
            WordsQuery::with_context(&words[0]),
            WordsQuery::with_context(&words[2]),
            WordsQuery::with_context(&spelled[0]),
        ];
        for query in &queries {
            let found = scores(&mut conn, query).await;
            assert!(!found.is_empty(), "{query:?} finds nothing");
            for (row, theirs, ours) in found {
                assert!(
                    (theirs - ours).abs() < 1e-12,
                    "row {row} of {query:?}: bm25 {theirs}, given the counts {ours}"
                );
            }
        }
    }

    /// Counts that are not the query's own would score it quietly wrong.
    #[tokio::test]
    async fn counts_of_another_query_are_refused() {
        let mut conn = index_of(&ROWS).await;
        let asked = Sql::dynamic(
            test_sql_id!(),
            "SELECT bm25_counted(search_fts, '[1]', 2.0, 1.0, 0.3) \
               FROM search_fts WHERE search_fts MATCH '\"warp\" OR \"core\"'",
        );
        let scored = asked.query_scalar::<f64>().fetch_all(&mut conn).await;
        assert!(scored.is_err(), "{scored:?}");
    }

    #[tokio::test]
    async fn a_word_only_in_the_context_is_not_the_rows_own() {
        let mut conn = index_of(&ROWS).await;
        let own: Vec<(i64, bool)> = Sql::dynamic(
            test_sql_id!(),
            "SELECT rowid, in_own_words(search_fts) \
               FROM search_fts WHERE search_fts MATCH '\"warp\"' ORDER BY rowid",
        )
        .query_as()
        .fetch_all(&mut conn)
        .await
        .unwrap();
        assert_eq!(
            own,
            [
                (1, true),
                (2, true),
                (3, false),
                (4, false),
                (6, true),
                (7, true)
            ]
        );
    }

    #[test]
    fn counts_are_kept_until_the_index_is_written() {
        let counts = WordCounts::default();
        counts.put(1, "\"warp\"", 7);
        assert_eq!(counts.clone().get(1, "\"warp\""), Some(7));
        assert_eq!(counts.get(1, "\"core\""), None);
        assert_eq!(counts.get(2, "\"warp\""), None);
    }
}
