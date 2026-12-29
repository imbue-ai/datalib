//! A statement that runs long, logged while it still runs: each statement
//! here goes on until its lines are written, so the lines cannot be ones
//! written at its end.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use datalib_sql::test_sql;
use sqlx::sqlite::SqlitePoolOptions;
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::Layer;

const FIRST_SAID_AFTER: Duration = Duration::from_millis(50);
const GIVE_UP_AFTER: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Default)]
struct Line {
    level: String,
    sql: String,
    file: String,
    elapsed_secs: f64,
    /// Every field, as text.
    all: String,
}

impl Visit for Line {
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "sql" => self.sql = value.into(),
            "file" => self.file = value.into(),
            _ => {}
        }
        self.all.push_str(&format!("{field}={value}\n"));
    }
    fn record_f64(&mut self, field: &Field, value: f64) {
        if field.name() == "elapsed_secs" {
            self.elapsed_secs = value;
        }
        self.all.push_str(&format!("{field}={value}\n"));
    }
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.all.push_str(&format!("{field}={value:?}\n"));
    }
}

#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<Line>>>);

impl Lines {
    fn about(&self, sql: &str) -> Vec<Line> {
        let lines = self.0.lock().unwrap();
        lines.iter().filter(|l| l.sql == sql).cloned().collect()
    }
}

impl<S: tracing::Subscriber> Layer<S> for Lines {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        if event.metadata().target() != datalib_sql_work::TARGET {
            return;
        }
        let mut line = Line {
            level: event.metadata().level().to_string(),
            ..Line::default()
        };
        event.record(&mut line);
        self.0.lock().unwrap().push(line);
    }
}

async fn store(path: &Path) -> sqlx::SqlitePool {
    SqlitePoolOptions::new()
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect_with(datalib_sqlite_open::file(path).create_if_missing(true))
        .await
        .unwrap()
}

/// Guards an upgrade that sat over half an hour in one delete while its log
/// said nothing: what is slow was logged only once it ended.
#[tokio::test]
async fn a_statement_is_logged_while_it_runs_and_again_at_twice_the_time() {
    let lines = Lines::default();
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(lines.clone()))
        .unwrap();
    datalib_sql_work::install_saying_after(FIRST_SAID_AFTER);
    let dir = tempfile::tempdir().unwrap();
    let pool = store(&dir.path().join("ten_forward.doltlite_db")).await;
    let endless = test_sql!(
        "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) \
         SELECT count(*) FROM c WHERE ? <> ''"
    );

    let mut conn = pool.acquire().await.unwrap();
    let (seen, name) = (lines.clone(), endless.name().to_string());
    let deadline = Instant::now() + GIVE_UP_AFTER;
    // SQLite stops the statement when this answers false.
    conn.lock_handle()
        .await
        .unwrap()
        .set_progress_handler(1_000, move || {
            seen.about(&name).len() < 2 && Instant::now() < deadline
        });
    let stopped = endless
        .query_scalar::<i64>()
        .bind("Tea, Earl Grey, hot")
        .fetch_one(&mut *conn)
        .await
        .unwrap_err();
    assert!(stopped.to_string().contains("interrupted"), "{stopped}");

    let said = lines.about(endless.name());
    assert!(
        said.len() >= 2,
        "the statement ran for {GIVE_UP_AFTER:?} and was logged {} times: {said:#?}",
        said.len()
    );
    assert!(said[0].elapsed_secs >= FIRST_SAID_AFTER.as_secs_f64());
    assert!(
        said[1].elapsed_secs >= 2.0 * said[0].elapsed_secs,
        "{said:#?}"
    );
    for line in &said {
        assert_eq!(line.level, "INFO", "{line:#?}");
        assert!(line.file.ends_with("/ten_forward.doltlite_db"), "{line:#?}");
        assert!(!line.all.contains("Earl Grey"), "a bound value: {line:#?}");
    }
}
