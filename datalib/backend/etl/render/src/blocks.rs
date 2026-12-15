//! What a piece of a document says, kept as a value: text as a person
//! typed it, markdown someone else wrote, or blocks built from a record's
//! fields. Two things are made of it whenever it is read: the markdown the
//! viewer and an export show ([`draw`]), where typed text is escaped, and
//! the plain words search, a row's preview and a hit's quote read
//! ([`words`]). Markdown someone else wrote is read for its words by
//! [`crate::words::of_markdown`]; nothing reads markdown drawn here.

use datalib_handle::{Handle, HandleKind};
use serde::{Deserialize, Serialize};

use crate::html::{
    close_open_blocks, escape_attr, escape_md_block, escape_md_inline, escape_name_inline,
    escape_name_text, escape_text, md_code_block, md_code_span, md_link_dest, md_quote,
};
use crate::message::{chip_link, entity_link, stamp_text, stamp_text_html};
use crate::words::{Out, Words};

/// One block of what a piece says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Block {
    /// Text as a person typed it, its line breaks kept.
    Plain(String),
    /// Markdown someone else wrote, as written: an assistant's reply, a
    /// note.
    Markdown(String),
    /// A heading, its level from 1 to 6.
    Heading(u8, Vec<Inline>),
    Para(Vec<Inline>),
    /// A bulleted list, one item a line.
    List(Vec<Vec<Inline>>),
    /// A table, its first row the header.
    Table(Vec<Vec<Vec<Inline>>>),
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
    /// Markdown a renderer drew before it handed its pieces over as
    /// blocks.
    Drawn(String),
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
    /// `Handle::as_str` writes it.
    Chip {
        shown: String,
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

pub fn text(s: impl Into<String>) -> Inline {
    Inline::Text(s.into())
}

pub fn name(s: impl Into<String>) -> Inline {
    Inline::Name(s.into())
}

pub fn chip(shown: &str, handle: &Handle) -> Inline {
    Inline::Chip {
        shown: shown.to_string(),
        handle: handle.as_str().to_string(),
    }
}

pub fn link(href: &str, text: Vec<Inline>) -> Inline {
    Inline::Link {
        href: href.to_string(),
        text,
    }
}

/// The ↗ that opens the record where it came from.
pub fn source_link(url: &str) -> Inline {
    Inline::Element {
        tag: "a".to_string(),
        attrs: attrs(&[
            ("class", "source-link"),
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

/// Text a grid row's click lands on: the row of `uuid` (a reaction).
pub fn anchor(uuid: &str, text: Vec<Inline>) -> Inline {
    Inline::Element {
        tag: "span".to_string(),
        attrs: attrs(&[("id", &format!("m-{uuid}")), ("data-section-uuid", uuid)]),
        text,
    }
}

/// Text with its line breaks kept.
pub fn lines(value: &str) -> Vec<Inline> {
    let mut out = Vec::new();
    for (i, l) in value.lines().enumerate() {
        if i > 0 {
            out.push(Inline::Break);
        }
        out.push(text(l));
    }
    out
}

/// A place, named by its coordinates where nothing else names it.
pub fn place(name: Option<&str>, lat: f64, lon: f64) -> Inline {
    let title = format!("{lat}, {lon}");
    let name = name.map(str::trim).filter(|n| !n.is_empty());
    Inline::Entity {
        text: name.unwrap_or(&title).to_string(),
        href: format!("geo:{lat},{lon}"),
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
            if !matches!(b, Block::Drawn(_)) {
                out.push_str("\n\n");
            }
        }
    }
    out
}

fn draw_block(block: &Block) -> String {
    match block {
        Block::Plain(s) => escape_md_block(without_blank_edges(s)),
        Block::Markdown(s) => close_open_blocks(without_blank_edges(s)),
        Block::Heading(level, text) => {
            format!("{} {}", "#".repeat(usize::from(*level)), inline(text))
        }
        Block::Para(text) => inline(text),
        Block::List(items) => items
            .iter()
            .map(|i| format!("- {}", inline(i)))
            .collect::<Vec<_>>()
            .join("\n"),
        Block::Table(rows) => {
            let row = |cells: &[Vec<Inline>]| {
                let cells = cells.iter().map(|c| format!(" {}", inline(c)));
                format!("|{} |", cells.collect::<Vec<_>>().join(" |")).replace("  |", " |")
            };
            let width = rows.first().map_or(0, Vec::len);
            let rule = format!("|{}", " --- |".repeat(width));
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
        Block::Drawn(md) => md.clone(),
    }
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
    runs.iter().map(draw_inline).collect()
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
            Some(h) => chip_link(shown, &h),
            None => escape_name_inline(shown),
        },
        Inline::Entity { text, href, title } => entity_link(text, href, title),
        Inline::Time(s) => stamp_text_html(s),
        Inline::Image { alt, src } => {
            format!("![{}]({})", escape_md_inline(alt), md_link_dest(src))
        }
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
            Inline::Text(s) | Inline::Code(s) => escape_text(s),
            Inline::Name(s) | Inline::Chip { shown: s, .. } | Inline::Entity { text: s, .. } => {
                escape_name_text(s)
            }
            Inline::Strong(r) => format!("<strong>{}</strong>", html_inline(r)),
            Inline::Em(r) => format!("<em>{}</em>", html_inline(r)),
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
            Inline::Element { tag, attrs, text } => {
                format!("{}{}</{tag}>", open(tag, attrs), html_inline(text))
            }
            Inline::Break => "<br>".to_string(),
        })
        .collect()
}

/// What `blocks` say as the plain words a person reads, with where each
/// heading of the top two levels starts.
pub fn words(blocks: &[Block]) -> Words {
    let mut out = Out::default();
    put_blocks(blocks, &mut out);
    out.finish()
}

fn put_blocks(blocks: &[Block], out: &mut Out) {
    for b in blocks {
        put_block(b, out);
        out.block();
    }
}

fn put_block(block: &Block, out: &mut Out) {
    match block {
        Block::Plain(s) | Block::Code { text: s, .. } => out.text(s),
        Block::Markdown(s) => crate::words::put_markdown(s, out),
        Block::Heading(level, text) => {
            if *level <= 2 {
                out.part();
            }
            put_inline(text, out);
        }
        Block::Para(text) => put_inline(text, out),
        Block::List(items) => {
            for i in items {
                out.line();
                out.text("- ");
                put_inline(i, out);
            }
        }
        Block::Table(rows) => {
            for row in rows {
                out.line();
                for (n, cell) in row.iter().enumerate() {
                    if n > 0 {
                        out.text(" · ");
                    }
                    put_inline(cell, out);
                }
            }
        }
        Block::Quote(blocks) | Block::Element { blocks, .. } => put_blocks(blocks, out),
        Block::Line { text, .. } => put_inline(text, out),
        Block::Drawn(md) => out.text(&datalib_search_index::text::flatten(md)),
    }
}

fn put_inline(runs: &[Inline], out: &mut Out) {
    for run in runs {
        match run {
            Inline::Text(s)
            | Inline::Name(s)
            | Inline::Code(s)
            | Inline::Entity { text: s, .. } => out.text(s),
            Inline::Time(s) => out.text(&stamp_text(s)),
            Inline::Strong(r) | Inline::Em(r) | Inline::Element { text: r, .. } => {
                put_inline(r, out)
            }
            Inline::Link { href, text } => {
                let at = out.len();
                put_inline(text, out);
                out.address(at, href);
            }
            Inline::Chip { shown, handle } => {
                let at = out.len();
                out.text(shown.trim());
                let scheme = |h: &Handle| match h.kind() {
                    HandleKind::Email => Some("mailto"),
                    HandleKind::Tel => Some("tel"),
                    _ => None,
                };
                if let Some(h) = Handle::parse(handle) {
                    if let Some(scheme) = scheme(&h) {
                        out.address(at, &format!("{scheme}:{}", h.value()));
                    }
                }
            }
            Inline::Image { alt, .. } => out.text(alt),
            Inline::Break => out.line(),
        }
    }
}

/// How the render store keeps a value: `(text_form, text)`. One block of
/// typed text or of someone else's markdown is kept as its text, so the
/// store holds a message as it was written; anything else as JSON.
pub fn stored(blocks: &[Block]) -> (&'static str, String) {
    match blocks {
        [] => ("plain", String::new()),
        [Block::Plain(s)] => ("plain", s.clone()),
        [Block::Markdown(s)] => ("markdown", s.clone()),
        [Block::Drawn(s)] => ("drawn", s.clone()),
        _ => (
            "blocks",
            serde_json::to_string(blocks).expect("blocks serialize"),
        ),
    }
}

/// The value the store keeps as `text` in `form`. A form or blocks this
/// build cannot read are an error the reader reports, never a guess.
pub fn read(form: &str, text: &str) -> anyhow::Result<Vec<Block>> {
    let one = |b: Block| Ok(vec![b]);
    match form {
        "plain" if text.is_empty() => Ok(Vec::new()),
        "plain" => one(Block::Plain(text.to_string())),
        "markdown" => one(Block::Markdown(text.to_string())),
        "drawn" => one(Block::Drawn(text.to_string())),
        "blocks" => Ok(serde_json::from_str(text)?),
        other => anyhow::bail!("a piece kept in form {other:?}, which this build does not know"),
    }
}

#[cfg(test)]
#[path = "blocks_tests.rs"]
mod blocks_tests;
