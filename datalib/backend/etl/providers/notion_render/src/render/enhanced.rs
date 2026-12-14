//! Notion's enhanced markdown, as its API returns a page body, read into
//! doc-common's blocks, which its writer turns into the CommonMark the
//! viewer and the search index read.
//!
//! Notion writes one block per line with no blank line between them, and
//! nests a block's children one tab deeper than the block. So the lines
//! are first read into a tree by their tabs; each line is then a block,
//! its children inside it (a list item, a quote, a callout, a toggle) or
//! after it at its own level (a paragraph, a heading, a column). A line's
//! text is Notion's inline markdown, read by `pulldown-cmark` into runs
//! with marks; a tag Notion invented (`<mention-user>`, `<callout>`,
//! `<video>`) becomes the run or the block it stands for.

use std::collections::HashMap;
use std::sync::LazyLock;

use datalib_blob_store::ref_address;
use datalib_etl::bulk::BulkUpsertable;
use datalib_etl::ids::normalize_id_token;
use datalib_etl::remote_media::{self, Text};
use datalib_etl_doc_common::{Block, Inline, Marks, Table};
use datalib_etl_notion::ingest::db::TreeRow;
use datalib_etl_notion::ingest::schema_raw::{remote_urls, REMOTE_MEDIA};
use datalib_etl_notion::ingest::schema_raw::{NotionAttachmentRow, TreeKind};
use datalib_etl_notion::ingest::slots::is_slot;
use datalib_etl_render::html::{code_span_parts, escape_attr};
use datalib_etl_render::inputs::Lookup;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use regex::{Captures, Regex};

use super::datalib_nodes::user_handle;

/// What a body's mentions and links are resolved against.
#[derive(Clone, Copy)]
pub(crate) struct Context<'a> {
    pub stanza: &'a str,
    /// The step whose blob store holds the page's uploads.
    pub blob_step: &'a str,
    pub tree: Lookup<'a, HashMap<String, TreeRow>>,
    pub users: Lookup<'a, HashMap<String, String>>,
    pub emails: Lookup<'a, HashMap<String, String>>,
}

impl Context<'_> {
    /// Where a page finds the upload Notion's markdown names by `slot`,
    /// held or not.
    fn upload(&self, slot: &str) -> String {
        ref_address(self.blob_step, NotionAttachmentRow::TABLE, slot)
    }

    /// Where a link goes: an upload's slot to its key, others as written.
    fn href(&self, url: &str) -> String {
        if is_slot(url) {
            self.upload(url)
        } else {
            url.to_string()
        }
    }

    /// Where a link to a Notion page or database goes, and its title: the
    /// page's document when this source renders it, else Notion.
    fn target(&self, url: &str) -> (String, Option<String>) {
        let id = normalize_id_token(url);
        match self.tree.get(&id) {
            Some(row) => {
                let href = match row.kind {
                    Some(TreeKind::Page) => {
                        let uuid = datalib_etl_notion::ingest::ids::page(
                            self.stanza,
                            &id,
                            row.created_time.as_deref(),
                        )
                        .uuid;
                        datalib_uri::Name::node(&uuid).write()
                    }
                    _ => url.to_string(),
                };
                (href, row.title.clone())
            }
            None => (url.to_string(), None),
        }
    }

    fn user(&self, url: &str) -> Inline {
        let uid = url.strip_prefix("user://").unwrap_or(url);
        let name = self.users.get(uid).map(String::as_str).unwrap_or("");
        match user_handle(uid, self.emails) {
            Some(handle) => Inline::Person {
                name: name.to_string(),
                handle,
            },
            None => Inline::plain(&format!("@{name}")),
        }
    }
}

/// A page's body as blocks.
pub(crate) fn to_blocks(src: &str, cx: &Context<'_>) -> Vec<Block> {
    let mut lines = lines(src).into_iter().peekable();
    let nodes = nest(&mut lines, None);
    convert(&nodes, cx)
}

/// `md`, written from a page whose body is `src`, with each remote image
/// or video the download listed from `src` pointing at its key, held or
/// not.
pub(crate) fn with_media_keys(src: &str, md: &str, cx: &Context<'_>) -> String {
    let listed = remote_urls(src);
    remote_media::rewrite(Text::Markdown, md, |url| {
        listed
            .iter()
            .any(|l| l == url)
            .then(|| ref_address(cx.blob_step, REMOTE_MEDIA, url))
    })
}

/// One of Notion's lines, its block attributes gone; a fence's body and
/// a table's rows, which are not indented under it, read with it.
enum Line<'s> {
    Text(&'s str),
    Fence { lang: &'s str, body: String },
    Table { open: &'s str, rows: Vec<&'s str> },
}

struct Node<'s> {
    line: Line<'s>,
    children: Vec<Node<'s>>,
}

