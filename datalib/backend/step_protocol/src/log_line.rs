//! A log line a step or an applet writes as structured tracing output:
//! tracing-subscriber's JSON format, or a Python step's logging.

use crate::LogLevel;

/// Keys of tracing-subscriber's JSON envelope that become columns of the
/// event rather than entries in `fields`. Everything else the envelope
/// carries — `filename`, `line_number`, `spans` — stays in `fields`.
const ENVELOPE_LIFTED: &[&str] = &[
    "timestamp",
    "level",
    "target",
    "threadId",
    "threadName",
    "fields",
];

/// One line of structured tracing output taken apart: its message,
/// severity, target, thread and timestamp, and the rest of what it
/// carried as `fields`. The runner reads a step's output with it, and the
/// server's applet gateway an applet's stderr.
#[derive(Debug, Clone, PartialEq)]
pub struct Envelope {
    pub level: LogLevel,
    pub msg: String,
    pub ts: Option<String>,
    pub target: Option<String>,
    pub thread: Option<String>,
    pub fields: Option<serde_json::Map<String, serde_json::Value>>,
}

/// `None` for a line that is not a JSON object with a `level` —
/// tracing-subscriber's JSON format, or a Python step's logging.
pub fn parse_envelope(line: &str) -> Option<Envelope> {
    let Ok(serde_json::Value::Object(mut env)) = serde_json::from_str::<serde_json::Value>(line)
    else {
        return None;
    };
    let level_word = env.get("level").and_then(|l| l.as_str())?;
    // tracing-subscriber spells the level in capitals; `warning` is
    // what a Python step's logging module writes.
    let level = match level_word.to_ascii_lowercase().as_str() {
        "warning" => LogLevel::Warn,
        word => LogLevel::parse(word).unwrap_or(LogLevel::Info),
    };
    let string_at = |key: &str| env.get(key).and_then(|v| v.as_str()).map(str::to_string);
    let ts = string_at("timestamp");
    let target = string_at("target");
    // The name when the subscriber recorded one ("tokio-runtime-worker",
    // "run-store"), else the id ("ThreadId(7)").
    let thread = string_at("threadName").or_else(|| string_at("threadId"));
    let mut fields = match env.remove("fields") {
        Some(serde_json::Value::Object(f)) => f,
        _ => serde_json::Map::new(),
    };
    // `message` is the ordinary case; `event` is what the providers use
    // for their structured "this happened" records, which have no prose
    // at all — the event name is the sentence.
    let msg = ["message", "event"]
        .iter()
        .find_map(|k| {
            fields
                .remove(*k)
                .and_then(|v| v.as_str().map(str::to_string))
        })
        .unwrap_or_else(|| line.to_string());
    // A line bridged from the `log` crate carries `log.file`,
    // `log.line`, `log.module_path` and `log.target` beside the
    // envelope's own `filename`, `line_number` and `target`.
    fields.retain(|k, _| !k.starts_with("log."));
    for (k, v) in env {
        if !ENVELOPE_LIFTED.contains(&k.as_str()) {
            fields.entry(k).or_insert(v);
        }
    }
    Some(Envelope {
        level,
        msg,
        ts,
        target,
        thread,
        fields: (!fields.is_empty()).then_some(fields),
    })
}
