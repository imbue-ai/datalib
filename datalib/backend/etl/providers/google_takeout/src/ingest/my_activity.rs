//! `My Activity/<product>/MyActivity.html`: what Google logged the account
//! doing in a product, an entry a row. Gemini's page has a reader of its
//! own ([`super::gemini_apps`]).
//!
//! An entry is a cell of lines ending in its date (`Searched for
//! <a>…</a>`), over a caption of labelled lines (`Products:`, `Details:`).
//! Each line is kept as its runs of text, a link with its address, beside
//! the entry's own HTML.

use anyhow::{Context, Result};
use datalib_html_entities::decode;
use serde_json::{json, Value};

use super::export_records::Record;
use super::mdl_html;
use super::per_file::{Feed, Occurrences};
use super::time;

const DIR: &str = "My Activity";
const PAGE: &str = "MyActivity.html";

pub const FEED: Feed = Feed {
    name: "my_activity",
    dir: DIR,
    reads: |rel| product_of(rel).is_some_and(|product| product != "Gemini Apps"),
    products_inside: true,
};

/// The product whose activity page `rel` is.
pub fn product_of(rel: &str) -> Option<&str> {
    let (product, file) = rel.strip_prefix(DIR)?.strip_prefix('/')?.split_once('/')?;
    (file == PAGE).then_some(product)
}

pub(super) const BODY_CELL: &str = "mdl-typography--body-1\">";
const CAPTION_CELL: &str = "mdl-typography--caption\">";

pub fn parse(rel: &str, bytes: &[u8]) -> Result<Vec<Record>> {
    let html = std::str::from_utf8(bytes).context("the page is not UTF-8")?;
    let product = product_of(rel).with_context(|| format!("{rel} is not an activity page"))?;
    let cells: Vec<&str> = mdl_html::iter_cells(html).collect();
    if cells.is_empty() {
        return Err(super::unknown_layout(rel, "holds no activity cells"));
    }
    let mut seen = Occurrences::default();
    cells
        .into_iter()
        .map(|cell| {
            let body = mdl_html::div_contents(cell, BODY_CELL)
                .ok_or_else(|| super::unknown_layout(rel, "has an entry with no text"))?;
            let (lines, when) = lines_and_date(body);
            let occurred_at = when.as_deref().and_then(time::parse_mdl_grid);
            let at = time::instant_key(occurred_at.as_deref(), when.as_deref().unwrap_or_default());
            let said: Vec<String> = lines.iter().map(|line| text_of(line)).collect();
            let natural = format!("{product}\u{1f}{at}\u{1f}{}", said.join("\n"));
            let n = seen.next(&natural);
            let caption = mdl_html::div_contents(cell, CAPTION_CELL).unwrap_or_default();
            Ok(Record {
                key: format!("{natural}:{n}"),
                occurred_at,
                payload: json!({
                    "product": product,
                    "lines": lines,
                    "whenStr": when,
                    "caption": labelled(caption),
                    "html": cell,
                }),
            })
        })
        .collect()
}

type Line = Vec<Value>;

/// An entry's lines, and its date where the last of them is one.
pub(super) fn lines_and_date(body: &str) -> (Vec<Line>, Option<String>) {
    let mut lines = lines(body);
    let when = lines
        .last()
        .map(|line| text_of(line))
        .filter(|s| mdl_html::last_timestamp_chunk(s).as_deref() == Some(s));
    if when.is_some() {
        lines.pop();
    }
    (lines, when)
}

fn lines(html: &str) -> Vec<Line> {
    html.split("<br>")
        .map(runs)
        .filter(|line| !line.is_empty())
        .collect()
}

pub fn text_of(line: &[Value]) -> String {
    line.iter()
        .filter_map(|run| run.get("text")?.as_str())
        .collect()
}

/// A line's text and links in order, its spaces squeezed and none at
/// either end.
fn runs(html: &str) -> Line {
    let mut out: Vec<(String, Option<String>)> = Vec::new();
    let mut push = |html: &str, href: Option<String>| {
        let text = squeezed(
            &without_tags(html),
            out.last().is_none_or(|(t, _)| t.ends_with(' ')),
        );
        if !text.is_empty() {
            out.push((text, href));
        }
    };
    let mut rest = html;
    while let Some((before, link)) = rest.split_once("<a ") {
        let Some((anchor, after)) = link.split_once("</a>") else {
            break;
        };
        push(before, None);
        let (tag, inside) = anchor.split_once('>').unwrap_or((anchor, ""));
        let href = tag
            .split_once("href=\"")
            .and_then(|(_, h)| h.split_once('"'))
            .map(|(h, _)| decode(h).into_owned());
        push(inside, href);
        rest = after;
    }
    push(rest, None);
    if let Some((last, _)) = out.last_mut() {
        last.truncate(last.trim_end().len());
    }
    out.retain(|(text, _)| !text.is_empty());
    out.into_iter()
        .map(|(text, href)| match href {
            Some(href) => json!({"text": text, "href": href}),
            None => json!({"text": text}),
        })
        .collect()
}

