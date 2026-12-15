//! The one document model a source of documents renders into (a Google
//! Doc or Sheet, a Notion page), and the one writer that turns it into the markdown a
//! render store keeps and the plain text search reads. Its blocks follow
//! pandoc's (pandoc-types, BSD-3-Clause, Copyright (C) 2006-2023 John
//! MacFarlane); its text is runs with marks. README.md says why.

use datalib_etl_render::html::{
    escape_attr, escape_md_inline, escape_text, md_code_block, md_code_span, md_link_dest,
    md_quote, safe_url,
};
use datalib_etl_render::message::{chip_link, stamp_text_html};
use datalib_handle::Handle;

pub mod outline;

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
    /// Markdown the source made itself (the JSON of something it could
    /// not read), with the text search reads of it.
    Raw {
        md: String,
        text: String,
    },
}

/// A cell is the blocks inside it, written on one line.
pub type Cell = Vec<Block>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    /// `None` for a table with no header row: a markdown table must have
    /// one, so it is written empty.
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
    /// HTML the source made itself (a video's player), with the text
    /// search reads of it.
    Raw { md: String, text: String },
}

/// How a run of text is set, as far as markdown can say it.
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

/// The blocks as one markdown body, a blank line between two.
pub fn markdown(blocks: &[Block]) -> String {
    blocks
        .iter()
        .map(Block::markdown)
        .collect::<Vec<_>>()
        .join("\n\n")
}

