//! What a TEI file of the Perseus corpus says: the passages of an edition,
//! and what `__cts__.xml` calls each edition.

use std::collections::BTreeMap;

use anyhow::Result;
use datalib_etl::xml;
use quick_xml::events::{BytesStart, Event};
use quick_xml::reader::Reader;

use datalib_etl_perseus::{TLG_FILE_PREFIX, WORK_URN};

/// The file that says what every edition of a work is called.
pub const CTS: &str = "__cts__.xml";

/// One published edition or translation of the work, which is one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Edition<'a> {
    /// The file's name without the work's prefix and `.xml`:
    /// `perseus-grc2`, `1st1K-eng1`.
    pub id: &'a str,
}

impl<'a> Edition<'a> {
    /// Of a file's name; none of one that is no edition of the work.
    pub fn of_file(name: &'a str) -> Option<Self> {
        let id = name.strip_prefix(TLG_FILE_PREFIX)?.strip_suffix(".xml")?;
        Some(Edition { id })
    }

    pub fn file(id: &str) -> String {
        format!("{TLG_FILE_PREFIX}{id}.xml")
    }

    /// What is after the id's last `-`: `grc2`, `eng1`.
    pub fn short(self) -> &'a str {
        self.id.rsplit('-').next().unwrap_or(self.id)
    }

    /// The letters `short` starts with: `grc`, `eng`, `fre`.
    pub fn lang(self) -> &'a str {
        self.short().trim_end_matches(|c: char| c.is_ascii_digit())
    }
}

/// `(book, chapter, section)`, as the file numbers them.
pub type Locator = (String, String, String);

/// Every section's text. Front and back matter, which some editions number
/// `front` or `back`, is an editor's and not the work's.
pub fn passages(bytes: &[u8]) -> Result<BTreeMap<Locator, String>> {
    let mut reader = Reader::from_reader(bytes);
    reader.config_mut().trim_text(false);

    let mut out = BTreeMap::new();
    let mut stack: Vec<DivFrame> = Vec::new();
    let mut in_body = false;
    let mut buf = Vec::new();
    loop {
        let event = match reader.read_event_into(&mut buf) {
            Ok(event) => event,
            Err(e) => anyhow::bail!("XML error at offset {}: {e}", reader.buffer_position()),
        };
        match event {
            Event::Start(e) if local_name(&e) == "body" => in_body = true,
            Event::Start(e) if in_body && local_name(&e) == "div" => {
                stack.push(DivFrame::from_start(&e));
            }
            Event::End(e) if in_body && local_name_end(&e) == "body" => break,
            Event::End(e) if in_body && local_name_end(&e) == "div" => {
                if let Some(frame) = stack.pop() {
                    flush_frame(&mut stack, frame, &mut out);
                }
            }
            Event::Eof => break,
            event => {
                if let (Some(top), Some(said)) = (stack.last_mut(), xml::text_of(&event, false)) {
                    top.text.push_str(&said);
                }
            }
        }
        buf.clear();
    }
    let is_number = |n: &String| n.parse::<u32>().is_ok();
    out.retain(|(b, c, s), text: &mut String| {
        !text.is_empty() && is_number(b) && is_number(c) && is_number(s)
    });
    Ok(out)
}

#[derive(Debug, Default)]
struct DivFrame {
    subtype: String,
    n: String,
    text: String,
    had_section_child: bool,
}

impl DivFrame {
    fn from_start(e: &BytesStart) -> Self {
        let mut f = DivFrame::default();
        for attr in e.attributes().flatten() {
            let key = attr.key.as_ref();
            let val = xml::attr_value(&attr)
                .map(|v| v.into_owned())
                .unwrap_or_default();
            if key == "subtype" {
                f.subtype = val;
            } else if key == "n" {
                f.n = val;
            }
        }
        f
    }
}

