//! The text the search indexes and embeds for a document, drawn from what
//! the render store keeps of it (docs/dev/plans/documents_to_blocks.md,
//! step 3b). An item is its envelope line (who, to whom, when), then its
//! body. A page, a document whose first piece is kept whole, opens with a
//! line of the facts its front matter holds, then its pieces. What a piece
//! says comes as its words, with the marks that say what a line or a run is
//! (`datalib_etl_render::blocks::structured_words`); nothing here reads them. A change here re-embeds every chunk it touches, so
//! nothing for show goes in, and [`INDEX_TEXT_VERSION`] moves with every
//! change to what is drawn.

use std::ops::Range;

use crate::chunk::{floor_boundary, Chunk};
use crate::IndexSection;

/// Raised with every change to what [`draw`] makes of any piece, to
/// where its chunks fall (`chunk.rs`), or to what the keyword index files
/// of a section ([`crate::without_symbols`]) or beside it ([`context`]).
/// The index keeps the version a document was drawn with and draws it
/// again when this moves; `text_tests::the_golden_draw_is_this_versions`
/// fails when the drawing changes and this does not.
pub const INDEX_TEXT_VERSION: u32 = 14;

/// Where a piece's words are not what a person reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mark {
    /// The bytes that hold a mark and no word, such as a heading's `#`.
    pub at: Range<usize>,
    /// What a person reads there: for the `@` that stands for someone with
    /// no name in the text, who it is.
    pub reads: String,
}

/// One piece of a document as the render store keeps it, with the facts
/// its item's row adds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Piece {
    pub uuid: Option<String>,
    pub order_key: String,
    /// What it says, as its reader made it of the value the store keeps
    /// (`datalib_etl_render::blocks::structured_words`).
    pub words: String,
    /// Where in `words` each heading of the top two levels starts.
    pub parts: Vec<usize>,
    /// In order (`datalib_etl_render::words::Words::marks`).
    pub marks: Vec<Mark>,
    /// `words` are the piece whole, header and all.
    pub framed: bool,
    pub author: Option<String>,
    /// The author as an identifier (`email:…`, `tel:…`, `slack:…`).
    pub author_handle: Option<String>,
    /// As the source wrote it: RFC 3339, its own offset or `Z`.
    pub created_at: Option<String>,
    /// Who it was addressed to, in the item's order.
    pub addressed: Vec<Addressed>,
    /// Where it is filed upstream: an email's labels and mailboxes.
    pub labels: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Addressed {
    /// `to`, `cc` or `bcc`.
    pub role: String,
    pub name: String,
    pub handle: Option<String>,
}

/// What a document's front matter says, as its renderer handed it, and
/// what its source is called where the front matter does not say.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts {
    /// The product's name (`GitHub`, `PDF`), from the provider it was
    /// rendered under.
    pub source_name: String,
    /// Each key with its value, in order; a value that is `null` left out.
    pub front: Vec<(String, String)>,
    /// Where it sits, then each place it is filed under besides, read off
    /// the tree: the same for every source.
    pub places: Vec<Place>,
}

/// The containers above a document, from the top down, and what the
/// nearest of them is (`Calendar`, `Folder`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Place {
    pub path: Vec<String>,
    pub kind: String,
}

/// The facts a page's opening line names, and as what: what the page is,
/// where it is filed (a file's path names its folders), who made it, its
/// numbers. Everything else stays out: ids, hashes and stamps say nothing
/// anyone searches for, and the title is already the prompt's frame.
const PAGE_FACTS: &[(&str, &str)] = &[
    ("kind", "Kind"),
    ("project", "Project"),
    ("repo", "Repository"),
    ("pr_number", "Pull request"),
    ("mr_iid", "Merge request"),
    ("state", "State"),
    ("author", "Author"),
    ("head_ref", "Branch"),
    ("source_branch", "Branch"),
    ("base_ref", "Into"),
    ("target_branch", "Into"),
    ("book", "Book"),
    ("chapter", "Chapter"),
    ("edition", "Edition"),
    ("language", "Language"),
    ("page_count", "Pages"),
    ("source_path", "Path"),
];

/// The title a document is indexed under: its front matter's `title`,
/// which a renderer writes when it cut the name and the cut dropped words
/// no piece holds (an email's subject), else its row's name.
pub fn title(name: Option<String>, facts: &Facts) -> String {
    facts
        .front
        .iter()
        .find(|(key, _)| key == "title")
        .map(|(_, title)| title.clone())
        .or(name)
        .unwrap_or_default()
}

