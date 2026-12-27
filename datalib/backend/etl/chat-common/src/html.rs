//! HTML someone else wrote, as markdown, through htmd. htmd walks the
//! parsed tree by recursing once per element, and a stack overflow aborts
//! the process rather than panicking: a stranger's email nesting a few
//! thousand `<div>`s stopped every render of its source. So htmd is told
//! to measure the tree first, and one nested past [`MAX_DEPTH`] is refused
//! for its caller to report.

use std::fmt;
use std::io::ErrorKind;

use datalib_etl_render::html::{md_link_dest, md_link_title};
use datalib_etl_render::typed_addresses::addresses_as_typed;
use htmd::element_handler::{Context, ContextKind, HandlerResult, Handlers};
use htmd::options::{NestingDepthLimit, Options};
use htmd::{Element, HtmlToMarkdownBuilder};

/// Deeper than any mail or page a person writes or a template makes,
/// whose tables nest a few dozen deep, and a quarter of what htmd walked
/// on a 2 MiB thread, the size tokio and `spawn_blocking` give one.
pub const MAX_DEPTH: usize = 256;

/// The rule a caller files a refused body's problem under.
pub const RULE: &str = "html_nested_too_deep";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TooDeep;

impl fmt::Display for TooDeep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "its HTML nests elements more than {MAX_DEPTH} deep, which Datalib does not \
             convert to text"
        )
    }
}

impl std::error::Error for TooDeep {}

/// `html` as the converter `builder` makes writes it, its links written by
/// [`link_on_one_line`] and its bare addresses as typed, unless its elements nest past [`MAX_DEPTH`].
pub fn markdown(builder: HtmlToMarkdownBuilder, html: &str) -> Result<String, TooDeep> {
    let converter = builder
        .add_handler(vec!["a"], link_on_one_line)
        .options(Options {
            nesting_depth_limit: NestingDepthLimit::Error(MAX_DEPTH),
            ..Options::default()
        })
        .build();
    match converter.convert(html) {
        Ok(md) => Ok(addresses_as_typed(&md)),
        Err(e) if e.kind() == ErrorKind::InvalidData => Err(TooDeep),
        Err(e) => panic!("htmd parses a string without reading anything: {e}"),
    }
}

/// A mail's button is often a table or paragraphs inside an `<a>`, some
/// inside a tracking `<a>` too. Markdown has no link around blocks and
/// none around a link, so a link around another gives way to it and any
/// other is written on one line. htmd would keep the line breaks as
/// `&#10;`, and write an address's `&` as `\&`, which is not the address
/// to anyone who copies it from the stored text.
fn link_on_one_line(handlers: &dyn Handlers, element: &Element) -> Option<HandlerResult> {
    let is_link =
        |node: &htmd::node::Node| node.tag_name() == Some("a") && node.attr("href").is_some();
    let href = element.node.attr("href");
    let holds_a_link = || {
        let children = element.node.children();
        let mut children = children.iter();
        children.any(|child| child.find(is_link).is_some())
    };
    let Some(href) = href.filter(|_| !holds_a_link()) else {
        return Some(handlers.walk_children(element.node, element.context));
    };
    let inside = Context {
        kind: ContextKind::Inline,
        ..element.context
    };
    let content = handlers.walk_children_content(element.node, inside);
    let text = content.trim();
    let start = content.len() - content.trim_start().len();
    let title = element
        .node
        .attr("title")
        .map(|t| format!(" \"{}\"", md_link_title(&t)))
        .unwrap_or_default();
    Some(
        format!(
            "{}[{}]({}{title}){}",
            space_beside(&content[..start]),
            newline_runs_as_spaces(text),
            md_link_dest(href.trim()),
            space_beside(&content[start + text.len()..]),
        )
        .into(),
    )
}

/// What whitespace at a link's edge leaves outside it: a space, or
/// nothing where it is the line breaks around a block.
fn space_beside(edge: &str) -> &'static str {
    if edge.is_empty() || edge.contains('\n') {
        ""
    } else {
        " "
    }
}

/// Each run of whitespace holding a line break as one space.
fn newline_runs_as_spaces(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut run = String::new();
    for c in text.chars() {
        if c.is_whitespace() {
            run.push(c);
            continue;
        }
        if run.contains('\n') {
            out.push(' ');
        } else {
            out.push_str(&run);
        }
        run.clear();
        out.push(c);
    }
    out.push_str(&run);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn md(html: &str) -> String {
        markdown(HtmlToMarkdownBuilder::new(), html).unwrap()
    }

    #[test]
    fn a_link_around_blocks_is_one_line_and_gives_way_to_a_link_inside() {
        assert_eq!(
            md("<a href=\"https://e.invalid/x\"><h2>Risa</h2><p>Follow<br>us</p></a>"),
            "[Risa Follow us](https://e.invalid/x)"
        );
        assert_eq!(
            md("<a href=\"https://e.invalid/o\"><table><tr><td>\
                <a href=\"https://e.invalid/i\">inner</a></td><td>two</td></tr></table></a>"),
            "[inner](https://e.invalid/i)\n\ntwo"
        );
    }

    /// The page links a bare address as it finds it, escapes and all.
    #[test]
    fn an_address_typed_as_text_stays_that_address() {
        assert_eq!(
            md("<p>Log: https://e.invalid/a_b?x=1&amp;y=2 (Data &amp; co)</p>"),
            "Log: <https://e.invalid/a_b?x=1&y=2> (Data & co)"
        );
    }

    /// htmd writes `&` as `\&`, and the text beside a link ran into it.
    #[test]
    fn a_link_keeps_its_address_and_the_spaces_at_its_edges() {
        assert_eq!(
            md("<p>x<a href=\"https://e.invalid/t?a=1&amp;b=2\" title=\"A &amp; B\"> y </a>z</p>"),
            "x [y](https://e.invalid/t?a=1&b=2 \"A & B\") z"
        );
        assert_eq!(
            md("<a href=\" https://e.invalid/?a=1&amp;amp;b=2 \">amp</a>"),
            "[amp](https://e.invalid/?a=1&amp;amp;b=2)",
            "an address that holds a character reference is still that address"
        );
    }

    fn nested(depth: usize) -> String {
        format!("{}deep{}", "<div>".repeat(depth), "</div>".repeat(depth))
    }

    /// Run on the stack a render step's worker has, where 3,000 nested
    /// `<div>`s aborted the process inside htmd.
    fn on_a_worker_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(f)
            .unwrap()
            .join()
            .unwrap()
    }

    #[test]
    fn html_nested_thousands_deep_is_refused_without_overflowing() {
        let refused = on_a_worker_stack(|| {
            markdown(HtmlToMarkdownBuilder::new(), &nested(20_000)).map(|md| md.len())
        });
        assert_eq!(refused, Err(TooDeep));
    }

    #[test]
    fn html_nested_to_the_limit_converts() {
        let html = nested(MAX_DEPTH - 3);
        let md = on_a_worker_stack(move || markdown(HtmlToMarkdownBuilder::new(), &html));
        assert_eq!(md.as_deref(), Ok("deep"));
    }
}
