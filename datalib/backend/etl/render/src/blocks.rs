//! What a piece of a document says, kept as a value: text as a person
//! typed it, markdown someone else wrote, or blocks built from a record's
//! fields. Two things are made of it whenever it is read: the markdown the
//! viewer and an export show ([`draw`]), where typed text is escaped, and
//! the plain words a row's preview and a hit's quote read ([`words`]),
//! which search reads with their structure marked
//! ([`structured_words`]). Markdown someone else wrote is read for its words by
//! [`crate::words::of_markdown`]; nothing reads markdown drawn here.

use anyhow::Context as _;
use datalib_handle::{Handle, HandleKind};
use datalib_schema::sections::TextForm;
use serde::{Deserialize, Serialize};

use crate::event::EventPage;
use crate::html::{
    close_open_blocks, emoji_image, escape_attr, escape_md_inline, escape_name_inline,
    escape_name_text, escape_text, md_code_block, md_code_span, md_link_dest, md_quote,
    next_bare_url, safe_url, typed_md, without_bidi_controls,
};
use crate::message::{chip_link, entity_link, stamp_text, stamp_text_html};
use crate::words::{Out, Words};

/// One block of what a piece says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Block {
    /// Text as a person typed it, its line breaks kept and its bare
    /// addresses linked.
    Plain(String),
    /// Markdown someone else wrote, as written: an assistant's reply, a
    /// note.
    Markdown(String),
    /// A heading, its level from 1 to 6.
    Heading(u8, Vec<Inline>),
    Para(Vec<Inline>),
    /// Each item is the blocks inside it; a list nested in an item is one
    /// of them. `start` is the first item's number, where they have one.
    List {
        start: Option<u64>,
        items: Vec<Vec<Block>>,
    },
    /// A table, its first row the header: an empty one where it has none.
    Table(Vec<Vec<Vec<Inline>>>),
    Rule,
    /// A drawing with what a diff changed marked on it, and what it
    /// draws ([`crate::diff`]).
    Marked {
        md: String,
        draws: Vec<Block>,
    },
    Code {
        lang: String,
        text: String,
    },
    Quote(Vec<Block>),
    /// An HTML element around blocks, which markdown reads inside it.
    Element {
        tag: String,
        attrs: Attrs,
        blocks: Vec<Block>,
    },
    /// An HTML element on one line around text, which markdown does not
    /// read: a chip in it is drawn as its name.
    Line {
        tag: String,
        attrs: Attrs,
        text: Vec<Inline>,
    },
}

/// A run of text inside a block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Inline {
    Text(String),
    /// A name, a title or a label: drawn without its bidi controls
    /// (`html::without_bidi_controls`).
    Name(String),
    Strong(Vec<Inline>),
    Em(Vec<Inline>),
    Code(String),
    Link {
        href: String,
        text: Vec<Inline>,
    },
    /// A person, drawn as a chip (`docs/dev/chips.md`): `handle` as
    /// `Handle::as_str` writes it. `shown` is the name the record itself
    /// gives them; one that gives none is named by their card when it is
    /// read ([`crate::names`]).
    Chip {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shown: Option<String>,
        handle: String,
    },
    /// Anything else the app resolves, drawn as a chip by its URI.
    Entity {
        text: String,
        href: String,
        title: String,
    },
    /// An RFC 3339 instant or a day, drawn as a `<time>`.
    Time(String),
    Image {
        alt: String,
        src: String,
    },
    /// An emoji that is a picture the source keeps: `name` is how it is
    /// typed (`:party-parrot:`).
    Emoji {
        name: String,
        src: String,
    },
    Element {
        tag: String,
        attrs: Attrs,
        text: Vec<Inline>,
    },
    Break,
}

/// An element's attributes, in order; an empty value is drawn as the
/// bare name (`controls`).
pub type Attrs = Vec<(String, String)>;