/// Each line that says anything, with its depth in tabs.
fn lines(src: &str) -> Vec<(usize, Line<'_>)> {
    let all: Vec<&str> = src.lines().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < all.len() {
        let raw = all[i];
        i += 1;
        let text = raw.trim_start_matches('\t');
        let depth = raw.len() - text.len();
        let text = strip_block_attrs(text.trim_end());
        if text.is_empty() {
            continue;
        }
        let line = if let Some(fence) = fence_of(text) {
            let mut body = Vec::new();
            while i < all.len() {
                let line = all[i];
                i += 1;
                if closes_fence(line.trim_start_matches('\t').trim_end(), fence) {
                    break;
                }
                body.push(line);
            }
            Line::Fence {
                lang: text[fence.len()..].trim(),
                body: body.join("\n"),
            }
        } else if text.starts_with("<table") && !text.starts_with("<table_of_contents") {
            let mut rows = Vec::new();
            while i < all.len() {
                let line = all[i].trim();
                i += 1;
                if line == "</table>" {
                    break;
                }
                rows.push(line);
            }
            Line::Table { open: text, rows }
        } else {
            Line::Text(text)
        };
        out.push((depth, line));
    }
    out
}

/// The lines as a tree: a line's children are the deeper lines after it.
fn nest<'s>(
    lines: &mut std::iter::Peekable<impl Iterator<Item = (usize, Line<'s>)>>,
    parent: Option<usize>,
) -> Vec<Node<'s>> {
    let mut out = Vec::new();
    while let Some((depth, _)) = lines.peek() {
        if parent.is_some_and(|p| *depth <= p) {
            break;
        }
        let (depth, line) = lines.next().expect("peeked");
        let children = nest(lines, Some(depth));
        out.push(Node { line, children });
    }
    out
}

