//! Land a search hit on a node. The search index names the item it
//! matched, so a hit lands by id and reads nothing: every hit of a search
//! can be landed, to sort or group by. What the landed item says is read
//! by the caller for the hits a page shows, and cut by [`Quoter`].

use std::cmp::Reverse;
use std::collections::VecDeque;
use std::ops::Range;

use datalib_schema::datalib_nodes::PREVIEW_CHARS;
use datalib_search_index::{HeldPassage, Kept, Passage};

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
    /// The chunk of the item whose meaning is nearest; `None` for a hit by
    /// words alone, or at a picture.
    pub passage: Option<HeldPassage>,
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
    Passage(HeldPassage),
    /// An item found by its words, and its chunk whose meaning matched.
    Both(String, HeldPassage),
}

impl Quote {
    pub fn item(&self) -> Option<&str> {
        match self {
            Quote::Item(item) | Quote::Both(item, _) => Some(item),
            Quote::Passage(_) => None,
        }
    }

    pub fn passage(&self) -> Option<Passage> {
        match self {
            Quote::Item(_) => None,
            Quote::Passage(held) | Quote::Both(_, held) => held.passage(),
        }
    }
}

/// The row `hit` on `document` lands on, of those the search's filters
/// keep of it (all when `None`): the item it names, else the document's
/// own row, else the first message kept, by uuid, which is the order they
/// were said in. A search for documents (`documents_only`) lands on the
/// document's own row and quotes the item that matched. A hit by meaning
/// is quoted from its chunk, and one by words too from that or the item,
/// unless the filters moved it to another row.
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
    let says = item.filter(|_| documents_only).unwrap_or(row).to_string();
    let chunk = hit.passage.clone();
    let quote = match chunk.filter(|_| quotes_its_chunk(item, row, documents_only)) {
        Some(passage) if hit.words.is_some() => Quote::Both(says, passage),
        Some(passage) => Quote::Passage(passage),
        None => Quote::Item(says),
    };
    Landed {
        row: row.to_string(),
        quote,
    }
}

/// Whether a hit by meaning shown at `row` is quoted from its chunk: not
/// where the search's filters moved it off the `item` it matched.
fn quotes_its_chunk(item: Option<&str>, row: &str, documents_only: bool) -> bool {
    documents_only || item.is_none_or(|item| item == row)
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

/// A word of the search, as a text is searched for it: itself, or for one
/// over five letters every word sharing its first five, so "imminent"
/// finds "imminently".
struct Term {
    stem: String,
    whole: bool,
}

impl Term {
    fn new(word: &str) -> Self {
        let stem: String = word.chars().take(5).collect();
        let whole = stem.len() == word.len();
        Self { stem, whole }
    }

    fn is(&self, word: &str) -> bool {
        match self.whole {
            true => word == self.stem,
            false => word.starts_with(&self.stem),
        }
    }
}

/// A run of letters and digits in a text: its bytes, and how many
/// characters come before it.
#[derive(Clone)]
struct Word {
    bytes: Range<usize>,
    nth: usize,
}

fn words_in(text: &str) -> impl Iterator<Item = Word> + '_ {
    let mut chars = text.char_indices().enumerate();
    std::iter::from_fn(move || {
        let (nth, (start, _)) = chars.find(|(_, (_, c))| c.is_alphanumeric())?;
        let end = chars.find(|(_, (_, c))| !c.is_alphanumeric());
        let bytes = start..end.map_or(text.len(), |(_, (at, _))| at);
        Some(Word { bytes, nth })
    })
}

/// What a hit shows of the item it quotes.
pub struct Quoter {
    terms: Vec<Term>,
}

impl Quoter {
    pub fn new(free_text: &str) -> Self {
        let mut typed = words(free_text);
        typed.sort();
        typed.dedup();
        Self {
            terms: typed.iter().map(|w| Term::new(w)).collect(),
        }
    }

    /// Where a quote of `text`, what an item says, starts: at the line
    /// where [`Self::closest`] begins, or inside it where the line begins
    /// too far back to show them; at its top when it holds none of the
    /// search's words.
    pub fn item_from(&self, text: &str) -> usize {
        self.closest(text).map_or(0, |(_, found)| {
            let line = text[..found.start].rfind('\n').map_or(0, |at| at + 1);
            match line >= earliest(text, &found) {
                true => line,
                false => sentence(text, &found),
            }
        })
    }

    /// Where a quote of `text`, what the chunk that matched by meaning
    /// says, starts: at the sentence where [`Self::closest`] begins, or at
    /// its top where it is short, or holds none of the search's words: its
    /// meaning matched and not its words.
    pub fn passage_from(&self, text: &str) -> usize {
        if !past_opening(text, text.len()) {
            return 0;
        }
        self.closest(text)
            .map_or(0, |(_, found)| sentence(text, &found))
    }

    /// Whether a hit by words and by meaning is quoted from `item` and not
    /// from `chunk`, the part of it nearest in meaning: where it holds more
    /// of the search's words together somewhere else.
    pub fn better_in_item(&self, item: &str, chunk: &str) -> bool {
        self.most_together(item) > self.most_together(chunk)
    }

    /// How many of the search's words [`Self::closest`] holds.
    fn most_together(&self, text: &str) -> usize {
        self.closest(text).map_or(0, |(most, _)| most)
    }