pub fn attrs(pairs: &[(&str, &str)]) -> Attrs {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Text as a person typed it; nothing where it is blank.
pub fn typed(s: &str) -> Vec<Block> {
    said(s, Block::Plain)
}

/// Markdown someone else wrote; nothing where it is blank.
pub fn markdown(s: &str) -> Vec<Block> {
    said(s, Block::Markdown)
}

fn said(s: &str, as_block: fn(String) -> Block) -> Vec<Block> {
    match s.trim().is_empty() {
        true => Vec::new(),
        false => vec![as_block(s.to_string())],
    }
}

/// Text as written, in a code block; nothing where it is blank.
pub fn code(lang: &str, s: &str) -> Vec<Block> {
    let as_code = |text: String| Block::Code {
        lang: lang.to_string(),
        text,
    };
    match s.trim().is_empty() {
        true => Vec::new(),
        false => vec![as_code(s.trim_end().to_string())],
    }
}

/// One line of text.
pub fn para(s: impl Into<String>) -> Block {
    Block::Para(vec![text(s)])
}

pub fn heading(level: u8, s: impl Into<String>) -> Block {
    Block::Heading(level, vec![text(s)])
}

/// What the page says of itself rather than of the record ("no
/// comments"), set apart from what the record says.
pub fn note(s: impl Into<String>) -> Block {
    Block::Para(vec![em(s)])
}

/// A table of two columns and no header, each fact beside its name.
pub fn facts<'a>(rows: impl IntoIterator<Item = (&'a str, Vec<Inline>)>) -> Block {
    let rows = rows
        .into_iter()
        .map(|(label, v)| vec![vec![text(label)], v]);
    Block::Table(std::iter::once(Vec::new()).chain(rows).collect())
}

/// A bulleted list, one item a line.
pub fn bullets(items: Vec<Vec<Inline>>) -> Block {
    Block::List {
        start: None,
        items: items.into_iter().map(|i| vec![Block::Para(i)]).collect(),
    }
}

/// Blocks folded under a summary a click opens.
pub fn fold(summary: Vec<Inline>, blocks: Vec<Block>) -> Block {
    let summary = line("summary", &[], summary);
    let inside = std::iter::once(summary).chain(blocks).collect();
    element(FOLD, &[], inside)
}

const FOLD: &str = "details";

pub fn text(s: impl Into<String>) -> Inline {
    Inline::Text(s.into())
}

pub fn name(s: impl Into<String>) -> Inline {
    Inline::Name(s.into())
}

pub fn strong(s: impl Into<String>) -> Inline {
    Inline::Strong(vec![text(s)])
}

pub fn em(s: impl Into<String>) -> Inline {
    Inline::Em(vec![text(s)])
}

/// Runs inside an HTML element with no attributes (`<s>`, `<sup>`).
pub fn tagged(tag: &str, text: Vec<Inline>) -> Inline {
    Inline::Element {
        tag: tag.to_string(),
        attrs: Attrs::new(),
        text,
    }
}

pub fn chip(shown: &str, handle: &Handle) -> Inline {
    Inline::Chip {
        shown: Some(shown.to_string()),
        handle: handle.as_str().to_string(),
    }
}

/// Someone the record names by handle alone.
pub fn by_handle(handle: &Handle) -> Inline {
    Inline::Chip {
        shown: None,
        handle: handle.as_str().to_string(),
    }
}

/// Someone a source names: a chip where it has a handle for them.
pub fn person(shown: &str, handle: Option<&Handle>) -> Inline {
    handle.map_or_else(|| name(shown), |h| chip(shown, h))
}

pub fn link(href: &str, text: Vec<Inline>) -> Inline {
    Inline::Link {
        href: href.to_string(),
        text,
    }
}

/// An address, linked and shown as it is.
pub fn url(href: &str) -> Inline {
    link(href, vec![text(href)])
}

const SOURCE_LINK: &str = "source-link";

/// The ↗ that opens the record where it came from.
pub fn source_link(url: &str) -> Inline {
    Inline::Element {
        tag: "a".to_string(),
        attrs: attrs(&[
            ("class", SOURCE_LINK),
            ("href", url),
            ("target", "_blank"),
            ("rel", "noopener noreferrer"),
        ]),
        text: vec![text("↗")],
    }
}

pub fn span(class: &str, text: Vec<Inline>) -> Inline {
    Inline::Element {
        tag: "span".to_string(),
        attrs: attrs(&[("class", class)]),
        text,
    }
}

/// Text a node's click lands on: the node of `uuid` (a reaction).
pub fn anchor(uuid: &str, text: Vec<Inline>) -> Inline {
    Inline::Element {
        tag: "span".to_string(),
        attrs: attrs(&[("id", &format!("m-{uuid}")), ("data-section-uuid", uuid)]),
        text,
    }
}

/// Text with its line breaks kept.
pub fn lines(value: &str) -> Vec<Inline> {
    joined(value.lines().map(|l| vec![text(l)]), Inline::Break)
}

