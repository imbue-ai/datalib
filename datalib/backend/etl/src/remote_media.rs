//! A document's references to media on another host: what its body loads
//! from there when it is shown. Each is an edge of its source's blob
//! store, `<source>_remote_media`, keyed by its URL, and a page names it by
//! that key (`datalib/backend/blob_store/README.md` §"Keys"). One reader,
//! so what a download lists ([`urls`], [`list`]) and what a render points
//! at its key ([`rewrite`]) are the same references:
//!
//! - in HTML, an element's `src`, each candidate of its `srcset`, a
//!   `poster`, a `background`, and a `url(…)` in its `style`;
//! - in markdown, the HTML it holds, and an image's destination,
//!   `![alt](url)`, but nothing inside a code block or span.
//!
//! A link (`<a href>`, `[text](url)`) loads nothing and is not one.

use std::collections::{BTreeMap, HashSet};
use std::ops::Range;
use std::sync::LazyLock;

use anyhow::{Context, Result};
use datalib_sql::{sql_id, Sql};
use futures::TryStreamExt;
use regex::Regex;
use sqlx::{Sqlite, SqliteConnection, Transaction};

use crate::blob_cas::CasEdgeRow;

static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[A-Za-z][^>]*>").unwrap());
static ATTR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\s(src|srcset|poster|background|style)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>"']+))"#,
    )
    .unwrap()
});
static CSS_URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)url\(\s*(?:&quot;|&#39;|"|')?([^"'()\s&]+)"#).unwrap());
/// A fenced code block, and an inline code span: markdown in either is
/// shown as text, so nothing in it loads.
static CODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?ms)^ {0,3}(?:```.*?^ {0,3}```|~~~.*?^ {0,3}~~~)|`[^`\n]+`").unwrap()
});
static MD_IMAGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"!\[(?:[^\]\\\n]|\\.)*\]\(\s*(?:<([^<>\n]*)>|([^\s()<>]+))").unwrap()
});

/// A reference as it is fetched: absolute, `http` or `https`, its
/// character references decoded and its fragment, which no request
/// sends, gone. A protocol-relative one is `https`, as a page reads it,
/// and a path from the root is under the text's `base`, if it has one.
/// `None` for anything that loads nothing remote.
fn absolute(raw: &str, kind: Text) -> Option<String> {
    let decoded = datalib_html_entities::decode(raw.trim());
    let value = decoded.split('#').next().unwrap_or("");
    let lower = value.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        Some(value.to_string())
    } else if value.starts_with("//") {
        Some(format!("https:{value}"))
    } else {
        match kind {
            Text::MarkdownUnder(base) if value.starts_with('/') => {
                Some(format!("{}{value}", base.trim_end_matches('/')))
            }
            _ => None,
        }
    }
}

/// Each URL an attribute's `value` names, with its byte range in `value`:
/// the value, a `srcset`'s candidates, or a style's `url(…)`s.
fn candidates<'v>(name: &str, value: &'v str) -> Vec<(usize, &'v str)> {
    if name.eq_ignore_ascii_case("style") {
        return CSS_URL
            .captures_iter(value)
            .filter_map(|c| c.get(1))
            .map(|m| (m.start(), m.as_str()))
            .collect();
    }
    if !name.eq_ignore_ascii_case("srcset") {
        return vec![(0, value)];
    }
    let mut out = Vec::new();
    let mut at = 0;
    for part in value.split(',') {
        let lead = part.len() - part.trim_start().len();
        let url = part.split_whitespace().next().unwrap_or("");
        if !url.is_empty() {
            out.push((at + lead, url));
        }
        at += part.len() + 1;
    }
    out
}

/// What a text is written in, which decides what in it loads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Text<'a> {
    Html,
    Markdown,
    /// Markdown whose host reads a path from the root under `base`, as
    /// GitLab reads `/uploads/…` under the project the text is in.
    MarkdownUnder(&'a str),
}

/// Every reference's position in `text`, and the URL it fetches, in order.
fn found(kind: Text, text: &str) -> Vec<(Range<usize>, String)> {
    let mut out = Vec::new();
    for tag in TAG.find_iter(text) {
        for c in ATTR.captures_iter(tag.as_str()) {
            let value = c.get(2).or_else(|| c.get(3)).or_else(|| c.get(4)).unwrap();
            for (offset, raw) in candidates(&c[1], value.as_str()) {
                if let Some(url) = absolute(raw, kind) {
                    let start = tag.start() + value.start() + offset;
                    out.push((start..start + raw.len(), url));
                }
            }
        }
    }
    if kind == Text::Html {
        return out;
    }
    for c in MD_IMAGE.captures_iter(text) {
        let dest = c.get(1).or_else(|| c.get(2)).unwrap();
        if let Some(url) = absolute(dest.as_str(), kind) {
            out.push((dest.range(), url));
        }
    }
    let code: Vec<Range<usize>> = CODE.find_iter(text).map(|m| m.range()).collect();
    out.retain(|(range, _)| {
        !code
            .iter()
            .any(|c| c.start <= range.start && range.end <= c.end)
    });
    out.sort_by_key(|(range, _)| range.start);
    out.dedup_by(|later, earlier| later.0.start < earlier.0.end);
    out
}

/// The remote URLs `text` loads, each once, in order.
pub fn urls(kind: Text, text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (_, url) in found(kind, text) {
        if !out.contains(&url) {
            out.push(url);
        }
    }
    out
}

/// `text` with each reference pointing at `address(url)` instead of its
/// host; one `address` gives `None` for is left as it is.
pub fn rewrite(kind: Text, text: &str, address: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (range, url) in found(kind, text) {
        if let Some(to) = address(&url) {
            out.push_str(&text[at..range.start]);
            out.push_str(&to);
            at = range.end;
        }
    }
    out.push_str(&text[at..]);
    out
}

/// What any string in `records` loads, each read as `kind`, each URL
/// once: everything a render can show of records made of their strings,
/// and perhaps more.
pub fn urls_in_json<'a>(
    kind: Text,
    records: impl IntoIterator<Item = &'a serde_json::Value>,
) -> Vec<String> {
    let mut out = Vec::new();
    for record in records {
        push_json(kind, record, &mut out);
    }
    out
}

fn push_json(kind: Text, value: &serde_json::Value, out: &mut Vec<String>) {
    let may_load = |text: &str| match kind {
        Text::MarkdownUnder(_) => text.contains('/'),
        Text::Html | Text::Markdown => text.contains("//"),
    };
    match value {
        serde_json::Value::String(text) if may_load(text) => {
            for url in urls(kind, text) {
                if !out.contains(&url) {
                    out.push(url);
                }
            }
        }
        serde_json::Value::Array(items) => items.iter().for_each(|v| push_json(kind, v, out)),
        serde_json::Value::Object(fields) => fields.values().for_each(|v| push_json(kind, v, out)),
        _ => {}
    }
}

/// Lists `urls`, what `owner`'s texts load, as `E`'s edges: one without
/// bytes for each that is new. When `whole`, they are everything `owner`
/// loads, and the edge of one they no longer name is deleted. Called
/// where a source writes a text, in its transaction.
pub async fn list<E: CasEdgeRow>(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &str,
    urls: &[String],
    whole: bool,
) -> Result<()> {
    if whole {
        let keep: HashSet<String> = urls.iter().map(|url| E::pk_recipe(owner, url)).collect();
        let by = E::OWNED_BY;
        crate::prune::prune_scope_in_tx(
            tx,
            E::TABLE,
            crate::prune::Scope::by(by.index, &[(by.column, owner)]),
            &keep,
        )
        .await?;
    }
    for url in urls {
        Sql::dynamic(
            sql_id!("etl.remote_media.insert"),
            format!(
                "INSERT INTO {t} (id, {o}, {r}, blake3) VALUES (?, ?, ?, NULL) \
                 ON CONFLICT(id) DO NOTHING",
                t = E::TABLE,
                o = E::OWNING_COLUMN,
                r = E::REF_COLUMN,
            ),
        )
        .query()
        .bind(E::pk_recipe(owner, url))
        .bind(owner)
        .bind(url)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("list {url} of {owner} in {}", E::TABLE))?;
    }
    Ok(())
}

/// [`list`] for an owner stored as JSON records, from every string in
/// them.
pub async fn list_json<E: CasEdgeRow>(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &str,
    records: &[&str],
    whole: bool,
) -> Result<()> {
    let mut urls = Vec::new();
    for record in records {
        let record: serde_json::Value = serde_json::from_str(record)
            .with_context(|| format!("a record of {owner} is not JSON"))?;
        push_json(Text::Markdown, &record, &mut urls);
    }
    list::<E>(tx, owner, &urls, whole).await
}

/// For the rung that adds `E` to a store already holding records: makes
/// its tables, then lists what each record `records` selects loads. The
/// statement answers `(owner, payload)`, the payload as JSON text.
pub async fn add_and_list_stored<E: CasEdgeRow>(
    conn: &mut SqliteConnection,
    records: Sql,
) -> Result<()> {
    add_tables::<E>(conn).await?;
    let mut by_owner: BTreeMap<String, Vec<String>> = BTreeMap::new();
    {
        let mut rows = records
            .query_as::<(String, Option<String>)>()
            .fetch(&mut *conn);
        while let Some((owner, payload)) = rows.try_next().await? {
            let Some(payload) = payload else { continue };
            let record: serde_json::Value = serde_json::from_str(&payload)
                .with_context(|| format!("a record of {owner} is not JSON"))?;
            push_json(Text::Markdown, &record, by_owner.entry(owner).or_default());
        }
    }
    let mut tx = sqlx::Connection::begin(&mut *conn).await?;
    for (owner, urls) in by_owner {
        list::<E>(&mut tx, &owner, &urls, false).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Makes `E`'s table, its indexes and its bookkeeping sidecar, for the
/// rung that adds an edge to a store that has data: left to the DDL, a
/// new table clears every store-wide cursor and the source is walked
/// again.
pub async fn add_tables<E: CasEdgeRow>(conn: &mut SqliteConnection) -> Result<()> {
    let ddl = E::all_ddl()
        .into_iter()
        .chain([crate::doltlite_raw::bookkeeping_ddl_for(E::TABLE)]);
    for text in ddl {
        Sql::dynamic(sql_id!("etl.remote_media.add_tables"), text)
            .query()
            .execute(&mut *conn)
            .await
            .with_context(|| format!("make {}", E::TABLE))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &str = r#"<p>Away team report</p>
<img src="https://cdn.example/a.png" alt="a">
<img alt=b src='http://cdn.example/b.png?x=1&amp;y=2'>
<img src=//cdn.example/c.png#top>
<img srcset="https://cdn.example/d1.png 1x, https://cdn.example/d2.png 2x">
<video poster="https://cdn.example/e.jpg"></video>
<table background="https://cdn.example/f.gif"></table>
<div style="background: url(&quot;https://cdn.example/g.png&quot;) no-repeat"></div>
<img src="cid:part1@example">
<a href="https://example.com/not-loaded">a link</a>
![Holodeck](https://cdn.example/h.png "the grid") and ![Ten Forward](<https://cdn.example/i j.png>)
[a link](https://example.com/also-not-loaded) and ![local](/data/x/ingest/blob/ab)
<p>src="https://example.com/in-text.png" is text, not a reference</p>
`![inline](https://cdn.example/code.png)` and
```md
![fenced](https://cdn.example/fenced.png)
```
"#;

    /// What loads from another host: every `src`, `srcset` candidate,
    /// `poster`, `background`, style `url(…)` and markdown image, decoded
    /// and absolute; not a link, a `cid:` part, an address of our own,
    /// text that looks like an attribute, or markdown inside code.
    #[test]
    fn every_reference_that_loads_is_found_once() {
        assert_eq!(
            urls(Text::Markdown, BODY),
            [
                "https://cdn.example/a.png",
                "http://cdn.example/b.png?x=1&y=2",
                "https://cdn.example/c.png",
                "https://cdn.example/d1.png",
                "https://cdn.example/d2.png",
                "https://cdn.example/e.jpg",
                "https://cdn.example/f.gif",
                "https://cdn.example/g.png",
                "https://cdn.example/h.png",
                "https://cdn.example/i j.png",
            ]
        );
    }

    /// Every reference points at its address, wherever and however it is
    /// written, but one its caller leaves; a link, a `cid:` part and text
    /// are left alone.
    #[test]
    fn every_reference_points_at_its_address() {
        let out = rewrite(Text::Markdown, BODY, |url| {
            (!url.ends_with("a.png")).then(|| format!("/key/{}", url.rsplit('/').next().unwrap()))
        });
        for written in [
            r#"<img src="https://cdn.example/a.png" alt="a">"#,
            r#"<img alt=b src='/key/b.png?x=1&y=2'>"#,
            "<img src=/key/c.png>",
            r#"srcset="/key/d1.png 1x, /key/d2.png 2x""#,
            r#"poster="/key/e.jpg""#,
            r#"background="/key/f.gif""#,
            "url(&quot;/key/g.png&quot;)",
            r#"![Holodeck](/key/h.png "the grid")"#,
            "![Ten Forward](</key/i j.png>)",
            r#"<img src="cid:part1@example">"#,
            r#"<a href="https://example.com/not-loaded">"#,
            "[a link](https://example.com/also-not-loaded)",
            r#"src="https://example.com/in-text.png" is text"#,
            "`![inline](https://cdn.example/code.png)`",
            "![fenced](https://cdn.example/fenced.png)",
        ] {
            assert!(out.contains(written), "{written} in {out}");
        }
    }

    /// Every string of a record is read, however deep, each URL once.
    #[test]
    fn every_string_of_a_record_is_read() {
        let record = serde_json::json!({
            "message": {"content": [
                {"type": "text", "text": "![a](https://cdn.example/a.png)"},
                {"type": "tool_result", "content": "<img src=\"https://cdn.example/b.png\">"},
            ]},
            "again": ["![a](https://cdn.example/a.png)", 3, null],
        });
        assert_eq!(
            urls_in_json(Text::Markdown, [&record]),
            ["https://cdn.example/a.png", "https://cdn.example/b.png"]
        );
    }

    /// HTML is read for its elements alone: a markdown image in it is
    /// text, and backticks in it hide nothing.
    #[test]
    fn html_is_read_for_its_elements_alone() {
        let html = r#"<p>`<img src="https://cdn.example/a.png">`</p>
<p>![b](https://cdn.example/b.png)</p>"#;
        assert_eq!(urls(Text::Html, html), ["https://cdn.example/a.png"]);
        assert_eq!(urls(Text::Markdown, html), ["https://cdn.example/b.png"]);
    }

    /// A path from the root loads nothing in plain markdown, and loads
    /// from under the base in markdown that has one, in a record's
    /// strings too; a relative path and a link still load nothing.
    #[test]
    fn a_path_from_the_root_is_under_the_base_alone() {
        let text = "![shot](/uploads/0123/a.png) ![rel](b.png) [f](/uploads/4567/f.pdf) \
                    <img src=\"/uploads/89ab/c.png\">";
        let base = Text::MarkdownUnder("https://forge.example/starfleet/enterprise/");
        assert!(urls(Text::Markdown, text).is_empty());
        let under = [
            "https://forge.example/starfleet/enterprise/uploads/0123/a.png",
            "https://forge.example/starfleet/enterprise/uploads/89ab/c.png",
        ];
        assert_eq!(urls(base, text), under);
        assert_eq!(
            urls_in_json(base, [&serde_json::json!({"notes": [text]})]),
            under
        );
        assert!(rewrite(base, text, |_| Some("/key".into())).starts_with("![shot](/key)"));
    }
}
