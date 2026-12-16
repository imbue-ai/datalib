//! Land a search hit on a node. The search index names the item it
//! matched, so a hit lands by id and reads no text; the caller then reads
//! what the landed item says, and only that, for [`GridIndex::quote`].

use std::collections::{HashMap, HashSet};

use datalib_schema::datalib_nodes::PREVIEW_CHARS;
use datalib_search_index::Passage;

use super::telling::telling;

/// One document a ranking found: by its words or by its meaning.
#[derive(Debug, Clone)]
pub struct SearchHit {
    pub score: f64,
    pub snippet: String,
    /// Where in the document the ranking matched, for [`GridIndex::land`].
    pub place: Option<Place>,
    /// The chunk a hit by meaning is, which is what it is quoted from;
    /// `None` for a hit by words, or at a picture.
    pub passage: Option<Passage>,
    /// Which of the words ranking's queries found it; `None` for a hit by
    /// meaning.
    pub words: Option<WordsTier>,
}

/// Which query of a words search found a document, best first: its
/// scores are clamped so each tier ranks below the one before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WordsTier {
    /// The words in the order typed.
    Phrase,
    /// Every word in one message.
    Message,
    /// Every word somewhere among a page's pieces.
    Page,
}

/// Where in its document a ranked hit matched. A ranking reads no text, so
/// that a long chat costs nothing until a page shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// The item the search index matched: the message a keyword hit is
    /// in, the first a Meaning chunk covers. `None` for a piece that is no
    /// item's (a page's text), which lands on the document.
    Item { uuid: Option<String> },
}

/// Where a hit landed: the row, and the text to quote, where the hit
/// matched any.
#[derive(Debug, Clone)]
pub struct Landed {
    pub row: DatalibNodeRef,
    pub quote: Option<Quote>,
}

/// The text a hit is quoted from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Quote {
    /// All that an item says, by its uuid.
    Item(String),
    /// The chunk whose meaning matched.
    Passage(Passage),
}

/// The bits of a `datalib_nodes` row that the hit↔row mapping needs.
#[derive(Debug, Clone)]
pub struct DatalibNodeRef {
    pub uuid: String,
    pub document_uuid: String,
    /// The row that is the whole document, as opposed to a place inside it.
    pub is_document: bool,
}

/// A search's words as hits are placed by: lowercased runs of letters and
/// digits, two or more long.
pub fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 2)
        .map(String::from)
        .collect()
}

/// Whether lowercased `text` holds `term` as a word, or a word sharing its
/// first five letters when it has that many, so "imminent" finds
/// "imminently". Looked up in place, with no word list.
fn holds(text: &str, term: &str) -> bool {
    let stem: String = term.chars().take(5).collect();
    let whole = stem.len() == term.len();
    let at_edge = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
    text.match_indices(stem.as_str()).any(|(at, _)| {
        at_edge(text[..at].chars().next_back())
            && (!whole || at_edge(text[at + stem.len()..].chars().next()))
    })
}

/// A set of `DatalibNodeRef`s, looked up by row and by document.
pub struct GridIndex {
    by_uuid: HashMap<String, DatalibNodeRef>,
    by_document: HashMap<String, Vec<DatalibNodeRef>>,
    /// The search's words, lowercased: a quote starts at the first line of
    /// its message that holds one.
    terms: Vec<String>,
    /// Those of them that tell one result from another ([`telling`]).
    telling: Vec<String>,
    /// The rows the search's other terms keep, when it has any: a hit
    /// lands only on one of them.
    allowed: Option<HashSet<String>>,
}

impl GridIndex {
    pub fn new(rows: impl IntoIterator<Item = DatalibNodeRef>) -> Self {
        let mut by_uuid: HashMap<String, DatalibNodeRef> = HashMap::new();
        let mut by_document: HashMap<String, Vec<DatalibNodeRef>> = HashMap::new();
        for r in rows {
            by_uuid.insert(r.uuid.clone(), r.clone());
            by_document
                .entry(r.document_uuid.clone())
                .or_default()
                .push(r);
        }
        Self {
            by_uuid,
            by_document,
            terms: Vec::new(),
            telling: Vec::new(),
            allowed: None,
        }
    }

