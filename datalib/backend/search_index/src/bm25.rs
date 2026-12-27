//! FTS5's own `bm25()`, with each phrase's rows counted once for a
//! connection. `bm25()` counts them for every statement, reading the whole
//! list of the rows that hold a word, and a search asks several statements
//! of the same words: finding a message that holds fourteen of them took
//! 6 ms, and scoring it 120.
//!
//! The formula and its constants are those of `fts5Bm25Function` in
//! SQLite, which is in the public domain.

use std::collections::{hash_map::Entry, HashMap};
use std::ffi::{c_int, c_void};
use std::sync::{Mutex, PoisonError};

use libsqlite3_sys as ffi;
use sqlx::sqlite::SqliteConnection;

/// Which of a query's phrases are asked of a row's own words alone, its
/// title and body, and which of its context too. FTS5 counts a phrase's
/// rows in the columns it is asked of and does not say which those are, so
/// the query's writer does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnPhrases {
    None = 0,
    /// The query is its phrases twice over, the second time of the row's
    /// own words.
    SecondHalf = 1,
    All = 2,
}

impl OwnPhrases {
    fn from_sql(value: i64) -> Option<OwnPhrases> {
        [Self::None, Self::SecondHalf, Self::All]
            .into_iter()
            .find(|own| *own as i64 == value)
    }

    fn holds(self, phrase: usize, phrases: usize) -> bool {
        match self {
            OwnPhrases::None => false,
            OwnPhrases::SecondHalf => phrase >= phrases / 2,
            OwnPhrases::All => true,
        }
    }
}

/// A phrase's words, and whether it is asked of a row's own words alone.
type Phrase = (Vec<Vec<u8>>, bool);

/// How many rows hold each phrase asked for on a connection.
#[derive(Default)]
struct Counts {
    /// The rows the table held when these were counted: once it holds
    /// another number, they are counted again.
    rows: i64,
    holding: HashMap<Phrase, i64>,
}

impl Counts {
    /// How many of the table's `rows` hold `phrase`: `count` answers the
    /// first time it is asked for.
    fn holding<E>(
        &mut self,
        rows: i64,
        phrase: Phrase,
        count: impl FnOnce() -> Result<i64, E>,
    ) -> Result<i64, E> {
        if self.rows != rows {
            *self = Counts {
                rows,
                holding: HashMap::new(),
            };
        }
        match self.holding.entry(phrase) {
            Entry::Occupied(held) => Ok(*held.get()),
            Entry::Vacant(free) => Ok(*free.insert(count()?)),
        }
    }
}

/// What a statement's rows are scored with.
struct Weights {
    average_words: f64,
    idf: Vec<f64>,
}

/// Lets statements on `conn` call `bm25_counted_once(table, own, weight…)`:
/// `bm25(table, weight…)` for a query whose phrases are `own`, an
/// [`OwnPhrases`]. No phrase of the query may be a prefix (`"wa"*`), which
/// this would take for the whole word.
pub async fn register(conn: &mut SqliteConnection) -> Result<(), sqlx::Error> {
    let mut handle = conn.lock_handle().await?;
    let db = handle.as_raw_handle().as_ptr();
    // SAFETY: `db` is the live connection sqlx just lent us.
    let rc = unsafe { create_function(db) };
    if rc == ffi::SQLITE_OK {
        Ok(())
    } else {
        Err(sqlx::Error::Configuration(
            format!("add bm25_counted_once to the connection: sqlite rc {rc}").into(),
        ))
    }
}

/// # Safety
/// `db` is a live connection no one else is using.
unsafe fn create_function(db: *mut ffi::sqlite3) -> c_int {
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
    let counts = Box::into_raw(Box::new(Mutex::new(Counts::default())));
    let rc = create(
        api,
        c"bm25_counted_once".as_ptr(),
        counts.cast(),
        Some(bm25_counted_once),
        Some(free::<Mutex<Counts>>),
    );
    if rc != ffi::SQLITE_OK {
        // FTS5 keeps, and frees, only what it registered.
        drop(Box::from_raw(counts));
    }
    rc
}

/// # Safety
/// `it` is a `Box<T>` given up with `Box::into_raw`, and this is its last use.
unsafe extern "C" fn free<T>(it: *mut c_void) {
    drop(Box::from_raw(it.cast::<T>()));
}