fn convert(nodes: &[Node<'_>], cx: &Context<'_>) -> Vec<Block> {
    let mut b = Builder {
        frames: vec![Frame::default()],
    };
    b.walk(nodes, cx);
    b.finish()
}

/// The blocks being made at one level: the page's, or an open toggle's,
/// whose `<details>` and `</details>` are lines of their own.
struct Builder {
    frames: Vec<Frame>,
}

#[derive(Default)]
struct Frame {
    summary: Vec<Inline>,
    blocks: Vec<Block>,
    /// The list the items so far at this level make, ordered or not.
    list: Option<(bool, Vec<Vec<Block>>)>,
}

impl Frame {
    fn flush(&mut self) {
        if let Some((ordered, items)) = self.list.take() {
            self.blocks.push(Block::List { ordered, items });
        }
    }

    fn push(&mut self, b: Block) {
        self.flush();
        self.blocks.push(b);
    }

    fn item(&mut self, ordered: bool, item: Vec<Block>) {
        match &mut self.list {
            Some((o, items)) if *o == ordered => items.push(item),
            _ => {
                self.flush();
                self.list = Some((ordered, vec![item]));
            }
        }
    }

    fn into_blocks(mut self) -> Vec<Block> {
        self.flush();
        self.blocks
    }
}

impl Builder {
    fn top(&mut self) -> &mut Frame {
        self.frames
            .last_mut()
            .expect("the page's frame is never closed")
    }

    fn close(&mut self) {
        if self.frames.len() > 1 {
            let mut toggle = self.frames.pop().expect("more than one");
            let summary = std::mem::take(&mut toggle.summary);
            let blocks = toggle.into_blocks();
            self.top().push(Block::Details { summary, blocks });
        }
    }

    fn finish(mut self) -> Vec<Block> {
        while self.frames.len() > 1 {
            self.close();
        }
        self.frames.pop().expect("the page's").into_blocks()
    }

    fn walk(&mut self, nodes: &[Node<'_>], cx: &Context<'_>) {
        for n in nodes {
            match &n.line {
                Line::Fence { lang, body } => self.top().push(Block::CodeBlock {
                    lang: lang.to_string(),
                    text: body.clone(),
                }),
                Line::Table { open, rows } => {
                    if let Some(t) = table(open, rows, cx) {
                        self.top().push(t);
                    }
                }
                Line::Text(text) => self.line(text, &n.children, cx),
            }
        }
    }

    fn line(&mut self, text: &str, children: &[Node<'_>], cx: &Context<'_>) {
        if text == "<empty-block/>" || text.starts_with("<table_of_contents") {
            return;
        }
        if text == "<details>" || text.starts_with("<details ") {
            self.frames.push(Frame::default());
            self.walk(children, cx);
            return;
        }
        if text == "</details>" {
            self.close();
            return;
        }
        if let Some(inner) = text
            .strip_prefix("<summary>")
            .and_then(|t| t.strip_suffix("</summary>"))
        {
            let summary = inlines(inner, cx);
            if self.frames.len() > 1 {
                self.top().summary = summary;
            } else {
                self.top().push(Block::Para(summary));
            }
            self.walk(children, cx);
            return;
        }
        if let Some(c) = CALLOUT_ONE_LINE.captures(text) {
            let mut para = vec![Block::Para(inlines(&c[2], cx))];
            lead_with(&mut para, attr(c.get(1).map_or("", |m| m.as_str()), "icon"));
            self.top().push(Block::Quote(para));
            return;
        }
        if let Some(c) = CALLOUT_OPEN.captures(text) {
            let mut blocks = convert(children, cx);
            lead_with(
                &mut blocks,
                attr(c.get(1).map_or("", |m| m.as_str()), "icon"),
            );
            if !blocks.is_empty() {
                self.top().push(Block::Quote(blocks));
            }
            return;
        }
        if let Some(b) = leaf(text, cx) {
            self.top().push(b);
            self.walk(children, cx);
            return;
        }
        if LEAF.is_match(text) || (CONTAINER_TAG.is_match(text) && !MENTION.is_match(text)) {
            // `<columns>`, `<synced_block>`, `</callout>`, a button: the
            // children read on at this level.
            self.walk(children, cx);
            return;
        }
        if text == "---" {
            self.top().push(Block::Rule);
            self.walk(children, cx);
            return;
        }
        let (marker, rest) = split_marker(text);
        if let Some(m) = LIST_MARKER.find(marker) {
            let mut lead = Vec::new();
            match marker[m.end()..].trim() {
                "" => {}
                task => {
                    lead.push(Inline::Check(task != "[ ]"));
                    lead.push(Inline::plain(" "));
                }
            }
            lead.extend(inlines(rest, cx));
            let mut item = vec![Block::Para(lead)];
            item.extend(convert(children, cx));
            let ordered = marker.starts_with(|c: char| c.is_ascii_digit());
            self.top().item(ordered, item);
        } else if marker.starts_with('#') {
            self.top().push(Block::Heading {
                level: u8::try_from(marker.trim().len()).unwrap_or(6),
                content: inlines(rest, cx),
                id: None,
            });
            self.walk(children, cx);
        } else if marker.starts_with('>') {
            let mut quote = vec![Block::Para(inlines(rest, cx))];
            quote.extend(convert(children, cx));
            self.top().push(Block::Quote(quote));
        } else {
            let para = Block::Para(inlines(text, cx));
            if !para.is_empty() {
                self.top().push(para);
            }
            self.walk(children, cx);
        }
    }
}

/// A callout's icon, first in its first paragraph.
fn lead_with(blocks: &mut [Block], icon: Option<String>) {
    let Some(icon) = icon else { return };
    match blocks.first_mut() {
        Some(Block::Para(content) | Block::Heading { content, .. }) => {
            content.insert(0, Inline::plain(&format!("{icon} ")));
        }
        Some(Block::List { items, .. }) => {
            if let Some(item) = items.first_mut() {
                lead_with(item, Some(icon));
            }
        }
        _ => {}
    }
}

static BLOCK_ATTRS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\s*\{(?:[a-z_-]+="[^"]*"\s*)+\}$"#).unwrap());
static CALLOUT_OPEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^<callout(\s[^>]*)?>$").unwrap());
static CALLOUT_ONE_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^<callout(\s[^>]*)?>(.*)</callout>$").unwrap());
static CONTAINER_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^</?[a-z][a-z_-]*(\s[^>]*)?>$").unwrap());
static ATTR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"([a-z_-]+)="([^"]*)""#).unwrap());
static LEAF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^<(page|database|file|pdf|embed|video|audio|unknown)(\s[^>]*?)?\s*(?:/>|>(.*)</[a-z]+>)$",
    )
    .unwrap()
});
static LIST_MARKER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:[-*+]|\d{1,9}[.)])\s").unwrap());

/// `{toggle="true"}`, `{color="blue_bg"}`: how Notion draws the block,
/// which the viewer has no use for. A toggle heading's children are shown.
fn strip_block_attrs(line: &str) -> &str {
    BLOCK_ATTRS.find(line).map_or(line, |m| &line[..m.start()])
}

fn attr(attrs: &str, name: &str) -> Option<String> {
    ATTR.captures_iter(attrs)
        .find(|c| &c[1] == name)
        .map(|c| {
            c[2].replace("&quot;", "\"")
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&amp;", "&")
        })
        .filter(|v| !v.is_empty())
}

fn fence_of(text: &str) -> Option<&str> {
    let c = text.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let run = &text[..text.len() - text.trim_start_matches(c).len()];
    (run.len() >= 3).then_some(run)
}

fn closes_fence(line: &str, fence: &str) -> bool {
    let c = fence.chars().next().expect("a fence is three characters");
    line.len() >= fence.len() && line.chars().all(|x| x == c)
}

/// The marker that opens a line's block, and the rest: `- `, `1. `,
/// `- [ ] `, `## `, `> `, or nothing.
fn split_marker(text: &str) -> (&str, &str) {
    let mut end = 0;
    if let Some(m) = LIST_MARKER.find(text) {
        end = m.end();
        for task in ["[ ] ", "[x] ", "[X] "] {
            if text[end..].starts_with(task) {
                end += task.len();
            }
        }
    } else if text.starts_with('#') {
        let hashes = text.len() - text.trim_start_matches('#').len();
        if hashes <= 6 && text[hashes..].starts_with(' ') {
            end = hashes + 1;
        }
    } else if text.starts_with("> ") {
        end = 2;
    }
    text.split_at(end)
}

/// Every text run in `content` linked to `href`, unless it links already.
fn linked(content: Vec<Inline>, href: &str) -> Vec<Inline> {
    content
        .into_iter()
        .map(|run| match run {
            Inline::Text(s, mut marks) => {
                marks.link.get_or_insert_with(|| href.to_string());
                Inline::Text(s, marks)
            }
            other => other,
        })
        .collect()
}

/// A block Notion writes as a tag of its own: a link for a child page, a
/// database, a file, an embed; a player for a video or a sound. A button
/// and the table of contents draw nothing.
fn leaf(text: &str, cx: &Context<'_>) -> Option<Block> {
    let c = LEAF.captures(text)?;
    let attrs = c.get(2).map_or("", |m| m.as_str());
    let inner = c.get(3).map_or("", |m| m.as_str()).trim();
    let src = attr(attrs, "url").or_else(|| attr(attrs, "src"));
    let named = |default: &str| {
        if inner.is_empty() {
            vec![Inline::plain(default)]
        } else {
            inlines(inner, cx)
        }
    };
    if let Some(slot) = src.as_deref().filter(|src| is_slot(src)) {
        let key = cx.upload(slot);
        let name = linked(named(file_name(slot)), &key);
        let mut para = match &c[1] {
            tag @ ("video" | "audio") => {
                let mut p = vec![Inline::plain(if tag == "video" {
                    "🎞 "
                } else {
                    "🔊 "
                })];
                p.extend(name);
                p.push(Inline::plain(" "));
                p.push(player(tag, &key));
                p
            }
            _ => [vec![Inline::plain("📎 ")], name].concat(),
        };
        para.retain(|run| !matches!(run, Inline::Text(s, _) if s.is_empty()));
        return Some(Block::Para(para));
    }
    Some(match (&c[1], src) {
        ("page" | "database", Some(url)) => {
            let (href, title) = cx.target(&url);
            let text = if inner.is_empty() {
                vec![Inline::plain(title.as_deref().unwrap_or("Untitled"))]
            } else {
                inlines(inner, cx)
            };
            Block::Para([vec![Inline::plain("📄 ")], linked(text, &href)].concat())
        }
        (tag @ ("video" | "audio"), Some(src)) => Block::Raw {
            md: match player(tag, &src) {
                Inline::Raw { md, .. } => md,
                _ => unreachable!("a player is raw HTML"),
            },
            text: String::new(),
        },
        ("unknown", Some(_)) if attr(attrs, "alt").as_deref() == Some("button") => return None,
        ("unknown", Some(url)) => {
            let what = attr(attrs, "alt").unwrap_or_else(|| "block".into());
            Block::Para(vec![Inline::Text(
                format!("Notion {}", what.replace('_', " ")),
                Marks {
                    italic: true,
                    link: Some(url),
                    ..Marks::default()
                },
            )])
        }
        (_, Some(url)) => Block::Para(
            [
                vec![Inline::plain("📎 ")],
                linked(named("Attachment"), &url),
            ]
            .concat(),
        ),
        (_, None) => return None,
    })
}

fn player(tag: &str, src: &str) -> Inline {
    Inline::Raw {
        md: format!("<{tag} controls src=\"{}\"></{tag}>", escape_attr(src)),
        text: String::new(),
    }
}

/// The file name at the end of an upload's slot, for an upload the page
/// gave no name.
fn file_name(slot: &str) -> &str {
    slot.rsplit('/').next().unwrap_or("attachment")
}

/// A Notion `<table>`'s cells; its first row is the header when Notion
/// says it is one.
fn table(open: &str, rows: &[&str], cx: &Context<'_>) -> Option<Block> {
    let mut grid: Vec<Vec<Vec<Block>>> = Vec::new();
    for line in rows {
        if *line == "<tr>" {
            grid.push(Vec::new());
        } else if let Some(cell) = line
            .strip_prefix("<td>")
            .and_then(|l| l.strip_suffix("</td>"))
        {
            if let Some(row) = grid.last_mut() {
                row.push(vec![Block::Para(inlines(cell, cx))]);
            }
        }
    }
    if grid.iter().all(Vec::is_empty) {
        return None;
    }
    let header = (attr(open, "header-row").as_deref() == Some("true")).then(|| grid.remove(0));
    Some(Block::Table(Table { header, rows: grid }))
}

static SPAN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"</?span(?:\s[^>]*)?>").unwrap());
static MENTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"<(mention-date|mention-user|mention-page|mention-database|link-preview)(\s[^>]*?)?\s*(?:/>|>(.*?)</mention-[a-z]+>)",
    )
    .unwrap()
});
/// `**Problem: **What`: Notion keeps the space inside the emphasis,
/// where markdown will not close it.
static BOLD_TRAILING_SPACE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\*\*([^\s*](?:[^*]*?[^\s*])?)(\s+)\*\*").unwrap());
static ITALIC_TRAILING_SPACE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(^|[^*\w])\*([^\s*](?:[^*]*?[^\s*])?)(\s+)\*([^*]|$)").unwrap());