/// What every section of a document is also found by, beside its own
/// words: the document's title, then the names of the places it sits in
/// and is filed under, top down, a line apiece. Names only, never a
/// place's text, and nothing here is embedded (`IndexDoc::context`).
pub fn context(title: &str, facts: &Facts) -> String {
    std::iter::once(title)
        .chain(
            facts
                .places
                .iter()
                .flat_map(|p| p.path.iter().map(String::as_str)),
        )
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A page's facts line: what every chunk of it repeats, and the piece
/// whose text it opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    pub line: String,
    /// The first piece with words, so the facts share its chunk.
    pub on: Option<String>,
}

/// `None` for a conversation, whose chunks repeat their item's envelope
/// instead. `pieces` are the document's from its first, as far as the
/// first with words ([`has_words`]).
pub fn head(pieces: &[Piece], facts: &Facts) -> Option<Head> {
    let (at, line) = opening(pieces, facts)?;
    Some(Head {
        line,
        on: pieces[at].uuid.clone(),
    })
}

fn opening(pieces: &[Piece], facts: &Facts) -> Option<(usize, String)> {
    let line = facts_line(facts);
    if line.is_empty() || !pieces.first()?.framed {
        return None;
    }
    Some((pieces.iter().position(has_words).unwrap_or(0), line))
}

pub fn has_words(piece: &Piece) -> bool {
    !draw_one(piece).text.is_empty()
}

/// A document's pieces as the sections the index takes.
pub fn draw(pieces: &[Piece], facts: &Facts) -> Vec<IndexSection> {
    let mut drawn: Vec<IndexSection> = pieces.iter().map(draw_one).collect();
    if let Some((at, line)) = opening(pieces, facts) {
        open_with(&mut drawn[at], &line);
    }
    drawn
}

/// Some of a document's pieces, each as [`draw`] makes it of them all.
pub fn draw_some(pieces: &[Piece], head: Option<&Head>) -> Vec<IndexSection> {
    let mut drawn: Vec<IndexSection> = pieces.iter().map(draw_one).collect();
    if let Some(head) = head {
        if let Some(on) = drawn.iter_mut().find(|s| s.uuid == head.on) {
            open_with(on, &head.line);
        }
    }
    drawn
}

fn open_with(section: &mut IndexSection, line: &str) {
    let prefix = format!("{line}\n\n");
    section.parts.iter_mut().for_each(|p| *p += prefix.len());
    section.text.insert_str(0, &prefix);
}

/// What `pieces`, one node's from its first, say where `chunk` of the node
/// falls: their words alone, without what [`draw`] put around them (the
/// facts line, an envelope, the labels) or the marks in them. `drawn` is
/// what [`draw`] made of the same pieces.
pub fn passage(pieces: &[Piece], drawn: &[IndexSection], chunk: &Chunk) -> String {
    let mut out = String::new();
    let mut at = 0;
    for (piece, section) in pieces.iter().zip(drawn) {
        // Every drawing ends in the piece's words and a line break or two.
        let body = piece.words.trim_end();
        let from = at + section.text.trim_end().len().saturating_sub(body.len());
        at += section.text.len();
        let within = |byte: usize| floor_boundary(body, byte.saturating_sub(from));
        let (start, end) = (next_word(body, within(chunk.start)), within(chunk.end));
        if start >= end {
            continue;
        }
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        let mut next = start;
        for mark in &piece.marks {
            if mark.at.start >= end {
                break;
            }
            out.push_str(body.get(next..mark.at.start).unwrap_or_default());
            if mark.at.start >= start {
                out.push_str(&mark.reads);
            }
            next = next.max(mark.at.end);
        }
        out.push_str(body.get(next..end).unwrap_or_default());
    }
    out
}

/// `at`, or the end of the word it falls inside: a long text is cut between
/// the model's tokens, and a token can be part of a word.
fn next_word(text: &str, at: usize) -> usize {
    let inside = text[..at].ends_with(char::is_alphanumeric);
    let rest = &text[at..];
    let word = rest.find(|c: char| !c.is_alphanumeric());
    at + word.filter(|_| inside).unwrap_or(0)
}

/// `In: Enterprise-D Engineering › Warp core (Folder)`; a kind the
/// place's own name already says (`People`) is not said twice.
fn place_line(place: &Place) -> Option<String> {
    let names: Vec<&str> = place
        .path
        .iter()
        .map(|n| n.trim())
        .filter(|n| !n.is_empty())
        .collect();
    if names.is_empty() {
        return None;
    }
    let path = names.join(" › ");
    let kind = place.kind.trim();
    let named = names.last().is_some_and(|n| n.eq_ignore_ascii_case(kind));
    Some(if kind.is_empty() || named {
        format!("In: {path}")
    } else {
        format!("In: {path} ({kind})")
    })
}

