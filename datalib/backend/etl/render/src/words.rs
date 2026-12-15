//! Plain words, and the reader of the one markup someone else hands us
//! that a piece keeps as written: markdown ([`of_markdown`]). Words carry
//! no markup, link targets or escapes; a block ends in a blank line, a
//! line in a line break, a list item keeps its `- `, a table row's cells
//! are joined by ` · `, and code is as written.

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

/// What a piece says as words, and the byte offset in `text` of each
/// heading of the top two levels: search starts a chunk there, so an edit
/// under one heading moves only the chunks under it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Words {
    pub text: String,
    pub parts: Vec<usize>,
}

/// What markdown someone else wrote says: an assistant's reply, a note, a
/// pull request's body. A link says its text, an image its alt text, and
/// an email or phone link `Name <address>`, the address one would type. A
/// tag says nothing but the text inside it, and a `<br>` breaks a line.
pub fn of_markdown(md: &str) -> Words {
    let mut out = Out::default();
    put_markdown(md, &mut out);
    out.finish()
}

pub(crate) fn put_markdown(md: &str, out: &mut Out) {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES;
    let mut lists: Vec<Option<u64>> = Vec::new();
    let mut links: Vec<(usize, String)> = Vec::new();
    let mut first_cell = true;
    let mut html = String::new();
    for event in Parser::new_ext(md, options) {
        match event {
            Event::Start(tag) => match tag {
                Tag::Heading { level, .. } => {
                    out.block();
                    if (level as usize) <= 2 {
                        out.part();
                    }
                }
                Tag::List(start) => {
                    out.line();
                    lists.push(start);
                }
                Tag::Item => {
                    out.line();
                    match lists.last_mut() {
                        Some(Some(n)) => {
                            out.text(&format!("{n}. "));
                            *n += 1;
                        }
                        _ => out.text("- "),
                    }
                }
                Tag::TableRow | Tag::TableHead => {
                    out.line();
                    first_cell = true;
                }
                Tag::TableCell => {
                    if !first_cell {
                        out.text(" · ");
                    }
                    first_cell = false;
                }
                Tag::Image { .. } => {}
                Tag::Link { dest_url, .. } => links.push((out.len(), dest_url.to_string())),
                Tag::CodeBlock(CodeBlockKind::Fenced(_) | CodeBlockKind::Indented) => out.line(),
                _ => {}
            },
            Event::End(end) => match end {
                TagEnd::Paragraph
                | TagEnd::Heading(_)
                | TagEnd::CodeBlock
                | TagEnd::Table
                | TagEnd::BlockQuote(_)
                | TagEnd::FootnoteDefinition => out.block(),
                TagEnd::HtmlBlock => {
                    put_tags(&std::mem::take(&mut html), out);
                    out.block();
                }
                TagEnd::List(_) => {
                    lists.pop();
                    out.block();
                }
                TagEnd::Item | TagEnd::TableHead | TagEnd::TableRow => out.line(),
                TagEnd::Link => {
                    if let Some((at, dest)) = links.pop() {
                        out.address(at, &dest);
                    }
                }
                _ => {}
            },
            Event::Text(t) | Event::Code(t) => out.text(&t),
            // A block of HTML comes a line at a time, and a tag or a
            // comment may span lines.
            Event::Html(h) => html.push_str(&h),
            Event::InlineHtml(h) => put_tags(&h, out),
            Event::SoftBreak | Event::HardBreak => out.line(),
            Event::TaskListMarker(done) => out.text(if done { "[x] " } else { "[ ] " }),
            Event::FootnoteReference(name) => out.text(&format!("[{name}]")),
            Event::Rule => out.block(),
            Event::InlineMath(t) | Event::DisplayMath(t) => out.text(&t),
        }
    }
}

/// HTML's elements, by name. A `<word>` that names none (`<unnamed>` in a
/// panic message, `Vec<String>`) is text a person wrote, not a tag.
const HTML_ELEMENTS: &str = "\
    a abbr address area article aside audio b base bdi bdo blockquote body \
    br button canvas caption center cite code col colgroup data datalist \
    dd del details dfn dialog div dl dt em embed fieldset figcaption \
    figure font footer form h1 h2 h3 h4 h5 h6 head header hgroup hr html i \
    iframe img input ins kbd label legend li link main map mark menu meta \
    meter nav noscript object ol optgroup option output p param picture \
    pre progress q rp rt ruby s samp script search section select slot \
    small source span strike strong style sub summary sup svg table tbody \
    td template textarea tfoot th thead time title tr track tt u ul var \
    video wbr";