/// Where a mention stood in a line while markdown reads it: one
/// character of Unicode's private use plane 15 per mention.
const MENTION_MARK: u32 = 0xF0000;

/// One line of Notion's inline markdown as runs.
fn inlines(text: &str, cx: &Context<'_>) -> Vec<Inline> {
    let mut mentions: Vec<Vec<Inline>> = Vec::new();
    let line: String = code_span_parts(text)
        .into_iter()
        .map(|(part, code)| {
            if code {
                return part.to_string();
            }
            let part = SPAN.replace_all(part, "");
            let part = MENTION.replace_all(&part, |c: &Captures| {
                let mark = char::from_u32(MENTION_MARK + mentions.len() as u32)
                    .expect("plane 15 holds every mention a line has");
                mentions.push(mention(c, cx));
                mark.to_string()
            });
            // Two bold runs side by side, `**a****b**`, which markdown
            // cannot close.
            let part = part.replace("****", "");
            let part = BOLD_TRAILING_SPACE.replace_all(&part, "**$1**$2");
            ITALIC_TRAILING_SPACE
                .replace_all(&part, "$1*$2*$3$4")
                .into_owned()
        })
        .collect();
    read_inline(&line, &mentions, cx)
}

/// `line` read as CommonMark's inline markdown. It is read after an
/// escaped `!`, so a line that would open a block (`1986. A good year`,
/// `<video>`) is read as text, and the `!` is dropped from what comes
/// out.
fn read_inline(line: &str, mentions: &[Vec<Inline>], cx: &Context<'_>) -> Vec<Inline> {
    let src = format!("\\!{line}");
    let mut out: Vec<Inline> = Vec::new();
    let mut marks = vec![Marks::default()];
    let mut image: Option<(String, String)> = None;
    let mut links: Vec<(usize, Option<String>)> = Vec::new();
    let mut sentinel = true;
    for event in Parser::new_ext(&src, Options::ENABLE_STRIKETHROUGH) {
        let now = marks.last().cloned().unwrap_or_default();
        match event {
            Event::Start(tag) => {
                let mut m = now;
                match tag {
                    Tag::Emphasis => m.italic = true,
                    Tag::Strong => m.bold = true,
                    Tag::Strikethrough => m.strike = true,
                    Tag::Link { dest_url, .. } => {
                        links.push((out.len(), is_slot(&dest_url).then(|| dest_url.to_string())));
                        m.link = Some(cx.href(&dest_url));
                    }
                    Tag::Image { dest_url, .. } => {
                        image = Some((dest_url.to_string(), String::new()))
                    }
                    _ => {}
                }
                marks.push(m);
            }
            Event::End(end) => {
                match end {
                    TagEnd::Link => {
                        if let Some((at, Some(slot))) = links.pop() {
                            if out.len() == at {
                                out.push(Inline::Text(file_name(&slot).to_string(), now));
                            }
                        }
                    }
                    TagEnd::Image => {
                        if let Some((dest, alt)) = image.take() {
                            let alt = match alt.trim() {
                                "" if is_slot(&dest) => file_name(&dest).to_string(),
                                alt => alt.to_string(),
                            };
                            out.push(Inline::Image {
                                alt,
                                src: Some(cx.href(&dest)),
                            });
                        }
                    }
                    _ => {}
                }
                marks.pop();
            }
            Event::Text(t) => {
                let t = if std::mem::take(&mut sentinel) {
                    t.strip_prefix('!').unwrap_or(&t).to_string()
                } else {
                    t.to_string()
                };
                match image.as_mut() {
                    Some((_, alt)) => alt.push_str(&t),
                    None => push_text(&mut out, &t, &now, mentions),
                }
            }
            Event::Code(t) => match image.as_mut() {
                Some((_, alt)) => alt.push_str(&t),
                None => out.push(Inline::Text(t.to_string(), Marks { code: true, ..now })),
            },
            Event::InlineHtml(h) | Event::Html(h) => out.push(Inline::Raw {
                md: h.to_string(),
                text: String::new(),
            }),
            Event::SoftBreak | Event::HardBreak => out.push(Inline::Text("\n".into(), now)),
            _ => {}
        }
    }
    out
}

