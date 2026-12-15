//! A Google Doc's native JSON (the Docs API's `documents.get`, every tab,
//! suggestions inline) as `doc-common` blocks. Pure: the caller says
//! where each stored image landed, and gets back the blocks in document
//! order. TRANSLATE.md says what becomes what and what is left out.

use std::collections::HashMap;

use datalib_etl_doc_common::{Block, Inline, Marks, Table};
use datalib_etl_render::html::without_bidi_controls;
use datalib_handle::Handle;
use datalib_id::composite_key;
use serde_json::Value;

use crate::unsupported::Unsupported;

/// A file's body as blocks, and what of it could not be shown.
#[derive(Debug, Default)]
pub struct DocBody {
    pub blocks: Vec<Block>,
    pub unsupported: Vec<Unsupported>,
    pub images_missing: Vec<MissingImage>,
    /// Headings with no `headingId` (or in a tab with no `tabId`), or
    /// slides with no `objectId`, which nothing can key a row on.
    pub headings_unkeyed: Vec<String>,
}

/// An image the JSON names whose bytes the store does not hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingImage {
    /// Where its link was.
    pub pointer: String,
    /// What it is called, as the page shows it.
    pub name: String,
    /// Its id within the file.
    pub id: Option<String>,
    /// The `objectId` of the slide it is on, in a deck.
    pub slide: Option<String>,
}

/// Families Docs offers that are monospace. A run in one is code.
const MONOSPACE: &[&str] = &[
    "Consolas",
    "Courier New",
    "Courier Prime",
    "Cousine",
    "Fira Code",
    "IBM Plex Mono",
    "Inconsolata",
    "JetBrains Mono",
    "Noto Sans Mono",
    "Overpass Mono",
    "PT Mono",
    "Roboto Mono",
    "Source Code Pro",
    "Space Mono",
    "Ubuntu Mono",
];

const STRUCTURAL_KEYS: &[&str] = &[
    "startIndex",
    "endIndex",
    "paragraph",
    "sectionBreak",
    "table",
    "tableOfContents",
];

const PARAGRAPH_ELEMENT_KEYS: &[&str] = &[
    "startIndex",
    "endIndex",
    "textRun",
    "autoText",
    "pageBreak",
    "columnBreak",
    "footnoteReference",
    "horizontalRule",
    "equation",
    "inlineObjectElement",
    "person",
    "richLink",
    "dateElement",
    "dropdown",
];

/// `images` maps the JSON pointer an image link was taken from
/// (`take_image_links` in the download) to the path its bytes were
/// written at, relative to the document.
pub fn convert(native: &Value, images: &HashMap<String, String>) -> DocBody {
    let mut cx = Cx {
        images,
        out: DocBody::default(),
        list: Vec::new(),
    };
    let tabs = flatten_tabs(native);
    let titled = tabs.len() > 1;
    for (pointer, tab) in tabs {
        cx.tab(&pointer, tab, titled);
    }
    cx.end_list();
    cx.out
}

/// Every tab, children after their parent, with the JSON pointer of each.
fn flatten_tabs(native: &Value) -> Vec<(String, &Value)> {
    fn walk<'v>(tabs: &'v Value, at: &str, out: &mut Vec<(String, &'v Value)>) {
        for (i, tab) in tabs.as_array().into_iter().flatten().enumerate() {
            let pointer = format!("{at}/{i}");
            out.push((pointer.clone(), tab));
            if let Some(children) = tab.get("childTabs") {
                walk(children, &format!("{pointer}/childTabs"), out);
            }
        }
    }
    let mut out = Vec::new();
    if let Some(tabs) = native.get("tabs") {
        walk(tabs, "/tabs", &mut out);
    }
    out
}

struct Cx<'a> {
    images: &'a HashMap<String, String>,
    out: DocBody,
    /// The list items read since the last block that is not one: Docs
    /// gives a list as a run of paragraphs, each with its nesting level.
    list: Vec<ListItem>,
}

pub(crate) struct ListItem {
    pub level: u64,
    pub ordered: bool,
    pub list_id: String,
    pub blocks: Vec<Block>,
}

/// What one tab's elements need from the tab around them.
struct Tab<'v> {
    pointer: String,
    /// Its `tabId`.
    id: Option<&'v str>,
    doc: &'v Value,
}

impl Tab<'_> {
    fn get(&self, key: &str) -> Option<&Value> {
        self.doc.get(key)
    }

    fn list_ordered(&self, list_id: &str, level: u64) -> bool {
        let glyph = self
            .get("lists")
            .and_then(|l| l.get(list_id))
            .and_then(|l| l.pointer("/listProperties/nestingLevels"))
            .and_then(|levels| levels.get(level as usize));
        let Some(glyph) = glyph else {
            return false;
        };
        let symbol = glyph.get("glyphSymbol").and_then(Value::as_str);
        let kind = glyph.get("glyphType").and_then(Value::as_str);
        symbol.is_none()
            && matches!(
                kind,
                Some(
                    "DECIMAL" | "ZERO_DECIMAL" | "ALPHA" | "UPPER_ALPHA" | "ROMAN" | "UPPER_ROMAN"
                )
            )
    }
}

