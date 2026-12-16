//! Reading a raw store a page of render units at a time, so what a render
//! holds in memory follows the page and not the size of the source:
//! `docs/dev/data_architecture_parse_and_render.md` §"Memory: a page at
//! a time".

use std::collections::BTreeSet;
use std::ops::Range;

use anyhow::{Context, Result};
use datalib_sql::{sql_id, Sql};
use sqlx::SqlitePool;

/// How much a render holds at once: `render units` per page of rows, and
/// `bytes` of blobs per batch inside a page. A config's `[render_pages]`
/// overrides either.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageSize {
    pub render_units: usize,
    pub bytes: u64,
}

impl PageSize {
    pub const DEFAULT: PageSize = PageSize {
        render_units: 500,
        bytes: 64 * 1024 * 1024,
    };
}

/// `f` to its end, from a render's synchronous code on the step's own
/// runtime.
pub fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(f))
}

/// The raw table and text column whose values are a render's render unit
/// keys, and the index on that column the walk reads.
#[derive(Debug, Clone, Copy)]
pub struct KeyColumn {
    pub table: &'static str,
    pub column: &'static str,
    pub index: &'static str,
}

/// The render unit keys a run renders, a page at a time.
pub struct RenderUnitPages {
    keys: Keys,
    page: usize,
}

enum Keys {
    /// Every key the table holds, in order; `after` is the last key handed out.
    Walk {
        key: KeyColumn,
        after: Option<String>,
        done: bool,
    },
    /// A list the run was handed, sorted.
    Listed(std::vec::IntoIter<String>),
}

impl RenderUnitPages {
    /// Every distinct non-null key in `key`, in order.
    pub fn walk(key: KeyColumn, page: usize) -> Self {
        RenderUnitPages {
            keys: Keys::Walk {
                key,
                after: None,
                done: false,
            },
            page: page.max(1),
        }
    }

    /// `keys`, sorted and each once — a key no row holds any more comes
    /// back too, so the provider can say its render unit built nothing.
    pub fn listed(keys: impl IntoIterator<Item = String>, page: usize) -> Self {
        let sorted: Vec<String> = keys
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        RenderUnitPages {
            keys: Keys::Listed(sorted.into_iter()),
            page: page.max(1),
        }
    }

    /// The next page of keys, or `None` once every key has been handed
    /// out. Each call is one query that is finished before it returns,
    /// so the pool's one connection is free between pages.
    pub async fn next(&mut self, pool: &SqlitePool) -> Result<Option<Vec<String>>> {
        let page = self.page;
        match &mut self.keys {
            Keys::Listed(rest) => {
                let keys: Vec<String> = rest.by_ref().take(page).collect();
                Ok((!keys.is_empty()).then_some(keys))
            }
            Keys::Walk { done: true, .. } => Ok(None),
            Keys::Walk { key, after, done } => {
                let KeyColumn {
                    table,
                    column,
                    index,
                } = *key;
                let keys: Vec<String> = match after {
                    None => {
                        let sql = Sql::dynamic(
                            sql_id!("etl.render.first_page_of_keys"),
                            format!(
                                "SELECT DISTINCT {column} FROM {table} INDEXED BY {index}
                              WHERE {column} IS NOT NULL ORDER BY {column} LIMIT ?1"
                            ),
                        );
                        // Audited: `table`, `column` and `index` are `&'static str`
                        // at every callsite; the limit is bound.
                        sql.query_scalar().bind(page as i64).fetch_all(pool).await
                    }
                    Some(last) => {
                        let sql = Sql::dynamic(
                            sql_id!("etl.render.next_page_of_keys"),
                            format!(
                                "SELECT DISTINCT {column} FROM {table} INDEXED BY {index}
                              WHERE {column} > ?1 ORDER BY {column} LIMIT ?2"
                            ),
                        );
                        // Audited: as above; the last key is bound.
                        sql.query_scalar()
                            .bind(last.as_str())
                            .bind(page as i64)
                            .fetch_all(pool)
                            .await
                    }
                }
                .with_context(|| format!("page of {table}.{column} keys"))?;
                if keys.len() < page {
                    *done = true;
                }
                match keys.last() {
                    Some(last) => *after = Some(last.clone()),
                    None => return Ok(None),
                }
                Ok(Some(keys))
            }
        }
    }
}

