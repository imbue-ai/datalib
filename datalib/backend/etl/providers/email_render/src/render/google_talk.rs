//! A Google Talk chat that Gmail kept as an email: a `text/xml` part
//! holding a `google:archive:conversation`, one Jabber message per line
//! said. Read here into its lines, which the render draws as messages
//! of the email's thread. How Gmail kept them:
//! `email/INGEST.md` §"Google Talk chats".

use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;

/// The namespace of the element that holds a Google Talk chat.
const CONVERSATION: &str = "google:archive:conversation";

/// One line of a chat: who said it to whom, as bare Jabber ids
/// (`picard@enterprise.example`, its `/resource` left off), what was said,
/// and when, as Google stamped it in Unix milliseconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub from: String,
    pub to: String,
    pub text: String,
    /// The `ms` of the line's `<time>`, as written: `None` when it has
    /// none.
    pub ms: Option<String>,
}

/// Whether `xml` is a Google Talk chat: its first element is a
/// `conversation` in Google's namespace.
pub fn is_chat(xml: &str) -> bool {
    let mut reader = Reader::from_str(xml);
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => return is_conversation(&e),
            Ok(Event::Eof) | Err(_) => return false,
            Ok(_) => continue,
        }
    }
}

fn is_conversation(e: &BytesStart) -> bool {
    e.local_name().as_ref() == "conversation"
        && e.attributes()
            .flatten()
            .any(|a| a.value.as_ref() == CONVERSATION)
}

/// The lines of a chat [`is_chat`] accepted, in the order it holds them.
/// A line's text is its `<body>`'s, the plain one: the XHTML copy some
/// lines carry beside it says the same thing styled.
pub fn lines(xml: &str) -> Result<Vec<Line>, String> {
    let mut reader = Reader::from_str(xml);
    let mut open: Vec<String> = Vec::new();
    let mut lines = Vec::new();
    let mut line: Option<Line> = None;
    loop {
        let event = reader
            .read_event()
            .map_err(|e| format!("not XML at byte {}: {e}", reader.buffer_position()))?;
        match &event {
            Event::Start(e) => {
                start(e, &open, &mut line)?;
                open.push(e.local_name().as_ref().to_string());
            }
            Event::Empty(e) => start(e, &open, &mut line)?,
            Event::End(_) => {
                if open.pop().as_deref() == Some("message") && open.len() == 1 {
                    lines.extend(line.take());
                }
            }
            Event::Eof => break,
            other => {
                if let (true, Some(line), Some(text)) = (
                    at(&open, &["conversation", "message", "body"]),
                    line.as_mut(),
                    datalib_etl::xml::text_of(other, false),
                ) {
                    line.text.push_str(&text);
                }
            }
        }
    }
    if !open.is_empty() {
        return Err("the conversation is never closed".to_string());
    }
    Ok(lines)
}

/// Whether the open elements are exactly `path`, by local name.
fn at(open: &[String], path: &[&str]) -> bool {
    open.len() == path.len() && open.iter().zip(path).all(|(o, p)| o.as_str() == *p)
}

fn start(e: &BytesStart, open: &[String], line: &mut Option<Line>) -> Result<(), String> {
    let name = e.local_name();
    if at(open, &["conversation"]) && name.as_ref() == "message" {
        *line = Some(Line {
            from: bare_jid(&attr(e, "from")?.unwrap_or_default()),
            to: bare_jid(&attr(e, "to")?.unwrap_or_default()),
            text: String::new(),
            ms: None,
        });
    } else if at(open, &["conversation", "message"]) && name.as_ref() == "time" {
        if let Some(line) = line.as_mut() {
            line.ms = attr(e, "ms")?;
        }
    }
    Ok(())
}

fn attr(e: &BytesStart, key: &str) -> Result<Option<String>, String> {
    for a in e.attributes() {
        let a = a.map_err(|err| format!("an attribute: {err}"))?;
        if a.key.local_name().as_ref() == key {
            let value = datalib_etl::xml::attr_value(&a).map_err(|err| format!("{err}"))?;
            return Ok(Some(value.into_owned()));
        }
    }
    Ok(None)
}

/// `picard@enterprise.example/bridge.1701` → `picard@enterprise.example`.
fn bare_jid(jid: &str) -> String {
    jid.split('/').next().unwrap_or_default().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHAT: &str = r#"<con:conversation xmlns:con="google:archive:conversation"><cli:message to="riker@enterprise.example" from="picard@enterprise.example" xmlns:cli="jabber:client"><cli:body>Number One, report to my ready room &amp; bring the logs.</cli:body><x stamp="20240325T05:25:27" xmlns="jabber:x:delay"/><time ms="1711344327900" xmlns="google:timestamp"/></cli:message><cli:message to="picard@enterprise.example/gmail.1701" from="riker@enterprise.example" xmlns:cli="jabber:client"><x xmlns="jabber:x:event"><composing/></x><cli:body>On my way.</cli:body><html xmlns="http://jabber.org/protocol/xhtml-im"><body xmlns="http://www.w3.org/1999/xhtml"><span style="font-size: small; ">On my way.</span></body></html><time ms="1711344337824" xmlns="google:timestamp"/></cli:message></con:conversation>"#;

    /// A chat's lines keep who said each to whom, without the Jabber
    /// resource, the plain body alone (not its XHTML copy too), and
    /// Google's millisecond stamp.
    #[test]
    fn a_chat_is_read_into_its_lines() {
        assert!(is_chat(CHAT));
        assert_eq!(
            lines(CHAT).unwrap(),
            [
                Line {
                    from: "picard@enterprise.example".into(),
                    to: "riker@enterprise.example".into(),
                    text: "Number One, report to my ready room & bring the logs.".into(),
                    ms: Some("1711344327900".into()),
                },
                Line {
                    from: "riker@enterprise.example".into(),
                    to: "picard@enterprise.example".into(),
                    text: "On my way.".into(),
                    ms: Some("1711344337824".into()),
                },
            ]
        );
    }

    #[test]
    fn other_xml_is_not_a_chat() {
        assert!(!is_chat(r#"<feed xmlns="http://www.w3.org/2005/Atom"/>"#));
        assert!(!is_chat(r#"<conversation xmlns="urn:other"/>"#));
        assert!(!is_chat("not xml at all <"));
    }

    #[test]
    fn a_chat_cut_short_is_refused() {
        let cut = &CHAT[..CHAT.len() / 2];
        assert!(lines(cut).is_err());
    }
}
