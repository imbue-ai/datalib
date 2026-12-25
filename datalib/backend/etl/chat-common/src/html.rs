//! HTML someone else wrote, as markdown, through htmd. htmd walks the
//! parsed tree by recursing once per element, and a stack overflow aborts
//! the process rather than panicking: a stranger's email nesting a few
//! thousand `<div>`s stopped every render of its source. So htmd is told
//! to measure the tree first, and one nested past [`MAX_DEPTH`] is refused
//! for its caller to report.

use std::fmt;
use std::io::ErrorKind;

use htmd::options::{NestingDepthLimit, Options};
use htmd::HtmlToMarkdownBuilder;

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

/// `html` as the converter `builder` makes writes it, with htmd's default
/// options, unless its elements nest past [`MAX_DEPTH`].
pub fn markdown(builder: HtmlToMarkdownBuilder, html: &str) -> Result<String, TooDeep> {
    let converter = builder
        .options(Options {
            nesting_depth_limit: NestingDepthLimit::Error(MAX_DEPTH),
            ..Options::default()
        })
        .build();
    converter.convert(html).map_err(|e| match e.kind() {
        ErrorKind::InvalidData => TooDeep,
        _ => panic!("htmd parses a string without reading anything: {e}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