fn flush_frame(stack: &mut [DivFrame], frame: DivFrame, out: &mut BTreeMap<Locator, String>) {
    match frame.subtype.as_str() {
        "section" => {
            let mut book_n = String::new();
            let mut chap_n = String::new();
            for f in stack.iter().rev() {
                if f.subtype == "chapter" && chap_n.is_empty() {
                    chap_n = f.n.clone();
                }
                if f.subtype == "book" && book_n.is_empty() {
                    book_n = f.n.clone();
                    break;
                }
            }
            if !book_n.is_empty() && !chap_n.is_empty() {
                out.insert(
                    (book_n, chap_n, frame.n.clone()),
                    normalize_whitespace(&frame.text),
                );
            }
            if let Some(parent) = stack.iter_mut().rev().find(|f| f.subtype == "chapter") {
                parent.had_section_child = true;
            }
        }
        "chapter" if !frame.had_section_child => {
            let book_n = stack
                .iter()
                .rev()
                .find(|f| f.subtype == "book")
                .map(|f| f.n.clone())
                .unwrap_or_default();
            if !book_n.is_empty() {
                out.insert(
                    (book_n, frame.n.clone(), "1".to_string()),
                    normalize_whitespace(&frame.text),
                );
            }
        }
        _ => {}
    }
}

/// The title of each edition [`CTS`] names, by its id: its `<label>`, and
/// the surname of who made it out of `<description>`, which tells apart
/// editions of one label.
pub fn titles(bytes: &[u8]) -> Result<BTreeMap<String, String>> {
    let mut reader = Reader::from_reader(bytes);
    reader.config_mut().trim_text(false);

    let mut out = BTreeMap::new();
    let mut edition: Option<String> = None;
    let (mut label, mut description) = (String::new(), String::new());
    let mut within = String::new();
    let mut buf = Vec::new();
    loop {
        let event = match reader.read_event_into(&mut buf) {
            Ok(event) => event,
            Err(e) => anyhow::bail!("XML error at offset {}: {e}", reader.buffer_position()),
        };
        match event {
            Event::Start(e) => {
                let name = local_name(&e);
                if is_edition(&name) {
                    edition = edition_id(&e);
                    label.clear();
                    description.clear();
                } else if matches!(name.as_str(), "label" | "description") {
                    within = name;
                }
            }
            Event::End(e) => {
                let name = local_name_end(&e);
                if name == within {
                    within.clear();
                }
                if is_edition(&name) {
                    let title = build_title(&label, &description);
                    out.extend(edition.take().map(|id| (id, title)));
                }
            }
            Event::Eof => break,
            event => {
                let said = xml::text_of(&event, false).unwrap_or_default();
                match within.as_str() {
                    "label" => label.push_str(&said),
                    "description" => description.push_str(&said),
                    _ => {}
                }
            }
        }
        buf.clear();
    }
    Ok(out)
}

fn is_edition(element: &str) -> bool {
    matches!(element, "edition" | "translation")
}

/// Of the work's editions, whose `urn` is the work's and `.` and the id.
fn edition_id(e: &BytesStart) -> Option<String> {
    let urn = e.attributes().flatten().find(|a| a.key.as_ref() == "urn")?;
    let urn = xml::attr_value(&urn).ok()?.into_owned();
    let id = urn.strip_prefix(WORK_URN)?.strip_prefix('.')?;
    Some(id.to_string())
}

fn build_title(label: &str, description: &str) -> String {
    let label = normalize_whitespace(label);
    let desc = normalize_whitespace(description);
    match attribution(&desc) {
        Some(name) if !label.is_empty() => format!("{label} — {name}"),
        Some(name) => name,
        None => label,
    }
}

/// Heuristic: a Perseus `<description>` reads
/// `"… <Surname>, <Given>, translator. <Place>: <Publisher>, <Year>."`.
/// Grab the surname (the token before the comma that precedes
/// "translator"/"editor"), which is what disambiguates editions.
fn attribution(desc: &str) -> Option<String> {
    for marker in [", translator", ", editor"] {
        if let Some(pos) = desc.find(marker) {
            let before = &desc[..pos];
            let clause_start = before.rfind(". ").map(|i| i + 2).unwrap_or(0);
            let clause = &before[clause_start..];
            let surname = clause.split(',').next().unwrap_or(clause).trim();
            if !surname.is_empty() {
                return Some(surname.to_string());
            }
        }
    }
    None
}

