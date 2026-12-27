//! The keyword index holds words and no symbols. FTS5's tokenizer means the
//! same, but knows Unicode as of 2012 and reads a symbol added since as a
//! letter (`fts_facts_test`), so the symbols are taken out before it sees
//! them, of what is indexed and of what is asked for alike.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

/// ASCII is left to the tokenizer, which knows all of it. Marks stay: an
/// accent written apart from its letter is part of the word.
static SYMBOL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\p{S}\p{P}&&\P{ASCII}]").expect("a valid pattern"));

/// `text` with a space for every symbol and punctuation mark outside ASCII.
pub fn without_symbols(text: &str) -> Cow<'_, str> {
    if text.is_ascii() {
        return Cow::Borrowed(text);
    }
    SYMBOL.replace_all(text, " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_letters_and_marks_of_every_script_are_kept() {
        for text in [
            "会議は明日です",
            "ラーメン 時々 カ\u{3099}",
            "𠮷野家",
            "我们明天开会",
            "안녕하세요 여러분",
            "नमस्ते दुनिया",
            "สวัสดีครับ",
            "مرحبا بالعالم",
            "cafe\u{301} naïve",
        ] {
            assert_eq!(without_symbols(text), text);
        }
        assert_eq!(without_symbols("会議🤣明日。"), "会議 明日 ");
    }
}
