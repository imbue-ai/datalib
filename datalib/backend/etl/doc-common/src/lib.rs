//! The one document model a source of documents renders into (a Google
//! Doc or Sheet, a Notion page), and what it says as a page's blocks
//! ([`drawn`]). Its blocks follow pandoc's (pandoc-types, BSD-3-Clause,
//! Copyright (C) 2006-2023 John MacFarlane); its text is runs with
//! marks. README.md says why.

use datalib_etl_render::blocks::{self as page, Inline as PageInline};
use datalib_handle::Handle;

pub mod in_folders;
pub mod in_place;
pub mod outline;
pub mod record_page;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Heading {
        level: u8,
        content: Vec<Inline>,
        /// Upstream's own id for it within the document, where the source
        /// keys its headings by one (a Doc's `headingId`).
        id: Option<String>,
    },
    Para(Vec<Inline>),
    /// Each item is the blocks inside it; a list nested in an item is one
    /// of them.
    List {
        ordered: bool,
        items: Vec<Vec<Block>>,
    },
    CodeBlock {
        lang: String,
        text: String,
    },
    Quote(Vec<Block>),
    Table(Table),
    Rule,
    /// A toggle: its summary line, and what opens under it.
    Details {
        summary: Vec<Inline>,
        blocks: Vec<Block>,
    },
    /// What a page has and a document does not (the JSON of something the
    /// source could not read); none of the document's own text.
    Page(page::Block),
}

/// A cell is the blocks inside it, written on one line.
pub type Cell = Vec<Block>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    pub header: Option<Vec<Cell>>,
    pub rows: Vec<Vec<Cell>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inline {
    /// A `\n` in the text is a line break.
    Text(String, Marks),
    /// A person, drawn as a chip.
    Person { name: String, handle: Handle },
    /// `src` is where the bytes are, `None` when they were not downloaded.
    Image { alt: String, src: Option<String> },
    /// A footnote's number where it is cited.
    NoteRef(String),
    /// A day or an instant as the source wrote it, drawn as `<time>`.
    Time(String),
    /// A task item's box, ticked or not, first in its item.
    Check(bool),
    /// What a page has and a document does not (a video's player).
    Page(PageInline),
}

/// How a run of text is set, as far as a page can show it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Marks {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
    pub sup: bool,
    pub sub: bool,
    pub link: Option<String>,
    /// Suggested for adding, or for removal.
    pub inserted: bool,
    pub deleted: bool,
}

impl Inline {
    pub fn plain(s: &str) -> Self {
        Inline::Text(s.to_string(), Marks::default())
    }
}

impl Block {
    /// What it says, as a reader would quote it: no markup, a
    /// paragraph's whitespace squashed to single spaces.
    pub fn text(&self) -> String {
        match self {
            Block::Heading { content, .. } | Block::Para(content) => inlines_text(content),
            Block::List { items, .. } => texts(items.iter().flatten()),
            Block::CodeBlock { text, .. } => text.replace('\n', " "),
            Block::Quote(blocks) => texts(blocks.iter()),
            Block::Table(t) => texts(t.header.iter().chain(&t.rows).flatten().flatten()),
            Block::Rule => String::new(),
            Block::Details { summary, blocks } => [inlines_text(summary), texts(blocks.iter())]
                .into_iter()
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>()
                .join(" "),
            Block::Page(_) => String::new(),
        }
    }

    /// A paragraph or heading that would show nothing.
    pub fn is_empty(&self) -> bool {
        match self {
            Block::Heading { content, .. } | Block::Para(content) => {
                let blank = |run: &Inline| matches!(run, Inline::Text(s, _) if s.trim().is_empty());
                content.iter().all(blank)
            }
            _ => false,
        }
    }
}

