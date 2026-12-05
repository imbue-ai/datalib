//! Cross-provider title block used at the top of every rendered document.

use std::fmt::Write;

use crate::html::{escape_attr, escape_text, without_bidi_controls};

/// One title block. Pushed onto the rendered markdown body by every
/// provider in lieu of an open-coded `# {title}` line.
#[derive(Debug, Clone)]
pub struct Title<'a> {
    /// Display text, plain. The heading is a raw HTML block, so it is
    /// escaped as text between tags.
    pub text: &'a str,
    /// The document's id, written on the heading as
    /// `data-page-title-uuid`, from which the viewer makes its "Copy link
    /// to this page" button; omitted when `None`.
    pub document_uuid: Option<&'a str>,
    /// A short scope marker appended after the text and never clamped —
    /// chat-common's `(2024-03)`. It is the part of a heading that says
    /// *which slice of the conversation this file is*, so cutting it to
    /// save two characters is the one truncation that costs meaning.
    pub suffix: Option<&'a str>,
    /// External link to the source artifact (`claude.ai/chat/…`,
    /// `chatgpt.com/c/…`, `github.com/owner/repo/pull/N`, …). The
    /// rendered `<a>` carries `target="_blank"` + `rel="noopener
    /// noreferrer"` so it always opens in a new tab without giving
    /// the source page a handle on the opener. Omitted when `None`.
    pub source_url: Option<&'a str>,
}

/// Longest heading we render in full.
///
/// A conversation upstream never named gets titled after its first
/// message — ChatGPT does this — so a page title can run to several
/// hundred characters and push everything else off the screen. The
/// full string is not lost: it goes in the `title` attribute, and a
/// name cut to this length keeps its whole first line in the front
/// matter's `title`, which is what search reads.
const MAX_TITLE_CHARS: usize = 90;

/// `(shown, full)` — `full` is `None` when nothing was cut.
fn clamp(text: &str, max: usize) -> (String, Option<&str>) {
    // The margin keeps the clamp from firing where it cannot pay for
    // itself: cutting a 92-character title to 90 spends an ellipsis and
    // a tooltip to hide two characters.
    if text.chars().count() <= max + 12 {
        return (text.to_string(), None);
    }
    // Cut on a word boundary when there is one near the limit, so the
    // heading does not end mid-word; fall back to the hard limit for a
    // string with no spaces at all (a URL, a hash).
    let hard: String = text.chars().take(max).collect();
    let cut = match hard.rfind(' ') {
        Some(i) if i >= max * 2 / 3 => &hard[..i],
        _ => hard.as_str(),
    };
    (format!("{}…", cut.trim_end()), Some(text))
}

impl<'a> Title<'a> {
    /// Render the title block as an HTML-in-markdown chunk. The
    /// returned string ends with `\n\n` so callers can splice it
    /// straight into the body without worrying about blank-line
    /// terminators.
    pub fn render(&self) -> String {
        let text = without_bidi_controls(self.text);
        let (shown, full) = clamp(&text, MAX_TITLE_CHARS);
        let mut out = String::new();
        out.push_str("<h1 class=\"page-title\"");
        if let Some(uuid) = self.document_uuid {
            write!(out, " data-page-title-uuid=\"{}\"", escape_attr(uuid))
                .expect("write to String");
        }
        if let Some(full) = full {
            let whole = match self.suffix {
                Some(suffix) => format!("{full} {suffix}"),
                None => full.to_string(),
            };
            write!(out, " title=\"{}\"", escape_attr(&whole)).expect("write to String");
        }
        out.push('>');
        out.push_str(&escape_text(&shown));
        if let Some(suffix) = self.suffix {
            out.push(' ');
            out.push_str(&escape_text(suffix));
        }
        if let Some(url) = self.source_url {
            write!(
                out,
                " <a class=\"source-link\" href=\"{}\" target=\"_blank\" rel=\"noopener noreferrer\">↗</a>",
                escape_attr(url),
            )
            .expect("write to String");
        }
        out.push_str("</h1>\n\n");
        out
    }
}