/// Typed text as runs of a paragraph, for text with a chip in it: its line
/// breaks kept and its bare addresses linked, as [`Block::Plain`] draws it.
pub fn typed_runs(s: &str) -> Vec<Inline> {
    let line = |mut rest: &str| {
        let mut runs = Vec::new();
        while let Some(at) = next_bare_url(rest) {
            if at.start > 0 {
                runs.push(text(&rest[..at.start]));
            }
            runs.push(url(&rest[at.clone()]));
            rest = &rest[at.end..];
        }
        if !rest.is_empty() {
            runs.push(text(rest));
        }
        runs
    };
    joined(s.split('\n').map(line), Inline::Break)
}

/// `parts` one after another, `between` each two.
pub fn joined(parts: impl IntoIterator<Item = Vec<Inline>>, between: Inline) -> Vec<Inline> {
    let mut out = Vec::new();
    for (n, part) in parts.into_iter().enumerate() {
        if n > 0 {
            out.push(between.clone());
        }
        out.extend(part);
    }
    out
}

/// A label before what `blocks` say: on the line they open with, where
/// they open with one.
pub fn labelled(label: &str, mut blocks: Vec<Block>) -> Vec<Block> {
    let label = strong(label);
    match blocks.first_mut() {
        Some(Block::Para(line)) => drop(line.splice(0..0, [label, text(" ")])),
        _ => blocks.insert(0, Block::Para(vec![label])),
    }
    blocks
}

/// A place: a link to its `geo:` URI (RFC 5870), named by its coordinates
/// where nothing else names it, with the coordinates as its title
/// (`docs/user/rendered_documents.md` § "A place").
pub fn place(name: Option<&str>, lat: f64, lon: f64) -> Inline {
    place_at(name, lat, lon, "")
}

/// A place known only to within so many metres, which is the `u`
/// parameter of its URI.
pub fn place_within(name: Option<&str>, lat: f64, lon: f64, metres: u32) -> Inline {
    place_at(name, lat, lon, &format!(";u={metres}"))
}

fn place_at(name: Option<&str>, lat: f64, lon: f64, parameters: &str) -> Inline {
    let title = format!("{lat}, {lon}");
    let name = name.map(str::trim).filter(|n| !n.is_empty());
    Inline::Entity {
        text: name.unwrap_or(&title).to_string(),
        href: format!("geo:{lat},{lon}{parameters}"),
        title,
    }
}

pub fn element(tag: &str, pairs: &[(&str, &str)], blocks: Vec<Block>) -> Block {
    Block::Element {
        tag: tag.to_string(),
        attrs: attrs(pairs),
        blocks,
    }
}

pub fn line(tag: &str, pairs: &[(&str, &str)], text: Vec<Inline>) -> Block {
    Block::Line {
        tag: tag.to_string(),
        attrs: attrs(pairs),
        text,
    }
}

fn open(tag: &str, attrs: &Attrs) -> String {
    let mut out = format!("<{tag}");
    for (k, v) in attrs {
        match v.is_empty() {
            true => out.push_str(&format!(" {k}")),
            false => out.push_str(&format!(" {k}=\"{}\"", escape_attr(v))),
        }
    }
    out.push('>');
    out
}

/// `blocks` as markdown, each with a blank line after it.
pub fn draw(blocks: &[Block]) -> String {
    let mut out = String::new();
    for b in blocks {
        let drawn = draw_block(b);
        if !drawn.is_empty() {
            out.push_str(&drawn);
            out.push_str("\n\n");
        }
    }
    out
}