/// # Safety
/// FTS5 calls this, for a row its statement matched.
unsafe extern "C" fn bm25_counted_once(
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
/// `values` are the live arguments of the call `row` is of.
unsafe fn score(row: &Row, values: &[*mut ffi::sqlite3_value]) -> Result<f64, c_int> {
    const K1: f64 = 1.2;
    const B: f64 = 0.75;
    let Some((own, column_weights)) = values.split_first() else {
        return Err(ffi::SQLITE_MISUSE);
    };
    let weights = match row.kept::<Weights>()? {
        Some(weights) => weights,
        None => {
            let own = OwnPhrases::from_sql(ffi::sqlite3_value_int64(*own));
            row.keep(row.weights(own.ok_or(ffi::SQLITE_MISUSE)?)?)?
        }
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
/// have is `SQLITE_ERROR`; the last two came with its version 3.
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
    unsafe fn weights(&self, own: OwnPhrases) -> Result<Weights, c_int> {
        let mut rows = 0;
        done(self.api.xRowCount.ok_or(MISSING)?(self.fts, &mut rows))?;
        let mut words = 0;
        done(self.api.xColumnTotalSize.ok_or(MISSING)?(
            self.fts, -1, &mut words,
        ))?;
        let app = self.api.xUserData.ok_or(MISSING)?(self.fts);
        let counts = &*app.cast::<Mutex<Counts>>();
        let mut counts = counts.lock().unwrap_or_else(PoisonError::into_inner);
        let phrases = self.api.xPhraseCount.ok_or(MISSING)?(self.fts);
        let phrases = usize::try_from(phrases).map_err(|_| MISSING)?;
        let idf = (0..phrases)
            .map(|i| {
                let phrase = (self.phrase(i)?, own.holds(i, phrases));
                let holding = counts.holding(rows, phrase, || self.count(i))?;
                Ok(idf(rows, holding))
            })
            .collect::<Result<_, c_int>>()?;
        Ok(Weights {
            average_words: words as f64 / rows as f64,
            idf,
        })
    }

    unsafe fn phrase(&self, phrase: usize) -> Result<Vec<Vec<u8>>, c_int> {
        let word_at = self.api.xQueryToken.ok_or(MISSING)?;
        let words = self.api.xPhraseSize.ok_or(MISSING)?(self.fts, phrase as c_int);
        (0..words)
            .map(|i| {
                let (mut word, mut bytes) = (std::ptr::null(), 0);
                done(word_at(self.fts, phrase as c_int, i, &mut word, &mut bytes))?;
                let bytes = usize::try_from(bytes).map_err(|_| MISSING)?;
                Ok(std::slice::from_raw_parts(word.cast::<u8>(), bytes).to_vec())
            })
            .collect()
    }

    /// The rows holding a phrase, found by reading the list of them.
    unsafe fn count(&self, phrase: usize) -> Result<i64, c_int> {
        unsafe extern "C" fn one_more(
            _: *const ffi::Fts5ExtensionApi,
            _: *mut ffi::Fts5Context,
            count: *mut c_void,
        ) -> c_int {
            *count.cast::<i64>() += 1;
            ffi::SQLITE_OK
        }
        let mut count = 0i64;
        done(self.api.xQueryPhrase.ok_or(MISSING)?(
            self.fts,
            phrase as c_int,
            (&raw mut count).cast(),
            Some(one_more),
        ))?;
        Ok(count)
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

    use crate::read::WordsQuery;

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

    async fn scores(conn: &mut SqliteConnection, query: &WordsQuery) -> Vec<(i64, f64, f64)> {
        Sql::dynamic(
            test_sql_id!(),
            "SELECT rowid, bm25(search_fts, 2.0, 1.0, 0.3), \
                    bm25_counted_once(search_fts, ?2, 2.0, 1.0, 0.3) \
               FROM search_fts WHERE search_fts MATCH ?1 ORDER BY rowid",
        )
        .query_as()
        .bind(&query.text)
        .bind(query.own as i64)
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

    fn quoted(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| format!("\"{w}\"")).collect()
    }

    /// Every query a search writes, one after another on one connection as
    /// a search asks them, scores as FTS5's own function does: the counts
    /// kept of a word asked of every column are not used for the same word
    /// asked of two.
    #[tokio::test]
    async fn every_query_scores_as_bm25_does() {
        let mut conn = index_of(&ROWS).await;
        let words = quoted(&["warp", "core", "the"]);
        let spelled = [
            r#"("warp core" OR "core breach")"#.to_string(),
            "\"the\"".into(),
        ];
        let queries = [
            WordsQuery::every(&words).unwrap(),
            WordsQuery::every(&quoted(&["warp core"])).unwrap(),
            WordsQuery::with_context(&words[0]),
            WordsQuery::with_context(&words[2]),
            WordsQuery::any_own(&words),
            WordsQuery::every(&spelled).unwrap(),
        ];
        for query in &queries {
            let found = scores(&mut conn, query).await;
            assert!(!found.is_empty(), "{query:?} finds nothing");
            for (row, theirs, ours) in found {
                assert!(
                    (theirs - ours).abs() < 1e-12,
                    "row {row} of {query:?}: bm25 {theirs}, counted once {ours}"
                );
            }
        }
    }

    /// A phrase is counted once, which is all this module is for, and
    /// again only for other columns or once the table holds other rows.
    #[test]
    fn a_phrase_is_counted_once() {
        let mut counts = Counts::default();
        let warp = |own| (vec![b"warp".to_vec()], own);
        let counted = std::cell::Cell::new(0);
        let mut ask = |rows, own| {
            let count = || {
                counted.set(counted.get() + 1);
                Ok::<_, ()>(counted.get())
            };
            counts.holding(rows, warp(own), count).unwrap()
        };
        assert_eq!([ask(7, false), ask(7, false)], [1, 1]);
        assert_eq!([ask(7, true), ask(7, false)], [2, 1]);
        assert_eq!([ask(8, false), ask(8, false)], [3, 3]);
    }

    /// A row written on the connection moves every word's count.
    #[tokio::test]
    async fn a_table_that_grew_is_counted_again() {
        let mut conn = index_of(&ROWS).await;
        let query = WordsQuery::with_context("\"tea\"");
        let before = scores(&mut conn, &query).await;
        run(
            &mut conn,
            "INSERT INTO search_fts (title, body, context) VALUES ('', 'more tea', '')",
        )
        .await;
        let after = scores(&mut conn, &query).await;
        assert_ne!(before[0].2, after[0].2);
        for (_, theirs, ours) in after {
            assert!((theirs - ours).abs() < 1e-12, "{theirs} {ours}");
        }
    }
}
