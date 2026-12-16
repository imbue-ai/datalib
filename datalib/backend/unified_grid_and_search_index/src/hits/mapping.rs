//! Land a search hit on a node. The search index names the item it
//! matched, so a hit lands by id and reads nothing: every hit of a search
//! can be landed, to sort or group by. What the landed item says is read
//! by the caller for the hits a page shows, and cut by [`Quoter`].

use datalib_search_index::Kept;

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

/// Where a hit landed, by uuid: the row, and the item whose text to quote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Landed {
    pub row: String,
    pub quote: String,
}

/// The row `hit` on `document` lands on, of those the search's filters
/// keep of it (all when `None`): the item it names, else the document's
/// own row, else the first message kept, by uuid, which is the order they
/// were said in. A search for documents (`documents_only`) lands on the
/// document's own row and quotes the item that matched.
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
    let quote = item.filter(|_| documents_only).unwrap_or(row);
    Landed {
        row: row.to_string(),
        quote: quote.to_string(),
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
        };
        let Landed { row, quote } = land(CHAT, &hit, kept, documents_only);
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
}
