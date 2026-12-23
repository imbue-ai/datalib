//! A search's words to rank by (`ParsedQuery::free_text`) as FTS5 queries
//! over the keyword index's titles and bodies. Quotes, `+` and `-` are
//! filters on a row's text by the time the words get here (`db.rs`).

use datalib_query::tokenize;
use datalib_search_index::WordsQuery;

use crate::db::{fts5_word, phrase};

/// Every word required ([`WordsQuery::every`]). `None` with no word.
pub fn fts5_query(s: &str) -> Option<WordsQuery> {
    let words: Vec<String> = tokenize(s).iter().map(|w| fts5_word(w)).collect();
    WordsQuery::every(&words)
}

/// Several words as one phrase: the documents holding them in the order
/// typed, which a search ranks above those holding them anywhere. `None`
/// for one word.
pub fn fts5_phrase_query(s: &str) -> Option<WordsQuery> {
    let words = tokenize(s);
    (words.len() >= 2)
        .then(|| WordsQuery::every(&[phrase(&words.join(" "))]))
        .flatten()
}

/// Each word apart, for `Reader::page_words`: a page holds the words
/// between its pieces where a message holds them all at once. `None` for
/// fewer than two, which [`fts5_query`] already asks of each piece.
pub fn fts5_page_terms(s: &str) -> Option<Vec<String>> {
    let words: Vec<String> = tokenize(s).iter().map(|w| fts5_word(w)).collect();
    (words.len() >= 2).then_some(words)
}

#[cfg(test)]
mod fts5_tests {
    use super::*;

    #[test]
    fn several_words_make_one_phrase() {
        assert_eq!(
            fts5_phrase_query("warp core breach"),
            Some(WordsQuery {
                anywhere: r#"{title body} : ("warp core breach")"#.into(),
                title: r#"{title} : ("warp core breach")"#.into(),
            })
        );
        assert_eq!(fts5_phrase_query("warp"), None);
    }

    /// Every word is in the piece or its context, and one in the piece
    /// itself: a piece is not found by the names above it alone.
    #[test]
    fn every_word_is_required_and_one_is_the_pieces_own() {
        assert_eq!(
            fts5_query("warp core deck"),
            Some(WordsQuery {
                anywhere: r#"{title body context} : ("warp" AND "core" AND "deck") AND {title body} : ("warp" OR "core" OR "deck")"#.into(),
                title: r#"{title context} : ("warp" AND "core" AND "deck") AND {title} : ("warp" OR "core" OR "deck")"#.into(),
            })
        );
        assert_eq!(
            fts5_query("warp"),
            Some(WordsQuery {
                anywhere: r#"{title body} : ("warp")"#.into(),
                title: r#"{title} : ("warp")"#.into(),
            })
        );
        assert_eq!(fts5_query(""), None);
    }

    /// A pull request is found in each way a text writes it.
    #[test]
    fn a_reference_is_any_of_its_spellings() {
        assert_eq!(
            fts5_query("warp-core#1701 breach").map(|q| q.anywhere),
            Some(
                "{title body context} : ((\"warp-core 1701\" OR \"warp-core pull 1701\" \
                 OR \"warp-core issues 1701\" OR \"warp-core merge_requests 1701\") \
                 AND \"breach\") AND {title body} : ((\"warp-core 1701\" \
                 OR \"warp-core pull 1701\" OR \"warp-core issues 1701\" \
                 OR \"warp-core merge_requests 1701\") OR \"breach\")"
                    .into()
            )
        );
    }

    /// A quote typed inside a word cannot end the phrase it is put in.
    #[test]
    fn a_quote_inside_a_word_is_doubled() {
        assert_eq!(
            fts5_query("o\"brien").map(|q| q.anywhere),
            Some(r#"{title body} : ("o""brien")"#.into())
        );
    }

    /// The index holds no symbol, so a phrase pasted with one asks for the
    /// words around it.
    #[test]
    fn a_symbol_in_a_phrase_is_not_asked_for() {
        assert_eq!(
            phrase("sweep\u{1f923} \u{1f6f0} complete"),
            "\"sweep    complete\""
        );
        assert_eq!(
            phrase("caf\u{e9} e\u{301}t\u{e9}"),
            "\"caf\u{e9} e\u{301}t\u{e9}\""
        );
    }

    #[test]
    fn a_pages_words_are_asked_one_at_a_time() {
        assert_eq!(
            fts5_page_terms("bedroom air").unwrap(),
            [r#""bedroom""#, r#""air""#]
        );
        assert_eq!(fts5_page_terms("bedroom"), None);
    }
}
