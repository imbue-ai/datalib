//! A stored meeting and its transcript, read into what a document shows.
//! The meeting is the `<meeting>` element `get_meetings` answered with;
//! the transcript, the pages `get_meeting_transcript` answered with.

use anyhow::{Context, Result};
use datalib_etl_granola::ingest::wire::{self, Element};
use serde_json::Value;

/// Someone the meeting names: from the invite, added by hand, or its
/// creator. Granola writes each as `Name (email)`, or one of the two.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    pub name: Option<String>,
    pub email: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Meeting {
    pub id: String,
    pub title: Option<String>,
    /// The calendar event's start, or when the note was made.
    pub meeting_at: Option<String>,
    pub ends_at: Option<String>,
    pub updated_at: Option<String>,
    pub recording_minutes: Option<String>,
    pub organizer: Option<String>,
    pub url: Option<String>,
    pub participants: Vec<Person>,
    /// What the note's owner typed, when Granola shows it to this account.
    pub private_notes: Option<String>,
    /// Granola's AI summary, markdown.
    pub summary: Option<String>,
}

fn text_of(el: Option<&Element>) -> Option<String> {
    el.map(|e| e.text.trim().to_string())
        .filter(|t| !t.is_empty())
}

impl Meeting {
    /// The meeting a stored `meetings` payload holds.
    pub fn from_payload(payload: &Value) -> Result<Self> {
        let element = payload
            .get("meeting")
            .and_then(Value::as_str)
            .context("a meetings row has no `meeting` element")?;
        let top = wire::elements(element)?;
        let m = top
            .iter()
            .find(|e| e.name == "meeting")
            .context("a meetings row holds no <meeting>")?;
        let attr = |k: &str| m.attr(k).filter(|v| !v.is_empty()).map(String::from);
        let notes = m
            .child("private_notes")
            .filter(|n| !matches!(n.attr("status"), Some("empty" | "not_included")));
        Ok(Self {
            id: attr("id").context("a <meeting> with no id")?,
            title: attr("title"),
            meeting_at: attr("meeting_at").or_else(|| attr("created_at")),
            ends_at: attr("ends_at"),
            updated_at: attr("updated_at"),
            recording_minutes: attr("recording_minutes"),
            organizer: attr("organizer"),
            url: attr("url"),
            participants: people(&text_of(m.child("known_participants")).unwrap_or_default()),
            private_notes: text_of(notes),
            summary: text_of(m.child("summary")),
        })
    }

    pub fn title(&self) -> String {
        self.title
            .clone()
            .unwrap_or_else(|| "Untitled meeting".to_string())
    }
}

/// `Name (email), email, Name` — split at the commas outside brackets.
pub fn people(s: &str) -> Vec<Person> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    let mut parts = Vec::new();
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    for part in parts.into_iter().map(str::trim).filter(|p| !p.is_empty()) {
        let person = match part.strip_suffix(')').and_then(|p| p.rsplit_once(" (")) {
            Some((name, email)) if email.contains('@') => Person {
                name: Some(name.trim().to_string()).filter(|n| !n.is_empty()),
                email: Some(email.trim().to_string()),
            },
            _ if part.contains('@') && !part.contains(' ') => Person {
                name: None,
                email: Some(part.to_string()),
            },
            _ => Person {
                name: Some(part.to_string()),
                email: None,
            },
        };
        out.push(person);
    }
    out
}

/// One turn of the transcript: when, as the transcript wrote it, who
/// spoke as Granola labels them, and what was said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub clock: Option<String>,
    pub speaker: Option<String>,
    pub text: String,
}

/// Every turn of a stored `transcripts` payload, the pages joined. A page
/// that starts inside a turn carries it on.
pub fn lines(payload: &Value) -> Result<Vec<Line>> {
    let pages = payload
        .get("pages")
        .and_then(Value::as_array)
        .context("a transcripts row has no `pages`")?;
    let mut out: Vec<Line> = Vec::new();
    for page in pages {
        let text = page
            .get("transcript")
            .and_then(Value::as_str)
            .context("a transcript page has no transcript")?;
        let continues = page.get("starts_mid_utterance").and_then(Value::as_bool) == Some(true);
        for (i, block) in text.split("\n\n").map(str::trim).enumerate() {
            if block.is_empty() {
                continue;
            }
            match out.last_mut() {
                Some(last) if i == 0 && continues => {
                    last.text.push(' ');
                    last.text.push_str(block);
                }
                _ => out.push(line(block)),
            }
        }
    }
    Ok(out)
}

/// `[09:00:04] Microphone: Engage.` read; a part the block lacks is
/// `None`.
fn line(block: &str) -> Line {
    let (clock, rest) = match block.strip_prefix('[').and_then(|b| b.split_once(']')) {
        Some((clock, rest)) => (Some(clock.trim().to_string()), rest.trim_start()),
        None => (None, block),
    };
    let speaker_end = rest
        .find(": ")
        .filter(|&at| at <= 80 && !rest[..at].contains('\n'));
    match speaker_end {
        Some(at) => Line {
            clock,
            speaker: Some(rest[..at].to_string()),
            text: rest[at + 2..].trim().to_string(),
        },
        None => Line {
            clock,
            speaker: None,
            text: rest.trim().to_string(),
        },
    }
}