fn texts<'b>(blocks: impl Iterator<Item = &'b Block>) -> String {
    blocks
        .map(Block::text)
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The document as a page's blocks.
pub fn drawn(blocks: &[Block]) -> Vec<page::Block> {
    blocks.iter().filter(|b| !b.is_empty()).map(block).collect()
}

fn block(b: &Block) -> page::Block {
    match b {
        Block::Heading { level, content, .. } => {
            page::Block::Heading((*level).clamp(1, 6), runs(content))
        }
        Block::Para(content) => page::Block::Para(runs(content)),
        Block::List { ordered, items } => page::Block::List {
            start: ordered.then_some(1),
            items: items.iter().map(|item| drawn(item)).collect(),
        },
        Block::CodeBlock { lang, text } => page::Block::Code {
            lang: lang.clone(),
            text: text.clone(),
        },
        Block::Quote(blocks) => page::Block::Quote(drawn(blocks)),
        Block::Table(t) => {
            let header = t.header.clone().unwrap_or_default();
            let rows = std::iter::once(&header).chain(&t.rows);
            page::Block::Table(rows.map(|r| r.iter().map(|c| cell(c)).collect()).collect())
        }
        Block::Rule => page::Block::Rule,
        Block::Details { summary, blocks } => page::fold(runs(summary), drawn(blocks)),
        Block::Page(b) => b.clone(),
    }
}

/// A cell's blocks on one line, a break between two, a list's items each
/// after a `•`.
fn cell(blocks: &[Block]) -> Vec<PageInline> {
    let parts = blocks.iter().flat_map(|b| match b {
        Block::Para(content) | Block::Heading { content, .. } => vec![runs(content)],
        Block::List { items, .. } => {
            let item = |i: &Vec<Block>| [vec![page::text("• ")], cell(i)].concat();
            items.iter().map(item).collect()
        }
        other => vec![vec![page::text(page::words(&[block(other)]).text)]],
    });
    page::joined(parts.filter(|p| !p.is_empty()), PageInline::Break)
}

/// Neighbouring text set alike is one run, so a word a source split in
/// two is not `**a****b**`, and the line ends where its text does.
fn runs(content: &[Inline]) -> Vec<PageInline> {
    let mut merged: Vec<Inline> = Vec::new();
    for run in content {
        match (merged.last_mut(), run) {
            (Some(Inline::Text(prev, a)), Inline::Text(s, b)) if a == b => prev.push_str(s),
            _ => merged.push(run.clone()),
        }
    }
    while let Some(Inline::Text(s, _)) = merged.last_mut() {
        s.truncate(s.trim_end().len());
        if !s.is_empty() {
            break;
        }
        merged.pop();
    }
    merged.into_iter().flat_map(run).collect()
}

fn run(run: Inline) -> Vec<PageInline> {
    vec![match run {
        Inline::Text(s, marks) => {
            let lines = s.split('\n').map(|line| styled(line, &marks));
            return page::joined(lines, PageInline::Break);
        }
        Inline::Person { name, handle } => page::chip(&name, &handle),
        Inline::Image { alt, src } => match src {
            Some(src) => PageInline::Image { alt, src },
            None => page::em(format!("(image not downloaded: {alt})")),
        },
        Inline::NoteRef(n) => page::tagged("sup", vec![page::text(n)]),
        Inline::Time(s) => PageInline::Time(s),
        Inline::Check(done) => page::text(if done { "☑" } else { "☐" }),
        Inline::Page(i) => i,
    }]
}

/// One line of a run with its marks: the whitespace at either end stays
/// outside them, since markdown does not close a mark after a space.
fn styled(s: &str, marks: &Marks) -> Vec<PageInline> {
    let core = s.trim();
    if core.is_empty() {
        return Vec::from_iter((!s.is_empty()).then(|| page::text(s)));
    }
    let mut out = match marks.code {
        true => PageInline::Code(core.to_string()),
        false => page::text(core),
    };
    if marks.strike {
        out = page::tagged("s", vec![out]);
    }
    if marks.italic {
        out = PageInline::Em(vec![out]);
    }
    if marks.bold {
        out = PageInline::Strong(vec![out]);
    }
    if marks.sup || marks.sub {
        out = page::tagged(if marks.sup { "sup" } else { "sub" }, vec![out]);
    }
    if let Some(url) = &marks.link {
        out = page::link(url, vec![out]);
    }
    if marks.deleted || marks.inserted {
        out = page::tagged(if marks.deleted { "del" } else { "ins" }, vec![out]);
    }
    let lead = &s[..s.len() - s.trim_start().len()];
    let trail = &s[s.trim_end().len()..];
    let space = |s: &str| (!s.is_empty()).then(|| page::text(s));
    space(lead)
        .into_iter()
        .chain([out])
        .chain(space(trail))
        .collect()
}

fn inlines_text(content: &[Inline]) -> String {
    let mut text = String::new();
    for run in content {
        match run {
            Inline::Text(s, _) => text.push_str(s),
            Inline::Person { name, .. } => text.push_str(name),
            Inline::Time(s) => text.push_str(s),
            Inline::Image { .. } | Inline::NoteRef(_) | Inline::Check(_) | Inline::Page(_) => {}
        }
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn md(blocks: &[Block]) -> String {
        let md = datalib_etl_render::blocks::draw(&drawn(blocks));
        md.trim_end().to_string()
    }

    fn para(s: &str) -> Block {
        Block::Para(vec![Inline::plain(s)])
    }

    fn marked(s: &str, marks: Marks) -> Inline {
        Inline::Text(s.to_string(), marks)
    }

    #[test]
    fn marks_nest_in_one_order_and_runs_set_alike_merge() {
        let bold = Marks {
            bold: true,
            ..Marks::default()
        };
        let md = md(&[Block::Para(vec![
            Inline::plain("Engage "),
            marked("ma", bold.clone()),
            marked("ke it so ", bold),
            marked(
                "now",
                Marks {
                    italic: true,
                    strike: true,
                    link: Some("https://example.test/a b".into()),
                    inserted: true,
                    ..Marks::default()
                },
            ),
        ])]);
        assert_eq!(
            md,
            "Engage **make it so** <ins>[*<s>now</s>*](<https://example.test/a b>)</ins>"
        );
    }

    #[test]
    fn a_line_break_is_br_and_its_text_a_space() {
        let b = Block::Para(vec![marked(
            "Riker\nWorf",
            Marks {
                bold: true,
                ..Marks::default()
            },
        )]);
        assert_eq!(md(std::slice::from_ref(&b)), "**Riker**<br>**Worf**");
        assert_eq!(b.text(), "Riker Worf");
    }

    #[test]
    fn a_nested_list_sits_four_spaces_in_and_stays_tight() {
        let md = md(&[Block::List {
            ordered: false,
            items: vec![
                vec![
                    para("Worf"),
                    Block::List {
                        ordered: true,
                        items: vec![vec![para("Phaser\non stun")]],
                    },
                ],
                vec![
                    para("Data"),
                    Block::Details {
                        summary: Vec::new(),
                        blocks: vec![para("x")],
                    },
                ],
            ],
        }]);
        assert_eq!(
            md,
            "- Worf\n    1. Phaser<br>on stun\n- Data\n\n  <details>\n\n  <summary></summary>\n\n  x\n\n  </details>"
        );
    }

    #[test]
    fn a_table_has_its_first_row_for_header_and_each_cell_on_one_line() {
        let t = Block::Table(Table {
            header: Some(vec![vec![para("Officer")], vec![para("Post")]]),
            rows: vec![vec![
                vec![para("Data")],
                vec![
                    para("Ops"),
                    Block::List {
                        ordered: true,
                        items: vec![vec![para("a | b")]],
                    },
                ],
                vec![para("extra")],
            ]],
        });
        assert_eq!(
            md(std::slice::from_ref(&t)),
            "| Officer | Post | |\n| --- | --- | --- |\n| Data | Ops<br>• a \\| b | extra |"
        );
        assert_eq!(t.text(), "Officer Post Data Ops a | b extra");
    }

    #[test]
    fn a_table_with_no_header_gets_an_empty_one() {
        let t = Block::Table(Table {
            header: None,
            rows: vec![vec![vec![para("Tea")], vec![para("Earl Grey")]]],
        });
        assert_eq!(
            md(std::slice::from_ref(&t)),
            "| | |\n| --- | --- |\n| Tea | Earl Grey |"
        );
    }

    #[test]
    fn a_heading_a_quote_code_and_a_rule() {
        let md = md(&[
            Block::Heading {
                level: 2,
                content: vec![Inline::plain("Away\nteam")],
                id: None,
            },
            Block::Quote(vec![para("Make it so."), para("Engage.")]),
            Block::CodeBlock {
                lang: String::new(),
                text: "warp(9)".into(),
            },
            Block::Rule,
        ]);
        assert_eq!(
            md,
            "## Away<br>team\n\n> Make it so.\n>\n> Engage.\n\n```\nwarp(9)\n```\n\n---"
        );
    }

    #[test]
    fn a_person_an_image_and_a_footnote() {
        let b = Block::Para(vec![
            Inline::Person {
                name: "William Riker".into(),
                handle: Handle::email("riker@enterprise.test").unwrap(),
            },
            Inline::NoteRef("1".into()),
            Inline::plain(" "),
            Inline::Image {
                alt: "Enterprise".into(),
                src: Some("/data/x/blob/abc".into()),
            },
            Inline::Image {
                alt: "Saucer".into(),
                src: None,
            },
        ]);
        let md = md(std::slice::from_ref(&b));
        assert!(
            md.starts_with("[William Riker](mailto:riker@enterprise.test"),
            "{md}"
        );
        assert!(
            md.ends_with(
                "<sup>1</sup> ![Enterprise](/data/x/blob/abc)*(image not downloaded: Saucer)*"
            ),
            "{md}"
        );
        assert_eq!(b.text(), "William Riker");
    }

    /// A `<summary>` is HTML, which markdown does not check, so a link
    /// there is drawn only to a web or mail address or a `datalib:` name.
    #[test]
    fn a_toggle_is_a_details_element_its_summary_written_as_html() {
        let link = |s: &str, url: &str| {
            marked(
                s,
                Marks {
                    link: Some(url.into()),
                    ..Marks::default()
                },
            )
        };
        let b = Block::Details {
            summary: vec![
                Inline::Time("2369-04-15".into()),
                Inline::plain(" "),
                marked(
                    "Stardate",
                    Marks {
                        bold: true,
                        ..Marks::default()
                    },
                ),
                Inline::plain(" <log> "),
                link("Bridge", "https://example.test/bridge"),
                Inline::plain(" "),
                link("Engage", "javascript:alert(1)"),
            ],
            blocks: vec![Block::List {
                ordered: false,
                items: vec![vec![para("Docked")]],
            }],
        };
        let md = md(std::slice::from_ref(&b));
        assert!(
            md.starts_with("<details>\n\n<summary><time datetime=\"2369-04-15\">"),
            "{md}"
        );
        assert!(
            md.ends_with(
                "</time> <strong>Stardate</strong> &lt;log&gt; \
                 <a href=\"https://example.test/bridge\">Bridge</a> Engage</summary>\n\n\
                 - Docked\n\n</details>"
            ),
            "{md}"
        );
        assert_eq!(b.text(), "2369-04-15 Stardate <log> Bridge Engage Docked");
    }

    #[test]
    fn code_keeps_its_bold_a_task_has_its_box_and_raw_html_passes() {
        let md = md(&[Block::List {
            ordered: false,
            items: vec![vec![Block::Para(vec![
                Inline::Check(true),
                Inline::plain(" "),
                marked(
                    "warp.db",
                    Marks {
                        bold: true,
                        code: true,
                        ..Marks::default()
                    },
                ),
                Inline::plain(" "),
                Inline::Page(PageInline::Element {
                    tag: "video".into(),
                    attrs: page::attrs(&[("controls", ""), ("src", "/v")]),
                    text: Vec::new(),
                }),
            ])]],
        }]);
        assert_eq!(md, "- ☑ **`warp.db`** <video controls src=\"/v\"></video>");
    }

    #[test]
    fn a_line_break_in_a_cell_is_one_br() {
        let t = Block::Table(Table {
            header: None,
            rows: vec![vec![vec![para("Picard\nRiker")]]],
        });
        assert_eq!(
            md(std::slice::from_ref(&t)),
            "| |\n| --- |\n| Picard<br>Riker |"
        );
    }

    #[test]
    fn a_paragraph_of_spaces_is_empty_and_an_image_is_not() {
        assert!(para("  ").is_empty());
        assert!(!Block::Para(vec![Inline::Image {
            alt: String::new(),
            src: None
        }])
        .is_empty());
    }
}