/// One paragraph's runs, and what in it could not be shown, which goes
/// after it.
struct Paragraph {
    content: Vec<Inline>,
    after: Vec<Block>,
}

impl Cx<'_> {
    /// A heading's id within the Doc: its tab's `tabId`, then its own
    /// `headingId`; a tab's own heading has the tab's alone.
    fn heading_id(&mut self, tab: &Tab, heading_id: Option<&str>, pointer: &str) -> Option<String> {
        let Some(tab_id) = tab.id else {
            return self.unkeyed_heading(pointer);
        };
        Some(match heading_id {
            Some(h) => composite_key(&[tab_id, h]),
            None => composite_key(&[tab_id]),
        })
    }

    fn unkeyed_heading(&mut self, pointer: &str) -> Option<String> {
        self.out.headings_unkeyed.push(pointer.to_string());
        None
    }

    fn push(&mut self, block: Block) {
        self.end_list();
        self.out.blocks.push(block);
    }

    fn end_list(&mut self) {
        let items = std::mem::take(&mut self.list);
        self.out.blocks.extend(nest(&items));
    }

    fn tab(&mut self, pointer: &str, tab: &Value, titled: bool) {
        let Some(doc) = tab.get("documentTab") else {
            self.unsupported_block("tab", pointer, tab);
            return;
        };
        let tab_cx = Tab {
            pointer: format!("{pointer}/documentTab"),
            id: tab.pointer("/tabProperties/tabId").and_then(Value::as_str),
            doc,
        };
        if titled {
            let title = tab
                .pointer("/tabProperties/title")
                .and_then(Value::as_str)
                .unwrap_or("Untitled tab");
            let id = self.heading_id(&tab_cx, None, &format!("{pointer}/tabProperties"));
            self.push(Block::Heading {
                level: 1,
                content: vec![Inline::plain(&without_bidi_controls(title))],
                id,
            });
        }
        let body = doc
            .pointer("/body/content")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let at = format!("{}/body/content", tab_cx.pointer);
        let mut code: Vec<String> = Vec::new();
        let mut footnotes: Vec<(String, String)> = Vec::new();
        for (i, el) in body.iter().enumerate() {
            let pointer = format!("{at}/{i}");
            match code_line(el) {
                Some(CodeLine::Code(line)) => {
                    code.push(line);
                    continue;
                }
                Some(CodeLine::Blank) if !code.is_empty() => {
                    code.push(String::new());
                    continue;
                }
                _ => {}
            }
            self.flush_code(&mut code);
            self.structural(&tab_cx, &pointer, el, &mut footnotes);
        }
        self.flush_code(&mut code);
        self.footnotes(&tab_cx, &footnotes);
    }

    fn flush_code(&mut self, code: &mut Vec<String>) {
        while code.last().is_some_and(String::is_empty) {
            code.pop();
        }
        if code.is_empty() {
            return;
        }
        self.push(Block::CodeBlock {
            lang: String::new(),
            text: code.join("\n"),
        });
        code.clear();
    }

    fn structural(
        &mut self,
        tab: &Tab,
        pointer: &str,
        el: &Value,
        footnotes: &mut Vec<(String, String)>,
    ) {
        if let Some(unknown) = unknown_key(el, STRUCTURAL_KEYS) {
            self.unsupported_block(unknown, pointer, el);
            return;
        }
        if let Some(p) = el.get("paragraph") {
            self.paragraph(tab, &format!("{pointer}/paragraph"), p, footnotes);
            self.positioned(tab, p);
        } else if let Some(t) = el.get("table") {
            let table = self.table(tab, &format!("{pointer}/table"), t, footnotes);
            if let Some(table) = table {
                self.push(table);
            }
        }
        // A section break is page layout, and a table of contents is the
        // headings again, which are already here.
    }

    /// One paragraph: a heading, a list item or a plain paragraph,
    /// unless it has nothing in it. A horizontal rule in it splits it.
    fn paragraph(
        &mut self,
        tab: &Tab,
        pointer: &str,
        p: &Value,
        footnotes: &mut Vec<(String, String)>,
    ) {
        let Paragraph { content, after } = self.inline(tab, pointer, p, footnotes);
        let style = p
            .pointer("/paragraphStyle/namedStyleType")
            .and_then(Value::as_str);
        let heading = match style {
            Some("TITLE") | Some("HEADING_1") => Some(1),
            Some("HEADING_2") => Some(2),
            Some("HEADING_3") => Some(3),
            Some("HEADING_4") => Some(4),
            Some("HEADING_5") => Some(5),
            Some("HEADING_6") => Some(6),
            _ => None,
        };
        let block = match heading {
            Some(level) => {
                let heading_id = p
                    .pointer("/paragraphStyle/headingId")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty());
                let id = match heading_id {
                    Some(h) => self.heading_id(tab, Some(h), pointer),
                    None => self.unkeyed_heading(pointer),
                };
                Block::Heading { level, content, id }
            }
            None if style == Some("SUBTITLE") => Block::Para(
                content
                    .into_iter()
                    .map(|run| match run {
                        Inline::Text(s, marks) => Inline::Text(
                            s,
                            Marks {
                                italic: true,
                                ..marks
                            },
                        ),
                        other => other,
                    })
                    .collect(),
            ),
            None => Block::Para(content),
        };
        let bullet = p.get("bullet").filter(|_| heading.is_none());
        if let Some(bullet) = bullet {
            let level = bullet
                .get("nestingLevel")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let list_id = bullet
                .get("listId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let blocks: Vec<Block> = std::iter::once(block)
                .chain(after)
                .filter(|b| !b.is_empty())
                .collect();
            if blocks.is_empty() {
                return;
            }
            self.list.push(ListItem {
                level,
                ordered: tab.list_ordered(list_id, level),
                list_id: list_id.to_string(),
                blocks,
            });
            return;
        }
        for b in std::iter::once(block).chain(after) {
            if !b.is_empty() {
                self.push(b);
            }
        }
    }

    /// A paragraph's elements as runs.
    fn inline(
        &mut self,
        tab: &Tab,
        pointer: &str,
        p: &Value,
        footnotes: &mut Vec<(String, String)>,
    ) -> Paragraph {
        let mut content: Vec<Inline> = Vec::new();
        let mut after: Vec<Block> = Vec::new();
        let mut before_rules: Vec<Vec<Inline>> = Vec::new();
        let elements = p
            .get("elements")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        for (i, e) in elements.iter().enumerate() {
            let pointer = format!("{pointer}/elements/{i}");
            if let Some(unknown) = unknown_key(e, PARAGRAPH_ELEMENT_KEYS) {
                content.push(Inline::Text(
                    format!("unsupported: {unknown}"),
                    Marks {
                        code: true,
                        ..Marks::default()
                    },
                ));
                after.push(self.unsupported(unknown, &pointer, e));
                continue;
            }
            if let Some(t) = e.get("textRun") {
                let content_text = t.get("content").and_then(Value::as_str).unwrap_or("");
                content.push(Inline::Text(text_of(content_text), marks_of(t)));
            } else if let Some(person) = e.get("person") {
                let props = person.get("personProperties");
                let name = props.and_then(|p| p.get("name")).and_then(Value::as_str);
                let email = props.and_then(|p| p.get("email")).and_then(Value::as_str);
                let shown = name.or(email).unwrap_or("");
                content.push(match email.and_then(Handle::email) {
                    Some(handle) => Inline::Person {
                        name: shown.to_string(),
                        handle,
                    },
                    None => Inline::plain(&without_bidi_controls(shown)),
                });
            } else if let Some(link) = e.get("richLink") {
                let props = link.get("richLinkProperties");
                let uri = props.and_then(|p| p.get("uri")).and_then(Value::as_str);
                let title = props
                    .and_then(|p| p.get("title"))
                    .and_then(Value::as_str)
                    .filter(|t| !t.is_empty())
                    .or(uri)
                    .unwrap_or("");
                content.push(Inline::Text(
                    without_bidi_controls(title),
                    Marks {
                        link: uri.map(str::to_string),
                        ..Marks::default()
                    },
                ));
            } else if let Some(date) = e.get("dateElement") {
                let shown = date
                    .pointer("/dateElementProperties/displayText")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                content.push(Inline::plain(shown));
            } else if let Some(dropdown) = e.get("dropdown") {
                let shown = dropdown
                    .pointer("/dropdownProperties/displayValue")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                content.push(Inline::plain(shown));
            } else if let Some(fref) = e.get("footnoteReference") {
                let n = fref
                    .get("footnoteNumber")
                    .and_then(Value::as_str)
                    .unwrap_or("*");
                if let Some(id) = fref.get("footnoteId").and_then(Value::as_str) {
                    footnotes.push((id.to_string(), n.to_string()));
                }
                content.push(Inline::NoteRef(n.to_string()));
            } else if let Some(obj) = e.get("inlineObjectElement") {
                let id = obj
                    .get("inlineObjectId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                match self.image(tab, "inlineObjects", "inlineObjectProperties", id) {
                    Ok(image) => content.push(image),
                    Err(details) => after.push(details),
                }
            } else if e.get("horizontalRule").is_some() {
                before_rules.push(std::mem::take(&mut content));
            } else if e.get("equation").is_some() {
                // The API carries an equation's place and nothing of what
                // it says.
                content.push(Inline::Text(
                    "(equation)".to_string(),
                    Marks {
                        italic: true,
                        ..Marks::default()
                    },
                ));
            }
            // An auto text (a page number), a page or column break: page
            // furniture, with nothing to say in a document that has no pages.
        }
        // A rule splits the paragraph: what comes before the first rule
        // is the paragraph, and each rule and what follows it come after.
        if before_rules.is_empty() {
            return Paragraph { content, after };
        }
        before_rules.push(content);
        let mut segments = before_rules.into_iter();
        let first = segments.next().unwrap_or_default();
        let mut split: Vec<Block> = segments
            .flat_map(|s| [Block::Rule, Block::Para(s)])
            .collect();
        split.extend(after);
        Paragraph {
            content: first,
            after: split,
        }
    }

    /// An image object (`inlineObjects` or `positionedObjects`) by id, or
    /// the JSON of an object that is not an image.
    fn image(&mut self, tab: &Tab, map: &str, props: &str, id: &str) -> Result<Inline, Block> {
        let Some(obj) = tab.get(map).and_then(|m| m.get(id)) else {
            return Ok(Inline::Text(
                "(image not in the document)".to_string(),
                Marks {
                    italic: true,
                    ..Marks::default()
                },
            ));
        };
        let embedded = obj.get(props).and_then(|p| p.get("embeddedObject"));
        let Some(embedded) = embedded.filter(|e| e.get("imageProperties").is_some()) else {
            let at = format!("{}/{map}/{}", tab.pointer, escape_pointer(id));
            return Err(self.unsupported("embeddedObject", &at, obj));
        };
        let alt = ["title", "description"]
            .iter()
            .find_map(|k| embedded.get(*k).and_then(Value::as_str))
            .unwrap_or("image");
        let pointer = format!(
            "{}/{map}/{}/{props}/embeddedObject/imageProperties/contentUri",
            tab.pointer,
            escape_pointer(id)
        );
        let src = self.images.get(&pointer).cloned();
        if src.is_none() {
            self.out.images_missing.push(MissingImage {
                pointer,
                name: alt.to_string(),
                id: Some(composite_key(&[tab.id.unwrap_or_default(), id])),
                slide: None,
            });
        }
        Ok(Inline::Image {
            alt: alt.to_string(),
            src,
        })
    }

    /// Images floated beside a paragraph, after it.
    fn positioned(&mut self, tab: &Tab, p: &Value) {
        for id in p
            .get("positionedObjectIds")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let block = match self.image(tab, "positionedObjects", "positionedObjectProperties", id)
            {
                Ok(image) => Block::Para(vec![image]),
                Err(details) => details,
            };
            self.push(block);
        }
    }

    /// A table, its first row the header. `None` for one with no cells.
    fn table(
        &mut self,
        tab: &Tab,
        pointer: &str,
        t: &Value,
        footnotes: &mut Vec<(String, String)>,
    ) -> Option<Block> {
        let mut rows: Vec<Vec<Vec<Block>>> = Vec::new();
        for (r, row) in t
            .get("tableRows")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            let mut cells = Vec::new();
            for (c, cell) in row
                .get("tableCells")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .enumerate()
            {
                let at = format!("{pointer}/tableRows/{r}/tableCells/{c}/content");
                cells.push(self.cell(tab, &at, cell, footnotes));
            }
            rows.push(cells);
        }
        if rows.iter().all(Vec::is_empty) {
            return None;
        }
        let header = rows.remove(0);
        Some(Block::Table(Table {
            header: Some(header),
            rows,
        }))
    }

    /// A cell's paragraphs, a bullet in it a one-item list. A table inside
    /// a cell has no markdown form; its text is kept as a paragraph.
    fn cell(
        &mut self,
        tab: &Tab,
        pointer: &str,
        cell: &Value,
        footnotes: &mut Vec<(String, String)>,
    ) -> Vec<Block> {
        let mut blocks: Vec<Block> = Vec::new();
        for (i, el) in cell
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            let at = format!("{pointer}/{i}");
            if let Some(unknown) = unknown_key(el, STRUCTURAL_KEYS) {
                blocks.push(Block::Para(vec![Inline::Text(
                    format!("unsupported: {unknown}"),
                    Marks {
                        code: true,
                        ..Marks::default()
                    },
                )]));
                let u = Unsupported::new(unknown, &at, el);
                self.out.unsupported.push(u);
                continue;
            }
            if let Some(p) = el.get("paragraph") {
                let Paragraph { content, .. } =
                    self.inline(tab, &format!("{at}/paragraph"), p, footnotes);
                let para = Block::Para(content);
                if para.is_empty() {
                    continue;
                }
                blocks.push(match p.get("bullet") {
                    Some(_) => Block::List {
                        ordered: false,
                        items: vec![vec![para]],
                    },
                    None => para,
                });
            } else if el.get("table").is_some() {
                let mut inner = Vec::new();
                collect_text(el, &mut inner);
                blocks.push(Block::Para(vec![Inline::plain(&inner.join(" "))]));
            }
        }
        blocks
    }

    fn footnotes(&mut self, tab: &Tab, refs: &[(String, String)]) {
        for (id, n) in refs {
            let Some(content) = tab
                .get("footnotes")
                .and_then(|f| f.get(id))
                .and_then(|f| f.get("content"))
                .and_then(Value::as_array)
            else {
                continue;
            };
            let at = format!("{}/footnotes/{}/content", tab.pointer, escape_pointer(id));
            let mut runs = vec![Inline::NoteRef(n.clone())];
            let mut nested = Vec::new();
            for (i, el) in content.iter().enumerate() {
                if let Some(p) = el.get("paragraph") {
                    let Paragraph { content, .. } =
                        self.inline(tab, &format!("{at}/{i}/paragraph"), p, &mut nested);
                    if !Block::Para(content.clone()).is_empty() {
                        runs.push(Inline::plain(" "));
                        runs.extend(content);
                    }
                }
            }
            self.push(Block::Para(runs));
        }
    }

    /// The JSON of something not known, kept to show where it was, and
    /// reported.
    fn unsupported(&mut self, key: &str, pointer: &str, value: &Value) -> Block {
        let u = Unsupported::new(key, pointer, value);
        let block = Block::Raw {
            md: u.details(),
            text: String::new(),
        };
        self.out.unsupported.push(u);
        block
    }

    fn unsupported_block(&mut self, key: &str, pointer: &str, value: &Value) {
        let block = self.unsupported(key, pointer, value);
        self.push(block);
    }
}