    /// The bytes from the first to the last of the search's words where a
    /// row's length of `text` holds the most of them, and how many that is:
    /// of several such places the one where they are closest together, then
    /// the first.
    fn closest(&self, text: &str) -> Option<(usize, Range<usize>)> {
        let mut near: VecDeque<(usize, Word)> = VecDeque::new();
        let mut held = vec![0usize; self.terms.len()];
        let mut best = (0, Reverse(0));
        let mut found = None;
        for (term, word) in self.said_in(text) {
            let past = word.nth + text[word.bytes.clone()].chars().count();
            let (nth, end) = (word.nth, word.bytes.end);
            held[term] += 1;
            near.push_back((term, word));
            while let Some((term, first)) = near.front() {
                if past - first.nth <= PREVIEW_CHARS && held[*term] == 1 {
                    break;
                }
                held[*term] -= 1;
                near.pop_front();
            }
            let Some((_, first)) = near.front() else {
                continue;
            };
            let most = held.iter().filter(|&&n| n > 0).count();
            let place = (most, Reverse(nth - first.nth));
            if place > best {
                best = place;
                found = Some((most, first.bytes.start..end));
            }
        }
        found
    }

    /// Each of the search's words in `text`, in order, by its place in
    /// `terms`. A word two of them find is given for each.
    fn said_in<'a>(&'a self, text: &'a str) -> impl Iterator<Item = (usize, Word)> + 'a {
        words_in(text).flat_map(move |word| {
            let said = text[word.bytes.clone()].to_lowercase();
            let finds = move |(_, term): &(usize, &Term)| term.is(&said);
            let terms = self.terms.iter().enumerate().filter(finds);
            terms.map(move |(at, _)| (at, word.clone()))
        })
    }
}

/// Whether byte `at` of `text` is past what a row shows of its opening.
pub fn past_opening(text: &str, at: usize) -> bool {
    let shown = text.char_indices().nth(PREVIEW_CHARS);
    shown.is_some_and(|(end, _)| at >= end)
}

/// The furthest back a quote of `text` may start and still show all of
/// `found`.
fn earliest(text: &str, found: &Range<usize>) -> usize {
    let mut back = text[..found.end].char_indices().rev();
    back.nth(PREVIEW_CHARS - 1).map_or(0, |(at, _)| at)
}

/// The last sentence of `text` that shows all of `found`, or the last line
/// where no sentence does, or else `found` itself.
fn sentence(text: &str, found: &Range<usize>) -> usize {
    let shows = earliest(text, found)..=found.start;
    starts(&text[..found.end])
        .into_iter()
        .filter(|(from, _)| shows.contains(from))
        .max_by_key(|(from, sentence)| (*sentence, *from))
        .map_or(found.start, |(from, _)| from)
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

    fn quoted<'t>(typed: &str, text: &'t str) -> &'t str {
        text[Quoter::new(typed).item_from(text)..].trim_end()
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

    /// The quote starts at the line holding the search's word, or one
    /// sharing its first five letters; with none, at the first line.
    #[test]
    fn a_quote_starts_at_the_line_holding_a_search_word() {
        let said = "## Assistant\nsecond message text\n";
        for terms in ["Second message", "seconds"] {
            assert_eq!(quoted(terms, said), "second message text");
        }
        assert_eq!(quoted("tea", said), "## Assistant\nsecond message text");
    }

    /// A long item says a common word of the search long before the passage
    /// that was typed; the quote starts at the passage.
    #[test]
    fn a_quote_starts_where_the_words_are_closest_together() {
        let dull = "Nothing happened on deck twelve all day.\n".repeat(20);
        let said = format!(
            "A stubborn door on deck two.\n{dull}The proud captain was away.\n{dull}\
             \"Stubborn, proud Klingon!\" cried Picard.\n{dull}"
        );
        let starts = |typed: &str, with: &str| {
            let quote = quoted(typed, &said);
            assert!(quote.starts_with(with), "{typed}: {quote}");
        };
        starts("stubborn proud klingon", "\"Stubborn, proud Klingon!");
        starts("proud stubborn", "\"Stubborn, proud Klingon!");
        starts("stubborn", "A stubborn door");
        starts("proud", "The proud captain");
    }

    /// Where the words are far into one long line, the quote starts at
    /// their sentence, and at the words where that is long too.
    #[test]
    fn a_quote_shows_its_words_wherever_they_are_on_a_line() {
        let dull = "Nothing happened on deck twelve all day. ".repeat(20);
        let said = format!("{dull}Then Mr. Worf raged at the Romulans. {dull}");
        let quote = quoted("worf romulans", &said);
        assert!(quote.starts_with("Then Mr. Worf raged"), "{quote}");
        let unended = said.replace('.', ",");
        let quote = quoted("worf romulans", &unended);
        assert!(quote.starts_with("Worf raged"), "{quote}");
    }

    /// A hit by meaning is quoted from its chunk where it is shown at the
    /// message it names, or at its document; one the search's filters moved
    /// to another message is quoted from that one.
    #[test]
    fn a_hit_by_meaning_is_quoted_from_its_chunk_where_it_lands() {
        assert!(quotes_its_chunk(Some(SECOND), SECOND, false));
        assert!(quotes_its_chunk(Some(SECOND), CHAT, true));
        assert!(quotes_its_chunk(None, CHAT, false));
        assert!(!quotes_its_chunk(Some(SECOND), FIRST, false));
    }

    /// A passage is quoted from where a row's length of it holds the most
    /// of the search's words, whole sentences where it can, and from its
    /// top where it holds none.
    #[test]
    fn a_passage_is_quoted_where_it_holds_the_most_words() {
        let dull = "Nothing happened on deck twelve with Mr. Barclay all day. ".repeat(6);
        let best = "Then Mr. Worf raged at the\nRomulans. It ended well.";
        let text = format!("Worf slept.\n\n{dull}{best}");
        let quote = |typed: &str| text[Quoter::new(typed).passage_from(&text)..].to_string();
        assert_eq!(quote("Worf raging at Romulans"), best);
        assert_eq!(quote("sleep"), text, "no word of it is there");
        assert_eq!(quote("worf"), text);
    }
}
