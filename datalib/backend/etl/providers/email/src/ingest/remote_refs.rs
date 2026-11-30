//! The references in an email's HTML that load something from another
//! host when it is shown: an element's `src`, each candidate of its
//! `srcset`, a `poster`, a `background`. One reader, so what the
//! download fetches ([`urls`]) and what the render points at the copy
//! ([`rewrite`]) are the same references.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[A-Za-z][^>]*>").unwrap());
static ATTR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\s(src|srcset|poster|background)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>"']+))"#)
        .unwrap()
});

/// A reference as it is fetched: absolute, `http` or `https`, its
/// character references decoded. A protocol-relative one is `https`, as
/// the page reads it. `None` for anything that loads nothing remote.
fn absolute(raw: &str) -> Option<String> {
    let value = datalib_html_entities::decode(raw.trim()).into_owned();
    let lower = value.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        Some(value)
    } else {
        value.starts_with("//").then(|| format!("https:{value}"))
    }
}

/// Each URL `value` names: one, or a `srcset`'s candidates, each with
/// its byte range in `value`.
fn candidates<'v>(name: &str, value: &'v str) -> Vec<(usize, &'v str)> {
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

/// Every reference's position in `html`, and the URL it fetches.
fn found(html: &str) -> Vec<(std::ops::Range<usize>, String)> {
    let mut out = Vec::new();
    for tag in TAG.find_iter(html) {
        for c in ATTR.captures_iter(tag.as_str()) {
            let value = c.get(2).or_else(|| c.get(3)).or_else(|| c.get(4)).unwrap();
            for (offset, raw) in candidates(&c[1], value.as_str()) {
                if let Some(url) = absolute(raw) {
                    let start = tag.start() + value.start() + offset;
                    out.push((start..start + raw.len(), url));
                }
            }
        }
    }
    out
}

/// The remote URLs `html` loads, each once, in order.
pub fn urls(html: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (_, url) in found(html) {
        if !out.contains(&url) {
            out.push(url);
        }
    }
    out
}

/// `html` with each reference `held` names pointing at its copy
/// instead; every other reference is left as the sender wrote it.
pub fn rewrite(html: &str, held: &HashMap<String, String>) -> String {
    if held.is_empty() {
        return html.to_string();
    }
    let mut out = String::with_capacity(html.len());
    let mut at = 0;
    for (range, url) in found(html) {
        if let Some(address) = held.get(&url) {
            out.push_str(&html[at..range.start]);
            out.push_str(address);
            at = range.end;
        }
    }
    out.push_str(&html[at..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &str = r#"<p>Away team report</p>
<img src="https://cdn.example/a.png" alt="a">
<img alt=b src='http://cdn.example/b.png?x=1&amp;y=2'>
<img src=//cdn.example/c.png>
<img srcset="https://cdn.example/d1.png 1x, https://cdn.example/d2.png 2x">
<video poster="https://cdn.example/e.jpg"></video>
<table background="https://cdn.example/f.gif"></table>
<img src="cid:part1@example">
<a href="https://example.com/not-loaded">a link</a>
<p>src="https://example.com/in-text.png" is text, not a reference</p>"#;

    /// What loads from another host: every `src`, `srcset` candidate,
    /// `poster` and `background`, decoded and absolute; not a link, a
    /// `cid:` part or text that looks like an attribute.
    #[test]
    fn every_reference_that_loads_is_found_once() {
        assert_eq!(
            urls(BODY),
            [
                "https://cdn.example/a.png",
                "http://cdn.example/b.png?x=1&y=2",
                "https://cdn.example/c.png",
                "https://cdn.example/d1.png",
                "https://cdn.example/d2.png",
                "https://cdn.example/e.jpg",
                "https://cdn.example/f.gif",
            ]
        );
    }

    /// A held reference points at its copy, wherever and however it is
    /// written; one not held is left alone.
    #[test]
    fn a_held_reference_points_at_its_copy() {
        let held: HashMap<String, String> = [
            (
                "http://cdn.example/b.png?x=1&y=2",
                "/data/mail/ingest/blob/b",
            ),
            ("https://cdn.example/c.png", "/data/mail/ingest/blob/c"),
            ("https://cdn.example/d2.png", "/data/mail/ingest/blob/d2"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let out = rewrite(BODY, &held);
        assert!(
            out.contains(r#"<img alt=b src='/data/mail/ingest/blob/b'>"#),
            "{out}"
        );
        assert!(out.contains("<img src=/data/mail/ingest/blob/c>"), "{out}");
        assert!(
            out.contains(r#"srcset="https://cdn.example/d1.png 1x, /data/mail/ingest/blob/d2 2x""#),
            "{out}"
        );
        assert!(
            out.contains(r#"<img src="https://cdn.example/a.png" alt="a">"#),
            "{out}"
        );
        assert_eq!(rewrite(BODY, &HashMap::new()), BODY);
    }
}