/// Raw HTML inside someone's markdown: the text between its tags, its
/// references read, and a line break where an element starts a line.
fn put_tags(html: &str, out: &mut Out) {
    let mut rest = html;
    while let Some(lt) = rest.find('<') {
        out.text(&datalib_html_entities::decode(&rest[..lt]));
        rest = &rest[lt..];
        if let Some(comment) = rest.strip_prefix("<!--") {
            rest = comment.split_once("-->").map_or("", |(_, after)| after);
            continue;
        }
        let name = rest[1..].trim_start_matches('/');
        let name = name.split(|c: char| !c.is_ascii_alphanumeric()).next();
        let name = name.unwrap_or_default().to_ascii_lowercase();
        let end = rest.find('>').map_or(rest.len(), |gt| gt + 1);
        if !HTML_ELEMENTS.split(' ').any(|e| e == name) {
            out.text(&rest[..end]);
        } else if matches!(name.as_str(), "br" | "p" | "div" | "li" | "tr" | "summary") {
            out.line();
        }
        rest = &rest[end..];
    }
    out.text(&datalib_html_entities::decode(rest));
}

/// The address an email or phone link points at, where its text does not
/// already say it.
fn typed_address(dest: &str, said: &str) -> Option<String> {
    let address = dest
        .strip_prefix("mailto:")
        .or_else(|| dest.strip_prefix("tel:"))?;
    let address = address.split('?').next().unwrap_or(address).trim();
    (!address.is_empty() && !said.contains(address)).then(|| address.to_string())
}

/// Words as they are written out, kept tidy as they go: no spaces at a
/// line's end, at most one blank line in a row, none at either end.
#[derive(Debug, Default)]
pub(crate) struct Out {
    text: String,
    parts: Vec<usize>,
    /// The break owed before the next word: a line's (1) or a block's (2).
    owed: u8,
    part_owed: bool,
}

impl Out {
    pub(crate) fn text(&mut self, s: &str) {
        let mut breaks = 0u8;
        for (n, line) in s.split('\n').enumerate() {
            if n > 0 {
                breaks = breaks.saturating_add(1);
            }
            if line.trim().is_empty() {
                // The space between two runs of one line.
                let between = n == 0 && !line.is_empty() && self.owed == 0;
                if between && !self.text.is_empty() {
                    self.text.push(' ');
                }
                continue;
            }
            self.owe(breaks.min(2));
            breaks = 0;
            self.pay();
            self.text.push_str(line);
        }
        self.owe(breaks.min(2));
    }

    fn owe(&mut self, n: u8) {
        if !self.text.is_empty() {
            self.owed = self.owed.max(n);
        }
    }

    fn pay(&mut self) {
        if self.owed > 0 && !self.text.is_empty() {
            let kept = self.text.trim_end_matches([' ', '\t']).len();
            self.text.truncate(kept);
            self.text
                .push_str(if self.owed >= 2 { "\n\n" } else { "\n" });
        }
        self.owed = 0;
        if std::mem::take(&mut self.part_owed) {
            self.parts.push(self.text.len());
        }
    }

    pub(crate) fn line(&mut self) {
        self.owe(1);
    }

    pub(crate) fn block(&mut self) {
        self.owe(2);
    }

    /// What is written next starts a part ([`Words::parts`]).
    pub(crate) fn part(&mut self) {
        self.part_owed = true;
    }

    pub(crate) fn len(&self) -> usize {
        self.text.len()
    }

    /// After a link's text, written from `at`: the address it points at,
    /// where it is one a person would type and the text does not say it;
    /// the address alone where the link has no text.
    pub(crate) fn address(&mut self, at: usize, href: &str) {
        let said = &self.text[at.min(self.text.len())..];
        match typed_address(href, said) {
            Some(address) if said.trim().is_empty() => self.text(&address),
            Some(address) => self.text(&format!(" <{address}>")),
            None => {}
        }
    }

    pub(crate) fn finish(mut self) -> Words {
        let kept = self.text.trim_end().len();
        self.text.truncate(kept);
        self.parts.retain(|&p| p < self.text.len());
        Words {
            text: self.text,
            parts: self.parts,
        }
    }
}

#[cfg(test)]
#[path = "words_tests.rs"]
mod words_tests;
