//! The statements running now, and the thread that logs one while it still
//! runs: first once it has run for [`FIRST_SAID_AFTER`], then each time it
//! has run twice as long as when it was last said. Its time counts all it
//! waits for, so a lock another process holds, or a reader slow to take its
//! rows, shows too.
//!
//! A thread, not SQLite's progress handler: a connection has one handler,
//! which `datalib_sql_guard` stops a query with, and SQLite calls it
//! neither while a statement waits for a lock nor inside one long call of
//! doltlite's or FTS5's.
//!
//! One run is missed: where another connection changed the schema since the
//! statement was prepared, SQLite prepares and starts it again without
//! reporting the second start.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::TARGET;

pub const FIRST_SAID_AFTER: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq)]
struct Running {
    name: String,
    file: String,
    started: Instant,
    say_at: Duration,
}

/// A statement to log, and how long it has run.
#[derive(Debug, Clone, PartialEq)]
struct Said {
    name: String,
    file: String,
    elapsed: Duration,
}

/// By the statement's address, which is one statement's for as long as it
/// runs. Copies, since another thread may not touch the statement itself.
type ByStatement = HashMap<usize, Running>;

fn all() -> MutexGuard<'static, ByStatement> {
    static ALL: OnceLock<Mutex<ByStatement>> = OnceLock::new();
    ALL.get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

static FIRST: OnceLock<Duration> = OnceLock::new();

/// Starts the thread, once, for the process's life.
pub(crate) fn watch(first: Duration) {
    if FIRST.set(first).is_err() {
        return;
    }
    let thread = std::thread::Builder::new()
        .name("sql-still-running".into())
        .spawn(move || loop {
            let (said, look_in) = look(&mut all(), Instant::now(), first);
            said.iter().for_each(say);
            std::thread::sleep(look_in);
        });
    if let Err(e) = thread {
        tracing::error!(
            target: TARGET,
            error = %e,
            "could not start the thread that logs long statements"
        );
    }
}

pub(crate) fn began(key: usize, sql: &str, file: impl FnOnce() -> String, started: Instant) {
    let Some(&first) = FIRST.get() else { return };
    let running = Running {
        name: datalib_sql::tag::filed_under(sql).into_owned(),
        file: file(),
        started,
        say_at: first,
    };
    all().insert(key, running);
}

pub(crate) fn ended(key: usize) {
    all().remove(&key);
}

/// What to log at `now`, and how long until the next look: when the first
/// of what runs now is due, or `first`, since what starts later is due no
/// sooner.
fn look(running: &mut ByStatement, now: Instant, first: Duration) -> (Vec<Said>, Duration) {
    let mut said = Vec::new();
    let mut next = first;
    for r in running.values_mut() {
        let elapsed = now.saturating_duration_since(r.started);
        if elapsed >= r.say_at {
            r.say_at = elapsed * 2;
            said.push(Said {
                name: r.name.clone(),
                file: r.file.clone(),
                elapsed,
            });
        }
        next = next.min(r.say_at - elapsed);
    }
    (said, next)
}

fn say(s: &Said) {
    tracing::info!(
        target: TARGET,
        sql = s.name.as_str(),
        file = s.file.as_str(),
        elapsed_secs = s.elapsed.as_secs_f64(),
        "a statement is still running"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_sql::test_sql;

    const SEC: Duration = Duration::from_secs(1);
    const FIRST: Duration = Duration::from_secs(30);

    fn running(name: &str, started: Instant) -> Running {
        Running {
            name: name.into(),
            file: "/root/inference_cache/db.sqlite".into(),
            started,
            say_at: FIRST,
        }
    }

    /// Every look at `running` for an hour, at the times `look` asks for:
    /// when each statement was said, in seconds.
    fn said_over_an_hour(running: &mut ByStatement, from: Instant) -> Vec<(String, u64)> {
        let mut out = Vec::new();
        let mut now = from;
        while now < from + 3600 * SEC {
            let (said, next) = look(running, now, FIRST);
            out.extend(said.into_iter().map(|s| (s.name, s.elapsed.as_secs())));
            assert!(
                next > Duration::ZERO,
                "a look that asks for the next at once"
            );
            now += next;
        }
        out
    }

    #[test]
    fn a_statement_is_said_at_thirty_seconds_and_then_at_twice_the_time() {
        let t0 = Instant::now();
        let mut map = ByStatement::from([(1, running("cache.sweep", t0))]);
        let secs: Vec<u64> = said_over_an_hour(&mut map, t0)
            .into_iter()
            .map(|(_, s)| s)
            .collect();
        assert_eq!(secs, [30, 60, 120, 240, 480, 960, 1920]);
    }

    #[test]
    fn a_statement_that_starts_between_two_looks_is_said_when_it_is_due() {
        let t0 = Instant::now();
        let mut map = ByStatement::from([(1, running("a", t0)), (2, running("b", t0 + 20 * SEC))]);
        let said = said_over_an_hour(&mut map, t0);
        assert_eq!(
            said.iter().filter(|(name, _)| name == "b").min(),
            Some(&("b".to_string(), 30)),
            "{said:?}"
        );
    }

    #[test]
    fn with_nothing_running_the_next_look_is_the_first_threshold_away() {
        assert_eq!(
            look(&mut ByStatement::new(), Instant::now(), FIRST),
            (vec![], FIRST)
        );
    }

    /// A statement whose end went unseen would be logged for the rest of
    /// the process's life: the ones that fail, the ones cut short, and the
    /// ones sqlx and SQLite run on their own end too.
    #[tokio::test]
    async fn nothing_is_left_running_once_a_store_is_done_with() {
        crate::install();
        let dir = tempfile::tempdir().unwrap();
        let name = "crew_manifest.doltlite_db";
        let open = || {
            sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(1)
                .idle_timeout(None)
                .max_lifetime(None)
                .connect_with(
                    datalib_sqlite_open::file(&dir.path().join(name)).create_if_missing(true),
                )
        };
        let pool = open().await.unwrap();
        for sql in [
            test_sql!("CREATE TABLE crew (name TEXT PRIMARY KEY)"),
            test_sql!("INSERT INTO crew VALUES ('Data'), ('Worf')"),
        ] {
            sql.query().execute(&pool).await.unwrap();
        }
        pool.close().await;

        let pool = open().await.unwrap();
        let mut tx = pool.begin().await.unwrap();
        test_sql!("INSERT INTO crew VALUES ('Data')")
            .query()
            .execute(&mut *tx)
            .await
            .unwrap_err();
        tx.rollback().await.unwrap();
        test_sql!("SELECT name FROM crew")
            .query()
            .fetch_one(&pool)
            .await
            .unwrap();
        pool.close().await;

        let left: Vec<Running> = all()
            .values()
            .filter(|r| r.file.ends_with(name))
            .cloned()
            .collect();
        assert_eq!(left, []);
    }
}