fn local_part(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

fn local_name(e: &BytesStart<'_>) -> String {
    local_part(e.name().as_ref()).to_string()
}

fn local_name_end(e: &quick_xml::events::BytesEnd<'_>) -> String {
    local_part(e.name().as_ref()).to_string()
}

fn normalize_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_space = true;
    for c in s.chars() {
        if c.is_whitespace() {
            if !in_space {
                out.push(' ');
                in_space = true;
            }
        } else {
            out.push(c);
            in_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const TINY_GRC: &str = r#"<?xml version="1.0"?>
<TEI xmlns="http://www.tei-c.org/ns/1.0">
  <text>
    <body>
      <div type="edition">
        <div subtype="book" n="1">
          <div subtype="chapter" n="1">
            <div subtype="section" n="1">Θουκυδίδης Ἀθηναῖος ξυνέγραψε.</div>
            <div subtype="section" n="2">τὸν πόλεμον τῶν Πελοποννησίων.</div>
          </div>
        </div>
      </div>
    </body>
  </text>
</TEI>
"#;

    fn at(book: &str, chapter: &str, section: &str) -> Locator {
        (book.into(), chapter.into(), section.into())
    }

    #[test]
    fn an_edition_is_known_by_its_files_name() {
        let grc = Edition::of_file("tlg0003.tlg001.perseus-grc2.xml").unwrap();
        assert_eq!(
            (grc.id, grc.short(), grc.lang()),
            ("perseus-grc2", "grc2", "grc")
        );
        assert_eq!(Edition::file(grc.id), "tlg0003.tlg001.perseus-grc2.xml");
        assert_eq!(Edition::of_file(CTS), None);
        assert_eq!(Edition::of_file("tlg0012.tlg001.perseus-grc2.xml"), None);
    }

    #[test]
    fn a_passage_is_the_text_of_a_section() {
        let read = passages(TINY_GRC.as_bytes()).unwrap();
        let wanted = [
            (
                at("1", "1", "1"),
                "Θουκυδίδης Ἀθηναῖος ξυνέγραψε.".to_string(),
            ),
            (
                at("1", "1", "2"),
                "τὸν πόλεμον τῶν Πελοποννησίων.".to_string(),
            ),
        ];
        assert_eq!(read, wanted.into());
    }

    #[test]
    fn a_chapter_of_no_sections_is_section_1_and_front_matter_is_left_out() {
        let tei = r#"<TEI><text><body><div type="edition">
    <div subtype="book" n="front">
      <div subtype="chapter" n="1">A preface.</div>
    </div>
    <div subtype="book" n="1">
      <div subtype="chapter" n="1">Bare &amp; whole.</div>
    </div>
  </div></body></text></TEI>"#;
        let read = passages(tei.as_bytes()).unwrap();
        let wanted = [(at("1", "1", "1"), "Bare & whole.".to_string())];
        assert_eq!(read, wanted.into());
    }

    const CTS_FILE: &str = r#"<?xml version="1.0"?>
<ti:work xmlns:ti="http://chs.harvard.edu/xmlns/cts" urn="urn:cts:greekLit:tlg0003.tlg001">
  <ti:title xml:lang="eng">History</ti:title>
  <ti:translation urn="urn:cts:greekLit:tlg0003.tlg001.perseus-eng6" xml:lang="eng">
    <ti:label xml:lang="eng">History of the Peloponnesian War</ti:label>
    <ti:description xml:lang="eng">Thucydides. History of the Peloponnesian War. Crawley, Richard, translator. London, 1914.</ti:description>
  </ti:translation>
</ti:work>"#;

    #[test]
    fn a_title_is_the_label_and_who_made_it() {
        let title = "History of the Peloponnesian War — Crawley";
        assert_eq!(
            titles(CTS_FILE.as_bytes()).unwrap(),
            [("perseus-eng6".to_string(), title.to_string())].into()
        );
    }

    /// TEI is UTF-8. A file with a byte that is not (here Latin-1's `í`) is
    /// an error, rather than read with the text missing.
    #[test]
    fn a_file_that_is_not_utf8_is_an_error() {
        let broken = |text: &str, word: &str| {
            let mut bytes = text.replace(word, "Thucyd@des").into_bytes();
            let at = bytes.iter().position(|&b| b == b'@').unwrap();
            bytes[at] = 0xED;
            bytes
        };
        assert!(passages(&broken(TINY_GRC, "ξυνέγραψε")).is_err());
        assert!(titles(&broken(CTS_FILE, "Peloponnesian")).is_err());
    }

    #[test]
    fn whitespace_is_collapsed_across_text_runs() {
        let got = normalize_whitespace("  foo   bar\n\n  baz  ");
        assert_eq!(got, "foo bar baz");
    }
}