/// Text, with each mention marked in it put back as its runs, set as the
/// text around it is.
fn push_text(out: &mut Vec<Inline>, text: &str, marks: &Marks, mentions: &[Vec<Inline>]) {
    let mut plain = String::new();
    for c in text.chars() {
        let mention = (c as u32)
            .checked_sub(MENTION_MARK)
            .and_then(|n| mentions.get(n as usize));
        match mention {
            Some(runs) => {
                if !plain.is_empty() {
                    out.push(Inline::Text(std::mem::take(&mut plain), marks.clone()));
                }
                out.extend(runs.iter().map(|run| match run {
                    Inline::Text(s, own) => Inline::Text(
                        s.clone(),
                        Marks {
                            link: own.link.clone().or_else(|| marks.link.clone()),
                            ..marks.clone()
                        },
                    ),
                    other => other.clone(),
                }));
            }
            None => plain.push(c),
        }
    }
    if !plain.is_empty() {
        out.push(Inline::Text(plain, marks.clone()));
    }
}

/// A mention as the runs it stands for: a person, a day, a link.
fn mention(c: &Captures, cx: &Context<'_>) -> Vec<Inline> {
    let attrs = c.get(2).map_or("", |m| m.as_str());
    let inner = c.get(3).map_or("", |m| m.as_str()).trim();
    let link = |text: &str, href: &str| {
        Inline::Text(
            text.to_string(),
            Marks {
                link: Some(href.to_string()),
                ..Marks::default()
            },
        )
    };
    match &c[1] {
        "mention-date" => {
            let mut runs = vec![Inline::Time(attr(attrs, "start").unwrap_or_default())];
            if let Some(end) = attr(attrs, "end") {
                runs.push(Inline::plain(" → "));
                runs.push(Inline::Time(end));
            }
            runs
        }
        "mention-user" => vec![cx.user(&attr(attrs, "url").unwrap_or_default())],
        // `url` is the preview block's place in Notion; `source` is what
        // it previews.
        "link-preview" => vec![match attr(attrs, "source") {
            Some(source) => link(&source, &source),
            None => {
                let url = attr(attrs, "url").unwrap_or_default();
                let (href, title) = cx.target(&url);
                link(title.as_deref().unwrap_or(&url), &href)
            }
        }],
        _ => {
            let url = attr(attrs, "url").unwrap_or_default();
            let (href, title) = cx.target(&url);
            let text = match title {
                Some(t) => t,
                None if !inner.is_empty() => inner.to_string(),
                None => "Untitled".to_string(),
            };
            vec![link(&text, &href)]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_render::inputs::Inputs;

    fn render(src: &str) -> String {
        let tree: HashMap<String, TreeRow> = [
            (
                "1a2b3c4d-0000-4000-8000-000000001701".to_string(),
                TreeRow {
                    kind: Some(TreeKind::Page),
                    title: Some("Bridge Operations Handbook".into()),
                    parent_type: Some("workspace".into()),
                    parent_id: None,
                    created_time: None,
                },
            ),
            (
                "1a2b3c4d-0000-4000-8000-000000001702".to_string(),
                TreeRow {
                    kind: Some(TreeKind::UnmirroredPage),
                    title: Some("Ten Forward".into()),
                    parent_type: Some("workspace".into()),
                    parent_id: None,
                    created_time: None,
                },
            ),
        ]
        .into_iter()
        .collect();
        let users: HashMap<String, String> =
            [("u-riker".to_string(), "William T. Riker".to_string())].into();
        let emails: HashMap<String, String> =
            [("u-riker".to_string(), "riker@enterprise.test".to_string())].into();
        let inputs = Inputs::default();
        let cx = Context {
            stanza: "notion",
            blob_step: "notion/ingest",
            tree: inputs.lookup("tree", &tree),
            users: inputs.lookup("users", &users),
            emails: inputs.lookup("users", &emails),
        };
        let md = datalib_etl_doc_common::markdown(&to_blocks(src, &cx));
        with_media_keys(src, &format!("{md}\n"), &cx)
    }

    /// A toggle heading's children are tab-indented, which markdown reads
    /// as a code block; they render as the heading's own content, and a
    /// list keeps its nesting and stays tight.
    #[test]
    fn a_toggle_headings_children_are_not_a_code_block() {
        let md = render(
            "# Mission Log {toggle=\"true\"}\n\
             \tAway team report follows.\n\
             \t- Sensors\n\
             \t\t- Long range\n\
             \t- Shields\n\
             # Next",
        );
        assert_eq!(
            md,
            "# Mission Log\n\
             \n\
             Away team report follows.\n\
             \n\
             - Sensors\n    \
               - Long range\n\
             - Shields\n\
             \n\
             # Next\n"
        );
    }

    /// Notion writes no blank line between blocks, so two paragraphs were
    /// one, and an `<empty-block/>` opened a raw HTML block that showed
    /// the markdown after it as text.
    #[test]
    fn each_block_is_its_own_paragraph_and_empty_blocks_vanish() {
        let md = render("Engage.\n<empty-block/>\n**Make it so.**");
        assert_eq!(md, "Engage.\n\n**Make it so.**\n");
    }

    #[test]
    fn emphasis_with_a_space_inside_its_close_still_closes() {
        let md = render("**Problem: **What is it? *Use as a guide. *Then **Review Notes  **");
        assert_eq!(
            md,
            "**Problem:** What is it? *Use as a guide.* Then **Review Notes**\n"
        );
        assert_eq!(
            render("- **`warp.db`****\u{a0}is the core.**"),
            "- **`warp.db`**\u{a0}**is the core.**\n",
            "two bold runs side by side are one"
        );
    }

    #[test]
    fn a_toggle_is_a_details_element_with_its_summary_as_html() {
        let md = render(
            "<details>\n\
             <summary><mention-date start=\"2369-04-15\"/> **Stardate** `log`</summary>\n\
             \t- Docked at Starbase 74\n\
             </details>\n\
             After",
        );
        assert!(
            md.starts_with("<details>\n\n<summary><time datetime=\"2369-04-15\">"),
            "{md}"
        );
        assert!(
            md.contains("<strong>Stardate</strong> <code>log</code></summary>\n\n- Docked at Starbase 74\n\n</details>\n\nAfter\n"),
            "{md}"
        );
    }

    /// A link in a toggle's summary is drawn as HTML, which markdown does
    /// not check: only a web or mail address, or a mirrored page's
    /// document, becomes an `href`; a `javascript:` or `data:` link is its
    /// text alone.
    #[test]
    fn a_summary_links_only_a_web_or_mail_address() {
        let md = render(
            "<details>\n\
             <summary>[Bridge](https://example.com/bridge) [Hail](mailto:riker@example.com) \
             [Engage](javascript:alert) [Logs](JavaScript\\:alert) \
             [Pic](data:text/html,x) \
             <mention-page url=\"https://app.notion.com/p/1a2b3c4d000040008000000000001701\"/> \
             <mention-page url=\"javascript:alert\">Holodeck</mention-page> \
             <link-preview url=\"https://app.notion.com/p/x\" source=\"data:text/html,y\"/></summary>\n\
             \t- Docked\n\
             </details>",
        );
        assert!(
            md.contains("<a href=\"https://example.com/bridge\">Bridge</a>"),
            "{md}"
        );
        assert!(
            md.contains("<a href=\"mailto:riker@example.com\">Hail</a>"),
            "{md}"
        );
        let handbook = datalib_etl_notion::ingest::ids::page(
            "notion",
            "1a2b3c4d-0000-4000-8000-000000001701",
            None,
        )
        .uuid;
        assert!(
            md.contains(&format!(
                "<a href=\"datalib:node/{handbook}\">Bridge Operations Handbook</a>"
            )),
            "a mirrored page opens its document: {md}"
        );
        assert_eq!(md.matches("<a href=").count(), 3, "{md}");
        assert!(md.contains("</a> Engage Logs Pic <a href="), "{md}");
        assert!(md.contains(" Holodeck "), "{md}");
        assert!(md.contains(" data:text/html,y</summary>"), "{md}");
        assert!(
            !md.contains("javascript") && !md.contains("JavaScript"),
            "{md}"
        );
    }

    /// A tag a person typed into Notion comes back escaped, `\\<div\\>`
    /// (Notion's enhanced-markdown spec escapes `<` and `>` outside code),
    /// and is written as text that shows it as typed; in code it is
    /// literal. A bare `<div>` is HTML Notion made, and is passed through,
    /// so this rests on Notion's escaping: a test with that shape,
    /// made-up content.
    #[test]
    fn a_tag_typed_into_notion_shows_as_typed() {
        let md = render(
            "Engage \\<div style=\"display:none\"\\> and `<b>`\n\
             <details>\n\
             <summary>\\<i\\> `<u>`</summary>\n\
             \t- Docked\n\
             </details>\n\
             After",
        );
        assert!(
            md.contains("Engage &lt;div style=\"display:none\"&gt; and `<b>`\n"),
            "{md}"
        );
        assert!(
            md.contains("<summary>&lt;i&gt; <code>&lt;u&gt;</code></summary>"),
            "{md}"
        );
    }

    #[test]
    fn mentions_link_people_pages_and_dates() {
        let md = render(
            "Ask <mention-user url=\"user://u-riker\"/> about \
             <mention-page url=\"https://app.notion.com/p/1a2b3c4d000040008000000000001701\"/> \
             and <mention-page url=\"https://app.notion.com/p/Ten-Forward-1a2b3c4d000040008000000000001702\">Ten Forward</mention-page> \
             by <mention-date start=\"2369-04-15\" end=\"2369-04-16\"/>; \
             see <link-preview url=\"https://app.notion.com/p/1a2b3c4d000040008000000000001701#b1\" \
             source=\"https://github.test/enterprise/pull/1?a=1&amp;b=2\" />",
        );
        let handbook = datalib_etl_notion::ingest::ids::page(
            "notion",
            "1a2b3c4d-0000-4000-8000-000000001701",
            None,
        )
        .uuid;
        assert!(
            md.contains("[William T. Riker](mailto:riker@enterprise.test"),
            "a person is a chip: {md}"
        );
        assert!(
            md.contains(&format!(
                "[Bridge Operations Handbook](datalib:node/{handbook})"
            )),
            "a mirrored page opens its document: {md}"
        );
        assert!(
            md.contains("[Ten Forward](https://app.notion.com/p/Ten-Forward-1a2b3c4d000040008000000000001702)"),
            "a page this source does not render opens Notion: {md}"
        );
        assert!(md.contains("<time datetime=\"2369-04-15\">"), "{md}");
        assert!(md.contains(" → <time datetime=\"2369-04-16\">"), "{md}");
        assert!(
            md.contains("](https://github.test/enterprise/pull/1?a=1&b=2)"),
            "a link preview links what it previews, not its block in Notion: {md}"
        );
        assert!(
            !md.contains("<mention") && !md.contains("<link-preview"),
            "{md}"
        );
    }

    /// A link preview alone on its line looks like a layout tag, which
    /// draws nothing; it was dropped.
    #[test]
    fn a_link_preview_on_its_own_line_is_kept() {
        let md = render(
            "<link-preview url=\"https://app.notion.com/p/x#b1\" \
             source=\"https://memory-alpha.test/wiki/Neutral_Zone\"/>",
        );
        assert_eq!(
            md,
            "[https://memory-alpha.test/wiki/Neutral_Zone](https://memory-alpha.test/wiki/Neutral_Zone)\n"
        );
    }

    /// A callout is a quote led by its icon; its children are inside it.
    #[test]
    fn a_callout_is_a_quote() {
        let md = render(
            "<callout icon=\"🖖\" color=\"gray_bg\">\n\
             \tCaptain on the bridge.\n\
             \t- Yellow alert\n\
             </callout>\n\
             Dismissed.",
        );
        assert_eq!(
            md,
            "> 🖖 Captain on the bridge.\n>\n> - Yellow alert\n\nDismissed.\n"
        );
    }

    #[test]
    fn columns_and_synced_blocks_read_through() {
        let md = render(
            "<columns>\n\
             \t<column ratio=\"50\">\n\
             \t\t### Port\n\
             \t</column>\n\
             \t<column>\n\
             \t\t<synced_block url=\"https://app.notion.com/p/x\">\n\
             \t\t\tStarboard\n\
             \t\t</synced_block>\n\
             \t</column>\n\
             </columns>",
        );
        assert_eq!(md, "### Port\n\nStarboard\n");
    }

    /// A table's rows are not indented under it, so they are read as one
    /// region, the way a fence's body is.
    #[test]
    fn a_table_is_a_pipe_table() {
        let md = render(
            "- Duty roster\n\
             \t<table header-row=\"true\">\n\
             <colgroup>\n\
             <col>\n\
             </colgroup>\n\
             <tr>\n\
             <td>**Officer**</td>\n\
             <td>Post</td>\n\
             </tr>\n\
             <tr>\n\
             <td>Worf</td>\n\
             <td>Tactical | Security</td>\n\
             </tr>\n\
             \t</table>\n\
             \t- After",
        );
        assert_eq!(
            md,
            "- Duty roster\n\n  \
             | **Officer** | Post |\n  \
             | --- | --- |\n  \
             | Worf | Tactical \\| Security |\n\
             \n  \
             - After\n"
        );
    }

    #[test]
    fn a_fence_keeps_its_unindented_body() {
        let md = render("- Trace\n\t\t```text\nWarp core\n    breach\n\t\t```\n\t- Done");
        assert_eq!(
            md,
            "- Trace\n\n  ```text\n  Warp core\n      breach\n  ```\n\n  - Done\n"
        );
    }

    #[test]
    fn child_pages_files_and_videos_are_links_and_players() {
        let md = render(
            "<page url=\"https://app.notion.com/p/1a2b3c4d000040008000000000001701\">Handbook</page>\n\
             <file src=\"/data/notion/ingest/blob/abc\"></file>\n\
             <video src=\"/data/notion/ingest/blob/def\"></video>\n\
             <unknown url=\"https://app.notion.com/p/x#y\" alt=\"button\"/>\n\
             <table_of_contents color=\"gray\"/>",
        );
        let handbook = datalib_etl_notion::ingest::ids::page(
            "notion",
            "1a2b3c4d-0000-4000-8000-000000001701",
            None,
        )
        .uuid;
        assert_eq!(
            md,
            format!(
                "📄 [Handbook](datalib:node/{handbook})\n\n\
                 📎 [Attachment](/data/notion/ingest/blob/abc)\n\n\
                 <video controls src=\"/data/notion/ingest/blob/def\"></video>\n"
            )
        );
    }

    /// An upload Notion's markdown names by its unsigned slot, which would
    /// load nothing, is linked by its key instead, held or not: a file and
    /// an image by the name the page gave it, else the slot's file name; a
    /// video by a link and a player. An image elsewhere is named by its
    /// key as remote media, which the download listed from the same text;
    /// a link elsewhere is left alone, and so is a video the download
    /// could not have listed, Notion having named it by `url`.
    #[test]
    fn an_upload_is_linked_by_its_key_not_its_slot() {
        const BUCKET: &str = "https://prod-files-secure.s3.us-west-2.amazonaws.com/ws/9c";
        let key = |file: &str| {
            ref_address(
                "notion/ingest",
                "notion_attachments",
                &format!("{BUCKET}/{file}"),
            )
        };
        let md = render(&format!(
            "<file src=\"{BUCKET}/plans.pdf\">Warp core plans</file>\n\
             <video src=\"{BUCKET}/drill.mp4\"></video>\n\
             ![main viewer]({BUCKET}/viewscreen.png) and [the log]({BUCKET}/log.txt) and ![]({BUCKET}/map.png)\n\
             ![elsewhere](https://example.com/a.png) and [a link](https://example.com/b.html)\n\
             <video url=\"https://example.com/c.mp4\"></video>"
        ));
        assert_eq!(
            md,
            format!(
                "📎 [Warp core plans]({plans})\n\n\
                 🎞 [drill.mp4]({drill}) <video controls src=\"{drill}\"></video>\n\n\
                 ![main viewer]({viewscreen}) and [the log]({log}) and ![map.png]({map})\n\n\
                 ![elsewhere]({elsewhere}) and [a link](https://example.com/b.html)\n\n\
                 <video controls src=\"https://example.com/c.mp4\"></video>\n",
                elsewhere = ref_address(
                    "notion/ingest",
                    "notion_remote_media",
                    "https://example.com/a.png"
                ),
                plans = key("plans.pdf"),
                drill = key("drill.mp4"),
                viewscreen = key("viewscreen.png"),
                log = key("log.txt"),
                map = key("map.png"),
            )
        );
        assert!(!md.contains("amazonaws.com/"), "{md}");
    }

    /// Each line is read as a line of text, never as a block: alone,
    /// `[Log]: 41153.7` is a link definition, which shows nothing.
    #[test]
    fn a_task_has_its_box_and_a_line_is_never_a_definition() {
        let md = render("1. [ ] Beam down\n2. [x] Report\n[Log]: 41153.7");
        assert_eq!(
            md,
            "1. [ ] Beam down\n1. [x] Report\n\n\\[Log\\]: 41153.7\n"
        );
    }

    /// A body already in CommonMark — blank lines between blocks, no
    /// tabs — reads the same afterwards.
    #[test]
    fn plain_markdown_passes_through() {
        let src = "## Audit\n\n- Plasma flow\n\n- Holodeck\n\n> There are four lights.\n\n---\n";
        assert_eq!(
            render(src),
            "## Audit\n\n- Plasma flow\n- Holodeck\n\n> There are four lights.\n\n---\n"
        );
    }
}