fn draw_block(block: &Block) -> String {
    match block {
        Block::Plain(s) => typed_md(without_blank_edges(s)),
        Block::Markdown(s) => close_open_blocks(without_blank_edges(s)),
        Block::Heading(level, text) => {
            format!("{} {}", "#".repeat(usize::from(*level)), inline(text))
        }
        Block::Para(text) => inline(text),
        Block::List { start, items } => {
            let items = (0..)
                .zip(items)
                .map(|(n, i)| draw_item(&marker(*start, n), i));
            items.collect::<Vec<_>>().join("\n")
        }
        Block::Table(rows) => {
            let width = rows.iter().map(Vec::len).max().unwrap_or(0);
            let row = |cells: &[Vec<Inline>]| {
                let cell = |n: usize| cells.get(n).map(|c| inline(c)).unwrap_or_default();
                let cells = (0..width).map(|n| format!(" {}", cell(n)));
                format!("|{} |", cells.collect::<Vec<_>>().join(" |")).replace("  |", " |")
            };
            let rule = (0..width).map(|n| {
                if numbers(rows, n) {
                    " ---: |"
                } else {
                    " --- |"
                }
            });
            let rule = format!("|{}", rule.collect::<String>());
            let mut lines: Vec<String> = rows.iter().map(|r| row(r)).collect();
            if !lines.is_empty() {
                lines.insert(1, rule);
            }
            lines.join("\n")
        }
        Block::Code { lang, text } => md_code_block(lang, text),
        Block::Quote(blocks) => md_quote(draw(blocks).trim_end()),
        Block::Element { tag, attrs, blocks } if blocks.is_empty() => {
            format!("{}</{tag}>", open(tag, attrs))
        }
        Block::Element { tag, attrs, blocks } => {
            format!("{}\n\n{}</{tag}>", open(tag, attrs), draw(blocks))
        }
        Block::Line { tag, attrs, text } => {
            format!("{}{}</{tag}>", open(tag, attrs), html_inline(text))
        }
        Block::Rule => "---".to_string(),
        Block::Marked { md, .. } => md.trim_end().to_string(),
    }
}

/// Whether column `n` holds nothing but numbers under its header, each
/// with a short unit at most (`5.0m`), which are set to the right.
fn numbers(rows: &[Vec<Vec<Inline>>], n: usize) -> bool {
    let number = |cell: &[Inline]| match cell {
        [Inline::Text(s)] => {
            let unit = s.trim_start_matches(|c: char| c.is_ascii_digit() || "+-.,: ".contains(c));
            unit.len() < s.len() && unit.chars().count() <= 3
        }
        _ => false,
    };
    let headed = rows.first().is_some_and(|header| !header.is_empty());
    let cells = rows.iter().skip(1).filter_map(|r| r.get(n));
    let mut cells = cells.filter(|c| !c.is_empty()).peekable();
    headed && cells.peek().is_some() && cells.all(|c| number(c))
}

/// What the `n`th item of a list opens with.
fn marker(start: Option<u64>, n: u64) -> String {
    start.map_or("- ".to_string(), |s| format!("{}. ", s + n))
}

/// A list's item after its marker, the lines after its first hung under
/// it; a list nested right under its first line four spaces in, tight
/// to it.
fn draw_item(marker: &str, item: &[Block]) -> String {
    let hang = " ".repeat(marker.len());
    let under = " ".repeat(marker.len().max(4));
    let mut out = marker.to_string();
    for (n, b) in item.iter().enumerate() {
        let nested = n == 1 && matches!(b, Block::List { .. });
        let (gap, indent) = match (n, nested) {
            (0, _) => ("", hang.as_str()),
            (_, true) => ("\n", under.as_str()),
            (_, false) => ("\n\n", hang.as_str()),
        };
        out.push_str(gap);
        for (at, line) in draw_block(b).split('\n').enumerate() {
            if at > 0 {
                out.push('\n');
            }
            if !line.is_empty() && (at > 0 || n > 0) {
                out.push_str(indent);
            }
            out.push_str(line);
        }
    }
    out
}

/// `s` without the blank lines before and after it, keeping the indent
/// of its first line, which markdown reads (four spaces are code).
fn without_blank_edges(s: &str) -> &str {
    let s = s.trim_end();
    let indent = s.len() - s.trim_start().len();
    match s[..indent].rfind('\n') {
        Some(nl) => &s[nl + 1..],
        None => s,
    }
}

/// Inline runs on one markdown line.
pub fn inline(runs: &[Inline]) -> String {
    let mut out = String::new();
    for run in runs {
        let drawn = draw_inline(run);
        // A `!` straight before a link would make it an image.
        if drawn.starts_with('[') && out.ends_with('!') {
            out.insert(out.len() - 1, '\\');
        }
        out.push_str(&drawn);
    }
    out
}