    /// Quote each hit from the first line holding one of `free_text`'s
    /// words.
    pub fn with_terms(mut self, free_text: &str) -> Self {
        self.terms = words(free_text);
        self.terms.sort();
        self.terms.dedup();
        self.telling = telling(free_text);
        self
    }

    /// Land each hit only on a row of `allowed`, the rows the search's
    /// other terms keep, so a document whose hit fell on a message they
    /// drop is placed on one they keep rather than lost.
    pub fn within(mut self, allowed: HashSet<String>) -> Self {
        self.allowed = Some(allowed);
        self
    }

    /// The rows `hit` on `document` lands on: the item it names when the
    /// search keeps it, else the document's own row, or every row of a
    /// document that has none. Empty for a document the grid does not have.
    fn rows_for_hit(&self, document: &str, hit: &SearchHit) -> Vec<DatalibNodeRef> {
        let Some(file_rows) = self.by_document.get(document) else {
            return Vec::new();
        };
        if let Some(Place::Item { uuid: Some(uuid) }) = &hit.place {
            if let Some(row) = self.by_uuid.get(uuid.as_str()).filter(|r| self.keeps(r)) {
                return vec![row.clone()];
            }
        }
        let documents: Vec<DatalibNodeRef> = file_rows
            .iter()
            .filter(|r| r.is_document)
            .cloned()
            .collect();
        if documents.is_empty() {
            file_rows.clone()
        } else {
            documents
        }
    }

    /// The row that *is* the document `hit` lands in, for an
    /// `is:document` search, whose filter would drop a message row. Empty
    /// when the document has no such row.
    fn document_for_hit(&self, document: &str, hit: &SearchHit) -> Vec<DatalibNodeRef> {
        self.rows_for_hit(document, hit)
            .first()
            .and_then(|r| self.by_document.get(&r.document_uuid))
            .into_iter()
            .flatten()
            .filter(|r| r.is_document)
            .cloned()
            .collect()
    }

    /// The row a hit on `document` lands on, and the item to quote for it:
    /// the work a page does for each hit it shows, and only for those. The
    /// document's own row for an `is:document` search, quoting the message
    /// the hit matched. `None` for a document the grid does not have.
    pub fn land(&self, document: &str, hit: &SearchHit, documents_only: bool) -> Option<Landed> {
        let rows = if documents_only {
            self.document_for_hit(document, hit)
        } else {
            self.rows_for_hit(document, hit)
        };
        let row = rows.into_iter().next()?;
        let row = if self.keeps(&row) {
            row
        } else {
            self.first_kept(&row.document_uuid).unwrap_or(row)
        };
        let quote = hit.place.as_ref().map(|Place::Item { uuid: matched }| {
            let matched = matched.as_ref();
            // A hit the search's filters moved to another row is quoted
            // from the row it is shown at.
            let here = documents_only || matched.is_none_or(|m| *m == row.uuid);
            match (&hit.passage, matched) {
                (Some(passage), _) if here => Quote::Passage(passage.clone()),
                (_, Some(matched)) if documents_only => Quote::Item(matched.clone()),
                _ => Quote::Item(row.uuid.clone()),
            }
        });
        Some(Landed { row, quote })
    }

    fn keeps(&self, row: &DatalibNodeRef) -> bool {
        self.allowed.as_ref().is_none_or(|a| a.contains(&row.uuid))
    }

    /// The first row of `document` the search keeps, its messages in the
    /// order the grid lists them, then its own row: where a hit lands when
    /// none of the messages it matched is kept, rather than on one the
    /// search drops.
    fn first_kept(&self, document: &str) -> Option<DatalibNodeRef> {
        let rows = self.by_document.get(document)?;
        let (own, messages): (Vec<_>, Vec<_>) = rows.iter().partition(|r| r.is_document);
        messages
            .into_iter()
            .chain(own)
            .find(|r| self.keeps(r))
            .cloned()
    }

