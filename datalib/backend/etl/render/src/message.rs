//! The one message header every renderer writes.
//!
//! A rendered document is a stack of sections, and a section that has
//! an author and a time says so the same way wherever it came from — a
//! Slack message, a Signal SMS, a PR review comment. This is that line.

use crate::blocks::{self, inline, place, span, Block, Inline};
use datalib_handle::Handle;
use datalib_time::IsoOffsetTimestamp;

use crate::html::{escape_name_inline, md_link_dest, without_bidi_controls};

/// A chip: a markdown link naming a person, which datalib draws as a
/// chip and every other viewer shows as a link with a tooltip
/// (`docs/dev/chips.md`). The text is what the source showed, the
/// href is the handle as a URI, and the title is the static hover — the
/// name and the identifier — which datalib's live hover card replaces.
pub fn chip_link(shown: &str, handle: &Handle) -> String {
    let shown = shown.trim();
    let text = if shown.is_empty() {
        handle.value()
    } else {
        shown
    };
    link_with_title(text, &handle.to_uri(), &handle.describe(shown))
}

/// A chip naming anything else the app resolves by its URI (a contact's
/// page, `datalib:contact_page/<page>`). The same link shape as a person's:
/// the text is the name to show until it resolves, the title the hover.
pub fn entity_link(text: &str, uri: &str, title: &str) -> String {
    link_with_title(text, uri, title)
}

/// A place: a link to its `geo:` URI (RFC 5870), named where the source
/// names it and by its coordinates otherwise, with the coordinates as its
/// title (`docs/user/rendered_documents.md` § "A place").
pub fn place_link(name: Option<&str>, lat: f64, lon: f64) -> String {
    inline(&[place(name, lat, lon)])
}

fn link_with_title(text: &str, href: &str, title: &str) -> String {
    format!(
        "[{}]({} \"{}\")",
        escape_name_inline(text),
        md_link_dest(href),
        md_link_title(&without_bidi_controls(title)),
    )
}

/// Text inside a link's double-quoted title: the quote and the
/// backslash escaped, a line break a space, and a pipe escaped, since a
/// chip may sit in a table cell. markdown-it HTML-escapes the attribute
/// it makes of it.
fn md_link_title(s: &str) -> String {
    s.replace(['\r', '\n'], " ")
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('|', "\\|")
}

/// One message header, rendered as a `## ` line whose parts are tagged
/// for the frontend.
#[derive(Debug, Clone, Default)]
pub struct MessageHeader<'a> {
    /// Who said it, as a reader should see it ("Me", "Will Riker",
    /// "@jlpicard"). Plain text: the span sits on a markdown line, so it
    /// is escaped as markdown and HTML both.
    pub author: &'a str,
    /// Who said it, as an identifier. With one, the author is a chip
    /// link ([`chip_link`]) that the UI resolves to a contact; without,
    /// a plain `msg-author` span. The text is `author` either way.
    pub handle: Option<&'a Handle>,
    /// When, in Unix milliseconds. `None` renders as "(no timestamp)"
    /// rather than as a stand-in instant.
    pub date_ms: Option<i64>,
    /// The offset the source wrote that instant in, in seconds east of
    /// UTC: an email's `Date`. `None` where the source names an instant
    /// with no clock of its own (a Unix stamp), which is written with the
    /// offset unknown (`Z`), for a viewer to show on its reader's clock.
    pub offset_secs: Option<i32>,
    /// When, as text, for a source that keeps its stamps as RFC 3339 text
    /// rather than Unix time: drawn by [`message_stamp_text_html`], and in
    /// place of `date_ms`.
    pub stamp: Option<&'a str>,
    /// Words the source says about the message beside who wrote it, as it
    /// wrote them: a review's `APPROVED`, `reply`. Each a `msg-tag` after
    /// the author.
    pub tags: &'a [&'a str],
    /// Where the message is filed upstream (an email's labels and
    /// mailboxes). Each a `msg-label` after the time, which the viewer
    /// draws as a chip.
    pub labels: &'a [&'a str],
    /// Public URL for this individual message (a Slack permalink, a
    /// GitHub comment anchor). Rendered as a trailing `↗`.
    pub source_url: Option<&'a str>,
}

