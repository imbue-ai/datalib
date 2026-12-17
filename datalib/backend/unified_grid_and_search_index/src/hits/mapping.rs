//! Land a search hit on a node. The search index names the item it
//! matched, so a hit lands by id and reads nothing: every hit of a search
//! can be landed, to sort or group by. What the landed item says is read
//! by the caller for the hits a page shows, and cut by [`Quoter`].

use datalib_schema::datalib_nodes::PREVIEW_CHARS;
use datalib_search_index::{Kept, Passage};

/// One document a ranking found: by its words or by its meaning.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchHit {
    pub score: f64,
    /// The item of the document that matched: the message a keyword hit is
    /// in, the first a Meaning chunk covers. `None` for a piece that is no
    /// item's (a page's text).
    pub item: Option<String>,
    /// Which of the words ranking's queries found it; `None` for a hit by
    /// meaning.
    pub words: Option<WordsTier>,
    /// The chunk a hit by meaning is, which is what it is quoted from;
    /// `None` for a hit by words, or at a picture.
    pub passage: Option<Passage>,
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

/// Where a hit landed, by uuid: the row, and the text to quote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Landed {
    pub row: String,
    pub quote: Quote,
}

/// The text a hit is quoted from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Quote {
    /// All that an item says, by its uuid.
    Item(String),
    /// The chunk whose meaning matched.
    Passage(Passage),
}

