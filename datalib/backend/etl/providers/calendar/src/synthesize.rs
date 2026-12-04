//! Google Calendar HTTP fixture synthesizer: a recorded account's
//! answers, written as the playback tapes the `google` method's download
//! reads. A folder with no `calendarList.json` (the `ics` method's
//! `.ics` files) has none to write.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use datalib_etl_web::http::HttpRequest;
use datalib_etl_web::synthesize::{json_response, write_fixture, SynthesizeReport, Synthesizer};
use serde_json::{json, Map, Value};

use crate::ingest::google::{calendar_list_url, events_url, API};

/// `calendarList.json` is the reply to the account's calendar list;
/// `events.json` maps each calendar's id to the reply listing its events.
pub struct CalendarSynth {
    pub api_dir: PathBuf,
}

impl CalendarSynth {
    pub fn new(api_dir: impl Into<PathBuf>) -> Self {
        Self {
            api_dir: api_dir.into(),
        }
    }
}

fn read_json(path: &Path) -> Result<Value> {
    serde_json::from_slice(&fs::read(path).with_context(|| format!("read {}", path.display()))?)
        .with_context(|| format!("parse {}", path.display()))
}

fn write(out_root: &Path, url: &str, body: &Value) -> Result<()> {
    let req = HttpRequest::get(API.service, url).header("Accept", "application/json");
    write_fixture(out_root, &req, &json_response(body))
}

impl Synthesizer for CalendarSynth {
    fn name(&self) -> &'static str {
        "calendar"
    }

    fn synthesize(&self, out_root: &Path) -> Result<SynthesizeReport> {
        let list = self.api_dir.join("calendarList.json");
        if !list.is_file() {
            return Ok(SynthesizeReport::default());
        }
        write(out_root, &calendar_list_url(None), &read_json(&list)?)?;
        let mut count = 1;
        let events = read_json(&self.api_dir.join("events.json"))?;
        let events = events
            .as_object()
            .context("events.json maps each calendar's id to its events reply")?;
        for (calendar_id, reply) in events {
            write(out_root, &events_url(calendar_id, None, None), reply)?;
            count += 1;
            // The next sync asks for what changed since the token the
            // listing ended with: nothing.
            if let Some(token) = reply.get("nextSyncToken").and_then(Value::as_str) {
                write(
                    out_root,
                    &events_url(calendar_id, Some(token), None),
                    &unchanged(reply),
                )?;
                count += 1;
            }
        }
        Ok(SynthesizeReport {
            fixtures_written: count,
        })
    }
}

/// A listing's envelope with no events in it.
fn unchanged(reply: &Value) -> Value {
    let mut out: Map<String, Value> = reply.as_object().cloned().unwrap_or_default();
    out.insert("items".into(), json!([]));
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_web::http::fixture_key;

    fn tape(out: &Path, url: &str) -> PathBuf {
        let req = HttpRequest::get(API.service, url).header("Accept", "application/json");
        out.join(API.service.as_str()).join(fixture_key(&req))
    }

    /// The listing, each calendar's events, and the empty answer to the
    /// next sync's token: a second sync of the same tapes finds nothing
    /// new instead of a request with no tape.
    #[test]
    fn writes_the_list_the_events_and_the_next_syncs_answer() {
        let d = tempfile::tempdir().unwrap();
        let api = d.path().join("api");
        fs::create_dir_all(&api).unwrap();
        fs::write(
            api.join("calendarList.json"),
            json!({"kind": "calendar#calendarList", "items": [{"id": "picard@enterprise.test", "primary": true}]})
                .to_string(),
        )
        .unwrap();
        fs::write(
            api.join("events.json"),
            json!({"picard@enterprise.test": {"kind": "calendar#events", "nextSyncToken": "t1", "items": [{"id": "e1"}]}})
                .to_string(),
        )
        .unwrap();
        let out = d.path().join("out");
        let report = CalendarSynth::new(&api).synthesize(&out).unwrap();
        assert_eq!(report.fixtures_written, 3);
        for url in [
            calendar_list_url(None),
            events_url("picard@enterprise.test", None, None),
            events_url("picard@enterprise.test", Some("t1"), None),
        ] {
            assert!(tape(&out, &url).is_file(), "no tape for {url}");
        }
    }

    /// The `ics` method's folder of `.ics` files has nothing to play back.
    #[test]
    fn a_folder_of_ics_files_writes_nothing() {
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("Bridge.ics"), "BEGIN:VCALENDAR\r\n").unwrap();
        let out = d.path().join("out");
        let report = CalendarSynth::new(d.path()).synthesize(&out).unwrap();
        assert_eq!(report.fixtures_written, 0);
    }
}