impl MessageHeader<'_> {
    /// The header line as markdown, without a trailing newline.
    pub fn render(&self) -> String {
        format!("## {}", inline(&self.line()))
    }

    /// A real `##` heading in the file, which the frontend styles down to
    /// a one-line "name, then a small grey time"; it is not a heading on
    /// screen.
    pub fn block(&self) -> Block {
        Block::Heading(2, self.line())
    }

    fn line(&self) -> Vec<Inline> {
        // An empty author is an event upstream attributed to nobody (a
        // room-creation notice, say). Say nothing rather than drawing an
        // empty name.
        let author = match self.handle {
            _ if self.author.is_empty() => None,
            Some(h) => Some(blocks::chip(self.author, h)),
            None => Some(span("msg-author", vec![blocks::name(self.author)])),
        };
        let tags = self.tags.iter();
        let tags = tags.map(|t| span("msg-tag", vec![blocks::text(*t)]));
        let at = match self.stamp {
            Some(stamp) => message_stamp(stamp),
            None => timestamp(self.date_ms, self.offset_secs),
        };
        let parts = author
            .into_iter()
            .chain(tags)
            .chain([at])
            .chain(labels_run(self.labels))
            .chain(self.source_url.map(blocks::source_link));
        blocks::joined(parts.map(|run| vec![run]), blocks::text(" "))
    }
}

/// Where a message is filed, one `msg-label` each; `None` for nowhere.
pub fn labels_run(labels: &[&str]) -> Option<Inline> {
    let each = labels
        .iter()
        .map(|l| vec![span("msg-label", vec![blocks::text(*l)])]);
    let all = blocks::joined(each, blocks::text(" "));
    (!all.is_empty()).then(|| span("msg-labels", all))
}

/// A message's time, which a reader can hover for the full instant, or
/// words in its place when there is no instant to state.
///
/// The short form on screen is deliberately absolute rather than
/// relative ("Today at 11:02"): the document is written once and read
/// for years. `datetime` carries the machine-readable value, so a UI
/// that grows a per-user format setting can restyle every stamp without
/// re-rendering anything.
pub fn timestamp(date_ms: Option<i64>, offset_secs: Option<i32>) -> Inline {
    match date_ms.and_then(|ms| IsoOffsetTimestamp::from_unix_millis_at(ms, offset_secs)) {
        Some(t) => message_stamp(&t.to_rfc9557_secs()),
        // Either no stamp at all or a number that is not an instant,
        // which this spells apart.
        None => {
            let said = datalib_time::display_ts_from_unix_millis(date_ms);
            span("msg-ts", vec![blocks::text(said)])
        }
    }
}

/// A message's time kept as text, always marked `msg-ts`, which is how
/// the viewer knows a header.
pub fn message_stamp(s: &str) -> Inline {
    const CLASS: &str = "msg-ts";
    time_run(Some(CLASS), s).unwrap_or_else(|| span(CLASS, vec![blocks::text(s)]))
}

/// A stamp a record keeps as text: an RFC 3339 instant, or a
/// `YYYY-MM-DD` day. Text that is neither is shown as written, since
/// it is the only lead a reader has.
pub fn stamp_text_html(s: &str) -> String {
    inline(&[time_run(None, s).unwrap_or_else(|| blocks::text(s))])
}

/// Every `<time>` a page writes: an instant's `datetime` ends in `Z`
/// where the source named no clock, in its offset otherwise (RFC 9557).
fn time_run(class: Option<&str>, s: &str) -> Option<Inline> {
    let (datetime, full, short) = match datalib_time::parse_strict(s) {
        Ok(t) => (
            t.to_rfc9557_secs(),
            Some(datalib_time::full_ts(&t)),
            datalib_time::short_ts(&t),
        ),
        Err(_) => (s.to_string(), None, datalib_time::short_day(s)?),
    };
    let attrs = [
        ("class", class),
        ("datetime", Some(&datetime)),
        ("title", full.as_deref()),
    ];
    Some(Inline::Element {
        tag: "time".to_string(),
        attrs: attrs
            .iter()
            .filter_map(|(k, v)| Some((k.to_string(), (*v)?.to_string())))
            .collect(),
        text: vec![blocks::text(short)],
    })
}