/// `rows` (how many rows each render unit holds) cut, in order, into
/// pages of at most `size.render_units` render units and `size.bytes`
/// worth of rows, each row taken to be `row_bytes`: what a render that
/// can count its rows from an index, without reading one, pages by. One
/// render unit over the budget is a page of its own.
pub fn pages_of_rows(rows: &[u64], row_bytes: u64, size: PageSize) -> Vec<Range<usize>> {
    let per_page = size.render_units.max(1);
    let mut out = Vec::new();
    for batch in batches(rows, (size.bytes / row_bytes.max(1)).max(1)) {
        let mut start = batch.start;
        while start < batch.end {
            let end = (start + per_page).min(batch.end);
            out.push(start..end);
            start = end;
        }
    }
    out
}

/// `weights` split, in order, into runs that sum to at most `budget`;
/// one heavier than the budget runs alone. What a page's blob loads
/// are cut by.
pub fn batches(weights: &[u64], budget: u64) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut sum: u64 = 0;
    for (i, &w) in weights.iter().enumerate() {
        if i > start && sum.saturating_add(w) > budget {
            out.push(start..i);
            start = i;
            sum = 0;
        }
        sum = sum.saturating_add(w);
    }
    if start < weights.len() {
        out.push(start..weights.len());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::str::FromStr;

    use datalib_sql::test_sql;
    #[test]
    fn batches_stay_under_the_budget_and_lose_nothing() {
        assert_eq!(batches(&[], 10), Vec::<Range<usize>>::new());
        assert_eq!(batches(&[3, 3, 3, 3], 6), vec![0..2, 2..4]);
        assert_eq!(batches(&[3, 3, 3], 10), vec![0..3]);
        // One over the budget runs alone rather than being dropped.
        assert_eq!(batches(&[2, 50, 2], 10), vec![0..1, 1..2, 2..3]);
        assert_eq!(batches(&[0, 0, 0], 0), vec![0..3]);
    }

    #[test]
    fn pages_of_rows_hold_a_budget_of_rows_and_a_count_of_render_units() {
        let size = PageSize {
            render_units: 2,
            bytes: 10 * 4096,
        };
        assert_eq!(
            pages_of_rows(&[4, 4, 4, 1, 1, 1, 1, 30, 0], 4096, size),
            vec![0..2, 2..4, 4..6, 6..7, 7..8, 8..9]
        );
        assert!(pages_of_rows(&[], 4096, size).is_empty());
    }

    async fn pool_with_keys(keys: &[Option<&str>]) -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(SqliteConnectOptions::from_str("sqlite::memory:").unwrap())
            .await
            .unwrap();
        test_sql!("CREATE TABLE t (id INTEGER PRIMARY KEY, k TEXT)")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        test_sql!("CREATE INDEX t_by_k ON t (k)")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        for k in keys {
            test_sql!("INSERT INTO t (k) VALUES (?)")
                .query()
                .bind(k)
                .execute(&pool)
                .await
                .unwrap();
        }
        pool
    }

    async fn drain(mut pages: RenderUnitPages, pool: &SqlitePool) -> Vec<Vec<String>> {
        let mut out = Vec::new();
        while let Some(page) = pages.next(pool).await.unwrap() {
            out.push(page);
        }
        out
    }

    /// A walk hands out every key once, in order, never splits a key's
    /// rows across two pages, and skips the rows with no key.
    #[tokio::test]
    async fn a_walk_hands_out_each_key_once_in_order() {
        let pool = pool_with_keys(&[
            Some("c"),
            Some("a"),
            None,
            Some("b"),
            Some("a"),
            Some("e"),
            Some("d"),
            Some("c"),
        ])
        .await;
        let key = KeyColumn {
            table: "t",
            column: "k",
            index: "t_by_k",
        };
        assert_eq!(
            drain(RenderUnitPages::walk(key, 2), &pool).await,
            vec![vec!["a", "b"], vec!["c", "d"], vec!["e"]]
        );
        // A table that ends on a full page still ends.
        assert_eq!(
            drain(RenderUnitPages::walk(key, 5), &pool).await,
            vec![vec!["a", "b", "c", "d", "e"]]
        );
        let empty = pool_with_keys(&[]).await;
        assert!(drain(RenderUnitPages::walk(key, 2), &empty)
            .await
            .is_empty());
    }

    #[tokio::test]
    async fn a_list_is_handed_out_sorted_and_once() {
        let pool = pool_with_keys(&[]).await;
        let listed = RenderUnitPages::listed(["z", "x", "y", "x"].map(String::from), 2);
        assert_eq!(drain(listed, &pool).await, vec![vec!["x", "y"], vec!["z"]]);
    }
}
