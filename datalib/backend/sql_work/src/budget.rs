//! What a piece of work may cost, checked against what its statements did:
//! the test of "this request's work is bounded by its answer, not by the
//! library". A test seeds much that the request should not touch, runs
//! the request under [`Budget::check`], and the check fails, naming every
//! statement's work, when the rows walked or the runs of a statement go
//! over what the answer needs.

use std::collections::BTreeMap;
use std::future::Future;

use crate::rows_read::Counted;
use crate::totals::ByTag;

/// At most so many rows walked by all the work's statements together,
/// and at most so many runs of each statement named.
#[derive(Debug, Clone)]
pub struct Budget {
    rows_scanned: u64,
    runs: BTreeMap<String, u64>,
}

impl Budget {
    pub fn rows_scanned(at_most: u64) -> Self {
        Budget {
            rows_scanned: at_most,
            runs: BTreeMap::new(),
        }
    }

    /// The statement named `name` runs at most `at_most` times; `0` says it
    /// must not run at all.
    pub fn runs(mut self, name: &str, at_most: u64) -> Self {
        self.runs.insert(name.to_string(), at_most);
        self
    }

    /// What `statements` went over this budget by, in words; empty when
    /// they kept to it.
    pub fn overruns(&self, statements: &ByTag) -> Vec<String> {
        let mut out = Vec::new();
        let walked: u64 = statements.values().map(|w| w.rows_scanned).sum();
        if walked > self.rows_scanned {
            out.push(format!(
                "walked {walked} rows, more than {}",
                self.rows_scanned
            ));
        }
        for (name, at_most) in &self.runs {
            let ran = statements.get(name).map_or(0, |w| w.runs);
            if ran > *at_most {
                out.push(format!("{name} ran {ran} times, more than {at_most}"));
            }
        }
        out
    }

    /// Runs `work`, counting what its statements did, and panics naming
    /// each statement's runs and rows walked if that went over this
    /// budget. Returns what `work` returned and what was counted.
    pub async fn check<F: Future>(&self, what: &str, work: F) -> (F::Output, ByTag) {
        start_counting();
        let (out, counted) = crate::counted(work).await;
        let Some(Counted { statements, .. }) = counted else {
            panic!("{what}: this process does not count its statements");
        };
        let over = self.overruns(&statements);
        assert!(
            over.is_empty(),
            "{what} did more than its answer needs: {}\n{}",
            over.join("; "),
            table(&statements)
        );
        (out, statements)
    }
}

/// Counting in a test binary: the counter installed on every connection
/// opened from now on, and a subscriber that keeps spans, for the whole
/// process, since sqlx runs each connection on a thread of its own.
pub fn start_counting() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // A binary that set its own keeps it; `counted` then says whether
        // it keeps spans.
        let _ = tracing::subscriber::set_global_default(tracing_subscriber::registry());
        crate::install();
    });
}

/// One line per statement: its runs and the rows it walked.
pub fn table(statements: &ByTag) -> String {
    statements
        .iter()
        .map(|(name, w)| format!("  {name}: {} runs, {} rows walked", w.runs, w.rows_scanned))
        .collect::<Vec<_>>()
        .join("\n")
}
