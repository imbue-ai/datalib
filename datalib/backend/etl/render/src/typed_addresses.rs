//! Markdown another program wrote from plain text, with the web addresses
//! in it as they were typed. A converter escapes `_`, `~` and `&` wherever
//! they stand, and the page links a bare address as it finds it, backslash
//! included, so `a\_b` opened the wrong page.

use std::ops::Range;

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

use crate::html::{next_bare_url, starts_reference};

/// `md` with each bare address that holds an escape written as `<address>`,
/// and each `\&` that needs no escape as `&`. Links and code stay as they
/// are.
pub fn addresses_as_typed(md: &str) -> String {
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();
    let mut run = Run::default();
    let mut inside = 0usize;
    for (event, at) in Parser::new_ext(md, Options::ENABLE_TABLES).into_offset_iter() {
        match event {
            Event::Text(text) if inside == 0 && md[at.clone()] == *text => {
                run.push(&text, at.start);
                continue;
            }
            Event::Start(Tag::Link { .. } | Tag::Image { .. } | Tag::CodeBlock(_)) => inside += 1,
            Event::End(TagEnd::Link | TagEnd::Image | TagEnd::CodeBlock) => inside -= 1,
            _ => {}
        }
        std::mem::take(&mut run).edits(md, &mut edits);
    }
    run.edits(md, &mut edits);

    let mut out = String::with_capacity(md.len());
    let mut from = 0;
    for (at, new) in edits {
        out.push_str(&md[from..at.start]);
        out.push_str(&new);
        from = at.end;
    }
    out.push_str(&md[from..]);
    out
}

/// Text that reads on without a break, and where each byte of it stands in
/// the markdown.
#[derive(Default)]
struct Run {
    text: String,
    at: Vec<usize>,
}

impl Run {
    fn push(&mut self, text: &str, start: usize) {
        self.text.push_str(text);
        self.at.extend(start..start + text.len());
    }

    fn edits(self, md: &str, edits: &mut Vec<(Range<usize>, String)>) {
        let mut from = 0;
        while let Some(found) = next_bare_url(&self.text[from..]) {
            let url = from + found.start..from + found.end;
            self.ampersands(from..url.start, md, edits);
            let at = self.at[url.start]..self.at[url.end - 1] + 1;
            let typed = &self.text[url.clone()];
            // A `|` would end the table cell the address may stand in.
            if at.len() != typed.len() && !typed.contains('|') {
                edits.push((at, format!("<{typed}>")));
            }
            from = url.end;
        }
        self.ampersands(from..self.text.len(), md, edits);
    }

    fn ampersands(&self, part: Range<usize>, md: &str, edits: &mut Vec<(Range<usize>, String)>) {
        for (i, _) in self.text[part.clone()].match_indices('&') {
            let i = part.start + i;
            let at = self.at[i];
            let is_escaped = md[..at].ends_with('\\') && (i == 0 || self.at[i - 1] + 1 < at);
            if is_escaped && !starts_reference(&self.text[i..]) {
                edits.push((at - 1..at, String::new()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_address_is_written_as_typed() {
        assert_eq!(
            addresses_as_typed(r"See https://e.invalid/a\_b?x=1\&y=\~2, or \_that\_."),
            r"See <https://e.invalid/a_b?x=1&y=~2>, or \_that\_."
        );
        assert_eq!(
            addresses_as_typed("| a |\n| --- |\n| https://e.invalid/a\\_b |"),
            "| a |\n| --- |\n| <https://e.invalid/a_b> |"
        );
        let plain = "See https://e.invalid/Risa_(planet).";
        assert_eq!(addresses_as_typed(plain), plain, "nothing in it is escaped");
    }

    #[test]
    fn an_ampersand_keeps_its_escape_only_before_a_reference() {
        assert_eq!(
            addresses_as_typed(r"\&c: Tea \& biscuits, AT\&T, \&lt; and \\\& on"),
            r"&c: Tea & biscuits, AT&T, \&lt; and \\& on"
        );
    }

    #[test]
    fn links_and_code_stay_as_they_are() {
        for md in [
            r"[https://e.invalid/a\_b](https://e.invalid/a_b)",
            r"![https://e.invalid/a\_b \& c](x.png)",
            r"`https://e.invalid/a\_b \& c`",
            "```\nhttps://e.invalid/a\\_b \\& c\n```",
        ] {
            assert_eq!(addresses_as_typed(md), md);
        }
    }
}