    /// Twelve lines at most of `text`, what an item says, from the first
    /// that holds one of the search's words, else from its first.
    pub fn quote(&self, text: &str) -> String {
        let lines: Vec<&str> = text.lines().collect();
        let at = lines
            .iter()
            .position(|l| {
                let line = l.to_lowercase();
                self.terms.iter().any(|t| holds(&line, t))
            })
            .unwrap_or(0);
        lines[at..]
            .iter()
            .take(12)
            .copied()
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// `text`, what the chunk that matched by meaning says, from where a
    /// row's length of it holds the most of the search's words: the first
    /// such place, opening on the last sentence that keeps them all, or the
    /// last line where no sentence does. All of it where it is short, or
    /// holds none of them: its meaning matched and not its words.
    pub fn quote_passage<'t>(&self, text: &'t str) -> &'t str {
        let shown = |from: usize| {
            let past = text[from..].char_indices().nth(PREVIEW_CHARS);
            past.map_or(text.len(), |(at, _)| from + at)
        };
        if shown(0) == text.len() {
            return text;
        }
        let held = |from: usize, to: usize| {
            let words = text[from..to].to_lowercase();
            self.telling.iter().filter(|t| holds(&words, t)).count()
        };
        let starts = starts(text);
        let Some((most, std::cmp::Reverse(first))) = starts
            .iter()
            .map(|&(from, _)| (held(from, shown(from)), std::cmp::Reverse(from)))
            .max()
            .filter(|(most, _)| *most > 0)
        else {
            return text;
        };
        let to = shown(first);
        let from = starts
            .iter()
            .filter(|(from, _)| (first..to).contains(from) && held(*from, to) == most)
            .max_by_key(|(from, sentence)| (*sentence, *from))
            .map_or(first, |(from, _)| *from);
        &text[from..]
    }
}