/// `Source: GitHub`, then where the page sits, then each fact
/// [`PAGE_FACTS`] names, a line apiece. The source is the renderer's own
/// label, else the product's name.
fn facts_line(facts: &Facts) -> String {
    let value = |key: &str| {
        facts
            .front
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.trim())
            .filter(|v| !v.is_empty())
    };
    let source = value("source_label").or(Some(facts.source_name.trim()).filter(|n| !n.is_empty()));
    source
        .map(|s| format!("Source: {s}"))
        .into_iter()
        .chain(facts.places.iter().filter_map(place_line))
        .chain(
            PAGE_FACTS
                .iter()
                .filter_map(|(key, label)| value(key).map(|v| format!("{label}: {v}"))),
        )
        .collect::<Vec<_>>()
        .join("\n")
}

fn draw_one(piece: &Piece) -> IndexSection {
    if piece.framed {
        let text = match piece.words.trim_end() {
            "" => String::new(),
            words => format!("{words}\n"),
        };
        return IndexSection {
            uuid: piece.uuid.clone(),
            order_key: piece.order_key.clone(),
            text,
            parts: piece.parts.clone(),
            lead: None,
        };
    }
    let lead = envelope(piece);
    let labels: Vec<&str> = piece
        .labels
        .iter()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect();
    let labels = (!labels.is_empty()).then(|| format!("Labels: {}", labels.join(", ")));
    let body = piece.words.trim_end();
    let mut text: String = [lead.as_deref(), labels.as_deref()]
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .map(|part| format!("{part}\n\n"))
        .collect();
    let parts = piece.parts.iter().map(|p| p + text.len()).collect();
    if !body.is_empty() {
        text.push_str(body);
        text.push_str("\n\n");
    }
    IndexSection {
        uuid: piece.uuid.clone(),
        order_key: piece.order_key.clone(),
        text,
        parts,
        lead,
    }
}

/// `Will Riker <riker@enterprise.starfleet> to Jean-Luc Picard; cc Deanna
/// Troi — Tue 3 Mar 2026 14:05`, or as much of it as is known.
fn envelope(piece: &Piece) -> Option<String> {
    let mut groups: Vec<String> = Vec::new();
    for role in ["to", "cc", "bcc"] {
        let names: Vec<String> = piece
            .addressed
            .iter()
            .filter(|a| a.role == role)
            .filter_map(|a| person(&a.name, a.handle.as_deref()))
            .collect();
        if !names.is_empty() {
            groups.push(format!("{role} {}", names.join(", ")));
        }
    }
    let author = person(
        piece.author.as_deref().unwrap_or_default(),
        piece.author_handle.as_deref(),
    )
    .unwrap_or_default();
    let who = [author, groups.join("; ")]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let when = piece.created_at.as_deref().map(when);
    match (who.is_empty(), when) {
        (false, Some(when)) => Some(format!("{who} — {when}")),
        (false, None) => Some(who),
        (true, Some(when)) => Some(when),
        (true, None) => None,
    }
}

/// A person by name, and by the address a person would type where the
/// handle is an email or a phone number: `Data <data@enterprise.starfleet>`.
/// Other handles (a Slack id) are nothing anyone types, and stay out.
fn person(name: &str, handle: Option<&str>) -> Option<String> {
    let typed = handle
        .and_then(datalib_handle::Handle::parse)
        .filter(|h| {
            matches!(
                h.kind(),
                datalib_handle::HandleKind::Email
                    | datalib_handle::HandleKind::Tel
                    | datalib_handle::HandleKind::TelLocal
            )
        })
        .map(|h| h.value().to_string());
    let name = name.trim();
    let carries = |t: &str| {
        name.to_lowercase()
            .ends_with(&format!("<{}>", t.to_lowercase()))
    };
    match (name.is_empty(), typed) {
        (false, Some(t)) if t != name && !carries(&t) => Some(format!("{name} <{t}>")),
        (false, _) => Some(name.to_string()),
        (true, Some(t)) => Some(t),
        (true, None) => None,
    }
}

/// The weekday and month as words, on the clock the source wrote: a search
/// for "a Tuesday in March" has words to meet, and the same stamp draws
/// the same way on every machine. A stamp that does not parse is kept as
/// written.
fn when(stamp: &str) -> String {
    match datalib_time::parse_strict(stamp) {
        Ok(t) => t.wall().strftime("%a %-d %b %Y %H:%M").to_string(),
        Err(_) => stamp.to_string(),
    }
}

#[cfg(test)]
#[path = "text_tests.rs"]
mod text_tests;