/// What [`stamp_text_html`] shows of `s`.
pub fn stamp_text(s: &str) -> String {
    match datalib_time::parse_strict(s) {
        Ok(t) => datalib_time::short_ts(&t),
        Err(_) => datalib_time::short_day(s).unwrap_or_else(|| s.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A place is named where the source names it and by its coordinates
    /// otherwise; a name cannot break out of its link.
    #[test]
    fn a_place_is_a_geo_link() {
        assert_eq!(
            place_link(Some("Longbourn House"), 51.82, -0.09),
            "[Longbourn House](geo:51.82,-0.09 \"51.82, -0.09\")"
        );
        assert_eq!(
            place_link(Some("  "), 51.4618, -0.1384),
            "[51.4618, -0.1384](geo:51.4618,-0.1384 \"51.4618, -0.1384\")"
        );
        assert!(place_link(Some("a](https://e.test)"), 0.0, 0.0).starts_with("[a\\]"));
    }

    /// A header with no clock wrote `+00:00`, which a viewer read as the
    /// sender's UTC; `Z` says the clock is unknown (RFC 9557).
    #[test]
    fn header_shape() {
        let h = MessageHeader {
            author: "Picard",
            date_ms: Some(12442118400000),
            offset_secs: None,
            source_url: None,
            handle: None,
            ..Default::default()
        };
        assert_eq!(
            h.render(),
            "## <span class=\"msg-author\">Picard</span> \
             <time class=\"msg-ts\" datetime=\"2364-04-11T00:00:00Z\" \
             title=\"2364-04-11 00:00:00 UTC\">Sat Apr 11th, 2364 at 00:00</time>",
        );
    }

    /// The header was built from millis alone, so every email read as
    /// UTC under "as written" though its `Date` said `+01:00`.
    #[test]
    fn a_header_keeps_the_offset_the_source_wrote() {
        let h = MessageHeader {
            author: "",
            date_ms: Some(12442118400000),
            offset_secs: Some(3600),
            ..Default::default()
        };
        assert_eq!(
            h.render(),
            "## <time class=\"msg-ts\" datetime=\"2364-04-11T01:00:00+01:00\" \
             title=\"2364-04-11 01:00:00 +01:00\">Sat Apr 11th, 2364 at 01:00</time>",
        );
    }

    #[test]
    fn a_stamp_kept_as_text_is_an_instant_a_day_or_itself() {
        assert_eq!(
            stamp_text_html("2026-01-06T08:00:00+01:00"),
            "<time datetime=\"2026-01-06T08:00:00+01:00\" \
             title=\"2026-01-06 08:00:00 +01:00\">Tue Jan 6th, 2026 at 08:00</time>",
        );
        assert_eq!(
            stamp_text_html("2369-03-18"),
            "<time datetime=\"2369-03-18\">Tue Mar 18th, 2369</time>",
        );
        assert_eq!(stamp_text_html("<b>soon</b>"), "&lt;b&gt;soon&lt;/b&gt;");
    }

    /// An "Added" or "Edited" stamp whose source wrote `…Z` came out
    /// `+00:00`, which the viewer's "as written" clock showed as the
    /// author's UTC; only a message header kept the `Z`.
    #[test]
    fn a_stamp_keeps_an_unknown_clock() {
        let unknown = "<time datetime=\"2369-04-15T10:05:00Z\" \
                       title=\"2369-04-15 10:05:00 UTC\">Tue Apr 15th, 2369 at 10:05</time>";
        assert_eq!(stamp_text_html("2369-04-15T10:05:00.000Z"), unknown);
        assert_eq!(stamp_text_html("2369-04-15T10:05:00-00:00"), unknown);
        let utc_clock = "<time datetime=\"2369-04-15T10:05:00+00:00\" \
                         title=\"2369-04-15 10:05:00 UTC\">Tue Apr 15th, 2369 at 10:05</time>";
        assert_eq!(stamp_text_html("2369-04-15T10:05:00+00:00"), utc_clock);
    }

    /// A forge comment's `…Z` came out `+00:00`, claiming a UTC clock
    /// the source never named.
    #[test]
    fn a_message_stamp_kept_as_text_keeps_an_unknown_clock() {
        let drawn_stamp = |s: &str| inline(&[message_stamp(s)]);
        assert_eq!(
            drawn_stamp("2369-04-15T10:05:00.000Z"),
            "<time class=\"msg-ts\" datetime=\"2369-04-15T10:05:00Z\" \
             title=\"2369-04-15 10:05:00 UTC\">Tue Apr 15th, 2369 at 10:05</time>",
        );
        assert_eq!(
            drawn_stamp("2369-04-15T10:05:00-00:00"),
            "<time class=\"msg-ts\" datetime=\"2369-04-15T10:05:00Z\" \
             title=\"2369-04-15 10:05:00 UTC\">Tue Apr 15th, 2369 at 10:05</time>",
        );
        assert_eq!(
            drawn_stamp("2369-04-15T10:05:00+00:00"),
            "<time class=\"msg-ts\" datetime=\"2369-04-15T10:05:00+00:00\" \
             title=\"2369-04-15 10:05:00 UTC\">Tue Apr 15th, 2369 at 10:05</time>",
        );
        assert_eq!(
            drawn_stamp("2369-04-15T10:05:00-07:00"),
            "<time class=\"msg-ts\" datetime=\"2369-04-15T10:05:00-07:00\" \
             title=\"2369-04-15 10:05:00 -07:00\">Tue Apr 15th, 2369 at 10:05</time>",
        );
        assert_eq!(
            drawn_stamp("2369-03-18"),
            "<time class=\"msg-ts\" datetime=\"2369-03-18\">Tue Mar 18th, 2369</time>",
        );
        assert_eq!(
            drawn_stamp("<b>soon</b>"),
            "<span class=\"msg-ts\">&lt;b&gt;soon&lt;/b&gt;</span>",
            "text that is no time is shown as written, still a header's time"
        );
    }

    #[test]
    fn an_author_named_in_markup_cannot_break_out() {
        let h = MessageHeader {
            author: "<script>x</script> & co",
            date_ms: None,
            offset_secs: None,
            source_url: None,
            handle: None,
            ..Default::default()
        };
        let s = h.render();
        assert!(s.contains("&lt;script&gt;x&lt;/script&gt; &amp; co"), "{s}");
        assert!(!s.contains("<script>"), "{s}");
        assert!(
            s.contains("<span class=\"msg-ts\">(no timestamp)</span>"),
            "{s}"
        );
    }

    /// markdown-it parses the text between the span's tags as markdown,
    /// so an HTML escape alone let a sender named `[x](url)` become a
    /// link (#992).
    #[test]
    fn an_author_named_in_markdown_is_not_a_link() {
        let h = MessageHeader {
            author: "[x](https://e.test) ![](https://t.test/i.png) `a|b`",
            date_ms: None,
            offset_secs: None,
            source_url: None,
            handle: None,
            ..Default::default()
        };
        assert!(
            h.render().starts_with(
                "## <span class=\"msg-author\">\\[x\\](https://e.test) \
                 !\\[\\](https://t.test/i.png) \\`a\\|b\\`</span> "
            ),
            "{}",
            h.render()
        );
    }

    #[test]
    fn a_linkout_trails_the_stamp() {
        let h = MessageHeader {
            author: "Picard",
            date_ms: Some(12442118400000),
            offset_secs: None,
            source_url: Some("https://example.invalid/m/1?a=b&c=d"),
            handle: None,
            ..Default::default()
        };
        let s = h.render();
        assert!(s.ends_with("noreferrer\">↗</a>"), "{s}");
        assert!(
            s.contains("href=\"https://example.invalid/m/1?a=b&amp;c=d\""),
            "{s}"
        );
    }

    /// The handle is what lets a link made after this document rendered
    /// still find the author, so it reaches the markdown as the href;
    /// the title is the hover every other viewer shows.
    #[test]
    fn an_author_with_a_handle_is_a_chip_link() {
        let riker = Handle::email("riker@enterprise.org").unwrap();
        let h = MessageHeader {
            author: "Will Riker",
            handle: Some(&riker),
            date_ms: None,
            offset_secs: None,
            source_url: None,
            ..Default::default()
        };
        assert!(
            h.render().starts_with(
                "## [Will Riker](mailto:riker@enterprise.org \"Will Riker <riker@enterprise.org>\") "
            ),
            "{}",
            h.render()
        );
    }

    /// The link text is escaped as any header author is, and the title
    /// cannot close its own quotes.
    #[test]
    fn a_chip_link_escapes_its_text_and_its_title() {
        let q = Handle::email("q@continuum.org").unwrap();
        assert_eq!(
            chip_link("[Q] \"the\" <entity>", &q),
            "[\\[Q\\] \"the\" &lt;entity&gt;](mailto:q@continuum.org \
             \"[Q] \\\"the\\\" <entity> <q@continuum.org>\")"
        );
        assert_eq!(
            chip_link("", &q),
            "[q@continuum.org](mailto:q@continuum.org \"q@continuum.org\")"
        );
        let tel = Handle::tel("+15550123456").unwrap();
        assert_eq!(
            chip_link("Will", &tel),
            "[Will](tel:+15550123456 \"Will (+15550123456)\")"
        );
    }
}