/// A run of list items as lists: an item holds the items after it that
/// are nested deeper, and a new list starts where the list or its
/// numbering changes.
pub(crate) fn nest(items: &[ListItem]) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::new();
    let mut last_id: Option<&str> = None;
    let mut i = 0;
    while i < items.len() {
        let it = &items[i];
        let mut end = i + 1;
        while end < items.len() && items[end].level > it.level {
            end += 1;
        }
        let mut blocks = it.blocks.clone();
        blocks.extend(nest(&items[i + 1..end]));
        match out.last_mut() {
            Some(Block::List { ordered, items })
                if *ordered == it.ordered && last_id == Some(&it.list_id) =>
            {
                items.push(blocks);
            }
            _ => out.push(Block::List {
                ordered: it.ordered,
                items: vec![blocks],
            }),
        }
        last_id = Some(&it.list_id);
        i = end;
    }
    out
}

/// A text run's content as a run's text: the paragraph's closing newline
/// and Docs' code block marker gone, a soft line break (U+000B) a `\n`.
pub(crate) fn text_of(content: &str) -> String {
    content
        .replace(['\n', CODE_BLOCK_MARK], "")
        .replace('\u{b}', "\n")
}

/// The first key of `v` that is none of `known`.
pub(crate) fn unknown_key<'v>(v: &'v Value, known: &[&str]) -> Option<&'v str> {
    v.as_object()?
        .keys()
        .map(String::as_str)
        .find(|k| !known.contains(k))
}

