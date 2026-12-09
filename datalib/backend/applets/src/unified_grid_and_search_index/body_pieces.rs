//! A document's body as the pieces its renderer handed over, each message
//! its own string, so the UI renders each as a fragment of its own
//! (`docs/dev/data_architecture_parse_and_render.md` §"One section cannot
//! reach the next") without cutting a joined string apart again. A message
//! in a box comes as the box's class and what is inside it, and a fold as
//! a node around the pieces it holds ([`Node`]); the UI draws both. The
//! store keeps a document's front matter as facts, never in its pieces, so
//! the body is the pieces as they are.

use datalib_etl_render::section::Node;

/// The body as one string: its nodes in order, each box and fold drawn.
pub fn joined(nodes: &[Node]) -> String {
    let mut out = String::new();
    for n in nodes {
        n.draw(&mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_render::section::{nodes, Section, SpelledSection};

    fn piece(uuid: Option<&str>, class: Option<&str>, md: &str) -> Node {
        Node::Piece {
            uuid: uuid.map(str::to_string),
            class: class.map(str::to_string),
            md: md.to_string(),
        }
    }

    fn spelled(sections: &[Section]) -> Vec<SpelledSection> {
        sections.iter().map(SpelledSection::of).collect()
    }

    /// The pieces are the renderer's, a message in its box as what is
    /// inside it, and joined they are the body an agent reads.
    #[test]
    fn the_pieces_are_the_renderers() {
        let sections = [
            Section::unkeyed("# Ten Forward\n\n".into()),
            Section::boxed("a", "msg".into(), "Tea, Earl Grey 🫖\n\n"),
            Section::keyed("b", "<div>Make it so.</div>\n\n".into()),
        ];
        let nodes = nodes(spelled(&sections));
        assert_eq!(
            nodes,
            [
                piece(None, None, "# Ten Forward\n\n"),
                piece(Some("a"), Some("msg"), "Tea, Earl Grey 🫖\n\n"),
                piece(Some("b"), None, "<div>Make it so.</div>\n\n"),
            ]
        );
        assert_eq!(joined(&nodes), datalib_etl_render::section::join(&sections));
    }

    /// A piece that opens with a dash rule is what it says: nothing is cut
    /// from a document's first piece (#992 cut too much when something was).
    #[test]
    fn a_dash_rule_opening_the_document_is_kept() {
        let rule = "---\nnot: front\n---\nbody\n";
        let nodes = nodes(spelled(&[Section::unkeyed(rule.into())]));
        assert_eq!(nodes, [piece(None, None, rule)]);
    }
}