fn draw_inline(run: &Inline) -> String {
    match run {
        Inline::Text(s) => escape_md_inline(s),
        Inline::Name(s) => escape_name_inline(s),
        Inline::Strong(r) => format!("**{}**", inline(r)),
        Inline::Em(r) => format!("*{}*", inline(r)),
        Inline::Code(s) => md_code_span(s),
        Inline::Link { href, text } => format!("[{}]({})", inline(text), md_link_dest(href)),
        Inline::Chip { shown, handle } => match Handle::parse(handle) {
            Some(h) => chip_link(shown.as_deref().unwrap_or_default(), &h),
            None => escape_name_inline(shown.as_deref().unwrap_or(handle)),
        },
        Inline::Entity { text, href, title } => entity_link(text, href, title),
        Inline::Time(s) => stamp_text_html(s),
        Inline::Image { alt, src } => {
            format!("![{}]({})", escape_md_inline(alt), md_link_dest(src))
        }
        Inline::Emoji { name, src } => emoji_image(src, name),
        Inline::Element { tag, attrs, text } => {
            format!("{}{}</{tag}>", open(tag, attrs), inline(text))
        }
        Inline::Break => "<br>".to_string(),
    }
}

/// Inline runs as HTML, where markdown is not read.
fn html_inline(runs: &[Inline]) -> String {
    runs.iter()
        .map(|run| match run {
            Inline::Text(s) => escape_text(s),
            Inline::Code(s) => format!("<code>{}</code>", escape_text(s)),
            Inline::Name(s) | Inline::Entity { text: s, .. } => escape_name_text(s),
            Inline::Chip { shown, handle } => escape_name_text(shown.as_ref().unwrap_or(handle)),
            Inline::Strong(r) => format!("<strong>{}</strong>", html_inline(r)),
            Inline::Em(r) => format!("<em>{}</em>", html_inline(r)),
            Inline::Link { href, text } if !html_href(href) => html_inline(text),
            Inline::Link { href, text } => {
                format!(
                    "<a href=\"{}\">{}</a>",
                    escape_attr(href),
                    html_inline(text)
                )
            }
            Inline::Time(s) => stamp_text_html(s),
            Inline::Image { alt, src } => {
                format!(
                    "<img alt=\"{}\" src=\"{}\">",
                    escape_attr(alt),
                    escape_attr(src)
                )
            }
            Inline::Emoji { name, src } => emoji_image(src, name),
            Inline::Element { tag, attrs, text } => {
                format!("{}{}</{tag}>", open(tag, attrs), html_inline(text))
            }
            Inline::Break => "<br>".to_string(),
        })
        .collect()
}

/// Nothing checks an `href` in HTML after this, as the viewer does a
/// markdown link's.
fn html_href(href: &str) -> bool {
    safe_url(href).is_some() || datalib_uri::Name::parse(href).is_some()
}

/// What `blocks` say as the plain words a person reads, with where each
/// heading of the top two levels starts.
pub fn words(blocks: &[Block]) -> Words {
    let mut out = Out::default();
    put_blocks(blocks, &mut out);
    out.finish()
}

/// [`words`], with the marks that say what a line or a run is kept
/// (`crate::words`): what the embedding model reads. The keyword index
/// takes the same text, since its tokenizer reads past punctuation.
pub fn structured_words(blocks: &[Block]) -> Words {
    let mut out = Out::structured();
    put_blocks(blocks, &mut out);
    out.finish()
}

/// Whether `blocks` are all folded away: an assistant's thinking alone.
pub fn all_folded(blocks: &[Block]) -> bool {
    !blocks.is_empty() && blocks.iter().all(is_fold)
}

fn is_fold(block: &Block) -> bool {
    matches!(block, Block::Element { tag, .. } if tag == FOLD)
}

/// `blocks` with what each fold holds in place of the fold.
pub fn unfolded(blocks: &[Block]) -> Vec<Block> {
    let each = blocks.iter().flat_map(|block| match block {
        Block::Element { tag, blocks, .. } if tag == FOLD => &blocks[1..],
        block => std::slice::from_ref(block),
    });
    each.cloned().collect()
}

/// The words of `blocks` for their row's preview: not what is folded
/// away, unless they say nothing else.
pub fn row_words(blocks: &[Block]) -> String {
    if all_folded(blocks) {
        return words(blocks).text;
    }
    let shown: Vec<Block> = blocks.iter().filter(|b| !is_fold(b)).cloned().collect();
    words(&shown).text
}

fn put_blocks(blocks: &[Block], out: &mut Out) {
    for b in blocks {
        put_block(b, out);
        out.block();
    }
}