/// A line's clock as an instant: `HH:MM:SS` is on the meeting's date and
/// in its offset; a full stamp is read as written.
pub fn said_at(clock: &str, meeting_at: Option<&str>) -> Option<String> {
    if datalib_time::parse_strict(clock).is_ok() {
        return Some(clock.to_string());
    }
    let is_clock = clock.len() == 8
        && clock.bytes().enumerate().all(|(i, b)| {
            if i == 2 || i == 5 {
                b == b':'
            } else {
                b.is_ascii_digit()
            }
        });
    if !is_clock {
        return None;
    }
    let at = meeting_at?;
    let date = at.get(..10)?;
    let offset = &at[at.rfind(['+', '-']).filter(|&i| i > 10)?..];
    let stamp = format!("{date}T{clock}{offset}");
    datalib_time::parse_strict(&stamp).ok().map(|_| stamp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn people_are_split_outside_brackets() {
        let got = people("Jean-Luc Picard (picard@enterprise.starfleet), data@enterprise.starfleet, Guinan, Worf, son of Mogh (worf@enterprise.starfleet)");
        assert_eq!(
            got,
            vec![
                Person {
                    name: Some("Jean-Luc Picard".into()),
                    email: Some("picard@enterprise.starfleet".into())
                },
                Person {
                    name: None,
                    email: Some("data@enterprise.starfleet".into())
                },
                Person {
                    name: Some("Guinan".into()),
                    email: None
                },
                Person {
                    name: Some("Worf".into()),
                    email: None
                },
                Person {
                    name: Some("son of Mogh".into()),
                    email: Some("worf@enterprise.starfleet".into())
                },
            ]
        );
    }

    #[test]
    fn a_meeting_is_read_from_its_element() {
        let payload = json!({"meeting": "<meeting id=\"m-1\" title=\"Farpoint &amp; Q\" meeting_at=\"2364-03-02T09:00:00+01:00\" updated_at=\"2364-03-02T10:00:00+01:00\" url=\"https://notes.granola.ai/d/m-1\">\n<known_participants>\nJean-Luc Picard (picard@enterprise.starfleet)\n</known_participants>\n<private_notes status=\"empty\" />\n<transcript available=\"true\">read it</transcript>\n<summary>\n### Orders\n- Engage &lt;now&gt;\n</summary>\n</meeting>"});
        let m = Meeting::from_payload(&payload).unwrap();
        assert_eq!(m.title.as_deref(), Some("Farpoint & Q"));
        assert_eq!(m.summary.as_deref(), Some("### Orders\n- Engage <now>"));
        assert_eq!(m.private_notes, None, "status empty");
        assert_eq!(m.participants.len(), 1);
        assert_eq!(m.url.as_deref(), Some("https://notes.granola.ai/d/m-1"));
    }

    #[test]
    fn a_turn_cut_across_pages_is_joined() {
        let t = json!({"pages": [
            {"transcript": "[09:00:04] Microphone: Mister Data,\n\n[09:00:11] System audio (spk1): Very little", "ends_mid_utterance": true},
            {"transcript": "Captain.\n\n[09:01:30] Microphone: Then we shall see.", "starts_mid_utterance": true}
        ]});
        let got = lines(&t).unwrap();
        assert_eq!(got.len(), 3);
        assert_eq!(got[1].speaker.as_deref(), Some("System audio (spk1)"));
        assert_eq!(got[1].text, "Very little Captain.");
        assert_eq!(got[2].clock.as_deref(), Some("09:01:30"));
    }

    #[test]
    fn a_line_without_a_clock_or_a_speaker_keeps_its_words() {
        assert_eq!(
            line("Speaker A: hello"),
            Line {
                clock: None,
                speaker: Some("Speaker A".into()),
                text: "hello".into()
            }
        );
        assert_eq!(
            line("[10:00:00] just words"),
            Line {
                clock: Some("10:00:00".into()),
                speaker: None,
                text: "just words".into()
            }
        );
    }

    #[test]
    fn a_clock_is_placed_on_the_meetings_day_and_offset() {
        let at = Some("2364-03-02T09:00:00.000+01:00");
        assert_eq!(
            said_at("09:00:04", at).as_deref(),
            Some("2364-03-02T09:00:04+01:00")
        );
        assert_eq!(
            said_at("2364-03-03T00:00:02+01:00", at).as_deref(),
            Some("2364-03-03T00:00:02+01:00")
        );
        assert_eq!(said_at("09:00:04", None), None);
        assert_eq!(said_at("soon", at), None);
    }
}
