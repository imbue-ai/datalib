//! Indicatif-backed [`ProgressSink`] for a binary that wants a live
//! terminal progress bar: the standalone `file_inventory` CLI.
//!
//! One bar per step, never a tree of them: a step cannot have two
//! independent bars (`datalib/backend/dag/README.md` § "One bar per
//! step"), so there is nothing for a nested one to show.

use std::sync::Arc;

use indicatif::{MultiProgress, ProgressBar, ProgressStyle};

use crate::progress::{FanOut, Progress, ProgressSink, TracingSink};

/// A bar that shows only `{prefix} {spinner} {msg}`: the caller's
/// message carries every counter and rate, so the bar keeps no position
/// or total of its own, and `set_length` changes nothing.
struct IndicatifSink {
    bar: ProgressBar,
}

impl ProgressSink for IndicatifSink {
    fn set_length(&self, _total: Option<u64>) {}
    fn inc(&self, delta: u64) {
        self.bar.inc(delta);
    }
    fn set_message(&self, msg: &str) {
        self.bar.set_message(msg.to_string());
    }
    fn finish(&self, msg: &str) {
        self.bar.finish_with_message(msg.to_string());
    }
    fn finish_and_clear(&self) {
        self.bar.finish_and_clear();
    }
}

impl Progress {
    /// A live bar on obs's shared `MultiProgress` whose line is the
    /// caller's message, beside a [`TracingSink`]; only the
    /// [`TracingSink`] when obs published no `MultiProgress`.
    pub fn indicatif_message_only(prefix: impl Into<String>) -> Progress {
        let prefix = prefix.into();
        let tracing: Arc<dyn ProgressSink> = Arc::new(TracingSink::new(prefix.clone()));
        match datalib_obs::shared_multi() {
            Some(multi) => {
                let sink = IndicatifSink {
                    bar: make_bar(&multi, prefix),
                };
                let sinks = vec![Arc::new(sink) as Arc<dyn ProgressSink>, tracing];
                Progress::new(Arc::new(FanOut::new(sinks)))
            }
            None => Progress::new(tracing),
        }
    }
}

fn make_bar(multi: &MultiProgress, prefix: String) -> ProgressBar {
    let bar = multi.add(ProgressBar::new_spinner());
    let template = format!("{{prefix:>{PREFIX_COL_WIDTH}}} {{spinner}} {{msg}}");
    bar.set_style(ProgressStyle::with_template(&template).unwrap());
    bar.set_prefix(prefix);
    bar.enable_steady_tick(std::time::Duration::from_millis(120));
    bar
}

const PREFIX_COL_WIDTH: usize = 14;