/// A name made of text: its first non-blank line, cut as a heading is
/// cut. What a thread with no name of its own is called after its first
/// message, and what a chat's name is kept to when upstream named it with
/// a whole message (ChatGPT names an untitled chat so). `None` when the
/// text has no words. A line ends at any of Unicode's line breaks, U+2028
/// included.
pub fn first_line_name(text: &str) -> Option<String> {
    first_line_name_before(text, "")
}

/// [`first_line_name`], cut shorter so that `after` still fits behind it
/// in a name of a heading's length: a Claude Code subagent keeps its
/// " — subagent of …".
pub fn first_line_name_before(text: &str, after: &str) -> Option<String> {
    let max = MAX_TITLE_CHARS.saturating_sub(after.chars().count());
    Some(clamp(first_line(text)?, max).0)
}

/// The first non-blank line of `text`, trimmed and whole: what
/// [`first_line_name`] cuts.
pub fn first_line(text: &str) -> Option<&str> {
    text.split([
        '\n', '\r', '\u{2028}', '\u{2029}', '\u{85}', '\u{0b}', '\u{0c}',
    ])
    .map(str::trim)
    .find(|l| !l.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Slack thread whose first message held a U+2028 was named with
    /// the line separator inside it.
    #[test]
    fn a_name_ends_at_any_line_break() {
        assert_eq!(
            first_line_name("\n  Captain's Log.\u{2028}Sensors detect").as_deref(),
            Some("Captain's Log.")
        );
        assert_eq!(first_line_name("a\r\nb").as_deref(), Some("a"));
        assert_eq!(first_line_name(" \n\u{2029} "), None);
    }

    /// A ChatGPT chat upstream never titled was named by its whole first
    /// message, 1,061 characters in the TNG library.
    #[test]
    fn a_name_is_cut_as_a_heading_is() {
        let message = "Make it so. ".repeat(90);
        let name = first_line_name(&message).unwrap();
        assert!(name.chars().count() <= MAX_TITLE_CHARS + 1, "{name}");
        let kept = name.strip_suffix('…').expect("the cut is marked");
        assert!(
            message.starts_with(kept) && kept.ends_with("Make"),
            "{name}"
        );
        let short = "Tea, Earl Grey, hot.";
        assert_eq!(first_line_name(short).as_deref(), Some(short));
    }

    /// A Claude Code subagent named by a long prompt lost the " — subagent
    /// of …" its name ends with.
    #[test]
    fn a_name_leaves_room_for_what_follows_it() {
        let after = " — subagent of Deflector dish drift";
        let prompt = "Scan the emitter logs since stardate 41153.7 for phase drift events.";
        let name = format!("{}{after}", first_line_name_before(prompt, after).unwrap());
        assert_eq!(first_line_name(&name).as_deref(), Some(name.as_str()));
        assert!(name.contains('…'), "{name}");
    }

    /// A right-to-left override in a title showed `evil.exe` as
    /// `exe.live`, and reordered the `↗` link after it.
    #[test]
    fn a_title_drops_its_bidi_controls() {
        let t = Title {
            text: "Orders \u{202E}exe.live",
            document_uuid: None,
            suffix: None,
            source_url: None,
        };
        assert_eq!(
            t.render(),
            "<h1 class=\"page-title\">Orders exe.live</h1>\n\n"
        );
    }

    #[test]
    fn title_only() {
        let t = Title {
            text: "Hello",
            document_uuid: None,
            suffix: None,
            source_url: None,
        };
        assert_eq!(t.render(), "<h1 class=\"page-title\">Hello</h1>\n\n");
    }

    #[test]
    fn title_with_uuid() {
        let t = Title {
            text: "Hello",
            document_uuid: Some("abc-123"),
            suffix: None,
            source_url: None,
        };
        assert_eq!(
            t.render(),
            "<h1 class=\"page-title\" data-page-title-uuid=\"abc-123\">Hello</h1>\n\n",
        );
    }

    #[test]
    fn title_with_url() {
        let t = Title {
            text: "Hello",
            document_uuid: None,
            suffix: None,
            source_url: Some("https://example.com/chat/x"),
        };
        assert_eq!(
            t.render(),
            "<h1 class=\"page-title\">Hello <a class=\"source-link\" href=\"https://example.com/chat/x\" target=\"_blank\" rel=\"noopener noreferrer\">↗</a></h1>\n\n",
        );
    }

    #[test]
    fn title_with_uuid_and_url() {
        let t = Title {
            text: "Hello",
            document_uuid: Some("abc-123"),
            suffix: None,
            source_url: Some("https://example.com/chat/x"),
        };
        assert_eq!(
            t.render(),
            "<h1 class=\"page-title\" data-page-title-uuid=\"abc-123\">Hello <a class=\"source-link\" href=\"https://example.com/chat/x\" target=\"_blank\" rel=\"noopener noreferrer\">↗</a></h1>\n\n",
        );
    }

    /// A conversation ChatGPT titled after its first message runs to
    /// hundreds of characters; rendered in full it is the whole top of
    /// the page. The full string stays reachable on hover.
    #[test]
    fn a_very_long_title_is_clamped_with_the_full_text_on_hover() {
        let long = "I have been reviewing the Daystrom Institute archives on subspace \
                    harmonic stabilization, and I'm increasingly convinced that our \
                    current dilithium recrystallization approach is a dead end";
        let s = Title {
            text: long,
            document_uuid: None,
            suffix: None,
            source_url: None,
        }
        .render();

        assert!(s.contains('…'), "{s}");
        assert!(
            s.contains("title=\"I have been reviewing the Daystrom Institute archives"),
            "the full text is on the element: {s}"
        );
        // Clamped on a word boundary, not mid-word.
        let shown = s
            .split_once('>')
            .and_then(|(_, rest)| rest.split_once("</h1>"))
            .map(|(t, _)| t.to_string())
            .expect("heading text");
        assert!(shown.chars().count() <= 91, "{shown:?}");
        assert!(shown.ends_with('…') && !shown.ends_with(" …"), "{shown:?}");
    }

    /// A title that fits is rendered verbatim, with no `title`
    /// attribute promising a fuller version that does not exist.
    #[test]
    fn a_short_title_is_left_alone() {
        let s = Title {
            text: "Bridge Crew",
            document_uuid: None,
            suffix: None,
            source_url: None,
        }
        .render();
        assert_eq!(s, "<h1 class=\"page-title\">Bridge Crew</h1>\n\n");
    }

    #[test]
    fn escapes_html_in_title() {
        let t = Title {
            text: "<script>alert('x')</script> & more",
            document_uuid: None,
            suffix: None,
            source_url: None,
        };
        assert_eq!(
            t.render(),
            "<h1 class=\"page-title\">&lt;script&gt;alert('x')&lt;/script&gt; &amp; more</h1>\n\n",
        );
    }

    /// The heading is an HTML block, which a blank line ends; markdown
    /// would then read the rest of the title (#992).
    #[test]
    fn a_blank_line_in_the_title_stays_inside_the_heading() {
        let long = format!("{}\n\n[x](https://e.test)", "word ".repeat(30));
        let s = Title {
            text: &long,
            document_uuid: None,
            suffix: Some("(a\n\nb)"),
            source_url: None,
        }
        .render();
        let heading = s.strip_suffix("\n\n").expect("ends with a blank line");
        assert!(!heading.contains('\n'), "{s}");
        assert!(heading.contains("&#10;&#10;"), "{s}");
    }

    #[test]
    fn escapes_quote_and_amp_in_attrs() {
        // Realistic-ish: a uuid never has these, but a misconfigured
        // source_url might carry `&query` or a stray quote. We escape
        // them so the attribute can't break out of its enclosing
        // double-quoted context.
        let t = Title {
            text: "x",
            document_uuid: None,
            suffix: None,
            source_url: Some("https://e.com/?a=b&c=\"d\""),
        };
        let s = t.render();
        assert!(
            s.contains("href=\"https://e.com/?a=b&amp;c=&quot;d&quot;\""),
            "expected escaped attrs in: {s}",
        );
    }

    #[test]
    fn newline_terminator() {
        // Callers splice straight into the body — the trailing `\n\n`
        // is a guaranteed paragraph terminator for markdown-it.
        let t = Title {
            text: "x",
            document_uuid: None,
            suffix: None,
            source_url: None,
        };
        assert!(t.render().ends_with("\n\n"));
    }
}