fn escape_pointer(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

fn collect_text(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(map) => {
            if let Some(Value::String(s)) = map.get("content") {
                let s = s.trim();
                if !s.is_empty() {
                    out.push(s.to_string());
                }
            }
            for (k, child) in map {
                if k != "content" || !child.is_string() {
                    collect_text(child, out);
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|c| collect_text(c, out)),
        _ => {}
    }
}

/// Docs' own marker around a code block, in the text where the block
/// starts and ends; nothing a reader sees.
const CODE_BLOCK_MARK: char = '\u{e907}';

enum CodeLine {
    Code(String),
    /// A paragraph with nothing in it, which a code block keeps as an
    /// empty line.
    Blank,
}

/// The text of a paragraph set wholly in a monospace font, which reads
/// as a line of code; `None` for anything else.
fn code_line(el: &Value) -> Option<CodeLine> {
    let p = el.get("paragraph")?;
    if p.get("bullet").is_some() {
        return None;
    }
    let style = p
        .pointer("/paragraphStyle/namedStyleType")
        .and_then(Value::as_str);
    if style.is_some_and(|s| s != "NORMAL_TEXT") {
        return None;
    }
    let elements = p.get("elements")?.as_array()?;
    let mut line = String::new();
    let mut any_code = false;
    for e in elements {
        let t = e.get("textRun")?;
        let content = t.get("content").and_then(Value::as_str).unwrap_or("");
        let content = content.replace(CODE_BLOCK_MARK, "");
        if content.trim().is_empty() {
            line.push_str(&content);
            continue;
        }
        if !marks_of(t).code || t.get("suggestedDeletionIds").is_some() {
            return None;
        }
        any_code = true;
        line.push_str(&content);
    }
    if !any_code {
        return Some(CodeLine::Blank);
    }
    Some(CodeLine::Code(
        line.trim_end_matches('\n').replace('\u{b}', "\n"),
    ))
}

/// How a text run is set, as far as markdown can say it.
fn marks_of(run: &Value) -> Marks {
    let has = |k: &str| {
        run.get(k)
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
    };
    Marks {
        inserted: has("suggestedInsertionIds"),
        deleted: has("suggestedDeletionIds"),
        ..style_marks(run.get("textStyle"))
    }
}

/// A Docs `textStyle` or a Slides text run's `style` as marks. Slides
/// names the font at `fontFamily` as well.
pub(crate) fn style_marks(ts: Option<&Value>) -> Marks {
    let flag = |k: &str| {
        ts.and_then(|s| s.get(k))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    };
    let family = ts
        .and_then(|s| {
            s.pointer("/weightedFontFamily/fontFamily")
                .or_else(|| s.get("fontFamily"))
        })
        .and_then(Value::as_str);
    let offset = ts
        .and_then(|s| s.get("baselineOffset"))
        .and_then(Value::as_str);
    Marks {
        bold: flag("bold"),
        italic: flag("italic"),
        strike: flag("strikethrough"),
        code: family.is_some_and(|f| MONOSPACE.contains(&f)),
        sup: offset == Some("SUPERSCRIPT"),
        sub: offset == Some("SUBSCRIPT"),
        link: ts
            .and_then(|s| s.pointer("/link/url"))
            .and_then(Value::as_str)
            .map(str::to_string),
        ..Marks::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_doc_common::markdown;
    use serde_json::json;

    fn doc(content: Value) -> Value {
        json!({"tabs": [{"tabProperties": {"tabId": "t.0", "title": "Tab 1"},
                         "documentTab": {"body": {"content": content},
                                          "lists": {"bullets": {"listProperties": {"nestingLevels": [
                                              {"glyphSymbol": "●"}, {"glyphSymbol": "○"}]}},
                                                    "numbers": {"listProperties": {"nestingLevels": [
                                              {"glyphType": "DECIMAL"}]}}}}}]})
    }

    fn para(elements: Value) -> Value {
        json!({"paragraph": {"elements": elements, "paragraphStyle": {"namedStyleType": "NORMAL_TEXT"}}})
    }

    fn styled_para(style: &str, text: &str) -> Value {
        json!({"paragraph": {"elements": [{"textRun": {"content": text}}],
                             "paragraphStyle": {"namedStyleType": style}}})
    }

    fn run(text: &str, style: Value) -> Value {
        json!({"textRun": {"content": text, "textStyle": style}})
    }

    fn render(content: Value) -> String {
        markdown(&convert(&doc(content), &HashMap::new()).blocks)
    }

    #[test]
    fn headings_keep_their_level_and_a_title_is_the_top_one() {
        let md = render(json!([
            styled_para("TITLE", "Captain's log\n"),
            styled_para("HEADING_2", "Stardate 41153.7\n"),
            styled_para("NORMAL_TEXT", "We are departing Farpoint.\n"),
        ]));
        assert_eq!(
            md,
            "# Captain's log\n\n## Stardate 41153.7\n\nWe are departing Farpoint."
        );
    }

    /// A heading carries its tab's id and its own `headingId`, and one
    /// with no `headingId` carries none and is reported.
    #[test]
    fn a_heading_is_known_by_its_tab_and_heading_id() {
        let mut keyed = styled_para("HEADING_1", "Bridge\n");
        keyed["paragraph"]["paragraphStyle"]["headingId"] = json!("h.bridge");
        let body = convert(
            &doc(json!([keyed, styled_para("HEADING_2", "Unkeyed\n")])),
            &HashMap::new(),
        );
        let ids: Vec<Option<&str>> = body
            .blocks
            .iter()
            .map(|b| match b {
                Block::Heading { id, .. } => id.as_deref(),
                _ => panic!("{b:?}"),
            })
            .collect();
        let bridge = composite_key(&["t.0", "h.bridge"]);
        assert_eq!(ids, [Some(bridge.as_str()), None]);
        assert_eq!(
            body.headings_unkeyed,
            ["/tabs/0/documentTab/body/content/1/paragraph"]
        );
    }

    #[test]
    fn emphasis_and_links_survive_and_split_runs_merge() {
        let md = render(json!([para(json!([
            run("Engage ", json!({})),
            run("warp ", json!({"bold": true})),
            run("nine", json!({"bold": true})),
            run(" and see ", json!({})),
            run(
                "the manual",
                json!({"link": {"url": "https://example.test/manual (v2)"}})
            ),
            run(".\n", json!({})),
        ]))]));
        assert_eq!(
            md,
            "Engage **warp nine** and see [the manual](<https://example.test/manual (v2)>)."
        );
    }

    #[test]
    fn lists_nest_and_number_and_two_lists_are_apart() {
        let item = |list: &str, level: u64, text: &str| {
            json!({"paragraph": {"elements": [{"textRun": {"content": text}}],
                                 "bullet": {"listId": list, "nestingLevel": level},
                                 "paragraphStyle": {"namedStyleType": "NORMAL_TEXT"}}})
        };
        let md = render(json!([
            item("bullets", 0, "Bridge\n"),
            item("bullets", 1, "Ops\n"),
            item("numbers", 0, "Engage\n"),
            styled_para("NORMAL_TEXT", "After.\n"),
        ]));
        assert_eq!(md, "- Bridge\n    - Ops\n\n1. Engage\n\nAfter.");
    }

    #[test]
    fn a_monospace_run_is_code_and_monospace_paragraphs_are_one_block() {
        let mono = json!({"weightedFontFamily": {"fontFamily": "Courier New"}});
        let md = render(json!([
            para(json!([
                run("Run ", json!({})),
                run("make it so", mono.clone()),
                run("\n", json!({}))
            ])),
            para(json!([run("fn engage() {\n", mono.clone())])),
            para(json!([run("}\n", mono)])),
        ]));
        assert_eq!(md, "Run `make it so`\n\n```\nfn engage() {\n}\n```");
    }

    /// Docs' code block building block marks its start with a character
    /// of its own, in no font, and a blank line inside it is a paragraph
    /// with nothing in it; neither may cut the code in two.
    #[test]
    fn a_docs_code_block_is_one_fence_without_its_marker() {
        let mono = json!({"weightedFontFamily": {"fontFamily": "Roboto Mono"}});
        let md = render(json!([
            para(json!([
                run("\u{e907}", json!({})),
                run("def engage():\n", mono.clone())
            ])),
            para(json!([run("\n", json!({}))])),
            para(json!([run("    return warp(9)\n", mono)])),
            para(json!([run("\u{e907}\n", json!({}))])),
            styled_para("NORMAL_TEXT", "After.\n"),
        ]));
        assert_eq!(
            md,
            "```\ndef engage():\n\n    return warp(9)\n```\n\nAfter."
        );
    }

    #[test]
    fn a_person_chip_is_a_chip_link_and_a_rich_link_a_link() {
        let md = render(json!([para(json!([
            {"person": {"personProperties": {"name": "Will Riker", "email": "riker@enterprise.test"}}},
            run(" read ", json!({})),
            {"richLink": {"richLinkProperties": {"title": "Away team roster",
                "uri": "https://docs.google.com/document/d/1Roster/edit"}}},
            run(" on ", json!({})),
            {"dateElement": {"dateElementProperties": {"displayText": "Oct 21, 2364"}}},
        ]))]));
        assert_eq!(
            md,
            "[Will Riker](mailto:riker@enterprise.test \"Will Riker <riker@enterprise.test>\") \
             read [Away team roster](https://docs.google.com/document/d/1Roster/edit) on Oct 21, 2364"
        );
    }

    #[test]
    fn a_suggestion_shows_as_inserted_or_deleted_text() {
        let md = render(json!([para(json!([
            {"textRun": {"content": "Set course for ", "textStyle": {}}},
            {"textRun": {"content": "Risa", "textStyle": {}, "suggestedDeletionIds": ["suggest.a"]}},
            {"textRun": {"content": "Vulcan", "textStyle": {}, "suggestedInsertionIds": ["suggest.b"]}},
            {"textRun": {"content": "\n", "textStyle": {}}},
        ]))]));
        assert_eq!(md, "Set course for <del>Risa</del><ins>Vulcan</ins>");
    }

    #[test]
    fn a_table_is_a_markdown_table_with_its_cells_on_one_line() {
        let cell = |text: &str| json!({"content": [styled_para("NORMAL_TEXT", text)]});
        let md = render(json!([{"table": {"rows": 2, "columns": 2, "tableRows": [
            {"tableCells": [cell("Officer\n"), cell("Post\n")]},
            {"tableCells": [cell("Data\n"), {"content": [
                styled_para("NORMAL_TEXT", "Ops\n"), styled_para("NORMAL_TEXT", "a | b\n")]}]},
        ]}}]));
        assert_eq!(
            md,
            "| Officer | Post |\n| --- | --- |\n| Data | Ops<br>a \\| b |"
        );
    }

    #[test]
    fn an_image_is_the_file_its_bytes_were_written_to() {
        let mut d = doc(json!([para(json!([
            {"inlineObjectElement": {"inlineObjectId": "kix.enterprise"}},
            run("\n", json!({})),
        ]))]));
        d["tabs"][0]["documentTab"]["inlineObjects"] = json!({"kix.enterprise": {
            "inlineObjectProperties": {"embeddedObject": {"title": "NCC-1701-D",
                "imageProperties": {}}}}});
        let pointer = "/tabs/0/documentTab/inlineObjects/kix.enterprise/inlineObjectProperties/\
                       embeddedObject/imageProperties/contentUri";
        let images = HashMap::from([(pointer.to_string(), "blobs/0a1b.png".to_string())]);
        let body = convert(&d, &images);
        assert_eq!(markdown(&body.blocks), "![NCC-1701-D](blobs/0a1b.png)");
        let body = convert(&d, &HashMap::new());
        assert_eq!(
            markdown(&body.blocks),
            "*(image not downloaded: NCC-1701-D)*"
        );
        let missing: Vec<&str> = body
            .images_missing
            .iter()
            .map(|m| m.pointer.as_str())
            .collect();
        assert_eq!(missing, [pointer]);
    }

    #[test]
    fn footnotes_follow_their_tab() {
        let mut d = doc(json!([para(json!([
            run("Warp nine", json!({})),
            {"footnoteReference": {"footnoteId": "kix.fn1", "footnoteNumber": "1"}},
            run("\n", json!({})),
        ]))]));
        d["tabs"][0]["documentTab"]["footnotes"] = json!({"kix.fn1": {"content": [
            styled_para("NORMAL_TEXT", "Briefly.\n")]}});
        assert_eq!(
            markdown(&convert(&d, &HashMap::new()).blocks),
            "Warp nine<sup>1</sup>\n\n<sup>1</sup> Briefly."
        );
    }

    #[test]
    fn several_tabs_each_get_a_heading() {
        let d = json!({"tabs": [
            {"tabProperties": {"title": "Log"}, "documentTab": {"body": {"content": [
                styled_para("NORMAL_TEXT", "One.\n")]}}},
            {"tabProperties": {"title": "Notes"}, "documentTab": {"body": {"content": [
                styled_para("NORMAL_TEXT", "Two.\n")]}},
             "childTabs": [{"tabProperties": {"title": "Aside"}, "documentTab": {"body": {"content": [
                styled_para("NORMAL_TEXT", "Three.\n")]}}}]},
        ]});
        assert_eq!(
            markdown(&convert(&d, &HashMap::new()).blocks),
            "# Log\n\nOne.\n\n# Notes\n\nTwo.\n\n# Aside\n\nThree."
        );
    }

    /// Something the renderer does not know is shown, not dropped, and
    /// reported where it was.
    #[test]
    fn an_unknown_element_is_kept_as_json_and_reported() {
        let body = convert(
            &doc(json!([
                para(json!([run("Before ", json!({})), {"holodeckProgram": {"name": "Dixon Hill"}}])),
                {"startIndex": 9, "subspaceField": {"strength": 9}},
            ])),
            &HashMap::new(),
        );
        let md = markdown(&body.blocks);
        assert!(
            md.starts_with("Before `unsupported: holodeckProgram`\n\n<details"),
            "{md}"
        );
        assert!(md.contains("\"name\": \"Dixon Hill\""), "{md}");
        assert!(md.contains("\"strength\": 9"), "{md}");
        let found: Vec<(&str, &str)> = body
            .unsupported
            .iter()
            .map(|u| (u.key.as_str(), u.pointer.as_str()))
            .collect();
        assert_eq!(
            found,
            vec![
                (
                    "holodeckProgram",
                    "/tabs/0/documentTab/body/content/0/paragraph/elements/1"
                ),
                ("subspaceField", "/tabs/0/documentTab/body/content/1"),
            ]
        );
    }

    #[test]
    fn text_in_markup_reads_as_typed() {
        let md = render(json!([
            styled_para("NORMAL_TEXT", "<script>x</script> & co\n"),
            styled_para("NORMAL_TEXT", "# not a heading\n"),
            styled_para("HEADING_1", "[a](https://e.test)\n"),
        ]));
        assert_eq!(
            md,
            "&lt;script&gt;x&lt;/script&gt; &amp; co\n\n\\# not a heading\n\n# \\[a\\](https://e.test)"
        );
    }

    #[test]
    fn a_soft_line_break_is_a_line_break() {
        let md = render(json!([styled_para("NORMAL_TEXT", "Picard\u{b}Riker\n")]));
        assert_eq!(md, "Picard<br>\nRiker");
    }
}