fn without_tags(html: &str) -> String {
    let mut out = String::new();
    let mut rest = html;
    while let Some((before, tag)) = rest.split_once('<') {
        out.push_str(before);
        rest = tag.split_once('>').map_or("", |(_, after)| after);
    }
    out.push_str(rest);
    decode(&out).into_owned()
}

/// Every run of whitespace as one space, and none first where
/// `after_space`.
fn squeezed(s: &str, after_space: bool) -> String {
    let mut out = String::new();
    let mut spaced = after_space;
    for c in s.chars() {
        let space = c.is_whitespace();
        if !(space && spaced) {
            out.push(if space { ' ' } else { c });
        }
        spaced = space;
    }
    out
}

/// `<b>Products:</b><br>&emsp;Drive<br>` as `{"label": "Products",
/// "lines": [["Drive"]]}`, one for each label.
fn labelled(caption: &str) -> Vec<Value> {
    caption
        .split("<b>")
        .skip(1)
        .filter_map(|part| {
            let (label, under) = part.split_once("</b>")?;
            let label = text_of(&runs(label));
            Some(json!({"label": label.trim_end_matches(':'), "lines": lines(under)}))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell(body: &str) -> String {
        format!(
            "<div class=\"outer-cell x\"><div class=\"content-cell {BODY_CELL}{body}</div>\
             <div class=\"content-cell {CAPTION_CELL}<b>Products:</b><br>&emsp;Search<br>\
             <b>Details:</b><br>&emsp;From IP 10.17.1.1<br></div></div>"
        )
    }

    fn read(body: &str) -> Record {
        let html = cell(body);
        let mut records = parse("My Activity/Search/MyActivity.html", html.as_bytes()).unwrap();
        assert_eq!(records.len(), 1);
        records.remove(0)
    }

    #[test]
    fn an_entry_is_its_lines_its_date_and_its_caption() {
        let r = read(
            "Searched for\u{a0}<a href=\"https://www.google.com/search?q=a&amp;b\">risa &amp; horga\u{2019}hn</a>\
             <br>Near Starbase 12<br>Jun 4, 2364, 11:48:37\u{202f}AM PDT<br>",
        );
        assert_eq!(
            r.payload["lines"],
            json!([
                [
                    {"text": "Searched for "},
                    {"text": "risa & horga\u{2019}hn", "href": "https://www.google.com/search?q=a&b"}
                ],
                [{"text": "Near Starbase 12"}]
            ])
        );
        assert_eq!(r.occurred_at.as_deref(), Some("2364-06-04T11:48:37-07:00"));
        assert_eq!(
            r.payload["caption"],
            json!([
                {"label": "Products", "lines": [[{"text": "Search"}]]},
                {"label": "Details", "lines": [[{"text": "From IP 10.17.1.1"}]]}
            ])
        );
    }

    /// A date in a zone the reader does not know is kept as the entry's
    /// date, so render says it could not be read; an entry that ends in
    /// other text keeps every line.
    #[test]
    fn the_last_line_is_the_date_only_where_it_is_one() {
        let r = read("Used Maps<br>Jun 4, 2364, 11:48:37 AM IST<br>");
        assert_eq!(r.occurred_at, None);
        assert_eq!(r.payload["whenStr"], "Jun 4, 2364, 11:48:37 AM IST");
        let r = read("Used Maps<br>Around Farpoint<br>");
        assert!(r.payload["whenStr"].is_null());
        assert_eq!(r.payload["lines"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn only_a_product_with_no_reader_of_its_own_is_read() {
        let reads = |rel| (FEED.reads)(rel);
        assert!(reads("My Activity/Search/MyActivity.html"));
        assert!(!reads("My Activity/Gemini Apps/MyActivity.html"));
        assert!(!reads("My Activity/Assistant/2364-01-01 log.mp3"));
        assert!(!reads("My Activity/Search/MyActivity.json"));
    }
}