fn put_block(block: &Block, out: &mut Out) {
    match block {
        Block::Plain(s) => out.text(s),
        Block::Code { lang, text } => {
            out.open_code(lang);
            out.text(text);
            out.close_code();
        }
        Block::Markdown(s) => crate::words::put_markdown(s, out),
        Block::Heading(level, text) => {
            out.heading(*level);
            put_inline(text, out);
            out.end_heading();
        }
        Block::Para(text) => put_inline(text, out),
        Block::List { start, items } => {
            for (n, item) in (0..).zip(items) {
                out.line();
                out.item(&marker(*start, n));
                for b in item {
                    put_block(b, out);
                    out.line();
                }
                out.outdent();
            }
        }
        Block::Rule => {}
        Block::Marked { draws, .. } => put_blocks(draws, out),
        Block::Table(rows) => {
            let said = |row: &&Vec<Vec<Inline>>| row.iter().any(|cell| !cell.is_empty());
            for row in rows.iter().filter(said) {
                out.row();
                for (n, cell) in row.iter().enumerate() {
                    if n > 0 {
                        out.between_cells();
                    }
                    put_inline(cell, out);
                }
                out.end_row();
            }
        }
        Block::Quote(blocks) => {
            out.indent("> ");
            put_blocks(blocks, out);
            out.outdent();
        }
        Block::Element { blocks, .. } => put_blocks(blocks, out),
        Block::Line { tag, text, .. } => {
            put_inline(text, out);
            if tag == "dt" {
                out.label();
            }
        }
    }
}

fn put_inline(runs: &[Inline], out: &mut Out) {
    for run in runs {
        match run {
            Inline::Text(s) | Inline::Emoji { name: s, .. } => out.text(s),
            Inline::Code(s) => out.code(s),
            Inline::Name(s) | Inline::Entity { text: s, .. } => out.text(&without_bidi_controls(s)),
            Inline::Time(s) => out.text(&stamp_text(s)),
            // The ↗ beside a heading says nothing.
            Inline::Element { attrs, .. } if attrs.iter().any(|(_, v)| v == SOURCE_LINK) => {}
            Inline::Strong(r) => {
                out.open("**");
                put_inline(r, out);
                out.close("**");
            }
            Inline::Em(r) => {
                out.open("*");
                put_inline(r, out);
                out.close("*");
            }
            Inline::Element { text, .. } => put_inline(text, out),
            Inline::Link { href, text } => {
                let at = out.len();
                put_inline(text, out);
                out.address(at, href);
            }
            Inline::Chip { shown, handle } => {
                let at = out.len();
                let shown = shown.as_deref().map(without_bidi_controls);
                out.text(shown.as_deref().unwrap_or_default().trim());
                let Some(h) = Handle::parse(handle) else {
                    continue;
                };
                let scheme = match h.kind() {
                    HandleKind::Email => Some("mailto"),
                    HandleKind::Tel | HandleKind::TelLocal => Some("tel"),
                    _ => None,
                };
                match scheme {
                    Some(scheme) => out.address(at, &format!("{scheme}:{}", h.value())),
                    None if shown.is_none() => out.someone(&h),
                    None => {}
                }
            }
            Inline::Image { alt, .. } => out.text(alt),
            Inline::Break => out.line(),
        }
    }
}

/// How the render store keeps a value. One block of typed text or of
/// someone else's markdown is kept as its text, so the store holds a
/// message as it was written; anything else as JSON.
pub fn stored(blocks: &[Block]) -> (TextForm, String) {
    match blocks {
        [] => (TextForm::Plain, String::new()),
        [Block::Plain(s)] => (TextForm::Plain, s.clone()),
        [Block::Markdown(s)] => (TextForm::Markdown, s.clone()),
        _ => (
            TextForm::Blocks,
            serde_json::to_string(blocks).expect("blocks serialize"),
        ),
    }
}

/// What the piece of the node `uuid` says, from the `text` the store keeps
/// in `form`. A form or a value this build cannot read is an error the
/// reader reports, never a guess.
pub fn read(form: &str, text: &str, uuid: Option<&str>) -> anyhow::Result<Vec<Block>> {
    let known = TextForm::parse(form).with_context(|| {
        format!("a piece kept in form {form:?}, which this build does not know")
    })?;
    Ok(match known {
        TextForm::Plain if text.is_empty() => Vec::new(),
        TextForm::Plain => vec![Block::Plain(text.to_string())],
        TextForm::Markdown => vec![Block::Markdown(text.to_string())],
        TextForm::Blocks => serde_json::from_str(text)?,
        TextForm::Event => serde_json::from_str::<EventPage>(text)?.blocks(uuid),
    })
}

#[cfg(test)]
#[path = "blocks_tests.rs"]
mod blocks_tests;