impl Block {
    pub fn markdown(&self) -> String {
        match self {
            Block::Heading { level, content, .. } => format!(
                "{} {}",
                "#".repeat(usize::from(*level).clamp(1, 6)),
                inlines_md(content).replace('\n', " ")
            ),
            Block::Para(content) => inlines_md(content),
            Block::List { ordered, items } => list_md(*ordered, items),
            Block::CodeBlock { lang, text } => md_code_block(lang, text),
            Block::Quote(blocks) => md_quote(&markdown(blocks)),
            Block::Table(t) => table_md(t),
            Block::Rule => "---".to_string(),
            Block::Details { summary, blocks } => {
                let mut md = format!("<details>\n\n<summary>{}</summary>", inlines_html(summary));
                if !blocks.is_empty() {
                    md.push_str("\n\n");
                    md.push_str(&markdown(blocks));
                }
                md.push_str("\n\n</details>");
                md
            }
            Block::Raw { md, .. } => md.clone(),
        }
    }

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
            Block::Raw { text, .. } => text.clone(),
        }
    }

    /// A paragraph or heading that would show nothing.
    pub fn is_empty(&self) -> bool {
        match self {
            Block::Heading { content, .. } | Block::Para(content) => {
                inlines_md(content).trim().is_empty()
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

/// Each item after its marker, the lines after its first hung under it;
/// a list nested right under the item's first line four spaces in, kept
/// tight to it.
fn list_md(ordered: bool, items: &[Vec<Block>]) -> String {
    let marker = if ordered { "1." } else { "-" };
    let hang = " ".repeat(marker.len() + 1);
    let nested = "    ";
    items
        .iter()
        .map(|item| {
            let mut out = String::new();
            for (k, b) in item.iter().enumerate() {
                let md = b.markdown();
                if k == 0 {
                    out.push_str(&indent(&md, &format!("{marker} "), &hang));
                } else if k == 1 && matches!(b, Block::List { .. }) {
                    out.push('\n');
                    out.push_str(&indent(&md, nested, nested));
                } else {
                    out.push_str("\n\n");
                    out.push_str(&indent(&md, &hang, &hang));
                }
            }
            out
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `first` before the first line, `rest` before every later one that is
/// not empty.
fn indent(md: &str, first: &str, rest: &str) -> String {
    md.split('\n')
        .enumerate()
        .map(|(i, line)| match (i, line.is_empty()) {
            (0, _) => format!("{first}{line}"),
            (_, true) => String::new(),
            _ => format!("{rest}{line}"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn table_md(t: &Table) -> String {
    let cells = |row: &[Cell]| row.iter().map(|c| cell_md(c)).collect::<Vec<String>>();
    let header = t.header.as_deref().map(cells).unwrap_or_default();
    let rows: Vec<Vec<String>> = t.rows.iter().map(|r| cells(r)).collect();
    let width = rows
        .iter()
        .chain([&header])
        .map(Vec::len)
        .max()
        .unwrap_or(0);
    if width == 0 {
        return String::new();
    }
    let line = |cells: &[String]| {
        let mut s = String::from("|");
        for i in 0..width {
            s.push(' ');
            s.push_str(cells.get(i).map(String::as_str).unwrap_or(""));
            s.push_str(" |");
        }
        s
    };
    let mut md = line(&header);
    md.push_str(&format!("\n|{}", " --- |".repeat(width)));
    for row in &rows {
        md.push('\n');
        md.push_str(&line(row));
    }
    md
}

/// A cell's blocks on one line: joined by `<br>`, a list's items each
/// after a `•`.
fn cell_md(cell: &[Block]) -> String {
    let mut parts: Vec<String> = Vec::new();
    for b in cell {
        match b {
            Block::Para(content) => parts.push(inlines_md(content).trim().to_string()),
            Block::List { items, .. } => {
                for item in items {
                    parts.push(format!("• {}", markdown(item).trim()));
                }
            }
            _ => parts.push(b.markdown()),
        }
    }
    parts
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("<br>")
        .replace("<br>\n", "<br>")
        .replace("\n\n", "<br>")
        .replace('\n', " ")
}

/// The runs as one line of markdown. Neighbouring text set alike is
/// merged first, so a word a source split in two is not `**a****b**`.
fn inlines_md(content: &[Inline]) -> String {
    let mut md = String::new();
    for run in merged(content) {
        match run {
            Inline::Text(s, marks) => md.push_str(&styled(&s, &marks)),
            Inline::Person { name, handle } => md.push_str(&chip_link(&name, &handle)),
            Inline::Image {
                alt,
                src: Some(src),
            } => md.push_str(&format!(
                "![{}]({})",
                escape_md_inline(&alt),
                md_link_dest(&src)
            )),
            Inline::Image { alt, src: None } => md.push_str(&format!(
                "*(image not downloaded: {})*",
                escape_md_inline(&alt)
            )),
            Inline::NoteRef(n) => md.push_str(&format!("<sup>{}</sup>", escape_md_inline(&n))),
            Inline::Time(s) => md.push_str(&stamp_text_html(&s)),
            Inline::Check(done) => md.push_str(if done { "[x]" } else { "[ ]" }),
            Inline::Raw { md: raw, .. } => md.push_str(&raw),
        }
    }
    md.trim_end().to_string()
}

/// The runs as HTML, for a line markdown does not read: a toggle's
/// `<summary>`. A link is drawn only to a web or mail address or a
/// `datalib:` name, since nothing checks HTML's `href` after this; a
/// person is their name after `@`.
fn inlines_html(content: &[Inline]) -> String {
    let mut html = String::new();
    for run in merged(content) {
        match run {
            Inline::Text(s, marks) => html.push_str(
                &s.split('\n')
                    .map(|line| styled_html(line, &marks))
                    .collect::<Vec<_>>()
                    .join("<br>"),
            ),
            Inline::Person { name, .. } => html.push_str(&format!("@{}", escape_text(&name))),
            Inline::Image { alt, .. } => html.push_str(&escape_text(&alt)),
            Inline::NoteRef(n) => html.push_str(&format!("<sup>{}</sup>", escape_text(&n))),
            Inline::Time(s) => html.push_str(&stamp_text_html(&s)),
            Inline::Check(done) => html.push_str(if done { "[x]" } else { "[ ]" }),
            Inline::Raw { md, .. } => html.push_str(&md),
        }
    }
    html.trim().to_string()
}

fn styled_html(s: &str, marks: &Marks) -> String {
    let core = s.trim();
    if core.is_empty() {
        return s.to_string();
    }
    let lead = &s[..s.len() - s.trim_start().len()];
    let trail = &s[s.trim_end().len()..];
    let mut out = escape_text(core);
    for (on, tag) in [
        (marks.code, "code"),
        (marks.strike, "s"),
        (marks.italic, "em"),
        (marks.bold, "strong"),
        (marks.sup, "sup"),
        (marks.sub && !marks.sup, "sub"),
    ] {
        if on {
            out = format!("<{tag}>{out}</{tag}>");
        }
    }
    if let Some(url) = marks.link.as_deref().filter(|u| html_href(u)) {
        out = format!("<a href=\"{}\">{out}</a>", escape_attr(url));
    }
    if marks.deleted {
        out = format!("<del>{out}</del>");
    } else if marks.inserted {
        out = format!("<ins>{out}</ins>");
    }
    format!("{lead}{out}{trail}")
}

fn html_href(url: &str) -> bool {
    safe_url(url).is_some() || datalib_uri::Name::parse(url).is_some()
}

fn inlines_text(content: &[Inline]) -> String {
    let mut text = String::new();
    for run in content {
        match run {
            Inline::Text(s, _) => text.push_str(s),
            Inline::Person { name, .. } => text.push_str(name),
            Inline::Time(s) => text.push_str(s),
            Inline::Raw { text: t, .. } => text.push_str(t),
            Inline::Image { .. } | Inline::NoteRef(_) | Inline::Check(_) => {}
        }
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn merged(content: &[Inline]) -> Vec<Inline> {
    let mut out: Vec<Inline> = Vec::new();
    for run in content {
        match (out.last_mut(), run) {
            (Some(Inline::Text(prev, a)), Inline::Text(s, b)) if a == b => prev.push_str(s),
            _ => out.push(run.clone()),
        }
    }
    out
}

/// One run with its marks, each line on its own: whitespace at either end
/// stays outside the markers, which markdown does not close across.
fn styled(s: &str, marks: &Marks) -> String {
    let lines: Vec<String> = s.split('\n').map(|line| styled_line(line, marks)).collect();
    lines.join("<br>\n")
}

fn styled_line(s: &str, marks: &Marks) -> String {
    let core = s.trim();
    if core.is_empty() {
        return s.to_string();
    }
    let lead = &s[..s.len() - s.trim_start().len()];
    let trail = &s[s.trim_end().len()..];
    let mut out = if marks.code {
        md_code_span(core)
    } else {
        escape_md_inline(core)
    };
    for (on, marker) in [
        (marks.strike, "~~"),
        (marks.italic, "*"),
        (marks.bold, "**"),
    ] {
        if on {
            out = format!("{marker}{out}{marker}");
        }
    }
    if marks.sup {
        out = format!("<sup>{out}</sup>");
    } else if marks.sub {
        out = format!("<sub>{out}</sub>");
    }
    if let Some(url) = &marks.link {
        out = format!("[{out}]({})", md_link_dest(url));
    }
    if marks.deleted {
        out = format!("<del>{out}</del>");
    } else if marks.inserted {
        out = format!("<ins>{out}</ins>");
    }
    format!("{lead}{out}{trail}")
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let md = markdown(&[Block::Para(vec![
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
            "Engage **make it so** <ins>[*~~now~~*](<https://example.test/a b>)</ins>"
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
        assert_eq!(b.markdown(), "**Riker**<br>\n**Worf**");
        assert_eq!(b.text(), "Riker Worf");
    }

    #[test]
    fn a_nested_list_sits_four_spaces_in_and_stays_tight() {
        let md = markdown(&[Block::List {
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
                    Block::Raw {
                        md: "<details>\n\nx\n</details>".into(),
                        text: String::new(),
                    },
                ],
            ],
        }]);
        assert_eq!(
            md,
            "- Worf\n    1. Phaser<br>\n       on stun\n- Data\n\n  <details>\n\n  x\n  </details>"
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
            t.markdown(),
            "| Officer | Post |  |\n| --- | --- | --- |\n| Data | Ops<br>• a \\| b | extra |"
        );
        assert_eq!(t.text(), "Officer Post Data Ops a | b extra");
    }

    #[test]
    fn a_table_with_no_header_gets_an_empty_one() {
        let t = Block::Table(Table {
            header: None,
            rows: vec![vec![vec![para("Tea")], vec![para("Earl Grey")]]],
        });
        assert_eq!(t.markdown(), "|  |  |\n| --- | --- |\n| Tea | Earl Grey |");
    }

    #[test]
    fn a_heading_a_quote_code_and_a_rule() {
        let md = markdown(&[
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
            "## Away<br> team\n\n> Make it so.\n>\n> Engage.\n\n```\nwarp(9)\n```\n\n---"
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
        let md = b.markdown();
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
        let md = b.markdown();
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
        let md = markdown(&[Block::List {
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
                Inline::Raw {
                    md: "<video controls src=\"/v\"></video>".into(),
                    text: String::new(),
                },
            ])]],
        }]);
        assert_eq!(
            md,
            "- [x] **`warp.db`** <video controls src=\"/v\"></video>"
        );
    }

    #[test]
    fn a_line_break_in_a_cell_is_one_br() {
        let t = Block::Table(Table {
            header: None,
            rows: vec![vec![vec![para("Picard\nRiker")]]],
        });
        assert_eq!(t.markdown(), "|  |\n| --- |\n| Picard<br>Riker |");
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
