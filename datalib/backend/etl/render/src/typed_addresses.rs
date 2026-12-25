//! Markdown another program wrote from HTML, with the web addresses in it
//! as they were typed. A converter escapes `_`, `~`, `$` and `&` wherever
//! they stand, and the page links a bare address as it finds it, backslash
//! included, so `a\_b` opened the wrong page.

use std::ops::Range;

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

use crate::html::{next_bare_url, starts_reference};

/// `md` with each bare address that holds an escape written as `<address>`,
/// and each `\&` and `\$` that needs no escape without it, in an image's
/// address too. Code stays as it is.
pub fn addresses_as_typed(md: &str) -> String {
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();
    let mut run = Run::default();
    let (mut links, mut images, mut code) = (0usize, 0usize, 0usize);
    for (event, at) in Parser::new_ext(md, Options::ENABLE_TABLES).into_offset_iter() {
        match &event {
            Event::Text(text) if images + code == 0 && md[at.clone()] == **text => {
                run.push(text, at.start);
                continue;
            }
            _ => std::mem::take(&mut run).edits(md, links > 0, &mut edits),
        }
        match event {
            Event::Start(Tag::Link { .. }) => links += 1,
            Event::End(TagEnd::Link) => links -= 1,
            Event::Start(Tag::Image { .. }) => {
                if images == 0 {
                    image_edits(md, at, &mut edits);
                }
                images += 1;
            }
            Event::End(TagEnd::Image) => images -= 1,
            Event::Start(Tag::CodeBlock(_)) => code += 1,
            Event::End(TagEnd::CodeBlock) => code -= 1,
            _ => {}
        }
    }
    run.edits(md, links > 0, &mut edits);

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

/// Whether the `&` or `$` that `text` begins with reads as itself with no
/// backslash before it.
fn needs_no_escape(text: &str) -> bool {
    text.starts_with('$') || (text.starts_with('&') && !starts_reference(text))
}

fn image_edits(md: &str, image: Range<usize>, edits: &mut Vec<(Range<usize>, String)>) {
    let mut from = image.start;
    while let Some(i) = md[from..image.end].find('\\') {
        let at = from + i;
        let escaped = &md[at + 1..image.end];
        if needs_no_escape(escaped) {
            edits.push((at..at + 1, String::new()));
        }
        from = at + 1 + escaped.chars().next().map_or(0, char::len_utf8);
    }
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

    fn edits(self, md: &str, in_a_link: bool, edits: &mut Vec<(Range<usize>, String)>) {
        let mut from = 0;
        while let Some(found) = next_bare_url(&self.text[from..]).filter(|_| !in_a_link) {
            let url = from + found.start..from + found.end;
            self.escapes(from..url.start, md, edits);
            let at = self.at[url.start]..self.at[url.end - 1] + 1;
            let typed = &self.text[url.clone()];
            // A `|` would end the table cell the address may stand in.
            if at.len() != typed.len() && !typed.contains('|') {
                edits.push((at, format!("<{typed}>")));
            }
            from = url.end;
        }
        self.escapes(from..self.text.len(), md, edits);
    }

    fn escapes(&self, part: Range<usize>, md: &str, edits: &mut Vec<(Range<usize>, String)>) {
        for (i, _) in self.text[part.clone()].match_indices(['&', '$']) {
            let i = part.start + i;
            let at = self.at[i];
            let is_escaped = md[..at].ends_with('\\') && (i == 0 || self.at[i - 1] + 1 < at);
            if is_escaped && needs_no_escape(&self.text[i..]) {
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
    fn an_escape_no_reader_needs_goes() {
        assert_eq!(
            addresses_as_typed(r"\&c: Tea \& biscuits, \$5, \&lt; and \\\& on"),
            r"&c: Tea & biscuits, $5, \&lt; and \\& on"
        );
        assert_eq!(
            addresses_as_typed(r"[![Q\&A\_1](i.png?a=1\&b=2\&lt;) Tea \& co](https://e.invalid)"),
            r"[![Q&A\_1](i.png?a=1&b=2\&lt;) Tea & co](https://e.invalid)",
            "an image's address, and a link's text"
        );
    }

    #[test]
    fn an_address_in_a_link_or_in_code_stays_as_it_is() {
        for md in [
            r"[https://e.invalid/a\_b](https://e.invalid/a_b)",
            r"![https://e.invalid/a\_b](x.png)",
            r"`https://e.invalid/a\_b \& c`",
            "```\nhttps://e.invalid/a\\_b \\& c\n```",
        ] {
            assert_eq!(addresses_as_typed(md), md);
        }
    }
}