/// The row `hit` on `document` lands on, of those the search's filters
/// keep of it (all when `None`): the item it names, else the document's
/// own row, else the first message kept, by uuid, which is the order they
/// were said in. A search for documents (`documents_only`) lands on the
/// document's own row and quotes the item that matched. A hit by meaning
/// is quoted from its chunk, unless the filters moved it to another row.
pub fn land(document: &str, hit: &SearchHit, kept: Option<&Kept>, documents_only: bool) -> Landed {
    let keeps = |row: &str| match kept {
        None => true,
        Some(Kept::Whole) => row == document,
        Some(Kept::Sections(rows)) => rows.contains(row),
    };
    let item = hit.item.as_deref();
    let row = item
        .filter(|item| !documents_only && keeps(item))
        .or_else(|| keeps(document).then_some(document))
        .or_else(|| match kept {
            Some(Kept::Sections(rows)) => rows.iter().map(String::as_str).min(),
            Some(Kept::Whole) | None => None,
        })
        .unwrap_or(document);
    let here = documents_only || item.is_none_or(|item| item == row);
    let quote = match &hit.passage {
        Some(passage) if here => Quote::Passage(passage.clone()),
        _ => Quote::Item(item.filter(|_| documents_only).unwrap_or(row).to_string()),
    };
    Landed {
        row: row.to_string(),
        quote,
    }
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

/// What a hit shows of the item it quotes.
pub struct Quoter {
    /// The search's words, lowercased.
    terms: Vec<String>,
}

impl Quoter {
    pub fn new(free_text: &str) -> Self {
        let mut terms = words(free_text);
        terms.sort();
        terms.dedup();
        Self { terms }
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
            self.terms.iter().filter(|t| holds(&words, t)).count()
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
    const FIRST: &str = "aaaaaaaa-0000-0000-0000-000000000001";
    const SECOND: &str = "bbbbbbbb-0000-0000-0000-000000000002";

    /// The row and the item quoted for a hit in `CHAT` on `item`.
    fn landed(item: Option<&str>, kept: Option<&Kept>, documents_only: bool) -> (String, String) {
        let hit = SearchHit {
            score: 1.0,
            item: item.map(String::from),
            words: None,
            passage: None,
        };
        let Landed { row, quote } = land(CHAT, &hit, kept, documents_only);
        let Quote::Item(quote) = quote else {
            panic!("a hit by words is quoted from an item: {quote:?}")
        };
        (row, quote)
    }

    fn only(rows: &[&str]) -> Kept {
        Kept::Sections(rows.iter().map(|r| r.to_string()).collect())
    }

    fn at(row: &str, quote: &str) -> (String, String) {
        (row.to_string(), quote.to_string())
    }

    #[test]
    fn a_hit_lands_on_the_item_the_index_names() {
        assert_eq!(landed(Some(SECOND), None, false), at(SECOND, SECOND));
        assert_eq!(landed(None, None, false), at(CHAT, CHAT));
    }

    /// A hit on a message the filters drop lands on a row they keep: the
    /// document's own, else the first message.
    #[test]
    fn a_hit_lands_only_on_a_row_the_filters_keep() {
        let own = only(&[CHAT, SECOND]);
        assert_eq!(landed(Some(FIRST), Some(&own), false), at(CHAT, CHAT));
        assert_eq!(
            landed(Some(FIRST), Some(&Kept::Whole), false),
            at(CHAT, CHAT)
        );
        let messages = only(&[SECOND, FIRST]);
        assert_eq!(landed(None, Some(&messages), false), at(FIRST, FIRST));
        let second = only(&[SECOND]);
        assert_eq!(
            landed(Some(FIRST), Some(&second), false),
            at(SECOND, SECOND)
        );
    }

    /// `is:document`: the row is the document's, but the quote is the
    /// message the hit matched, so the list shows why it was found.
    #[test]
    fn a_document_search_quotes_the_message_it_matched() {
        let whole = Kept::Whole;
        assert_eq!(landed(Some(SECOND), Some(&whole), true), at(CHAT, SECOND));
        assert_eq!(landed(None, Some(&whole), true), at(CHAT, CHAT));
    }

    /// The quote starts at the first line holding one of the search's
    /// words, or a word sharing its first five letters; with none, at the
    /// first line.
    #[test]
    fn a_quote_starts_at_the_first_line_holding_a_search_word() {
        let said = "## Assistant\nsecond message text\n";
        for terms in ["Second message", "seconds"] {
            assert_eq!(Quoter::new(terms).quote(said), "second message text");
        }
        assert_eq!(
            Quoter::new("tea").quote(said),
            "## Assistant\nsecond message text"
        );
    }

    /// A hit by meaning is quoted from its chunk where it is shown at the
    /// message it names, or at its document; one the search's filters moved
    /// to another message is quoted from that one.
    #[test]
    fn a_hit_by_meaning_is_quoted_from_its_chunk() {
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
        let hit = |item: Option<&str>| SearchHit {
            score: 1.0,
            item: item.map(String::from),
            words: None,
            passage: Some(passage.clone()),
        };
        let chunk = Quote::Passage(passage.clone());
        for (named, documents_only) in [(Some(SECOND), false), (Some(SECOND), true), (None, false)]
        {
            let landed = land(CHAT, &hit(named), None, documents_only);
            assert_eq!(landed.quote, chunk, "{named:?} {documents_only}");
        }
        let first = only(&[FIRST]);
        let landed = land(CHAT, &hit(Some(SECOND)), Some(&first), false);
        assert_eq!(landed.row, FIRST);
        assert_eq!(landed.quote, Quote::Item(FIRST.into()));
    }

    /// A passage is quoted from where a row's length of it holds the most
    /// of the search's words, whole sentences where it can, and from its
    /// top where it holds none.
    #[test]
    fn a_passage_is_quoted_where_it_holds_the_most_words() {
        let dull = "Nothing happened on deck twelve with Mr. Barclay all day. ".repeat(6);
        let best = "Then Mr. Worf raged at the\nRomulans. It ended well.";
        let text = format!("Worf slept.\n\n{dull}{best}");
        let quote = |typed: &str| Quoter::new(typed).quote_passage(&text).to_string();
        assert_eq!(quote("Worf raging at Romulans"), best);
        assert_eq!(quote("sleep"), text, "no word of it is there");
        assert_eq!(quote("worf"), text);
    }
}
