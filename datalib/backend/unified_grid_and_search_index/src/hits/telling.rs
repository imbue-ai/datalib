//! Which of a search's words tell one result from another. "with" is in
//! nearly every text, so a quote chosen for holding it, or a mark on it,
//! points at nothing. Ranking takes every word typed: this is only for
//! what a result shows.

use super::mapping::words;

/// English words that only hold a sentence together. One that is as often
/// a name or a thing ("will", "may", "us") is left out: marking it when it
/// says little costs less than not marking it when it is what was meant.
const COMMON: &[&str] = &[
    "about", "after", "all", "also", "an", "and", "any", "are", "as", "at", "be", "been", "before",
    "being", "but", "by", "can", "could", "did", "do", "does", "for", "from", "had", "has", "have",
    "he", "her", "here", "him", "his", "how", "if", "in", "into", "is", "it", "its", "just", "me",
    "more", "most", "my", "no", "not", "of", "off", "on", "or", "our", "out", "over", "she",
    "should", "so", "some", "such", "than", "that", "the", "their", "them", "then", "there",
    "these", "they", "this", "those", "to", "too", "under", "up", "very", "was", "we", "were",
    "what", "when", "where", "which", "while", "who", "whom", "whose", "why", "with", "would",
    "you", "your",
];

/// The words of `free_text` worth pointing at in a result, lowercased, each
/// once: all but the common ones, or every one where they are all common
/// ("to be or not to be").
pub fn telling(free_text: &str) -> Vec<String> {
    let mut asked = words(free_text);
    let mut seen = std::collections::HashSet::new();
    asked.retain(|w| seen.insert(w.clone()));
    let uncommon: Vec<String> = asked
        .iter()
        .filter(|w| !COMMON.contains(&w.as_str()))
        .cloned()
        .collect();
    if uncommon.is_empty() {
        asked
    } else {
        uncommon
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_common_word_tells_nothing_beside_another() {
        for (typed, want) in [
            (
                "Tense moments with the Romulans, tense",
                &["tense", "moments", "romulans"][..],
            ),
            ("to be or not to be", &["to", "be", "or", "not"]),
            ("with", &["with"]),
            ("Will Riker", &["will", "riker"]),
            ("", &[]),
        ] {
            assert_eq!(telling(typed), want, "{typed}");
        }
    }
}