/// Where a quote of `text` may start, and whether a sentence does there:
/// its top, each line, and each sentence inside one.
fn starts(text: &str) -> Vec<(usize, bool)> {
    let mut out = Vec::new();
    // Whether a sentence has ended since the last word.
    let mut ended = true;
    let mut spaced = true;
    let mut lined = true;
    let mut word = 0;
    for (at, c) in text.char_indices() {
        if c.is_whitespace() {
            // A blank line ends a sentence that has no full stop.
            ended |= c == '\n' && lined;
            lined |= c == '\n';
            spaced = true;
            continue;
        }
        if lined || (spaced && ended) {
            out.push((at, ended));
        }
        if spaced {
            word = at;
        }
        // A title's full stop ("Mrs.") ends nothing.
        let title = |w: &str| w.starts_with(char::is_uppercase) && w.chars().count() <= 3;
        // A closing quote or bracket after the full stop keeps it ended.
        ended = (c == '.' && !title(&text[word..at]))
            || matches!(c, '!' | '?' | '…')
            || (ended && !spaced && matches!(c, '"' | '\'' | '”' | '’' | ')' | ']'));
        (spaced, lined) = (false, false);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    const CHAT: &str = "00000000-0000-8000-aaaa-0000000000c1";
    const OTHER: &str = "00000000-0000-8000-bbbb-0000000000d2";

    fn row(uuid: &str, document: &str) -> DatalibNodeRef {
        DatalibNodeRef {
            uuid: uuid.to_string(),
            document_uuid: document.to_string(),
            is_document: false,
        }
    }

    fn document(uuid: &str, document: &str) -> DatalibNodeRef {
        DatalibNodeRef {
            is_document: true,
            ..row(uuid, document)
        }
    }

    fn hit(snippet: &str) -> SearchHit {
        SearchHit {
            score: 1.0,
            snippet: snippet.to_string(),
            place: None,
            passage: None,
            words: None,
        }
    }

    /// What each message of the two-message chat says, by its id, as the
    /// caller reads it from the render store for the item a hit landed on.
    fn says(uuid: &str) -> Option<&'static str> {
        match uuid {
            FIRST => Some("## Human\nfirst message text\n"),
            SECOND => Some("## Assistant\nsecond message text\n"),
            _ => None,
        }
    }

    /// The message rows of `id`'s two-message chat.
    fn two_messages(id: &str) -> Vec<DatalibNodeRef> {
        vec![row(FIRST, id), row(SECOND, id)]
    }

    const FIRST: &str = "aaaaaaaa-0000-0000-0000-000000000001";
    const SECOND: &str = "bbbbbbbb-0000-0000-0000-000000000002";

    /// A hit naming item `uuid`, as the search index answers.
    fn on_item(uuid: Option<&str>) -> SearchHit {
        SearchHit {
            place: Some(Place::Item {
                uuid: uuid.map(String::from),
            }),
            ..hit("")
        }
    }

    /// A hit on `CHAT` landed, and quoted from what the item it names to
    /// quote says, as the search's caller does; the hit's own snippet
    /// where there is nothing to read.
    fn land_in_chat(
        idx: &GridIndex,
        uuid: Option<&str>,
        documents_only: bool,
    ) -> Option<(DatalibNodeRef, String)> {
        let hit = on_item(uuid);
        let landed = idx.land(CHAT, &hit, documents_only)?;
        let quoted = match &landed.quote {
            Some(Quote::Item(uuid)) => says(uuid).map(|t| idx.quote(t)),
            _ => None,
        };
        Some((landed.row, quoted.unwrap_or(hit.snippet)))
    }

    /// The search index names the item it matched, and the hit lands on
    /// that item's row and quotes it, whatever the text holds where: the
    /// index's text is drawn for it, not cut from the document, so its
    /// offsets are no place in it. A hit naming no item, or one the grid
    /// does not have, lands on the document.
    #[test]
    fn a_hit_lands_on_the_item_the_index_names() {
        let mut rows = two_messages(CHAT);
        rows.push(document(CHAT, CHAT));
        let idx = GridIndex::new(rows);
        for (uuid, says) in [(FIRST, "first message"), (SECOND, "second message")] {
            let (row, quoted) = land_in_chat(&idx, Some(uuid), false).unwrap();
            assert_eq!(row.uuid, uuid);
            assert!(quoted.contains(says), "{quoted}");
        }
        for nowhere in [None, Some("not-a-row-of-the-grid")] {
            let (row, _) = land_in_chat(&idx, nowhere, false).unwrap();
            assert!(row.is_document, "{nowhere:?} landed on {}", row.uuid);
        }
    }

    /// The quote starts at the first line of the message holding one of
    /// the search's words, or a word sharing its first five letters; with
    /// none, at the message's first line.
    #[test]
    fn a_hit_is_quoted_from_the_first_line_holding_a_search_word() {
        let rows = two_messages(CHAT);
        for terms in ["Second message", "seconds"] {
            let idx = GridIndex::new(rows.clone()).with_terms(terms);
            let (row, quoted) = land_in_chat(&idx, Some(SECOND), false).unwrap();
            assert_eq!(row.uuid, SECOND);
            assert_eq!(quoted, "second message text", "{terms}");
        }
        let idx = GridIndex::new(rows).with_terms("tea");
        let (_, quoted) = land_in_chat(&idx, Some(SECOND), false).unwrap();
        assert_eq!(quoted, "## Assistant\nsecond message text");
    }

    /// A hit on a message the search's other terms drop lands on one they
    /// keep, so the document is not lost with the message.
    #[test]
    fn a_hit_on_a_dropped_message_lands_on_a_kept_one() {
        let idx = GridIndex::new(two_messages(CHAT)).within([SECOND.to_string()].into());
        let (row, quoted) = land_in_chat(&idx, Some(FIRST), false).unwrap();
        assert_eq!(row.uuid, SECOND);
        assert!(quoted.contains("second message text"), "{quoted}");
    }

    /// A hit by meaning is quoted from its chunk where it is shown at the
    /// message it names, or at its document; one the search's filters moved
    /// to another message is quoted from that one.
    #[test]
    fn a_hit_by_meaning_is_quoted_from_its_chunk() {
        let mut rows = two_messages(CHAT);
        rows.push(document(CHAT, CHAT));
        let passage = Passage {
            key: datalib_search_index::IndexKey::drawn_now("h"),
            node: SECOND.into(),
            chunk: datalib_search_index::chunk::Chunk {
                start: 40,
                end: 80,
                first_section: 0,
                last_section: 0,
            },
        };
        let hit = |uuid: Option<&str>| SearchHit {
            passage: Some(passage.clone()),
            ..on_item(uuid)
        };
        let chunk = Some(Quote::Passage(passage.clone()));
        let idx = GridIndex::new(rows.clone());
        for (named, documents_only) in [(Some(SECOND), false), (Some(SECOND), true), (None, false)]
        {
            let landed = idx.land(CHAT, &hit(named), documents_only).unwrap();
            assert_eq!(landed.quote, chunk, "{named:?} {documents_only}");
        }
        let kept = GridIndex::new(rows).within([FIRST.to_string()].into());
        let landed = kept.land(CHAT, &hit(Some(SECOND)), false).unwrap();
        assert_eq!(landed.row.uuid, FIRST);
        assert_eq!(landed.quote, Some(Quote::Item(FIRST.into())));
    }

    /// A passage is quoted from where a row's length of it holds the most
    /// of the search's words that tell it apart, whole sentences where it
    /// can, and from its top where it holds none.
    #[test]
    fn a_passage_is_quoted_where_it_holds_the_most_words() {
        let dull = "Nothing happened on deck twelve with Mr. Barclay all day. ".repeat(6);
        let best = "Then Mr. Worf raged at the\nRomulans. It ended well.";
        let text = format!("Worf slept.\n\n{dull}{best}");
        let quote = |typed: &str| {
            let idx = GridIndex::new(two_messages(CHAT)).with_terms(typed);
            idx.quote_passage(&text).to_string()
        };
        assert_eq!(quote("Worf raging at Romulans"), best);
        assert_eq!(quote("sleep"), text, "no word of it is there");
        assert_eq!(quote("calm with Picard"), text, "\"with\" is no match");
        assert_eq!(quote("worf"), text);
    }

    /// A hit on a message the search drops, in a document whose own row it
    /// keeps (`with:` finds a DM by who it is named after), lands on the
    /// document's row.
    #[test]
    fn a_hit_on_a_dropped_message_lands_on_its_kept_document() {
        let mut rows = two_messages(CHAT);
        rows.push(document(CHAT, CHAT));
        let idx = GridIndex::new(rows).within([CHAT.to_string()].into());
        let (row, _) = land_in_chat(&idx, Some(FIRST), false).unwrap();
        assert_eq!(row.uuid, CHAT);
    }

    /// A hit lands without reading any text: on the item it names, else on
    /// a row of its document, and says which item to quote, which the
    /// caller may find it cannot read.
    #[test]
    fn a_hit_whose_text_cannot_be_read_still_lands() {
        let idx = GridIndex::new(vec![row("u1", CHAT), row("u2", CHAT), row("u3", OTHER)]);
        let landed = idx.land(CHAT, &on_item(Some("u2")), false).unwrap();
        assert_eq!(landed.row.uuid, "u2");
        assert_eq!(landed.quote, Some(Quote::Item("u2".into())));
        let landed = idx.land(CHAT, &on_item(None), false).unwrap();
        assert_eq!(landed.row.uuid, "u1");
    }

    /// `is:document` with free text: a hit on a message answers with the
    /// message's document, and a document without its own row answers
    /// with nothing rather than a message the SQL filter would drop.
    #[test]
    fn a_document_search_lands_on_the_documents_own_row() {
        let mut rows = two_messages(CHAT);
        let without = GridIndex::new(rows.clone());
        assert_eq!(
            land_in_chat(&without, Some(SECOND), false).unwrap().0.uuid,
            SECOND
        );
        assert!(land_in_chat(&without, Some(SECOND), true).is_none());
        rows.push(document("conv", CHAT));
        let with = GridIndex::new(rows);
        assert_eq!(
            land_in_chat(&with, Some(SECOND), true).unwrap().0.uuid,
            "conv"
        );
    }

    /// `is:document`: the row is the document's, but the quote is the
    /// message the hit matched, so the list shows why the document was
    /// found rather than its opening words. A hit naming no message quotes
    /// as before.
    #[test]
    fn a_document_search_quotes_the_message_it_matched() {
        let mut rows = two_messages(CHAT);
        rows.push(document(CHAT, CHAT));
        let idx = GridIndex::new(rows)
            .with_terms("second")
            .within([CHAT.to_string()].into());
        let (row, quoted) = land_in_chat(&idx, Some(SECOND), true).unwrap();
        assert_eq!(row.uuid, CHAT);
        assert_eq!(quoted, "second message text");
        let (row, quoted) = land_in_chat(&idx, None, true).unwrap();
        assert_eq!((row.uuid.as_str(), quoted.as_str()), (CHAT, ""));
    }

    /// A hit lands nowhere when it names a document the grid does not have.
    #[test]
    fn a_hit_on_a_document_the_grid_lacks_lands_nowhere() {
        let idx = GridIndex::new(vec![row("u1", CHAT)]);
        let h = SearchHit {
            place: Some(Place::Item { uuid: None }),
            ..hit("")
        };
        assert!(idx.land(OTHER, &h, false).is_none());
    }
}
