//! HTML someone else wrote, as markdown, through htmd. htmd walks the
//! parsed tree by recursing once per element, and a stack overflow aborts
//! the process rather than panicking: a stranger's email nesting a few
//! thousand `<div>`s stopped every render of its source. So the tree is
//! measured first, without recursing, and one nested past [`MAX_DEPTH`]
//! is refused for its caller to report.

use std::fmt;
use std::rc::Rc;

use htmd::{HtmlToMarkdown, Node};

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

/// `html` as `converter` writes it, unless its elements nest past
/// [`MAX_DEPTH`].
pub fn markdown(converter: &HtmlToMarkdown, html: &str) -> Result<String, TooDeep> {
    let tree = converter
        .html_to_tree(html)
        .expect("htmd parses a string without reading anything");
    if nests_deeper_than(&tree, MAX_DEPTH) {
        return Err(TooDeep);
    }
    Ok(converter.tree_to_markdown(&tree))
}

fn nests_deeper_than(root: &Rc<Node>, limit: usize) -> bool {
    let mut stack = vec![(Rc::clone(root), 0usize)];
    while let Some((node, depth)) = stack.pop() {
        if depth > limit {
            return true;
        }
        stack.extend(
            node.children
                .borrow()
                .iter()
                .map(|child| (Rc::clone(child), depth + 1)),
        );
    }
    false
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
            markdown(&HtmlToMarkdown::new(), &nested(20_000)).map(|md| md.len())
        });
        assert_eq!(refused, Err(TooDeep));
    }

    #[test]
    fn html_nested_to_the_limit_converts() {
        let html = nested(MAX_DEPTH - 3);
        let md = on_a_worker_stack(move || markdown(&HtmlToMarkdown::new(), &html));
        assert_eq!(md.as_deref(), Ok("deep"));
    }
}
